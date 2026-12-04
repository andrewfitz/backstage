//! A one-use, local parent-to-child rendezvous for installed Backstage images.
use super::{
    LocalAllocation, PipeIo, check, create_local_pipe, denied, identity, operate, owned,
    pipe_descriptor, random_nonce, wide,
};
use crate::stage_grant::{Grant, STARTUP_MS, valid_run};
use crate::stage_query::{StageQueryReply, await_reply};
use crate::{encode_frame_or, read_frame, write_frame};
use backstage_win::{known_folder, pin_installed_image};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fs::File;
use std::io::{self, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SUCCESS, FILETIME, HANDLE,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsTokenRestricted,
    OWNER_SECURITY_INFORMATION, TOKEN_MANDATORY_LABEL, TokenElevation, TokenIntegrityLevel,
    TokenIsAppContainer, TokenUIAccess,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_DATA,
    OPEN_EXISTING, READ_CONTROL, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeClientSessionId,
    GetNamedPipeServerProcessId, GetNamedPipeServerSessionId, PeekNamedPipe,
};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSFreeMemory,
    WTSGetActiveConsoleSessionId, WTSGetChildSessionId, WTSINFOEXW, WTSQuerySessionInformationW,
    WTSSessionInfoEx,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData;

const PARENT_IMAGE: &str = "backstage-tray.exe";
const STAGE_IMAGE: &str = "backstage-stage.exe";
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_POLL: Duration = Duration::from_millis(40);
const START_WAIT: Duration = Duration::from_secs(8);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    run: String,
}

pub struct StageListener {
    pipe: OwnedHandle,
    local_image: File,
    child: Child,
    grant: Grant,
    deadline: Instant,
    sid: String,
    still_owned: Arc<dyn Fn() -> bool + Send + Sync>,
}

#[derive(Clone, Copy)]
struct Child {
    session: u32,
    logon: u64,
}

impl StageListener {
    /// Call only after the qualified viewer has acquired this exact child.
    /// The ownership callback must check the viewer's live child custody.
    pub fn bind(
        child_session: u32,
        child_logon: i64,
        still_owned: impl Fn() -> bool + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let child = Child {
            session: child_session,
            logon: u64::try_from(child_logon).map_err(|_| denied("invalid child logon"))?,
        };
        let local_image = pin_installed_image(&std::env::current_exe()?, PARENT_IMAGE)?;
        child.require_parent_ownership()?;
        if !still_owned() {
            return Err(denied("the viewer does not own this child session"));
        }
        let sid = identity::current_user_sid()?;
        require_medium_user(unsafe { GetCurrentProcess() }, &sid)?;
        let run = random_nonce()?;
        let pipe = create_local_pipe(&pipe_name(&run), &pipe_descriptor(&sid)?, true, 1)?;
        let deadline = Instant::now() + Duration::from_millis(STARTUP_MS);
        let grant = Grant::new(
            run,
            std::process::id(),
            identity::current_start_time()?,
            child.session,
            child.logon,
            now(),
        )
        .ok_or_else(|| denied("invalid stage grant time"))?;
        Ok(Self {
            child,
            pipe,
            local_image,
            grant,
            deadline,
            sid,
            still_owned: Arc::new(still_owned),
        })
    }

    /// Enable only with qualification for per-window WGC in this exact child
    /// environment. The live custody callback must end the connection if the
    /// granted capture qualification no longer holds.
    pub fn with_qualified_owned_window_capture(mut self) -> Self {
        self.grant.owned_window_capture = true;
        self
    }

    pub fn run_id(&self) -> &str {
        &self.grant.run
    }

