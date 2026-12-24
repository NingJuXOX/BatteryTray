//! Low-level Win32 notification-area primitives: cross-process wakeup messages,
//! on-demand popup menu, direct RGBA-to-`HICON` conversion, `Shell_NotifyIconW`
//! slot management, and taskbar theme lookup.

use crate::config::INTERVAL_CHOICES;
use crate::error::{BatteryTrayError, Result};
use crate::icon::{device_icon_rgba, TrayStyle};
use crate::platform::system::AutostartState;
use crate::profiles::DeviceProfile;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPV5HEADER, BI_BITFIELDS, DIB_RGB_COLORS, HDC, HGDIOBJ,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, PostMessageW, SetForegroundWindow,
    TrackPopupMenu, HICON, HMENU, ICONINFO, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

pub(super) const TRAY_WINDOW_CLASS: &str = "BatteryTrayHost";
pub(super) const TRAY_WINDOW: &str = "BatteryTray · 托盘主窗口";
pub(super) const WM_DEVICE_ORDER: u32 = WM_APP + 0x52;
pub(super) const WM_TRAY_STYLE: u32 = WM_DEVICE_ORDER + 1;
pub(super) const WM_REFRESH: u32 = WM_TRAY_STYLE + 1;
pub(super) const WM_CONFIG_CHANGED: u32 = WM_REFRESH + 1;
pub(super) const WM_WORKER_DONE: u32 = WM_CONFIG_CHANGED + 1;
pub(super) const WM_TRAY_ICON: u32 = WM_WORKER_DONE + 1;

pub(super) const TIMER_REFRESH: usize = 1;
pub(super) const TIMER_CONFIG: usize = 2;
pub(super) const TIMER_DEBOUNCE: usize = 3;

const MENU_OPEN: u32 = 1001;
const MENU_REFRESH: u32 = 1002;
const MENU_AUTOSTART: u32 = 1003;
const MENU_EXIT: u32 = 1004;
const MENU_INTERVAL_BASE: u32 = 2000;

pub(super) const WM_DEVICECHANGE: u32 = 0x0219;
pub(super) const DBT_DEVNODES_CHANGED: u32 = 0x0007;
pub(super) const DBT_DEVICEARRIVAL: u32 = 0x8000;
pub(super) const DBT_DEVICEREMOVECOMPLETE: u32 = 0x8004;
pub(super) const WM_POWERBROADCAST: u32 = 0x0218;
pub(super) const PBT_APMRESUMESUSPEND: u32 = 0x0007;
pub(super) const PBT_APMRESUMEAUTOMATIC: u32 = 0x0012;

/// Wake the tray after the atomic save. The configuration timer remains a fallback.
#[cfg(not(test))]
pub(crate) fn notify_order_changed() {
    post_tray_message(WM_DEVICE_ORDER);
}

#[cfg(not(test))]
pub(crate) fn notify_style_changed() {
    post_tray_message(WM_TRAY_STYLE);
}

#[cfg(not(test))]
pub(crate) fn notify_refresh() {
    post_tray_message(WM_REFRESH);
}

#[cfg(not(test))]
pub(crate) fn notify_config_changed() {
    post_tray_message(WM_CONFIG_CHANGED);
}

#[cfg(not(test))]
fn post_tray_message(message: u32) {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    let title = crate::platform::wide(TRAY_WINDOW);
    // SAFETY: the title is NUL-terminated and the posted message contains no pointers.
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
            let _posted = PostMessageW(hwnd, message, WPARAM(0), LPARAM(0));
        }
    }
}

pub(super) fn post_hwnd_message(raw_hwnd: isize, message: u32) {
    if raw_hwnd == 0 {
        return;
    }
    let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
    // SAFETY: `message` carries no pointers; if the window is already gone
    // PostMessageW simply returns an error which we ignore.
    unsafe {
        let _posted = PostMessageW(hwnd, message, WPARAM(0), LPARAM(0));
    }
}

pub(super) enum MenuCommand {
    Open,
    Refresh,
    Autostart,
    Interval(u32),
    Exit,
}

