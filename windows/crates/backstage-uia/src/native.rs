use super::search::{Fields, Search};
use super::workers::{ActionGate, Pool, Reservation};
use super::{Authorities, Bounds, Delivery, Effect, Error, Node, Press, Request, Response};
use backstage_launch::{Monitor, ProcessIdentity, Window};
use std::cell::Cell;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, E_NOINTERFACE, E_POINTER, FILETIME, HWND, LPARAM, RECT, S_OK, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayGetVartype,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VT_I4;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BSTR, Interface};

#[derive(Clone)]
pub(super) struct Worker(SyncSender<Job>);

struct Job {
    window: Window,
    request: Request,
    deadline: Instant,
    events: Sender<Event>,
    actions: Arc<ActionGate>,
    abandoned: Arc<AtomicBool>,
    _reservation: Reservation<Worker>,
}

enum Event {
    Authorize(Effect, Option<Window>, Sender<bool>),
    Complete(Result<Response, Error>),
}

impl Worker {
    fn start() -> Result<Self, Error> {
        let (jobs, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("backstage-uia".into())
            .spawn(move || serve(receiver))
            .map_err(|_| Error::Unavailable)?;
        Ok(Self(jobs))
    }
}

impl Pool<Worker> {
    pub(super) fn run(
        &self,
        window: &Window,
        authorities: Authorities<'_>,
        request: Request,
        budget: Duration,
    ) -> Result<Response, Error> {
        if budget.is_zero() {
            return Err(Error::Timeout);
        }
        let deadline = Instant::now().checked_add(budget).ok_or(Error::Timeout)?;
        let identity = ProcessIdentity {
            pid: window.pid,
            created_at: window.birth,
        };
        let reservation = self.reserve(identity, Worker::start)?;
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        let worker = reservation.worker().clone();
        let (events, receiver) = mpsc::channel();
        let actions = Arc::new(ActionGate::default());
        let abandoned = Arc::new(AtomicBool::new(false));
        worker
            .0
            .try_send(Job {
                window: window.clone(),
                request,
                deadline,
                events,
                actions: actions.clone(),
                abandoned: abandoned.clone(),
                _reservation: reservation,
            })
            .map_err(|err| match err {
                mpsc::TrySendError::Full(_) => Error::Busy,
                mpsc::TrySendError::Disconnected(_) => Error::Unavailable,
            })?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let event = match authorities.cancelled {
                Some(cancelled) => {
                    super::workers::receive_cancellable(&receiver, deadline, cancelled)
                }
                None => receiver
                    .recv_timeout(remaining)
                    .map_err(|error| match error {
                        mpsc::RecvTimeoutError::Timeout => Error::Timeout,
                        mpsc::RecvTimeoutError::Disconnected => Error::Unavailable,
                    }),
            };
            match event {
                Ok(Event::Authorize(effect, fresh, reply)) if !remaining.is_zero() => {
                    let allowed = authorities.allows(effect, fresh.as_ref().unwrap_or(window));
                    let _ = reply.send(allowed && Instant::now() < deadline);
                }
                Ok(Event::Complete(result)) => {
                    if Instant::now() >= deadline {
                        return Err(actions.timeout());
                    }
                    if result.is_ok() && !actions.started() {
                        if !(authorities.uia)(window) || !live_window(window) {
                            return Err(Error::Unauthorized);
                        }
                        if Instant::now() >= deadline {
                            return Err(Error::Timeout);
                        }
                    }
                    return result;
                }
                Err(Error::Cancelled) => {
                    abandoned.store(true, Ordering::Release);
                    return Err(Error::Cancelled);
                }
                Err(Error::Timeout) | Ok(Event::Authorize(..)) => return Err(actions.timeout()),
                Err(error) => return Err(error),
            }
        }
    }
}

fn serve(jobs: Receiver<Job>) {
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    // COM interfaces are created, used and dropped on this worker.
    {
        let client = Client::new();
        for job in jobs {
            let result = match &client {
                Ok(client) => client.execute(&job),
                Err(error) => Err(*error),
            };
            let events = job.events.clone();
            drop(job);
            let _ = events.send(Event::Complete(result));
        }
    }
    unsafe { CoUninitialize() };
}

