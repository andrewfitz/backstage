//! Fail-closed observation of the console session and display power.

use std::{
    cell::RefCell,
    io,
    mem::{offset_of, size_of},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use backstage_guard::GuardLease;
use windows_sys::Win32::{
    Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Power::{
            HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
            RegisterSuspendResumeNotification, UnregisterPowerSettingNotification,
            UnregisterSuspendResumeNotification,
        },
        RemoteDesktop::{
            NOTIFY_FOR_ALL_SESSIONS, ProcessIdToSessionId, WTS_SESSIONSTATE_UNLOCK, WTSActive,
            WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSINFOEXW, WTSQuerySessionInformationW,
            WTSRegisterSessionNotification, WTSSessionInfoEx, WTSUnRegisterSessionNotification,
        },
        SystemServices::{GUID_CONSOLE_DISPLAY_STATE, GUID_SESSION_DISPLAY_STATUS, PowerMonitorOn},
        Threading::GetCurrentProcessId,
    },
    UI::WindowsAndMessaging::*,
};
use windows_sys::core::w;

const POLL: Duration = Duration::from_millis(100);
const FRESHNESS: Duration = Duration::from_millis(750);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
const TIMER_ID: usize = 1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ConsoleObservation {
    pub on_console: bool,
    pub real_display_on: bool,
    pub session_display_on: bool,
    pub generation: u64,
    pub topology_generation: u64,
}

pub struct ConsoleObserver {
    shared: Arc<Shared>,
    query: thread::Thread,
}

struct Shared {
    state: Mutex<State>,
    stopped: AtomicBool,
    session: u32,
}

#[derive(Default)]
struct State {
    observed: ConsoleObservation,
    last_message: Option<Instant>,
    last_query: Option<Instant>,
    session_epoch: u64,
    stopped: bool,
    locked: bool,
    detached: bool,
    suspended: bool,
    refresh_power: bool,
    guard: Option<GuardLease>,
}

impl State {
    fn revoke_guard(&mut self) {
        if let Some(lease) = self.guard.take() {
            lease.revoke();
        }
    }

    fn bind_guard(&mut self, expected: ConsoleObservation, now: Instant) -> Option<GuardLease> {
        if self.snapshot(now) != expected
            || !expected.on_console
            || !expected.real_display_on
            || !expected.session_display_on
            || self.guard.as_ref().is_some_and(GuardLease::is_live)
        {
            return None;
        }
        let lease = GuardLease::new();
        self.guard = Some(lease.clone());
        Some(lease)
    }

    fn invalidate(&mut self) {
        self.revoke_guard();
        self.observed.generation = self.observed.generation.saturating_add(1);
    }

    fn layout_change(&mut self) {
        self.revoke_guard();
        self.observed.topology_generation = self.observed.topology_generation.saturating_add(1);
    }

    fn invalidate_session(&mut self) {
        self.invalidate();
        self.observed.on_console = false;
        self.session_epoch = self.session_epoch.saturating_add(1);
    }

    fn invalidate_power(&mut self, refresh: bool) {
        self.invalidate();
        self.observed.real_display_on = false;
        self.observed.session_display_on = false;
        self.refresh_power = refresh;
    }

    fn expire(&mut self, now: Instant) {
        let stale = |last: Instant| now.saturating_duration_since(last) >= FRESHNESS;
        if self.last_message.is_some_and(stale) {
            self.last_message = None;
            self.invalidate_session();
            self.invalidate_power(!self.suspended);
        }
        if self.last_query.is_some_and(stale) {
            self.last_query = None;
            self.invalidate_session();
        }
    }

    fn power(&mut self, console: bool, on: bool) {
        if self.suspended || self.refresh_power {
            return;
        }
        if console {
            self.observed.real_display_on = on;
        } else {
            self.observed.session_display_on = on;
        }
        if !on {
            self.invalidate();
        }
    }

    fn suspend(&mut self, suspended: bool) {
        self.suspended = suspended;
        self.invalidate_session();
        self.invalidate_power(!suspended);
    }

    fn session_change(&mut self, own: bool, event: u32) {
        if own {
            match event {
                WTS_SESSION_LOCK => self.locked = true,
                WTS_SESSION_UNLOCK => self.locked = false,
                WTS_CONSOLE_DISCONNECT | WTS_REMOTE_CONNECT => self.detached = true,
                WTS_CONSOLE_CONNECT => self.detached = false,
                _ => (),
            }
        }
        if own || matches!(event, WTS_CONSOLE_CONNECT | WTS_CONSOLE_DISCONNECT) {
            self.invalidate_session();
        }
        if matches!(event, WTS_CONSOLE_CONNECT | WTS_CONSOLE_DISCONNECT)
            || (own && matches!(event, WTS_REMOTE_CONNECT | WTS_REMOTE_DISCONNECT))
        {
            self.invalidate_power(!self.suspended);
        }
    }

