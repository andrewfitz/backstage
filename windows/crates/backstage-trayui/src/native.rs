use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use backstage_backend::{
    BackendError, BackendResult,
    tray::{TrayAction, TrayController, TraySnapshot, TrayWindow},
};
use backstage_core::hotkey::{Hotkey, HotkeySetting};
use serde_json::Value;
use windows_sys::Win32::{
    Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    },
    Graphics::Gdi::{COLOR_BTNFACE, GetSysColorBrush},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        LibraryLoader::GetModuleHandleW,
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            SetThreadDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, VK_ESCAPE},
        Shell::{NIN_SELECT, NINF_KEY},
        WindowsAndMessaging::*,
    },
};

use crate::{
    MenuModel,
    icon::{ICON_ID, TrayIcon},
    menu_model,
    panel::{APPS, FORCE_QUIT, PANEL_EX_STYLE, PANEL_STYLE, Panel, QUIT, SEND, SETTINGS, SHOW},
    preview::{MAX_THUMBNAILS, identity, window_matches, window_pid},
};

const TRAY_MESSAGE: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const TIMER_ID: usize = 1;
const TICK_MILLIS: u32 = 100;
const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(1);
const PREVIEW_INTERVAL: Duration = Duration::from_millis(750);
const CUE_DURATION: Duration = Duration::from_secs(6);
const HOTKEY_RETRY_INTERVAL: Duration = Duration::from_secs(10);

/// Pump the tray on an interactive UI thread until the controller stops.
/// Controller mutations, snapshots, and preview queries run on a bounded worker.
pub fn run(controller: Arc<dyn TrayController>) -> io::Result<()> {
    let _dpi = ThreadDpi::per_monitor();
    let _com = UiApartment::initialize();
    let _runtime = RuntimeController::install(Arc::clone(&controller));
    let hwnd = create_window()?;
    let panel = match Panel::new(hwnd) {
        Ok(panel) => panel,
        Err(error) => {
            unsafe { DestroyWindow(hwnd) };
            return Err(error);
        }
    };
    let worker = Worker::start(Arc::clone(&controller))?;
    let _foreground_hook = ForegroundHook::new();
    let mut tray = NativeTray::new(hwnd, panel, worker);
    if unsafe { SetTimer(hwnd, TIMER_ID, TICK_MILLIS, None) } == 0 {
        return Err(io::Error::last_os_error());
    }
    tray.refresh_snapshot();
    tray.foreground.observe();
    let mut msg = MSG::default();
    while !controller.should_exit() {
        let pending = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if pending < 0 {
            return Err(io::Error::last_os_error());
        }
        if pending == 0 {
            break;
        }
        if tray.panel.visible()
            && msg.message == WM_KEYDOWN
            && msg.wParam == usize::from(VK_ESCAPE)
            && (msg.hwnd == hwnd || unsafe { IsChild(hwnd, msg.hwnd) } != 0)
        {
            tray.close_panel(true);
        } else if !tray.panel.visible() || unsafe { IsDialogMessageW(hwnd, &msg) } == 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Even APIs that run a nested Windows loop can only enqueue events.
        // The event handler owns all mutable state outside those callbacks.
        while let Some(event) = EVENTS.with(|events| events.borrow_mut().pop_front()) {
            tray.handle(event);
            if tray.stopped || controller.should_exit() {
                return Ok(());
            }
        }
    }
    Ok(())
}

struct NativeTray {
    icon: TrayIcon,
    hotkey: RegisteredHotkey,
    panel: Panel,
    hwnd: HWND,
    worker: Worker,
    foreground: Foreground,
    send_target: Option<TrayWindow>,
    model: Option<MenuModel>,
    cue: Option<Cue>,
    next_snapshot: Instant,
    next_preview: Instant,
    snapshot_pending: bool,
    preview_pending: bool,
    action_pending: bool,
    worker_stopped: bool,
    stopped: bool,
}

struct Cue {
    text: String,
    until: Instant,
}

