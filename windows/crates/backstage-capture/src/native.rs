use crate::{CaptureError, Surface, require_scope, size, validate_size};
use backstage_launch::{Monitor, Window};
use std::time::{Duration, Instant};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Win32::Foundation::{
    CloseHandle, E_POINTER, HANDLE, HMODULE, HWND, LPARAM, RECT, RPC_E_CHANGED_MODE,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_WAS_STILL_DRAWING, IDXGIAdapter, IDXGIDevice};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GA_PARENT, GetAncestor, GetWindowRect, GetWindowThreadProcessId, IsChild,
    IsIconic, IsWindowVisible,
};
use windows::core::{BOOL, Interface, factory};

const FRAME_TIMEOUT: Duration = Duration::from_millis(1700);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

type Result<T> = std::result::Result<T, CaptureError>;

impl From<windows::core::Error> for CaptureError {
    fn from(error: windows::core::Error) -> Self {
        Self::reason(format!("Windows Graphics Capture: {error}"))
    }
}

struct Apartment(bool);

impl Apartment {
    fn initialize() -> Result<Self> {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self(true)),
            Err(error) if error.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() };
        }
    }
}

struct PhysicalDpi(DPI_AWARENESS_CONTEXT);

impl PhysicalDpi {
    fn enter() -> Result<Self> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.0.is_null() {
            return Err(CaptureError::reason(
                "could not enter per-monitor DPI awareness",
            ));
        }
        Ok(Self(previous))
    }
}

impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Session(GraphicsCaptureSession);

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

struct Pool(Direct3D11CaptureFramePool);

impl Drop for Pool {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

struct Frame(Direct3D11CaptureFrame);

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

pub(crate) struct Capture {
    device: ID3D11Device,
    immediate: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    // The apartment outlives the COM interfaces.
    _apartment: Apartment,
}

impl Capture {
    pub(crate) fn new() -> Result<Self> {
        let apartment = Apartment::initialize()?;
        if !GraphicsCaptureSession::IsSupported()? {
            return Err(CaptureError::reason(
                "Windows Graphics Capture is unsupported",
            ));
        }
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
        let device = device.ok_or_else(|| CaptureError::reason("D3D11 device is absent"))?;
        let immediate = immediate.ok_or_else(|| CaptureError::reason("D3D11 context is absent"))?;
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        Ok(Self {
            device,
            immediate,
            winrt,
            _apartment: apartment,
        })
    }

    pub(crate) fn window(
        &mut self,
        window: &Window,
        in_scope: &dyn Fn(&Window) -> bool,
    ) -> Result<(Surface, WindowState)> {
        let _dpi = PhysicalDpi::enter()?;
        let hwnd = HWND(window.hwnd as *mut _);
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let before = WindowState::read(hwnd, window, in_scope)?;
        if before.outer != window.bounds {
            return Err(CaptureError::reason(
                "window moved or resized after selection",
            ));
        }
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };
        let item_size = item.Size()?;
        let width = item_size.Width as usize;
        let height = item_size.Height as usize;
        validate_size(width, height)?;
        let bounds = before.capture_bounds(width, height)?;
        let pool = Pool(Direct3D11CaptureFramePool::CreateFreeThreaded(
            &self.winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            item_size,
        )?);
        let session = Session(pool.0.CreateCaptureSession(&item)?);
        session.0.SetIsCursorCaptureEnabled(false)?;
        before.require_same(hwnd, window, in_scope)?;
        let deadline = Instant::now() + FRAME_TIMEOUT;
        let started = timestamp_100ns()?;
        session.0.StartCapture()?;
        let frame = fresh_frame(&pool, started, deadline)?;
        let frame_size = frame.0.ContentSize()?;
        if frame_size.Width != item_size.Width || frame_size.Height != item_size.Height {
            return Err(CaptureError::reason("window resized during capture"));
        }
        before.require_same(hwnd, window, in_scope)?;
        let bgra = self.copy_frame(&frame, width, height, deadline)?;
        before.require_same(hwnd, window, in_scope)?;
        Ok((Surface { bounds, bgra }, before))
    }

