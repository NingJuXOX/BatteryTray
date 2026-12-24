//! Resident tray process.
//!
//! `run` starts the native Win32 notification-area loop on a single hidden
//! window. `TrayState` owns icon slots (`Shell_NotifyIconW`), debounces refresh
//! requests, collects results from read workers, publishes snapshots, syncs
//! configuration changes, and raises low-battery, connect and removal
//! notifications. Context menus are built on demand and icons are converted
//! straight from RGBA to `HICON`.

use crate::battery::{BatteryReader, HidInterface, SharedReadingCache};
use crate::config::{ConfigStore, INTERVAL_CHOICES};
use crate::error::{BatteryTrayError, Result};
use crate::icon::{device_icon_rgba, tray_icon_rgba, TrayStyle};
use crate::platform::hid::WindowsHidBackend;
use crate::platform::sync::{NamedMutex, TRAY_MUTEX_NAME};
use crate::platform::system::{self, AutostartState};
use crate::policy::FailurePolicy;
use crate::profiles::{custom_profile, enabled_profiles, tray_profiles, DeviceProfile, MAX_PROFILES};
use crate::protocol::{Reading, ReadingStatus};
use crate::refresh::{compose_tooltip, low_battery_action, LowBattery};
use crate::snapshot;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPV5HEADER, BI_BITFIELDS, DIB_RGB_COLORS, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, UnregisterClassW,
    GWLP_USERDATA, HICON, HMENU, ICONINFO, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP,
    WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_POPUP,
};

/// Key of the placeholder icon shown while the device list is empty.
const EMPTY_SLOT_KEY: &str = "__no_devices__";
const TRAY_WINDOW_CLASS: &str = "BatteryTrayHost";
const TRAY_WINDOW: &str = "BatteryTray · 托盘主窗口";
const WM_DEVICE_ORDER: u32 = WM_APP + 0x52;
const WM_TRAY_STYLE: u32 = WM_DEVICE_ORDER + 1;
const WM_REFRESH: u32 = WM_TRAY_STYLE + 1;
const WM_CONFIG_CHANGED: u32 = WM_REFRESH + 1;
const WM_WORKER_DONE: u32 = WM_CONFIG_CHANGED + 1;
const WM_TRAY_ICON: u32 = WM_WORKER_DONE + 1;

const TIMER_REFRESH: usize = 1;
const TIMER_CONFIG: usize = 2;
const TIMER_DEBOUNCE: usize = 3;

const MENU_OPEN: u32 = 1001;
const MENU_REFRESH: u32 = 1002;
const MENU_AUTOSTART: u32 = 1003;
const MENU_EXIT: u32 = 1004;
const MENU_INTERVAL_BASE: u32 = 2000;

const WM_DEVICECHANGE: u32 = 0x0219;
const DBT_DEVNODES_CHANGED: u32 = 0x0007;
const DBT_DEVICEARRIVAL: u32 = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: u32 = 0x8004;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMRESUMESUSPEND: u32 = 0x0007;
const PBT_APMRESUMEAUTOMATIC: u32 = 0x0012;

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