    fn session_result(&mut self, started: Instant, now: Instant, epoch: u64, eligible: bool) {
        self.expire(now);
        if epoch != self.session_epoch || now.saturating_duration_since(started) >= FRESHNESS {
            return;
        }
        self.last_query = Some(now);
        let allowed = eligible && !self.locked && !self.detached && !self.suspended;
        if !allowed && self.observed.on_console {
            self.invalidate_session();
        }
        self.observed.on_console = allowed;
    }

    fn snapshot(&mut self, now: Instant) -> ConsoleObservation {
        self.expire(now);
        if self.last_message.is_none() {
            return ConsoleObservation {
                generation: self.observed.generation,
                topology_generation: self.observed.topology_generation,
                ..ConsoleObservation::default()
            };
        }
        self.observed
    }
}

impl ConsoleObserver {
    pub fn start() -> io::Result<Self> {
        let mut session = 0;
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            stopped: AtomicBool::new(false),
            session,
        });
        let (ready, startup) = mpsc::sync_channel(1);
        let events = Arc::clone(&shared);
        thread::Builder::new()
            .name("backstage-console-events".into())
            .spawn(move || watch_events(events, ready))?;
        if let Err(error) = startup
            .recv_timeout(STARTUP_TIMEOUT)
            .map_err(io::Error::other)
            .and_then(|result| result)
        {
            shared.stopped.store(true, Ordering::Release);
            return Err(error);
        }
        let sampled = Arc::clone(&shared);
        let query = match thread::Builder::new()
            .name("backstage-console-session".into())
            .spawn(move || sample_session(sampled))
        {
            Ok(query) => query.thread().clone(),
            Err(error) => {
                shared.stopped.store(true, Ordering::Release);
                return Err(error);
            }
        };
        Ok(Self { shared, query })
    }

    pub fn bind_guard(&self, expected: ConsoleObservation) -> Option<GuardLease> {
        let mut state = self.shared.state.lock().ok()?;
        if self.shared.stopped.load(Ordering::Acquire) {
            return None;
        }
        state.bind_guard(expected, Instant::now())
    }

    pub fn snapshot(&self) -> ConsoleObservation {
        // A panicking observer must never make a prior positive observation usable.
        let Ok(mut state) = self.shared.state.lock() else {
            return ConsoleObservation {
                generation: u64::MAX,
                topology_generation: u64::MAX,
                ..ConsoleObservation::default()
            };
        };
        if self.shared.stopped.load(Ordering::Acquire) && !state.stopped {
            state.stopped = true;
            state.last_message = None;
            state.invalidate_session();
            state.invalidate_power(false);
        }
        state.snapshot(Instant::now())
    }
}

impl Drop for ConsoleObserver {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.revoke_guard();
        self.query.unpark();
    }
}

fn sample_session(shared: Arc<Shared>) {
    while !shared.stopped.load(Ordering::Acquire) {
        let started = Instant::now();
        let epoch = match shared.state.lock() {
            Ok(mut state) => {
                state.expire(started);
                state.session_epoch
            }
            Err(_) => return,
        };
        let eligible = active_unlocked_console(shared.session);
        let Ok(mut state) = shared.state.lock() else {
            return;
        };
        state.session_result(started, Instant::now(), epoch, eligible);
        drop(state);
        thread::park_timeout(POLL);
    }
}

