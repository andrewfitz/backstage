use std::{
    io,
    mem::size_of,
    ptr::{null, null_mut},
};

use backstage_backend::{
    RequestedMode,
    tray::{TrayAction, TrayWindow},
};
use windows::{
    Win32::Foundation::HWND as AutomationWindow,
    Win32::UI::Accessibility::{
        NotificationKind_ActionAborted, NotificationKind_ActionCompleted,
        NotificationProcessing_ImportantMostRecent, UiaHostProviderFromHwnd,
        UiaRaiseNotificationEvent,
    },
    core::BSTR,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{
        CreateFontIndirectW, DEFAULT_GUI_FONT, DeleteObject, GetMonitorInfoW, GetStockObject,
        HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
    },
    UI::{
        HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, SystemParametersInfoForDpi},
        Input::KeyboardAndMouse::{EnableWindow, SetFocus},
        WindowsAndMessaging::*,
    },
};

use crate::{
    AppMenu, MenuItem, MenuModel, PreviewKind, SettingsMenu, native::wide, preview::Preview,
};

pub(crate) const PANEL_STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
pub(crate) const PANEL_EX_STYLE: u32 = WS_EX_TOOLWINDOW;
pub(crate) const SEND: usize = 100;
pub(crate) const SETTINGS: usize = 101;
pub(crate) const APPS: usize = 102;
pub(crate) const SHOW: usize = 103;
pub(crate) const QUIT: usize = 104;
pub(crate) const FORCE_QUIT: usize = 105;

pub(crate) struct Panel {
    hwnd: HWND,
    send: HWND,
    settings: HWND,
    detail: HWND,
    apps_label: HWND,
    apps: HWND,
    show: HWND,
    quit: HWND,
    force_quit: HWND,
    preview_label: HWND,
    placeholder: HWND,
    status: HWND,
    anchor: RECT,
    compact: bool,
    selected: Option<(u32, u64)>,
    preview: Preview,
    preview_area: RECT,
    font: HFONT,
    dpi: u32,
}

impl Panel {
    pub(crate) fn new(hwnd: HWND) -> io::Result<Self> {
        Ok(Self {
            hwnd,
            send: button(hwnd, "Send Front Window Backstage", SEND)?,
            settings: button(hwnd, "Settings", SETTINGS)?,
            detail: label(hwnd, "Loading Backstage…")?,
            apps_label: label(hwnd, "Apps backstage")?,
            apps: child(
                hwnd,
                "LISTBOX",
                "",
                APPS,
                WS_TABSTOP
                    | WS_BORDER
                    | WS_VSCROLL
                    | WS_HSCROLL
                    | LBS_NOTIFY as u32
                    | LBS_NOINTEGRALHEIGHT as u32,
            )?,
            show: button(hwnd, "Show on My Screen", SHOW)?,
            quit: button(hwnd, "Quit", QUIT)?,
            force_quit: button(hwnd, "Force Quit", FORCE_QUIT)?,
            preview_label: label(hwnd, "App preview")?,
            placeholder: label(hwnd, "Select an app to preview it.")?,
            status: label(hwnd, "")?,
            anchor: RECT::default(),
            compact: true,
            selected: None,
            preview: Preview::default(),
            preview_area: RECT::default(),
            font: null_mut(),
            dpi: 0,
        })
    }