    /// Consume the sole connection attempt and the exact process handle
    /// returned by the trusted startup dispatch for this run. The process
    /// handle needs query-limited-information and synchronize access. Never
    /// obtain it by opening the pipe client's reported PID.
    pub fn accept(mut self, dispatched: OwnedHandle) -> io::Result<StageParent> {
        self.child.require_parent_ownership()?;
        if !(self.still_owned)() {
            return Err(denied("the viewer lost child custody"));
        }
        let raw = self.pipe.as_raw_handle();
        match operate(&self.pipe, None, Some(self.deadline), |overlapped| unsafe {
            ConnectNamedPipe(raw, overlapped)
        }) {
            Ok(_) => {}
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => {}
            Err(error) => return Err(error),
        }
        let peer = Peer::pin(
            &self.pipe,
            Side::Child,
            self.child.session,
            &self.sid,
            STAGE_IMAGE,
            dispatched,
        )?;
        self.grant.child_pid = peer.pid;
        self.grant.child_birth = peer.birth;
        if !self
            .grant
            .authorizes(&self.grant.run, peer.pid, peer.birth, now())
        {
            return Err(denied("expired or mismatched child stage grant"));
        }
        let child = self.child;
        let still_owned = self.still_owned;
        let channel = StagePipe::new(self.pipe, self.local_image, peer, move || {
            child.require_parent_ownership().is_ok() && still_owned()
        });
        channel.require_current()?;
        let startup = || {
            PipeIo::new(&channel.0.pipe)
                .with_timeout(self.deadline.saturating_duration_since(Instant::now()))
        };
        write_frame(startup(), &self.grant)?;
        let ready: Ready = read_frame(startup())?;
        if ready.run != self.grant.run || Instant::now() >= self.deadline {
            return Err(denied("the stage did not acknowledge its live grant"));
        }
        identity::authenticate_client(&channel.0.pipe, &self.sid, channel.0.peer.pid)?;
        channel.require_current()?;
        Ok(StageParent {
            channel,
            home: known_folder(&FOLDERID_LocalAppData)?.join("Backstage"),
            owned_window_capture: self.grant.owned_window_capture,
        })
    }
}

/// The console end of a stage exchange, obtained only after the authenticated
/// stage acknowledges its invitation.
pub struct StageParent {
    channel: StagePipe,
    home: PathBuf,
    owned_window_capture: bool,
}

impl StageParent {
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn peer_check(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        self.channel.peer_check()
    }

    pub fn owned_window_capture_qualified(&self) -> bool {
        self.owned_window_capture
    }

    pub fn send<T: Serialize>(&self, request: &T) -> io::Result<()> {
        self.channel.send(request)
    }

    pub fn receive<T: DeserializeOwned>(&self, budget: Duration) -> io::Result<T> {
        let deadline = Instant::now()
            .checked_add(budget)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid stage timeout"))?;
        self.channel.wait_for_frame(|| false, Some(deadline))?;
        self.channel
            .receive(FRAME_TIMEOUT.min(deadline.saturating_duration_since(Instant::now())))
    }

    pub fn receive_query<T: DeserializeOwned>(
        &self,
        deadline: Instant,
        cancelled: impl Fn() -> bool,
        cancel: &impl Serialize,
    ) -> io::Result<StageQueryReply<T>> {
        await_reply(
            deadline,
            IDLE_POLL,
            cancelled,
            || self.channel.has_frame_data(),
            || self.channel.send(cancel),
            || self.channel.receive(FRAME_TIMEOUT),
        )
    }
}

pub struct StageActivation {
    home: PathBuf,
    child: Child,
    channel: StagePipe,
    grant: Grant,
    deadline: Instant,
}

