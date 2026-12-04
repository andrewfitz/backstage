mod identity;
mod stage;
pub use stage::{StageActivation, StageListener, StageParent, StagePipe};

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, READ_CONTROL, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
    WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE};

use crate::{Reply, Request, invalid_data, read_frame, write_frame};
use identity::{
    LocalAllocation, authenticate_client, authenticate_server, current_start_time, pipe_descriptor,
};
pub use identity::{current_user_sid, process_is_elevated};

pub fn daemon_task_name(home: &Path, default_home: bool) -> io::Result<String> {
    use sha2::{Digest, Sha256};

    let sid = current_user_sid()?;
    if default_home {
        return Ok(format!("Backstage Daemon {sid}"));
    }
    let canonical = home.canonicalize().unwrap_or_else(|_| home.to_owned());
    let path = canonical.to_string_lossy();
    let path = path
        .strip_prefix(r"\\?\")
        .unwrap_or(&path)
        .replace('/', "\\");
    let digest = Sha256::digest(path.trim_end_matches('\\').to_lowercase().as_bytes());
    Ok(format!(
        "Backstage Daemon {sid} {:x}",
        &digest[..8]
            .iter()
            .fold(0u64, |acc, &byte| { (acc << 8) | u64::from(byte) })
    ))
}

const MAX_CONNECTIONS: usize = 64;
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const READ_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const FINAL_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_MILLIS: u32 = 40;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DaemonState {
    pid: u32,
    /// Process creation time in Windows FILETIME units.
    started_at: u64,
    pipe: String,
}

pub struct Server {
    state_path: PathBuf,
    pipe_name: Vec<u16>,
    sid: String,
    listener: Option<OwnedHandle>,
    shutdown: Shutdown,
    // Keep this handle open until daemon.json has been removed.
    _lock: File,
}

#[derive(Clone, Default)]
pub struct Shutdown(Cancellation);

impl Shutdown {
    /// Wake the listener and allow existing commands to finish.
    pub fn trigger(&self) {
        self.0.cancel();
    }
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>, Option<Arc<AtomicBool>>);

impl Cancellation {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
            || self
                .1
                .as_ref()
                .is_some_and(|shutdown| shutdown.load(Ordering::Acquire))
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Server {
    pub fn bind(home: &Path) -> io::Result<Self> {
        if process_is_elevated()? {
            return Err(denied("Backstage daemon must run without elevation"));
        }
        let sid = current_user_sid()?;
        fs::create_dir_all(home)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(home.join("daemon.lock"))?;
        let nonce = random_nonce()?;
        let state = DaemonState {
            pid: std::process::id(),
            started_at: current_start_time()?,
            pipe: format!("{}{nonce}", pipe_prefix(&sid)),
        };
        let pipe_name = wide(&state.pipe);
        let listener = create_pipe(&pipe_name, &pipe_descriptor(&sid)?, true)?;
        // CreateNamedPipe makes the instance available even before ConnectNamedPipe runs.
        let state_path = home.join("daemon.json");
        publish_state(&state_path, &state, &nonce)?;
        Ok(Self {
            state_path,
            pipe_name,
            sid,
            listener: Some(listener),
            shutdown: Shutdown::default(),
            _lock: lock,
        })
    }

    pub fn shutdown_handle(&self) -> Shutdown {
        self.shutdown.clone()
    }

    pub fn serve(
        mut self,
        handler: impl Fn(Request, &mut Responder, Cancellation) + Send + Sync + 'static,
    ) -> io::Result<()> {
        let descriptor = pipe_descriptor(&self.sid)?;
        let mut listener = self
            .listener
            .take()
            .expect("server owns its first pipe instance");
        let active = AtomicUsize::new(0);
        thread::scope(|scope| {
            while !self.shutdown.0.is_cancelled() {
                if active.load(Ordering::Acquire) >= MAX_CONNECTIONS {
                    thread::sleep(Duration::from_millis(u64::from(POLL_MILLIS)));
                    continue;
                }
                let connect = operate(
                    &listener,
                    Some(&self.shutdown.0),
                    None,
                    |overlapped| unsafe { ConnectNamedPipe(listener.as_raw_handle(), overlapped) },
                );
                if let Err(error) = connect {
                    match error.raw_os_error().map(|value| value as u32) {
                        Some(ERROR_PIPE_CONNECTED) => {}
                        Some(ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED) => {
                            // A short-lived client closed before we entered ConnectNamedPipe.
                            unsafe { DisconnectNamedPipe(listener.as_raw_handle()) };
                            continue;
                        }
                        _ if self.shutdown.0.is_cancelled() => break,
                        _ => return Err(error),
                    }
                }
                if self.shutdown.0.is_cancelled() {
                    break;
                }
                // Create the successor while the previous instance still anchors the name.
                let next = create_pipe(&self.pipe_name, &descriptor, false)?;
                let connection = std::mem::replace(&mut listener, next);
                let count = ConnectionCount::new(&active);
                let handler = &handler;
                let sid = &self.sid;
                let shutdown = &self.shutdown.0;
                thread::Builder::new().spawn_scoped(scope, move || {
                    let _count = count;
                    serve_client(connection, sid, shutdown, handler);
                })?;
            }
            // Drop the idle listener before draining the existing scoped workers.
            drop(listener);
            Ok(())
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.state_path);
    }
}

struct ConnectionCount<'a>(&'a AtomicUsize);

impl<'a> ConnectionCount<'a> {
    fn new(active: &'a AtomicUsize) -> Self {
        active.fetch_add(1, Ordering::AcqRel);
        Self(active)
    }
}

impl Drop for ConnectionCount<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct Client {
    pipe: OwnedHandle,
    sent: bool,
    exited: bool,
}

impl Client {
    /// installed_daemon is the trusted path supplied by the CLI installation.
    pub fn connect(home: &Path, installed_daemon: &Path) -> io::Result<Self> {
        let state = read_state(home)?;
        let sid = current_user_sid()?;
        let prefix = pipe_prefix(&sid);
        let valid = state.pipe.strip_prefix(&prefix).is_some_and(|nonce| {
            nonce.len() == 32 && nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if !valid {
            return Err(denied(
                "daemon.json does not name a local Backstage pipe for this user",
            ));
        }

        let path = wide(&state.pipe);
        let open = || {
            owned(unsafe {
                CreateFileW(
                    path.as_ptr(),
                    FILE_READ_DATA
                        | FILE_READ_ATTRIBUTES
                        | FILE_WRITE_DATA
                        | READ_CONTROL
                        | SYNCHRONIZE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            })
        };
        let pipe = match open() {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                check(unsafe { WaitNamedPipeW(path.as_ptr(), 250) })?;
                open()?
            }
            result => result?,
        };
        authenticate_server(&pipe, &sid, &state, installed_daemon)?;
        Ok(Self {
            pipe,
            sent: false,
            exited: false,
        })
    }

    pub fn send(&mut self, request: &Request) -> io::Result<()> {
        if self.sent {
            return Err(invalid_data("a Backstage connection accepts one request"));
        }
        request.validate()?;
        if request.client_pid != std::process::id() {
            return Err(invalid_data(
                "request client PID is not the current process",
            ));
        }
        self.sent = true;
        write_frame(
            PipeIo::new(&self.pipe).with_timeout(WRITE_REPLY_TIMEOUT),
            request,
        )
    }

    pub fn recv(&mut self) -> io::Result<Reply> {
        if !self.sent || self.exited {
            return Err(invalid_data("a Backstage reply is not pending"));
        }
        let reply = read_frame(PipeIo::new(&self.pipe))?;
        self.exited = matches!(reply, Reply::Exit { .. });
        Ok(reply)
    }
}

pub struct Responder {
    pipe: OwnedHandle,
    cancellation: Cancellation,
    exited: bool,
}

impl Responder {
    pub fn send(&mut self, reply: &Reply) -> io::Result<()> {
        if self.exited {
            return Err(invalid_data("Backstage exit reply has already been sent"));
        }
        // A JSON byte array may require four serialized bytes per output byte.
        const MAX_CHUNK_BYTES: usize = 250 * 1024;
        let result = match reply {
            Reply::Stdout { data } | Reply::Stderr { data } if data.len() > MAX_CHUNK_BYTES => {
                data.chunks(MAX_CHUNK_BYTES).try_for_each(|chunk| {
                    let chunk = if matches!(reply, Reply::Stdout { .. }) {
                        Reply::Stdout {
                            data: chunk.to_vec(),
                        }
                    } else {
                        Reply::Stderr {
                            data: chunk.to_vec(),
                        }
                    };
                    self.send_frame(&chunk)
                })
            }
            _ => self.send_frame(reply),
        };
        match result {
            Ok(()) => self.exited = matches!(reply, Reply::Exit { .. }),
            Err(_) => self.cancellation.cancel(),
        }
        result
    }

    fn send_frame(&self, reply: &Reply) -> io::Result<()> {
        let writer = PipeIo::new(&self.pipe)
            .with_timeout(WRITE_REPLY_TIMEOUT)
            .with_cancellation(&self.cancellation);
        write_frame(writer, reply)
    }
}

fn serve_client(
    pipe: OwnedHandle,
    sid: &str,
    shutdown: &Cancellation,
    handler: &impl Fn(Request, &mut Responder, Cancellation),
) {
    let cancellation = Cancellation::default();
    let mut responder = Responder {
        pipe,
        cancellation: cancellation.clone(),
        exited: false,
    };
    let request = (|| {
        let request: Request = read_frame(
            PipeIo::new(&responder.pipe)
                .with_timeout(READ_REQUEST_TIMEOUT)
                .with_cancellation(shutdown),
        )?;
        request.validate()?;
        authenticate_client(&responder.pipe, sid, request.client_pid)?;
        Ok::<_, io::Error>(request)
    })();
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            let _ = responder.send(&Reply::Stderr {
                data: format!("{error}\n").into_bytes(),
            });
            let _ = responder.send(&Reply::Exit { code: 1 });
            if responder.exited {
                let _ = PipeIo::new(&responder.pipe)
                    .with_timeout(FINAL_REPLY_TIMEOUT)
                    .read(&mut [0u8; 1]);
            }
            return;
        }
    };

    // Duplicate only the server handle, then monitor the read direction while
    // the handler writes replies. EOF or unexpected trailing data cancels work.
    let monitor_pipe = match responder.pipe.try_clone() {
        Ok(pipe) => pipe,
        Err(_) => {
            let _ = responder.send(&Reply::Exit { code: 1 });
            return;
        }
    };
    thread::scope(|scope| {
        let stop_monitor = Cancellation::default();
        let monitor_stop = stop_monitor.clone();
        let client_cancel = cancellation.clone();
        let (done, client_closed) = mpsc::channel();
        let monitor = thread::Builder::new().spawn_scoped(scope, move || {
            let mut unsolicited = [0u8; 1];
            let _ = PipeIo::new(&monitor_pipe)
                .with_cancellation(&monitor_stop)
                .read(&mut unsolicited);
            if !monitor_stop.is_cancelled() {
                client_cancel.cancel();
            }
            let _ = done.send(());
        });
        if monitor.is_err() {
            let _ = responder.send(&Reply::Exit { code: 1 });
            return;
        }
        let dispatch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let command = Cancellation(cancellation.0.clone(), Some(shutdown.0.clone()));
            handler(request, &mut responder, command);
        }));
        if !responder.exited && !cancellation.is_cancelled() {
            let reason = if dispatch.is_err() {
                "Backstage command panicked\n"
            } else {
                "Backstage command returned without an exit reply\n"
            };
            let _ = responder.send(&Reply::Stderr {
                data: reason.as_bytes().to_vec(),
            });
            let _ = responder.send(&Reply::Exit { code: 1 });
        }
        // Let the CLI read its final bytes and close while the pipe is still open.
        if responder.exited {
            let _ = client_closed.recv_timeout(FINAL_REPLY_TIMEOUT);
        }
        stop_monitor.cancel();
    });
}

