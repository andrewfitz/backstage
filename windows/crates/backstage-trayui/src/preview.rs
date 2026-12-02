use std::mem::size_of;

use backstage_backend::tray::TrayWindow;
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND, LPARAM, RECT, WAIT_TIMEOUT},
    Graphics::{
        Dwm::{
            DWM_THUMBNAIL_PROPERTIES, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE, DWMWA_CLOAKED,
            DwmGetWindowAttribute, DwmRegisterThumbnail, DwmUnregisterThumbnail,
            DwmUpdateThumbnailProperties,
        },
        Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    },
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    },
};

use crate::{AppMenu, PreviewKind};

const MAX_THUMBNAILS: usize = 12;

#[derive(Default)]
pub(crate) struct Preview {
    thumbnails: Vec<isize>,
    last_render: Option<Render>,
}

#[derive(PartialEq, Eq)]
struct Render {
    identity: (u32, u64),
    area: [i32; 4],
    monitor: [i32; 4],
    sources: Vec<Source>,
}

#[derive(PartialEq, Eq)]
struct Source {
    hwnd: HWND,
    rect: [i32; 4],
}

impl Preview {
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
        let mut sources = Vec::new();
        if process_birth(app.pid) == Some(app.birth) {
            let mut query = Sources {
                pid: app.pid,
                sources: &mut sources,
            };
            unsafe {
                EnumWindows(
                    Some(collect_window),
                    (&mut query as *mut Sources).cast::<()>() as LPARAM,
                )
            };
        }
        let Some(front) = sources.first() else {
            self.clear();
            return "No preview available.";
        };
        let monitor = unsafe { MonitorFromWindow(front.hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut monitor_info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut monitor_info) } == 0 {
            self.clear();
            return "No preview available.";
        }
        let screen = monitor_info.rcMonitor;
        let render = Render {
            identity: (app.pid, app.birth),
            area: coordinates(area),
            monitor: coordinates(screen),
            sources,
        };
        if self.last_render.as_ref() == Some(&render) && !self.thumbnails.is_empty() {
            return "";
        }
        self.clear();

        // Register back-to-front. Each surface originates from the selected
        // process, and its destination stays inside the preview area.
        for source in render.sources.iter().rev() {
            if !identity(source.hwnd)
                .is_some_and(|window| window.pid == app.pid && window.birth == app.birth)
            {
                continue;
            }
            let Some(rect) = map_rect(source.rect, screen, area) else {
                continue;
            };
            let mut thumbnail = 0;
            if unsafe { DwmRegisterThumbnail(destination, source.hwnd, &mut thumbnail) } < 0 {
                continue;
            }
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE,
                rcDestination: rect,
                fVisible: 1,
                ..Default::default()
            };
            if unsafe { DwmUpdateThumbnailProperties(thumbnail, &props) } >= 0 {
                self.thumbnails.push(thumbnail);
            } else {
                unsafe { DwmUnregisterThumbnail(thumbnail) };
            }
        }
        if self.thumbnails.is_empty() {
            "No preview available."
        } else {
            self.last_render = Some(render);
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

struct Sources<'a> {
    pid: u32,
    sources: &'a mut Vec<Source>,
}

unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> i32 {
    let query = unsafe { &mut *(lparam as *mut Sources) };
    if window_pid(hwnd) != Some(query.pid)
        || unsafe { IsWindowVisible(hwnd) } == 0
        || unsafe { IsIconic(hwnd) } != 0
    {
        return 1;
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
        return 1;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) } != 0
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        query.sources.push(Source {
            hwnd,
            rect: coordinates(rect),
        });
    }
    i32::from(query.sources.len() < MAX_THUMBNAILS)
}

fn coordinates(rect: RECT) -> [i32; 4] {
    [rect.left, rect.top, rect.right, rect.bottom]
}

fn map_rect([left, top, right, bottom]: [i32; 4], screen: RECT, area: RECT) -> Option<RECT> {
    let screen_width = f64::from(screen.right) - f64::from(screen.left);
    let screen_height = f64::from(screen.bottom) - f64::from(screen.top);
    let area_width = f64::from(area.right) - f64::from(area.left);
    let area_height = f64::from(area.bottom) - f64::from(area.top);
    if screen_width <= 0.0 || screen_height <= 0.0 || area_width <= 0.0 || area_height <= 0.0 {
        return None;
    }
    let scale = (area_width / screen_width).min(area_height / screen_height);
    let x_offset = f64::from(area.left) + (area_width - scale * screen_width) / 2.0;
    let y_offset = f64::from(area.top) + (area_height - scale * screen_height) / 2.0;
    let x = |coord| {
        (((f64::from(coord) - f64::from(screen.left)) * scale + x_offset).round() as i32)
            .clamp(area.left, area.right)
    };
    let y = |coord| {
        (((f64::from(coord) - f64::from(screen.top)) * scale + y_offset).round() as i32)
            .clamp(area.top, area.bottom)
    };
    let rect = RECT {
        left: x(left),
        top: y(top),
        right: x(right),
        bottom: y(bottom),
    };
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}