impl StageActivation {
    pub fn connect(run: &str) -> io::Result<Self> {
        if !valid_run(run) {
            return Err(denied("invalid stage activation run"));
        }
        let local_image = pin_installed_image(&std::env::current_exe()?, STAGE_IMAGE)?;
        let current_session = session(std::process::id())?;
        let parent_session = active_console()?;
        if current_session == 0 || current_session == parent_session {
            return Err(denied("the stage must run in the owned child session"));
        }
        let child = Child {
            session: current_session,
            logon: logon(current_session)?,
        };
        let sid = identity::current_user_sid()?;
        require_medium_user(unsafe { GetCurrentProcess() }, &sid)?;

        let deadline = Instant::now() + START_WAIT;
        let pipe = open_stage_pipe(run, deadline)?;
        let (parent_pid, _) = pipe_peer(&pipe, Side::Parent)?;
        let parent = owned(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
                0,
                parent_pid,
            )
        })?;
        let peer = Peer::pin(
            &pipe,
            Side::Parent,
            parent_session,
            &sid,
            PARENT_IMAGE,
            parent,
        )?;
        let channel = StagePipe::new(pipe, local_image, peer, move || {
            active_console().ok() == Some(parent_session) && child.is_current()
        });
        channel.require_current()?;
        let grant: Grant = read_frame(
            PipeIo::new(&channel.0.pipe)
                .with_timeout(deadline.saturating_duration_since(Instant::now())),
        )?;
        if grant.parent_pid != channel.0.peer.pid
            || grant.parent_birth != channel.0.peer.birth
            || grant.child_session != child.session
            || grant.child_logon != child.logon
            || !grant.authorizes(
                run,
                std::process::id(),
                identity::current_start_time()?,
                now(),
            )
        {
            return Err(denied("expired or mismatched parent stage grant"));
        }
        let home = known_folder(&FOLDERID_LocalAppData)?.join("Backstage");
        channel.require_current()?;
        Ok(Self {
            home,
            child,
            channel,
            grant,
            deadline,
        })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn child_identity(&self) -> (u32, i64) {
        (self.child.session, self.child.logon as i64)
    }

    pub fn owned_window_capture_qualified(&self) -> bool {
        self.grant.owned_window_capture
    }

    pub fn peer_check(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        self.channel.peer_check()
    }

    /// Confirm that the verified child entry point completed its local gates.
    pub fn acknowledge(self) -> io::Result<StagePipe> {
        self.channel.require_current()?;
        if !self.grant.authorizes(
            &self.grant.run,
            std::process::id(),
            identity::current_start_time()?,
            now(),
        ) {
            return Err(denied("the stage grant expired before acknowledgement"));
        }
        write_frame(
            PipeIo::new(&self.channel.0.pipe)
                .with_timeout(self.deadline.saturating_duration_since(Instant::now())),
            &Ready {
                run: self.grant.run,
            },
        )?;
        self.channel.require_current()?;
        Ok(self.channel)
    }
}

/// One authenticated duplex connection. Use one sequential command exchange
/// at a time. The parent must drop it when it can no longer retain its viewer.
pub struct StagePipe(Arc<Connection>);

struct Connection {
    pipe: OwnedHandle,
    _local_image: File,
    peer: Peer,
    custody: Box<dyn Fn() -> bool + Send + Sync>,
}

