use backstage_capture::{CaptureSource, capture};
use backstage_launch::{Monitor, Window};
use std::{io::Cursor, ptr::without_provenance_mut};
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, POINT, RECT, WAIT_TIMEOUT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessId, GetProcessTimes, PROCESS_NAME_WIN32,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    GetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClassNameW, GetClientRect, GetWindowRect, GetWindowThreadProcessId,
    IsChild, IsIconic, IsWindowVisible,
};
use windows::core::PWSTR;

#[repr(C)]
pub struct Request {
    process: usize,
    control: usize,
    birth: u64,
    pid: u32,
    thread: u32,
    client_width: i32,
    client_height: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

const _REQUEST_SIZE: () = assert!(size_of::<Request>() == 56);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    root: usize,
    root_thread: u32,
    root_bounds: Monitor,
    roi: Monitor,
}

fn protected_kit() -> Option<String> {
    let folder =
        unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KNOWN_FOLDER_FLAG(0), None) }.ok()?;
    let value = unsafe { folder.to_string() };
    unsafe { CoTaskMemFree(Some(folder.0.cast())) };
    Some(format!("{}\\BackstageTests\\E0ChildSession", value.ok()?))
}

fn process_pinned(request: &Request, kit: &str) -> bool {
    let process = HANDLE(without_provenance_mut(request.process));
    let mut birth = FILETIME::default();
    let mut own_session = 0;
    let mut viewer_session = 0;
    let mut path = [0u16; 1024];
    let mut count = path.len() as u32;
    let valid = unsafe {
        request.pid != 0
            && request.birth != 0
            && WaitForSingleObject(process, 0) == WAIT_TIMEOUT
            && GetProcessId(process) == request.pid
            && GetProcessTimes(
                process,
                &mut birth,
                &mut FILETIME::default(),
                &mut FILETIME::default(),
                &mut FILETIME::default(),
            )
            .is_ok()
            && ProcessIdToSessionId(GetCurrentProcessId(), &mut own_session).is_ok()
            && ProcessIdToSessionId(request.pid, &mut viewer_session).is_ok()
            && own_session != 0
            && own_session == viewer_session
            && own_session == WTSGetActiveConsoleSessionId()
            && QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut count,
            )
            .is_ok()
    };
    valid
        && ((u64::from(birth.dwHighDateTime) << 32) | u64::from(birth.dwLowDateTime))
            == request.birth
        && path
            .get(..count as usize)
            .and_then(|path| String::from_utf16(path).ok())
            .is_some_and(|path| path.eq_ignore_ascii_case(&format!("{kit}\\RdpNativeHost.exe")))
}

fn geometry(request: &Request, kit: &str) -> Option<Geometry> {
    if !process_pinned(request, kit)
        || !unsafe {
            AreDpiAwarenessContextsEqual(
                GetThreadDpiAwarenessContext(),
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            )
        }
        .as_bool()
    {
        return None;
    }
    if !(4..=2048).contains(&request.width)
        || !(4..=2048).contains(&request.height)
        || request.left < 0
        || request.top < 0
        || request.thread == 0
    {
        return None;
    }
    let control = HWND(without_provenance_mut(request.control));
    let mut pid = 0;
    let root = unsafe { GetAncestor(control, GA_ROOT) };
    if root == control
        || root.0.is_null()
        || unsafe { GetWindowThreadProcessId(control, Some(&mut pid)) } != request.thread
        || pid != request.pid
        || !unsafe { IsChild(root, control).as_bool() }
    {
        return None;
    }
    let root_thread = unsafe { GetWindowThreadProcessId(root, Some(&mut pid)) };
    if root_thread == 0
        || pid != request.pid
        || unsafe { IsIconic(root).as_bool() }
        || !unsafe { IsWindowVisible(root).as_bool() && IsWindowVisible(control).as_bool() }
    {
        return None;
    }
    let mut class = [0u16; 64];
    let class_length = usize::try_from(unsafe { GetClassNameW(root, &mut class) }).ok()?;
    if String::from_utf16(class.get(..class_length)?)
        .ok()?
        .as_str()
        != "BackstageE0NativeRdp"
    {
        return None;
    }
    let mut cloak = 0u32;
    unsafe { DwmGetWindowAttribute(root, DWMWA_CLOAKED, (&mut cloak as *mut u32).cast(), 4) }
        .ok()?;
    if cloak & 1 == 0 {
        return None;
    }

    let mut client = RECT::default();
    let mut root_rect = RECT::default();
    unsafe { GetClientRect(control, &mut client) }.ok()?;
    unsafe { GetWindowRect(root, &mut root_rect) }.ok()?;
    let mut left = POINT {
        x: request.left,
        y: request.top,
    };
    let mut right = POINT {
        x: left.x.checked_add(request.width)?,
        y: left.y.checked_add(request.height)?,
    };
    if client.right != request.client_width
        || client.bottom != request.client_height
        || right.x > client.right
        || right.y > client.bottom
        || !unsafe {
            ClientToScreen(control, &mut left).as_bool()
                && ClientToScreen(control, &mut right).as_bool()
        }
        || right.x.checked_sub(left.x)? != request.width
        || right.y.checked_sub(left.y)? != request.height
        || left.x < root_rect.left
        || left.y < root_rect.top
        || right.x > root_rect.right
        || right.y > root_rect.bottom
    {
        return None;
    }
    Some(Geometry {
        root: root.0.addr(),
        root_thread,
        root_bounds: Monitor {
            left: root_rect.left,
            top: root_rect.top,
            right: root_rect.right,
            bottom: root_rect.bottom,
        },
        roi: Monitor {
            left: left.x,
            top: left.y,
            right: right.x,
            bottom: right.y,
        },
    })
}

