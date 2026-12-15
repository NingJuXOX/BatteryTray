#![allow(deprecated)]

use crate::battery::{BatteryReader, HidInterface, SharedReadingCache};
use crate::config::{ConfigStore, INTERVAL_CHOICES};
use crate::error::{BatteryTrayError, Result};
use crate::icon::{custom_icon_rgba, device_icon_rgba, icon_bytes};
use crate::platform::hid::WindowsHidBackend;
use crate::platform::shell::{self, AutostartState};
use crate::platform::sync::{NamedMutex, TRAY_MUTEX_NAME};
use crate::policy::FailurePolicy;
use crate::profiles::{
    custom_profile, enabled_profiles, load_profiles, tray_profiles, DeviceProfile, MAX_PROFILES,
};
use crate::protocol::{Reading, ReadingStatus};
use crate::refresh::{compose_tooltip, low_battery_action, LowBattery};
use crate::snapshot;
use native_windows_gui as nwg;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::process::Command;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Key of the placeholder icon shown while the device list is empty.
const EMPTY_SLOT_KEY: &str = "__no_devices__";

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

        let kept = keep_present_receivers(
            vec![receiver_device()],
            std::slice::from_ref(&usb),
            &mut rounds,
        );
        assert_eq!(kept.len(), 1);

        // One miss is not proof: a re-enumeration can briefly look empty.
        let kept = keep_present_receivers(vec![receiver_device()], &[], &mut rounds);
        assert_eq!(kept.len(), 1, "an empty enumeration must not hide anything");

        let other = foreign_interface();
        let kept = keep_present_receivers(
            vec![receiver_device()],
            std::slice::from_ref(&other),
            &mut rounds,
        );
        assert_eq!(kept.len(), 1, "the first miss is tolerated");
        let kept = keep_present_receivers(
            vec![receiver_device()],
            std::slice::from_ref(&other),
            &mut rounds,
        );
        assert!(kept.is_empty(), "the second miss removes the icon");
    }

    /// The bug that made a headphone icon survive while its receiver was out:
    /// a device that was never seen at all used to be kept forever.
    #[test]
    fn receiver_missing_at_startup_is_hidden_too() {
        let other = foreign_interface();
        let mut rounds = HashMap::new();
        let kept = keep_present_receivers(
            vec![receiver_device()],
            std::slice::from_ref(&other),
            &mut rounds,
        );
        assert_eq!(kept.len(), 1, "the first miss is tolerated");
        let kept = keep_present_receivers(
            vec![receiver_device()],
            std::slice::from_ref(&other),
            &mut rounds,
        );
        assert!(kept.is_empty(), "a never-seen device is hidden as well");
    }

    #[test]
    fn remembered_receiver_forgets_removed_devices() {
        let other = foreign_interface();
        let mut rounds = HashMap::new();
        let kept = keep_present_receivers(
            vec![receiver_device()],
            std::slice::from_ref(&other),
            &mut rounds,
        );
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
    visible: Vec<DeviceProfile>,
    interfaces: &[HidInterface],
    absent_rounds: &mut HashMap<String, u8>,
) -> Vec<DeviceProfile> {
    if interfaces.is_empty() {
        absent_rounds.clear();
        return visible;
    }
    let configured = visible
        .iter()
        .map(|profile| profile.key.clone())
        .collect::<Vec<_>>();
    let mut kept = Vec::with_capacity(visible.len());
    for profile in visible {
        if crate::battery::has_matching_interface(&profile, interfaces) {
            absent_rounds.remove(&profile.key);
            kept.push(profile);
            continue;
        }
        let rounds = absent_rounds.entry(profile.key.clone()).or_insert(0);
        *rounds = rounds.saturating_add(1);
        if *rounds < ABSENT_ROUNDS_BEFORE_HIDE {
            kept.push(profile);
        } else if *rounds == ABSENT_ROUNDS_BEFORE_HIDE {
            crate::diag!("设备 {} 缺席 {} 轮，移出托盘", profile.key, *rounds);
        }
    }
    absent_rounds.retain(|key, _| configured.iter().any(|item| item == key));
    kept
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
    match shown
        .iter()
        .enumerate()
        .find(|(index, flag)| **flag && *index != removed)
    {
        Some((index, _)) => (index, false),
        None => (removed, true),
    }
}

