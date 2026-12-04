use crate::activation_policy::{Receipt, parse_mac, scoped_case, warm_fixture_entry};
use crate::desktop::{self, emit, ordinary_path, same_path, wait};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::cell::Cell;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::Security::*;
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::SystemServices::SECURITY_MANDATORY_MEDIUM_RID;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WindowsProgramming::GetComputerNameW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, PWSTR, w};

const KIT: &str = r"C:\Program Files\BackstageSensesNativeNicProof";
const IDENTITY: &str = r"C:\Program Files\BackstageNative266ea5d\identity.json";
const RESULTS: &str = r"C:\BackstageE0\senses-native-nic-proof-results";
const WARM_KIT: &str = r"C:\Program Files\BackstageSensesFrameworksWarm";
const WARM_RESULTS: &str = r"C:\BackstageE0\senses-framework-warm-results";
const FRAMEWORK_FIXTURES: &str = r"C:\Program Files\BackstageSensesFrameworks\fixtures";
const YIELD_KIT: &str = r"C:\Program Files\BackstageSensesFrameworksYield";
const YIELD_RESULTS: &str = r"C:\BackstageE0\senses-framework-yield-results";
const FLUTTER_YIELD_KIT: &str = r"C:\Program Files\BackstageSensesFrameworksFlutterYield";
const FLUTTER_YIELD_RESULTS: &str = r"C:\BackstageE0\senses-framework-flutter-yield-results";
const FLUTTER_DELEGATE_KIT: &str = r"C:\Program Files\BackstageSensesFlutterDelegate";
const FLUTTER_DELEGATE_RESULTS: &str = r"C:\BackstageE0\senses-flutter-delegate-results";
const FLUTTER_DELEGATE_V2_KIT: &str = r"C:\Program Files\BackstageSensesFlutterDelegateV2";
const FLUTTER_DELEGATE_V2_RESULTS: &str = r"C:\BackstageE0\senses-flutter-delegate-v2-results";
const FLUTTER_DELEGATE_V3_KIT: &str = r"C:\Program Files\BackstageSensesFlutterDelegateV3";
const FLUTTER_DELEGATE_V3_RESULTS: &str = r"C:\BackstageE0\senses-flutter-delegate-v3-results";
const ELECTRON_DELEGATE_KIT: &str = r"C:\Program Files\BackstageSensesElectronDelegate";
const ELECTRON_DELEGATE_RESULTS: &str = r"C:\BackstageE0\senses-electron-delegate-results";
const ELECTRON_DELEGATE_V2_KIT: &str = r"C:\Program Files\BackstageSensesElectronDelegateV2";
const ELECTRON_DELEGATE_V2_RESULTS: &str = r"C:\BackstageE0\senses-electron-delegate-v2-results";
const ELECTRON_STARTUP_KIT: &str = r"C:\Program Files\BackstageSensesElectronDelegateV3";
const ELECTRON_STARTUP_RESULTS: &str = r"C:\BackstageE0\senses-electron-delegate-v3-results";

pub(crate) struct Permit(());
type ControlProof = (RECT, POINT, u32);

impl Permit {
    pub fn prove(fixture: &Path, go: &Path, done: &Path, operation: &str) -> Result<Self> {
        let kit = Path::new(KIT);
        let running = std::env::current_exe()?;
        ensure!(
            same_path(&running, &kit.join("senses-probe.exe"))
                && same_path(fixture, &kit.join("BackstageWin32Fixture.exe")),
            "owned activation requires the fixed protected ARM64 probe and fixture"
        );
        let case = go.parent().context("activation case directory is absent")?;
        let run = case
            .parent()
            .context("activation run directory is absent")?;
        ensure!(
            run.parent()
                .is_some_and(|parent| same_path(parent, Path::new(RESULTS)))
                && scoped_case(
                    run.file_name()
                        .and_then(|part| part.to_str())
                        .unwrap_or_default(),
                    case.file_name()
                        .and_then(|part| part.to_str())
                        .unwrap_or_default(),
                    operation,
                )
                && go.file_name().is_some_and(|part| part == "go")
                && done == case.join("done"),
            "owned activation requires both gates in the fixed matching input case"
        );
        for path in [&running, fixture, Path::new(IDENTITY), case] {
            ordinary_path(path)?;
        }
        ensure!(
            fixture.is_file() && case.is_dir(),
            "activation inputs are unavailable"
        );
        verify_guest()?;
        require_medium_console()?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(case.join("native-activation.claim"))
            .context("this case already has a native activation claim")?;
        Ok(Self(()))
    }

