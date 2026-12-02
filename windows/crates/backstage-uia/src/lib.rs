//! UI Automation for explicitly authorized application windows.

use backstage_launch::Window;
use serde::Serialize;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod native;
#[cfg(any(windows, test))]
mod search;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Unauthorized,
    StaleReference,
    Timeout,
    DeliveryUnknown,
    NeedsRealInput,
    NotFound,
    InvalidAction,
    InvalidMenuPath,
    Provider(i32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("UI Automation is unavailable"),
            Self::Unauthorized => f.write_str("window is no longer authorized"),
            Self::StaleReference => f.write_str("stale or invalid element reference"),
            Self::Timeout => f.write_str("UI Automation timed out"),
            Self::DeliveryUnknown => f.write_str("UI Automation action delivery is unknown"),
            Self::NeedsRealInput => f.write_str("element requires real input"),
            Self::NotFound => f.write_str("no matching accessibility element"),
            Self::InvalidAction => f.write_str("unknown accessibility action"),
            Self::InvalidMenuPath => f.write_str("invalid or ambiguous menu path"),
            Self::Provider(code) => write!(f, "UI Automation failed ({code:#010x})"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Debug, Serialize)]
pub struct Node {
    #[serde(rename = "ref")]
    pub reference: String,
    pub role: String,
    pub name: String,
    pub description: String,
    pub identifier: String,
    pub value: Option<String>,
    pub bounds: Bounds,
    pub password: bool,
    pub enabled: bool,
    pub focused: bool,
    pub actions: Vec<&'static str>,
    pub children: Vec<Node>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Confirmed,
    /// Screen coordinates for the caller's scoped posted-input fallback.
    ClickAt {
        x: i32,
        y: i32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Confirmed,
    Queued,
}

type Authority<'a> = &'a dyn Fn(&Window) -> bool;

/// Share one instance across the daemon. The Windows COM client lives on its own MTA thread.
pub struct Uia {
    #[cfg(windows)]
    worker: Option<native::Worker>,
}

impl Default for Uia {
    fn default() -> Self {
        Self::new()
    }
}

impl Uia {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            worker: native::Worker::start().ok(),
        }
    }

    pub fn tree(
        &self,
        window: &Window,
        authority: Authority<'_>,
        depth: Option<usize>,
    ) -> Result<Node, Error> {
        self.run(
            window,
            authority,
            Request::Tree(depth),
            LIMIT,
            |response| match response {
                Response::Node(node) => Some(node),
                _ => None,
            },
        )
    }

    pub fn find(
        &self,
        window: &Window,
        authority: Authority<'_>,
        role: Option<&str>,
        text: Option<&str>,
    ) -> Result<Vec<Node>, Error> {
        self.find_with_budget(window, authority, role, text, LIMIT)
    }

    /// Search one owned window within the caller’s remaining budget, capped at two seconds.
    pub fn find_with_budget(
        &self,
        window: &Window,
        authority: Authority<'_>,
        role: Option<&str>,
        text: Option<&str>,
        budget: Duration,
    ) -> Result<Vec<Node>, Error> {
        self.run(
            window,
            authority,
            Request::Find(role.map(str::to_owned), text.map(str::to_owned)),
            budget.min(LIMIT),
            |response| match response {
                Response::Matches(nodes) => Some(nodes),
                _ => None,
            },
        )
    }

    pub fn wait(
        &self,
        window: &Window,
        authority: Authority<'_>,
        role: Option<&str>,
        text: Option<&str>,
        timeout: Duration,
        gone: bool,
    ) -> Result<Vec<Node>, Error> {
        let start = Instant::now();
        loop {
            let budget = LIMIT.min(timeout.saturating_sub(start.elapsed()));
            if budget.is_zero() {
                return Err(Error::Timeout);
            }
            let matches = self.find_with_budget(window, authority, role, text, budget)?;
            if matches.is_empty() == gone {
                return Ok(matches);
            }
            std::thread::sleep(
                Duration::from_millis(100).min(timeout.saturating_sub(start.elapsed())),
            );
        }
    }

    pub fn press(
        &self,
        window: &Window,
        authority: Authority<'_>,
        reference: &str,
    ) -> Result<Press, Error> {
        self.run(
            window,
            authority,
            Request::Press(reference.into()),
            LIMIT,
            |response| match response {
                Response::Press(press) => Some(press),
                _ => None,
            },
        )
    }

    pub fn set(
        &self,
        window: &Window,
        authority: Authority<'_>,
        reference: &str,
        value: &str,
    ) -> Result<(), Error> {
        self.unit(
            window,
            authority,
            Request::Set(reference.into(), value.into()),
        )
    }

    pub fn focus(
        &self,
        window: &Window,
        authority: Authority<'_>,
        reference: &str,
    ) -> Result<(), Error> {
        self.unit(
            window,
            authority,
            Request::Action(reference.into(), "focus".into()),
        )
    }

    pub fn action(
        &self,
        window: &Window,
        authority: Authority<'_>,
        reference: &str,
        name: &str,
    ) -> Result<(), Error> {
        self.unit(
            window,
            authority,
            Request::Action(reference.into(), name.into()),
        )
    }

    pub fn menu(
        &self,
        window: &Window,
        authority: Authority<'_>,
        path: &str,
    ) -> Result<Delivery, Error> {
        self.run(
            window,
            authority,
            Request::Menu(path.into()),
            LIMIT,
            |response| match response {
                Response::Menu(delivery) => Some(delivery),
                _ => None,
            },
        )
    }

    fn unit(
        &self,
        window: &Window,
        authority: Authority<'_>,
        request: Request,
    ) -> Result<(), Error> {
        self.run(
            window,
            authority,
            request,
            LIMIT,
            |response| match response {
                Response::Unit => Some(()),
                _ => None,
            },
        )
    }

    fn run<T>(
        &self,
        window: &Window,
        authority: Authority<'_>,
        request: Request,
        budget: Duration,
        decode: impl FnOnce(Response) -> Option<T>,
    ) -> Result<T, Error> {
        #[cfg(windows)]
        {
            let worker = self.worker.as_ref().ok_or(Error::Unavailable)?;
            decode(worker.run(window, authority, request, budget)?).ok_or(Error::Unavailable)
        }
        #[cfg(not(windows))]
        {
            let _ = (window, authority, request, budget, decode);
            Err(Error::Unavailable)
        }
    }
}

