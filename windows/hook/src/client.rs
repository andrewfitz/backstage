use std::{
    env,
    fs::OpenOptions,
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null_mut,
    thread::{self, ThreadId},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{
            FreeLibrary, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, HMODULE,
            SetHandleInformation,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_TYPE_PIPE, GetFileType, ReadFile, WriteFile,
        },
        System::{
            Environment::SetEnvironmentVariableW,
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Pipes::PeekNamedPipe,
        },
    },
    core::w,
};

use crate::{
    CHANNEL_ENV, RELEASE, exports, image,
    process::{self, check},
    wire::{Machine, Phase, REQUEST_LEN, RESPONSE_LEN, Request, Response},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A fixture-owned, GUI-thread-only connection to its launch controller.
pub struct FixtureHook {
    _module: Module,
    command: OwnedHandle,
    acknowledgment: OwnedHandle,
    release: exports::Release,
    request: Request,
    thread: ThreadId,
    released: bool,
    // A release is irreversible once the native hook has accepted it.  If
    // writing its acknowledgement fails, keep the connection terminal rather
    // than allowing a later poll to treat the fixture as still armed.
    poisoned: bool,
}

impl FixtureHook {
    /// Starts the cooperative hook before the fixture creates any window on this thread.
    /// For direct fixture runs without the launcher capability, returns `Ok(None)`.
    pub fn from_inherited_channel() -> io::Result<Option<Self>> {
        let Some(value) = env::var_os(CHANNEL_ENV) else {
            return Ok(None);
        };
        // Do not pass either the channel setting or its live handles to fixture descendants.
        check(unsafe { SetEnvironmentVariableW(w!("BACKSTAGE_FIXTURE_HOOK_V1"), null_mut()) })?;
        let identity = process::current_identity()?;
        let (command, acknowledgment) =
            inherited_endpoints(value.to_str().ok_or_else(invalid_channel)?)?;
        let mut bytes = [0_u8; REQUEST_LEN];
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            let available = bytes_available(&command)?;
            if available >= REQUEST_LEN as u32 {
                if available != REQUEST_LEN as u32 {
                    return Err(invalid_channel());
                }
                read(&command, &mut bytes)?;
                break;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "fixture hook request timed out",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }

        let request = Request::decode(&bytes).map_err(io::Error::other)?;
        request
            .validate_identity(identity.pid, identity.machine, identity.birth)
            .map_err(io::Error::other)?;
        let module = Module::load(identity.machine)?;
        let (start, release) = module.functions()?;
        let mut ready = [0_u8; RESPONSE_LEN];
        status(unsafe {
            start(
                bytes.as_ptr(),
                REQUEST_LEN as u32,
                ready.as_mut_ptr(),
                RESPONSE_LEN as u32,
            )
        })?;
        let connection = Self {
            _module: module,
            command,
            acknowledgment,
            release,
            request,
            thread: thread::current().id(),
            released: false,
            poisoned: false,
        };
        if let Err(error) = connection.acknowledge(&ready, Phase::Ready) {
            let _ = connection.release_hook();
            return Err(error);
        }
        Ok(Some(connection))
    }

    /// Poll from the same GUI thread's message loop. Returns `true` after release.
    pub fn poll_release(&mut self) -> io::Result<bool> {
        if thread::current().id() != self.thread {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "release must run on the fixture GUI thread",
            ));
        }
        if self.released {
            return Ok(true);
        }
        if self.poisoned {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "fixture hook release acknowledgement failed",
            ));
        }
        match bytes_available(&self.command)? {
            0 => Ok(false),
            1 => {
                let mut opcode = [0];
                read(&self.command, &mut opcode)?;
                if opcode[0] != RELEASE {
                    return Err(invalid_channel());
                }
                let response = match self.release_hook() {
                    Ok(response) => response,
                    Err(error) => {
                        self.poisoned = true;
                        return Err(error);
                    }
                };
                if let Err(error) = self.acknowledge(&response, Phase::Released) {
                    self.poisoned = true;
                    return Err(error);
                }
                self.released = true;
                Ok(true)
            }
            _ => Err(invalid_channel()),
        }
    }

    fn release_hook(&self) -> io::Result<[u8; RESPONSE_LEN]> {
        let mut response = [0_u8; RESPONSE_LEN];
        status(unsafe { (self.release)(response.as_mut_ptr(), RESPONSE_LEN as u32) })?;
        Ok(response)
    }

    fn acknowledge(&self, bytes: &[u8; RESPONSE_LEN], phase: Phase) -> io::Result<()> {
        let response = Response::decode(bytes).map_err(io::Error::other)?;
        response
            .correlate(&self.request, phase)
            .map_err(io::Error::other)?;
        let mut written = 0;
        check(unsafe {
            WriteFile(
                self.acknowledgment.as_raw_handle(),
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                null_mut(),
            )
        })?;
        if written != bytes.len() as u32 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "partial fixture hook acknowledgment",
            ));
        }
        Ok(())
    }
}

