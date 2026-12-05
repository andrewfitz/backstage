use super::{GuardActorStatus, GuardLease, GuardScope, GuardSlot, ManagedIntrusion};
use crate::{PauseReason, WindowIdentity, windows};
use backstage_launch::{Monitor, Window};
use std::{
    cell::RefCell,
    ptr::null_mut,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
#[cfg(feature = "e3-probe")]
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM},
    Graphics::Gdi::{
        DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICEW, EnumDisplayDevicesW, GetMonitorInfoW, HMONITOR,
        MONITOR_DEFAULTTONULL, MONITORINFOEXW, MonitorFromPoint,
    },
    System::{
        LibraryLoader::GetModuleHandleW,
        RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId},
        SystemServices::SECURITY_MANDATORY_MEDIUM_RID,
        Threading::{
            GetCurrentProcess, GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            WaitForSingleObject,
        },
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, EDD_GET_DEVICE_INTERFACE_NAME,
            EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetForegroundWindow,
            GetPhysicalCursorPos, GetWindowThreadProcessId, HC_ACTION, HHOOK, LLMHF_INJECTED, MSG,
            MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, QS_ALLINPUT, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL,
            WINEVENT_OUTOFCONTEXT, WM_MOUSEMOVE, WM_QUIT,
        },
    },
};

const POLL: Duration = Duration::from_millis(25);
const OBSERVATION_LIMIT: Duration = Duration::from_millis(75);
const SYNCHRONIZE: u32 = 0x0010_0000;

static OCCUPIED: AtomicBool = AtomicBool::new(false);
thread_local! {
    static CALLBACKS: RefCell<Option<Session>> = const { RefCell::new(None) };
}

pub(super) struct Actor {
    running: Arc<AtomicBool>,
    status: Arc<Mutex<GuardActorStatus>>,
    worker: Option<JoinHandle<()>>,
}

impl Actor {
    pub(super) fn start(
        scope: GuardScope,
        #[cfg(feature = "e3-probe")] probe: Option<super::ProbeScope>,
    ) -> Result<Self, PauseReason> {
        if OCCUPIED.swap(true, Ordering::AcqRel) {
            return Err(PauseReason::HookUnavailable);
        }
        let exclusive = Exclusive;
        let (ready, started) = mpsc::sync_channel(1);
        let running = Arc::new(AtomicBool::new(true));
        let status = Arc::new(Mutex::new(GuardActorStatus::Stopped));
        let thread_running = Arc::clone(&running);
        let thread_status = Arc::clone(&status);
        let worker = thread::Builder::new()
            .name("backstage-desktop-guard".into())
            .spawn(move || {
                let _exclusive = exclusive;
                let terminal = run(
                    scope,
                    thread_running,
                    &thread_status,
                    ready,
                    #[cfg(feature = "e3-probe")]
                    probe,
                );
                *thread_status.lock().unwrap() = terminal;
            })
            .map_err(|_| PauseReason::HookUnavailable)?;
        let actor = Self {
            running,
            status,
            worker: Some(worker),
        };
        started
            .recv()
            .unwrap_or(Err(PauseReason::HookUnavailable))?;
        Ok(actor)
    }

    pub(super) fn status(&self) -> GuardActorStatus {
        *self.status.lock().unwrap()
    }
}

impl Drop for Actor {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Exclusive;
impl Drop for Exclusive {
    fn drop(&mut self) {
        OCCUPIED.store(false, Ordering::Release);
    }
}

struct Hooks {
    foreground: HWINEVENTHOOK,
    cursor: HHOOK,
}

impl Hooks {
    fn install() -> Result<Self, PauseReason> {
        let mut hooks = Self {
            foreground: null_mut(),
            cursor: null_mut(),
        };
        hooks.foreground = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                null_mut(),
                Some(foreground_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        let module = unsafe { GetModuleHandleW(null_mut()) };
        if hooks.foreground.is_null() || module.is_null() {
            return Err(PauseReason::HookUnavailable);
        }
        hooks.cursor = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(cursor_event), module, 0) };
        if hooks.cursor.is_null() {
            return Err(PauseReason::HookUnavailable);
        }
        Ok(hooks)
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        if !self.cursor.is_null() {
            unsafe { UnhookWindowsHookEx(self.cursor) };
        }
        if !self.foreground.is_null() {
            unsafe { UnhookWinEvent(self.foreground) };
        }
    }
}

