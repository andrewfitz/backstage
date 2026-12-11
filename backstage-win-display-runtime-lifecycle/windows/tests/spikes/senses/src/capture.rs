use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmFlush, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_WAS_STILL_DRAWING, IDXGIAdapter, IDXGIDevice};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, factory};

use crate::capture_baseline::{Sample, Stability, same_fixture_after_gate};
use crate::capture_worker::{
    Transcript, approved_case_shape, approved_covered_case, approved_framework_case,
    approved_toolkit_wgc_case, toolkit_wgc_executable,
};
use crate::desktop::{self, FOREIGN_RGB, emit, wait};

const FIXTURE_RGB: u32 = 0xea34b9;
const REFRESH_BLUE: u32 = 0x245adc;
const REFRESH_AMBER: u32 = 0xc58f19;
const WGC_FRAME_WAIT_MS: u64 = 1700;
const MAX_WORKER_TRACE_BYTES: u64 = 16 * 1024;
const TRACE_KIT: &str = r"C:\Program Files\BackstageSensesWgcTrace";
const TRACE_RESULTS: &str = r"C:\BackstageE0\senses-wgc-trace-results";
const FRAMEWORK_KIT: &str = r"C:\Program Files\BackstageSensesFrameworks";
const FRAMEWORK_RESULTS: &str = r"C:\BackstageE0\senses-framework-results";

pub struct LiveTrace {
    gate: PathBuf,
    filename: &'static str,
    verify_framework_tree: bool,
}

impl LiveTrace {
    pub fn prove_framework(
        fixture: &Path,
        source: &str,
        profile: &str,
        arguments: &[OsString],
        gate: &Path,
    ) -> Result<Self> {
        let kit = Path::new(FRAMEWORK_KIT);
        let probe = std::env::current_exe()?;
        let toolkit_wgc = desktop::same_path(&probe, &kit.join("senses-toolkit-wgc-probe.exe"));
        let approved_case = if toolkit_wgc {
            approved_toolkit_wgc_case(gate, profile, source)
        } else {
            (desktop::same_path(&probe, &kit.join("senses-framework-capture-probe.exe"))
                || desktop::same_path(&probe, &kit.join("senses-framework-ancestry-probe.exe")))
                && approved_framework_case(gate, profile, source)
        };
        let run = gate
            .parent()
            .and_then(Path::parent)
            .context("witnessed framework capture requires a fresh case")?;
        ensure!(
            approved_case
                && run
                    .parent()
                    .is_some_and(|root| { desktop::same_path(root, Path::new(FRAMEWORK_RESULTS)) }),
            "witnessed capture requires the protected framework probe and fixed case"
        );
        let fixture_dir = kit.join("fixtures").join(profile);
        if profile == "electron" {
            let temp_dir = run.join("runner-temp");
            let app = fixture_dir.join("fixture");
            ensure!(
                desktop::same_path(fixture, &fixture_dir.join("electron.exe"))
                    && arguments.len() == 6
                    && arguments[0] == "--force-renderer-accessibility"
                    && arguments[1] == "--disable-background-networking"
                    && arguments[2] == "--disable-component-update"
                    && arguments[3] == "--no-first-run"
                    && arguments[4]
                        .to_str()
                        .and_then(|argument| argument.strip_prefix("--user-data-dir="))
                        .is_some_and(|path| {
                            desktop::same_path(&temp_dir.join("electron-profile"), Path::new(path))
                        })
                    && desktop::same_path(Path::new(&arguments[5]), &app),
                "Electron launch differs from the pinned default-renderer fixture case"
            );
            desktop::ordinary_path(&temp_dir)?;
            desktop::ordinary_path(&app)?;
        } else {
            let entry = if toolkit_wgc {
                toolkit_wgc_executable(profile).context("unrecognized toolkit WGC fixture")?
            } else {
                "BackstageWpfFixture.exe"
            };
            ensure!(
                desktop::same_path(fixture, &fixture_dir.join(entry)) && arguments.is_empty(),
                "framework launch differs from the pinned fixture case"
            );
        }
        for path in [
            &probe,
            fixture,
            gate.parent().context("missing case directory")?,
        ] {
            desktop::ordinary_path(path)?;
        }
        Ok(Self {
            gate: gate.to_path_buf(),
            filename: "capture-worker.jsonl",
            verify_framework_tree: profile == "electron" || toolkit_wgc,
        })
    }