impl StagePipe {
    fn new(
        pipe: OwnedHandle,
        local_image: File,
        peer: Peer,
        custody: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Connection {
            pipe,
            _local_image: local_image,
            peer,
            custody: Box::new(custody),
        }))
    }

    fn peer_check(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let channel = Arc::downgrade(&self.0);
        move || {
            channel
                .upgrade()
                .is_some_and(|channel| StagePipe(channel).is_current())
        }
    }

    pub fn is_current(&self) -> bool {
        self.require_current().is_ok()
    }

    fn require_current(&self) -> io::Result<()> {
        if !(self.0.custody)()
            || !self.0.peer.is_current(&self.0.pipe)
            || unsafe {
                PeekNamedPipe(
                    self.0.pipe.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            } == 0
        {
            return Err(denied("verified stage connection is unavailable"));
        }
        Ok(())
    }

    pub fn send<T: Serialize>(&self, value: &T) -> io::Result<()> {
        self.require_current()?;
        write_frame(PipeIo::new(&self.0.pipe).with_timeout(FRAME_TIMEOUT), value)?;
        self.require_current()
    }

    /// Send the fallback only if the original value cannot be encoded.
    pub fn send_or_fallback<T: Serialize>(
        &self,
        value: &T,
        fallback: impl FnOnce() -> T,
    ) -> io::Result<()> {
        self.require_current()?;
        let frame = encode_frame_or(value, fallback)?;
        self.require_current()?;
        PipeIo::new(&self.0.pipe)
            .with_timeout(FRAME_TIMEOUT)
            .write_all(&frame)?;
        self.require_current()
    }

    pub fn receive<T: DeserializeOwned>(&self, budget: Duration) -> io::Result<T> {
        self.require_current()?;
        let value = read_frame(PipeIo::new(&self.0.pipe).with_timeout(budget))?;
        self.require_current()?;
        Ok(value)
    }

    /// Wait for the first byte in bounded polls so an idle authenticated stage
    /// retains its jobs. Once a frame begins, all bytes share one deadline.
    pub fn receive_request<T: DeserializeOwned>(
        &self,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<T> {
        self.wait_for_frame(cancelled, None)?;
        self.receive(FRAME_TIMEOUT)
    }

    pub fn try_receive<T: DeserializeOwned>(&self) -> io::Result<Option<T>> {
        if self.has_frame_data()? {
            self.receive(FRAME_TIMEOUT).map(Some)
        } else {
            Ok(None)
        }
    }

    fn has_frame_data(&self) -> io::Result<bool> {
        self.require_current()?;
        let mut available = 0;
        check(unsafe {
            PeekNamedPipe(
                self.0.pipe.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        })?;
        Ok(available != 0)
    }

    fn wait_for_frame(
        &self,
        cancelled: impl Fn() -> bool,
        deadline: Option<Instant>,
    ) -> io::Result<()> {
        loop {
            if cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "stage cancelled",
                ));
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "stage reply timed out",
                ));
            }
            if self.has_frame_data()? {
                return Ok(());
            }
            std::thread::sleep(IDLE_POLL);
        }
    }
}

#[derive(Clone, Copy)]
enum Side {
    Parent,
    Child,
}

struct Peer {
    side: Side,
    pid: u32,
    session: u32,
    birth: u64,
    process: OwnedHandle,
    _image: File,
}

impl Peer {
    fn pin(
        pipe: &OwnedHandle,
        side: Side,
        expected_session: u32,
        sid: &str,
        image: &str,
        process: OwnedHandle,
    ) -> io::Result<Self> {
        require_pipe_owner(pipe, sid)?;
        let (pid, peer_session) = pipe_peer(pipe, side)?;
        if pid == 0
            || pid == std::process::id()
            || peer_session != expected_session
            || unsafe { GetProcessId(process.as_raw_handle()) } != pid
            || unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_TIMEOUT
            || session(pid)? != expected_session
        {
            return Err(denied(
                "stage pipe peer does not match the retained process and session",
            ));
        }
        let image = pin_installed_image(&identity::process_image(&process)?, image)?;
        require_medium_user(process.as_raw_handle(), sid)?;
        let birth = identity::start_time(process.as_raw_handle())?;
        let peer = Self {
            side,
            pid,
            session: peer_session,
            birth,
            process,
            _image: image,
        };
        if !peer.is_current(pipe) {
            return Err(denied("stage pipe peer exited during authentication"));
        }
        Ok(peer)
    }

    fn is_current(&self, pipe: &OwnedHandle) -> bool {
        (unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT })
            && pipe_peer(pipe, self.side).ok() == Some((self.pid, self.session))
            && session(self.pid).ok() == Some(self.session)
    }
}

impl Child {
    fn require_parent_ownership(self) -> io::Result<()> {
        let parent = active_console()?;
        let mut owned = 0;
        if self.session == parent
            || session(std::process::id())? != parent
            || unsafe { WTSGetChildSessionId(&mut owned) } == 0
            || owned != self.session
            || !self.is_current()
        {
            return Err(denied("the parent does not own the specified WTS child"));
        }
        Ok(())
    }

    fn is_current(self) -> bool {
        logon(self.session).ok() == Some(self.logon)
    }
}