pub(super) fn show_context_menu(hwnd: HWND, autostart: AutostartState, interval: u32) -> Option<MenuCommand> {
    // SAFETY: creates, populates, displays and always destroys the temporary
    // popup menu and its submenu on the UI thread.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let submenu = match CreatePopupMenu() {
            Ok(submenu) => submenu,
            Err(_) => {
                let _destroyed = DestroyMenu(menu);
                return None;
            }
        };
        let mut submenu_attached = false;
        let append_item = |target: HMENU, flags, id: usize, text: &str| {
            let wide = crate::platform::wide(text);
            let _ok = AppendMenuW(target, flags, id, PCWSTR(wide.as_ptr()));
        };

        append_item(menu, MF_STRING, MENU_OPEN as usize, "打开面板");
        let _sep = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, MF_STRING, MENU_REFRESH as usize, "立即刷新");
        let auto_flags = if autostart == AutostartState::Enabled {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        append_item(menu, auto_flags, MENU_AUTOSTART as usize, "开机自启");

        for (index, (seconds, label)) in INTERVAL_CHOICES.iter().enumerate() {
            let flags = if *seconds == interval {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            append_item(submenu, flags, (MENU_INTERVAL_BASE + index as u32) as usize, label);
        }
        let submenu_label = crate::platform::wide("刷新间隔");
        if AppendMenuW(menu, MF_POPUP, submenu.0 as usize, PCWSTR(submenu_label.as_ptr())).is_ok() {
            submenu_attached = true;
        }
        let _sep = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, MF_STRING, MENU_EXIT as usize, "退出");

        let mut pt = POINT::default();
        let _got = GetCursorPos(&mut pt);
        let _fg = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        // Required per MSDN so the popup menu dismisses cleanly on subsequent clicks.
        let _null = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        if !submenu_attached {
            let _destroyed = DestroyMenu(submenu);
        }
        let _destroyed = DestroyMenu(menu);

        let id = chosen.0 as u32;
        match id {
            MENU_OPEN => Some(MenuCommand::Open),
            MENU_REFRESH => Some(MenuCommand::Refresh),
            MENU_AUTOSTART => Some(MenuCommand::Autostart),
            MENU_EXIT => Some(MenuCommand::Exit),
            n if n >= MENU_INTERVAL_BASE => {
                let index = (n - MENU_INTERVAL_BASE) as usize;
                INTERVAL_CHOICES
                    .get(index)
                    .map(|(seconds, _)| MenuCommand::Interval(*seconds))
            }
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(super) struct OwnedIcon(HICON);

impl OwnedIcon {
    #[cfg(test)]
    pub(super) fn raw(&self) -> HICON {
        self.0
    }

    fn handle(&self) -> HICON {
        self.0
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            // SAFETY: this wrapper exclusively owns the HICON created by `CreateIconIndirect`.
            let _destroyed = unsafe { DestroyIcon(self.0) };
        }
    }
}

pub(super) fn make_icon(image: &image::RgbaImage) -> Result<OwnedIcon> {
    let width = i32::try_from(image.width()).map_err(|_| BatteryTrayError::Invalid("图标宽度超出范围".to_owned()))?;
    let height = i32::try_from(image.height()).map_err(|_| BatteryTrayError::Invalid("图标高度超出范围".to_owned()))?;
    if width <= 0 || height <= 0 {
        return Err(BatteryTrayError::Invalid("图标尺寸无效".to_owned()));
    }
    let header = BITMAPV5HEADER {
        bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: width,
        // Negative height creates a top-down DIB matching `RgbaImage` row order.
        bV5Height: -height,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `header` is a valid initialized BITMAPV5HEADER whose layout
    // begins with `BITMAPINFOHEADER`; `bits` receives the DIB pixel pointer.
    let color = unsafe {
        CreateDIBSection(
            HDC::default(),
            (&header as *const BITMAPV5HEADER).cast::<BITMAPINFO>(),
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
    }
    .map_err(|error| BatteryTrayError::Gui(format!("创建图标位图失败：{error}")))?;
    if color.0.is_null() || bits.is_null() {
        if !color.0.is_null() {
            // SAFETY: frees the incomplete bitmap created above.
            let _deleted = unsafe { DeleteObject(HGDIOBJ(color.0)) };
        }
        return Err(BatteryTrayError::Gui("CreateDIBSection 返回空指针".to_owned()));
    }
    let src = image.as_raw();
    let len = src.len();
    // SAFETY: `CreateDIBSection` allocated `width * height * 4 == len` writable bytes.
    let dst = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), len) };
    for (source, target) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        // RGBA -> BGRA
        target[0] = source[2];
        target[1] = source[1];
        target[2] = source[0];
        target[3] = source[3];
    }
    // SAFETY: creates a 1-bpp monochrome AND mask bitmap of matching dimensions.
    let mask = unsafe { CreateBitmap(width, height, 1, 1, None) };
    if mask.0.is_null() {
        // SAFETY: releases the color bitmap before returning the error.
        let _deleted = unsafe { DeleteObject(HGDIOBJ(color.0)) };
        return Err(BatteryTrayError::Gui("创建图标掩码失败".to_owned()));
    }
    let info = ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    // SAFETY: `CreateIconIndirect` copies both bitmaps into the returned HICON,
    // so both temporary bitmaps are deleted immediately afterwards.
    let created = unsafe { CreateIconIndirect(&info) };
    // SAFETY: releases the temporary bitmaps created above exactly once.
    unsafe {
        let _deleted_color = DeleteObject(HGDIOBJ(color.0));
        let _deleted_mask = DeleteObject(HGDIOBJ(mask.0));
    }
    let hicon = created.map_err(|error| BatteryTrayError::Gui(format!("创建托盘图标失败：{error}")))?;
    if hicon.0.is_null() {
        return Err(BatteryTrayError::Gui("CreateIconIndirect 返回空句柄".to_owned()));
    }
    Ok(OwnedIcon(hicon))
}