    pub(crate) fn show(
        &mut self,
        anchor: RECT,
        model: Option<&MenuModel>,
        busy: bool,
        has_send_target: bool,
        hotkey_error: Option<&str>,
    ) {
        self.compact = model.is_none_or(|menu| menu.apps.is_empty());
        self.position(Some(anchor));
        self.update_model(model, busy, has_send_target, hotkey_error, true);
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
            let focus = if model.is_some_and(|menu| !menu.apps.is_empty()) {
                self.apps
            } else if !busy && has_send_target && model.is_some_and(|menu| menu.send.enabled) {
                self.send
            } else {
                self.settings
            };
            if !busy {
                SetFocus(focus);
            }
        }
        self.render_preview(model);
    }

    pub(crate) fn position(&mut self, anchor: Option<RECT>) {
        if let Some(anchor) = anchor {
            self.anchor = anchor;
        }
        let anchor = self.anchor;
        let point = POINT {
            x: anchor.left,
            y: anchor.top,
        };
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
                bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
            }
        };
        // Move the hidden window onto the target monitor before asking for its DPI.
        if unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) } != monitor {
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    point.x,
                    point.y,
                    0,
                    0,
                    SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        let margin = dip(6, dpi);
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: dip(478, dpi),
            bottom: dip(if self.compact { 158 } else { 420 }, dpi),
        };
        unsafe { AdjustWindowRectExForDpi(&mut frame, PANEL_STYLE, 0, PANEL_EX_STYLE, dpi) };
        let width = (frame.right - frame.left).min((work.right - work.left - margin * 2).max(1));
        let height = (frame.bottom - frame.top).min((work.bottom - work.top - margin * 2).max(1));
        let x = (anchor.right - width).clamp(
            work.left + margin,
            (work.right - width - margin).max(work.left + margin),
        );
        let above = anchor.top - margin - height;
        let y = (if above >= work.top {
            above
        } else {
            anchor.bottom + margin
        })
        .clamp(
            work.top + margin,
            (work.bottom - height - margin).max(work.top + margin),
        );
        unsafe {
            SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, width, height, SWP_NOACTIVATE);
        }
        self.layout(dpi);
    }

    pub(crate) fn hide(&mut self) {
        self.preview = Preview::default();
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    pub(crate) fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    pub(crate) fn update_model(
        &mut self,
        model: Option<&MenuModel>,
        busy: bool,
        has_send_target: bool,
        hotkey_error: Option<&str>,
        reload_apps: bool,
    ) {
        enabled(self.settings, model.is_some() && !busy);
        let compact = model.is_none_or(|menu| menu.apps.is_empty());
        if compact != self.compact {
            self.compact = compact;
            self.position(None);
        }
        let Some(model) = model else {
            for control in [self.send, self.apps, self.show, self.quit, self.force_quit] {
                enabled(control, false);
            }
            return;
        };
        let app_rows = &model.apps;
        if reload_apps {
            let old_selected = self.selected;
            let top = unsafe { SendMessageW(self.apps, LB_GETTOPINDEX, 0, 0) };
            unsafe {
                SendMessageW(self.apps, WM_SETREDRAW, 0, 0);
                SendMessageW(self.apps, LB_RESETCONTENT, 0, 0);
                let mut extent = 0;
                for row in app_rows {
                    let text = wide(&row.label);
                    extent = extent.max(text.len() * dip(8, self.dpi) as usize);
                    SendMessageW(self.apps, LB_ADDSTRING, 0, text.as_ptr() as isize);
                }
                SendMessageW(self.apps, LB_SETHORIZONTALEXTENT, extent, 0);
                if top > 0 && (top as usize) < app_rows.len() {
                    SendMessageW(self.apps, LB_SETTOPINDEX, top as usize, 0);
                }
                let index = if let Some(identity) = old_selected {
                    app_rows
                        .iter()
                        .position(|row| (row.pid, row.birth) == identity)
                } else {
                    (!app_rows.is_empty()).then_some(0)
                };
                if let Some(index) = index {
                    SendMessageW(self.apps, LB_SETCURSEL, index, 0);
                }
                SendMessageW(self.apps, WM_SETREDRAW, 1, 0);
                windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.apps, null(), 1);
            }
        }

        let detail = if let Some(reason) = model.send.reason.as_deref() {
            reason.to_owned()
        } else if !has_send_target {
            "No active app to send backstage.".into()
        } else if let Some(shortcut) = model.shortcut.as_deref() {
            format!("Shortcut  {}", pretty_shortcut(shortcut))
        } else {
            hotkey_error.unwrap_or("").into()
        };
        set_text(self.detail, &detail);
        set_text(
            self.apps_label,
            if app_rows.is_empty() {
                "No apps backstage"
            } else {
                "Apps backstage"
            },
        );
        enabled(self.send, model.send.enabled && has_send_target && !busy);
        enabled(self.apps, !app_rows.is_empty());
        self.select(model, busy);
    }

    pub(crate) fn select(&mut self, model: &MenuModel, busy: bool) {
        let index = unsafe { SendMessageW(self.apps, LB_GETCURSEL, 0, 0) };
        let app = model.apps.get(index as usize);
        self.selected = app.map(|app| (app.pid, app.birth));
        set_text(
            self.show,
            app.map_or("Show on My Screen", |app| app.show.label),
        );
        enabled(self.show, app.is_some_and(|app| app.show.enabled) && !busy);
        enabled(self.quit, app.is_some_and(|app| app.quit.enabled) && !busy);
        enabled(
            self.force_quit,
            app.is_some_and(|app| app.force_quit.enabled) && !busy,
        );
    }

    pub(crate) fn selected_app<'a>(&self, model: &'a MenuModel) -> Option<&'a AppMenu> {
        let (pid, birth) = self.selected?;
        model
            .apps
            .iter()
            .find(|app| app.pid == pid && app.birth == birth)
    }

    pub(crate) fn render_preview(&mut self, model: Option<&MenuModel>) {
        if !self.visible() {
            return;
        }
        if self.preview_area.bottom <= self.preview_area.top {
            self.preview.clear();
            return;
        }
        let app = model.and_then(|model| self.selected_app(model));
        let message = self.preview.update(self.hwnd, app, self.preview_area);
        if message.is_empty() {
            unsafe { ShowWindow(self.placeholder, SW_HIDE) };
        } else {
            set_text(self.placeholder, message);
            unsafe { ShowWindow(self.placeholder, SW_SHOWNA) };
        }
    }

    pub(crate) fn preview_target(&self, model: Option<&MenuModel>) -> Option<(u32, u64)> {
        let app = self.selected_app(model?)?;
        (app.preview == PreviewKind::Live
            && self.visible()
            && self.preview_area.bottom > self.preview_area.top)
            .then_some((app.pid, app.birth))
    }

    pub(crate) fn set_preview_windows(&mut self, target: (u32, u64), windows: Vec<TrayWindow>) {
        self.preview.set_windows(target, windows);
    }

    pub(crate) fn status(&self, status: &str) {
        set_text(self.status, status);
    }

    pub(crate) fn announce(&self, message: &str, success: bool) -> bool {
        self.status(message);
        if !self.visible() {
            return false;
        }
        let Ok(provider) = (unsafe { UiaHostProviderFromHwnd(AutomationWindow(self.status)) })
        else {
            return false;
        };
        let kind = if success {
            NotificationKind_ActionCompleted
        } else {
            NotificationKind_ActionAborted
        };
        unsafe {
            UiaRaiseNotificationEvent(
                &provider,
                kind,
                NotificationProcessing_ImportantMostRecent,
                &BSTR::from(message),
                &BSTR::from("Backstage action"),
            )
            .is_ok()
        }
    }

    pub(crate) fn open_settings(&self, menu: &SettingsMenu) -> Option<TrayAction> {
        let popup = SettingsPopup::new(menu)?;
        let mut anchor = RECT::default();
        unsafe { GetWindowRect(self.settings, &mut anchor) };
        let command = unsafe {
            TrackPopupMenuEx(
                popup.root,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTALIGN,
                anchor.right,
                anchor.bottom,
                self.hwnd,
                null(),
            )
        };
        match command {
            1 if menu.automatic.enabled => Some(TrayAction::SelectMode(RequestedMode::Automatic)),
            2 if menu.display.enabled => Some(TrayAction::SelectMode(RequestedMode::Display)),
            3 if menu.isolated.enabled => Some(TrayAction::SelectMode(RequestedMode::Isolated)),
            4 if menu.keep_in_tray.enabled => {
                Some(TrayAction::KeepInTray(!menu.keep_in_tray.checked))
            }
            5 if menu.start_at_login.enabled => {
                Some(TrayAction::StartAtLogin(!menu.start_at_login.checked))
            }
            6 if menu.install_driver.enabled => Some(TrayAction::InstallDisplayDriver),
            7 if menu.open_isolated.enabled => Some(TrayAction::OpenIsolatedDesktop),
            8 if menu.quit_backstage.enabled => Some(TrayAction::QuitBackstage),
            _ => None,
        }
    }

    fn layout(&mut self, dpi: u32) {
        self.update_font(dpi);
        let mut client = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut client) };
        let unit = |value| dip(value, dpi);
        let inset = unit(12);
        let gap = unit(8);
        let body = (client.right - inset * 2).max(1);
        let settings_width = unit(95).min(body / 3);
        let row_height = unit(30);
        place(
            self.send,
            inset,
            inset,
            body - settings_width - gap,
            row_height,
        );
        place(
            self.settings,
            inset + body - settings_width,
            inset,
            settings_width,
            row_height,
        );
        place(self.detail, inset, unit(48), body, unit(30));
        place(self.apps_label, inset, unit(80), body, unit(20));
        for control in [self.apps, self.show, self.quit, self.force_quit] {
            unsafe { ShowWindow(control, if self.compact { SW_HIDE } else { SW_SHOWNA }) };
        }
        if self.compact {
            self.preview_area = RECT::default();
            for control in [self.preview_label, self.placeholder] {
                unsafe { ShowWindow(control, SW_HIDE) };
            }
            place(self.status, inset, unit(108), body, unit(38));
            return;
        }
        let list_height = ((client.bottom - unit(240)) / 2 + unit(24)).clamp(unit(44), unit(106));
        let action_width = (body - gap * 2).max(3) / 3;
        let action_top = unit(100) + list_height + gap;
        let status_top = (client.bottom - unit(36)).max(action_top + row_height);
        place(self.apps, inset, unit(100), body, list_height);
        for (index, control) in [self.show, self.quit, self.force_quit]
            .into_iter()
            .enumerate()
        {
            place(
                control,
                inset + index as i32 * (action_width + gap),
                action_top,
                action_width,
                row_height,
            );
        }
        let preview_top = action_top + row_height + unit(10);
        place(self.preview_label, inset, preview_top, body, unit(20));
        self.preview_area = RECT {
            left: inset,
            top: preview_top + unit(20),
            right: inset + body,
            bottom: status_top - gap,
        };
        place(
            self.placeholder,
            inset,
            self.preview_area.top + unit(8),
            body,
            unit(26),
        );
        place(self.status, inset, status_top, body, unit(32));
        let preview_fits = self.preview_area.bottom > self.preview_area.top + unit(25);
        for control in [self.preview_label, self.placeholder] {
            unsafe { ShowWindow(control, if preview_fits { SW_SHOWNA } else { SW_HIDE }) };
        }
        if !preview_fits {
            self.preview_area = RECT::default();
        }
    }

    fn update_font(&mut self, dpi: u32) {
        if self.dpi == dpi {
            return;
        }
        self.dpi = dpi;
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        let replacement = if unsafe {
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                0,
                dpi,
            )
        } != 0
        {
            unsafe { CreateFontIndirectW(&metrics.lfMessageFont) }
        } else {
            null_mut()
        };
        let font = if replacement.is_null() {
            unsafe { GetStockObject(DEFAULT_GUI_FONT) }
        } else {
            replacement
        };
        for control in [
            self.send,
            self.settings,
            self.detail,
            self.apps_label,
            self.apps,
            self.show,
            self.quit,
            self.force_quit,
            self.preview_label,
            self.placeholder,
            self.status,
        ] {
            unsafe { SendMessageW(control, WM_SETFONT, font as usize, 1) };
        }
        if !self.font.is_null() {
            unsafe { DeleteObject(self.font) };
        }
        self.font = replacement;
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.preview.clear();
        unsafe {
            DestroyWindow(self.hwnd);
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
        }
    }
}

