use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::{
    AdoptedWindow, AppOwnership, CooperativeHook, IsolatedProcess, ManagedProcess, WindowRestore,
    foreground_window, launch_display, launch_display_guarded, launch_display_with_startup,
    launch_isolated_guarded, order_windows, process_image, process_is_elevated, user_environment,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Executable(PathBuf),
    Association(OsString),
    Packaged(OsString),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eligibility {
    Hooked,
    BestEffort,
    IsolatedOnly(&'static str),
}

#[derive(Debug)]
pub enum LaunchError {
    Refused(&'static str),
    Forwarded,
    Invalid(String),
    System {
        operation: &'static str,
        source: io::Error,
    },
    Rollback {
        original: Box<Self>,
        rollback: Box<Self>,
    },
    Unsupported,
}

impl fmt::Display for LaunchError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(reason) => output.write_str(reason),
            Self::Forwarded => {
                output.write_str("the launcher exited and forwarded to another instance")
            }
            Self::Invalid(detail) => output.write_str(detail),
            Self::System { operation, source } => write!(output, "{operation}: {source}"),
            Self::Rollback { original, rollback } => write!(
                output,
                "{original}. Restoring containment failed: {rollback}"
            ),
            Self::Unsupported => output.write_str("native launching requires Windows"),
        }
    }
}

impl std::error::Error for LaunchError {}

#[cfg(any(windows, test))]
fn prepare_before_resume<T>(
    verify: &dyn Fn() -> Result<(), LaunchError>,
    prepare: impl FnOnce() -> Result<T, LaunchError>,
    resume: impl FnOnce() -> Result<(), LaunchError>,
) -> Result<T, LaunchError> {
    verify()?;
    let prepared = prepare()?;
    verify()?;
    resume()?;
    Ok(prepared)
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn suspended_launch_prepares_effects_before_resuming() {
        let order = RefCell::new(Vec::new());
        let effect = prepare_before_resume(
            &|| {
                order.borrow_mut().push("verify");
                Ok(())
            },
            || {
                order.borrow_mut().push("arm audio");
                Ok("armed attachment")
            },
            || {
                order.borrow_mut().push("resume");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(effect, "armed attachment");
        assert_eq!(*order.borrow(), ["verify", "arm audio", "verify", "resume"]);
    }

    #[test]
    fn refused_or_revoked_startup_never_resumes() {
        for revoke_after_arming in [false, true] {
            let revoked = Cell::new(false);
            let result = prepare_before_resume(
                &|| {
                    if revoked.get() {
                        return Err(LaunchError::Refused("launch cancelled"));
                    }
                    Ok(())
                },
                || {
                    if !revoke_after_arming {
                        return Err(LaunchError::Refused("audio subscription failed"));
                    }
                    revoked.set(true);
                    Ok(())
                },
                || panic!("invalid startup resumed the process"),
            );
            let reason = if revoke_after_arming {
                "launch cancelled"
            } else {
                "audio subscription failed"
            };
            assert!(matches!(result, Err(LaunchError::Refused(error)) if error == reason));
        }
    }

    #[test]
    fn failed_resume_drops_startup_effect_before_returning() {
        struct Attachment<'a>(&'a Cell<bool>);

        impl Drop for Attachment<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let dropped = Cell::new(false);
        let result = prepare_before_resume(
            &|| Ok(()),
            || Ok(Attachment(&dropped)),
            || Err(LaunchError::Refused("resume failed")),
        );
        assert!(matches!(result, Err(LaunchError::Refused("resume failed"))));
        assert!(dropped.get());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Monitor {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// Process creation FILETIME, in 100-nanosecond intervals since 1601.
    pub created_at: u64,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub hwnd: usize,
    pub pid: u32,
    pub birth: u64,
    pub title: String,
    pub bounds: Monitor,
    pub visible: bool,
    pub minimized: bool,
}

#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub args: Vec<OsString>,
    pub open: Vec<OsString>,
    pub cwd: PathBuf,
    pub eligibility: Eligibility,
    pub env: BTreeMap<OsString, OsString>,
    pub log: Option<PathBuf>,
    pub taskbar: bool,
    pub project_root: Option<PathBuf>,
}

/// The hook transport owns architecture checks, signature verification and acknowledgement.
pub trait Hook: Send + Sync {
    /// Recognize a verified, explicitly opted-in executable under its project root.
    fn eligible(&self, executable: &Path, project_root: &Path) -> Result<bool, LaunchError>;
    fn prepare(
        &self,
        executable: &Path,
        project_root: &Path,
        monitor: Monitor,
        taskbar: bool,
    ) -> Result<Box<dyn PreparedHook>, LaunchError>;
}

pub trait PreparedHook {
    /// Child command-read and acknowledgment-write pipe handles, in that order.
    fn inherited_handles(&self) -> [usize; 2];

    /// Close the parent's child endpoints, verify the suspended process, and send its request.
    /// The process handle is borrowed for this call.
    fn bind(
        self: Box<Self>,
        process: ProcessIdentity,
        process_handle: usize,
    ) -> Result<Box<dyn HookSession>, LaunchError>;
}

pub trait HookSession: Send {
    fn wait_ready(
        &mut self,
        verify: &dyn Fn() -> Result<(), LaunchError>,
    ) -> Result<(), LaunchError>;
    /// Wait for a correlated acknowledgment. Retries may await the original reply only
    /// after the release command has been sent.
    fn release(&mut self) -> Result<(), LaunchError>;
    /// An implementation that supports several monitors updates the hook's placement target here.
    fn move_to(&mut self, _: Monitor) -> Result<(), LaunchError> {
        Err(LaunchError::Refused(
            "this hook cannot change its target display",
        ))
    }
}

/// Backend effects such as audio are reverted in the same show transaction as window placement.
pub trait ReleaseEffects {
    fn release(&mut self) -> Result<(), LaunchError>;
    fn restore(&mut self) -> Result<(), LaunchError>;
}

pub fn resolve(
    target: &OsStr,
    cwd: &Path,
    caller_path: Option<&OsStr>,
) -> Result<Target, LaunchError> {
    #[cfg(windows)]
    return native::resolve(target, cwd, caller_path);
    #[cfg(not(windows))]
    {
        let _ = (target, cwd, caller_path);
        Err(LaunchError::Unsupported)
    }
}

pub fn classify(
    target: &Target,
    project_root: Option<&Path>,
    hook_allowed: bool,
    hook: Option<&dyn Hook>,
) -> Result<Eligibility, LaunchError> {
    match target {
        Target::Association(_) => Ok(Eligibility::IsolatedOnly(
            "associations require isolated mode",
        )),
        Target::Packaged(_) => Ok(Eligibility::IsolatedOnly(
            "packaged apps require isolated mode",
        )),
        Target::Executable(path) => {
            #[cfg(windows)]
            return match native::classify(path, project_root, hook_allowed, hook) {
                Err(LaunchError::Refused(reason)) => Ok(Eligibility::IsolatedOnly(reason)),
                result => result,
            };
            #[cfg(not(windows))]
            {
                let _ = (path, project_root, hook_allowed, hook);
                Err(LaunchError::Unsupported)
            }
        }
    }
}

pub fn project_root(cwd: &Path) -> Option<PathBuf> {
    cwd.canonicalize()
        .ok()?
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn association_and_package_routes_do_not_need_platform_apis() {
        for target in [
            Target::Association("https://example.com".into()),
            Target::Packaged("app".into()),
        ] {
            assert!(matches!(
                classify(&target, None, false, None),
                Ok(Eligibility::IsolatedOnly(_))
            ));
        }
    }
}