fn open_stage_pipe(run: &str, deadline: Instant) -> io::Result<OwnedHandle> {
    let name = pipe_name(run);
    loop {
        let pipe = owned(unsafe {
            CreateFileW(
                name.as_ptr(),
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
        });
        match pipe {
            Err(err)
                if matches!(err.raw_os_error(), Some(code) if code == ERROR_FILE_NOT_FOUND as i32 || code == ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(
                    Duration::from_millis(25)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            result => return result,
        }
    }
}

fn pipe_name(run: &str) -> Vec<u16> {
    wide(&format!(r"\\.\pipe\Backstage.Stage.{run}"))
}

fn pipe_peer(pipe: &OwnedHandle, side: Side) -> io::Result<(u32, u32)> {
    let mut pid = 0;
    let mut id = 0;
    let handle = pipe.as_raw_handle();
    unsafe {
        match side {
            Side::Parent => {
                check(GetNamedPipeServerProcessId(handle, &mut pid))?;
                check(GetNamedPipeServerSessionId(handle, &mut id))?;
            }
            Side::Child => {
                check(GetNamedPipeClientProcessId(handle, &mut pid))?;
                check(GetNamedPipeClientSessionId(handle, &mut id))?;
            }
        }
    }
    Ok((pid, id))
}

fn require_pipe_owner(pipe: &OwnedHandle, sid: &str) -> io::Result<()> {
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    let code = unsafe {
        GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    let _descriptor = LocalAllocation(descriptor);
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    if identity::sid_string(owner)? != sid {
        return Err(denied("stage pipe belongs to a different user"));
    }
    Ok(())
}

fn require_medium_user(process: HANDLE, sid: &str) -> io::Result<()> {
    let token = identity::process_token(process)?;
    if identity::user_sid(&token)? != sid
        || unsafe { IsTokenRestricted(token.as_raw_handle()) } != 0
        || identity::token_u32(&token, TokenIsAppContainer)? != 0
        || identity::token_u32(&token, TokenElevation)? != 0
        || identity::token_u32(&token, TokenUIAccess)? != 0
    {
        return Err(denied(
            "stage requires a same-user unrestricted desktop token",
        ));
    }
    let mut label = [0usize; 32];
    let mut written = 0;
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            label.as_mut_ptr().cast(),
            size_of_val(&label) as u32,
            &mut written,
        )
    })?;
    let sid = unsafe { (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
    if sid.is_null() {
        return Err(denied("stage token has no integrity SID"));
    }
    let count = unsafe { *GetSidSubAuthorityCount(sid) };
    if count == 0
        || !(0x2000..0x3000).contains(unsafe { &*GetSidSubAuthority(sid, u32::from(count - 1)) })
    {
        return Err(denied("stage requires medium integrity"));
    }
    Ok(())
}

fn session(pid: u32) -> io::Result<u32> {
    let mut result = 0;
    check(unsafe { ProcessIdToSessionId(pid, &mut result) })?;
    Ok(result)
}

fn active_console() -> io::Result<u32> {
    let id = unsafe { WTSGetActiveConsoleSessionId() };
    if id == u32::MAX || id == 0 {
        return Err(denied("stage activation requires an active parent console"));
    }
    Ok(id)
}

fn logon(session: u32) -> io::Result<u64> {
    let mut data = null_mut();
    let mut bytes = 0;
    let status = unsafe {
        WTSQuerySessionInformationW(null_mut(), session, WTSSessionInfoEx, &mut data, &mut bytes)
    };
    let result = if status != 0 && !data.is_null() && bytes as usize >= size_of::<WTSINFOEXW>() {
        let info = unsafe { data.cast::<WTSINFOEXW>().read_unaligned() };
        if info.Level == 1 {
            let info = unsafe { info.Data.WTSInfoExLevel1 };
            (info.SessionId == session
                && info.LogonTime > 0
                && info.SessionState == WTSActive
                && info.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32)
                .then_some(info.LogonTime as u64)
        } else {
            None
        }
    } else {
        None
    };
    if !data.is_null() {
        unsafe { WTSFreeMemory(data.cast()) };
    }
    result.ok_or_else(|| denied("the owned child logon is unavailable"))
}

fn now() -> u64 {
    let mut time = FILETIME::default();
    unsafe { GetSystemTimeAsFileTime(&mut time) };
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}