/// Starts the native notification-area process.
pub fn run() -> Result<()> {
    let instance = NamedMutex::create(TRAY_MUTEX_NAME)
        .map_err(|error| BatteryTrayError::Shell(format!("创建托盘单实例锁失败：{error}")))?;
    if instance.is_none() {
        launch("--panel");
        return Ok(());
    }
    // Keep tray and windows on the same DPI awareness path.
    crate::platform::gui::enable_dpi_awareness();
    nwg::init().map_err(|error| BatteryTrayError::Gui(error.to_string()))?;
    if let Err(error) = nwg::Font::set_global_family("Microsoft YaHei UI") {
        crate::diag!("设置默认字体失败：{error}");
    }
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let busy = Arc::new(AtomicBool::new(false));
    let interfaces = Arc::new(Mutex::new(Vec::new()));
    let dirty = Arc::new(AtomicBool::new(true));
    let mut root = nwg::Window::default();
    nwg::Window::builder()
        .title("电量托盘")
        .size((1, 1))
        .position((-32000, -32000))
        .flags(nwg::WindowFlags::POPUP)
        .build(&mut root)
        .map_err(gui_error)?;
    let mut notice = nwg::Notice::default();
    nwg::Notice::builder()
        .parent(&root)
        .build(&mut notice)
        .map_err(gui_error)?;
    let mut refresh_timer = nwg::Timer::default();
    nwg::Timer::builder()
        .parent(&root)
        .interval(60_000)
        .stopped(false)
        .build(&mut refresh_timer)
        .map_err(gui_error)?;
    let mut config_timer = nwg::Timer::default();
    nwg::Timer::builder()
        .parent(&root)
        .interval(3000)
        .stopped(false)
        .build(&mut config_timer)
        .map_err(gui_error)?;
    let mut debounce_timer = nwg::Timer::default();
    nwg::Timer::builder()
        .parent(&root)
        .interval(600)
        .stopped(true)
        .build(&mut debounce_timer)
        .map_err(gui_error)?;
    // The panel posts a small marker file when the user asks for a refresh.
    // Polling just one stat is far cheaper than opening HID from a second
    // process, and keeps the tray the single owner of device handles.
    // A missing file now costs a single metadata call, so one second between
    // checks is indistinguishable from half a second in practice.
    let mut request_timer = nwg::Timer::default();
    nwg::Timer::builder()
        .parent(&root)
        .interval(1000)
        .stopped(false)
        .build(&mut request_timer)
        .map_err(gui_error)?;
    let mut state = TrayState {
        store: ConfigStore::from_env(),
        root,
        notice,
        refresh_timer,
        config_timer,
        debounce_timer,
        request_timer,
        slots: Vec::new(),
        handlers: Vec::new(),
        raw_handler: None,
        policy: FailurePolicy::default(),
        readings: HashMap::new(),
        alerted: HashSet::new(),
        interval: 60,
        autostart: AutostartState::Disabled,
        queue,
        busy,
        interfaces,
        interfaces_dirty: dirty,
        absent_rounds: HashMap::new(),
        episodes: crate::refresh::PresenceEpisodes::default(),
        hide_queue: Vec::new(),
        notifications: Vec::new(),
        pending_disconnects: Vec::new(),
        pending_connects: Vec::new(),
        notify_enabled: true,
        notify_devices: HashMap::new(),
        reading_cache: SharedReadingCache::default(),
        queued_manual: false,
        config_signature: Vec::new(),
        menu_state: None,
        exit_requested: false,
        worker_count: 0,
        sequence: 0,
        last_request: None,
        weak: Weak::new(),
    };
    state.interval = state.load_interval();
    state.apply_interval();
    let state = Rc::new(RefCell::new(state));
    state.borrow_mut().weak = Rc::downgrade(&state);
    {
        let mut state_ref = state.borrow_mut();
        let weak_root = Rc::downgrade(&state);
        let root_handler =
            nwg::full_bind_event_handler(&state_ref.root.handle, move |event, data, handle| {
                if let Some(state) = weak_root.upgrade() {
                    if let Ok(mut state) = state.try_borrow_mut() {
                        state.on_event(event, data, handle);
                    }
                }
            });
        state_ref.handlers.push(root_handler);
        let weak_raw = Rc::downgrade(&state);
        // SAFETY: NWG owns the subclass lifetime and unbinds it through the
        // returned handle. The callback only touches Windows messages and the
        // single-threaded UI state behind RefCell.
        let raw = nwg::bind_raw_event_handler(
            &state_ref.root.handle,
            0x10001,
            move |_hwnd, msg, wparam, _lparam| {
                let Some(state) = weak_raw.upgrade() else {
                    return Some(0);
                };
                let Ok(mut state) = state.try_borrow_mut() else {
                    return None;
                };
                match msg {
                    0x0219 if matches!(wparam as u32, 0x0007 | 0x8000 | 0x8004) => {
                        state.policy.reset();
                        state.interfaces_dirty.store(true, Ordering::Release);
                        state.debounce_refresh(600);
                        Some(0)
                    }
                    0x0218 if matches!(wparam as u32, 0x0007 | 0x0012) => {
                        state.interfaces_dirty.store(true, Ordering::Release);
                        state.debounce_refresh(1200);
                        Some(0)
                    }
                    _ => None,
                }
            },
        )
        .map_err(gui_error)?;
        state_ref.raw_handler = Some(raw);
        state_ref.sync_configuration();
        state_ref.request_refresh(true);
    }
    nwg::dispatch_thread_events();
    if let Ok(mut state) = state.try_borrow_mut() {
        state.cleanup();
    }
    drop(state);
    if let Some(instance) = instance {
        drop(instance);
    }
    Ok(())
}