fn inherited_endpoints(value: &str) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let parse = |text: &str| {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid_channel());
        }
        usize::from_str_radix(text, 16)
            .ok()
            .filter(|&value| value != 0 && value != usize::MAX)
            .map(|value| value as HANDLE)
            .ok_or_else(invalid_channel)
    };
    let (read, write) = value.split_once(':').ok_or_else(invalid_channel)?;
    let command = parse(read)?;
    let acknowledgment = parse(write)?;
    if command == acknowledgment {
        return Err(invalid_channel());
    }
    for handle in [command, acknowledgment] {
        let mut flags = 0;
        check(unsafe { GetHandleInformation(handle, &mut flags) })?;
        if flags & HANDLE_FLAG_INHERIT == 0 || unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
            return Err(invalid_channel());
        }
    }
    let command = unsafe { OwnedHandle::from_raw_handle(command) };
    let acknowledgment = unsafe { OwnedHandle::from_raw_handle(acknowledgment) };
    for handle in [&command, &acknowledgment] {
        check(unsafe { SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) })?;
    }
    Ok((command, acknowledgment))
}

fn bytes_available(pipe: &OwnedHandle) -> io::Result<u32> {
    let mut available = 0;
    check(unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    })?;
    Ok(available)
}

fn read(pipe: &OwnedHandle, bytes: &mut [u8]) -> io::Result<()> {
    let mut read = 0;
    check(unsafe {
        ReadFile(
            pipe.as_raw_handle(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            &mut read,
            null_mut(),
        )
    })?;
    if read != bytes.len() as u32 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "partial fixture hook request",
        ));
    }
    Ok(())
}

fn invalid_channel() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid fixture hook channel")
}

fn status(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

struct Module(HMODULE);

impl Module {
    fn load(machine: Machine) -> io::Result<Self> {
        let path = env::current_exe()?.with_file_name("backstage_fixture_hook.dll");
        let mut image_file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        if image_file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "fixture hook DLL cannot be a reparse point",
            ));
        }
        image::verify_dll(&mut image_file, machine)?;
        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let module =
            unsafe { LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(module))
        }
    }

    fn functions(&self) -> io::Result<(exports::Start, exports::Release)> {
        let start =
            unsafe { GetProcAddress(self.0, c"BackstageFixtureHookStartV1".as_ptr().cast()) }
                .ok_or_else(io::Error::last_os_error)?;
        let release =
            unsafe { GetProcAddress(self.0, c"BackstageFixtureHookReleaseV1".as_ptr().cast()) }
                .ok_or_else(io::Error::last_os_error)?;
        Ok(unsafe {
            (
                std::mem::transmute::<unsafe extern "system" fn() -> isize, exports::Start>(start),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, exports::Release>(
                    release,
                ),
            )
        })
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}
