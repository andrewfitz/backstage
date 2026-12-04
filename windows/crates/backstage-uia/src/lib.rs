//! UI Automation for explicitly authorized application windows.

use backstage_launch::Window;
use serde::Serialize;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod native;
#[cfg(any(windows, test))]
mod search;
#[cfg(any(windows, test))]
mod workers;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Unauthorized,
    Cancelled,
    StaleReference,
    Timeout,
    Busy,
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
            Self::Cancelled => f.write_str("UI Automation cancelled"),
            Self::Unauthorized => f.write_str("window is no longer authorized"),
            Self::StaleReference => f.write_str("stale or invalid element reference"),
            Self::Busy => f.write_str("UI Automation workers are busy"),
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

#[derive(Clone, Copy)]
struct Authorities<'a> {
    uia: Authority<'a>,
    classic_post: Option<Authority<'a>>,
    cancelled: Option<&'a dyn Fn() -> bool>,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
enum Effect {
    UiaRead,
    UiaMutation,
    ClassicMenuPost,
}

#[cfg(any(windows, test))]
impl Authorities<'_> {
    fn allows(self, effect: Effect, window: &Window) -> bool {
        match effect {
            Effect::UiaRead | Effect::UiaMutation => (self.uia)(window),
            Effect::ClassicMenuPost => self.classic_post.is_some_and(|authorize| authorize(window)),
        }
    }
}