fn gui_error(error: nwg::NwgError) -> BatteryTrayError {
    BatteryTrayError::Gui(error.to_string())
}

fn launch(argument: &str) {
    match std::env::current_exe() {
        Ok(executable) => {
            if let Err(error) = Command::new(executable).arg(argument).spawn() {
                crate::diag!("启动 {argument} 失败：{error}");
            }
        }
        Err(error) => crate::diag!("获取程序路径失败：{error}"),
    }
}

struct TraySlot {
    window: nwg::Window,
    tray: nwg::TrayNotification,
    icon: nwg::Icon,
    menu: nwg::Menu,
    open: nwg::MenuItem,
    refresh: nwg::MenuItem,
    autostart: nwg::MenuItem,
    _interval_menu: nwg::Menu,
    intervals: Vec<(u32, nwg::MenuItem)>,
    exit: nwg::MenuItem,
    _separators: Vec<nwg::MenuSeparator>,
    assigned_key: Option<String>,
    profile: Option<DeviceProfile>,
    shown: bool,
    last_visual: Option<(Option<u8>, bool, String, String, bool)>,
    last_tip: Option<String>,
}

impl TraySlot {
    fn create(index: usize) -> Result<Self> {
        let mut window = nwg::Window::default();
        nwg::Window::builder()
            .title("电量托盘 · 图标槽")
            .size((1, 1))
            .position((-32000, -32000 - index as i32))
            .flags(nwg::WindowFlags::POPUP)
            .build(&mut window)
            .map_err(gui_error)?;
        let image = device_icon_rgba("device", None, 32, false, taskbar_is_light());
        let bytes = icon_bytes(&image)?;
        let mut icon = nwg::Icon::default();
        nwg::Icon::builder()
            .source_bin(Some(&bytes))
            .strict(true)
            .size(Some((32, 32)))
            .build(&mut icon)
            .map_err(gui_error)?;
        let mut tray = nwg::TrayNotification::default();
        nwg::TrayNotification::builder()
            .parent(&window)
            .icon(Some(&icon))
            .tip(Some("电量托盘"))
            .visible(false)
            .build(&mut tray)
            .map_err(gui_error)?;
        let mut menu = nwg::Menu::default();
        nwg::Menu::builder()
            .popup(true)
            .parent(&window)
            .build(&mut menu)
            .map_err(gui_error)?;
        let mut open = nwg::MenuItem::default();
        nwg::MenuItem::builder()
            .text("打开面板")
            .parent(&menu)
            .build(&mut open)
            .map_err(gui_error)?;
        let mut separator1 = nwg::MenuSeparator::default();
        nwg::MenuSeparator::builder()
            .parent(&menu)
            .build(&mut separator1)
            .map_err(gui_error)?;
        let mut refresh = nwg::MenuItem::default();
        nwg::MenuItem::builder()
            .text("立即刷新")
            .parent(&menu)
            .build(&mut refresh)
            .map_err(gui_error)?;
        let mut autostart = nwg::MenuItem::default();
        nwg::MenuItem::builder()
            .text("开机自启")
            .parent(&menu)
            .check(false)
            .build(&mut autostart)
            .map_err(gui_error)?;
        let mut interval_menu = nwg::Menu::default();
        nwg::Menu::builder()
            .text("刷新间隔")
            .parent(&menu)
            .build(&mut interval_menu)
            .map_err(gui_error)?;
        let mut intervals = Vec::new();
        for (seconds, label) in INTERVAL_CHOICES {
            let mut item = nwg::MenuItem::default();
            nwg::MenuItem::builder()
                .text(label)
                .parent(&interval_menu)
                .build(&mut item)
                .map_err(gui_error)?;
            intervals.push((*seconds, item));
        }
        let mut separator2 = nwg::MenuSeparator::default();
        nwg::MenuSeparator::builder()
            .parent(&menu)
            .build(&mut separator2)
            .map_err(gui_error)?;
        let mut exit = nwg::MenuItem::default();
        nwg::MenuItem::builder()
            .text("退出")
            .parent(&menu)
            .build(&mut exit)
            .map_err(gui_error)?;
        Ok(Self {
            window,
            tray,
            icon,
            menu,
            open,
            refresh,
            autostart,
            _interval_menu: interval_menu,
            intervals,
            exit,
            _separators: vec![separator1, separator2],
            assigned_key: None,
            profile: None,
            shown: false,
            last_visual: None,
            last_tip: None,
        })
    }