impl NativeTray {
    fn new(hwnd: HWND, panel: Panel, worker: Worker) -> Self {
        Self {
            icon: TrayIcon::new(hwnd, TRAY_MESSAGE),
            hotkey: RegisteredHotkey::new(hwnd),
            panel,
            hwnd,
            worker,
            foreground: Foreground::default(),
            send_target: None,
            model: None,
            cue: None,
            next_snapshot: Instant::now(),
            next_preview: Instant::now(),
            snapshot_pending: false,
            preview_pending: false,
            action_pending: false,
            worker_stopped: false,
            stopped: false,
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Tick => self.tick(),
            Event::ExplorerRestarted => {
                self.icon.explorer_restarted();
                self.sync_icon();
            }
            Event::Open(point) => self.open_panel(point),
            Event::Close => self.close_panel(true),
            Event::Deactivated if unsafe { GetForegroundWindow() } != self.hwnd => {
                self.close_panel(false)
            }
            Event::Deactivated => {}
            Event::ForegroundChanged => self.foreground.observe(),
            Event::Command { id, notification } => self.command(id, notification),
            Event::Hotkey(foreground)
                if self.hotkey.bound.is_some()
                    && foreground == unsafe { GetForegroundWindow() } =>
            {
                let target = if self.panel.visible() {
                    self.send_target
                } else {
                    self.foreground.target()
                };
                self.send_front(target);
            }
            Event::Hotkey(_) => {}
            Event::DpiChanged => {
                if self.panel.visible() {
                    self.panel.position(self.icon.bounds());
                    self.panel.render_preview(self.model.as_ref());
                }
                self.sync_icon();
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        loop {
            match self.worker.replies.try_recv() {
                Ok(Reply::Snapshot(result)) => self.received_snapshot(result),
                Ok(Reply::Preview(target, windows)) => self.received_preview(target, windows),
                Ok(Reply::Action(action, result)) => self.received_action(action, result),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.worker_stopped {
                        self.worker_stopped = true;
                        self.snapshot_pending = false;
                        if let Some(target) = self.panel.preview_target(self.model.as_ref()) {
                            self.received_preview(target, Vec::new());
                        }
                        self.action_pending = false;
                        self.report("Backstage controls are unavailable.", false);
                        self.sync_panel(false);
                    }
                    break;
                }
            }
        }
        if now >= self.next_snapshot {
            self.refresh_snapshot();
        }
        if self.cue.as_ref().is_some_and(|cue| now >= cue.until) {
            self.cue = None;
            self.panel.status("");
        }
        self.sync_icon();
        if now >= self.next_preview {
            self.refresh_preview();
        }
    }

    fn refresh_snapshot(&mut self) {
        if !self.worker_stopped
            && !self.snapshot_pending
            && self.worker.requests.try_send(Work::Snapshot).is_ok()
        {
            self.snapshot_pending = true;
            self.next_snapshot = Instant::now() + SNAPSHOT_INTERVAL;
        }
    }

    fn received_snapshot(&mut self, result: BackendResult<TraySnapshot>) {
        self.snapshot_pending = false;
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if self.model.is_none() {
                    self.panel.status(&bounded_message(&error.error));
                }
                return;
            }
        };
        let hotkey = if snapshot.tray_enabled {
            HotkeySetting::parse(snapshot.settings.hotkey.as_deref(), snapshot.default_home)
        } else {
            self.close_panel(false);
            self.cue = None;
            Ok(HotkeySetting::Off)
        };
        self.hotkey.update(hotkey);
        let bound = self.hotkey.bound.map(|hotkey| hotkey.to_string());
        let model = menu_model(&snapshot, bound.as_deref());
        let reload_apps = self.model.as_ref().is_none_or(|old| old.apps != model.apps);
        if self.model.as_ref() != Some(&model) {
            self.model = Some(model);
            self.sync_panel(reload_apps);
            self.panel.render_preview(self.model.as_ref());
            self.sync_icon();
        } else if self.panel.visible() {
            self.sync_panel(false);
        }
    }

    fn refresh_preview(&mut self) {
        if self.busy() || self.preview_pending {
            return;
        }
        if let Some(target) = self.panel.preview_target(self.model.as_ref())
            && self.worker.requests.try_send(Work::Preview(target)).is_ok()
        {
            self.preview_pending = true;
            self.next_preview = Instant::now() + PREVIEW_INTERVAL;
        }
    }

    fn received_preview(&mut self, target: (u32, u64), windows: Vec<TrayWindow>) {
        self.preview_pending = false;
        if self.panel.preview_target(self.model.as_ref()) == Some(target) {
            self.panel.set_preview_windows(target, windows);
            self.panel.render_preview(self.model.as_ref());
        } else {
            self.next_preview = Instant::now();
        }
    }

    fn open_panel(&mut self, point: POINT) {
        if !self.model.as_ref().is_some_and(|model| model.tray_enabled) {
            return;
        }
        if self.panel.visible() && unsafe { GetForegroundWindow() } == self.hwnd {
            return;
        }
        self.send_target = self.foreground.target();
        let anchor = self.icon.bounds().unwrap_or(RECT {
            left: point.x,
            right: point.x,
            top: point.y,
            bottom: point.y,
        });
        self.panel.show(
            anchor,
            self.model.as_ref(),
            self.busy(),
            self.send_target.is_some(),
            self.hotkey.error.as_deref(),
        );
        self.refresh_snapshot();
        self.refresh_preview();
    }

    fn close_panel(&mut self, return_focus: bool) {
        if self.panel.visible() {
            self.panel.hide();
            self.send_target = None;
            if return_focus {
                self.icon.return_focus();
            }
        }
    }

    fn command(&mut self, id: usize, notification: u32) {
        if !self.panel.visible() {
            return;
        }
        if id == APPS && notification == LBN_SELCHANGE {
            let busy = self.busy();
            if let Some(model) = &self.model {
                self.panel.select(model, busy);
                self.panel.render_preview(Some(model));
                self.refresh_preview();
            }
            return;
        }
        if notification != BN_CLICKED || self.busy() {
            return;
        }
        let Some(model) = &self.model else {
            return;
        };
        let action = match id {
            SEND => {
                self.send_front(self.send_target);
                return;
            }
            SETTINGS => run_modal(|| self.panel.open_settings(&model.settings)),
            SHOW | QUIT | FORCE_QUIT => {
                let Some(app) = self.panel.selected_app(model) else {
                    return;
                };
                match id {
                    SHOW if app.show.enabled => Some(TrayAction::Show {
                        pid: app.pid,
                        birth: app.birth,
                    }),
                    QUIT if app.quit.enabled => Some(TrayAction::Quit {
                        pid: app.pid,
                        birth: app.birth,
                        force: false,
                    }),
                    FORCE_QUIT if app.force_quit.enabled => Some(TrayAction::Quit {
                        pid: app.pid,
                        birth: app.birth,
                        force: true,
                    }),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(action) = action {
            let hides_panel = matches!(
                action,
                TrayAction::Show { .. }
                    | TrayAction::OpenIsolatedDesktop
                    | TrayAction::InstallDisplayDriver
                    | TrayAction::QuitBackstage
            );
            if self.dispatch(action) && hides_panel {
                self.close_panel(false);
            }
        }
    }

    fn send_front(&mut self, target: Option<TrayWindow>) {
        if self.busy() {
            return;
        }
        if let Some(reason) = self
            .model
            .as_ref()
            .and_then(|model| model.send.reason.as_deref())
        {
            let reason = reason.to_owned();
            self.report(&reason, false);
            return;
        }
        let Some(window) = target.filter(window_matches) else {
            self.report("No active app to send backstage.", false);
            return;
        };
        self.dispatch(TrayAction::SendFront {
            window,
            confirmed: false,
        });
    }

    fn dispatch(&mut self, action: TrayAction) -> bool {
        if self.busy() {
            return false;
        }
        if self.worker.requests.try_send(Work::Action(action)).is_err() {
            self.report("Backstage controls are unavailable.", false);
            return false;
        }
        self.action_pending = true;
        self.cue = None;
        self.panel.status("Working…");
        self.sync_panel(false);
        true
    }

    fn received_action(&mut self, action: TrayAction, result: BackendResult<Value>) {
        self.action_pending = false;
        self.panel.status("");
        match result.and_then(check_result) {
            Ok(value) => {
                if matches!(action, TrayAction::QuitBackstage) {
                    self.stopped = true;
                    return;
                }
                if let Some(text) = completed_message(&action, &value) {
                    self.report(&text, true);
                }
                self.refresh_snapshot();
            }
            Err(error) => {
                let text = bounded_message(&error.error);
                if let TrayAction::SendFront {
                    window,
                    confirmed: false,
                } = action
                    && error
                        .details
                        .get("confirmationRequired")
                        .and_then(Value::as_bool)
                        == Some(true)
                {
                    self.confirm_send(window, &text);
                } else {
                    self.report(&text, false);
                }
            }
        }
        self.sync_panel(false);
    }

    fn confirm_send(&mut self, target: TrayWindow, text: &str) {
        let selected = run_modal(|| unsafe {
            MessageBoxW(
                self.hwnd,
                wide(text).as_ptr(),
                wide("Send Front Window Backstage").as_ptr(),
                MB_OKCANCEL | MB_DEFBUTTON2 | MB_SETFOREGROUND,
            )
        });
        if selected == IDOK {
            if window_matches(&target) {
                self.dispatch(TrayAction::SendFront {
                    window: target,
                    confirmed: true,
                });
            } else {
                self.report(
                    "The window closed before it could be sent backstage.",
                    false,
                );
            }
        }
    }

    fn report(&mut self, text: &str, success: bool) {
        let text = bounded_message(text);
        self.cue = Some(Cue {
            text: text.clone(),
            until: Instant::now() + CUE_DURATION,
        });
        self.sync_icon();
        if !self.panel.announce(&text, success) {
            self.icon.notify(&text, success);
        }
    }

    fn sync_icon(&mut self) {
        let Some(model) = self.model.as_ref().filter(|model| model.tray_enabled) else {
            self.icon.set(false, 0, "");
            return;
        };
        let tip = self.cue.as_ref().map_or_else(
            || model.tooltip.clone(),
            |cue| format!("{}\n{}", model.tooltip, cue.text),
        );
        self.icon.set(
            model.icon_visible || self.cue.is_some() || self.panel.visible(),
            model.app_count,
            &tip,
        );
    }

    fn sync_panel(&mut self, reload_apps: bool) {
        if self.panel.visible() {
            let busy = self.busy();
            self.panel.update_model(
                self.model.as_ref(),
                busy,
                self.send_target
                    .is_some_and(|target| window_matches(&target)),
                self.hotkey.error.as_deref(),
                reload_apps,
            );
        }
    }

    fn busy(&self) -> bool {
        self.action_pending || self.worker_stopped
    }
}

struct Worker {
    requests: SyncSender<Work>,
    replies: Receiver<Reply>,
}

enum Work {
    Snapshot,
    Preview((u32, u64)),
    Action(TrayAction),
}

enum Reply {
    Snapshot(BackendResult<TraySnapshot>),
    Preview((u32, u64), Vec<TrayWindow>),
    Action(TrayAction, BackendResult<Value>),
}

impl Worker {
    fn start(controller: Arc<dyn TrayController>) -> io::Result<Self> {
        let (requests, work) = mpsc::sync_channel(3);
        let (response, replies) = mpsc::sync_channel(3);
        thread::Builder::new()
            .name("Backstage tray controller".into())
            .spawn(move || {
                while let Ok(request) = work.recv() {
                    if controller.should_exit() {
                        break;
                    }
                    let reply = match request {
                        Work::Snapshot => Reply::Snapshot(controller.snapshot()),
                        Work::Preview(target @ (pid, birth)) => {
                            let mut windows =
                                controller.preview_windows(pid, birth).unwrap_or_default();
                            windows.truncate(MAX_THUMBNAILS);
                            Reply::Preview(target, windows)
                        }
                        Work::Action(action) => {
                            let result = controller.perform(action.clone());
                            Reply::Action(action, result)
                        }
                    };
                    if response.send(reply).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { requests, replies })
    }
}

fn check_result(value: Value) -> BackendResult<Value> {
    if value.get("ok").and_then(Value::as_bool) != Some(false) {
        return Ok(value);
    }
    let mut error = BackendError::new(
        value["error"]
            .as_str()
            .unwrap_or("The Backstage action failed."),
    );
    if let Some(required) = value.get("confirmationRequired") {
        error
            .details
            .insert("confirmationRequired".into(), required.clone());
    }
    Err(error)
}

fn completed_message(action: &TrayAction, value: &Value) -> Option<String> {
    match action {
        TrayAction::SendFront { .. } => Some(match value["app"]["name"].as_str() {
            Some(name) => format!("{name} sent backstage."),
            None => "Window sent backstage.".into(),
        }),
        TrayAction::Quit { force: true, .. } => Some("App force quit.".into()),
        TrayAction::Quit { force: false, .. } => Some("Quit request sent.".into()),
        _ => None,
    }
}

fn bounded_message(text: &str) -> String {
    text.chars()
        .take(320)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

struct RegisteredHotkey {
    hwnd: HWND,
    setting: Option<HotkeySetting>,
    bound: Option<Hotkey>,
    error: Option<String>,
    retry_at: Instant,
}

impl RegisteredHotkey {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            setting: None,
            bound: None,
            error: None,
            retry_at: Instant::now(),
        }
    }

    fn update(&mut self, setting: Result<HotkeySetting, backstage_core::hotkey::HotkeyError>) {
        let setting = match setting {
            Ok(setting) => setting,
            Err(error) => {
                self.clear();
                self.setting = None;
                self.error = Some(format!("Shortcut unavailable: {error}"));
                return;
            }
        };
        let now = Instant::now();
        let same = self.setting == Some(setting);
        if same && (self.bound.is_some() || setting == HotkeySetting::Off || now < self.retry_at) {
            return;
        }
        self.clear();
        self.setting = Some(setting);
        self.error = None;
        if setting == HotkeySetting::Off {
            return;
        }
        let mut last_error = None;
        for hotkey in setting.registration_candidates() {
            if unsafe {
                RegisterHotKey(
                    self.hwnd,
                    HOTKEY_ID,
                    hotkey.registration_flags(),
                    hotkey.virtual_key(),
                )
            } != 0
            {
                self.bound = Some(hotkey);
                return;
            }
            last_error = Some(io::Error::last_os_error());
        }
        self.retry_at = now + HOTKEY_RETRY_INTERVAL;
        self.error = last_error.map(|error| format!("Shortcut unavailable: {error}"));
    }

    fn clear(&mut self) {
        if self.bound.take().is_some() {
            unsafe { UnregisterHotKey(self.hwnd, HOTKEY_ID) };
        }
    }
}

impl Drop for RegisteredHotkey {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Default)]
struct Foreground {
    last_app: Option<TrayWindow>,
}

impl Foreground {
    fn observe(&mut self) {
        let hwnd = unsafe { GetForegroundWindow() };
        if is_shell(hwnd) || window_pid(hwnd) == Some(std::process::id()) {
            return;
        }
        self.last_app = identity(hwnd);
    }

    fn target(&mut self) -> Option<TrayWindow> {
        self.observe();
        self.last_app.filter(window_matches)
    }
}

fn is_shell(hwnd: HWND) -> bool {
    let mut class = [0u16; 64];
    let count = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    matches!(
        String::from_utf16_lossy(&class[..count.max(0) as usize]).as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "TrayNotifyWnd"
    )
}

struct ForegroundHook(HWINEVENTHOOK);

impl ForegroundHook {
    fn new() -> Self {
        Self(unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                null_mut(),
                Some(foreground_changed),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        })
    }
}

impl Drop for ForegroundHook {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { UnhookWinEvent(self.0) };
        }
    }
}

unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    enqueue(Event::ForegroundChanged);
}

struct UiApartment(bool);

impl UiApartment {
    fn initialize() -> Self {
        Self(unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) } >= 0)
    }
}

impl Drop for UiApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct ThreadDpi(DPI_AWARENESS_CONTEXT);

impl ThreadDpi {
    fn per_monitor() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for ThreadDpi {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

enum Event {
    Tick,
    ExplorerRestarted,
    Open(POINT),
    Close,
    Deactivated,
    ForegroundChanged,
    Command { id: usize, notification: u32 },
    Hotkey(HWND),
    DpiChanged,
}

thread_local! {
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static RUNTIME_CONTROLLER: RefCell<Option<Arc<dyn TrayController>>> = const { RefCell::new(None) };
    static IN_MODAL: Cell<bool> = const { Cell::new(false) };
}

struct RuntimeController;

impl RuntimeController {
    fn install(controller: Arc<dyn TrayController>) -> Self {
        RUNTIME_CONTROLLER.with(|active| *active.borrow_mut() = Some(controller));
        Self
    }
}

impl Drop for RuntimeController {
    fn drop(&mut self) {
        RUNTIME_CONTROLLER.with(|active| active.borrow_mut().take());
    }
}

fn run_modal<T>(show: impl FnOnce() -> T) -> T {
    IN_MODAL.set(true);
    let result = show();
    IN_MODAL.set(false);
    result
}

fn cancel_modal_on_exit(hwnd: HWND) {
    // TrackPopupMenu and MessageBox pump messages before returning. A CLI stop
    // should be able to close them while the outer tray loop is suspended.
    if !IN_MODAL.get() {
        return;
    }
    let controller = RUNTIME_CONTROLLER.with(|active| active.borrow().clone());
    if controller.is_some_and(|controller| controller.should_exit()) {
        unsafe {
            EndMenu();
            let popup = GetLastActivePopup(hwnd);
            if popup != hwnd && GetWindow(popup, GW_OWNER) == hwnd {
                PostMessageW(popup, WM_CLOSE, 0, 0);
            }
        }
    }
}

fn enqueue(event: Event) {
    EVENTS.with(|events| {
        let mut queue = events.borrow_mut();
        if queue.len() == 32 {
            return;
        }
        if matches!(
            event,
            Event::Tick | Event::DpiChanged | Event::ForegroundChanged
        ) && queue
            .iter()
            .any(|old| std::mem::discriminant(old) == std::mem::discriminant(&event))
        {
            return;
        }
        queue.push_back(event);
    });
}

fn create_window() -> io::Result<HWND> {
    EVENTS.with(|events| events.borrow_mut().clear());
    let instance = unsafe { GetModuleHandleW(null()) };
    let class_name = wide("Backstage.TrayPanel");
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        lpfnWndProc: Some(window_proc),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: unsafe { GetSysColorBrush(COLOR_BTNFACE) },
        ..Default::default()
    };
    if unsafe { RegisterClassExW(&class) } == 0
        && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
    {
        return Err(io::Error::last_os_error());
    }
    let registered = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    TASKBAR_CREATED.with(|id| id.set(registered));
    let hwnd = unsafe {
        CreateWindowExW(
            PANEL_EX_STYLE,
            class_name.as_ptr(),
            wide("Backstage").as_ptr(),
            PANEL_STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(hwnd)
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let event = match message {
        TRAY_MESSAGE if ((lparam as u32) >> 16) == ICON_ID => {
            let code = lparam as u32 & 0xFFFF;
            if code == NIN_SELECT || code == (NIN_SELECT | NINF_KEY) || code == WM_CONTEXTMENU {
                let x = (wparam as u16 as i16) as i32;
                let y = (((wparam >> 16) as u16) as i16) as i32;
                let mut point = POINT { x, y };
                if x == -1 && y == -1 {
                    unsafe { GetCursorPos(&mut point) };
                }
                Some(Event::Open(point))
            } else {
                None
            }
        }
        WM_TIMER if wparam == TIMER_ID => {
            cancel_modal_on_exit(hwnd);
            Some(Event::Tick)
        }
        WM_CLOSE => Some(Event::Close),
        WM_ACTIVATE if wparam & 0xFFFF == WA_INACTIVE as usize => Some(Event::Deactivated),
        WM_COMMAND if lparam != 0 => Some(Event::Command {
            id: wparam & 0xFFFF,
            notification: (wparam >> 16) as u32 & 0xFFFF,
        }),
        WM_HOTKEY if wparam == HOTKEY_ID as usize => {
            Some(Event::Hotkey(unsafe { GetForegroundWindow() }))
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => Some(Event::DpiChanged),
        other if other != 0 && TASKBAR_CREATED.with(|id| id.get() == other) => {
            Some(Event::ExplorerRestarted)
        }
        _ => None,
    };
    if let Some(event) = event {
        enqueue(event);
        0
    } else {
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }
}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