fn run(
    scope: GuardScope,
    running: Arc<AtomicBool>,
    status: &Mutex<GuardActorStatus>,
    ready: mpsc::SyncSender<Result<(), PauseReason>>,
    #[cfg(feature = "e3-probe")] probe: Option<super::ProbeScope>,
) -> GuardActorStatus {
    let mut session = match Session::new(scope, running) {
        Ok(session) => session,
        Err(reason) => {
            let _ = ready.send(Err(reason));
            return GuardActorStatus::Paused(reason);
        }
    };
    #[cfg(feature = "e3-probe")]
    {
        session.probe = probe;
    }
    let mut msg = MSG::default();
    unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, 0) };
    let hooks = match Hooks::install() {
        Ok(hooks) => hooks,
        Err(reason) => {
            let _ = ready.send(Err(reason));
            return GuardActorStatus::Paused(reason);
        }
    };
    let initial = session.sample();
    if initial != GuardActorStatus::Active {
        let reason = match initial {
            GuardActorStatus::Interruption(_) => PauseReason::ManagedForeground,
            GuardActorStatus::Paused(reason) => reason,
            _ => PauseReason::AuthorityUnavailable,
        };
        let _ = ready.send(Err(reason));
        return initial;
    }

    CALLBACKS.with(|state| *state.borrow_mut() = Some(session));
    *status.lock().unwrap() = GuardActorStatus::Active;
    let _ = ready.send(Ok(()));
    let mut next_sample = Instant::now();
    let terminal = 'pump: loop {
        let current = CALLBACKS.with(|state| {
            let mut state = state.borrow_mut();
            let session = state.as_mut().unwrap();
            if session.pending.is_some() || !session.active() || Instant::now() >= next_sample {
                let current = session.sample();
                next_sample = Instant::now() + POLL;
                current
            } else {
                GuardActorStatus::Active
            }
        });
        if current != GuardActorStatus::Active {
            break current;
        }
        let wait = unsafe {
            MsgWaitForMultipleObjectsEx(
                0,
                std::ptr::null(),
                next_sample
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u32
                    + 1,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if wait != WAIT_OBJECT_0 && wait != WAIT_TIMEOUT {
            break GuardActorStatus::Paused(PauseReason::HookUnavailable);
        }
        // Bound dispatch per iteration so input traffic cannot starve validation.
        for _ in 0..64 {
            if unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            if msg.message == WM_QUIT {
                break 'pump GuardActorStatus::Stopped;
            }
            unsafe { DispatchMessageW(&msg) };
        }
    };
    CALLBACKS.with(|state| *state.borrow_mut() = None);
    drop(hooks);
    terminal
}

struct Session {
    private_session: GuardLease,
    session_id: u32,
    running: Arc<AtomicBool>,
    slots: Vec<Slot>,
    known_focus: Option<(WindowIdentity, WindowIdentity)>,
    last_clear: Option<Instant>,
    pending: Option<GuardActorStatus>,
    #[cfg(feature = "e3-probe")]
    probe: Option<super::ProbeScope>,
}

impl Session {
    fn new(scope: GuardScope, running: Arc<AtomicBool>) -> Result<Self, PauseReason> {
        let mut session_id = 0;
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) } == 0
            || session_id == 0
            || session_id != unsafe { WTSGetActiveConsoleSessionId() }
            || windows::unprivileged_integrity(unsafe { GetCurrentProcess() })?
                != SECURITY_MANDATORY_MEDIUM_RID as u32
            || !windows::ordinary_input_desktop()
        {
            return Err(PauseReason::AuthorityUnavailable);
        }
        // The new worker owns this context for the rest of its lifetime.
        if unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
            .is_null()
        {
            return Err(PauseReason::ObservationUnavailable);
        }
        let slots = scope
            .slots
            .into_iter()
            .map(Slot::new)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            private_session: scope.private_session,
            session_id,
            running,
            slots,
            known_focus: None,
            last_clear: None,
            pending: None,
            #[cfg(feature = "e3-probe")]
            probe: None,
        })
    }

    fn active(&self) -> bool {
        self.running.load(Ordering::Acquire)
            && self.private_session.is_live()
            && self.slots.iter().all(|slot| slot.lease.is_live())
            && self.session_id == unsafe { WTSGetActiveConsoleSessionId() }
    }

    fn sample(&mut self) -> GuardActorStatus {
        if let Some(pending) = self.pending {
            return pending;
        }
        if !self.running.load(Ordering::Acquire) {
            return GuardActorStatus::Stopped;
        }
        if !self.active() {
            return GuardActorStatus::Paused(PauseReason::AuthorityUnavailable);
        }
        if self.slots.iter().any(|slot| !slot.matches_monitor()) {
            return GuardActorStatus::Paused(PauseReason::MonitorChanged);
        }

        let foreground = unsafe { GetForegroundWindow() };
        if let Some(intrusion) = self.intrusion(foreground, None) {
            return GuardActorStatus::Interruption(intrusion);
        }
        let observed = match windows::observe() {
            Ok(observed) => observed,
            Err(reason) => return GuardActorStatus::Paused(reason),
        };
        #[cfg(feature = "e3-probe")]
        if self
            .probe
            .as_ref()
            .is_some_and(|probe| observed.foreground != probe.sink || observed.focus != probe.sink)
        {
            return GuardActorStatus::Paused(PauseReason::ForegroundChanged);
        }
        if self
            .known_focus
            .is_some_and(|known| known != (observed.foreground, observed.focus))
        {
            return GuardActorStatus::Paused(PauseReason::ForegroundChanged);
        }
        for slot in &self.slots {
            if let Err(reason) = observed.check(&slot.windows, &[slot.bounds]) {
                return GuardActorStatus::Paused(reason);
            }
            if slot.managed.iter().any(|window| !window.matches()) {
                return GuardActorStatus::Paused(PauseReason::ManagedIdentityChanged);
            }
        }
        self.known_focus = Some((observed.foreground, observed.focus));
        self.last_clear = Some(Instant::now());
        GuardActorStatus::Active
    }

    fn intrusion(&self, hwnd: HWND, thread: Option<u32>) -> Option<ManagedIntrusion> {
        self.slots
            .iter()
            .flat_map(|slot| &slot.managed)
            .find_map(|window| {
                let identity = window.identity;
                if identity.hwnd != hwnd as usize
                    || thread.is_some_and(|thread| identity.thread != thread)
                    || !window.matches()
                {
                    return None;
                }
                Some(identity)
            })
    }
}

