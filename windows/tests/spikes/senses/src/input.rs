use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateGuid, CoCreateInstance};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::SystemServices::MK_LBUTTON;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::EM_REPLACESEL;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BSTR, HRESULT, Interface, w};

use crate::desktop::{Fixture, ForegroundWatch, emit, wait, window_pid};

pub struct Trial<'a> {
    fixture_pid: u32,
    fixture_birth: u64,
    run_nonce: String,
    operation: &'a str,
    activation: &'a str,
}

impl<'a> Trial<'a> {
    pub fn new(fixture: &Fixture, operation: &'a str, activation: &'a str) -> Result<Self> {
        let nonce = unsafe { CoCreateGuid()? };
        Ok(Self {
            fixture_pid: fixture.pid,
            fixture_birth: fixture.birth_time()?,
            run_nonce: format!("{:032x}", nonce.to_u128()),
            operation,
            activation,
        })
    }

    pub fn ready(&self, title: &str, history: &str) -> Result<()> {
        emit(self.annotate(
            "ready",
            json!({"title":title, "history":history, "readyQpc":qpc()?}),
        ))
    }

    fn annotate(&self, event: &str, mut row: Value) -> Value {
        row["event"] = json!(event);
        row["operation"] = json!(self.operation);
        row["activation"] = json!(self.activation);
        row["fixturePid"] = json!(self.fixture_pid);
        row["fixtureBirth100ns"] = json!(self.fixture_birth);
        row["runNonce"] = json!(self.run_nonce);
        row
    }
}

fn qpc() -> Result<i64> {
    let mut ticks = 0;
    unsafe { QueryPerformanceCounter(&mut ticks)? };
    Ok(ticks)
}

pub const OPERATIONS: &[&str] = &[
    "uia-invoke",
    "uia-value",
    "uia-select",
    "uia-expand",
    "uia-toggle",
    "posted-click",
    "posted-key",
    "posted-shortcut",
    "posted-char",
    "edit-insert",
    "posted-hover",
    "posted-scroll",
    "posted-hscroll",
    "posted-drag",
];

struct Automation {
    client: IUIAutomation,
    root: IUIAutomationElement,
    pid: u32,
}

impl Automation {
    fn connect(window: HWND, pid: u32) -> Result<Self> {
        unsafe {
            let client: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let timeouts: IUIAutomation2 = client.cast()?;
            timeouts.SetConnectionTimeout(2000)?;
            timeouts.SetTransactionTimeout(2000)?;
            let root = client.ElementFromHandle(window)?;
            ensure!(
                root.CurrentProcessId()? as u32 == pid,
                "UIA root is outside the launched fixture"
            );
            Ok(Self { client, root, pid })
        }
    }