fn post_hwnd_message(raw_hwnd: isize, message: u32) {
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

/// How many consecutive enumerations a receiver may be missing before its
/// tray icon is removed. `WM_DEVICECHANGE` fires for unrelated hardware, and a
/// re-enumeration can briefly look empty, so one miss is not proof.
const ABSENT_ROUNDS_BEFORE_HIDE: u8 = 2;

/// A non-queryable placeholder: it owns the tray menu but is never read as HID.
fn empty_slot_profile() -> DeviceProfile {
    let mut profile = custom_profile(EMPTY_SLOT_KEY, "尚未添加设备", 1);
    profile.enabled = false;
    profile
}

/// Resolves tray icon targets. An empty device list still needs one icon so
/// the user can open the panel and add the first device.
fn desired_slots(visible: Vec<DeviceProfile>) -> Vec<DeviceProfile> {
    if visible.is_empty() {
        vec![empty_slot_profile()]
    } else {
        visible
    }
}

/// Preserve presence and notification state when only the display order changes.
fn order_visible(visible: &mut [DeviceProfile], profiles: &[DeviceProfile]) -> bool {
    let rank = |p: &DeviceProfile| profiles.iter().position(|item| item.key == p.key).unwrap_or(usize::MAX);
    if visible.is_sorted_by_key(rank) {
        return false;
    }
    visible.sort_by_key(rank);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_device_list_keeps_one_placeholder_icon() {
        let slots = desired_slots(Vec::new());
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].key, EMPTY_SLOT_KEY);
        assert!(!slots[0].enabled, "placeholder must never be queried");

        let real = vec![custom_profile("my_mouse", "我的鼠标", 1)];
        let slots = desired_slots(real);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].key, "my_mouse");
    }

    #[test]
    fn reordering_keeps_only_existing_visible_devices() {
        let mut profiles = crate::profiles::sample_profiles();
        let mut visible = profiles.clone();
        profiles.reverse();
        profiles.insert(1, custom_profile("absent", "Absent", 3));
        assert!(order_visible(&mut visible, &profiles));
        assert_eq!(visible, [profiles[0].clone(), profiles[2].clone()]);
        assert!(!order_visible(&mut visible, &profiles));
    }

    #[test]
    fn make_icon_builds_native_hicon_from_rgba() {
        let image = device_icon_rgba("mouse", Some(75), 32, false, false);
        let icon = make_icon(&image);
        assert!(icon.is_ok(), "make_icon failed: {icon:?}");
        if let Ok(icon) = icon {
            assert!(!icon.raw().0.is_null());
        }
    }

    fn interface(path: &str) -> HidInterface {
        HidInterface {
            path: path.to_owned(),
            vendor_id: 0x374A,
            product_id: 0xA322,
            product: "接收器".to_owned(),
            manufacturer: String::new(),
            serial: String::new(),
            usage_page: 0xFFFF,
            usage: 0x0002,
            input_len: 0,
            output_len: 0,
            feature_len: 65,
            interface_number: 2,
        }
    }

    /// An interface from a different device, used to model "the receiver is
    /// gone but other HID hardware is still plugged in".
    fn foreign_interface() -> HidInterface {
        let mut item = interface(r"\\?\hid#vid_1ca6&pid_300a&mi_01#8&1f2e3d4c&0&0000");
        item.vendor_id = 0x1CA6;
        item.product_id = 0x300A;
        item
    }

    fn receiver_device() -> DeviceProfile {
        let mut profile = custom_profile("mouse", "鼠标", 1);
        profile.match_.vid = 0x374A;
        profile.match_.pid = 0xA322;
        profile.match_.usage_page = Some(0xFFFF);
        profile.match_.usage = Some(0x0002);
        profile
    }

    #[test]
    fn unplugged_receiver_loses_its_slot_after_two_misses() {
        let usb = interface(r"\\?\hid#vid_374a&pid_a322&mi_02#9&aa0cfae&0&0000");
        let mut rounds = HashMap::new();

        let kept = keep_present_receivers(vec![receiver_device()], std::slice::from_ref(&usb), &mut rounds);
        assert_eq!(kept.len(), 1);

        // One miss is not proof: a re-enumeration can briefly look empty.
        let kept = keep_present_receivers(vec![receiver_device()], &[], &mut rounds);
        assert_eq!(kept.len(), 1, "an empty enumeration must not hide anything");

        let other = foreign_interface();
        let kept = keep_present_receivers(vec![receiver_device()], std::slice::from_ref(&other), &mut rounds);
        assert_eq!(kept.len(), 1, "the first miss is tolerated");
        let kept = keep_present_receivers(vec![receiver_device()], std::slice::from_ref(&other), &mut rounds);
        assert!(kept.is_empty(), "the second miss removes the icon");
    }

    /// The bug that made a headphone icon survive while its receiver was out:
    /// a device that was never seen at all used to be kept forever.
    #[test]
    fn receiver_missing_at_startup_is_hidden_too() {
        let other = foreign_interface();
        let mut rounds = HashMap::new();
        let kept = keep_present_receivers(vec![receiver_device()], std::slice::from_ref(&other), &mut rounds);
        assert_eq!(kept.len(), 1, "the first miss is tolerated");
        let kept = keep_present_receivers(vec![receiver_device()], std::slice::from_ref(&other), &mut rounds);
        assert!(kept.is_empty(), "a never-seen device is hidden as well");
    }

    #[test]
    fn remembered_receiver_forgets_removed_devices() {
        let other = foreign_interface();
        let mut rounds = HashMap::new();
        let kept = keep_present_receivers(vec![receiver_device()], std::slice::from_ref(&other), &mut rounds);
        assert_eq!(kept.len(), 1);
        assert!(rounds.contains_key("mouse"));

        // The user deletes the device: its absence count goes away with it.
        let kept = keep_present_receivers(Vec::new(), std::slice::from_ref(&other), &mut rounds);
        assert!(kept.is_empty());
        assert!(rounds.is_empty());
    }

    #[test]
    fn pending_disconnects_are_consumed_once() {
        let mut pending = vec!["mouse".to_owned()];
        assert!(take_pending(&mut pending, "mouse"));
        assert!(!take_pending(&mut pending, "mouse"));
        assert!(pending.is_empty());
    }

    #[test]
    fn disconnect_balloon_prefers_a_surviving_icon() {
        // Two visible icons: the removed slot hands the balloon to the other.
        assert_eq!(notice_plan(0, &[true, true]), (1, false));
        // A surviving icon elsewhere carries the balloon, no defer needed.
        assert_eq!(notice_plan(1, &[true, false]), (0, false));
        // Single icon: the balloon rides on the removed icon and the hide waits.
        assert_eq!(notice_plan(0, &[true]), (0, true));
        // Nothing visible: still deferred so nothing races the delete.
        assert_eq!(notice_plan(0, &[false]), (0, true));
    }
}

/// Drops the devices whose 2.4G receiver is no longer plugged in.
///
/// A receiver is a separate USB device, so `enumerate_hid` stops listing it once
/// it is unplugged and the profile matches nothing any more; its tray icon would
/// then only ever show "--". An empty interface list is left alone on purpose:
/// that means enumeration failed, not that every receiver was removed.
/// A device that has never been seen at all is treated like an unplugged
/// receiver — otherwise a receiver that was already missing when the tray
/// started would keep an icon forever.
///
/// `absent_rounds` counts how many enumerations in a row missed each device, so
/// a single blip does not make the icon flicker.
pub(crate) fn keep_present_receivers(
    mut visible: Vec<DeviceProfile>,
    interfaces: &[HidInterface],
    absent_rounds: &mut HashMap<String, u8>,
) -> Vec<DeviceProfile> {
    if interfaces.is_empty() {
        absent_rounds.clear();
        return visible;
    }
    absent_rounds.retain(|key, _| visible.iter().any(|p| &p.key == key));
    visible.retain(|profile| {
        if crate::battery::has_matching_interface(profile, interfaces) {
            absent_rounds.remove(&profile.key);
            return true;
        }
        let rounds = absent_rounds.entry(profile.key.clone()).or_default();
        *rounds = rounds.saturating_add(1);
        if *rounds == ABSENT_ROUNDS_BEFORE_HIDE {
            crate::diag!("设备 {} 缺席 {} 轮，移出托盘", profile.key, *rounds);
        }
        *rounds < ABSENT_ROUNDS_BEFORE_HIDE
    });
    visible
}