    pub fn acquire(
        self,
        hwnd: HWND,
        target: ControlProof,
        probe: impl Fn() -> Result<ControlProof>,
    ) -> Result<()> {
        verify_target(hwnd, target, &probe)?;
        if unsafe { GetForegroundWindow() } == hwnd {
            return report("already-foreground", hwnd, 0);
        }

        let requested = unsafe { SetForegroundWindow(hwnd) }.as_bool();
        if wait(Duration::from_millis(300), || {
            Ok((unsafe { GetForegroundWindow() } == hwnd).then_some(()))
        })?
        .is_some()
        {
            verify_target(hwnd, target, &probe)?;
            return report("foreground-observed-after-request", hwnd, 0);
        }

        let point = target.1;
        verify_target(hwnd, target, &probe)?;
        let tag = unsafe { CoCreateGuid()? }.to_u128() as usize;
        ensure!(tag != 0, "empty click evidence tag");
        unsafe { SetCursorPos(point.x, point.y)? };
        verify_target(hwnd, target, &probe)?;
        let mut cursor = POINT::default();
        unsafe { GetPhysicalCursorPos(&mut cursor)? };
        ensure!(
            cursor == point && unsafe { WindowFromPoint(cursor) } == hwnd,
            "cursor is not on the validated owned click point"
        );
        if unsafe { GetForegroundWindow() } == hwnd {
            return report("foreground-observed-after-request", hwnd, 0);
        }

        let _receipt = ArmedReceipt::new(hwnd, point, tag);
        let events = [
            button(MOUSEEVENTF_LEFTDOWN, tag),
            button(MOUSEEVENTF_LEFTUP, tag),
        ];
        let inserted = unsafe { SendInput(&events, size_of::<INPUT>() as i32) };
        emit(json!({
            "event":"native-control-activation-submit", "controlHwnd":hwnd.0.addr(),
            "cooperativeRequestReported":requested, "insertedMouseEvents":inserted
        }))?;
        ensure!(
            inserted == 2,
            "the single owned activation click was incomplete"
        );
        wait(Duration::from_secs(2), || match click_receipt() {
            Receipt::Complete => Ok(Some(())),
            Receipt::Invalid => bail!("owned control rejected the activation click receipt"),
            Receipt::Waiting | Receipt::Down => Ok(None),
        })?
        .context("owned control did not receive both tagged activation messages")?;
        verify_target(hwnd, target, &probe)?;
        report("owned-click", hwnd, 2)
    }
}

pub(crate) struct WarmPermit {
    yield_request: Option<PathBuf>,
    delegate: bool,
    extended_startup: bool,
    flutter_child_diagnostic: bool,
    flutter_msaa_diagnostic: bool,
}