fn scoped_sample(request: &Request) -> Result<[u8; 48], u32> {
    let kit = protected_kit().ok_or(2u32)?;
    let before = geometry(request, &kit).ok_or(2u32)?;
    let viewer = Window {
        hwnd: before.root,
        pid: request.pid,
        birth: request.birth,
        title: "Backstage E0 RDP host".into(),
        bounds: before.root_bounds,
        visible: true,
        minimized: false,
    };
    let same = |window: &Window| {
        window.hwnd == before.root
            && window.pid == request.pid
            && window.birth == request.birth
            && geometry(request, &kit) == Some(before)
    };
    let shot = capture(
        before.roi,
        std::slice::from_ref(&viewer),
        1.0,
        CaptureSource::WindowsGraphicsCapture,
        &same,
    )
    .map_err(|error| {
        if error
            .to_string()
            .contains("timed out waiting for a fresh window frame")
        {
            5u32
        } else {
            3u32
        }
    })?;
    if !same(&viewer)
        || shot.width != request.width as u32
        || shot.height != request.height as u32
        || shot.origin != (before.roi.left, before.roi.top)
    {
        return Err(2);
    }
    let mut decoder = png::Decoder::new(Cursor::new(shot.png))
        .read_info()
        .map_err(|_| 4u32)?;
    let limit = request.width as usize * request.height as usize * 3;
    if decoder.output_buffer_size() != Some(limit) {
        return Err(4);
    }
    let mut rgb = vec![0; limit];
    let frame = decoder.next_frame(&mut rgb).map_err(|_| 4u32)?;
    if frame.width != shot.width
        || frame.height != shot.height
        || frame.color_type != png::ColorType::Rgb
        || frame.bit_depth != png::BitDepth::Eight
        || frame.buffer_size() != limit
        || !same(&viewer)
    {
        return Err(4);
    }
    super::samples(&rgb, shot.width as usize, shot.height as usize).ok_or(4)
}

// The caller supplies one immutable ABI request and a disjoint 48-byte buffer.
// A return value other than one does not publish any sample bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn backstage_e5_wgc_sample(
    request: *const Request,
    output: *mut [u8; 48],
) -> u32 {
    let (Some(request), Some(output)) = (unsafe { request.as_ref() }, unsafe { output.as_mut() })
    else {
        return 2;
    };
    match scoped_sample(request) {
        Ok(samples) => {
            *output = samples;
            1
        }
        Err(error) => error,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn backstage_e5_wgc_target_ready(request: *const Request) -> u32 {
    let Some(request) = (unsafe { request.as_ref() }) else {
        return 2;
    };
    u32::from(
        protected_kit()
            .and_then(|kit| geometry(request, &kit))
            .is_some(),
    )
}