struct Client {
    automation: IUIAutomation,
    settings: IUIAutomation2,
    walker: IUIAutomationTreeWalker,
}

impl Client {
    fn new() -> Result<Self, Error> {
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(provider)?;
            let settings: IUIAutomation2 = automation.cast().map_err(provider)?;
            settings.SetAutoSetFocus(false).map_err(provider)?;
            let walker = automation.ControlViewWalker().map_err(provider)?;
            Ok(Self {
                automation,
                settings,
                walker,
            })
        }
    }

    fn execute(&self, job: &Job) -> Result<Response, Error> {
        let scope = Scope {
            client: self,
            job,
            visited: Cell::new(1),
        };
        let hwnd = scope.authorize()?;
        if let Request::Menu {
            path,
            allow_classic: true,
        } = &job.request
        {
            let parts = menu_parts(path)?;
            if let Some(command) = classic_menu(hwnd, &parts)?
                && let Some(delivery) = super::try_classic_post(
                    || scope.authorize_effect(Effect::ClassicMenuPost),
                    || {
                        let hwnd = scope.validate_hwnd()?;
                        scope.mark_mutating()?;
                        unsafe {
                            PostMessageW(
                                Some(hwnd),
                                WM_COMMAND,
                                WPARAM(command as usize),
                                LPARAM(0),
                            )
                        }
                        .map_err(provider)
                    },
                )?
            {
                return Ok(Response::Menu(delivery));
            }
        }
        let root = scope.call(|| unsafe { self.automation.ElementFromHandle(hwnd) })?;
        if !scope.owns(&root)? {
            return Err(Error::Unauthorized);
        }
        let result = match &job.request {
            Request::Tree(depth) => Ok(Response::Node(scope.tree(
                &root,
                &mut vec![],
                depth.unwrap_or(12).min(MAX_DEPTH),
            )?)),
            Request::Find(role, text) => {
                let mut search = Search::new(role.as_deref(), text.as_deref());
                scope.find(&root, &mut vec![], &mut search)?;
                Ok(Response::Matches(search.finish()))
            }
            Request::Press(reference) => {
                let element = scope.resolve(&root, reference)?;
                Ok(Response::Press(scope.press(&element)?))
            }
            Request::Set(reference, value) => {
                let element = scope.resolve(&root, reference)?;
                let pattern: IUIAutomationValuePattern = scope
                    .pattern(&element, UIA_ValuePatternId)?
                    .ok_or(Error::NeedsRealInput)?;
                if scope
                    .call(|| unsafe { pattern.CurrentIsReadOnly() })?
                    .as_bool()
                {
                    return Err(Error::NeedsRealInput);
                }
                let value = BSTR::from(value);
                scope.mutate(&element, || unsafe { pattern.SetValue(&value) })?;
                Ok(Response::Unit)
            }
            Request::Action(reference, name) => {
                let element = scope.resolve(&root, reference)?;
                if !scope.action(&element, name)? {
                    return Err(Error::NeedsRealInput);
                }
                Ok(Response::Unit)
            }
            Request::Menu { path, .. } => {
                scope.menu(&root, &menu_parts(path)?)?;
                Ok(Response::Menu(Delivery::Confirmed))
            }
        };
        if !job.actions.started() {
            scope.authorize()?;
        }
        result
    }
}

const MAX_DEPTH: usize = 64;
const MAX_VISITED: usize = 4096;
const MAX_FIELD_UNITS: usize = 4096;

struct Scope<'a> {
    client: &'a Client,
    job: &'a Job,
    visited: Cell<usize>,
}

