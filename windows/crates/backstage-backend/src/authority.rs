//! Exact identities and revalidation used at provider call boundaries.

use crate::BackendResult;

pub use backstage_core::session::ProcessIdentity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowIdentity {
    pub hwnd: u64,
    pub process: ProcessIdentity,
}

pub trait ProcessAuthority: Send + Sync {
    fn check_process(&self, process: ProcessIdentity) -> BackendResult<()>;
}

pub trait OperationAuthority: ProcessAuthority {
    fn check_window(&self, window: WindowIdentity) -> BackendResult<()>;
    fn check_display(&self) -> BackendResult<DisplayBounds>;
    fn check_snapshot(&self) -> BackendResult<()>;
}