/// Consumes a pending disconnect key, returning whether it was recorded.
fn take_pending(pending: &mut Vec<String>, key: &str) -> bool {
    match pending.iter().position(|item| item == key) {
        Some(index) => {
            pending.remove(index);
            true
        }
        None => false,
    }
}

/// Picks the icon that carries a disconnect balloon and whether the
/// removed slot's hide must wait. With several visible icons the balloon
/// rides on a surviving one; with a single icon it rides on the removed
/// one and the hide is deferred so the balloon is not torn down with it.
fn notice_plan(removed: usize, shown: &[bool]) -> (usize, bool) {
    match shown.iter().enumerate().find(|(index, flag)| **flag && *index != removed) {
        Some((index, _)) => (index, false),
        None => (removed, true),
    }
}

/// Starts the native notification-area process.
pub fn run() -> Result<()> {
    let instance =
        NamedMutex::create(TRAY_MUTEX_NAME).map_err(|error| BatteryTrayError::Shell(format!("创建托盘单实例锁失败：{error}")))?;
    if instance.is_none() {
        launch("--panel");
        return Ok(());
    }
    let store = ConfigStore::from_env();
    // Keep tray and windows on the same DPI awareness path.
    crate::platform::gui::enable_dpi_awareness();

    // SAFETY: `GetModuleHandleW(None)` returns this process's module handle.
    let module =
        unsafe { GetModuleHandleW(None) }.map_err(|error| BatteryTrayError::Gui(format!("获取模块句柄失败：{error}")))?;
    let hinstance = HINSTANCE(module.0);
    let class_name = crate::platform::wide(TRAY_WINDOW_CLASS);
    let title = crate::platform::wide(TRAY_WINDOW);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `class_name` is NUL-terminated and outlives `RegisterClassW`.
    if unsafe { RegisterClassW(&wc) } == 0 {
        return Err(BatteryTrayError::Gui(format!("注册托盘窗口类失败：{}", std::io::Error::last_os_error())));
    }
    // Create a hidden top-level popup window (not HWND_MESSAGE) so FindWindowW,
    // WM_DEVICECHANGE, WM_POWERBROADCAST and TaskbarCreated are all delivered.
    // SAFETY: class was registered above, buffers are NUL-terminated, and no
    // parent window or extra creation data is passed.
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            -32000,
            -32000,
            1,
            1,
            None,
            None,
            hinstance,
            None,
        )
    } {
        Ok(hwnd) => hwnd,
        Err(error) => {
            // SAFETY: balances the RegisterClassW call above.
            let _unreg = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), hinstance) };
            return Err(BatteryTrayError::Gui(format!("创建托盘主窗口失败：{error}")));
        }
    };

    let taskbar_msg_name = crate::platform::wide("TaskbarCreated");
    // SAFETY: NUL-terminated static message name.
    let taskbar_created = unsafe { RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())) };

    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let busy = Arc::new(AtomicBool::new(false));
    let interfaces = Arc::new(Mutex::new(Arc::<[HidInterface]>::default()));
    let dirty = Arc::new(AtomicBool::new(true));

    let state = Box::new(RefCell::new(TrayState {
        style: crate::platform::gui::tray_style(store.directory()),
        store,
        hwnd,
        taskbar_created,
        slots: Vec::new(),
        policy: FailurePolicy::default(),
        readings: HashMap::new(),
        alerted: HashSet::new(),
        interval: 60,
        autostart: system::autostart_state(),
        queue,
        busy,
        interfaces,
        interfaces_dirty: dirty,
        absent_rounds: HashMap::new(),
        episodes: crate::refresh::PresenceEpisodes::default(),
        hide_queue: Vec::new(),
        pending_disconnects: Vec::new(),
        pending_connects: Vec::new(),
        notify_enabled: true,
        notify_devices: HashMap::new(),
        reading_cache: SharedReadingCache::default(),
        queued_manual: false,
        config_signature: Vec::new(),
        enabled_cache: Vec::new(),
        exit_requested: false,
        sequence: 0,
        last_request: None,
    }));

    // SAFETY: `state` stays pinned on the heap inside `Box` for the entire
    // message loop and is cleared from `GWLP_USERDATA` before `state` drops.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*state as *const RefCell<TrayState>) as isize);
    }

    {
        let mut state_ref = state.borrow_mut();
        state_ref.interval = state_ref.load_interval();
        state_ref.apply_interval();
        // SAFETY: `hwnd` is a live window owned by this thread.
        let _config_timer = unsafe { SetTimer(hwnd, TIMER_CONFIG, 3000, None) };
        state_ref.sync_configuration();
        state_ref.request_refresh(true);
    }

    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid local buffer; passing None receives messages
        // for all windows on this thread.
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        // SAFETY: forwards the retrieved message to the window procedure.
        unsafe {
            let _translated = TranslateMessage(&msg);
            let _dispatched = DispatchMessageW(&msg);
        }
    }

    state.borrow_mut().cleanup();
    // SAFETY: clears our raw pointer before destroying the window and dropping
    // `state`, then unregisters the class.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _destroyed = DestroyWindow(hwnd);
        let _unreg = UnregisterClassW(PCWSTR(class_name.as_ptr()), hinstance);
    }
    drop(state);
    drop(instance);
    Ok(())
}