impl Scope<'_> {
    fn remaining(&self) -> Result<Duration, Error> {
        if self.job.abandoned.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let remaining = self.job.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(self.job.actions.timeout());
        }
        Ok(remaining)
    }

    fn validate_hwnd(&self) -> Result<HWND, Error> {
        self.remaining()?;
        let window = &self.job.window;
        let hwnd = HWND(window.hwnd as _);
        if hwnd.is_invalid()
            || !has_pid(hwnd, window.pid)
            || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
        {
            return Err(Error::Unauthorized);
        }
        Ok(hwnd)
    }

    fn authorize(&self) -> Result<HWND, Error> {
        if !self.authorize_effect(Effect::UiaRead)? {
            return Err(Error::Unauthorized);
        }
        self.validate_hwnd()
    }

    fn authorize_effect(&self, effect: Effect) -> Result<bool, Error> {
        let fresh = match effect {
            Effect::UiaRead => None,
            Effect::UiaMutation | Effect::ClassicMenuPost => Some(self.mutation_snapshot()?),
        };
        let (reply, result) = mpsc::channel();
        self.job
            .events
            .send(Event::Authorize(effect, fresh, reply))
            .map_err(|_| self.job.actions.timeout())?;
        match result.recv_timeout(self.remaining()?) {
            Ok(true) => {
                let window = &self.job.window;
                if process_birth(window.pid) != Some(window.birth) {
                    return Err(Error::Unauthorized);
                }
                match effect {
                    Effect::UiaRead => {
                        self.validate_hwnd()?;
                    }
                    Effect::UiaMutation | Effect::ClassicMenuPost => {
                        self.mutation_snapshot()?;
                    }
                }
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(_) => Err(self.job.actions.timeout()),
        }
    }

    fn mutation_snapshot(&self) -> Result<Window, Error> {
        let hwnd = self.validate_hwnd()?;
        let _dpi = PhysicalDpi::enter()?;
        let mut rect = RECT::default();
        let mut cloaked = 0u32;
        unsafe {
            GetWindowRect(hwnd, &mut rect).map_err(|_| Error::Unauthorized)?;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
            .map_err(|_| Error::Unauthorized)?;
        }
        let selected = &self.job.window;
        let mut live = selected.clone();
        live.bounds = Monitor {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        live.visible = unsafe { IsWindowVisible(hwnd) }.as_bool() && cloaked == 0;
        live.minimized = unsafe { IsIconic(hwnd) }.as_bool();
        super::validate_mutation_window(selected, &live)?;
        self.validate_hwnd()?;
        Ok(live)
    }

    fn configure_timeout(&self) -> Result<(), Error> {
        let millis = self.remaining()?.as_millis().clamp(1, 2_000) as u32;
        unsafe {
            self.client
                .settings
                .SetConnectionTimeout(millis)
                .map_err(provider)?;
            self.client
                .settings
                .SetTransactionTimeout(millis)
                .map_err(provider)?;
        }
        Ok(())
    }

    fn call<T>(&self, call: impl FnOnce() -> windows::core::Result<T>) -> Result<T, Error> {
        self.validate_hwnd()?;
        self.configure_timeout()?;
        let value = call().map_err(provider)?;
        self.remaining()?;
        Ok(value)
    }

    fn owns(&self, element: &IUIAutomationElement) -> Result<bool, Error> {
        let pid = self.job.window.pid;
        if self.call(|| unsafe { element.CurrentProcessId() })? as u32 != pid {
            return Ok(false);
        }
        let hwnd = self.call(|| unsafe { element.CurrentNativeWindowHandle() })?;
        Ok(hwnd.0.is_null()
            || (has_pid(hwnd, pid)
                && unsafe { GetAncestor(hwnd, GA_ROOT) }.0 as usize == self.job.window.hwnd))
    }

    fn begin_mutation(&self, element: &IUIAutomationElement) -> Result<(), Error> {
        if !self.owns(element)? {
            return Err(Error::Unauthorized);
        }
        self.configure_timeout()?;
        if !self.authorize_effect(Effect::UiaMutation)? {
            return Err(Error::Unauthorized);
        }
        self.mark_mutating()
    }

    fn mark_mutating(&self) -> Result<(), Error> {
        self.job.actions.begin(self.job.deadline)
    }

    fn mutate(
        &self,
        element: &IUIAutomationElement,
        call: impl FnOnce() -> windows::core::Result<()>,
    ) -> Result<(), Error> {
        self.begin_mutation(element)?;
        match call().map_err(provider) {
            Err(Error::Timeout) => Err(Error::DeliveryUnknown),
            result => result,
        }
    }

    fn pattern<T: Interface>(
        &self,
        element: &IUIAutomationElement,
        id: UIA_PATTERN_ID,
    ) -> Result<Option<T>, Error> {
        self.call(|| unsafe { element.GetCurrentPatternAs(id) })
            .map(Some)
            .or_else(|error| match error {
                Error::Provider(code)
                    if [
                        S_OK.0,
                        E_POINTER.0,
                        E_NOINTERFACE.0,
                        UIA_E_NOTSUPPORTED as i32,
                    ]
                    .contains(&code) =>
                {
                    Ok(None)
                }
                error => Err(error),
            })
    }

    fn related(
        &self,
        element: &IUIAutomationElement,
        first: bool,
    ) -> Result<Option<IUIAutomationElement>, Error> {
        self.call(|| unsafe {
            if first {
                self.client.walker.GetFirstChildElement(element)
            } else {
                self.client.walker.GetNextSiblingElement(element)
            }
        })
        .map(Some)
        .or_else(|error| match error {
            // windows-core projects a successful null interface as Error::empty().
            Error::Provider(code) if [S_OK.0, E_POINTER.0].contains(&code) => Ok(None),
            error => Err(error),
        })
    }

    fn each_child(
        &self,
        element: &IUIAutomationElement,
        mut visit: impl FnMut(usize, &IUIAutomationElement) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let mut child = self.related(element, true)?;
        let mut index = 0;
        while let Some(current) = child {
            let visited = self.visited.get();
            if visited >= MAX_VISITED {
                return Err(Error::Timeout);
            }
            self.visited.set(visited + 1);
            if self.owns(&current)? && !visit(index, &current)? {
                break;
            }
            child = self.related(&current, false)?;
            index += 1;
        }
        Ok(())
    }

    fn password(&self, element: &IUIAutomationElement) -> Result<bool, Error> {
        Ok(self
            .call(|| unsafe { element.CurrentIsPassword() })?
            .as_bool())
    }

    fn name(&self, element: &IUIAutomationElement, password: bool) -> Result<String, Error> {
        if password {
            return Ok(String::new());
        }
        Ok(field_text(self.call(|| unsafe { element.CurrentName() })?))
    }

    fn role(&self, element: &IUIAutomationElement) -> Result<String, Error> {
        let id = self.call(|| unsafe { element.CurrentControlType() })?;
        Ok(control_role(id))
    }

    fn fields(&self, element: &IUIAutomationElement, password: bool) -> Result<Fields, Error> {
        if password {
            return Ok(Fields::password());
        }
        let name = self.name(element, false)?;
        let description = field_text(self.call(|| unsafe { element.CurrentHelpText() })?);
        let identifier = field_text(self.call(|| unsafe { element.CurrentAutomationId() })?);
        let value = self
            .pattern::<IUIAutomationValuePattern>(element, UIA_ValuePatternId)?
            .map(|pattern| {
                self.call(|| unsafe { pattern.CurrentValue() })
                    .map(field_text)
            })
            .transpose()?;
        Ok(Fields {
            name,
            description,
            identifier,
            value,
            password,
        })
    }

    fn node(
        &self,
        element: &IUIAutomationElement,
        path: &[usize],
        role: String,
        fields: Fields,
    ) -> Result<Node, Error> {
        let reference = self.reference(element, path)?;
        let bounds = self.call(|| unsafe { element.CurrentBoundingRectangle() })?;
        let enabled = self
            .call(|| unsafe { element.CurrentIsEnabled() })?
            .as_bool();
        let focused = self
            .call(|| unsafe { element.CurrentHasKeyboardFocus() })?
            .as_bool();
        let mut actions = Vec::new();
        for &(names, id) in PATTERNS {
            if self
                .pattern::<windows::core::IUnknown>(element, id)?
                .is_some()
            {
                actions.extend_from_slice(names);
            }
        }
        Ok(Node {
            reference,
            role,
            name: fields.name,
            value: fields.value,
            bounds: Bounds {
                left: bounds.left,
                right: bounds.right,
                top: bounds.top,
                bottom: bounds.bottom,
            },
            password: fields.password,
            enabled,
            focused,
            description: fields.description,
            identifier: fields.identifier,
            actions,
            children: Vec::new(),
        })
    }

    fn tree(
        &self,
        element: &IUIAutomationElement,
        path: &mut Vec<usize>,
        depth: usize,
    ) -> Result<Node, Error> {
        let password = self.password(element)?;
        let mut node = self.node(
            element,
            path,
            self.role(element)?,
            self.fields(element, password)?,
        )?;
        if depth > 0 && !password {
            self.each_child(element, |index, child| {
                path.push(index);
                node.children.push(self.tree(child, path, depth - 1)?);
                path.pop();
                Ok(true)
            })?;
        }
        Ok(node)
    }

    fn find(
        &self,
        element: &IUIAutomationElement,
        path: &mut Vec<usize>,
        search: &mut Search,
    ) -> Result<(), Error> {
        let password = self.password(element)?;
        let role = self.role(element)?;
        if search.matches_role(&role) {
            let fields = self.fields(element, password)?;
            if search.matches_text(&fields) {
                search.push(self.node(element, path, role, fields)?);
            }
        }
        if !password && !search.full() {
            self.each_child(element, |index, child| {
                if path.len() == MAX_DEPTH {
                    return Err(Error::Timeout);
                }
                path.push(index);
                self.find(child, path, search)?;
                path.pop();
                Ok(!search.full())
            })?;
        }
        Ok(())
    }

    fn reference(&self, element: &IUIAutomationElement, path: &[usize]) -> Result<String, Error> {
        let array = self.call(|| unsafe { element.GetRuntimeId().map(RuntimeId) })?;
        let id = array.text()?;
        let window = &self.job.window;
        Ok(super::format_reference(
            window.hwnd,
            path,
            window.birth,
            &id,
        ))
    }

    fn resolve(
        &self,
        root: &IUIAutomationElement,
        reference: &str,
    ) -> Result<IUIAutomationElement, Error> {
        if reference.len() > 4096
            || super::reference_window(reference) != Some(self.job.window.hwnd)
        {
            return Err(Error::StaleReference);
        }
        let (_, body) = reference.split_once('.').ok_or(Error::StaleReference)?;
        let (path_text, _) = body.split_once('@').ok_or(Error::StaleReference)?;
        let mut path = Vec::new();
        let mut element = root.clone();
        if path_text != "root" {
            for index in path_text.split('.') {
                if path.len() == MAX_DEPTH || self.password(&element)? {
                    return Err(Error::StaleReference);
                }
                let index: usize = index.parse().map_err(|_| Error::StaleReference)?;
                let mut child = None;
                self.each_child(&element, |current_index, found| {
                    if index == current_index {
                        child = Some(found.clone());
                    }
                    Ok(current_index < index)
                })?;
                element = child.ok_or(Error::StaleReference)?;
                path.push(index);
            }
        }
        if reference != self.reference(&element, &path)? {
            return Err(Error::StaleReference);
        }
        Ok(element)
    }

    fn press(&self, element: &IUIAutomationElement) -> Result<Press, Error> {
        if !self
            .call(|| unsafe { element.CurrentIsEnabled() })?
            .as_bool()
        {
            return Err(Error::NeedsRealInput);
        }
        for action in ["invoke", "toggle", "select", "expand-toggle"] {
            if self.action(element, action)? {
                return Ok(Press::Confirmed);
            }
        }
        let rect = self.call(|| unsafe { element.CurrentBoundingRectangle() })?;
        let hwnd = self.authorize()?;
        let mut client = windows::Win32::Foundation::RECT::default();
        if self
            .call(|| unsafe { element.CurrentIsOffscreen() })?
            .as_bool()
            || rect.right <= rect.left
            || rect.bottom <= rect.top
            || unsafe { GetWindowRect(hwnd, &mut client) }.is_err()
        {
            return Err(Error::NeedsRealInput);
        }
        let x = rect.left.midpoint(rect.right);
        let y = rect.top.midpoint(rect.bottom);
        if x < client.left || x >= client.right || y < client.top || y >= client.bottom {
            return Err(Error::NeedsRealInput);
        }
        Ok(Press::ClickAt { x, y })
    }

    #[allow(non_upper_case_globals)]
    fn action(&self, element: &IUIAutomationElement, name: &str) -> Result<bool, Error> {
        macro_rules! apply {
            ($interface:ty, $pattern:ident, $method:ident) => {{
                let Some(pattern) = self.pattern::<$interface>(element, $pattern)? else {
                    return Ok(false);
                };
                self.mutate(element, || unsafe { pattern.$method() })?;
            }};
        }
        match name {
            "invoke" => apply!(IUIAutomationInvokePattern, UIA_InvokePatternId, Invoke),
            "toggle" => apply!(IUIAutomationTogglePattern, UIA_TogglePatternId, Toggle),
            "select" => apply!(
                IUIAutomationSelectionItemPattern,
                UIA_SelectionItemPatternId,
                Select
            ),
            "add-to-selection" => apply!(
                IUIAutomationSelectionItemPattern,
                UIA_SelectionItemPatternId,
                AddToSelection
            ),
            "remove-from-selection" => apply!(
                IUIAutomationSelectionItemPattern,
                UIA_SelectionItemPatternId,
                RemoveFromSelection
            ),
            "expand" => apply!(
                IUIAutomationExpandCollapsePattern,
                UIA_ExpandCollapsePatternId,
                Expand
            ),
            "collapse" => apply!(
                IUIAutomationExpandCollapsePattern,
                UIA_ExpandCollapsePatternId,
                Collapse
            ),
            "scroll-into-view" => apply!(
                IUIAutomationScrollItemPattern,
                UIA_ScrollItemPatternId,
                ScrollIntoView
            ),
            "expand-toggle" => {
                let Some(pattern) = self.pattern::<IUIAutomationExpandCollapsePattern>(
                    element,
                    UIA_ExpandCollapsePatternId,
                )?
                else {
                    return Ok(false);
                };
                match self.call(|| unsafe { pattern.CurrentExpandCollapseState() })? {
                    ExpandCollapseState_LeafNode => return Ok(false),
                    ExpandCollapseState_Expanded => {
                        self.mutate(element, || unsafe { pattern.Collapse() })?
                    }
                    _ => self.mutate(element, || unsafe { pattern.Expand() })?,
                }
            }
            // SetFocus may activate the target window depending on its provider.
            "focus" => {
                return Ok(self
                    .call(|| unsafe { element.CurrentHasKeyboardFocus() })?
                    .as_bool());
            }
            _ => return Err(Error::InvalidAction),
        }
        Ok(true)
    }

    fn menu(&self, root: &IUIAutomationElement, path: &[&str]) -> Result<(), Error> {
        let bar = self.menu_child(root, None, 0)?;
        let mut parent = bar;
        for (index, label) in path.iter().enumerate() {
            let item = self.menu_child(&parent, Some(label), 0)?;
            let action = if index + 1 < path.len() {
                "expand"
            } else {
                "invoke"
            };
            if !self.action(&item, action)? {
                return Err(Error::NeedsRealInput);
            }
            parent = item;
        }
        Ok(())
    }

    fn menu_child(
        &self,
        parent: &IUIAutomationElement,
        label: Option<&&str>,
        depth: usize,
    ) -> Result<IUIAutomationElement, Error> {
        if depth >= MAX_DEPTH || self.password(parent)? {
            return Err(Error::NotFound);
        }
        let mut found = None;
        self.each_child(parent, |_, child| {
            let role = self.call(|| unsafe { child.CurrentControlType() })?;
            let matches = match label {
                None => role == UIA_MenuBarControlTypeId,
                Some(label) => {
                    role == UIA_MenuItemControlTypeId
                        && menu_label(&self.name(child, self.password(child)?)?)
                            == menu_label(label)
                }
            };
            let candidate = if matches {
                Some(child.clone())
            } else if role != UIA_MenuItemControlTypeId
                && (label.is_none()
                    || role == UIA_MenuControlTypeId
                    || role == UIA_GroupControlTypeId)
            {
                match self.menu_child(child, label, depth + 1) {
                    Ok(child) => Some(child),
                    Err(Error::NotFound) => None,
                    Err(error) => return Err(error),
                }
            } else {
                None
            };
            if let Some(candidate) = candidate
                && found.replace(candidate).is_some()
            {
                return Err(Error::InvalidMenuPath);
            }
            Ok(true)
        })?;
        found.ok_or(Error::NotFound)
    }
}

const PATTERNS: &[(&[&str], UIA_PATTERN_ID)] = &[
    (&["invoke"], UIA_InvokePatternId),
    (&["toggle"], UIA_TogglePatternId),
    (
        &["select", "add-to-selection", "remove-from-selection"],
        UIA_SelectionItemPatternId,
    ),
    (&["expand", "collapse"], UIA_ExpandCollapsePatternId),
    (&["scroll-into-view"], UIA_ScrollItemPatternId),
    (&["set"], UIA_ValuePatternId),
];

#[allow(non_upper_case_globals)]
fn control_role(id: UIA_CONTROLTYPE_ID) -> String {
    macro_rules! roles {
        ($($control:ident => $name:literal),+ $(,)?) => {
            match id {
                $($control => $name.into(),)+
                _ => format!("ControlType{}", id.0),
            }
        };
    }
    roles!(
        UIA_AppBarControlTypeId => "AppBar",
        UIA_ButtonControlTypeId => "Button",
        UIA_CalendarControlTypeId => "Calendar",
        UIA_CheckBoxControlTypeId => "CheckBox",
        UIA_ComboBoxControlTypeId => "ComboBox",
        UIA_CustomControlTypeId => "Custom",
        UIA_DataGridControlTypeId => "DataGrid",
        UIA_DataItemControlTypeId => "DataItem",
        UIA_DocumentControlTypeId => "Document",
        UIA_EditControlTypeId => "Edit",
        UIA_GroupControlTypeId => "Group",
        UIA_HeaderControlTypeId => "Header",
        UIA_HeaderItemControlTypeId => "HeaderItem",
        UIA_HyperlinkControlTypeId => "Hyperlink",
        UIA_ImageControlTypeId => "Image",
        UIA_ListControlTypeId => "List",
        UIA_ListItemControlTypeId => "ListItem",
        UIA_MenuBarControlTypeId => "MenuBar",
        UIA_MenuControlTypeId => "Menu",
        UIA_MenuItemControlTypeId => "MenuItem",
        UIA_PaneControlTypeId => "Pane",
        UIA_ProgressBarControlTypeId => "ProgressBar",
        UIA_RadioButtonControlTypeId => "RadioButton",
        UIA_ScrollBarControlTypeId => "ScrollBar",
        UIA_SemanticZoomControlTypeId => "SemanticZoom",
        UIA_SeparatorControlTypeId => "Separator",
        UIA_SliderControlTypeId => "Slider",
        UIA_SpinnerControlTypeId => "Spinner",
        UIA_SplitButtonControlTypeId => "SplitButton",
        UIA_StatusBarControlTypeId => "StatusBar",
        UIA_TabControlTypeId => "Tab",
        UIA_TabItemControlTypeId => "TabItem",
        UIA_TableControlTypeId => "Table",
        UIA_TextControlTypeId => "Text",
        UIA_ThumbControlTypeId => "Thumb",
        UIA_TitleBarControlTypeId => "TitleBar",
        UIA_ToolBarControlTypeId => "ToolBar",
        UIA_ToolTipControlTypeId => "ToolTip",
        UIA_TreeControlTypeId => "Tree",
        UIA_TreeItemControlTypeId => "TreeItem",
        UIA_WindowControlTypeId => "Window",
    )
}

struct PhysicalDpi(DPI_AWARENESS_CONTEXT);

impl PhysicalDpi {
    fn enter() -> Result<Self, Error> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_invalid() {
            return Err(Error::Unauthorized);
        }
        Ok(Self(previous))
    }
}

impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

fn field_text(value: BSTR) -> String {
    let units = &*value;
    let mut len = units.len().min(MAX_FIELD_UNITS);
    if len < units.len() && (0xd800..=0xdbff).contains(&units[len - 1]) {
        len -= 1;
    }
    String::from_utf16_lossy(&units[..len])
}

fn live_window(window: &Window) -> bool {
    let hwnd = HWND(window.hwnd as _);
    !hwnd.is_invalid()
        && has_pid(hwnd, window.pid)
        && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd
        && process_birth(window.pid) == Some(window.birth)
}

fn has_pid(hwnd: HWND, expected: u32) -> bool {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    thread != 0 && pid == expected
}

fn process_birth(pid: u32) -> Option<u64> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let times =
        unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    let _ = unsafe { CloseHandle(process) };
    times.ok()?;
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn provider(error: windows::core::Error) -> Error {
    let code = error.code();
    match code {
        code if [0x800705b4, UIA_E_TIMEOUT, 0x8001011f].contains(&(code.0 as u32)) => {
            Error::Timeout
        }
        code if code.0 == UIA_E_ELEMENTNOTAVAILABLE as i32 => Error::StaleReference,
        _ => Error::Provider(code.0),
    }
}

struct RuntimeId(*mut SAFEARRAY);