    pub fn prove(fixture: &Path, gate: &Path, refresh: bool) -> Result<Self> {
        let kit = Path::new(TRACE_KIT);
        let running = std::env::current_exe()?;
        ensure!(
            desktop::same_path(&running, &kit.join("senses-probe.exe"))
                && desktop::same_path(fixture, &kit.join("BackstageWin32Fixture.exe")),
            "durable trace requires the fixed protected probe and fixture"
        );
        let case = gate
            .parent()
            .context("durable trace requires a case directory")?;
        ensure!(
            approved_case_shape(gate, refresh)
                && case
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|root| desktop::same_path(root, Path::new(TRACE_RESULTS))),
            "durable trace requires the fixed matching WGC evidence case"
        );
        for path in [&running, fixture, case] {
            desktop::ordinary_path(path)?;
        }
        Ok(Self {
            gate: gate.to_path_buf(),
            filename: "wgc-worker.jsonl",
            verify_framework_tree: false,
        })
    }

    fn create(&self) -> Result<File> {
        desktop::ordinary_path(&self.gate)?;
        ensure!(self.gate.is_file(), "durable trace gate is not a file");
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_WRITE_THROUGH.0)
            .open(self.gate.with_file_name(self.filename))
            .context("create the fresh write-through capture worker trace")
    }
}

pub struct CoveredGates {
    compositor: PathBuf,
    done: PathBuf,
    repaint: bool,
}

impl CoveredGates {
    pub fn prove(
        fixture: &Path,
        source: &str,
        go: &Path,
        compositor: PathBuf,
        done: PathBuf,
    ) -> Result<(Self, LiveTrace)> {
        let kit = Path::new(TRACE_KIT);
        let probe = std::env::current_exe()?;
        let repaint = desktop::same_path(&probe, &kit.join("senses-covered-present-probe.exe"));
        let case = go
            .parent()
            .context("covered evidence needs a case directory")?;
        ensure!(
            (repaint || desktop::same_path(&probe, &kit.join("senses-covered-probe.exe")))
                && desktop::same_path(fixture, &kit.join("BackstageWin32Fixture.exe"))
                && approved_covered_case(go, source)
                && case
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|root| { desktop::same_path(root, Path::new(TRACE_RESULTS)) })
                && compositor == case.join("compositor-ready")
                && done == case.join("done"),
            "covered evidence requires the protected Win32 fixture and fixed case gates"
        );
        for path in [&probe, fixture, case] {
            desktop::ordinary_path(path)?;
        }
        Ok((
            Self {
                compositor,
                done,
                repaint,
            },
            LiveTrace {
                gate: go.to_path_buf(),
                filename: "capture-worker.jsonl",
                verify_framework_tree: false,
            },
        ))
    }
}

fn qpc() -> Result<i64> {
    let mut counter = 0;
    unsafe { QueryPerformanceCounter(&mut counter)? };
    ensure!(counter > 0, "capture QPC is unavailable");
    Ok(counter)
}

fn secure_desktop_observation() -> Result<Option<&'static str>> {
    match desktop::input_desktop() {
        Ok(name) if name == "Default" => Ok(None),
        Ok(name) if name.eq_ignore_ascii_case("Winlogon") => Ok(Some("winlogon")),
        Ok(_) => anyhow::bail!("unexpected input desktop during secure capture trial"),
        Err(error)
            if error
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|cause| cause.code() == E_ACCESSDENIED) =>
        {
            Ok(Some("access-denied"))
        }
        Err(error) => Err(error).context("observe the input desktop for the secure capture trial"),
    }
}

pub fn stage(name: &str, detail: Value) -> Result<()> {
    emit(json!({"event":"capture-stage","stage":name,"detail":detail}))
}

#[derive(Default)]
struct Counts {
    fixture: usize,
    foreign: usize,
    refresh: usize,
}

impl Counts {
    fn read(pixels: &[u8], width: usize, height: usize, stride: usize) -> Self {
        let mut counts = Self::default();
        for row in pixels.chunks_exact(stride).take(height) {
            for &[blue, green, red, _] in row[..width * 4].as_chunks::<4>().0 {
                let rgb = u32::from_le_bytes([blue, green, red, 0]);
                counts.fixture += usize::from(rgb == FIXTURE_RGB);
                counts.foreign += usize::from(rgb == FOREIGN_RGB);
                counts.refresh += usize::from(rgb == REFRESH_BLUE || rgb == REFRESH_AMBER);
            }
        }
        counts
    }
}