fn copy_utf16<const N: usize>(dst: &mut [u16; N], text: &str) {
    let mut index = 0;
    for unit in text.encode_utf16() {
        if index + 1 >= N {
            break;
        }
        dst[index] = unit;
        index += 1;
    }
    dst[index] = 0;
}

pub(super) enum BalloonIcon {
    Info,
    Warning,
}

pub(super) struct TraySlot {
    id: u32,
    icon: OwnedIcon,
    tip: String,
    pub(super) profile: Option<DeviceProfile>,
    pub(super) shown: bool,
    // assign_slots invalidates this whenever the profile (including icon paths) changes.
    pub(super) last_visual: Option<(Option<u8>, bool, bool, u32, TrayStyle)>,
    pub(super) last_tip: Option<String>,
}

impl TraySlot {
    pub(super) fn create(index: usize) -> Result<Self> {
        let image = device_icon_rgba("device", None, 32, false, taskbar_is_light());
        let icon = make_icon(&image)?;
        Ok(Self {
            id: 1 + index as u32,
            icon,
            tip: "电量托盘".to_owned(),
            profile: None,
            shown: false,
            last_visual: None,
            last_tip: None,
        })
    }

    fn base_data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: self.id, ..Default::default() }
    }

    pub(super) fn show(&mut self, hwnd: HWND) {
        let mut data = self.base_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY_ICON;
        data.hIcon = self.icon.handle();
        copy_utf16(&mut data.szTip, &self.tip);
        // SAFETY: `data` is initialized with valid `cbSize`, `hwnd` and live `hIcon`.
        let _ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        self.shown = true;
    }

    pub(super) fn readd(&self, hwnd: HWND) {
        if !self.shown {
            return;
        }
        let mut data = self.base_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY_ICON;
        data.hIcon = self.icon.handle();
        copy_utf16(&mut data.szTip, &self.tip);
        // SAFETY: re-registers the still-live icon after Explorer restarts.
        let _ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    }

    pub(super) fn set_icon(&mut self, hwnd: HWND, icon: OwnedIcon) {
        let old = std::mem::replace(&mut self.icon, icon);
        if self.shown {
            let mut data = self.base_data(hwnd);
            data.uFlags = NIF_ICON;
            data.hIcon = self.icon.handle();
            // SAFETY: `self.icon` is live; `old` stays alive until after the shell swaps it.
            let _ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
        drop(old);
    }

    pub(super) fn set_tip(&mut self, hwnd: HWND, tip: String) {
        self.tip = tip;
        if self.shown {
            let mut data = self.base_data(hwnd);
            data.uFlags = NIF_TIP;
            copy_utf16(&mut data.szTip, &self.tip);
            // SAFETY: `data` carries a NUL-terminated tooltip string.
            let _ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
    }

    pub(super) fn show_balloon(&self, hwnd: HWND, message: &str, title: &str, kind: BalloonIcon) {
        let mut data = self.base_data(hwnd);
        data.uFlags = NIF_INFO;
        copy_utf16(&mut data.szInfo, message);
        copy_utf16(&mut data.szInfoTitle, title);
        data.dwInfoFlags = match kind {
            BalloonIcon::Info => NIIF_INFO,
            BalloonIcon::Warning => NIIF_WARNING,
        };
        // SAFETY: `data` carries NUL-terminated info and title strings.
        let _ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    pub(super) fn key(&self) -> Option<&str> {
        self.profile.as_ref().map(|profile| profile.key.as_str())
    }

    pub(super) fn hide(&mut self, hwnd: HWND) {
        if self.shown {
            let data = self.base_data(hwnd);
            // SAFETY: removes this slot's icon by `(hwnd, id)`.
            let _ok = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            self.shown = false;
        }
        self.profile = None;
        self.last_visual = None;
        self.last_tip = None;
    }
}

pub(super) fn taskbar_is_light() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let subkey = crate::platform::wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value_name = crate::platform::wide("SystemUsesLightTheme");
    let mut value = 0_u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `subkey` and `value_name` are NUL-terminated UTF-16 buffers that
    // live for the call, and `value` holds `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && value != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_icon_builds_native_hicon_from_rgba() {
        let image = device_icon_rgba("mouse", Some(75), 32, false, false);
        let icon = make_icon(&image);
        assert!(icon.is_ok(), "make_icon failed: {icon:?}");
        if let Ok(icon) = icon {
            assert!(!icon.raw().0.is_null());
        }
    }
}
