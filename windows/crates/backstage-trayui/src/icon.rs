use std::{
    mem::size_of,
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject,
    },
    UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        Shell::*,
        WindowsAndMessaging::{
            CreateIconIndirect, DestroyIcon, FindWindowW, HICON, ICONINFO, IDI_APPLICATION,
            LoadIconW, SM_CXSMICON,
        },
    },
};

use crate::native::wide;

pub(crate) const ICON_ID: u32 = 1;

pub(crate) struct TrayIcon {
    hwnd: HWND,
    callback: u32,
    visible: bool,
    rendered: Option<(usize, String, i32)>,
}

impl TrayIcon {
    pub(crate) fn new(hwnd: HWND, callback: u32) -> Self {
        Self {
            hwnd,
            callback,
            visible: false,
            rendered: None,
        }
    }

    pub(crate) fn set(&mut self, visible: bool, count: usize, tip: &str) {
        if !visible {
            self.remove();
            return;
        }
        let size = icon_size();
        if self.visible
            && self
                .rendered
                .as_ref()
                .is_some_and(|(n, text, px)| *n == count && text == tip && *px == size)
        {
            return;
        }
        let mut data = self.data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = self.callback;
        let icon = draw_icon(count, size);
        data.hIcon = if icon.is_null() {
            unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }
        } else {
            icon
        };
        copy_text(tip, &mut data.szTip);
        unsafe {
            if self.visible && Shell_NotifyIconW(NIM_MODIFY, &data) == 0 {
                self.visible = false;
            }
            if !self.visible && Shell_NotifyIconW(NIM_ADD, &data) != 0 {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                self.visible = Shell_NotifyIconW(NIM_SETVERSION, &data) != 0;
                if !self.visible {
                    Shell_NotifyIconW(NIM_DELETE, &data);
                }
            }
            if !icon.is_null() {
                DestroyIcon(icon);
            }
        }
        self.rendered = self.visible.then(|| (count, tip.into(), size));
    }

    pub(crate) fn explorer_restarted(&mut self) {
        self.visible = false;
        self.rendered = None;
    }

    pub(crate) fn notify(&self, message: &str, success: bool) {
        if !self.visible {
            return;
        }
        let mut data = self.data();
        data.uFlags = NIF_INFO | NIF_REALTIME;
        data.dwInfoFlags =
            NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME | if success { NIIF_INFO } else { NIIF_WARNING };
        copy_text("Backstage", &mut data.szInfoTitle);
        copy_text(message, &mut data.szInfo);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    pub(crate) fn bounds(&self) -> Option<RECT> {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            ..Default::default()
        };
        let mut rect = RECT::default();
        let code = unsafe { Shell_NotifyIconGetRect(&id, &mut rect) };
        (code >= 0).then_some(rect)
    }

    pub(crate) fn return_focus(&self) {
        if self.visible {
            unsafe { Shell_NotifyIconW(NIM_SETFOCUS, &self.data()) };
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            ..Default::default()
        }
    }

    fn remove(&mut self) {
        if self.visible {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data()) };
            self.visible = false;
        }
        self.rendered = None;
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

fn copy_text(text: &str, destination: &mut [u16]) {
    let mut count = 0;
    for ch in text.chars() {
        let mut encoded = [0; 2];
        let units = ch.encode_utf16(&mut encoded);
        if count + units.len() >= destination.len() {
            break;
        }
        let end = count + units.len();
        destination[count..end].copy_from_slice(units);
        count = end;
    }
}

fn icon_size() -> i32 {
    let shell = unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()) };
    let dpi = unsafe { GetDpiForWindow(shell) }.max(96);
    unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.clamp(16, 64)
}

// Three by five pixel digits remain legible at the smallest tray icon size.
const DIGITS: [[u8; 5]; 11] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 2, 2, 2],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
    [0, 2, 7, 2, 0],
];

fn draw_icon(count: usize, size: i32) -> HICON {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = null_mut();
    let bitmap =
        unsafe { CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if bitmap.is_null() {
        return null_mut();
    }
    let pixels =
        unsafe { std::slice::from_raw_parts_mut(bits.cast::<u32>(), (size * size) as usize) };
    for row in 0..size {
        for column in 0..size {
            let edge_x = column.min(size - 1 - column);
            let edge_y = row.min(size - 1 - row);
            pixels[(row * size + column) as usize] = match (edge_x, edge_y) {
                (0, 0 | 1) | (1, 0) => 0,
                (0, _) | (_, 0) => 0xFF8A9FFD,
                _ => 0xFF293E92,
            };
        }
    }

    let digits = if count >= 100 {
        String::from("99+")
    } else {
        count.to_string()
    };
    let width = (digits.len() * 4 - 1) as i32;
    let scale = ((size - 2) / width).min((size - 4) / 5);
    let left = (size - width * scale) / 2;
    let top = (size - 5 * scale) / 2;
    for (index, digit) in digits.bytes().enumerate() {
        let glyph = DIGITS[if digit == b'+' {
            10
        } else {
            (digit - b'0') as usize
        }];
        for (row, pattern) in glyph.into_iter().enumerate() {
            for column in 0..3 {
                if pattern & (1 << (2 - column)) == 0 {
                    continue;
                }
                let x = left + (index as i32 * 4 + column) * scale;
                let y = top + row as i32 * scale;
                for dy in 0..scale {
                    let start = ((y + dy) * size + x) as usize;
                    pixels[start..start + scale as usize].fill(0xFFFFFFFF);
                }
            }
        }
    }

    let mask_bits = vec![0u8; (((size + 15) / 16) * 2 * size) as usize];
    let mask = unsafe { CreateBitmap(size, size, 1, 1, mask_bits.as_ptr().cast()) };
    let icon = if mask.is_null() {
        null_mut()
    } else {
        unsafe {
            CreateIconIndirect(&ICONINFO {
                fIcon: 1,
                hbmMask: mask,
                hbmColor: bitmap,
                ..Default::default()
            })
        }
    };
    unsafe {
        if !mask.is_null() {
            DeleteObject(mask);
        }
        DeleteObject(bitmap);
    }
    icon
}