fn dimensions(width: i32, height: i32) -> Result<(usize, usize)> {
    ensure!(
        (1..=8192).contains(&width) && (1..=8192).contains(&height),
        "unexpected fixture surface dimensions"
    );
    Ok((width as usize, height as usize))
}

fn print_window(window: HWND) -> Result<Value> {
    let bounds = desktop::window_rect(window)?;
    let (width, height) = dimensions(bounds.right - bounds.left, bounds.bottom - bounds.top)?;
    let metadata = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    unsafe {
        let bitmap = CreateDIBSection(None, &metadata, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let dc = CreateCompatibleDC(None);
        let original = SelectObject(dc, bitmap.into());
        let output = if dc.is_invalid() || original.is_invalid() || bits.is_null() {
            Err(anyhow::anyhow!("could not prepare memory bitmap"))
        } else {
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), width * height * 4);
            pixels.fill(0);
            if PrintWindow(window, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() {
                let flushed = GdiFlush().as_bool();
                let counts = Counts::read(pixels, width, height, width * 4);
                let non_black = pixels
                    .chunks_exact(4)
                    .filter(|pixel| pixel[..3] != [0, 0, 0])
                    .count();
                Ok(json!({
                    "width":width,"height":height,"fixturePixels":counts.fixture,"foreignPixels":counts.foreign,
                    "nonBlackPixels":non_black,"gdiFlushSucceeded":flushed,
                }))
            } else {
                Err(anyhow::anyhow!("PrintWindow returned false"))
            }
        };
        if !dc.is_invalid() {
            if !original.is_invalid() {
                SelectObject(dc, original);
            }
            let _ = DeleteDC(dc);
        }
        let _ = DeleteObject(bitmap.into());
        output
    }
}

fn timestamp_100ns() -> Result<i64> {
    let mut counter = 0i64;
    let mut frequency = 0i64;
    unsafe {
        QueryPerformanceCounter(&mut counter)?;
        QueryPerformanceFrequency(&mut frequency)?;
    }
    Ok(((i128::from(counter) * 10_000_000) / i128::from(frequency)) as i64)
}

