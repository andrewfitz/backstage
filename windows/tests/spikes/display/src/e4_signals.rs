//! Independent read-only inputs to E4. The hidden window receives notifications.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io::{self, Write},
    ptr::{addr_of, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Devices::DeviceAndDriverInstallation::{
        CM_DEVNODE_STATUS_FLAGS, CM_Get_DevNode_Status, CM_LOCATE_DEVNODE_NORMAL,
        CM_Locate_DevNodeW, CM_PROB, CR_SUCCESS,
    },
    Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Power::{
            HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
            UnregisterPowerSettingNotification,
        },
        RemoteDesktop::{
            WTS_SESSION_INFOW, WTSActive, WTSClientProtocolType, WTSEnumerateSessionsW,
            WTSFreeMemory, WTSQuerySessionInformationW,
        },
        SystemInformation::GetTickCount64,
        SystemServices::GUID_CONSOLE_DISPLAY_STATE,
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow,
        DispatchMessageW, MSG, PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, RegisterClassW,
        WINDOW_STYLE, WM_POWERBROADCAST, WM_QUIT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    },
};
use windows::core::{PCWSTR, PWSTR, w};

const PERIOD: Duration = Duration::from_millis(125);
const CONSOLE_DISPLAY_STATE_TEXT: &str = "6fe69556-704a-47a0-8f24-c28d936fda47";

#[derive(Clone, Copy)]
struct Power {
    value: u32,
    received_at: u64,
    generation: u64,
}

thread_local! {
    static POWER: Cell<Option<Power>> = const { Cell::new(None) };
}

unsafe extern "system" fn observe_power(
    window: HWND,
    message: u32,
    parameter: WPARAM,
    pointer: LPARAM,
) -> LRESULT {
    if message == WM_POWERBROADCAST
        && parameter.0 == PBT_POWERSETTINGCHANGE as usize
        && pointer.0 != 0
    {
        let data = pointer.0 as *const POWERBROADCAST_SETTING;
        let setting = unsafe { addr_of!((*data).PowerSetting).read_unaligned() };
        let length = unsafe { addr_of!((*data).DataLength).read_unaligned() };
        if setting == GUID_CONSOLE_DISPLAY_STATE && length == 4 {
            let value = unsafe { addr_of!((*data).Data).cast::<u32>().read_unaligned() };
            let received_at = unsafe { GetTickCount64() };
            let generation = POWER.get().map_or(1, |previous| {
                previous.generation + u64::from(value != previous.value)
            });
            POWER.set(Some(Power {
                value,
                received_at,
                generation,
            }));
            return LRESULT(1);
        }
    }
    unsafe { DefWindowProcW(window, message, parameter, pointer) }
}

struct Listener {
    window: HWND,
    registration: Option<HPOWERNOTIFY>,
}

impl Listener {
    fn start() -> Result<Self> {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
        let class = w!("BackstageE4SignalObserver");
        let definition = WNDCLASSW {
            lpfnWndProc: Some(observe_power),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        ensure!(
            unsafe { RegisterClassW(&definition) } != 0,
            "Could not register E4 observer window"
        );
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        let mut listener = Self {
            window,
            registration: None,
        };
        listener.registration = Some(unsafe {
            RegisterPowerSettingNotification(
                HANDLE(window.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )?
        });
        Ok(listener)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            if let Some(registration) = self.registration.take() {
                let _ = UnregisterPowerSettingNotification(registration);
            }
            let _ = DestroyWindow(self.window);
        }
    }
}

fn drain_messages() -> Result<()> {
    let mut message = MSG::default();
    for _ in 0..128 {
        if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            return Ok(());
        }
        ensure!(
            message.message != WM_QUIT,
            "E4 notification observer stopped"
        );
        unsafe { DispatchMessageW(&message) };
    }
    anyhow::bail!("E4 notification observer could not drain its message queue")
}

fn adapter_state(adapter: &str) -> Result<(u32, u32)> {
    let input = crate::device::wide(adapter);
    let mut devnode = 0;
    let located = unsafe {
        CM_Locate_DevNodeW(
            &mut devnode,
            PCWSTR(input.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    ensure!(
        located == CR_SUCCESS,
        "Pinned adapter lookup failed: {}",
        located.0
    );
    let mut status = CM_DEVNODE_STATUS_FLAGS::default();
    let mut problem = CM_PROB::default();
    let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devnode, 0) };
    ensure!(
        result == CR_SUCCESS,
        "Pinned adapter status failed: {}",
        result.0
    );
    Ok((status.0, problem.0))
}

struct WtsMemory<T>(*mut T);
impl<T> Drop for WtsMemory<T> {
    fn drop(&mut self) {
        unsafe { WTSFreeMemory(self.0.cast()) };
    }
}

fn session_protocol(id: u32) -> Result<u16> {
    let mut raw = PWSTR::null();
    let mut size = 0;
    unsafe { WTSQuerySessionInformationW(None, id, WTSClientProtocolType, &mut raw, &mut size)? };
    let buffer = WtsMemory(raw.0);
    ensure!(
        !buffer.0.is_null() && size == 2,
        "Invalid WTS protocol response"
    );
    Ok(unsafe { buffer.0.read_unaligned() })
}

fn session_inventory(owner: u32) -> Result<Vec<Value>> {
    let mut raw: *mut WTS_SESSION_INFOW = null_mut();
    let mut count = 0;
    unsafe { WTSEnumerateSessionsW(None, 0, 1, &mut raw, &mut count)? };
    let buffer = WtsMemory(raw);
    ensure!(
        !buffer.0.is_null() && (1..=4096).contains(&count),
        "Invalid WTS session inventory"
    );
    let rows = unsafe { std::slice::from_raw_parts(buffer.0, count as usize) };
    ensure!(
        rows.iter().any(|row| row.SessionId == owner),
        "The owner session disappeared"
    );
    rows.iter()
        .map(|row| {
            let protocol = if row.State == WTSActive {
                Some(session_protocol(row.SessionId).context("Query active session transport")?)
            } else {
                None
            };
            Ok(json!({"id":row.SessionId, "connect":row.State.0, "protocol":protocol}))
        })
        .collect()
}

pub(crate) fn run(adapter: &str, nonce: &str, seconds: u64, owner: u32) -> Result<()> {
    ensure!(
        nonce.len() == 32
            && nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Expected the E4 lowercase run nonce"
    );
    ensure!(
        (1..=600).contains(&seconds),
        "E4 observation duration is outside the allowed range"
    );
    let _listener = Listener::start()?;
    let started = Instant::now();
    let mut next = started;
    let mut output = io::stdout().lock();
    let mut published = false;
    while started.elapsed() < Duration::from_secs(seconds) {
        drain_messages()?;
        if Instant::now() >= next
            && let Some(power) = POWER.get()
        {
            let (status, problem) = adapter_state(adapter)?;
            let sessions = session_inventory(owner)?;
            let at = unsafe { GetTickCount64() };
            writeln!(
                output,
                "{}",
                json!({
                    "event":"signals", "run_nonce":nonce, "owner_session":owner, "ms":at,
                    "adapter": {"instance":adapter, "status":status, "problem":problem},
                    "power": {"setting":CONSOLE_DISPLAY_STATE_TEXT, "notified_ms":power.received_at,
                          "value":power.value, "generation":power.generation},
                    "sessions":sessions,
                })
            )?;
            output.flush()?;
            published = true;
            next = Instant::now() + PERIOD;
        }
        thread::sleep(Duration::from_millis(10));
    }
    ensure!(
        published,
        "No native console display power notification was received"
    );
    Ok(())
}