impl RuntimeId {
    fn text(&self) -> Result<String, Error> {
        if self.0.is_null() || unsafe { SafeArrayGetDim(self.0) } != 1 {
            return Err(Error::StaleReference);
        }
        if unsafe { SafeArrayGetVartype(self.0) }.map_err(provider)? != VT_I4 {
            return Err(Error::StaleReference);
        }
        let first = unsafe { SafeArrayGetLBound(self.0, 1) }.map_err(provider)?;
        let last = unsafe { SafeArrayGetUBound(self.0, 1) }.map_err(provider)?;
        if first > last || last.saturating_sub(first) > 127 {
            return Err(Error::StaleReference);
        }
        let mut parts = Vec::new();
        for index in first..=last {
            let mut value: i32 = 0;
            unsafe { SafeArrayGetElement(self.0, &index, (&mut value as *mut i32).cast()) }
                .map_err(provider)?;
            parts.push(format!("{value:x}"));
        }
        Ok(parts.join("-"))
    }
}

impl Drop for RuntimeId {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { SafeArrayDestroy(self.0) };
        }
    }
}

fn menu_parts(path: &str) -> Result<Vec<&str>, Error> {
    let parts: Vec<_> = path.split('>').map(str::trim).collect();
    if parts.len() > MAX_DEPTH || parts.iter().any(|part| part.is_empty()) {
        return Err(Error::InvalidMenuPath);
    }
    Ok(parts)
}