impl WarmPermit {
    pub fn prove(
        profile: &str,
        operation: &str,
        fixture: &Path,
        go: &Path,
        done: &Path,
        arguments: &[OsString],
        fixture_yield: bool,
        delegate: bool,
    ) -> Result<Self> {
        let entry =
            warm_fixture_entry(profile, operation).context("unknown owned warm input case")?;
        let running = std::env::current_exe()?;
        let flutter_v2 = same_path(
            &running,
            &Path::new(FLUTTER_DELEGATE_V2_KIT).join("senses-probe.exe"),
        );
        let flutter_v3 = same_path(
            &running,
            &Path::new(FLUTTER_DELEGATE_V3_KIT).join("senses-probe.exe"),
        );
        let electron_v2 = same_path(
            &running,
            &Path::new(ELECTRON_DELEGATE_V2_KIT).join("senses-probe.exe"),
        );
        let extended_startup = delegate
            && profile == "electron"
            && same_path(
                &running,
                &Path::new(ELECTRON_STARTUP_KIT).join("senses-probe.exe"),
            );
        let (kit, results) = match (delegate, fixture_yield, profile) {
            (true, _, "flutter") if flutter_v3 => {
                (FLUTTER_DELEGATE_V3_KIT, FLUTTER_DELEGATE_V3_RESULTS)
            }
            (true, _, "flutter") if flutter_v2 => {
                (FLUTTER_DELEGATE_V2_KIT, FLUTTER_DELEGATE_V2_RESULTS)
            }
            (true, _, "flutter") => (FLUTTER_DELEGATE_KIT, FLUTTER_DELEGATE_RESULTS),
            (true, _, "electron") if extended_startup => {
                (ELECTRON_STARTUP_KIT, ELECTRON_STARTUP_RESULTS)
            }
            (true, _, "electron") if electron_v2 => {
                (ELECTRON_DELEGATE_V2_KIT, ELECTRON_DELEGATE_V2_RESULTS)
            }
            (true, _, _) => (ELECTRON_DELEGATE_KIT, ELECTRON_DELEGATE_RESULTS),
            (false, true, "flutter") => (FLUTTER_YIELD_KIT, FLUTTER_YIELD_RESULTS),
            (false, true, _) => (YIELD_KIT, YIELD_RESULTS),
            (false, false, _) => (WARM_KIT, WARM_RESULTS),
        };
        let fixtures = if fixture_yield || delegate {
            Path::new(kit).join("fixtures")
        } else {
            PathBuf::from(FRAMEWORK_FIXTURES)
        };
        let expected_fixture = fixtures.join(profile).join(entry);
        let case_name = format!("{profile}-{operation}");
        ensure!(
            same_path(&running, &Path::new(kit).join("senses-probe.exe"))
                && same_path(fixture, &expected_fixture),
            "warm input requires the fixed protected probe and fixture paths"
        );
        let case = go.parent().context("warm input case directory is absent")?;
        let run = case
            .parent()
            .context("warm input run directory is absent")?;
        let run_name = run
            .file_name()
            .and_then(|part| part.to_str())
            .unwrap_or_default();
        ensure!(
            run.parent()
                .is_some_and(|parent| same_path(parent, Path::new(results)))
                && scoped_case(run_name, operation, operation)
                && case
                    .file_name()
                    .is_some_and(|part| part == case_name.as_str())
                && go.file_name().is_some_and(|part| part == "go")
                && done == case.join("done"),
            "warm input requires both gates in the exact matching case"
        );
        let expected_args = if profile == "electron" {
            let mut profile_dir = OsString::from("--user-data-dir=");
            profile_dir.push(run.join("runner-temp").join("electron-profile"));
            vec![
                OsString::from("--force-renderer-accessibility"),
                OsString::from("--disable-background-networking"),
                OsString::from("--disable-component-update"),
                OsString::from("--no-first-run"),
                profile_dir,
                expected_fixture.with_file_name("fixture").into_os_string(),
            ]
        } else {
            Vec::new()
        };
        ensure!(
            arguments == expected_args,
            "unexpected protected warm fixture arguments"
        );
        for path in [&running, fixture, Path::new(IDENTITY), case] {
            ordinary_path(path)?;
        }
        verify_guest()?;
        require_medium_console()?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(case.join("warm-activation.claim"))
            .context("this case already has a warm activation claim")?;
        let yield_request = if delegate {
            Some(case.join("fixture-delegate.json"))
        } else {
            fixture_yield.then(|| case.join("fixture-yield.json"))
        };
        if let Some(path) = &yield_request {
            ensure!(
                !path.exists() && !path.with_extension("json.ack").exists(),
                "fixture yield needs a fresh request and acknowledgement"
            );
        }
        Ok(Self {
            yield_request,
            delegate,
            extended_startup,
            flutter_child_diagnostic: delegate
                && profile == "flutter"
                && (flutter_v2 || flutter_v3),
            flutter_msaa_diagnostic: delegate && profile == "flutter" && flutter_v3,
        })
    }

    pub fn extended_startup(&self) -> bool {
        self.extended_startup
    }

    pub fn flutter_child_diagnostic(&self) -> bool {
        self.flutter_child_diagnostic
    }

    pub fn flutter_msaa_read(&self) -> bool {
        self.flutter_msaa_diagnostic
    }

    pub fn fixture_argument(&self) -> Option<OsString> {
        self.yield_request.as_ref().map(|path| {
            let mut argument = OsString::from(if self.delegate {
                "--backstage-delegate-request="
            } else {
                "--backstage-yield-request="
            });
            argument.push(path);
            argument
        })
    }