    fn copy_frame(
        &self,
        frame: &Frame,
        width: usize,
        height: usize,
        deadline: Instant,
    ) -> Result<Vec<u8>> {
        let access: IDirect3DDxgiInterfaceAccess = frame.0.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut layout = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut layout) };
        if width != layout.Width as usize || height != layout.Height as usize {
            return Err(CaptureError::reason("capture texture dimensions changed"));
        }
        layout.Usage = D3D11_USAGE_STAGING;
        layout.BindFlags = 0;
        layout.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        layout.MiscFlags = 0;
        let mut staging = None;
        unsafe {
            self.device
                .CreateTexture2D(&layout, None, Some(&mut staging))?
        };
        let staging =
            staging.ok_or_else(|| CaptureError::reason("D3D11 staging texture is absent"))?;
        unsafe {
            self.immediate.CopyResource(&staging, &texture);
            self.immediate.Flush();
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        poll(deadline, || {
            match unsafe {
                self.immediate.Map(
                    &staging,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&mut mapped),
                )
            } {
                Ok(()) => Ok(Some(())),
                Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(None),
                Err(error) => Err(error.into()),
            }
        })?;
        let stride = mapped.RowPitch as usize;
        let row_bytes = width * 4;
        let pixels = if !mapped.pData.is_null()
            && stride >= row_bytes
            && stride <= (isize::MAX as usize - row_bytes) / height
        {
            let ptr = mapped.pData.cast::<u8>();
            let mut bgra = Vec::with_capacity(row_bytes * height);
            for row in 0..height {
                // Only read content bytes. RowPitch padding need not be initialized.
                let bytes = unsafe { std::slice::from_raw_parts(ptr.add(row * stride), row_bytes) };
                bgra.extend_from_slice(bytes);
            }
            Ok(bgra)
        } else {
            Err(CaptureError::reason("invalid mapped D3D11 frame"))
        };
        unsafe { self.immediate.Unmap(&staging, 0) };
        pixels
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct WindowState {
    descendants: Vec<Descendant>,
    thread: u32,
    outer: Monitor,
    extended: Option<Monitor>,
}

impl WindowState {
    fn read(hwnd: HWND, window: &Window, in_scope: &dyn Fn(&Window) -> bool) -> Result<Self> {
        require_scope(window, in_scope)?;
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if thread == 0 || pid != window.pid {
            return Err(CaptureError::reason("window process changed"));
        }
        let process =
            Process(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? });
        let mut created = Default::default();
        unsafe {
            GetProcessTimes(
                process.0,
                &mut created,
                &mut Default::default(),
                &mut Default::default(),
                &mut Default::default(),
            )?;
        }
        let birth = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        if birth != window.birth
            || !unsafe { IsWindowVisible(hwnd).as_bool() }
            || unsafe { IsIconic(hwnd).as_bool() }
        {
            return Err(CaptureError::reason(
                "window identity or visibility changed",
            ));
        }
        let mut outer = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut outer)? };
        let mut extended = RECT::default();
        let has_extended = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut extended as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
        }
        .is_ok();
        let descendants = descendants(hwnd, pid)?;
        let mut current_pid = 0;
        if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut current_pid)) } != thread
            || current_pid != pid
        {
            return Err(CaptureError::reason("window process changed"));
        }
        Ok(Self {
            descendants,
            thread,
            outer: monitor(outer),
            extended: has_extended.then(|| monitor(extended)),
        })
    }

    pub(crate) fn verify_for_publication(
        &self,
        window: &Window,
        in_scope: &dyn Fn(&Window) -> bool,
    ) -> Result<()> {
        let _dpi = PhysicalDpi::enter()?;
        self.require_same(HWND(window.hwnd as *mut _), window, in_scope)
    }

    fn require_same(
        &self,
        hwnd: HWND,
        window: &Window,
        in_scope: &dyn Fn(&Window) -> bool,
    ) -> Result<()> {
        if *self != Self::read(hwnd, window, in_scope)? {
            return Err(CaptureError::reason(
                "window identity, bounds or descendants changed during capture",
            ));
        }
        Ok(())
    }

    fn capture_bounds(&self, width: usize, height: usize) -> Result<Monitor> {
        let matches = |bounds| size(bounds) == (width as i64, height as i64);
        // GetWindowRect may include invisible resize borders. Locate the
        // physical surface only when a native rectangle matches its size.
        if let Some(bounds) = self.extended.filter(|bounds| matches(*bounds)) {
            return Ok(bounds);
        }
        if matches(self.outer) {
            return Ok(self.outer);
        }
        Err(CaptureError::reason(
            "frame size does not match physical window bounds",
        ))
    }
}

// Enumerate all HWND descendants, including hidden ones. An embedded child from
// another process may contribute pixels to the captured surface. Requiring the
// verified top-level process is conservative even when a session owns several
// processes. Win32 enumeration and frame capture are separate operations, so
// E6 must also exercise changes between snapshots.
const MAX_DESCENDANTS: usize = 4096;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Descendant {
    hwnd: usize,
    parent: usize,
    thread: u32,
}

struct DescendantScan {
    root: HWND,
    pid: u32,
    windows: Vec<Descendant>,
    error: Option<&'static str>,
}

impl DescendantScan {
    fn record(
        &mut self,
        hwnd: usize,
        parent: usize,
        pid: u32,
        thread: u32,
        is_descendant: bool,
    ) -> bool {
        if hwnd == 0 || parent == 0 || thread == 0 || pid == 0 || !is_descendant {
            self.error = Some("window descendant identity could not be verified");
        } else if pid != self.pid {
            self.error = Some("window has an embedded descendant from another process");
        } else if self.windows.len() == MAX_DESCENDANTS {
            self.error = Some("window descendant scan exceeded its limit");
        } else {
            self.windows.push(Descendant {
                hwnd,
                parent,
                thread,
            });
            return true;
        }
        false
    }

