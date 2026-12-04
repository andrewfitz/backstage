use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HANDLE},
    Security::{GetTokenInformation, TOKEN_QUERY, TokenElevation},
    System::{
        JobObjects::IsProcessInJob,
        Performance::QueryPerformanceCounter,
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{
            GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, IsWow64Process2,
            OpenProcessToken,
        },
    },
};

use crate::wire::Machine;

#[derive(Clone, Copy)]
pub(crate) struct Identity {
    pub(crate) pid: u32,
    pub(crate) birth: u64,
    pub(crate) machine: Machine,
}

pub(crate) fn current_identity() -> io::Result<Identity> {
    let process = unsafe { GetCurrentProcess() };
    let pid = unsafe { GetCurrentProcessId() };
    let mut session = 0;
    check(unsafe { ProcessIdToSessionId(pid, &mut session) })?;
    let mut in_job = 0;
    check(unsafe { IsProcessInJob(process, null_mut(), &mut in_job) })?;
    if session == 0 || in_job == 0 || elevated(process)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "fixture hook requires an unelevated interactive job member",
        ));
    }

    let mut process_machine = 0;
    let mut native_machine = 0;
    check(unsafe { IsWow64Process2(process, &mut process_machine, &mut native_machine) })?;
    #[cfg(not(feature = "abi-fixture-matrix"))]
    let machine = Machine::from_windows_machines(process_machine, native_machine)
        .ok()
        .filter(|machine| Some(*machine) == compiled_machine())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "fixture hook requires matching native x64 or ARM64",
            )
        })?;
    #[cfg(feature = "abi-fixture-matrix")]
    let machine = {
        let machine = Machine::compiled_fixture()
            .filter(|machine| machine.fixture_abi_matches(process_machine, native_machine))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "fixture execution ABI differs")
            })?;
        let mut executable = std::fs::File::open(std::env::current_exe()?)?;
        crate::image::verify_fixture_exe(&mut executable, machine)?;
        machine
    };

    let mut birth = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    check(unsafe { GetProcessTimes(process, &mut birth, &mut exit, &mut kernel, &mut user) })?;
    let birth = u64::from(birth.dwHighDateTime) << 32 | u64::from(birth.dwLowDateTime);
    Ok(Identity {
        pid,
        birth,
        machine,
    })
}

#[cfg(not(feature = "abi-fixture-matrix"))]
fn compiled_machine() -> Option<Machine> {
    if cfg!(target_arch = "x86_64") {
        Some(Machine::X64)
    } else if cfg!(target_arch = "aarch64") {
        Some(Machine::Arm64)
    } else {
        None
    }
}

fn elevated(process: HANDLE) -> io::Result<bool> {
    let mut token = null_mut();
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = 0_u32;
    let mut len = 0;
    check(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<u32>() as u32,
            &mut len,
        )
    })?;
    Ok(elevation != 0)
}

pub(crate) fn qpc() -> io::Result<u64> {
    let mut ticks = 0;
    check(unsafe { QueryPerformanceCounter(&mut ticks) })?;
    u64::try_from(ticks)
        .ok()
        .filter(|&ticks| ticks != 0)
        .ok_or_else(|| io::Error::other("invalid performance counter"))
}

pub(crate) fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
