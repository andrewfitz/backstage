#![cfg(windows)]

use std::{ffi::OsStr, iter::once, os::windows::ffi::OsStrExt};

use windows::Win32::{
    Foundation::{FILETIME, HANDLE},
    System::{Performance::QueryPerformanceCounter, Threading::GetProcessTimes},
    UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
};

pub const CLASS_NAME: &str = "Backstage.LaunchProbe.Fixture";
pub const FIXTURE_NAME: &str = "backstage-launch-fixture.exe";
pub const TITLE_PREFIX: &str = "Backstage E10 ";

pub fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(once(0)).collect()
}

pub fn qpc() -> windows::core::Result<i64> {
    let mut ticks = 0;
    unsafe { QueryPerformanceCounter(&mut ticks)? };
    Ok(ticks)
}

pub fn process_birth(process: HANDLE) -> windows::core::Result<u64> {
    let mut times = [FILETIME::default(); 4];
    let [birth, exit, kernel, user] = &mut times;
    unsafe { GetProcessTimes(process, birth, exit, kernel, user)? };
    Ok((u64::from(birth.dwHighDateTime) << 32) | u64::from(birth.dwLowDateTime))
}

pub fn set_dpi() -> windows::core::Result<()> {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
}