struct SettingsPopup {
    root: HMENU,
}

impl SettingsPopup {
    fn new(items: &SettingsMenu) -> Option<Self> {
        let root = unsafe { CreatePopupMenu() };
        if root.is_null() {
            return None;
        }
        let popup = Self { root };
        let mode = unsafe { CreatePopupMenu() };
        if mode.is_null() {
            return None;
        }
        if unsafe { AppendMenuW(root, MF_POPUP, mode as usize, wide("Mode").as_ptr()) } == 0 {
            unsafe { DestroyMenu(mode) };
            return None;
        }
        for (id, item) in [
            (1, &items.automatic),
            (2, &items.display),
            (3, &items.isolated),
        ] {
            append(mode, id, item);
        }
        for (id, item) in [
            (4, &items.keep_in_tray),
            (5, &items.start_at_login),
            (6, &items.install_driver),
            (7, &items.open_isolated),
            (8, &items.quit_backstage),
        ] {
            if id == 6 || id == 8 {
                unsafe { AppendMenuW(root, MF_SEPARATOR, 0, null()) };
            }
            append(root, id, item);
        }
        Some(popup)
    }
}

impl Drop for SettingsPopup {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.root) };
    }
}

fn append(menu: HMENU, id: usize, item: &MenuItem) {
    let flags = MF_STRING
        | if item.enabled { 0 } else { MF_GRAYED }
        | if item.checked { MF_CHECKED } else { 0 };
    let label = if let Some(reason) = &item.reason {
        // Keep a malformed or very long backend error from sizing a native menu off-screen.
        let reason: String = reason
            .chars()
            .take(72)
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect();
        format!("{} ({reason})", item.label)
    } else {
        item.label.into()
    };
    unsafe { AppendMenuW(menu, flags, id, wide(&label.replace('&', "&&")).as_ptr()) };
}