    fn hide(&mut self) {
        if self.shown {
            self.tray.set_visibility(false);
            self.shown = false;
        }
        self.assigned_key = None;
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
    root: nwg::Window,
    notice: nwg::Notice,
    refresh_timer: nwg::Timer,
    config_timer: nwg::Timer,
    debounce_timer: nwg::Timer,
    request_timer: nwg::Timer,
    slots: Vec<TraySlot>,
    handlers: Vec<nwg::EventHandler>,
    raw_handler: Option<nwg::RawEventHandler>,
    policy: FailurePolicy,
    readings: HashMap<String, Reading>,
    /// Devices already notified for the current below-threshold episode.
    alerted: HashSet<String>,
    interval: u32,
    autostart: AutostartState,
    queue: Arc<Mutex<VecDeque<WorkerResult>>>,
    busy: Arc<AtomicBool>,
    interfaces: Arc<Mutex<Vec<HidInterface>>>,
    interfaces_dirty: Arc<AtomicBool>,
    absent_rounds: HashMap<String, u8>,
    episodes: crate::refresh::PresenceEpisodes,
    /// Slots waiting to hide after a disconnect balloon: index plus the
    /// number of syncs left before the icon delete may tear the balloon down.
    hide_queue: Vec<(usize, u8)>,
    /// Recorded disconnect notices, for tests and diagnostics.
    notifications: Vec<(String, String)>,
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
    /// 上一次写进菜单的（开机自启, 刷新间隔）。勾选状态没变就不必再逐项调用。
    menu_state: Option<(AutostartState, u32)>,
    exit_requested: bool,
    worker_count: usize,
    sequence: u64,
    last_request: Option<u128>,
    weak: Weak<RefCell<TrayState>>,
}

impl TrayState {
    fn load_interval(&self) -> u32 {
        self.store
            .load()
            .get("interval")
            .and_then(|value| value.as_u64())
            .map(|value| value.clamp(30, 1800) as u32)
            .unwrap_or(60)
    }

    fn apply_interval(&self) {
        self.refresh_timer
            .set_interval(self.interval.saturating_mul(1000));
        self.refresh_timer.start();
    }

    fn on_event(&mut self, event: nwg::Event, _data: nwg::EventData, handle: nwg::ControlHandle) {
        if handle == self.notice.handle && event == nwg::Event::OnNotice {
            self.drain_results();
            return;
        }
        if handle == self.refresh_timer.handle && event == nwg::Event::OnTimerTick {
            self.request_refresh(false);
            return;
        }
        if handle == self.config_timer.handle && event == nwg::Event::OnTimerTick {
            if self.sync_configuration() {
                self.request_refresh(true);
            }
            return;
        }
        if handle == self.debounce_timer.handle && event == nwg::Event::OnTimerTick {
            self.debounce_timer.stop();
            self.request_refresh(false);
            return;
        }
        if handle == self.request_timer.handle && event == nwg::Event::OnTimerTick {
            if let Some(token) = snapshot::take_request(self.store.directory()) {
                if self.last_request != Some(token) {
                    self.last_request = Some(token);
                    self.request_refresh(true);
                }
            }
            return;
        }
        let action = self.action_for(&handle);
        match (event, action) {
            (
                nwg::Event::OnMousePress(nwg::MousePressEvent::MousePressLeftUp),
                Some(Action::Tray(index)),
            ) => {
                launch("--panel");
                let _ = index;
            }
            (nwg::Event::OnContextMenu, Some(Action::Tray(index))) => {
                if let Some(slot) = self.slots.get(index) {
                    let (x, y) = nwg::GlobalCursor::position();
                    slot.menu.popup(x, y);
                }
            }
            (nwg::Event::OnMenuItemSelected, Some(Action::Open)) => launch("--panel"),
            (nwg::Event::OnMenuItemSelected, Some(Action::Refresh)) => self.request_refresh(true),
            (nwg::Event::OnMenuItemSelected, Some(Action::Autostart)) => self.toggle_autostart(),
            (nwg::Event::OnMenuItemSelected, Some(Action::Interval(seconds))) => {
                self.set_interval(seconds)
            }
            (nwg::Event::OnMenuItemSelected, Some(Action::Exit)) => {
                self.exit_requested = true;
                nwg::stop_thread_dispatch();
            }
            _ => {}
        }
    }