fn active_unlocked_console(session: u32) -> bool {
    // WTSGetActiveConsoleSessionId returns MAXDWORD while attaching or detaching.
    if session == u32::MAX || unsafe { WTSGetActiveConsoleSessionId() } != session {
        return false;
    }
    let mut buffer = ptr::null_mut();
    let mut bytes = 0;
    let success = unsafe {
        WTSQuerySessionInformationW(
            ptr::null_mut(),
            session,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    };
    let mut eligible = false;
    if success != 0 && !buffer.is_null() && bytes as usize >= size_of::<WTSINFOEXW>() {
        let info = unsafe { buffer.cast::<WTSINFOEXW>().read_unaligned() };
        if info.Level == 1 {
            let info = unsafe { info.Data.WTSInfoExLevel1 };
            eligible = info.SessionId == session
                && info.SessionState == WTSActive
                && info.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32;
        }
    }
    if !buffer.is_null() {
        unsafe { WTSFreeMemory(buffer.cast()) };
    }
    eligible && unsafe { WTSGetActiveConsoleSessionId() } == session
}

thread_local! {
    static LISTENER: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

fn watch_events(shared: Arc<Shared>, ready: mpsc::SyncSender<io::Result<()>>) {
    LISTENER.with(|listener| *listener.borrow_mut() = Some(Arc::clone(&shared)));
    let result = listen(&shared, &ready);
    shared.stopped.store(true, Ordering::Release);
    shared
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .revoke_guard();
    if let Err(error) = result {
        let _ = ready.try_send(Err(error));
    }
    LISTENER.with(|listener| listener.borrow_mut().take());
}

fn listen(shared: &Shared, ready: &mpsc::SyncSender<io::Result<()>>) -> io::Result<()> {
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    if instance.is_null() {
        return Err(io::Error::last_os_error());
    }
    let class = w!("Backstage.ConsoleObserver");
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: class,
        ..WNDCLASSW::default()
    };
    if unsafe { RegisterClassW(&window_class) } == 0 {
        // Each listener uses the same module and window procedure.
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }
    // A hidden top-level window receives the system broadcasts needed here.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            class,
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return Err(io::Error::last_os_error());
    }
    let window = EventWindow::new(hwnd)?;
    let mut power = PowerNotifications::register(hwnd)?;
    if let Ok(mut state) = shared.state.lock() {
        state.last_message = Some(Instant::now());
    }
    if ready.send(Ok(())).is_err() {
        return Ok(());
    }
    let mut message = MSG::default();
    while !shared.stopped.load(Ordering::Acquire) {
        match unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } {
            -1 => return Err(io::Error::last_os_error()),
            0 => break,
            _ => (),
        }
        if message.hwnd == window.hwnd && message.message == WM_TIMER && message.wParam == TIMER_ID
        {
            let refresh = {
                let mut state = shared
                    .state
                    .lock()
                    .map_err(|_| io::Error::other("console observation unavailable"))?;
                let now = Instant::now();
                state.expire(now);
                state.last_message = Some(now);
                std::mem::take(&mut state.refresh_power)
            };
            if refresh {
                // Register after invalidating old power evidence and only accept
                // a fresh notification from the system before enabling again.
                drop(power);
                power = PowerNotifications::register(hwnd)?;
            }
        } else {
            unsafe { DispatchMessageW(&message) };
        }
    }
    drop(power);
    Ok(())
}

struct EventWindow {
    hwnd: HWND,
    wts_registered: bool,
    suspend: HPOWERNOTIFY,
}

impl EventWindow {
    fn new(hwnd: HWND) -> io::Result<Self> {
        let mut window = Self {
            hwnd,
            wts_registered: false,
            suspend: 0,
        };
        if unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_ALL_SESSIONS) } == 0 {
            return Err(io::Error::last_os_error());
        }
        window.wts_registered = true;
        window.suspend =
            unsafe { RegisterSuspendResumeNotification(hwnd, DEVICE_NOTIFY_WINDOW_HANDLE) };
        if window.suspend == 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { SetTimer(hwnd, TIMER_ID, POLL.as_millis() as u32, None) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(window)
    }
}

impl Drop for EventWindow {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_ID);
            if self.suspend != 0 {
                UnregisterSuspendResumeNotification(self.suspend);
            }
            if self.wts_registered {
                WTSUnRegisterSessionNotification(self.hwnd);
            }
            DestroyWindow(self.hwnd);
        }
    }
}

struct PowerNotifications {
    console: HPOWERNOTIFY,
    session: HPOWERNOTIFY,
}

