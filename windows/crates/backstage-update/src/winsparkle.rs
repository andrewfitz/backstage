//! WinSparkle owns the download while its installer callback is on the stack.

use std::ffi::{CStr, CString, OsString, c_char, c_int};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr;

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

use crate::sparkle_session::{REJECTED, Session};
use crate::{Architecture, PreparedUpdate, RELEASE_PUBLIC_KEY, Result, Staged, read_bounded_file};

const FEED: &CStr = c"https://andrewfitz.github.io/backstage/appcast-windows.xml";
const MAX_DLL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_WINDOWS_PATH: usize = 32767;
static SESSION: Session = Session::new();

type NoArgs = unsafe extern "C" fn();
type Notice = extern "C" fn();
type SetNotice = unsafe extern "C" fn(Notice);
type InstallerCallback = unsafe extern "C" fn(*const u16) -> c_int;

pub fn manual_stage(update: PreparedUpdate, architecture: Architecture) -> Result<Staged> {
    let pin = match architecture {
        Architecture::X64 => option_env!("BACKSTAGE_WINSPARKLE_X64_SHA256"),
        Architecture::Arm64 => option_env!("BACKSTAGE_WINSPARKLE_ARM64_SHA256"),
    }
    .ok_or("this updater build lacks a qualified native WinSparkle DLL pin")?;
    let library = Library::open(pin, architecture)?;
    let stop = unsafe { fns!(library, "win_sparkle_cleanup", NoArgs)? };
    let check = unsafe { fns!(library, "win_sparkle_check_update_with_ui", NoArgs)? };
    let start = unsafe { fns!(library, "win_sparkle_init", NoArgs)? };
    let set_automatic = unsafe {
        fns!(
            library,
            "win_sparkle_set_automatic_check_for_updates",
            unsafe extern "C" fn(c_int)
        )?
    };
    let set_key = unsafe {
        fns!(
            library,
            "win_sparkle_set_eddsa_public_key",
            unsafe extern "C" fn(*const c_char) -> c_int
        )?
    };
    let set_feed = unsafe {
        fns!(
            library,
            "win_sparkle_set_appcast_url",
            unsafe extern "C" fn(*const c_char)
        )?
    };
    let set_details = unsafe {
        fns!(
            library,
            "win_sparkle_set_app_details",
            unsafe extern "C" fn(*const u16, *const u16, *const u16)
        )?
    };
    let set_installer = unsafe {
        fns!(
            library,
            "win_sparkle_set_user_run_installer_callback",
            unsafe extern "C" fn(InstallerCallback)
        )?
    };
    let set_error = unsafe { fns!(library, "win_sparkle_set_error_callback", SetNotice)? };
    let set_dismissed = unsafe {
        fns!(
            library,
            "win_sparkle_set_update_dismissed_callback",
            SetNotice
        )?
    };
    let set_no_update = unsafe {
        fns!(
            library,
            "win_sparkle_set_did_not_find_update_callback",
            SetNotice
        )?
    };
    let set_registry = unsafe {
        fns!(
            library,
            "win_sparkle_set_registry_path",
            unsafe extern "C" fn(*const c_char)
        )?
    };

    let key = CString::new(RELEASE_PUBLIC_KEY)?;
    let name = wide("Backstage");
    let version = wide(env!("CARGO_PKG_VERSION"));
    unsafe {
        set_registry(c"Software\\Backstage\\StagingUpdates".as_ptr());
        set_automatic(0);
        set_details(name.as_ptr(), name.as_ptr(), version.as_ptr());
        set_feed(FEED.as_ptr());
        if set_key(key.as_ptr()) != 1 {
            return Err("WinSparkle rejected the pinned Sparkle public key".into());
        }
    }

    let result = SESSION.begin(update)?;
    unsafe {
        // Install the no-fallback callback before initialization can start workers.
        set_installer(installer);
        set_error(on_error);
        set_dismissed(on_dismissed);
        set_no_update(on_no_update);
        start();
        check();
    }
    let outcome = result.recv();
    // Keep callbacks, borrowed strings and the pinned DLL alive until cleanup has
    // stopped the updater's threads. No callback waits on the main thread.
    unsafe { stop() };
    outcome?.map_err(Into::into)
}

macro_rules! fns {
    ($library:expr, $name:literal, $signature:ty) => {{
        $library
            .symbol(CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes())?)
            .map(|address| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $signature>(address)
            })
    }};
}
use fns;

extern "C" fn on_error() {
    SESSION.error("WinSparkle reported an update error");
}

extern "C" fn on_dismissed() {
    SESSION.error("WinSparkle update was dismissed");
}

extern "C" fn on_no_update() {
    SESSION.error("WinSparkle did not offer an update");
}

unsafe extern "C" fn installer(raw_path: *const u16) -> c_int {
    // WinSparkle promises a readable, NUL-terminated UTF-16 path for this call.
    std::panic::catch_unwind(|| {
        if raw_path.is_null() {
            return SESSION.error("WinSparkle did not supply a download path");
        }
        for length in 0..MAX_WINDOWS_PATH {
            if unsafe { *raw_path.add(length) } == 0 {
                let units = unsafe { std::slice::from_raw_parts(raw_path, length) };
                let path = PathBuf::from(OsString::from_wide(units));
                if !is_local_absolute(&path) {
                    return SESSION.error("WinSparkle download path must be local and absolute");
                }
                return SESSION.installer(&path);
            }
        }
        SESSION.error("WinSparkle download path exceeds the Windows path limit")
    })
    .unwrap_or(REJECTED)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn is_local_absolute(path: &Path) -> bool {
    path.is_absolute()
        && matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
}

struct Library {
    handle: HMODULE,
    _file: File,
    _directories: Vec<File>,
}

impl Library {
    fn open(expected: &str, architecture: Architecture) -> Result<Self> {
        if (cfg!(target_arch = "aarch64") && architecture != Architecture::Arm64)
            || (cfg!(target_arch = "x86_64") && architecture != Architecture::X64)
        {
            return Err("run the native Backstage updater to load native WinSparkle".into());
        }
        let executable = std::env::current_exe()?.canonicalize()?;
        let directory = executable.parent().ok_or("updater directory unavailable")?;
        if !is_local_absolute(directory) {
            return Err("WinSparkle must be installed beside the updater on a local drive".into());
        }
        // Pin the path from its volume root down before opening the DLL.
        let mut directories = Vec::new();
        for ancestor in directory.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if !ancestor.is_absolute() {
                continue;
            }
            let handle = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(ancestor)?;
            if handle.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err("WinSparkle directory path contains a reparse point".into());
            }
            directories.push(handle);
        }
        let path = directory.join("WinSparkle.dll");
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("WinSparkle DLL must be an ordinary file".into());
        }
        let bytes = read_bounded_file(&file, &path, MAX_DLL_BYTES)?;
        if format!("{:x}", Sha256::digest(&bytes)) != expected {
            return Err("WinSparkle DLL SHA-256 does not match the build pin".into());
        }
        crate::validate_pe(&bytes, architecture, true)
            .map_err(|error| format!("invalid native WinSparkle DLL image: {error}"))?;
        let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let handle =
            unsafe { LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if handle.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self {
            handle,
            _file: file,
            _directories: directories,
        })
    }

    fn symbol(&self, name: &CStr) -> Result<unsafe extern "system" fn() -> isize> {
        unsafe { GetProcAddress(self.handle, name.as_ptr().cast()) }
            .ok_or_else(|| format!("WinSparkle DLL lacks {}", name.to_string_lossy()).into())
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.handle) };
    }
}