/// Extract the top-level window from a reference for routing to an authorized window.
pub fn reference_window(reference: &str) -> Option<usize> {
    let (window, _) = reference.strip_prefix('w')?.split_once('.')?;
    window.parse::<usize>().ok().filter(|window| *window != 0)
}

#[cfg(any(windows, test))]
fn format_reference(hwnd: usize, path: &[usize], birth: u64, runtime_id: &str) -> String {
    let path = if path.is_empty() {
        "root".to_string()
    } else {
        path.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(".")
    };
    format!("w{hwnd}.{path}@{birth:x}:{runtime_id}")
}

const LIMIT: Duration = Duration::from_secs(2);

#[cfg_attr(not(windows), allow(dead_code))]
enum Request {
    Tree(Option<usize>),
    Find(Option<String>, Option<String>),
    Press(String),
    Set(String, String),
    Action(String, String),
    Menu(String),
}

#[cfg_attr(not(windows), allow(dead_code))]
enum Response {
    Node(Node),
    Matches(Vec<Node>),
    Press(Press),
    Menu(Delivery),
    Unit,
}

#[cfg(test)]
mod tests {
    use super::{format_reference, reference_window};

    #[test]
    fn routes_element_ref_using_the_decimal_window_prefix() {
        let reference = format_reference(0x1234, &[0, 2], 0xabcdef, "2a-1234");
        assert_eq!(reference, "w4660.0.2@abcdef:2a-1234");
        assert_eq!(reference_window(&reference), Some(0x1234));
        assert_eq!(reference_window("w12ab.root@abcdef:2a-1234"), None);
    }
}
