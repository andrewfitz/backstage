//! Cooperative window placement for Backstage's opt-in developer fixtures.

pub mod wire;

#[cfg(windows)]
mod client;
#[cfg(windows)]
mod exports;
#[cfg(any(windows, test))]
mod image;
#[cfg(windows)]
mod lifecycle;
#[cfg(windows)]
mod process;

#[cfg(windows)]
pub use client::FixtureHook;

#[cfg(all(windows, feature = "abi-fixture-matrix"))]
#[doc(hidden)]
pub use image::verify_fixture_exe;

pub const CHANNEL_ENV: &str = "BACKSTAGE_FIXTURE_HOOK_V1";
pub const RELEASE: u8 = 1;