fn wgc(window: HWND) -> Result<Value> {
    stage("wgc-support-check", Value::Null)?;
    ensure!(
        GraphicsCaptureSession::IsSupported()?,
        "Windows Graphics Capture is unavailable"
    );
    stage("wgc-item-factory", Value::Null)?;
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    stage("wgc-item-create", Value::Null)?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(window)? };
    stage("wgc-item-size", Value::Null)?;
    let initial = item.Size()?;
    dimensions(initial.Width, initial.Height)?;
    stage(
        "wgc-device-create",
        json!({"width":initial.Width,"height":initial.Height}),
    )?;
    let mut device = None;
    let mut immediate = None;
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut immediate),
        )?;
    }
    let device = device.context("D3D device is absent")?;
    let immediate = immediate.context("D3D immediate context is absent")?;
    stage("wgc-device-interop", Value::Null)?;
    let dxgi: IDXGIDevice = device.cast()?;
    let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    stage("wgc-frame-pool-create", Value::Null)?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        initial,
    )?;
    stage("wgc-session-create", Value::Null)?;
    let session = pool.CreateCaptureSession(&item)?;
    stage("wgc-disable-cursor", Value::Null)?;
    session.SetIsCursorCaptureEnabled(false)?;
    let started = timestamp_100ns()?;
    stage("wgc-start-capture", json!({"qpc100ns":started}))?;
    session.StartCapture()?;
    stage("wgc-frame-wait", json!({"limitMs":WGC_FRAME_WAIT_MS}))?;
    let (mut polls, mut empty_polls, mut stale_frames) = (0, 0, 0);
    let frame_wait = Duration::from_millis(WGC_FRAME_WAIT_MS);
    let frame_deadline = Instant::now() + frame_wait;
    let output = wait(frame_wait, || {
        if Instant::now() >= frame_deadline {
            return Ok(None);
        }
        polls += 1;
        if polls == 1 {
            stage("wgc-first-dequeue", Value::Null)?;
        }
        let frame = backstage_win::try_get_next_frame(&pool)
            .with_context(|| format!("dequeue WGC frame on poll {polls}"))?;
        let Some(frame) = frame else {
            empty_polls += 1;
            if empty_polls == 1 {
                stage("wgc-empty-frame-queue", json!({"poll":polls}))?;
            }
            return Ok(None);
        };
        if stale_frames == 0 {
            stage("wgc-first-frame-dequeued", Value::Null)?;
        }
        let captured = frame.SystemRelativeTime()?.Duration;
        if captured < started {
            stale_frames += 1;
            if stale_frames == 1 {
                stage("wgc-stale-frame-close", json!({"frame100ns":captured}))?;
            }
            frame.Close()?;
            if stale_frames == 1 {
                stage("wgc-frame-wait-after-stale", json!({"frame100ns":captured}))?;
            }
            return Ok(None);
        }
        stage(
            "wgc-fresh-frame-dequeued",
            json!({"frame100ns":captured,"polls":polls,"emptyPolls":empty_polls,"staleFrames":stale_frames}),
        )?;
        let size = frame.ContentSize()?;
        let (width, height) = dimensions(size.Width, size.Height)?;
        stage("wgc-frame-surface", Value::Null)?;
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut layout = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut layout) };
        ensure!(
            width <= layout.Width as usize && height <= layout.Height as usize,
            "frame resized after pool setup"
        );
        layout.Usage = D3D11_USAGE_STAGING;
        layout.BindFlags = 0;
        layout.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        layout.MiscFlags = 0;
        let mut staging = None;
        stage("wgc-staging-texture-create", Value::Null)?;
        unsafe { device.CreateTexture2D(&layout, None, Some(&mut staging))? };
        let staging = staging.context("missing staging texture")?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        stage("wgc-frame-copy", Value::Null)?;
        unsafe { immediate.CopyResource(&staging, &texture) };
        stage("wgc-frame-flush", Value::Null)?;
        unsafe { immediate.Flush() };
        stage("wgc-frame-map", Value::Null)?;
        let mut busy_polls = 0;
        let ready = wait(
            frame_deadline.saturating_duration_since(Instant::now()),
            || {
                if Instant::now() >= frame_deadline {
                    return Ok(None);
                }
                match unsafe {
                    immediate.Map(
                        &staging,
                        0,
                        D3D11_MAP_READ,
                        D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                        Some(&mut mapped),
                    )
                } {
                    Ok(()) => Ok(Some(())),
                    Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                        busy_polls += 1;
                        if busy_polls == 1 {
                            stage(
                                "wgc-frame-map-still-drawing",
                                json!({"hresult":format!("0x{:08X}", error.code().0 as u32)}),
                            )?;
                        }
                        Ok(None)
                    }
                    Err(error) => Err(error).context("map WGC staging texture"),
                }
            },
        )?;
        if ready.is_none() {
            stage("wgc-frame-map-expired", json!({"busyPolls":busy_polls}))?;
            anyhow::bail!("WGC readback did not complete before the frame deadline");
        }
        let counts = unsafe {
            let stride = mapped.RowPitch as usize;
            let counts = if mapped.pData.is_null() || stride < width * 4 {
                None
            } else {
                let pixels = std::slice::from_raw_parts(mapped.pData.cast(), stride * height);
                Some(Counts::read(pixels, width, height, stride))
            };
            immediate.Unmap(&staging, 0);
            counts.context("invalid mapped frame")?
        };
        stage("wgc-frame-close", json!({"mapBusyPolls":busy_polls}))?;
        frame.Close()?;
        Ok(Some(json!({
            "width":width,"height":height,"fixturePixels":counts.fixture,"foreignPixels":counts.foreign,
            "refreshPixels":counts.refresh,"captureStarted100ns":started,"frame100ns":captured
        })))
    })?;
    if output.is_none() {
        stage(
            "wgc-frame-wait-expired",
            json!({"polls":polls,"emptyPolls":empty_polls,"staleFrames":stale_frames}),
        )?;
    }
    stage("wgc-session-close", Value::Null)?;
    session.Close()?;
    stage("wgc-pool-close", Value::Null)?;
    pool.Close()?;
    output.context("no fresh WGC frame before the frame-wait deadline")
}