fn pipe_prefix(sid: &str) -> String {
    format!(r"\\.\pipe\backstage.{sid}.")
}

fn create_pipe(name: &[u16], descriptor: &LocalAllocation, first: bool) -> io::Result<OwnedHandle> {
    create_local_pipe(name, descriptor, first, MAX_CONNECTIONS as u32 + 1)
}

fn create_local_pipe(
    name: &[u16],
    descriptor: &LocalAllocation,
    first: bool,
    max_instances: u32,
) -> io::Result<OwnedHandle> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let mut flags = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        flags |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    owned(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            flags,
            PIPE_REJECT_REMOTE_CLIENTS,
            max_instances,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            &attributes,
        )
    })
}

fn random_nonce() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed ({status:#x})"
        )));
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn read_state(home: &Path) -> io::Result<DaemonState> {
    const MAX_STATE_BYTES: u64 = 4096;
    let mut data = Vec::new();
    File::open(home.join("daemon.json"))?
        .take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_STATE_BYTES {
        return Err(invalid_data("daemon.json is too large"));
    }
    serde_json::from_slice(&data).map_err(invalid_data)
}

fn publish_state(path: &Path, state: &DaemonState, nonce: &str) -> io::Result<()> {
    let temp = path.with_file_name(format!("daemon.{nonce}.tmp"));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let result = (|| {
        serde_json::to_writer(&mut file, state).map_err(invalid_data)?;
        file.sync_all()
    })();
    drop(file);
    let result = result.and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

struct PipeIo<'a> {
    pipe: &'a OwnedHandle,
    cancellation: Option<&'a Cancellation>,
    deadline: Option<Instant>,
}