#[cfg(any(windows, test))]
fn validate_mutation_window(selected: &Window, live: &Window) -> Result<(), Error> {
    if selected.hwnd != live.hwnd
        || selected.pid != live.pid
        || selected.birth != live.birth
        || selected.bounds != live.bounds
        || !live.visible
        || live.minimized
        || live.bounds.left >= live.bounds.right
        || live.bounds.top >= live.bounds.bottom
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn try_classic_post(
    authorize: impl FnOnce() -> Result<bool, Error>,
    post: impl FnOnce() -> Result<(), Error>,
) -> Result<Option<Delivery>, Error> {
    if !authorize()? {
        return Ok(None);
    }
    post()?;
    Ok(Some(Delivery::Queued))
}

/// Share one instance across the daemon. Windows COM clients live on bounded, process-scoped MTA workers.
pub struct Uia {
    #[cfg(windows)]
    workers: workers::Pool<native::Worker>,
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
            workers: workers::Pool::new(MAX_WORKERS),
        }
    }

    pub fn tree(
        &self,
        window: &Window,
        authority: Authority<'_>,
        depth: Option<usize>,
    ) -> Result<Node, Error> {
        self.tree_cancellable(window, authority, depth, &|| false)
    }

    /// Read the authorized tree, abandoning the result if the command is cancelled.
    pub fn tree_cancellable(
        &self,
        window: &Window,
        authority: Authority<'_>,
        depth: Option<usize>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Node, Error> {
        self.run_with_authorities(
            window,
            Authorities {
                uia: authority,
                cancelled: Some(cancelled),
                classic_post: None,
            },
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
        self.find_cancellable(window, authority, role, text, &|| false)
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
        self.find_cancellable_with_budget(window, authority, role, text, budget, &|| false)
    }

    /// Search an authorized window, abandoning the result if the command is cancelled.
    pub fn find_cancellable(
        &self,
        window: &Window,
        authority: Authority<'_>,
        role: Option<&str>,
        text: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Node>, Error> {
        self.find_cancellable_with_budget(window, authority, role, text, LIMIT, cancelled)
    }

    /// Search within the caller’s remaining budget and observe cancellation during provider calls.
    pub fn find_cancellable_with_budget(
        &self,
        window: &Window,
        authority: Authority<'_>,
        role: Option<&str>,
        text: Option<&str>,
        budget: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Node>, Error> {
        self.run_with_authorities(
            window,
            Authorities {
                uia: authority,
                cancelled: Some(cancelled),
                classic_post: None,
            },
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
        self.menu_with_authorities(
            window,
            Authorities {
                uia: authority,
                classic_post: None,
                cancelled: None,
            },
            path,
        )
    }

    /// Execute a menu path with separate permission for a classic Win32 command post.
    pub fn menu_with_post_authority(
        &self,
        window: &Window,
        uia_authority: Authority<'_>,
        post_authority: Authority<'_>,
        path: &str,
    ) -> Result<Delivery, Error> {
        self.menu_with_authorities(
            window,
            Authorities {
                uia: uia_authority,
                classic_post: Some(post_authority),
                cancelled: None,
            },
            path,
        )
    }

    fn menu_with_authorities(
        &self,
        window: &Window,
        authorities: Authorities<'_>,
        path: &str,
    ) -> Result<Delivery, Error> {
        self.run_with_authorities(
            window,
            authorities,
            Request::Menu {
                path: path.into(),
                allow_classic: authorities.classic_post.is_some(),
            },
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
        self.run_with_authorities(
            window,
            Authorities {
                uia: authority,
                classic_post: None,
                cancelled: None,
            },
            request,
            budget,
            decode,
        )
    }

    fn run_with_authorities<T>(
        &self,
        window: &Window,
        authorities: Authorities<'_>,
        request: Request,
        budget: Duration,
        decode: impl FnOnce(Response) -> Option<T>,
    ) -> Result<T, Error> {
        if authorities.cancelled.is_some_and(|cancelled| cancelled()) {
            return Err(Error::Cancelled);
        }
        #[cfg(windows)]
        {
            decode(self.workers.run(window, authorities, request, budget)?)
                .ok_or(Error::Unavailable)
        }
        #[cfg(not(windows))]
        {
            let _ = (window, authorities.uia, request, budget, decode);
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

#[cfg(windows)]
const MAX_WORKERS: usize = 8;
const LIMIT: Duration = Duration::from_secs(2);

#[cfg_attr(not(windows), allow(dead_code))]
enum Request {
    Tree(Option<usize>),
    Find(Option<String>, Option<String>),
    Press(String),
    Set(String, String),
    Action(String, String),
    Menu { path: String, allow_classic: bool },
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
    use super::{
        Authorities, Delivery, Effect, Error, format_reference, reference_window, try_classic_post,
        validate_mutation_window,
    };
    use backstage_launch::{Monitor, Window};
    use std::cell::Cell;

    #[test]
    fn routes_element_ref_using_the_decimal_window_prefix() {
        let reference = format_reference(0x1234, &[0, 2], 0xabcdef, "2a-1234");
        assert_eq!(reference, "w4660.0.2@abcdef:2a-1234");
        assert_eq!(reference_window(&reference), Some(0x1234));
        assert_eq!(reference_window("w12ab.root@abcdef:2a-1234"), None);
    }

    #[test]
    fn classic_menu_post_requires_its_own_authorization() {
        let window = test_window();
        let authorities = Authorities {
            uia: &|_| true,
            classic_post: Some(&|_| false),
            cancelled: None,
        };
        assert!(authorities.allows(Effect::UiaRead, &window));
        assert!(authorities.allows(Effect::UiaMutation, &window));
        let posted = Cell::new(false);
        let denied = try_classic_post(
            || Ok(authorities.allows(Effect::ClassicMenuPost, &window)),
            || {
                posted.set(true);
                Ok(())
            },
        );
        assert_eq!(denied, Ok(None));
        assert!(!posted.get());

        let allowed = try_classic_post(
            || Ok(true),
            || {
                posted.set(true);
                Ok(())
            },
        );
        assert_eq!(allowed, Ok(Some(Delivery::Queued)));
        assert!(posted.get());
    }

    #[test]
    fn ambiguous_classic_post_propagates_without_selecting_uia_fallback() {
        assert_eq!(
            try_classic_post(|| Ok(true), || Err(Error::DeliveryUnknown)),
            Err(Error::DeliveryUnknown)
        );
    }

    fn test_window() -> Window {
        Window {
            hwnd: 0x1234,
            pid: 445,
            birth: 1234,
            title: "Fixture".into(),
            bounds: Monitor {
                left: 1920,
                top: 0,
                right: 2560,
                bottom: 480,
            },
            visible: true,
            minimized: false,
        }
    }

    #[test]
    fn mutation_rejects_a_window_moved_off_its_selected_rectangle() {
        let selected = test_window();
        let mut live = selected.clone();
        assert_eq!(validate_mutation_window(&selected, &live), Ok(()));
        live.bounds = Monitor {
            left: 0,
            top: 0,
            right: 640,
            bottom: 480,
        };
        assert_eq!(
            validate_mutation_window(&selected, &live),
            Err(Error::Unauthorized)
        );
        live = selected.clone();
        live.visible = false;
        assert_eq!(
            validate_mutation_window(&selected, &live),
            Err(Error::Unauthorized)
        );
        live.visible = true;
        live.minimized = true;
        assert_eq!(
            validate_mutation_window(&selected, &live),
            Err(Error::Unauthorized)
        );
    }
}