fn child(parent: HWND, class: &str, title: &str, id: usize, style: u32) -> io::Result<HWND> {
    let handle = unsafe {
        CreateWindowExW(
            0,
            wide(class).as_ptr(),
            wide(title).as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            0,
            0,
            parent,
            id as HMENU,
            null_mut(),
            null(),
        )
    };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(handle)
    }
}

fn button(parent: HWND, title: &str, id: usize) -> io::Result<HWND> {
    child(
        parent,
        "BUTTON",
        title,
        id,
        WS_TABSTOP | BS_PUSHBUTTON as u32,
    )
}

fn label(parent: HWND, title: &str) -> io::Result<HWND> {
    child(
        parent,
        "STATIC",
        title,
        0,
        windows_sys::Win32::System::SystemServices::SS_NOPREFIX,
    )
}

fn place(hwnd: HWND, left: i32, top: i32, width: i32, height: i32) {
    unsafe { MoveWindow(hwnd, left, top, width.max(1), height.max(1), 1) };
}

fn enabled(hwnd: HWND, enable: bool) {
    unsafe { EnableWindow(hwnd, i32::from(enable)) };
}

fn set_text(hwnd: HWND, text: &str) {
    let units = wide(text);
    let mut existing = vec![0u16; units.len()];
    let len = unsafe { GetWindowTextW(hwnd, existing.as_mut_ptr(), existing.len() as i32) };
    if len as usize + 1 != units.len()
        || existing != units
        || unsafe { GetWindowTextLengthW(hwnd) } != len
    {
        unsafe { SetWindowTextW(hwnd, units.as_ptr()) };
    }
}

fn pretty_shortcut(shortcut: &str) -> String {
    shortcut
        .split('+')
        .map(|part| match part {
            "ctrl" => "Ctrl".into(),
            "alt" => "Alt".into(),
            "shift" => "Shift".into(),
            "win" => "Win".into(),
            key => key.to_uppercase(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn dip(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48) / 96
}