    fn find(&self, name: &str) -> Result<Option<IUIAutomationElement>> {
        unsafe {
            let value = VARIANT::from(BSTR::from(name));
            let condition = self
                .client
                .CreatePropertyCondition(UIA_NamePropertyId, &value)?;
            let element = match self.root.FindFirst(TreeScope_Descendants, &condition) {
                Ok(element) => element,
                Err(error) if error.code() == E_POINTER => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            ensure!(
                element.CurrentProcessId()? as u32 == self.pid,
                "matching UIA element is outside the launched fixture"
            );
            Ok(Some(element))
        }
    }

    fn has(&self, name: &str) -> Result<bool> {
        Ok(self.find(name)?.is_some())
    }
}

fn pattern<T: Interface>(element: &IUIAutomationElement, id: UIA_PATTERN_ID) -> Result<Option<T>> {
    unsafe {
        match element.GetCurrentPatternAs(id) {
            Ok(pattern) => Ok(Some(pattern)),
            Err(error)
                if [E_POINTER, E_NOINTERFACE, HRESULT(UIA_E_NOTSUPPORTED as i32)]
                    .contains(&error.code()) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn post(window: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<()> {
    ensure!(
        !window.is_invalid() && unsafe { IsWindow(Some(window)) }.as_bool(),
        "posted message target vanished"
    );
    unsafe { PostMessageW(Some(window), msg, WPARAM(wparam), LPARAM(lparam))? };
    Ok(())
}

fn send(window: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<()> {
    let outcome = unsafe {
        SendMessageTimeoutW(
            window,
            msg,
            WPARAM(wparam),
            LPARAM(lparam),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT | SMTO_BLOCK,
            1000,
            None,
        )
    };
    ensure!(
        outcome.0 != 0,
        "message {msg:#x} could not be delivered within the timeout"
    );
    Ok(())
}

fn pretend(window: HWND) -> Result<()> {
    send(window, WM_NCACTIVATE, 1, 0)?;
    send(window, WM_ACTIVATE, WA_ACTIVE as usize, 0)?;
    send(window, WM_SETFOCUS, 0, 0)
}

fn belongs(root: HWND, window: HWND) -> bool {
    !window.is_invalid()
        && (root == window || unsafe { IsChild(root, window) }.as_bool())
        && window_pid(root) != 0
        && window_pid(root) == window_pid(window)
}

fn midpoint(element: &IUIAutomationElement) -> Result<POINT> {
    let r = unsafe { element.CurrentBoundingRectangle()? };
    ensure!(
        r.right > r.left && r.bottom > r.top,
        "element has no screen rectangle"
    );
    Ok(POINT {
        x: r.left + (r.right - r.left) / 2,
        y: r.top + (r.bottom - r.top) / 2,
    })
}

fn point_param(point: POINT) -> Result<isize> {
    let x = i16::try_from(point.x)?;
    let y = i16::try_from(point.y)?;
    Ok((u32::from(x as u16) | (u32::from(y as u16) << 16)) as isize)
}

fn client_position(window: HWND, mut screen: POINT) -> Result<POINT> {
    ensure!(
        unsafe { ScreenToClient(window, &mut screen) }.as_bool(),
        "map point to target client"
    );
    Ok(screen)
}

fn mouse_target(root: HWND, screen: POINT) -> Result<HWND> {
    let mut current = root;
    loop {
        let point = client_position(current, screen)?;
        let mut bounds = RECT::default();
        unsafe { GetClientRect(current, &mut bounds)? };
        ensure!(
            point.x >= 0 && point.y >= 0 && point.x < bounds.right && point.y < bounds.bottom,
            "pointer action is outside the selected fixture client"
        );
        let child = unsafe {
            ChildWindowFromPointEx(
                current,
                point,
                CWP_SKIPDISABLED | CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT,
            )
        };
        if child == current || !belongs(root, child) {
            return Ok(current);
        }
        current = child;
    }
}

fn mouse(operation: &str, root: HWND, point: POINT) -> Result<()> {
    let window = mouse_target(root, point)?;
    let client = client_position(window, point)?;
    let pos = point_param(client)?;
    match operation {
        "posted-hover" => post(window, WM_MOUSEMOVE, 0, pos),
        "posted-scroll" | "posted-hscroll" => post(
            window,
            if operation == "posted-scroll" {
                WM_MOUSEWHEEL
            } else {
                WM_MOUSEHWHEEL
            },
            ((-120i16) as u16 as usize) << 16,
            point_param(point)?,
        ),
        "posted-drag" => {
            post(window, WM_MOUSEMOVE, 0, pos)?;
            post(window, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, pos)?;
            let end = point_param(POINT {
                x: client.x + 5,
                y: client.y + 5,
            })?;
            post(window, WM_MOUSEMOVE, MK_LBUTTON.0 as usize, end)?;
            post(window, WM_LBUTTONUP, 0, end)
        }
        _ => {
            post(window, WM_MOUSEMOVE, 0, pos)?;
            post(window, WM_LBUTTONDOWN, MK_LBUTTON.0 as usize, pos)?;
            post(window, WM_LBUTTONUP, 0, pos)
        }
    }
}

fn key_target(root: HWND, field: &IUIAutomationElement) -> Result<(HWND, &'static str)> {
    let thread = unsafe { GetWindowThreadProcessId(root, None) };
    let mut gui = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(thread, &mut gui) }.is_ok()
        && gui.hwndFocus != root
        && belongs(root, gui.hwndFocus)
    {
        return Ok((gui.hwndFocus, "focused-child"));
    }
    let native = unsafe { field.CurrentNativeWindowHandle()? };
    if native != root && belongs(root, native) {
        return Ok((native, "native-field"));
    }
    Ok((root, "fixture-root"))
}

fn key(window: HWND, code: VIRTUAL_KEY, down: bool) -> Result<()> {
    let scan = unsafe { MapVirtualKeyW(code.0.into(), MAPVK_VK_TO_VSC) };
    let state = if down { 0 } else { (1 << 30) | (1 << 31) };
    post(
        window,
        if down { WM_KEYDOWN } else { WM_KEYUP },
        code.0.into(),
        (state | (scan << 16) | 1) as isize,
    )
}

fn result(outcome: &str, detail: impl Into<Value>) -> Value {
    json!({"outcome":outcome,"detail":detail.into()})
}

fn observed<T>(expected: T, mut read: impl FnMut() -> Result<T>) -> Result<Value>
where
    T: PartialEq + Into<Value>,
{
    let mut latest = None;
    let found = wait(Duration::from_millis(900), || {
        let value = read()?;
        let matches = value == expected;
        latest = Some(value);
        Ok(matches.then_some(()))
    })?
    .is_some();
    Ok(json!({
        "outcome":if found {"observed"} else {"delivery-unconfirmed"},
        "expected":expected.into(),
        "observed":latest.context("missing observation")?.into(),
    }))
}

fn run_operation(
    operation: &str,
    window: HWND,
    uia: &Automation,
    watch: &ForegroundWatch,
) -> Result<Value> {
    let name = match operation {
        "uia-invoke" | "posted-click" => "Increment",
        "uia-select" => "Beta",
        "uia-expand" => "Fixture",
        "uia-toggle" => "Increment",
        "posted-hover" | "posted-scroll" | "posted-hscroll" | "posted-drag" => "Items",
        _ => "Text",
    };
    let element = wait(Duration::from_secs(3), || uia.find(name))?;
    let Some(element) = element else {
        return Ok(result(
            "unsupported",
            format!("UIA element {name} was absent"),
        ));
    };
    watch.unchanged()?;
    match operation {
        "uia-invoke" | "posted-click" => {
            if !uia.has("Counter: 0")? {
                return Ok(result("inconclusive", "fresh counter could not be read"));
            }
            if operation == "uia-invoke" {
                let Some(invoke) =
                    pattern::<IUIAutomationInvokePattern>(&element, UIA_InvokePatternId)?
                else {
                    return Ok(result("unsupported", "InvokePattern absent"));
                };
                unsafe { invoke.Invoke()? };
            } else {
                mouse(operation, window, midpoint(&element)?)?;
            }
            observed(true, || uia.has("Counter: 1"))
        }
        "uia-select" => {
            let Some(selection) =
                pattern::<IUIAutomationSelectionItemPattern>(&element, UIA_SelectionItemPatternId)?
            else {
                return Ok(result("unsupported", "SelectionItemPattern absent"));
            };
            if unsafe { selection.CurrentIsSelected()? }.as_bool() {
                return Ok(result("inconclusive", "fresh Beta was already selected"));
            }
            unsafe { selection.Select()? };
            observed(true, || {
                Ok(unsafe { selection.CurrentIsSelected()? }.as_bool())
            })
        }
        "uia-toggle" => {
            let Some(toggle) =
                pattern::<IUIAutomationTogglePattern>(&element, UIA_TogglePatternId)?
            else {
                return Ok(result(
                    "unsupported",
                    "fixture Increment exposes no TogglePattern",
                ));
            };
            let before = unsafe { toggle.CurrentToggleState()? };
            unsafe { toggle.Toggle()? };
            observed(true, || {
                Ok(unsafe { toggle.CurrentToggleState()? } != before)
            })
        }
        "uia-expand" => {
            let Some(expand) = pattern::<IUIAutomationExpandCollapsePattern>(
                &element,
                UIA_ExpandCollapsePatternId,
            )?
            else {
                return Ok(result("unsupported", "ExpandCollapsePattern absent"));
            };
            if unsafe { expand.CurrentExpandCollapseState()? } != ExpandCollapseState_Collapsed {
                return Ok(result(
                    "inconclusive",
                    "menu started in a state other than collapsed",
                ));
            }
            unsafe { expand.Expand()? };
            observed(true, || {
                Ok(unsafe { expand.CurrentExpandCollapseState()? } == ExpandCollapseState_Expanded)
            })
        }
        "posted-hover" | "posted-scroll" | "posted-hscroll" | "posted-drag" => {
            let point = midpoint(&element)?;
            mouse(operation, window, point)?;
            Ok(result(
                "queued-unobserved",
                "fixture has no gesture acknowledgement",
            ))
        }
        _ => {
            let Some(value) = pattern::<IUIAutomationValuePattern>(&element, UIA_ValuePatternId)?
            else {
                return Ok(result(
                    "unsupported",
                    "ValuePattern absent for the text readback",
                ));
            };
            let read = || Ok(unsafe { value.CurrentValue()? }.to_string());
            let initial = read()?;
            if !initial.is_empty() {
                return Ok(result("inconclusive", "fresh text field was not empty"));
            }
            if operation == "uia-value" {
                unsafe { value.SetValue(&BSTR::from("probe"))? };
                return observed("probe".to_string(), read);
            }
            let (receiver, target) = key_target(window, &element)?;
            let expected = match operation {
                "edit-insert" => {
                    let mut name = [0; 32];
                    let length = unsafe { GetClassNameW(receiver, &mut name) } as usize;
                    if !String::from_utf16_lossy(&name[..length]).eq_ignore_ascii_case("Edit") {
                        return Ok(result("unsupported", "target is not a native Edit control"));
                    }
                    send(
                        receiver,
                        EM_REPLACESEL,
                        1,
                        w!("probe").as_ptr().addr() as isize,
                    )?;
                    "probe"
                }
                "posted-char" => {
                    post(receiver, WM_CHAR, 'λ' as usize, 1)?;
                    "λ"
                }
                "posted-key" => {
                    key(receiver, VK_A, true)?;
                    key(receiver, VK_A, false)?;
                    "a"
                }
                "posted-shortcut" => {
                    unsafe { value.SetValue(&BSTR::from("seed"))? };
                    if read()? != "seed" {
                        return Ok(result(
                            "inconclusive",
                            "control text for the shortcut did not take",
                        ));
                    }
                    watch.unchanged()?;
                    key(receiver, VK_CONTROL, true)?;
                    key(receiver, VK_A, true)?;
                    key(receiver, VK_A, false)?;
                    key(receiver, VK_CONTROL, false)?;
                    post(receiver, WM_CHAR, 'λ' as usize, 1)?;
                    "λ"
                }
                _ => anyhow::bail!("unknown operation"),
            };
            let mut outcome = observed(expected.to_string(), read)?;
            outcome["target"] = json!(target);
            Ok(outcome)
        }
    }
}

pub fn run(trial: &Trial<'_>, window: HWND, watch: &ForegroundWatch) -> Result<u8> {
    // Keep setup, routing and actual fixture effect separate in the output.
    watch.unchanged()?;
    let started = qpc()?;
    let outcome = (|| {
        if trial.activation == "pretend" {
            pretend(window).context("pretend activation messages")?;
            watch.unchanged()?;
        }
        let uia = Automation::connect(window, trial.fixture_pid)?;
        run_operation(trial.operation, window, &uia, watch)
    })();
    let mut outcome = match outcome {
        Ok(reading) => reading,
        Err(error) => result("operation-error", format!("{error:#}")),
    };
    outcome["observation"] = watch.observation()?;
    let unchanged = watch.unchanged();
    outcome["actionStartQpc"] = json!(started);
    outcome["actionEndQpc"] = json!(qpc()?);
    let exit = if outcome["outcome"] == "observed" {
        0
    } else {
        2
    };
    emit(trial.annotate("input-result", outcome))?;
    unchanged?;
    Ok(exit)
}
