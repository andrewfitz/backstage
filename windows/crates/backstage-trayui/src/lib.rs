//! Notification-area UI and the portable model used by `__tray-render`.

#[cfg(windows)]
mod icon;
mod model;
#[cfg(windows)]
mod native;
#[cfg(windows)]
mod panel;
#[cfg(windows)]
mod preview;

pub use model::{AppMenu, MenuItem, MenuModel, PreviewKind, SettingsMenu, menu_model};
#[cfg(windows)]
pub use native::run;
