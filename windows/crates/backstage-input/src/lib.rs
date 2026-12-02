//! Window-scoped input for display mode. The caller supplies live authorization
//! and measured support for the selected application and operation.

use backstage_launch::{Monitor, Window};
use std::{fmt, io};

#[cfg(windows)]
mod native;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Click,
    RightClick,
    DoubleClick,
    DoubleRightClick,
    Hover,
    Drag,
    Scroll,
    Type,
    Key,
}

/// Pointer coordinates are physical pixels relative to the hidden monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action<'a> {
    Click {
        at: Point,
        right: bool,
        double: bool,
    },
    Hover {
        at: Point,
    },
    Drag {
        from: Point,
        to: Point,
        steps: u32,
    },
    /// Deltas are signed Win32 wheel units (120 units per detent).
    Scroll {
        at: Point,
        dx: i16,
        dy: i16,
    },
    /// The optional HWND selects a native control resolved by the caller.
    /// Otherwise the selected window's GUI thread must have an eligible focus.
    Type {
        text: &'a str,
        target: Option<usize>,
    },
    /// A single Win32 virtual key. Shortcuts involving modifiers need real input.
    Key {
        key: u16,
        target: Option<usize>,
    },
    /// A sequence of up to 128 ordinary single-key presses.
    Keys {
        keys: &'a [u16],
        target: Option<usize>,
    },
}

impl Action<'_> {
    pub fn operation(self) -> Operation {
        match self {
            Self::Click {
                right: false,
                double: false,
                ..
            } => Operation::Click,
            Self::Click {
                right: true,
                double: false,
                ..
            } => Operation::RightClick,
            Self::Click {
                right: false,
                double: true,
                ..
            } => Operation::DoubleClick,
            Self::Click {
                right: true,
                double: true,
                ..
            } => Operation::DoubleRightClick,
            Self::Hover { .. } => Operation::Hover,
            Self::Drag { .. } => Operation::Drag,
            Self::Scroll { .. } => Operation::Scroll,
            Self::Type { .. } => Operation::Type,
            Self::Key { .. } | Self::Keys { .. } => Operation::Key,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Windows accepted all messages into the recipient's queue.
    Queued,
    /// Only part of the action queued. Do not retry automatically.
    Unknown,
}

#[derive(Debug)]
pub enum InputError {
    NeedsRealInput,
    TargetChanged,
    InvalidCoordinates,
    PostFailed(io::Error),
    UnsupportedPlatform,
}

impl fmt::Display for InputError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NeedsRealInput => output.write_str("this action needs real input"),
            Self::TargetChanged => {
                output.write_str("the window is no longer authorized and contained")
            }
            Self::InvalidCoordinates => {
                output.write_str("invalid pointer coordinates or drag steps")
            }
            Self::PostFailed(error) => {
                write!(output, "could not queue the window message: {error}")
            }
            Self::UnsupportedPlatform => output.write_str("posted window input requires Windows"),
        }
    }
}

impl std::error::Error for InputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PostFailed(error) => Some(error),
            _ => None,
        }
    }
}

/// Checks whether a virtual key can be expressed as an ordinary posted key
/// press. On Windows this also checks the current keyboard layout's scan code.
pub fn validate_key(key: u16) -> Result<(), InputError> {
    if !ordinary_key(key) {
        return Err(InputError::NeedsRealInput);
    }
    #[cfg(windows)]
    native::key_parameters(key)?;
    Ok(())
}

fn ordinary_key(key: u16) -> bool {
    matches!(
        key,
        0x08 | 0x09 | 0x0c | 0x0d | 0x1b | 0x20..=0x28 | 0x2d..=0x2e |
        0x30..=0x39 | 0x41..=0x5a | 0x60..=0x87 | 0xba..=0xc0 | 0xdb..=0xde | 0xe2
    )
}