struct Slot {
    bounds: Monitor,
    monitor: HMONITOR,
    device: [u16; 32],
    interface: [u16; 128],
    lease: GuardLease,
    windows: Vec<Window>,
    managed: Vec<ManagedWindow>,
}

impl Slot {
    fn new(slot: GuardSlot) -> Result<Self, PauseReason> {
        let monitor = unsafe {
            MonitorFromPoint(
                POINT {
                    x: slot.bounds.left,
                    y: slot.bounds.top,
                },
                MONITOR_DEFAULTTONULL,
            )
        };
        let info = monitor_info(monitor).ok_or(PauseReason::MonitorChanged)?;
        let mut interface = [0; 128];
        interface[..slot.device_interface.len()].copy_from_slice(&slot.device_interface);
        let native = Self {
            bounds: slot.bounds,
            monitor,
            device: info.szDevice,
            interface,
            lease: slot.lease,
            managed: slot
                .windows
                .iter()
                .map(ManagedWindow::new)
                .collect::<Result<_, _>>()?,
            windows: slot.windows,
        };
        if !native.matches_monitor() {
            return Err(PauseReason::MonitorChanged);
        }
        Ok(native)
    }

    fn matches_monitor(&self) -> bool {
        let Some(info) = monitor_info(self.monitor) else {
            return false;
        };
        let rect = info.monitorInfo.rcMonitor;
        let bounds = Monitor {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        if bounds != self.bounds
            || info.monitorInfo.dwFlags & 1 != 0
            || info.szDevice != self.device
        {
            return false;
        }
        // Verify the current device interface, and reject ambiguous/mirrored sources.
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if unsafe {
            EnumDisplayDevicesW(
                self.device.as_ptr(),
                0,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        } == 0
            || device.StateFlags & DISPLAY_DEVICE_ACTIVE == 0
            || device.DeviceID != self.interface
        {
            return false;
        }
        (unsafe {
            EnumDisplayDevicesW(
                self.device.as_ptr(),
                1,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        }) == 0
    }

    fn contains(&self, point: POINT) -> bool {
        (self.bounds.left..self.bounds.right).contains(&point.x)
            && (self.bounds.top..self.bounds.bottom).contains(&point.y)
    }
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    (!monitor.is_null() && unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } != 0)
        .then_some(info)
}

struct ManagedWindow {
    identity: ManagedIntrusion,
    process: windows::Handle,
}

impl ManagedWindow {
    fn new(window: &Window) -> Result<Self, PauseReason> {
        let error = PauseReason::ManagedIdentityChanged;
        let hwnd = window.hwnd as HWND;
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if thread == 0 || pid != window.pid || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
            return Err(error);
        }
        let process =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            return Err(error);
        }
        let process = windows::Handle(process);
        let identity = windows::process_identity(process.0, pid).map_err(|_| error)?;
        if identity.created_at != window.birth {
            return Err(error);
        }
        let managed = Self {
            identity: ManagedIntrusion {
                hwnd: window.hwnd,
                process: identity,
                thread,
            },
            process,
        };
        if !managed.matches() {
            return Err(error);
        }
        Ok(managed)
    }

    fn matches(&self) -> bool {
        let hwnd = self.identity.hwnd as HWND;
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        thread == self.identity.thread
            && pid == self.identity.process.pid
            && unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_TIMEOUT
    }
}