pub fn sample(source: &str, window: HWND) -> Result<()> {
    let reading = match source {
        "wgc" => wgc(window),
        "printwindow" => {
            stage("printwindow-read", Value::Null)?;
            print_window(window)
        }
        _ => anyhow::bail!("unknown window capture source"),
    };
    let result = match reading {
        Ok(reading) => json!({"event":"sample","outcome":"captured","reading":reading}),
        Err(error) => {
            json!({"event":"sample","outcome":"unavailable","error":format!("{error:#}")})
        }
    };
    emit(result)
}

fn collect(
    source: &str,
    window: HWND,
    fixture: &desktop::Fixture,
    trace: Option<&LiveTrace>,
) -> Result<Value> {
    let mut trace_file = trace.map(LiveTrace::create).transpose()?;
    let stdout = match &trace_file {
        Some(file) => Stdio::from(file.try_clone()?),
        None => Stdio::piped(),
    };
    let mut worker = Command::new(std::env::current_exe()?)
        .args([
            "sample",
            source,
            &window.0.addr().to_string(),
            &fixture.pid.to_string(),
            fixture.title,
        ])
        .stdin(Stdio::null())
        .stdout(stdout)
        .spawn()?;
    // Ordinary uses keep the pipe bounded. The protected WGC diagnostic goes
    // straight to one guest file, even when this parent cannot observe an exit.
    let stream = worker.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout
                .take(MAX_WORKER_TRACE_BYTES)
                .read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        })
    });
    let limit = if source == "printwindow" { 2000 } else { 4500 };
    let observed = wait(Duration::from_millis(limit), || Ok(worker.try_wait()?))?;
    let interrupted = observed.is_none();
    let exit = match observed {
        Some(status) => status,
        None => {
            if let Err(error) = worker.kill() {
                if worker.try_wait()?.is_none() {
                    return Err(error).context("stop timed-out capture worker");
                }
            }
            worker.wait()?
        }
    };
    let raw = if let Some(file) = &mut trace_file {
        file.rewind()?;
        let mut bytes = Vec::new();
        file.take(MAX_WORKER_TRACE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_WORKER_TRACE_BYTES,
            "capture worker trace exceeded its evidence limit"
        );
        bytes
    } else {
        stream
            .context("capture worker stdout is absent")?
            .join()
            .map_err(|_| anyhow::anyhow!("capture worker reader panicked"))??
    };
    let mut transcript = Transcript::read(&raw, interrupted || !exit.success())?;
    let mut reading = if interrupted {
        json!({"event":"sample","outcome":"timeout","workerLimitMs":limit})
    } else if !exit.success() {
        json!({"event":"sample","outcome":"unavailable","workerExitCode":exit.code()})
    } else {
        transcript
            .sample
            .take()
            .context("capture worker omitted its final sample")?
    };
    reading["workerLastStage"] = json!(transcript.last_stage());
    reading["workerStages"] = json!(transcript.stages);
    Ok(reading)
}

struct BaselineObservation {
    window: HWND,
    window_pid: u32,
    owned: bool,
    visible: bool,
    iconic: bool,
    cloaked: Option<u32>,
    bounds: Option<RECT>,
    center: Option<POINT>,
    center_on_monitor: bool,
    center_hit: HWND,
    center_root: HWND,
    center_pid: u32,
    center_in_fixture_tree: bool,
    foreground: HWND,
}