#[cfg(any(windows, test))]
struct PostSequence<'a> {
    operation: Operation,
    authorize: &'a dyn Fn(&Window) -> bool,
    support: &'a dyn Fn(&Window, Operation) -> bool,
    posted: bool,
}

#[cfg(any(windows, test))]
impl PostSequence<'_> {
    fn check(&self, live: &Window) -> Result<(), InputError> {
        if !(self.authorize)(live) {
            return Err(InputError::TargetChanged);
        }
        if !(self.support)(live, self.operation) {
            return Err(InputError::NeedsRealInput);
        }
        Ok(())
    }

    fn post(
        &mut self,
        live: &Window,
        send: impl FnOnce() -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        self.check(live)?;
        send()?;
        self.posted = true;
        Ok(())
    }

    fn finish(&self, result: Result<(), InputError>) -> Result<Delivery, InputError> {
        match result {
            Ok(()) => Ok(Delivery::Queued),
            Err(_) if self.posted => Ok(Delivery::Unknown),
            Err(error) => Err(error),
        }
    }
}

/// Queues measured, supported actions while the caller holds its containment
/// transaction. Both callbacks receive the same freshly verified top-level
/// window before dispatch and immediately before each post. The support
/// callback may also consult the requested action to distinguish encodings,
/// scroll axes or other variants. Native recipients must remain in the same
/// process as the selected top-level window.
pub fn perform(
    window: &Window,
    monitor: Monitor,
    authorize: &dyn Fn(&Window) -> bool,
    support: &dyn Fn(&Window, Operation) -> bool,
    action: Action<'_>,
) -> Result<Delivery, InputError> {
    #[cfg(windows)]
    return native::perform(window, monitor, authorize, support, action);
    #[cfg(not(windows))]
    {
        let _ = (window, monitor, authorize, support, action);
        Err(InputError::UnsupportedPlatform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_click_support_does_not_enable_other_clicks() {
        let at = Point { x: 1, y: 2 };
        for (right, double, expected) in [
            (false, false, Operation::Click),
            (true, false, Operation::RightClick),
            (false, true, Operation::DoubleClick),
            (true, true, Operation::DoubleRightClick),
        ] {
            let action = Action::Click { at, right, double };
            assert_eq!(action.operation(), expected);
        }
    }

    fn snapshot(title: &str) -> Window {
        Window {
            hwnd: 0,
            pid: 0,
            birth: 0,
            title: title.into(),
            bounds: Monitor {
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            },
            visible: false,
            minimized: false,
        }
    }

    #[test]
    fn support_revocation_aborts_later_posts_and_reports_unknown() {
        use std::cell::Cell;
        let count = Cell::new(0);
        let support = |live: &Window, operation| {
            assert_eq!(operation, Operation::Click);
            live.title == "Measured fixture"
        };
        let mut sequence = PostSequence {
            operation: Operation::Click,
            authorize: &|_| true,
            support: &support,
            posted: false,
        };
        let unsupported = snapshot("Different title");
        let denied = sequence.post(&unsupported, || panic!("unsupported message"));
        assert!(matches!(
            sequence.finish(denied),
            Err(InputError::NeedsRealInput)
        ));

        sequence
            .post(&snapshot("Measured fixture"), || {
                count.set(count.get() + 1);
                Ok(())
            })
            .unwrap();
        let revoked = sequence.post(&unsupported, || panic!("revoked message"));
        assert!(matches!(sequence.finish(revoked), Ok(Delivery::Unknown)));
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn key_validation_refuses_modifiers_and_reserved_codes() {
        for code in [0, 1, 0x0a, 0x10, 0x11, 0x12, 0x14, 0x5b, 0xa2, 0xff] {
            assert!(matches!(
                validate_key(code),
                Err(InputError::NeedsRealInput)
            ));
        }
        for code in [0x08, 0x0d, 0x25, 0x30, 0x41, 0x70] {
            assert!(validate_key(code).is_ok());
        }
    }
}
