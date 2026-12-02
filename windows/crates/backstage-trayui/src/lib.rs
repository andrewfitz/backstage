//! Notification-area UI and the portable model used by `__tray-render`.

#[cfg(any(test, all(windows, feature = "native")))]
mod geometry;
#[cfg(all(windows, feature = "native"))]
mod icon;
mod model;
#[cfg(all(windows, feature = "native"))]
mod native;
#[cfg(all(windows, feature = "native"))]
mod panel;
#[cfg(all(windows, feature = "native"))]
mod preview;

pub use model::{AppMenu, MenuItem, MenuModel, PreviewKind, SettingsMenu, menu_model};
#[cfg(all(windows, feature = "native"))]
pub use native::run;