impl BaselineObservation {
    fn read(fixture: &desktop::Fixture, window: HWND) -> Self {
        let bounds = desktop::window_rect(window).ok();
        let center = bounds
            .filter(|rect| rect.right > rect.left && rect.bottom > rect.top)
            .map(|rect| POINT {
                x: rect.left.midpoint(rect.right),
                y: rect.top.midpoint(rect.bottom),
            });
        let center_on_monitor = center.is_some_and(|point| {
            !unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) }.is_invalid()
        });
        let center_hit = center
            .map(|point| unsafe { WindowFromPoint(point) })
            .unwrap_or_default();
        let window_pid = desktop::window_pid(window);
        let center_pid = desktop::window_pid(center_hit);
        let center_in_fixture_tree = !center_hit.is_invalid()
            && center_pid == fixture.pid
            && (center_hit == window || unsafe { IsChild(window, center_hit) }.as_bool());
        let mut cloaked = 0_u32;
        let cloak_known = unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        }
        .is_ok();
        Self {
            window,
            window_pid,
            owned: window_pid == fixture.pid && desktop::window_title(window) == fixture.title,
            visible: unsafe { IsWindowVisible(window) }.as_bool(),
            iconic: unsafe { IsIconic(window) }.as_bool(),
            cloaked: cloak_known.then_some(cloaked),
            bounds,
            center,
            center_on_monitor,
            center_hit,
            center_root: unsafe { GetAncestor(center_hit, GA_ROOT) },
            center_pid,
            center_in_fixture_tree,
            foreground: unsafe { GetForegroundWindow() },
        }
    }

    fn drawable(&self) -> bool {
        self.owned
            && self.visible
            && !self.iconic
            && self.cloaked == Some(0)
            && self.center_on_monitor
    }

    fn positive(&self, fixture: &desktop::Fixture, secure: bool) -> Option<Sample> {
        let rect = self.bounds?;
        (self.drawable()
            && self.center_pid == fixture.pid
            && (!secure || self.center_root == self.window))
            .then_some(Sample {
                window: self.window.0.addr(),
                bounds: [rect.left, rect.top, rect.right, rect.bottom],
                center_hit: self.center_hit.0.addr(),
            })
    }

    fn diagnostic(&self) -> Value {
        json!({
            "hwnd": self.window.0.addr(),
            "windowPid": self.window_pid,
            "owned": self.owned,
            "visible": self.visible,
            "minimized": self.iconic,
            "cloakFlags": self.cloaked,
            "bounds": self.bounds.map(|rect| [rect.left, rect.top, rect.right, rect.bottom]),
            "center": self.center.map(|point| [point.x, point.y]),
            "centerOnMonitor": self.center_on_monitor,
            "centerHit": self.center_hit.0.addr(),
            "centerRoot": self.center_root.0.addr(),
            "centerRootPid": desktop::window_pid(self.center_root),
            "centerPid": self.center_pid,
            "centerInFixtureTree": self.center_in_fixture_tree,
            "foreground": self.foreground.0.addr(),
            "foregroundPid": desktop::window_pid(self.foreground),
        })
    }
}

fn capture_baseline(
    fixture: &desktop::Fixture,
    secure: bool,
) -> Result<(BaselineObservation, Option<String>)> {
    let started = Instant::now();
    let mut stable = Stability::default();
    let mut last = None;
    let mut raise = None;
    let mut placement = None;
    let baseline = wait(Duration::from_secs(12), || {
        if secure {
            ensure!(
                desktop::input_desktop()? == "Default",
                "input left Default before the fixture baseline"
            );
        }
        let Some(window) = fixture.find_window(false)? else {
            stable.observe(started.elapsed(), None);
            last = None;
            return Ok(None);
        };
        let observation = BaselineObservation::read(fixture, window);
        let positive = observation.positive(fixture, secure);
        if stable.observe(started.elapsed(), positive) {
            return Ok(Some(observation));
        }
        if raise.is_none()
            && started.elapsed() >= Duration::from_millis(300)
            && positive.is_none()
            && observation.drawable()
            && desktop::window_pid(window) == fixture.pid
            && desktop::window_title(window) == fixture.title
        {
            // Bring the owned fixture forward within its existing z-order band.
            // Do this once, before evidence starts, without moving or activating it.
            let result = unsafe {
                SetWindowPos(
                    window,
                    Some(HWND_TOP),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOACTIVATE
                        | SWP_NOOWNERZORDER
                        | SWP_ASYNCWINDOWPOS,
                )
            };
            raise = Some(match result {
                Ok(()) => "requested".into(),
                Err(error) => error.to_string(),
            });
        }
        if secure
            && placement.is_none()
            && started.elapsed() >= Duration::from_secs(1)
            && positive.is_none()
            && observation.drawable()
            && !observation.center_root.is_invalid()
            && observation.center_root != observation.window
        {
            placement = Some(avoid_baseline_occluder(&observation));
        }
        last = Some(observation);
        Ok(None)
    })
    .with_context(|| {
        format!(
            "probe fixture baseline; last observation: {}",
            baseline_diagnostic(&last, &raise, placement)
        )
    })?;
    let baseline = baseline.with_context(|| {
        format!(
            "fixture did not reach a stable visible center hit within 12 s; last observation: {}",
            baseline_diagnostic(&last, &raise, placement)
        )
    })?;
    Ok((baseline, raise))
}