    pub fn restore_control(
        self,
        fixture: HWND,
        control: HWND,
        nonce: &str,
        verify_fixture: impl Fn() -> Result<bool>,
    ) -> Result<()> {
        desktop::require_console()?;
        ensure!(
            verify_fixture()?
                && unsafe { GetWindowThreadProcessId(control, None) }
                    == unsafe { GetCurrentThreadId() }
                && unsafe { GetForegroundWindow() } == fixture,
            "warm setup lost the verified fixture or its owned foreground control"
        );
        if let Some(path) = self.yield_request {
            let mut initial = POINT::default();
            unsafe { GetPhysicalCursorPos(&mut initial)? };
            let mut request = json!({
                "pid": desktop::window_pid(fixture),
                "hwnd": fixture.0.addr().to_string(),
                "nonce": nonce
            });
            if self.delegate {
                let mut created = FILETIME::default();
                let mut exited = FILETIME::default();
                let mut kernel = FILETIME::default();
                let mut user = FILETIME::default();
                unsafe {
                    GetProcessTimes(
                        GetCurrentProcess(),
                        &mut created,
                        &mut exited,
                        &mut kernel,
                        &mut user,
                    )?
                };
                let birth =
                    (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
                request["probeBirth"] = json!(birth.to_string());
                request["probeHwnd"] = json!(control.0.addr().to_string());
                request["probePid"] = json!(unsafe { GetCurrentProcessId() });
            }
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?
                .write_all(request.to_string().as_bytes())?;
            let ack = path.with_extension("json.ack");
            let acknowledged = wait(Duration::from_secs(2), || {
                let mut cursor = POINT::default();
                unsafe { GetPhysicalCursorPos(&mut cursor)? };
                ensure!(cursor == initial, "pointer moved during fixture yield");
                let foreground = unsafe { GetForegroundWindow() };
                ensure!(
                    foreground == fixture || foreground == control,
                    "fixture yield moved foreground outside the owned pair"
                );
                let receipt = std::fs::read(&ack)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                if let Some(receipt) = receipt {
                    ensure!(
                        receipt == request,
                        "fixture yield acknowledgement did not bind to its request"
                    );
                    let expected = if self.delegate { fixture } else { control };
                    return Ok((foreground == expected && verify_fixture()?).then_some(()));
                }
                Ok(None)
            })?
            .is_some();
            if self.delegate {
                let can_request = acknowledged
                    && verify_fixture()?
                    && unsafe { GetForegroundWindow() } == fixture;
                if !can_request {
                    emit(json!({
                        "event":"warm-control-restore", "method":"fixture-delegation",
                        "fixtureHwnd":fixture.0.addr(), "controlHwnd":control.0.addr(),
                        "runNonce":nonce, "acknowledged":acknowledged,
                        "requestReported":false, "restored":false
                    }))?;
                    bail!("foreground fixture did not grant the exact delegation");
                }
                let requested = unsafe { SetForegroundWindow(control) }.as_bool();
                let restored = wait(Duration::from_millis(400), || {
                    let mut cursor = POINT::default();
                    unsafe { GetPhysicalCursorPos(&mut cursor)? };
                    ensure!(
                        cursor == initial,
                        "pointer moved during delegated foreground return"
                    );
                    Ok(
                        (unsafe { GetForegroundWindow() } == control && verify_fixture()?)
                            .then_some(()),
                    )
                })?
                .is_some();
                emit(json!({
                    "event":"warm-control-restore", "method":"fixture-delegation",
                    "fixtureHwnd":fixture.0.addr(), "controlHwnd":control.0.addr(),
                    "runNonce":nonce, "acknowledged":true, "requestReported":requested, "restored":restored
                }))?;
                ensure!(restored, "Windows rejected the delegated foreground return");
                return Ok(());
            }
            emit(json!({
                "event":"warm-control-restore", "method":"fixture-self-yield",
                "fixtureHwnd":fixture.0.addr(), "controlHwnd":control.0.addr(),
                "runNonce": nonce, "restored":acknowledged
            }))?;
            ensure!(
                acknowledged,
                "Windows did not return foreground to the owned control after fixture yield"
            );
            return Ok(());
        }
        // Request only the probe's own window. A foreground-lock refusal ends the case.
        let requested = unsafe { SetForegroundWindow(control) }.as_bool();
        let restored = wait(Duration::from_millis(400), || {
            Ok((unsafe { GetForegroundWindow() } == control).then_some(()))
        })?
        .is_some();
        emit(json!({
            "event": "warm-control-restore", "fixtureHwnd": fixture.0.addr(),
            "controlHwnd": control.0.addr(), "requestReported": requested, "restored": restored
        }))?;
        ensure!(
            restored,
            "Windows did not grant foreground to the owned warm control"
        );
        Ok(())
    }
}

fn report(method: &str, hwnd: HWND, received: u32) -> Result<()> {
    emit(json!({"event":"native-control-activation","method":method,
        "controlHwnd":hwnd.0.addr(),"receivedMouseEvents":received}))
}

fn button(flags: MOUSE_EVENT_FLAGS, tag: usize) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                dwExtraInfo: tag,
                ..Default::default()
            },
        },
    }
}