impl<'a> PipeIo<'a> {
    fn new(pipe: &'a OwnedHandle) -> Self {
        Self {
            pipe,
            cancellation: None,
            deadline: None,
        }
    }

    fn with_cancellation(mut self, cancellation: &'a Cancellation) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.deadline = Some(Instant::now() + timeout);
        self
    }
}

impl Read for PipeIo<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let result = operate(
            self.pipe,
            self.cancellation,
            self.deadline,
            |overlapped| unsafe {
                ReadFile(
                    self.pipe.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    buffer.len().min(u32::MAX as usize) as u32,
                    null_mut(),
                    overlapped,
                )
            },
        );
        match result {
            Ok(count) => Ok(count as usize),
            Err(error) if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(0),
            Err(error) => Err(error),
        }
    }
}

impl Write for PipeIo<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        operate(
            self.pipe,
            self.cancellation,
            self.deadline,
            |overlapped| unsafe {
                WriteFile(
                    self.pipe.as_raw_handle(),
                    buffer.as_ptr(),
                    buffer.len().min(u32::MAX as usize) as u32,
                    null_mut(),
                    overlapped,
                )
            },
        )
        .map(|count| count as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn operate(
    pipe: &OwnedHandle,
    cancellation: Option<&Cancellation>,
    deadline: Option<Instant>,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> io::Result<u32> {
    let stop_reason = || {
        if cancellation.is_some_and(Cancellation::is_cancelled) {
            Some(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "Backstage IPC cancelled",
            ))
        } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            Some(io::Error::new(
                io::ErrorKind::TimedOut,
                "Backstage IPC timed out",
            ))
        } else {
            None
        }
    };
    if let Some(error) = stop_reason() {
        return Err(error);
    }
    let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
    let mut overlapped = OVERLAPPED {
        hEvent: event.as_raw_handle(),
        ..Default::default()
    };
    let handle = pipe.as_raw_handle();
    let mut transferred = 0;
    let pending = match check(start(&mut overlapped)) {
        Ok(()) => false,
        Err(error) if error.raw_os_error() == Some(ERROR_IO_PENDING as i32) => true,
        Err(error) => return Err(error),
    };
    if !pending {
        check(unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 0) })?;
        return Ok(transferred);
    }
    loop {
        let timeout = if cancellation.is_some() || deadline.is_some() {
            POLL_MILLIS
        } else {
            INFINITE
        };
        let result = check(unsafe {
            GetOverlappedResultEx(handle, &overlapped, &mut transferred, timeout, 0)
        });
        match result {
            Ok(()) => return Ok(transferred),
            Err(error) if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) => {}
            Err(error) => return Err(error),
        }

        if let Some(error) = stop_reason() {
            // CancelIoEx only requests cancellation. Wait for completion so the
            // kernel stops using the stack OVERLAPPED and the caller's buffer.
            unsafe {
                CancelIoEx(handle, &overlapped);
                GetOverlappedResult(handle, &overlapped, &mut transferred, 1);
            }
            return Err(error);
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestHome(PathBuf);

    impl TestHome {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("backstage-ipc-{}", random_nonce().unwrap())))
        }
    }

    impl Drop for TestHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn request() -> Request {
        Request {
            protocol: crate::PROTOCOL_VERSION,
            argv: vec!["status".into()],
            cwd: std::env::current_dir().unwrap(),
            settings: Default::default(),
            session: "ipc-test".into(),
            session_source: "BACKSTAGE_SESSION".into(),
            client_pid: std::process::id(),
            launch_env: Default::default(),
        }
    }

    #[test]
    fn binds_once_checks_identity_and_replaces_stale_state() {
        assert!(
            !process_is_elevated().unwrap(),
            "run the native IPC tests with an unelevated Windows token"
        );
        let home = TestHome::new();
        fs::create_dir_all(&home.0).unwrap();
        fs::write(home.0.join("daemon.json"), b"stale").unwrap();
        let server = Server::bind(&home.0).unwrap();
        assert!(Server::bind(&home.0).is_err());
        assert_eq!(read_state(&home.0).unwrap().pid, std::process::id());

        let wrong_image = std::env::current_exe()
            .unwrap()
            .with_file_name("absent.exe");
        assert!(
            matches!(Client::connect(&home.0, &wrong_image), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
        );
        drop(server);
        assert!(!home.0.join("daemon.json").exists());
        assert!(Server::bind(&home.0).is_ok());
    }

    #[test]
    fn streams_replies_and_cancels_on_disconnect() {
        assert!(
            !process_is_elevated().unwrap(),
            "run the native IPC tests with an unelevated Windows token"
        );
        let home = TestHome::new();
        let server = Server::bind(&home.0).unwrap();
        let shutdown = server.shutdown_handle();
        let (started, start) = mpsc::channel();
        let (cancelled, cancel) = mpsc::channel();
        let serving = thread::spawn(move || {
            server.serve(move |request, output, cancellation| {
                if request.argv[0] == "status" {
                    output.send(&Reply::Stdout { data: vec![0, 255] }).unwrap();
                    output.send(&Reply::Exit { code: 0 }).unwrap();
                } else {
                    started.send(()).unwrap();
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !cancellation.is_cancelled() && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(10));
                    }
                    cancelled.send(cancellation.is_cancelled()).unwrap();
                }
            })
        });
        let exe = std::env::current_exe().unwrap();
        let mut client = Client::connect(&home.0, &exe).unwrap();
        let mut command = request();
        client.send(&command).unwrap();
        assert_eq!(client.recv().unwrap(), Reply::Stdout { data: vec![0, 255] });
        assert_eq!(client.recv().unwrap(), Reply::Exit { code: 0 });
        drop(client);

        let client = Client::connect(&home.0, &exe).unwrap();
        command.client_pid = if command.client_pid == 1 { 2 } else { 1 };
        let io = || PipeIo::new(&client.pipe).with_timeout(Duration::from_secs(3));
        write_frame(io(), &command).unwrap();
        assert!(matches!(
            read_frame::<Reply>(io()).unwrap(),
            Reply::Stderr { data } if String::from_utf8_lossy(&data).contains("PID does not match")
        ));
        assert_eq!(read_frame::<Reply>(io()).unwrap(), Reply::Exit { code: 1 });
        drop(client);

        let mut client = Client::connect(&home.0, &exe).unwrap();
        let mut command = request();
        command.argv[0] = "list".into();
        client.send(&command).unwrap();
        start.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(client);
        assert!(cancel.recv_timeout(Duration::from_secs(3)).unwrap());

        let mut client = Client::connect(&home.0, &exe).unwrap();
        client.send(&command).unwrap();
        start.recv_timeout(Duration::from_secs(3)).unwrap();
        shutdown.trigger();
        assert!(cancel.recv_timeout(Duration::from_secs(3)).unwrap());
        drop(client);
        serving.join().unwrap().unwrap();
        assert!(!home.0.join("daemon.json").exists());
        assert!(Server::bind(&home.0).is_ok());
    }

    #[test]
    #[ignore = "requires an elevated Windows token"]
    fn refuses_elevated_server() {
        assert!(
            process_is_elevated().unwrap(),
            "run the elevated IPC refusal test with an elevated Windows token"
        );
        let home = TestHome::new();
        assert!(
            matches!(Server::bind(&home.0), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
        );
        assert!(!home.0.exists());
    }
}