fn avoid_baseline_occluder(observation: &BaselineObservation) -> &'static str {
    let (Some(bounds), Some(center)) = (observation.bounds, observation.center) else {
        return "missing-fixture-geometry";
    };
    let Ok(occluder) = desktop::window_rect(observation.center_root) else {
        return "missing-occluder-geometry";
    };
    let monitor = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONULL) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if monitor.is_invalid() || !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return "missing-work-area";
    }
    let work = info.rcWork;
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let left = work.left + 16;
    let top = work.top + 16;
    let right = work.right - width - 16;
    let bottom = work.bottom - height - 16;
    if right < left || bottom < top {
        return "fixture-does-not-fit";
    }
    for (x, y) in [(right, top), (left, bottom), (right, bottom), (left, top)] {
        if x < occluder.right
            && x + width > occluder.left
            && y < occluder.bottom
            && y + height > occluder.top
        {
            continue;
        }
        let moved = unsafe {
            SetWindowPos(
                observation.window,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS,
            )
        };
        return if moved.is_ok() {
            "requested"
        } else {
            "request-failed"
        };
    }
    "no-nonoverlapping-placement"
}

fn baseline_diagnostic(
    last: &Option<BaselineObservation>,
    raise: &Option<String>,
    placement: Option<&str>,
) -> Value {
    json!({
        "fixture": last.as_ref().map(BaselineObservation::diagnostic),
        "ownedRaise": raise,
        "ownedPlacement": placement,
    })
}