fn point_in(rect: RECT, point: POINT) -> bool {
    rect.left <= point.x && point.x < rect.right && rect.top <= point.y && point.y < rect.bottom
}

fn verify_target(
    hwnd: HWND,
    expected: ControlProof,
    read: &impl Fn() -> Result<ControlProof>,
) -> Result<()> {
    desktop::require_console()?;
    ensure!(
        read()? == expected
            && unsafe { IsWindowEnabled(hwnd) }.as_bool()
            && unsafe { GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId() },
        "owned activation control changed or is disabled"
    );

    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(0, &mut gui)? };
    ensure!(
        !gui.hwndActive.is_invalid()
            && gui.hwndCapture.is_invalid()
            && gui.hwndMenuOwner.is_invalid()
            && (gui.flags & (GUI_INMENU_MODE | GUI_INMOVESIZE)).0 == 0,
        "a menu, pointer capture, or move/resize owns console input"
    );

    let mut class = [0; 64];
    let count = unsafe { GetClassNameW(gui.hwndActive, &mut class) };
    ensure!(
        count > 0
            && String::from_utf16_lossy(&class[..count as usize]) != "#32770"
            && unsafe { GetWindow(gui.hwndActive, GW_OWNER) }.is_err(),
        "an active dialog or owned popup prevents native activation"
    );
    let keys = [
        VK_LBUTTON,
        VK_RBUTTON,
        VK_MBUTTON,
        VK_XBUTTON1,
        VK_XBUTTON2,
        VK_SHIFT,
        VK_CONTROL,
        VK_MENU,
        VK_LWIN,
        VK_RWIN,
    ];
    ensure!(
        keys.iter()
            .all(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } >= 0),
        "a mouse button or modifier is held"
    );
    verify_z_order(hwnd, expected.1)?;
    ensure!(
        unsafe { WindowFromPoint(expected.1) } == hwnd,
        "another window occupies the validated click point"
    );
    Ok(())
}

const GUI_INMENU_MODE: GUITHREADINFO_FLAGS =
    GUITHREADINFO_FLAGS(GUI_INMENUMODE.0 | GUI_SYSTEMMENUMODE.0 | GUI_POPUPMENUMODE.0);

fn verify_z_order(hwnd: HWND, point: POINT) -> Result<()> {
    let mut candidate = unsafe { GetTopWindow(None)? };
    for _ in 0..256 {
        if candidate == hwnd {
            return Ok(());
        }
        ensure!(
            unsafe { IsWindow(Some(candidate)) }.as_bool(),
            "desktop z-order changed while checking the owned point"
        );
        if unsafe { IsWindowVisible(candidate) }.as_bool() {
            let mut cloak = 0u32;
            let cloaked = unsafe {
                DwmGetWindowAttribute(
                    candidate,
                    DWMWA_CLOAKED,
                    (&mut cloak as *mut u32).cast(),
                    size_of::<u32>() as u32,
                )
            }
            .is_ok()
                && cloak != 0;
            if !cloaked {
                ensure!(
                    !point_in(desktop::window_rect(candidate)?, point),
                    "another visible window covers the validated click point"
                );
            }
        }
        candidate = unsafe { GetWindow(candidate, GW_HWNDNEXT) }
            .context("owned control disappeared from the desktop z-order")?;
    }
    bail!("owned control is outside the bounded z-order check")
}

#[derive(Clone, Copy)]
struct ClickReceipt {
    window: HWND,
    point: POINT,
    tag: usize,
    receipt: Receipt,
}

thread_local! {
    static CLICK: Cell<Option<ClickReceipt>> = const { Cell::new(None) };
}

struct ArmedReceipt;
impl ArmedReceipt {
    fn new(window: HWND, point: POINT, tag: usize) -> Self {
        CLICK.set(Some(ClickReceipt {
            window,
            point,
            tag,
            receipt: Receipt::Waiting,
        }));
        Self
    }
}
impl Drop for ArmedReceipt {
    fn drop(&mut self) {
        CLICK.set(None);
    }
}

fn click_receipt() -> Receipt {
    CLICK.get().map_or(Receipt::Invalid, |click| click.receipt)
}