impl PowerNotifications {
    fn register(hwnd: HWND) -> io::Result<Self> {
        let mut power = Self {
            console: 0,
            session: 0,
        };
        power.console = unsafe {
            RegisterPowerSettingNotification(
                hwnd,
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        };
        if power.console == 0 {
            return Err(io::Error::last_os_error());
        }
        power.session = unsafe {
            RegisterPowerSettingNotification(
                hwnd,
                &GUID_SESSION_DISPLAY_STATUS,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        };
        if power.session == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(power)
    }
}

impl Drop for PowerNotifications {
    fn drop(&mut self) {
        for handle in [self.console, self.session] {
            if handle != 0 {
                unsafe { UnregisterPowerSettingNotification(handle) };
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_POWERBROADCAST | WM_WTSSESSION_CHANGE | WM_DISPLAYCHANGE => {
            LISTENER.with(|listener| {
                let listener = listener.borrow();
                let Some(shared) = listener.as_ref() else {
                    return;
                };
                let Ok(mut state) = shared.state.lock() else {
                    return;
                };
                state.expire(Instant::now());
                match message {
                    WM_DISPLAYCHANGE => state.layout_change(),
                    WM_WTSSESSION_CHANGE => {
                        state.session_change(lparam as u32 == shared.session, wparam as u32)
                    }
                    _ => match wparam as u32 {
                        PBT_APMSUSPEND => state.suspend(true),
                        PBT_APMRESUMECRITICAL | PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                            state.suspend(false)
                        }
                        PBT_POWERSETTINGCHANGE if lparam == 0 => {
                            let refresh = !state.suspended;
                            state.invalidate_power(refresh);
                        }
                        PBT_POWERSETTINGCHANGE => {
                            let data = lparam as *const POWERBROADCAST_SETTING;
                            let setting =
                                unsafe { ptr::addr_of!((*data).PowerSetting).read_unaligned() };
                            let console = same_guid(setting, GUID_CONSOLE_DISPLAY_STATE);
                            if console || same_guid(setting, GUID_SESSION_DISPLAY_STATUS) {
                                let size =
                                    unsafe { ptr::addr_of!((*data).DataLength).read_unaligned() };
                                let on = size as usize == size_of::<u32>()
                                    && unsafe {
                                        data.cast::<u8>()
                                            .add(offset_of!(POWERBROADCAST_SETTING, Data))
                                            .cast::<u32>()
                                            .read_unaligned()
                                            == PowerMonitorOn as u32
                                    };
                                state.power(console, on);
                            }
                        }
                        _ => (),
                    },
                }
            });
            if message == WM_POWERBROADCAST { 1 } else { 0 }
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn same_guid(left: windows_sys::core::GUID, right: windows_sys::core::GUID) -> bool {
    left.data1 == right.data1
        && left.data2 == right.data2
        && left.data3 == right.data3
        && left.data4 == right.data4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_requires_fresh_evidence_and_preserves_invalidation() {
        let now = Instant::now();
        let mut state = State::default();
        assert_eq!(state.snapshot(now), ConsoleObservation::default());
        state.last_message = Some(now);
        state.session_result(now, now, 0, true);
        state.power(false, true);
        assert!(state.snapshot(now).session_display_on);
        assert!(!state.snapshot(now).real_display_on);
        state.power(true, true);
        let ready = state.snapshot(now);
        assert!(ready.on_console && ready.real_display_on);
        state.layout_change();
        let changed = state.snapshot(now);
        assert!(changed.topology_generation > ready.topology_generation);
        assert!(changed.generation == ready.generation && changed.real_display_on);

        state.session_change(true, WTS_SESSION_LOCK);
        state.session_result(now, now, state.session_epoch, true);
        assert!(!state.snapshot(now).on_console);
        state.session_change(true, WTS_SESSION_UNLOCK);
        state.session_result(now, now, state.session_epoch, true);
        state.power(true, false);
        state.power(true, true);
        let recovered = state.snapshot(now);
        assert!(recovered.on_console && recovered.real_display_on);
        assert!(recovered.generation > ready.generation);

        let late = now + FRESHNESS;
        let stale = state.snapshot(late);
        assert!(!stale.on_console && !stale.real_display_on);
        assert!(stale.generation > recovered.generation);
        state.last_message = Some(late);
        state.suspend(true);
        state.power(true, true);
        state.suspend(false);
        state.session_result(late, late, state.session_epoch, true);
        assert!(!state.snapshot(late).real_display_on);
        state.refresh_power = false;
        state.power(true, true);
        let resumed = state.snapshot(late);
        assert!(resumed.on_console && resumed.real_display_on);
        assert!(resumed.generation > stale.generation);
    }
    #[test]
    fn guard_lease_revokes_on_layout_power_and_session_changes() {
        let now = Instant::now();
        let mut state = State::default();
        state.last_message = Some(now);
        state.session_result(now, now, 0, true);
        state.power(true, true);
        state.power(false, true);

        let first = state.snapshot(now);
        let lease = state.bind_guard(first, now).unwrap();
        assert!(state.bind_guard(first, now).is_none());
        state.layout_change();
        assert!(!lease.is_live());
        assert!(state.bind_guard(first, now).is_none());

        let refreshed = state.snapshot(now);
        let lease = state.bind_guard(refreshed, now).unwrap();
        state.power(false, false);
        state.power(false, true);
        assert!(!lease.is_live());
        assert!(state.bind_guard(refreshed, now).is_none());

        let refreshed = state.snapshot(now);
        let lease = state.bind_guard(refreshed, now).unwrap();
        state.session_change(true, WTS_SESSION_LOCK);
        assert!(!lease.is_live());
        let locked = state.snapshot(now);
        assert!(state.bind_guard(locked, now).is_none());
    }

    #[test]
    fn stale_console_cannot_keep_a_bound_guard_lease() {
        let now = Instant::now();
        let mut state = State::default();
        state.last_message = Some(now);
        state.session_result(now, now, 0, true);
        state.power(true, true);
        state.power(false, true);
        let ready = state.snapshot(now);
        let lease = state.bind_guard(ready, now).unwrap();

        assert!(state.bind_guard(ready, now + FRESHNESS).is_none());
        assert!(!lease.is_live());
    }
}
