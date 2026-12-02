use std::mem::size_of;

use backstage_backend::tray::TrayWindow;
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND, RECT, SIZE, WAIT_TIMEOUT},
    Graphics::{
        Dwm::{
            DWM_THUMBNAIL_PROPERTIES, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE, DWMWA_CLOAKED,
            DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute, DwmQueryThumbnailSourceSize,
            DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
        },
        Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    },
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    },
    UI::WindowsAndMessaging::{GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible},
};

use crate::{
    AppMenu, PreviewKind,
    geometry::{Bounds, PreviewMap, has_area},
};

#[derive(Default)]
pub(crate) struct Preview {
    thumbnails: Vec<isize>,
    last_render: Option<Render>,
    authorized: Option<((u32, u64), Vec<TrayWindow>)>,
}

#[derive(PartialEq, Eq)]
struct Render {
    identity: (u32, u64),
    area: Bounds,
    sources: Vec<Source>,
}

#[derive(PartialEq, Eq)]
struct Source {
    hwnd: HWND,
    pid: u32,
    birth: u64,
    rect: Bounds,
    monitor: Option<Bounds>,
}

impl Preview {
    pub(crate) fn set_windows(&mut self, app: (u32, u64), windows: Vec<TrayWindow>) {
        self.authorized = Some((app, windows));
    }

    pub(crate) fn update(
        &mut self,
        destination: HWND,
        app: Option<&AppMenu>,
        area: RECT,
    ) -> &'static str {
        let Some(app) = app else {
            self.clear();
            return "Select an app to preview it.";
        };
        if app.preview != PreviewKind::Live {
            self.clear();
            return match app.preview {
                PreviewKind::Viewer => "Open the viewer to see this app.",
                _ => "No preview available.",
            };
        }
        let app = (app.pid, app.birth);
        let Some((_, windows)) = self
            .authorized
            .as_ref()
            .filter(|(identity, _)| *identity == app)
        else {
            self.clear();
            return "Loading preview…";
        };
        let render = Render {
            identity: app,
            area: coordinates(area),
            sources: windows.iter().filter_map(source).collect(),
        };
        if self.last_render.as_ref() == Some(&render) {
            return "";
        }
        self.clear();

        let bounds = render
            .sources
            .iter()
            .flat_map(|source| std::iter::once(source.rect).chain(source.monitor));
        let Some(map) = PreviewMap::new(render.area, bounds) else {
            return "No preview available.";
        };

        // Register back-to-front using only windows the backend verified for
        // this app, including windows from its managed child processes.
        for source in render.sources.iter().rev() {
            let mut thumbnail = 0;
            if unsafe { DwmRegisterThumbnail(destination, source.hwnd, &mut thumbnail) } < 0 {
                continue;
            }
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE,
                rcDestination: thumbnail_rect(thumbnail, map.project(source.rect)),
                fVisible: 1,
                ..Default::default()
            };
            // Registration does not present any pixels before this check.
            if identity(source.hwnd)
                .is_some_and(|window| window.pid == source.pid && window.birth == source.birth)
                && unsafe { DwmUpdateThumbnailProperties(thumbnail, &props) } >= 0
            {
                self.thumbnails.push(thumbnail);
            } else {
                unsafe { DwmUnregisterThumbnail(thumbnail) };
            }
        }
        if self.thumbnails.is_empty() {
            "No preview available."
        } else {
            // Retry a missing thumbnail even if the window geometry stays put.
            if self.thumbnails.len() == render.sources.len() {
                self.last_render = Some(render);
            }
            ""
        }
    }

    pub(crate) fn clear(&mut self) {
        for thumbnail in self.thumbnails.drain(..) {
            unsafe { DwmUnregisterThumbnail(thumbnail) };
        }
        self.last_render = None;
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.clear();
    }
}

pub(crate) fn identity(hwnd: HWND) -> Option<TrayWindow> {
    let pid = window_pid(hwnd)?;
    let birth = process_birth(pid)?;
    (window_pid(hwnd) == Some(pid)).then_some(TrayWindow {
        hwnd: hwnd as u64,
        pid,
        birth,
    })
}

pub(crate) fn window_matches(window: &TrayWindow) -> bool {
    let hwnd = window.hwnd as HWND;
    (unsafe { IsWindowVisible(hwnd) }) != 0
        && identity(hwnd).is_some_and(|live| live.pid == window.pid && live.birth == window.birth)
}

pub(crate) fn window_pid(hwnd: HWND) -> Option<u32> {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    (thread != 0 && pid != 0).then_some(pid)
}

fn process_birth(pid: u32) -> Option<u64> {
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if process.is_null() {
        return None;
    }
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let found =
        unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) };
    let alive = unsafe { WaitForSingleObject(process, 0) } == WAIT_TIMEOUT;
    unsafe { CloseHandle(process) };
    (found != 0 && alive)
        .then_some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

fn source(window: &TrayWindow) -> Option<Source> {
    let hwnd = window.hwnd as HWND;
    if !window_matches(window) || unsafe { IsIconic(hwnd) } != 0 {
        return None;
    }
    let mut cloaked = 0u32;
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    } < 0
        || cloaked != 0
    {
        return None;
    }
    let mut rect = RECT::default();
    let frame_available = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    } >= 0
        && has_area(coordinates(rect));
    if !frame_available && unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let rect = coordinates(rect);
    has_area(rect).then(|| Source {
        hwnd,
        pid: window.pid,
        birth: window.birth,
        rect,
        monitor: monitor_bounds(hwnd),
    })
}

fn monitor_bounds(hwnd: HWND) -> Option<Bounds> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(coordinates(info.rcMonitor))
}

fn coordinates(rect: RECT) -> Bounds {
    [rect.left, rect.top, rect.right, rect.bottom]
}

fn thumbnail_rect(thumbnail: isize, slot: Bounds) -> RECT {
    let mut size = SIZE::default();
    let bounds = if unsafe { DwmQueryThumbnailSourceSize(thumbnail, &mut size) } >= 0 {
        let source = [0, 0, size.cx, size.cy];
        // The composited surface can differ slightly from the window frame.
        PreviewMap::new(slot, [source]).map_or(slot, |map| map.project(source))
    } else {
        slot
    };
    let [left, top, right, bottom] = bounds;
    RECT {
        left,
        top,
        right,
        bottom,
    }
}