pub fn observe_click(window: HWND, message: u32, position: LPARAM) {
    if let Some(mut click) = CLICK.get()
        && window == click.window
        && matches!(message, WM_LBUTTONDOWN | WM_LBUTTONUP)
    {
        let mut point = POINT {
            x: (position.0 as i16).into(),
            y: ((position.0 >> 16) as i16).into(),
        };
        let valid = unsafe { GetMessageExtraInfo() }.0 as usize == click.tag
            && unsafe { ClientToScreen(window, &mut point) }.as_bool()
            && point == click.point;
        click.receipt.observe(message == WM_LBUTTONDOWN, valid);
        CLICK.set(Some(click));
    }
}

fn verify_guest() -> Result<()> {
    let mut process = IMAGE_FILE_MACHINE_UNKNOWN;
    let mut native = IMAGE_FILE_MACHINE_UNKNOWN;
    unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native))? };
    ensure!(
        process == IMAGE_FILE_MACHINE_UNKNOWN && native == IMAGE_FILE_MACHINE_ARM64,
        "owned activation requires native ARM64 Windows"
    );
    let file = Path::new(IDENTITY);
    ensure!(
        file.is_file() && file.metadata()?.len() <= 4096,
        "invalid protected identity file"
    );
    let data = std::fs::read(file)?;
    let pins: Value = if let Some(utf16) = data.strip_prefix(b"\xff\xfe") {
        ensure!(utf16.len() % 2 == 0, "invalid UTF-16 identity file");
        let units = utf16
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect::<Vec<_>>();
        serde_json::from_str(&String::from_utf16(&units)?)?
    } else {
        serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data))?
    };

    let mut name = [0u16; 256];
    let mut length = name.len() as u32;
    unsafe { GetComputerNameW(Some(PWSTR(name.as_mut_ptr())), &mut length)? };
    ensure!(
        pins["name"]
            .as_str()
            .is_some_and(
                |expected| String::from_utf16_lossy(&name[..length as usize])
                    .eq_ignore_ascii_case(expected)
            ),
        "owned activation computer name mismatch"
    );
    let expected = parse_guid(
        pins["machineGuid"]
            .as_str()
            .context("missing pinned GUID")?,
    )?;
    let mut machine_guid = [0u16; 64];
    let mut bytes = size_of_val(&machine_guid) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Cryptography"),
            w!("MachineGuid"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(machine_guid.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()?;
    }
    let end = machine_guid
        .iter()
        .position(|unit| *unit == 0)
        .context("unterminated guest GUID")?;
    ensure!(
        parse_guid(&String::from_utf16(&machine_guid[..end])?)? == expected,
        "owned activation MachineGuid mismatch"
    );

    let address = pins["mac"]
        .as_str()
        .and_then(parse_mac)
        .context("invalid pinned MAC")?;
    ensure!(
        address != [0; 6] && address[0] & 1 == 0,
        "invalid pinned unicast MAC"
    );
    crate::activation_nic::verify(address)
}

fn parse_guid(input: &str) -> Result<GUID> {
    let input = input.trim_start_matches('{').trim_end_matches('}');
    ensure!(input.is_ascii() && input.len() == 36, "invalid guest GUID");
    let guid = GUID::try_from(input)?;
    ensure!(guid != GUID::zeroed(), "guest GUID is empty");
    Ok(guid)
}

fn require_medium_console() -> Result<()> {
    desktop::require_console()?;
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    let result = (|| {
        let mut ui_access = 0u32;
        let mut length = 0;
        unsafe {
            GetTokenInformation(
                token,
                TokenUIAccess,
                Some((&mut ui_access as *mut u32).cast()),
                size_of::<u32>() as u32,
                &mut length,
            )?
        };
        ensure!(
            ui_access == 0,
            "owned activation requires a token without UIAccess"
        );
        let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut length) };
        ensure!(
            (size_of::<TOKEN_MANDATORY_LABEL>()..=4096).contains(&(length as usize)),
            "invalid token label size"
        );
        let mut label = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                Some(label.as_mut_ptr().cast()),
                length,
                &mut length,
            )?;
            let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            ensure!(IsValidSid(sid).as_bool(), "invalid token integrity SID");
            let count = *GetSidSubAuthorityCount(sid);
            ensure!(
                count > 0
                    && *GetSidSubAuthority(sid, u32::from(count - 1))
                        == SECURITY_MANDATORY_MEDIUM_RID as u32,
                "owned activation requires the medium console token"
            );
        }
        Ok(())
    })();
    unsafe { CloseHandle(token)? };
    result
}