/// Window procedure for the single hidden tray host window.
///
/// # Safety
/// Called exclusively by Windows during message dispatch on the tray thread.
unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;

    match msg {
        WM_CLOSE => {
            // SAFETY: destroys this live window owned by the calling thread.
            unsafe {
                let _destroyed = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            // SAFETY: signals the thread's message loop to exit cleanly.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }

    // SAFETY: `GWLP_USERDATA` either holds 0 or the live `Box<RefCell<TrayState>>`
    // address stored by `run` for the duration of the message loop.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<TrayState>;
    if ptr.is_null() {
        // SAFETY: forwards unhandled messages to the default window procedure.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: `ptr` is non-null and remains alive on this thread while the
    // message loop runs.
    let cell = unsafe { &*ptr };

    if msg == WM_TRAY_ICON {
        let event = (lparam.0 & 0xFFFF) as u32;
        if event == WM_LBUTTONUP || event == NIN_BALLOONUSERCLICK {
            launch("--panel");
            return LRESULT(0);
        }
        if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
            // Never hold the RefCell borrow across TrackPopupMenu: it runs a
            // nested message loop that may deliver timers or worker notices.
            let interval = cell.try_borrow().map(|state| state.interval).unwrap_or(60);
            let autostart = system::autostart_state();
            if let Some(command) = show_context_menu(hwnd, autostart, interval) {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.autostart = autostart;
                    state.handle_menu_command(command);
                }
            }
            return LRESULT(0);
        }
        return LRESULT(0);
    }

    let Ok(mut state) = cell.try_borrow_mut() else {
        // SAFETY: if re-entered while borrowed, fall back to default handling.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    if state.taskbar_created != 0 && msg == state.taskbar_created {
        state.readd_all_slots();
        return LRESULT(0);
    }

    match msg {
        WM_WORKER_DONE => {
            state.drain_results();
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_REFRESH => state.request_refresh(false),
                TIMER_CONFIG => {
                    let mut refresh = state.sync_configuration();
                    if let Some(token) = snapshot::take_request(state.store.directory()) {
                        if state.last_request != Some(token) {
                            state.last_request = Some(token);
                            refresh = true;
                        }
                    }
                    if refresh {
                        state.request_refresh(true);
                    }
                }
                TIMER_DEBOUNCE => {
                    // SAFETY: stops the one-shot debounce timer on this window.
                    let _killed = unsafe { KillTimer(hwnd, TIMER_DEBOUNCE) };
                    state.request_refresh(false);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_STYLE => {
            state.style = crate::platform::gui::tray_style(state.store.directory());
            state.refresh_all_visuals();
            LRESULT(0)
        }
        WM_REFRESH => {
            if let Some(token) = snapshot::take_request(state.store.directory()) {
                state.last_request = Some(token);
            }
            state.request_refresh(true);
            LRESULT(0)
        }
        WM_CONFIG_CHANGED => {
            crate::config::forget_config(&state.store.path());
            if state.sync_configuration() {
                state.request_refresh(true);
            }
            LRESULT(0)
        }
        WM_DEVICE_ORDER => {
            crate::config::forget_config(&state.store.path());
            let config = state.store.snapshot();
            state.sync_order(config.profiles());
            LRESULT(0)
        }
        WM_DEVICECHANGE if matches!(wparam.0 as u32, DBT_DEVNODES_CHANGED | DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE) => {
            state.policy.reset();
            state.interfaces_dirty.store(true, Ordering::Release);
            state.debounce_refresh(600);
            LRESULT(0)
        }
        WM_POWERBROADCAST if matches!(wparam.0 as u32, PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC) => {
            state.interfaces_dirty.store(true, Ordering::Release);
            state.debounce_refresh(1200);
            LRESULT(0)
        }
        // SAFETY: forwards all other messages to the default window procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

enum MenuCommand {
    Open,
    Refresh,
    Autostart,
    Interval(u32),
    Exit,
}

fn show_context_menu(hwnd: HWND, autostart: AutostartState, interval: u32) -> Option<MenuCommand> {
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

fn launch(argument: &str) {
    match std::env::current_exe() {
        Ok(executable) => {
            if let Err(error) = Command::new(executable).arg(argument).spawn() {
                crate::diag_err!("启动 {argument} 失败：{error}");
            }
        }
        Err(error) => crate::diag_err!("获取程序路径失败：{error}"),
    }
}

#[derive(Debug)]
struct OwnedIcon(HICON);

impl OwnedIcon {
    fn raw(&self) -> HICON {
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

fn make_icon(image: &image::RgbaImage) -> Result<OwnedIcon> {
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

enum BalloonIcon {
    Info,
    Warning,
}

struct TraySlot {
    id: u32,
    icon: OwnedIcon,
    tip: String,
    profile: Option<DeviceProfile>,
    shown: bool,
    // assign_slots invalidates this whenever the profile (including icon paths) changes.
    last_visual: Option<(Option<u8>, bool, bool, u32, TrayStyle)>,
    last_tip: Option<String>,
}

impl TraySlot {
    fn create(index: usize) -> Result<Self> {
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

    fn show(&mut self, hwnd: HWND) {
        let mut data = self.base_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY_ICON;
        data.hIcon = self.icon.raw();
        copy_utf16(&mut data.szTip, &self.tip);
        // SAFETY: `data` is initialized with valid `cbSize`, `hwnd` and live `hIcon`.
        let _ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        self.shown = true;
    }

    fn readd(&self, hwnd: HWND) {
        if !self.shown {
            return;
        }
        let mut data = self.base_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY_ICON;
        data.hIcon = self.icon.raw();
        copy_utf16(&mut data.szTip, &self.tip);
        // SAFETY: re-registers the still-live icon after Explorer restarts.
        let _ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    }

    fn set_icon(&mut self, hwnd: HWND, icon: OwnedIcon) {
        let old = std::mem::replace(&mut self.icon, icon);
        if self.shown {
            let mut data = self.base_data(hwnd);
            data.uFlags = NIF_ICON;
            data.hIcon = self.icon.raw();
            // SAFETY: `self.icon` is live; `old` stays alive until after the shell swaps it.
            let _ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
        drop(old);
    }

    fn set_tip(&mut self, hwnd: HWND, tip: String) {
        self.tip = tip;
        if self.shown {
            let mut data = self.base_data(hwnd);
            data.uFlags = NIF_TIP;
            copy_utf16(&mut data.szTip, &self.tip);
            // SAFETY: `data` carries a NUL-terminated tooltip string.
            let _ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
    }

    fn show_balloon(&self, hwnd: HWND, message: &str, title: &str, kind: BalloonIcon) {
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

    fn key(&self) -> Option<&str> {
        self.profile.as_ref().map(|profile| profile.key.as_str())
    }

    fn hide(&mut self, hwnd: HWND) {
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

#[derive(Debug, Clone)]
struct WorkerResult {
    readings: Vec<Reading>,
    manual: bool,
}

struct TrayState {
    store: ConfigStore,
    hwnd: HWND,
    taskbar_created: u32,
    style: TrayStyle,
    slots: Vec<TraySlot>,
    policy: FailurePolicy,
    readings: HashMap<String, Reading>,
    /// Devices already notified for the current below-threshold episode.
    alerted: HashSet<String>,
    interval: u32,
    autostart: AutostartState,
    queue: Arc<Mutex<VecDeque<WorkerResult>>>,
    busy: Arc<AtomicBool>,
    interfaces: Arc<Mutex<Arc<[HidInterface]>>>,
    interfaces_dirty: Arc<AtomicBool>,
    absent_rounds: HashMap<String, u8>,
    episodes: crate::refresh::PresenceEpisodes,
    /// Slots waiting to hide after a disconnect balloon: index plus the
    /// number of syncs left before the icon delete may tear the balloon down.
    hide_queue: Vec<(usize, u8)>,
    /// Keys whose episode bookkeeping reported a disconnect since the last
    /// sync; the removal loop consumes them to tell a real unplug from a
    /// config-driven hide.
    pending_disconnects: Vec<String>,
    /// Keys whose episode bookkeeping reported a connect since the last
    /// refresh; drained after the icons are synced so the balloon rides on
    /// the device's own icon.
    pending_connects: Vec<String>,
    notify_enabled: bool,
    notify_devices: HashMap<String, bool>,
    reading_cache: SharedReadingCache,
    queued_manual: bool,
    config_signature: Vec<DeviceProfile>,
    enabled_cache: Vec<DeviceProfile>,
    exit_requested: bool,
    sequence: u64,
    last_request: Option<u128>,
}

impl TrayState {
    fn load_interval(&self) -> u32 {
        crate::config::clamp_interval(self.store.snapshot().values.get("interval"))
    }

    fn apply_interval(&self) {
        // SAFETY: `self.hwnd` is live while `TrayState` drives the message loop.
        let _timer = unsafe { SetTimer(self.hwnd, TIMER_REFRESH, self.interval.saturating_mul(1000), None) };
    }

    fn debounce_refresh(&self, interval_ms: u32) {
        // SAFETY: replaces or creates the debounce timer on `self.hwnd`.
        let _timer = unsafe { SetTimer(self.hwnd, TIMER_DEBOUNCE, interval_ms, None) };
    }

    fn handle_menu_command(&mut self, command: MenuCommand) {
        match command {
            MenuCommand::Open => launch("--panel"),
            MenuCommand::Refresh => self.request_refresh(true),
            MenuCommand::Autostart => self.toggle_autostart(),
            MenuCommand::Interval(seconds) => self.set_interval(seconds),
            MenuCommand::Exit => {
                self.exit_requested = true;
                // SAFETY: asks the message loop on this thread to exit.
                unsafe { PostQuitMessage(0) };
            }
        }
    }

    fn readd_all_slots(&self) {
        for slot in &self.slots {
            slot.readd(self.hwnd);
        }
    }

    fn request_refresh(&mut self, manual: bool) {
        if self.exit_requested {
            return;
        }
        if manual {
            self.policy.reset();
            self.interfaces_dirty.store(true, Ordering::Release);
            if self.busy.load(Ordering::Acquire) {
                self.queued_manual = true;
                return;
            }
        } else if self.busy.load(Ordering::Acquire) {
            return;
        }
        let wanted = enabled_profiles(self.store.snapshot().profiles());
        if wanted.is_empty() {
            self.refresh_all_visuals();
            return;
        }
        self.busy.store(true, Ordering::Release);
        let queue = Arc::clone(&self.queue);
        let busy = Arc::clone(&self.busy);
        let interfaces = Arc::clone(&self.interfaces);
        let dirty = Arc::clone(&self.interfaces_dirty);
        let reading_cache = Arc::clone(&self.reading_cache);
        let raw_hwnd = self.hwnd.0 as isize;
        let store = self.store.clone();
        let started = crate::platform::gui::task::spawn(
            busy,
            move || post_hwnd_message(raw_hwnd, WM_WORKER_DONE),
            move || {
                let cached = interfaces.lock().ok().map(|items| Arc::clone(&items));
                let snapshot = if dirty.swap(false, Ordering::AcqRel) || cached.as_ref().is_none_or(|items| items.is_empty()) {
                    match crate::platform::hid::enumerate_hid() {
                        Ok(found) => {
                            let found: Arc<[HidInterface]> = found.into();
                            if let Ok(mut cache) = interfaces.lock() {
                                *cache = Arc::clone(&found);
                            }
                            Some(found)
                        }
                        Err(error) => {
                            crate::diag_err!("HID 枚举失败：{error}");
                            None
                        }
                    }
                } else {
                    cached
                };
                let mut reader = BatteryReader::with_cache(WindowsHidBackend::new(), store, reading_cache);
                let readings = match &snapshot {
                    Some(found) => reader.read_profiles_with_interfaces(&wanted, found),
                    None => wanted
                        .iter()
                        .map(|profile| {
                            let mut reading = Reading::new(profile, None, ReadingStatus::Error, "HID 接口枚举失败");
                            reading.source = "Windows HID".to_owned();
                            reading
                        })
                        .collect(),
                };
                if let Ok(mut queue) = queue.lock() {
                    queue.push_back(WorkerResult { readings, manual });
                }
            },
        );
        if !started {
            self.queued_manual = false;
            crate::diag_err!("无法启动后台刷新任务");
        }
    }

    fn drain_results(&mut self) {
        let results = self
            .queue
            .lock()
            .map(|mut queue| queue.drain(..).collect::<Vec<_>>())
            .unwrap_or_default();
        for result in results {
            self.apply_result(result);
        }
    }

    fn apply_result(&mut self, result: WorkerResult) {
        let record_failures = !result.manual && !self.queued_manual;
        for reading in &result.readings {
            self.readings.insert(reading.key.clone(), reading.clone());
        }
        if record_failures {
            for reading in &result.readings {
                match reading.status {
                    ReadingStatus::Ok | ReadingStatus::Charging => {
                        self.policy.record(&reading.key, true);
                    }
                    ReadingStatus::Sleeping => {}
                    ReadingStatus::Disabled => {}
                    _ => {
                        if self.policy.record(&reading.key, false) {
                            crate::diag_warn!("设备 {} 连续失败，保持轮询等待恢复", reading.key);
                        }
                    }
                }
            }
        }
        if result
            .readings
            .iter()
            .any(|reading| matches!(reading.status, ReadingStatus::Error | ReadingStatus::NotFound))
        {
            self.interfaces_dirty.store(true, Ordering::Release);
        }
        self.note_transitions(&result.readings);
        self.sync_configuration();
        self.refresh_all_visuals();
        self.show_pending_connects();
        self.note_low_battery(&result.readings);
        self.publish_snapshot();
        if self.queued_manual && !self.busy.load(Ordering::Acquire) {
            self.queued_manual = false;
            self.request_refresh(true);
        }
    }

    /// Publishes the current readings for panels and other windows.
    ///
    /// The list follows configuration order and always has one entry per
    /// enabled device, so a subscriber never has to guess which cards to show.
    fn publish_snapshot(&mut self) {
        let readings = self
            .enabled_cache
            .iter()
            .map(|profile| {
                self.readings
                    .get(&profile.key)
                    .cloned()
                    .unwrap_or_else(|| Reading::new(profile, None, ReadingStatus::Unknown, "等待首次读取"))
            })
            .collect::<Vec<_>>();
        self.sequence = self.sequence.wrapping_add(1);
        let published =
            snapshot::Snapshot { sequence: self.sequence, published_ms: chrono::Local::now().timestamp_millis(), readings };
        if let Err(error) = snapshot::publish(self.store.directory(), &published) {
            crate::diag_err!("发布读数快照失败：{error}");
        }
    }

    /// An order change must not advance receiver misses, expire a disconnect
    /// balloon or start a manual read. Reuse the current visible subset.
    fn sync_order(&mut self, profiles: &[DeviceProfile]) {
        if self
            .enabled_cache
            .iter()
            .eq(profiles.iter().filter(|profile| profile.enabled))
        {
            return;
        }
        self.enabled_cache = enabled_profiles(profiles);
        if order_visible(&mut self.config_signature, profiles) {
            self.assign_slots(self.config_signature.clone());
            self.refresh_all_visuals();
        }
    }

    fn sync_configuration(&mut self) -> bool {
        let snapshot = self.store.snapshot();
        let config = &snapshot.values;
        let interval = crate::config::clamp_interval(config.get("interval"));
        if interval != self.interval {
            self.interval = interval;
            self.apply_interval();
        }
        self.notify_enabled = config.get("notify").and_then(|value| value.as_bool()).unwrap_or(true);
        self.notify_devices = config
            .get("notify_devices")
            .and_then(|value| value.as_object())
            .map(|map| {
                map.iter()
                    .filter_map(|(key, value)| value.as_bool().map(|enabled| (key.clone(), enabled)))
                    .collect()
            })
            .unwrap_or_default();
        // Deferred icon hides: the disconnect balloon needs a moment on a
        // surviving icon before the removed slot's icon is deleted.
        if !self.hide_queue.is_empty() {
            let queue = std::mem::take(&mut self.hide_queue);
            for (index, waits) in queue {
                if waits > 1 {
                    self.hide_queue.push((index, waits - 1));
                    continue;
                }
                if let Some(slot) = self.slots.get_mut(index) {
                    if slot.shown {
                        slot.hide(self.hwnd);
                    }
                }
            }
        }
        let profiles = snapshot.profiles();
        self.sync_order(profiles);
        let interfaces = self.interfaces.lock().map(|items| Arc::clone(&items)).unwrap_or_default();
        let mut visible = keep_present_receivers(tray_profiles(profiles), &interfaces, &mut self.absent_rounds);
        let dropped = profiles
            .iter()
            .filter(|p| {
                self.absent_rounds
                    .get(&p.key)
                    .is_some_and(|&n| n >= ABSENT_ROUNDS_BEFORE_HIDE)
            })
            .map(|p| p.key.clone())
            .collect::<Vec<_>>();
        // A receiver miss that drops the icon also ends the episode, so the
        // removal loop below can raise the disconnect notice for it.
        if !dropped.is_empty() {
            for (key, _) in self.episodes.step(&[], &dropped) {
                if !self.pending_disconnects.contains(&key) {
                    self.pending_disconnects.push(key);
                }
            }
        }
        // The icon episode starts only once a device has yielded a readable
        // battery level; enumeration failure leaves everything untouched.
        if !interfaces.is_empty() {
            visible.retain(|profile| self.episodes.connected.contains(&profile.key));
        }
        // Comparing the structures avoids serializing every profile just to
        // detect a change on the 3-second configuration timer.
        let changed = visible != self.config_signature;
        if changed {
            self.config_signature.clone_from(&visible);
            // New, removed or renamed devices must reach an open panel even
            // when no HID refresh is due.
            self.publish_snapshot();
        }
        // With zero devices we still need one icon: otherwise there is no tray
        // menu to open the panel and add the first device.
        let desired = desired_slots(visible);
        // A quick reconnect can reclaim its icon before the balloon expires.
        self.hide_queue
            .retain(|&(index, _)| !desired.iter().any(|p| self.slots[index].key() == Some(&p.key)));
        let removals: Vec<(usize, String)> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let key = slot.key()?;
                (!self.hide_queue.iter().any(|&(pending, _)| pending == index)
                    && !desired.iter().any(|profile| profile.key == key))
                .then(|| (index, key.to_owned()))
            })
            .collect();
        for (index, key) in &removals {
            if key == EMPTY_SLOT_KEY {
                self.slots[*index].hide(self.hwnd);
            } else {
                self.notify_slot_removal(*index, key);
            }
        }
        self.pending_disconnects
            .retain(|key| removals.iter().any(|(_, removed)| removed == key));
        if !self.ensure_capacity(desired.len() + self.hide_queue.len()) {
            return changed;
        }
        self.assign_slots(desired);
        if changed {
            self.autostart = system::autostart_state();
        }
        changed
    }

    fn assign_slots(&mut self, desired: Vec<DeviceProfile>) {
        // Keep surviving icons (including a disconnect balloon's host) in
        // place. Only fill a vacant slot when another icon is actually needed.
        let shown = self.slots.iter().filter(|slot| slot.shown).count();
        let mut add = (desired.len() + self.hide_queue.len()).saturating_sub(shown);
        let mut desired = desired.into_iter();
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if self.hide_queue.iter().any(|&(pending, _)| pending == index) {
                continue;
            }
            if !slot.shown && add == 0 {
                continue;
            }
            let Some(profile) = desired.next() else { break };
            if slot.profile.as_ref() != Some(&profile) {
                slot.last_visual = None;
                slot.profile = Some(profile);
            }
            if !slot.shown {
                add -= 1;
                slot.show(self.hwnd);
            }
        }
    }

    /// Creates tray icon slots on demand. Each slot is just a lightweight
    /// `uID` + `HICON` registered on the single host window.
    fn ensure_capacity(&mut self, needed: usize) -> bool {
        while self.slots.len() < needed.min(MAX_PROFILES) {
            let index = self.slots.len();
            match TraySlot::create(index) {
                Ok(slot) => self.slots.push(slot),
                Err(error) => {
                    crate::diag_err!("创建托盘图标槽失败：{error}");
                    return false;
                }
            }
        }
        true
    }

    /// Sends one Windows notification the first time a device is read below
    /// the configured threshold. A later reading at or above it arms the
    /// reminder again.
    fn note_low_battery(&mut self, readings: &[Reading]) {
        if !self.notify_enabled {
            return;
        }
        let snapshot = self.store.snapshot();
        let profiles = snapshot.profiles();
        for reading in readings {
            if reading.key.is_empty() || reading.key == EMPTY_SLOT_KEY {
                continue;
            }
            // A zero reading is the sleep signature: never a low battery.
            if !crate::analysis::decoded_reading(reading) || reading.percent == Some(0) {
                continue;
            }
            if !self.device_notify(&reading.key) {
                continue;
            }
            let already = self.alerted.contains(&reading.key);
            let threshold = profiles
                .iter()
                .find(|item| item.key == reading.key)
                .map(|item| item.low_percent)
                .unwrap_or(20);
            match low_battery_action(already, reading.percent, threshold) {
                LowBattery::Notify => {
                    if self.show_low_alert(reading, threshold) {
                        self.alerted.insert(reading.key.clone());
                    }
                }
                LowBattery::Clear => {
                    self.alerted.remove(&reading.key);
                }
                LowBattery::Keep => {}
            }
        }
    }

    /// Keeps the connect/disconnect episode bookkeeping in sync with the
    /// readable readings. A device entering the connected episode (its first
    /// readable level, or a readable level after a USB unplug) queues a
    /// connect notice; the disconnect notice lives in the slot-removal path
    /// so it always follows the tray icon state.
    fn note_transitions(&mut self, readings: &[Reading]) {
        for (key, event) in self.episodes.step(readings, &[]) {
            match event {
                crate::refresh::EpisodeEvent::Connected => {
                    if self.device_notify(&key) && !self.pending_connects.contains(&key) {
                        self.pending_connects.push(key);
                    }
                }
                crate::refresh::EpisodeEvent::Disconnected => {
                    if !self.pending_disconnects.contains(&key) {
                        self.pending_disconnects.push(key);
                    }
                }
            }
        }
    }

    /// Raises the queued connect notices after the tray icons are in sync, so
    /// each balloon rides on the device's own icon and already shows its
    /// battery level.
    fn show_pending_connects(&mut self) {
        let keys = std::mem::take(&mut self.pending_connects);
        for key in keys {
            if !self.device_notify(&key) || !self.episodes.connected.contains(&key) {
                continue;
            }
            let Some(reading) = self.readings.get(&key) else {
                continue;
            };
            let name = if reading.name.trim().is_empty() {
                "设备".to_owned()
            } else {
                reading.name.trim().to_owned()
            };
            let percent = reading.percent.unwrap_or(0);
            let message = format!("{name} 已接入，电量 {percent}%");
            self.show_slot_message(&key, &message, "设备接入", BalloonIcon::Info);
        }
    }

    /// The global switch off silences every device; a per-device switch off
    /// silences only that device while its tray icon keeps working.
    fn device_notify(&self, key: &str) -> bool {
        self.notify_enabled && self.notify_devices.get(key).copied().unwrap_or(true)
    }

    /// Raises the disconnect notice exactly where the tray icon disappears,
    /// so the notice follows the icon state. A real unplug (the episode
    /// bookkeeping reporting a disconnect) raises the notice; tray-off and
    /// profile disables hide the icon silently.
    fn notify_slot_removal(&mut self, index: usize, key: &str) {
        let disconnected = take_pending(&mut self.pending_disconnects, key);
        let notify = self.device_notify(key);
        if !disconnected || !notify {
            crate::diag!("断开通知未弹：{key} disconnected={disconnected} notify={notify}");
            self.slots[index].hide(self.hwnd);
            return;
        }
        let name = self.slots[index]
            .profile
            .as_ref()
            .map(|profile| profile.name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .or_else(|| {
                self.readings
                    .get(key)
                    .map(|reading| reading.name.trim().to_owned())
                    .filter(|name| !name.is_empty())
            })
            .unwrap_or_else(|| "设备".to_owned());
        let message = format!("{name} 已断开");
        let shown = self.slots.iter().map(|slot| slot.shown).collect::<Vec<_>>();
        let (target, defer) = notice_plan(index, &shown);
        crate::diag!("断开通知已弹：{key} target={target} defer={defer}");
        self.slots[target].show_balloon(self.hwnd, &message, "设备断开", BalloonIcon::Info);
        if defer {
            // The balloon must outlive the icon delete: hide two syncs later
            // so the notice has time to be read before the icon goes away.
            self.hide_queue.push((index, 2));
        } else {
            self.slots[index].hide(self.hwnd);
        }
    }

    fn show_slot_message(&self, key: &str, message: &str, title: &str, kind: BalloonIcon) {
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.shown && slot.key() == Some(key))
            .or_else(|| self.slots.iter().find(|slot| slot.shown));
        let Some(slot) = slot else {
            return;
        };
        slot.show_balloon(self.hwnd, message, title, kind);
    }

    fn show_low_alert(&self, reading: &Reading, threshold: u8) -> bool {
        let Some(percent) = reading.percent else {
            return false;
        };
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.shown && slot.key() == Some(reading.key.as_str()))
            .or_else(|| self.slots.iter().find(|slot| slot.shown));
        let Some(slot) = slot else {
            return false;
        };
        let name = if reading.name.trim().is_empty() {
            "设备"
        } else {
            reading.name.trim()
        };
        slot.show_balloon(self.hwnd, &format!("{name} 电量 {percent}%，已低于 {threshold}%"), "电量偏低", BalloonIcon::Warning);
        true
    }

    fn refresh_all_visuals(&mut self) {
        // The theme is one registry value for the whole taskbar; reading it per
        // slot reopened the same key up to 32 times on every refresh.
        let light = taskbar_is_light();
        let icon_size = (32.0 * crate::platform::gui::ui_scale()).round() as u32;
        for slot in &mut self.slots {
            let Some(profile) = &slot.profile else { continue };
            let key = &profile.key;
            let reading = self.readings.get(key);
            let percent = reading.and_then(|item| item.percent);
            let charging = reading.is_some_and(|item| item.status == ReadingStatus::Charging);
            let visual = (percent, charging, light, icon_size, self.style);
            let new_icon = (slot.last_visual != Some(visual)).then(|| {
                let pixels =
                    tray_icon_rgba(self.style, profile.tray_kind(), profile.tray_image(), percent, icon_size, charging, light);
                make_icon(&pixels).ok()
            });
            let tip = if key == EMPTY_SLOT_KEY {
                "电量托盘 · 尚未添加设备，右键打开面板点「新增」".to_owned()
            } else if let Some(reading) = reading {
                compose_tooltip(reading)
            } else {
                compose_tooltip(&Reading::new(profile, None, ReadingStatus::Unknown, "等待首次读取"))
            };
            if let Some(Some(icon)) = new_icon {
                slot.set_icon(self.hwnd, icon);
                slot.last_visual = Some(visual);
            }
            // Shell_NotifyIconW updates the tooltip on every call; text usually
            // does not move, so compare first.
            if slot.last_tip.as_deref() != Some(tip.as_str()) {
                slot.set_tip(self.hwnd, tip.clone());
                slot.last_tip = Some(tip);
            }
        }
    }

    fn toggle_autostart(&mut self) {
        let enable = self.autostart != AutostartState::Enabled;
        match system::set_autostart(enable) {
            Ok(message) => {
                self.autostart = system::autostart_state();
                crate::diag!("{message}");
            }
            Err(error) => crate::diag_err!("设置开机自启失败：{error}"),
        }
    }

    fn set_interval(&mut self, seconds: u32) {
        match self.store.set_interval(seconds) {
            Ok(value) => {
                self.interval = value;
                self.apply_interval();
            }
            Err(error) => crate::diag_err!("保存刷新间隔失败：{error}"),
        }
    }

    fn cleanup(&mut self) {
        for slot in &mut self.slots {
            slot.hide(self.hwnd);
        }
        // SAFETY: stops timers registered on this live host window.
        unsafe {
            let _t1 = KillTimer(self.hwnd, TIMER_REFRESH);
            let _t2 = KillTimer(self.hwnd, TIMER_CONFIG);
            let _t3 = KillTimer(self.hwnd, TIMER_DEBOUNCE);
        }
        // Do not leave a stale snapshot behind: an open panel falls back to
        // reading locally when the file disappears.
        snapshot::clear(self.store.directory());
    }
}

fn taskbar_is_light() -> bool {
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