    fn finish(mut self) -> Result<Vec<Descendant>> {
        if let Some(error) = self.error {
            return Err(CaptureError::reason(error));
        }
        self.windows.sort_unstable();
        if self
            .windows
            .windows(2)
            .any(|pair| pair[0].hwnd == pair[1].hwnd)
        {
            return Err(CaptureError::reason("window descendant inventory changed"));
        }
        let root = self.root.0.addr();
        if self.windows.iter().any(|child| {
            child.parent != root
                && self
                    .windows
                    .binary_search_by_key(&child.parent, |candidate| candidate.hwnd)
                    .is_err()
        }) {
            return Err(CaptureError::reason("window descendant inventory changed"));
        }
        Ok(self.windows)
    }
}

fn descendants(root: HWND, pid: u32) -> Result<Vec<Descendant>> {
    let mut scan = DescendantScan {
        root,
        pid,
        windows: Vec::new(),
        error: None,
    };
    unsafe extern "system" fn visit(child: HWND, data: LPARAM) -> BOOL {
        let scan = unsafe { &mut *(data.0 as *mut DescendantScan) };
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(child, Some(&mut pid)) };
        let parent = unsafe { GetAncestor(child, GA_PARENT) };
        let is_descendant = unsafe { IsChild(scan.root, child).as_bool() };
        BOOL::from(scan.record(child.0.addr(), parent.0.addr(), pid, thread, is_descendant))
    }
    // EnumChildWindows recursively enumerates descendants and has no defined
    // return status. The callback records each rejection before stopping it.
    let _ = unsafe {
        EnumChildWindows(
            Some(root),
            Some(visit),
            LPARAM((&mut scan as *mut DescendantScan) as isize),
        )
    };
    scan.finish()
}

fn monitor(rect: RECT) -> Monitor {
    Monitor {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn fresh_frame(pool: &Pool, started: i64, deadline: Instant) -> Result<Frame> {
    poll(deadline, || {
        let frame = match pool.0.TryGetNextFrame() {
            Ok(frame) => Frame(frame),
            // The projection represents a successful empty queue as a null interface.
            Err(error) if error.code() == E_POINTER => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok((frame.0.SystemRelativeTime()?.Duration >= started).then_some(frame))
    })
}

fn timestamp_100ns() -> Result<i64> {
    let mut counter = 0;
    let mut frequency = 0;
    unsafe {
        QueryPerformanceCounter(&mut counter)?;
        QueryPerformanceFrequency(&mut frequency)?;
    }
    Ok(((i128::from(counter) * 10_000_000) / i128::from(frequency)) as i64)
}

fn poll<T>(deadline: Instant, mut next: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    while Instant::now() < deadline {
        if let Some(value) = next()? {
            return Ok(value);
        }
        std::thread::sleep(POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
    Err(CaptureError::reason(
        "timed out waiting for a fresh window frame",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan() -> DescendantScan {
        DescendantScan {
            root: HWND(std::ptr::without_provenance_mut(1)),
            pid: 23,
            windows: Vec::new(),
            error: None,
        }
    }

    #[test]
    fn rejects_foreign_indeterminate_and_excess_descendants() {
        let mut foreign = scan();
        assert!(!foreign.record(2, 1, 24, 1, true));
        assert!(foreign.finish().is_err());

        let mut unknown = scan();
        assert!(!unknown.record(2, 1, 0, 0, false));
        assert!(unknown.finish().is_err());

        let mut excess = scan();
        for hwnd in 2..MAX_DESCENDANTS + 2 {
            assert!(excess.record(hwnd, 1, 23, 1, true));
        }
        assert!(!excess.record(MAX_DESCENDANTS + 2, 1, 23, 1, true));
        assert!(excess.finish().is_err());
    }

    #[test]
    fn descendant_inventory_tracks_parentage_independent_of_visit_order() {
        let mut original = scan();
        assert!(original.record(3, 2, 23, 13, true));
        assert!(original.record(2, 1, 23, 12, true));
        let original = original.finish().unwrap();

        let mut reordered = scan();
        assert!(reordered.record(2, 1, 23, 12, true));
        assert!(reordered.record(3, 2, 23, 13, true));
        assert_eq!(original, reordered.finish().unwrap());

        let mut moved = scan();
        assert!(moved.record(2, 1, 23, 12, true));
        assert!(moved.record(3, 1, 23, 13, true));
        assert_ne!(original, moved.finish().unwrap());

        let mut incomplete = scan();
        assert!(incomplete.record(3, 2, 23, 13, true));
        assert!(incomplete.finish().is_err());
    }
}