pub fn run(
    source: &str,
    scenario: &str,
    fixture: &desktop::Fixture,
    gate: Option<&Path>,
    refresh: bool,
    trace: Option<LiveTrace>,
    covered: Option<CoveredGates>,
) -> Result<u8> {
    let stimulus = if refresh {
        "fixture-refresh-tile"
    } else {
        "static"
    };
    let secure = matches!(scenario, "locked" | "uac");
    let (baseline, raise) = capture_baseline(fixture, secure)?;
    let window = baseline.window;
    let bounds = baseline
        .bounds
        .context("stable fixture baseline has no bounds")?;
    let center = baseline
        .center
        .context("stable fixture baseline has no center")?;
    let watch = covered
        .as_ref()
        .map(|_| desktop::ForegroundWatch::start(window))
        .transpose()?;
    if let Some(watch) = &watch {
        watch.unchanged()?;
    }
    emit(json!({
        "event":"ready","fixturePid":fixture.pid,"title":fixture.title,"source":source,"scenario":scenario,
        "dpi":unsafe { GetDpiForWindow(window) }, "stimulus":stimulus,
        "baseline":baseline.diagnostic(),"ownedRaise":raise
    }))?;

    desktop::wait_for_evidence(gate)?;
    let current = BaselineObservation::read(fixture, window);
    let at_ready = baseline.positive(fixture, secure);
    let after_gate = current.positive(fixture, secure);
    let same_target = if trace
        .as_ref()
        .is_some_and(|trace| trace.verify_framework_tree)
    {
        let verified = same_fixture_after_gate(
            at_ready,
            after_gate,
            baseline.center_in_fixture_tree,
            current.center_in_fixture_tree,
        );
        emit(json!({"event":"post-gate-fixture-tree","verified":verified,
            "ready":baseline.diagnostic(),"current":current.diagnostic()}))?;
        verified
    } else {
        at_ready == after_gate
    };
    ensure!(
        same_target,
        "fixture changed after capture setup: {}",
        current.diagnostic()
    );
    let swatch = if scenario == "covered" {
        if let Some(watch) = &watch {
            watch.unchanged()?;
            emit(json!({"event":"overlap-prepare","qpc":qpc()?}))?;
        }
        let swatch = desktop::TestWindow::create(bounds, true)?;
        unsafe { DwmFlush()? };
        ensure!(
            unsafe { WindowFromPoint(center) } == swatch.0,
            "foreign swatch did not cover the fixture"
        );
        let mut overlap = json!({"event":"overlap-confirmed","swatchRgb":"24C78F",
            "swatchWidth":bounds.right - bounds.left,"swatchHeight":bounds.bottom - bounds.top});
        if covered.is_some() {
            overlap["qpc"] = json!(qpc()?);
            overlap["swatchHwnd"] = json!(swatch.0.0.addr());
        }
        emit(overlap)?;
        Some(swatch)
    } else {
        None
    };
    let check_covered = || -> Result<()> {
        if let (Some(watch), Some(swatch)) = (&watch, &swatch) {
            watch.unchanged()?;
            let current = BaselineObservation::read(fixture, window);
            ensure!(
                current.drawable()
                    && current.bounds == Some(bounds)
                    && desktop::window_rect(swatch.0)? == bounds
                    && unsafe { WindowFromPoint(center) } == swatch.0
                    && desktop::input_desktop()? == "Default",
                "covered fixture, swatch, or console changed: {}",
                current.diagnostic()
            );
        }
        Ok(())
    };
    let wait_covered_gate =
        |path: &Path, seconds, repaint: Option<&desktop::TestWindow>| -> Result<()> {
            let mut attempts = 0;
            let mut next_paint = Instant::now();
            wait(Duration::from_secs(seconds), || {
                check_covered()?;
                if path.is_file() {
                    return Ok(Some(()));
                }
                if let Some(swatch) = repaint
                    && attempts < 3
                    && Instant::now() >= next_paint
                {
                    attempts += 1;
                    let request = qpc()?;
                    emit(
                        json!({"event":"covered-swatch-repaint-request","attempt":attempts,
                    "swatchHwnd":swatch.0.0.addr(),"qpc":request}),
                    )?;
                    swatch.repaint_swatch()?;
                    unsafe { DwmFlush()? };
                    check_covered()?;
                    emit(
                        json!({"event":"covered-swatch-repainted","attempt":attempts,
                    "swatchHwnd":swatch.0.0.addr(),"requestQpc":request,"qpc":qpc()?}),
                    )?;
                    next_paint = Instant::now() + Duration::from_millis(200);
                }
                Ok(None)
            })?
            .with_context(|| format!("covered evidence gate was not opened: {}", path.display()))?;
            desktop::ordinary_path(path)
        };
    let started = if let Some(gates) = &covered {
        wait_covered_gate(&gates.compositor, 7, None)?;
        Some(qpc()?)
    } else {
        None
    };

    let desktop_before = if secure {
        emit(json!({"event":"await-desktop-change","scenario":scenario}))?;
        let observation = wait(Duration::from_secs(20), secure_desktop_observation)?
            .context("input desktop never left Default")?;
        emit(
            json!({"event":"secure-desktop-observed","scenario":scenario,"observation":observation}),
        )?;
        Some(observation)
    } else {
        None
    };
    let mut sample = collect(source, window, fixture, trace.as_ref())?;
    if let Some(start) = started {
        let end = qpc()?;
        check_covered()?;
        sample["coveredInterval"] = json!({"startQpc":start,"endQpc":end});
    }
    let desktop_after = if secure {
        secure_desktop_observation()?
    } else {
        None
    };
    let stayed_secure = desktop_before.is_some() && desktop_after.is_some();
    let reading = &sample["reading"];
    let enough_marker = reading["fixturePixels"]
        .as_u64()
        .is_some_and(|count| count >= 100);
    let no_foreign = reading["foreignPixels"].as_u64() == Some(0);
    let verdict = if secure && !stayed_secure {
        "inconclusive-transition"
    } else if sample["outcome"] != "captured" {
        "capture-unavailable"
    } else if !no_foreign {
        "foreign-colour"
    } else if !enough_marker {
        "missing-fixture-marker"
    } else if refresh
        && !reading["refreshPixels"]
            .as_u64()
            .is_some_and(|pixels| pixels >= 100)
    {
        "missing-fixture-refresh-tile"
    } else {
        "correct-and-clean"
    };
    sample["event"] = json!("capture-result");
    sample["scenario"] = json!(scenario);
    sample["source"] = json!(source);
    sample["stimulus"] = json!(stimulus);
    sample["verdict"] = json!(verdict);
    sample["desktopNonDefaultBeforeAndAfter"] = json!(stayed_secure);
    if secure {
        sample["secureDesktopBefore"] = json!(desktop_before);
        sample["secureDesktopAfter"] = json!(desktop_after);
    }
    emit(sample)?;
    if let Some(gates) = &covered {
        let repaint = if gates.repaint && verdict == "correct-and-clean" {
            swatch.as_ref()
        } else {
            None
        };
        wait_covered_gate(&gates.done, 25, repaint)?;
        emit(json!({"event":"covered-complete","qpc":qpc()?}))?;
    }
    Ok(if verdict == "correct-and-clean" { 0 } else { 2 })
}