    fn action_for(&self, handle: &nwg::ControlHandle) -> Option<Action> {
        for (index, slot) in self.slots.iter().enumerate() {
            if handle == &slot.tray.handle {
                return Some(Action::Tray(index));
            }
            if handle == &slot.open.handle {
                return Some(Action::Open);
            }
            if handle == &slot.refresh.handle {
                return Some(Action::Refresh);
            }
            if handle == &slot.autostart.handle {
                return Some(Action::Autostart);
            }
            if let Some((seconds, _)) = slot
                .intervals
                .iter()
                .find(|(_, item)| handle == &item.handle)
            {
                return Some(Action::Interval(*seconds));
            }
            if handle == &slot.exit.handle {
                return Some(Action::Exit);
            }
        }
        None
    }

    fn debounce_refresh(&mut self, interval_ms: u32) {
        self.debounce_timer.set_interval(interval_ms);
        self.debounce_timer.start();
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
        let profiles = enabled_profiles(&load_profiles(&self.store));
        let keys = if manual {
            profiles
                .iter()
                .map(|profile| profile.key.clone())
                .collect::<Vec<_>>()
        } else {
            self.policy
                .auto_keys(profiles.iter().map(|profile| profile.key.as_str()))
        };
        if keys.is_empty() {
            self.refresh_all_visuals();
            return;
        }
        // Keep the configuration snapshot used to choose the devices and reuse
        // it inside the worker instead of reading the file again per refresh.
        let wanted = profiles
            .into_iter()
            .filter(|profile| keys.iter().any(|key| key == &profile.key))
            .collect::<Vec<_>>();
        self.busy.store(true, Ordering::Release);
        self.worker_count = self.worker_count.wrapping_add(1);
        let queue = Arc::clone(&self.queue);
        let busy = Arc::clone(&self.busy);
        let interfaces = Arc::clone(&self.interfaces);
        let dirty = Arc::clone(&self.interfaces_dirty);
        let reading_cache = Arc::clone(&self.reading_cache);
        let sender = self.notice.sender();
        let store = self.store.clone();
        let started = crate::platform::gui::task::spawn(busy, sender, move || {
            let snapshot = if dirty.swap(false, Ordering::AcqRel)
                || interfaces
                    .lock()
                    .map(|items| items.is_empty())
                    .unwrap_or(true)
            {
                match crate::platform::hid::enumerate_hid() {
                    Ok(found) => {
                        if let Ok(mut cache) = interfaces.lock() {
                            *cache = found.clone();
                        }
                        Some(found)
                    }
                    Err(error) => {
                        crate::diag!("HID 枚举失败：{error}");
                        None
                    }
                }
            } else {
                interfaces.lock().ok().map(|items| items.clone())
            };
            let mut reader =
                BatteryReader::with_cache(WindowsHidBackend::new(), store, reading_cache);
            let readings = match &snapshot {
                Some(found) => reader.read_profiles_with_interfaces(&wanted, found),
                None => wanted
                    .iter()
                    .map(|profile| {
                        let mut reading =
                            Reading::new(profile, None, ReadingStatus::Error, "HID 接口枚举失败");
                        reading.source = "Windows HID".to_owned();
                        reading
                    })
                    .collect(),
            };
            if let Ok(mut queue) = queue.lock() {
                queue.push_back(WorkerResult { readings, manual });
            }
        });
        if !started {
            self.queued_manual = false;
            crate::diag!("无法启动后台刷新任务");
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
                            crate::diag!("设备 {} 连续失败，已暂停自动刷新", reading.key);
                        }
                    }
                }
            }
        }
        if result.readings.iter().any(|reading| {
            matches!(
                reading.status,
                ReadingStatus::Error | ReadingStatus::NotFound
            )
        }) {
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
        let profiles = enabled_profiles(&load_profiles(&self.store));
        let readings = profiles
            .iter()
            .map(|profile| {
                self.readings.get(&profile.key).cloned().unwrap_or_else(|| {
                    Reading::new(profile, None, ReadingStatus::Unknown, "等待首次读取")
                })
            })
            .collect::<Vec<_>>();
        self.sequence = self.sequence.wrapping_add(1);
        let published = snapshot::Snapshot {
            sequence: self.sequence,
            published_ms: chrono::Local::now().timestamp_millis(),
            readings,
        };
        if let Err(error) = snapshot::publish(self.store.directory(), &published) {
            crate::diag!("发布读数快照失败：{error}");
        }
    }

    fn sync_configuration(&mut self) -> bool {
        let config = self.store.load();
        self.notify_enabled = config
            .get("notify")
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        self.notify_devices = config
            .get("notify_devices")
            .and_then(|value| value.as_object())
            .map(|map| {
                map.iter()
                    .filter_map(|(key, value)| {
                        value.as_bool().map(|enabled| (key.clone(), enabled))
                    })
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
                        slot.hide();
                    }
                }
            }
        }
        let profiles = load_profiles(&self.store);
        let visible = tray_profiles(&profiles);
        let (mut visible, dropped) = self.visible_with_receivers(visible);
        // A receiver miss that drops the icon also ends the episode, so the
        // removal loop below can raise the disconnect notice for it.
        if !dropped.is_empty() {
            for (key, _) in self.episodes.step(&[], &dropped) {
                if !self.pending_disconnects.iter().any(|item| *item == key) {
                    self.pending_disconnects.push(key);
                }
            }
        }
        // The icon episode starts only once a device has yielded a readable
        // battery level; enumeration failure leaves everything untouched.
        if !self
            .interfaces
            .lock()
            .map(|items| items.is_empty())
            .unwrap_or(true)
        {
            visible.retain(|profile| self.episodes.connected.contains(&profile.key));
        }
        // Comparing the structures avoids serializing every profile just to
        // detect a change on the 3-second configuration timer.
        let changed = visible != self.config_signature;
        self.config_signature.clone_from(&visible);
        if changed {
            // New, removed or renamed devices must reach an open panel even
            // when no HID refresh is due.
            self.publish_snapshot();
        }
        // With zero devices we still need one icon: otherwise there is no tray
        // menu to open the panel and add the first device.
        let empty = visible.is_empty();
        let mut desired = desired_slots(visible);
        if !empty {
            // Release the placeholder slot so a real device can reuse it.
            for slot in &mut self.slots {
                if slot.assigned_key.as_deref() == Some(EMPTY_SLOT_KEY) {
                    slot.hide();
                }
            }
        }
        if !self.ensure_capacity(desired.len()) {
            return changed;
        }
        let removals: Vec<(usize, String)> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                let key = slot.assigned_key.as_ref()?;
                if desired.iter().any(|profile| &profile.key == key) {
                    None
                } else {
                    Some((index, key.clone()))
                }
            })
            .collect();
        let removed_keys: Vec<String> = removals.iter().map(|(_, key)| key.clone()).collect();
        for (index, key) in removals {
            self.notify_slot_removal(index, &key);
        }
        self.pending_disconnects
            .retain(|key| removed_keys.contains(key));
        for profile in desired.drain(..) {
            let index = self
                .slots
                .iter()
                .position(|slot| slot.assigned_key.as_deref() == Some(profile.key.as_str()))
                .or_else(|| {
                    self.slots
                        .iter()
                        .position(|slot| slot.assigned_key.is_none())
                });
            let Some(index) = index else { break };
            let slot = &mut self.slots[index];
            let needs_icon = slot.last_visual.is_none() || slot.profile.as_ref() != Some(&profile);
            slot.assigned_key = Some(profile.key.clone());
            slot.profile = Some(profile);
            if needs_icon {
                slot.last_visual = None;
            }
            if !slot.shown {
                slot.tray.set_visibility(true);
                slot.shown = true;
            }
        }
        if changed {
            // Registry and COM reads are only needed when the configuration
            // changed; the menu state is reused otherwise.
            self.autostart = shell::autostart_state();
        }
        // Check marks are per-menu-item Win32 calls: with 32 slots and 8 interval
        // choices that is 288 calls every three seconds for values that rarely
        // move. Rewrite them only when the state behind them actually changed.
        let menu_state = (self.autostart, self.interval);
        if self.menu_state != Some(menu_state) {
            for slot in &self.slots {
                slot.autostart
                    .set_checked(self.autostart == AutostartState::Enabled);
                for (seconds, item) in &slot.intervals {
                    item.set_checked(*seconds == self.interval);
                }
            }
            self.menu_state = Some(menu_state);
        }
        changed
    }

    /// Keeps only the devices whose hardware is still plugged in.
    ///
    /// A 2.4G receiver is a separate USB device, so `enumerate_hid` stops
    /// listing it once it is unplugged and the profile matches nothing any
    /// more; its tray icon would then only ever show "--". An empty interface
    /// list is left alone: that means enumeration failed, not that every
    /// receiver was removed.
    fn visible_with_receivers(
        &mut self,
        visible: Vec<DeviceProfile>,
    ) -> (Vec<DeviceProfile>, Vec<String>) {
        let interfaces = self
            .interfaces
            .lock()
            .map(|items| items.clone())
            .unwrap_or_default();
        let before: Vec<String> = visible.iter().map(|item| item.key.clone()).collect();
        let kept = keep_present_receivers(visible, &interfaces, &mut self.absent_rounds);
        let kept_keys: Vec<String> = kept.iter().map(|item| item.key.clone()).collect();
        let dropped = before
            .into_iter()
            .filter(|key| !kept_keys.contains(key))
            .collect();
        (kept, dropped)
    }

    /// Creates tray slots for the configured devices on demand.
    ///
    /// Slots own a hidden window, a tray icon and a popup menu, so creating all
    /// 32 up front wastes handles when only one or two devices are configured.
    fn ensure_capacity(&mut self, needed: usize) -> bool {
        while self.slots.len() < needed.min(MAX_PROFILES) {
            let index = self.slots.len();
            let slot = match TraySlot::create(index) {
                Ok(slot) => slot,
                Err(error) => {
                    crate::diag!("创建托盘图标槽失败：{error}");
                    return false;
                }
            };
            let weak = self.weak.clone();
            let handler =
                nwg::full_bind_event_handler(&slot.window.handle, move |event, data, handle| {
                    if let Some(state) = weak.upgrade() {
                        if let Ok(mut state) = state.try_borrow_mut() {
                            state.on_event(event, data, handle);
                        }
                    }
                });
            self.handlers.push(handler);
            self.slots.push(slot);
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
        let profiles = crate::profiles::load_profiles(&self.store);
        for reading in readings {
            if reading.key.is_empty() || reading.key == EMPTY_SLOT_KEY {
                continue;
            }
            // A zero reading is the sleep signature: never a low battery.
            if reading.percent == Some(0) {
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
                    if self.device_notify(&key)
                        && !self.pending_connects.iter().any(|item| *item == key)
                    {
                        self.pending_connects.push(key);
                    }
                }
                crate::refresh::EpisodeEvent::Disconnected => {
                    if !self.pending_disconnects.iter().any(|item| *item == key) {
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
            self.notifications
                .push(("设备接入".to_owned(), message.clone()));
            self.show_slot_message(
                &key,
                &message,
                "设备接入",
                nwg::TrayNotificationFlags::INFO_ICON,
            );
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
            self.slots[index].hide();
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
        self.notifications
            .push(("设备断开".to_owned(), message.clone()));
        let shown = self.slots.iter().map(|slot| slot.shown).collect::<Vec<_>>();
        let (target, defer) = notice_plan(index, &shown);
        crate::diag!("断开通知已弹：{key} target={target} defer={defer}");
        self.slots[target].tray.show(
            &message,
            Some("设备断开"),
            Some(nwg::TrayNotificationFlags::INFO_ICON),
            None,
        );
        if defer {
            // The balloon must outlive the icon delete: hide two syncs later
            // so the notice has time to be read before the icon goes away.
            self.hide_queue.push((index, 2));
        } else {
            self.slots[index].hide();
        }
    }

    fn show_slot_message(
        &self,
        key: &str,
        message: &str,
        title: &str,
        flags: nwg::TrayNotificationFlags,
    ) {
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.shown && slot.assigned_key.as_deref() == Some(key))
            .or_else(|| self.slots.iter().find(|slot| slot.shown));
        let Some(slot) = slot else {
            return;
        };
        slot.tray.show(message, Some(title), Some(flags), None);
    }

    fn show_low_alert(&self, reading: &Reading, threshold: u8) -> bool {
        let Some(percent) = reading.percent else {
            return false;
        };
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.shown && slot.assigned_key.as_deref() == Some(reading.key.as_str()))
            .or_else(|| self.slots.iter().find(|slot| slot.shown));
        let Some(slot) = slot else {
            return false;
        };
        let name = if reading.name.trim().is_empty() {
            "设备"
        } else {
            reading.name.trim()
        };
        slot.tray.show(
            &format!("{name} 电量 {percent}%，已低于 {threshold}%"),
            Some("电量偏低"),
            Some(nwg::TrayNotificationFlags::WARNING_ICON),
            None,
        );
        true
    }

    fn refresh_all_visuals(&mut self) {
        // The theme is one registry value for the whole taskbar; reading it per
        // slot reopened the same key up to 32 times on every refresh.
        let light = taskbar_is_light();
        let icon_size = (32.0 * crate::platform::gui::ui_scale()).round() as u32;
        for slot in &mut self.slots {
            let Some(profile) = slot.profile.clone() else {
                continue;
            };
            let key = profile.key.clone();
            let reading = self.readings.get(&key);
            let percent = reading.and_then(|item| item.percent);
            let charging = reading.is_some_and(|item| item.status == ReadingStatus::Charging);
            let visual = (
                percent,
                charging,
                profile.icon.clone(),
                profile.icon_path.clone(),
                light,
            );
            if slot.last_visual.as_ref() != Some(&visual) {
                if let Some(icon) = make_icon(&profile, percent, charging, light, icon_size) {
                    slot.tray.set_icon(&icon);
                    slot.icon = icon;
                    slot.last_visual = Some(visual);
                }
            }
            let tip = if key == EMPTY_SLOT_KEY {
                "电量托盘 · 尚未添加设备，右键打开面板点「新增」".to_owned()
            } else {
                let tooltip_reading = reading.cloned().unwrap_or_else(|| {
                    Reading::new(&profile, None, ReadingStatus::Unknown, "等待首次读取")
                });
                compose_tooltip(&tooltip_reading, &self.policy)
            };
            // set_tip re-creates a shell tooltip every call; text usually does
            // not move, so compare first.
            if slot.last_tip.as_deref() != Some(tip.as_str()) {
                slot.tray.set_tip(&tip);
                slot.last_tip = Some(tip);
            }
        }
    }

    fn toggle_autostart(&mut self) {
        let enable = self.autostart != AutostartState::Enabled;
        match shell::set_autostart(enable) {
            Ok(message) => {
                self.autostart = shell::autostart_state();
                crate::diag!("{message}");
            }
            Err(error) => crate::diag!("设置开机自启失败：{error}"),
        }
        for slot in &self.slots {
            slot.autostart
                .set_checked(self.autostart == AutostartState::Enabled);
        }
    }

    fn set_interval(&mut self, seconds: u32) {
        match self.store.set_interval(seconds) {
            Ok(value) => {
                self.interval = value;
                self.apply_interval();
                for slot in &self.slots {
                    for (choice, item) in &slot.intervals {
                        item.set_checked(*choice == value);
                    }
                }
            }
            Err(error) => crate::diag!("保存刷新间隔失败：{error}"),
        }
    }

    fn cleanup(&mut self) {
        for slot in &self.slots {
            if slot.shown {
                slot.tray.set_visibility(false);
            }
        }
        for handler in self.handlers.drain(..) {
            nwg::unbind_event_handler(&handler);
        }
        if let Some(raw) = self.raw_handler.take() {
            if let Err(error) = nwg::unbind_raw_event_handler(&raw) {
                crate::diag!("解除设备事件监听失败：{error}");
            }
        }
        self.refresh_timer.stop();
        self.config_timer.stop();
        self.debounce_timer.stop();
        self.request_timer.stop();
        // Do not leave a stale snapshot behind: an open panel falls back to
        // reading locally when the file disappears.
        snapshot::clear(self.store.directory());
    }
}

enum Action {
    Tray(usize),
    Open,
    Refresh,
    Autostart,
    Interval(u32),
    Exit,
}

fn make_icon(
    profile: &DeviceProfile,
    percent: Option<u8>,
    charging: bool,
    light: bool,
    size: u32,
) -> Option<nwg::Icon> {
    let kind = profile.tray_kind();
    let image = if kind == "custom" && !profile.tray_image().is_empty() {
        custom_icon_rgba(
            Path::new(profile.tray_image()),
            percent,
            size,
            charging,
            light,
        )
        .unwrap_or_else(|_| device_icon_rgba("device", percent, size, charging, light))
    } else {
        let kind = if kind == "custom" { "device" } else { kind };
        device_icon_rgba(kind, percent, size, charging, light)
    };
    let bytes = icon_bytes(&image).ok()?;
    let mut icon = nwg::Icon::default();
    nwg::Icon::builder()
        .source_bin(Some(&bytes))
        .strict(true)
        .size(Some((size, size)))
        .build(&mut icon)
        .ok()?;
    Some(icon)
}

fn taskbar_is_light() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
        .and_then(|key| key.get_value::<u32, _>("SystemUsesLightTheme"))
        .map(|value| value != 0)
        .unwrap_or(false)
}