fn menu_label(label: &str) -> String {
    let label = label.split('\t').next().unwrap_or_default().trim();
    let mut display = String::new();
    let mut chars = label.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '&' {
            display.push(character);
        } else if chars.next_if_eq(&'&').is_some() {
            display.push('&');
        }
    }
    display
        .trim_end_matches('…')
        .trim_end_matches("...")
        .trim()
        .to_lowercase()
}

fn classic_menu(hwnd: HWND, labels: &[&str]) -> Result<Option<u32>, Error> {
    let mut menu = unsafe { GetMenu(hwnd) };
    if menu.is_invalid() {
        return Ok(None);
    }
    for (index, label) in labels.iter().enumerate() {
        let mut matched = None;
        let count = unsafe { GetMenuItemCount(Some(menu)) };
        for position in 0..count {
            let mut buffer = [0; 4096];
            let len =
                unsafe { GetMenuStringW(menu, position as u32, Some(&mut buffer), MF_BYPOSITION) };
            if len > 0
                && menu_label(&String::from_utf16_lossy(&buffer[..len as usize]))
                    == menu_label(label)
                && matched.replace(position).is_some()
            {
                return Err(Error::InvalidMenuPath);
            }
        }
        let Some(position) = matched else {
            return Ok(None);
        };
        let state = unsafe { GetMenuState(menu, position as u32, MF_BYPOSITION) };
        if state == u32::MAX || state & (MF_DISABLED.0 | MF_GRAYED.0) != 0 {
            return Err(Error::NeedsRealInput);
        }
        let submenu = unsafe { GetSubMenu(menu, position) };
        if index + 1 == labels.len() {
            let mut info = MENUINFO {
                cbSize: std::mem::size_of::<MENUINFO>() as u32,
                fMask: MIM_STYLE,
                ..Default::default()
            };
            unsafe { GetMenuInfo(menu, &mut info) }.map_err(provider)?;
            let command = unsafe { GetMenuItemID(menu, position) };
            if !submenu.is_invalid()
                || info.dwStyle.0 & MNS_NOTIFYBYPOS.0 != 0
                || command > u16::MAX.into()
            {
                return Err(Error::NeedsRealInput);
            }
            return Ok(Some(command));
        }
        if submenu.is_invalid() {
            return Ok(None);
        }
        menu = submenu;
    }
    Ok(None)
}