unsafe extern "system" fn foreground_event(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    thread: u32,
    _: u32,
) {
    if object != 0 || child != 0 || hwnd.is_null() {
        return;
    }
    with_session(|session| {
        if session.pending.is_some() || !session.active() {
            return;
        }
        session.last_clear = None;
        if let Some(intrusion) = session.intrusion(hwnd, Some(thread)) {
            session.pending = Some(GuardActorStatus::Interruption(intrusion));
        }
    });
}

unsafe extern "system" fn cursor_event(code: i32, event: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && event == WM_MOUSEMOVE as WPARAM
        && data != 0
        && with_session(|session| {
            observe_crossing(session, unsafe { &*(data as *const MSLLHOOKSTRUCT) })
        })
        .unwrap_or(false)
    {
        return 1;
    }
    unsafe { CallNextHookEx(null_mut(), code, event, data) }
}

fn observe_crossing(session: &mut Session, event: &MSLLHOOKSTRUCT) -> bool {
    #[cfg(feature = "e3-probe")]
    let started = session.probe.as_ref().and_then(|probe| {
        let generation = probe.timing.generation();
        let captures_clock = probe.timing.captures_clock();
        let qpc = (captures_clock && generation.is_some())
            .then(probe_qpc)
            .flatten();
        let instant = (!captures_clock && generation.is_some()).then(Instant::now);
        (captures_clock || generation.is_some()).then_some((
            generation,
            captures_clock,
            qpc,
            instant,
        ))
    });
    let suppressed = suppress_crossing(session, event);
    #[cfg(feature = "e3-probe")]
    if let (Some((generation, captures_clock, qpc, instant)), Some(probe)) =
        (started, &session.probe)
        && session.slots.iter().any(|slot| slot.contains(event.pt))
    {
        let physical = event.flags & LLMHF_INJECTED == 0;
        if captures_clock {
            let times = qpc.filter(|_| physical).and_then(|qpc| {
                probe_qpc().map(|qpc_end| super::CursorTrialTiming {
                    qpc,
                    qpc_end,
                    target_x: event.pt.x,
                    target_y: event.pt.y,
                })
            });
            probe.timing.record_timed(generation, times, suppressed);
        } else if let (Some(generation), Some(instant), true) = (generation, instant, physical) {
            let elapsed = instant.elapsed().as_nanos();
            probe.timing.record(
                generation,
                u64::try_from(elapsed).unwrap_or(u64::MAX),
                suppressed,
            );
        }
    }
    suppressed
}

#[cfg(feature = "e3-probe")]
fn probe_qpc() -> Option<i64> {
    let mut sample = 0;
    (unsafe { QueryPerformanceCounter(&mut sample) } != 0).then_some(sample)
}

fn suppress_crossing(session: &mut Session, event: &MSLLHOOKSTRUCT) -> bool {
    if event.flags & LLMHF_INJECTED != 0
        || session.pending.is_some()
        || !session
            .last_clear
            .is_some_and(|last| last.elapsed() <= OBSERVATION_LIMIT)
    {
        return false;
    }
    let Some(slot) = session.slots.iter().find(|slot| slot.contains(event.pt)) else {
        return false;
    };
    if !session.active()
        || !session.known_focus.is_some_and(|(foreground, focus)| {
            let hwnd = unsafe { GetForegroundWindow() };
            hwnd == foreground.hwnd as HWND
                && matches_pid(hwnd, foreground.process.pid)
                && windows::keyboard_focus(hwnd).is_ok_and(|focused| {
                    focused == focus.hwnd as HWND && matches_pid(focused, focus.process.pid)
                })
        })
    {
        return false;
    }
    // Match the monitor handle against the worker's recent topology sample.
    // Lease owners revoke before changing output authority or topology.
    if unsafe { MonitorFromPoint(event.pt, MONITOR_DEFAULTTONULL) } != slot.monitor {
        session.pending = Some(GuardActorStatus::Paused(PauseReason::MonitorChanged));
        return false;
    }
    let mut previous = POINT::default();
    if unsafe { GetPhysicalCursorPos(&mut previous) } == 0 {
        return false;
    }
    // Let the user get off a hidden output if the cursor arrived there during a
    // missed transition. Consume a move only from a visible output into this slot.
    let visible = !(unsafe { MonitorFromPoint(previous, MONITOR_DEFAULTTONULL) }).is_null()
        && !session.slots.iter().any(|slot| slot.contains(previous));
    visible && session.active()
}

fn matches_pid(hwnd: HWND, expected: u32) -> bool {
    let mut pid = 0;
    (unsafe { GetWindowThreadProcessId(hwnd, &mut pid) }) != 0 && pid == expected
}

fn with_session<T>(f: impl FnOnce(&mut Session) -> T) -> Option<T> {
    CALLBACKS
        .try_with(|state| {
            let mut state = state.try_borrow_mut().ok()?;
            state.as_mut().map(f)
        })
        .ok()
        .flatten()
}
