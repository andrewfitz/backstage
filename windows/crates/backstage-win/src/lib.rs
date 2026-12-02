//! Shared Windows platform requirements.

/// Windows 11 24H2 is the oldest supported release.
pub const MINIMUM_WINDOWS_BUILD: u32 = 26_100;

pub const X64_TARGET: &str = "x86_64-pc-windows-msvc";
pub const ARM64_TARGET: &str = "aarch64-pc-windows-msvc";
