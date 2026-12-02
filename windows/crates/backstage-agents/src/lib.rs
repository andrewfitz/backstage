//! Windows agent hooks and per-user integration files.

mod classifier;
mod hook;
mod install;
mod resolution;

pub use classifier::{Executable, Shell, classify, classify_argv};
pub use hook::{HookReply, Host, read_classifier_fixture, read_hook_input, run_hook};
pub use install::{Agent, InstallError, install, uninstall};
pub use resolution::classify_native;

pub const SKILL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../spec/skill/windows.md"
));
