#![allow(deprecated)]

use super::d2d::{self, CardScene, PanelPainter, Rect, Scene, Toolbar};
use super::{init_gui, status_text};
use crate::battery::{BatteryReader, SharedReadingCache};
use crate::config::{clamp_interval, clamp_low_percent, ConfigStore};
use crate::error::Result;
use crate::platform::hid::WindowsHidBackend;
use crate::platform::shell;
use crate::platform::sync::{NamedMutex, PANEL_MUTEX_NAME, TRAY_MUTEX_NAME};
use crate::profiles::enabled_profiles;
use crate::protocol::Reading;
use crate::snapshot;
use native_windows_gui as nwg;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Maximum number of device cards the panel can show.
const MAX_CARDS: usize = crate::profiles::MAX_PROFILES;
/// Wheel notch reported by Windows; one notch scrolls one card row.
const WHEEL_STEP: i32 = 120;
/// How often an open panel checks the tray's published snapshot.
const SUBSCRIBE_INTERVAL_MS: u32 = 1500;
/// Older snapshots are ignored (for example left over after a tray crash).
const SNAPSHOT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(2 * 3600);
const FADE_MS: f32 = 200.0;
const SCALE_MS: f32 = 400.0;
const FLOAT_MS: f32 = 1000.0;
const SWITCH_MS: f32 = 120.0;

struct CardView {
    key: String,
    name: String,
    percent: String,
    status: String,
    color: [u8; 3],
    kind: String,
    custom: String,
    rect: Rect,
}

/// Opens the compact battery panel, focusing an existing instance if present.
pub fn run() -> Result<()> {
    let instance = NamedMutex::create(PANEL_MUTEX_NAME)?;
    if instance.is_none() {
        shell::focus_window(shell::PANEL_TITLE);
        return Ok(());
    }
    init_gui()?;
    let mut window = nwg::Window::default();
    nwg::Window::builder()
        .title(shell::PANEL_TITLE)
        .size(crate::platform::gui::window_size(840, 530))
        .center(true)
        .flags(nwg::WindowFlags::WINDOW)
        .build(&mut window)?;
    crate::platform::gui::theme::apply(&window);
    crate::platform::gui::apply_window_icon(&window);
    let mut interval = nwg::TextInput::default();
    nwg::TextInput::builder()
        .text("5")
        .limit(2)
        .parent(&window)
        .build(&mut interval)?;
    let mut alert = nwg::TextInput::default();
    nwg::TextInput::builder()
        .text("20")
        .limit(3)
        .parent(&window)
        .build(&mut alert)?;
    crate::platform::gui::theme::polish(&window);
    crate::platform::gui::theme::center_edit(&interval.handle);
    crate::platform::gui::theme::center_edit(&alert.handle);
    let mut notice = nwg::Notice::default();
    nwg::Notice::builder().parent(&window).build(&mut notice)?;
    let mut timer = nwg::Timer::default();
    nwg::Timer::builder().parent(&window).build(&mut timer)?;
    let mut anim = nwg::Timer::default();
    nwg::Timer::builder().parent(&window).build(&mut anim)?;

    let store = ConfigStore::from_env();
    let interval_seconds = clamp_interval(store.load().get("interval"));
    let low_percent = clamp_low_percent(store.load().get("low_percent"));
    interval.set_text(&minutes_from(interval_seconds).to_string());
    alert.set_text(&low_percent.to_string());
    let tray_managed = NamedMutex::create(TRAY_MUTEX_NAME)?.is_none();
    let autostart_on = shell::autostart_state() == shell::AutostartState::Enabled;
    let painter = PanelPainter::open()?;

    let state = Rc::new(RefCell::new(PanelState {
        window,
        interval,
        alert,
        notice,
        timer,
        anim,
        painter: Some(painter),
        cards: Vec::new(),
        scroll_rows: 0,
        scroll_max: 0,
        toolbar: toolbar_at(840.0),
        hover: d2d::Hover::None,
        leave_armed: false,
        appear: 0.0,
        switch_shown: if autostart_on { 1.0 } else { 0.0 },
        autostart_on,
        refresh_enabled: true,
        status: String::new(),
        anim_at: Instant::now(),
        store,
        interval_seconds,
        low_percent,
        tray_managed,
        snapshot_sequence: None,
        reading_cache: SharedReadingCache::default(),
        reload_pending: Arc::new(AtomicBool::new(false)),
        busy: Arc::new(AtomicBool::new(false)),
        queue: Arc::new(Mutex::new(VecDeque::new())),
        handlers: Vec::new(),
        paint_hook: None,
        about: false,
        page_blend: 0.0,
        closing: false,
    }));

    let weak = Rc::downgrade(&state);
    let handler = nwg::full_bind_event_handler(
        &state.borrow().window.handle,
        move |event, data, handle| {
            if let Some(state) = weak.upgrade() {
                if let Ok(mut state) = state.try_borrow_mut() {
                    state.on_event(event, data, handle);
                }
            }
        },
    );
    let paint_weak = Rc::downgrade(&state);
    let paint_hook = nwg::bind_raw_event_handler(
        &state.borrow().window.handle,
        0x20002,
        move |hwnd, msg, _w, lparam| {
            const WM_MOUSEMOVE: u32 = 0x0200;
            const WM_MOUSELEAVE: u32 = 0x02A3;
            const WM_SETCURSOR: u32 = 0x0020;
            if msg == WM_MOUSEMOVE || msg == WM_MOUSELEAVE || msg == WM_SETCURSOR {
                let state = paint_weak.upgrade()?;
                let Ok(mut state) = state.try_borrow_mut() else {
                    return None;
                };
                if msg == WM_MOUSEMOVE {
                    state.pointer_moved(hwnd.cast(), lparam);
                    return None;
                }
                if msg == WM_MOUSELEAVE {
                    state.pointer_left();
                    return None;
                }
                if state.hover != d2d::Hover::None && set_hand_cursor() {
                    return Some(1);
                }
                return None;
            }
            if msg != windows::Win32::UI::WindowsAndMessaging::WM_PAINT {
                return None;
            }
            let painted = paint_weak.upgrade().and_then(|state| {
                state
                    .try_borrow_mut()
                    .ok()
                    .map(|mut state| state.paint_frame(hwnd.cast()))
            });
            if painted.is_none() {
                validate_paint(hwnd.cast());
            }
            Some(0)
        },
    );
    {
        let mut state = state.borrow_mut();
        state.handlers.push(handler);
        if let Ok(hook) = paint_hook {
            state.paint_hook = Some(hook);
        }
        state.layout();
        // Hidden until the open motion has started, so it does not pop in
        // before the cards.
        state.interval.set_visible(false);
        state.alert.set_visible(false);
    }
    // Released before the first paint so the hook can borrow the state.
    // The open motion starts after the reveal. Starting it earlier lets the
    // cloaked paint finish the animation before the user can see it.
    crate::platform::gui::show_window(&state.borrow().window);
    {
        let mut state = state.borrow_mut();
        state.appear = 0.0;
        state.start_anim();
        state.start();
    }
    nwg::dispatch_thread_events();
    state.borrow_mut().cleanup();
    drop(state);
    drop(instance);
    Ok(())
}

struct PanelState {
    window: nwg::Window,
    interval: nwg::TextInput,
    alert: nwg::TextInput,
    notice: nwg::Notice,
    timer: nwg::Timer,
    anim: nwg::Timer,
    painter: Option<PanelPainter>,
    cards: Vec<CardView>,
    scroll_rows: usize,
    scroll_max: usize,
    toolbar: Toolbar,
    hover: d2d::Hover,
    leave_armed: bool,
    appear: f32,
    switch_shown: f32,
    autostart_on: bool,
    refresh_enabled: bool,
    status: String,
    anim_at: Instant,
    store: ConfigStore,
    interval_seconds: u32,
    low_percent: u8,
    tray_managed: bool,
    snapshot_sequence: Option<u64>,
    reading_cache: SharedReadingCache,
    reload_pending: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    queue: Arc<Mutex<VecDeque<Vec<Reading>>>>,
    handlers: Vec<nwg::EventHandler>,
    paint_hook: Option<nwg::RawEventHandler>,
    about: bool,
    page_blend: f32,
    closing: bool,
}

impl PanelState {
    fn on_event(&mut self, event: nwg::Event, data: nwg::EventData, handle: nwg::ControlHandle) {
        if handle == self.window.handle && event == nwg::Event::OnWindowClose {
            self.close();
        } else if handle == self.window.handle && event == nwg::Event::OnResize {
            self.layout();
            self.redraw();
        } else if handle == self.window.handle
            && event == nwg::Event::OnMousePress(nwg::MousePressEvent::MousePressLeftUp)
        {
            // Down and up both arrive as OnMousePress. Handling both toggles
            // the switch off and immediately back on.
            self.commit_interval();
            self.commit_alert();
            self.on_click();
        } else if handle == self.anim.handle && event == nwg::Event::OnTimerTick {
            self.step_anim();
        } else if handle == self.timer.handle && event == nwg::Event::OnTimerTick {
            if self.tray_managed {
                self.poll_snapshot();
            } else {
                self.request_refresh();
            }
        } else if event == nwg::Event::OnMouseWheel {
            if let nwg::EventData::OnMouseWheel(delta) = data {
                self.scroll_cards(delta);
            }
        } else if handle == self.notice.handle && event == nwg::Event::OnNotice {
            self.drain_readings();
            if self.reload_pending.swap(false, Ordering::AcqRel) {
                self.request_refresh();
            }
        } else if handle == self.interval.handle && event == nwg::Event::OnKeyEnter {
            self.commit_interval();
        } else if handle == self.alert.handle && event == nwg::Event::OnKeyEnter {
            self.commit_alert();
        }
    }

    fn pointer_moved(&mut self, hwnd: *mut std::ffi::c_void, lparam: isize) {
        self.arm_leave(hwnd);
        let scale = crate::platform::gui::ui_scale() as f32;
        let packed = lparam as u32;
        let x = (packed & 0xffff) as i16 as f32 / scale;
        let y = (packed >> 16) as i16 as f32 / scale;
        let next = self.hover_at(x, y);
        if next != self.hover {
            self.hover = next;
            self.redraw();
        }
    }

    fn pointer_left(&mut self) {
        self.leave_armed = false;
        if self.hover != d2d::Hover::None {
            self.hover = d2d::Hover::None;
            self.redraw();
        }
    }

    fn hover_at(&self, x: f32, y: f32) -> d2d::Hover {
        if self.toolbar.add.contains(x, y) {
            d2d::Hover::Add
        } else if self.toolbar.refresh.contains(x, y) && self.refresh_enabled {
            d2d::Hover::Refresh
        } else if self.toolbar.about.contains(x, y) {
            d2d::Hover::About
        } else if self.toolbar.switch.contains(x, y) {
            d2d::Hover::Switch
        } else if let Some(index) = self
            .cards
            .iter()
            .position(|card| card.rect.w > 0.0 && card.rect.contains(x, y))
        {
            d2d::Hover::Card(index)
        } else {
            d2d::Hover::None
        }
    }

    fn arm_leave(&mut self, raw_hwnd: *mut std::ffi::c_void) {
        if self.leave_armed {
            return;
        }
        let hwnd = windows::Win32::Foundation::HWND(raw_hwnd);
        let mut track = windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<
                windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT,
            >() as u32,
            dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: track is a local describing this window.
        let armed = unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut track).is_ok()
        };
        self.leave_armed = armed;
    }

    fn on_click(&mut self) {
        let Some((x, y)) = cursor_logical(&self.window) else {
            return;
        };
        if self.toolbar.add.contains(x, y) {
            self.launch_editor(None);
        } else if self.toolbar.refresh.contains(x, y) && self.refresh_enabled {
            self.request_refresh();
        } else if self.toolbar.about.contains(x, y) {
            self.launch_about();
        } else if self.toolbar.switch.contains(x, y) {
            self.toggle_autostart();
        } else if let Some(card) = self
            .cards
            .iter()
            .find(|card| card.rect.w > 0.0 && card.rect.contains(x, y))
        {
            let key = card.key.clone();
            self.launch_editor(Some(&key));
        }
    }

    fn layout(&mut self) {
        let (width, height) = self.logical_size();
        self.toolbar = toolbar_at(width);
        let field = self.toolbar.field;
        crate::place!(
            self.interval,
            field.x as i32,
            field.y as i32,
            field.w as u32,
            field.h as u32
        );
        let alert = self.toolbar.alert_field;
        if alert.w > 0.0 {
            crate::place!(
                self.alert,
                alert.x as i32,
                alert.y as i32,
                alert.w as u32,
                alert.h as u32
            );
        }
        let (visible, max_scroll) = card_layout(width, height, self.cards.len(), self.scroll_rows);
        self.scroll_rows = self.scroll_rows.min(max_scroll);
        self.scroll_max = max_scroll;
        for card in &mut self.cards {
            card.rect = Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            };
        }
        for (index, rect) in visible {
            if let Some(card) = self.cards.get_mut(index) {
                card.rect = rect;
            }
        }
    }

    fn logical_size(&self) -> (f32, f32) {
        let (width, height) = self.window.size();
        let scale = crate::platform::gui::ui_scale() as f32;
        (
            (width as f32 / scale).max(620.0),
            (height as f32 / scale).max(360.0),
        )
    }

    fn paint_frame(&mut self, raw_hwnd: *mut std::ffi::c_void) {
        let hwnd = windows::Win32::Foundation::HWND(raw_hwnd);
        let _dc = begin_paint(hwnd);
        let scale = crate::platform::gui::ui_scale() as f32;
        let cards = self
            .cards
            .iter()
            .filter(|card| card.rect.w > 0.0)
            .map(|card| CardScene {
                name: card.name.clone(),
                percent: card.percent.clone(),
                status: card.status.clone(),
                color: card.color,
                kind: card.kind.clone(),
                custom: card.custom.clone(),
                rect: card.rect,
            })
            .collect::<Vec<_>>();
        let (width, _) = self.logical_size();
        let scene = Scene {
            appear: self.appear,
            fade: (self.appear * (FLOAT_MS / FADE_MS)).clamp(0.0, 1.0),
            scale: (self.appear * (FLOAT_MS / SCALE_MS)).clamp(0.0, 1.0),
            switch: self.switch_shown,
            refresh_enabled: self.refresh_enabled,
            hover: self.hover,
            status: &self.status,
            status_rect: Rect {
                x: 18.0,
                y: 56.0,
                w: (width - 36.0).max(80.0),
                h: 18.0,
            },
            toolbar: self.toolbar,
            cards: &cards,
            page: self.page_blend,
            cover: false,
            about: if self.about {
                "版本 0.5.5\n通过 USB HID 只读查询无线设备电量。\n再点一次「关于」或点空白处返回。"
            } else {
                ""
            },
        };
        if let Some(painter) = self.painter.as_mut() {
            if let Err(error) = painter.paint(hwnd, scale * 96.0, &scene) {
                self.status = format!("绘制失败：{error}");
            }
        }
        end_paint(hwnd, _dc);
    }

    fn step_anim(&mut self) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.anim_at).as_secs_f32() * 1000.0;
        self.anim_at = now;
        let target = if self.autostart_on { 1.0 } else { 0.0 };
        self.appear = d2d::approach(self.appear, 1.0, dt, FLOAT_MS);
        self.switch_shown = d2d::approach(self.switch_shown, target, dt, SWITCH_MS);
        let faded = self.appear * (FLOAT_MS / FADE_MS);
        let page_target = if self.about { 1.0 } else { 0.0 };
        self.page_blend = d2d::approach(self.page_blend, page_target, dt, 280.0);
        let show_fields = !self.about && faded > 0.4;
        if show_fields && !self.interval.visible() {
            self.interval.set_visible(true);
            self.alert.set_visible(self.toolbar.alert_field.w > 0.0);
        }
        self.redraw();
        if self.appear >= 1.0
            && (self.switch_shown - target).abs() < 0.001
            && (self.page_blend - page_target).abs() < 0.001
        {
            self.anim.stop();
        }
    }

    fn start_anim(&mut self) {
        self.anim_at = Instant::now();
        self.anim.set_interval(16);
        self.anim.start();
    }

    fn redraw(&self) {
        let Some(raw) = self.window.handle.hwnd() else {
            return;
        };
        let hwnd = windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void);
        // SAFETY: hwnd is this panel. Erase is false so the class brush does not flash white.
        let invalidated = unsafe {
            windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false).as_bool()
        };
        if !invalidated {
            crate::diag!("刷新面板失败");
        }
    }

    fn set_status(&mut self, text: &str) {
        self.status = text.to_owned();
        self.redraw();
    }

    fn launch_editor(&mut self, key: Option<&str>) {
        let Ok(executable) = std::env::current_exe() else {
            self.set_status("无法定位程序自身路径。");
            return;
        };
        let mut command = std::process::Command::new(executable);
        command.arg("--editor");
        if let Some(key) = key {
            command.arg("--key").arg(key);
        }
        match command.spawn() {
            Ok(mut child) => {
                let reload = Arc::clone(&self.reload_pending);
                let sender = self.notice.sender();
                if std::thread::Builder::new()
                    .name("battery-tray-editor-wait".to_owned())
                    .spawn(move || {
                        if let Err(error) = child.wait() {
                            crate::diag!("等待设备窗口结束失败：{error}");
                        }
                        reload.store(true, Ordering::Release);
                        sender.notice();
                    })
                    .is_err()
                {
                    self.set_status("无法等待设备窗口关闭。");
                }
            }
            Err(error) => self.set_status(&format!("打开添加设备窗口失败：{error}")),
        }
    }

    fn launch_about(&mut self) {
        let Ok(executable) = std::env::current_exe() else {
            self.set_status("无法定位程序自身路径。");
            return;
        };
        if let Err(error) = std::process::Command::new(executable).arg("--about").spawn() {
            self.set_status(&format!("打开关于窗口失败：{error}"));
        }
    }

    fn start(&mut self) {
        if self.tray_managed {
            self.timer.set_interval(SUBSCRIBE_INTERVAL_MS);
            self.timer.start();
            self.poll_snapshot();
            if self.snapshot_sequence.is_none() {
                self.set_status("正在等待托盘首次刷新…");
            }
            if let Err(error) = snapshot::request(self.store.directory()) {
                self.set_status(&format!("请求托盘刷新失败：{error}"));
            }
        } else {
            self.timer
                .set_interval(self.interval_seconds.saturating_mul(1000));
            self.timer.start();
            self.request_refresh();
        }
    }

    fn poll_snapshot(&mut self) {
        let directory = self.store.directory();
        let Some(published) = snapshot::load(directory) else {
            if self.tray_managed
                && self.snapshot_sequence.is_some()
                && !snapshot::path(directory).exists()
            {
                self.fall_back_to_local();
            }
            return;
        };
        if !snapshot::is_fresh(&published, SNAPSHOT_MAX_AGE)
            || self.snapshot_sequence == Some(published.sequence)
        {
            return;
        }
        self.snapshot_sequence = Some(published.sequence);
        self.populate(&published.readings);
    }

    fn fall_back_to_local(&mut self) {
        self.tray_managed = false;
        self.timer
            .set_interval(self.interval_seconds.saturating_mul(1000));
        self.timer.start();
        self.set_status("托盘已退出，面板改为本地读取。");
        self.request_refresh();
    }

    fn request_refresh(&mut self) {
        if self.tray_managed {
            match snapshot::request(self.store.directory()) {
                Ok(()) => self.set_status("已通知托盘刷新…"),
                Err(error) => self.set_status(&format!("请求托盘刷新失败：{error}")),
            }
            self.poll_snapshot();
            return;
        }
        if self.closing || self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        self.refresh_enabled = false;
        self.set_status("正在读取设备…");
        let queue = Arc::clone(&self.queue);
        let busy = Arc::clone(&self.busy);
        let reading_cache = Arc::clone(&self.reading_cache);
        let sender = self.notice.sender();
        let store = self.store.clone();
        let started = super::task::spawn(busy, sender, move || {
            let profiles = crate::profiles::load_profiles(&store);
            let keys = enabled_profiles(&profiles)
                .into_iter()
                .map(|profile| profile.key)
                .collect::<Vec<_>>();
            let mut reader =
                BatteryReader::with_cache(WindowsHidBackend::new(), store, reading_cache);
            let readings = reader.read_all(Some(&keys));
            if let Ok(mut queue) = queue.lock() {
                queue.push_back(readings);
            }
        });
        if !started {
            self.refresh_enabled = true;
            self.set_status("无法启动后台读取任务，请稍后重试。");
        }
    }

    fn drain_readings(&mut self) {
        let results = self
            .queue
            .lock()
            .map(|mut queue| queue.drain(..).collect::<Vec<_>>())
            .unwrap_or_default();
        self.refresh_enabled = true;
        if results.is_empty() {
            self.redraw();
            return;
        }
        let mut latest = Vec::new();
        for readings in results {
            latest = readings;
        }
        self.populate(&latest);
    }

    fn populate(&mut self, readings: &[Reading]) {
        let profiles = crate::profiles::load_profiles(&self.store);
        self.cards.clear();
        for reading in readings.iter().take(MAX_CARDS) {
            let matched = profiles.iter().find(|profile| profile.key == reading.key);
            let custom = matched
                .filter(|profile| profile.icon == "custom")
                .map(|profile| profile.icon_path.clone())
                .unwrap_or_default();
            let kind = matched
                .filter(|profile| profile.icon != "custom")
                .map(|profile| profile.icon.clone())
                .unwrap_or_else(|| "device".to_owned());
            let percent = reading
                .percent
                .map(|value| format!("{value}%"))
                .unwrap_or_else(|| "-".to_owned());
            self.cards.push(CardView {
                key: reading.key.clone(),
                name: reading.name.clone(),
                percent,
                status: status_text(reading.status).to_owned(),
                color: crate::icon::percent_color(reading.percent),
                kind,
                custom,
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 0.0,
                    h: 0.0,
                },
            });
        }
        self.layout();
        if readings.is_empty() {
            self.set_status("没有启用的设备，点“新增”添加设备。");
        } else {
            self.set_status("");
        }
    }

    fn toggle_autostart(&mut self) {
        let enable = !self.autostart_on;
        match shell::set_autostart(enable) {
            Ok(message) => {
                self.autostart_on = enable;
                self.set_status(&message);
                self.start_anim();
            }
            Err(error) => self.set_status(&format!("设置开机自启失败：{error}")),
        }
    }

    fn commit_interval(&mut self) {
        let typed = self.interval.text();
        let shown = minutes_from(self.interval_seconds).to_string();
        if typed.trim() == shown {
            return;
        }
        let Some(minutes) = typed
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|value| (1..=30).contains(value))
        else {
            self.interval.set_text(&shown);
            self.set_status("请填写 1 到 30 的整数分钟。");
            return;
        };
        let seconds = minutes.saturating_mul(60);
        match self.store.set_interval(seconds) {
            Ok(value) => {
                self.interval_seconds = value;
                self.interval.set_text(&minutes_from(value).to_string());
                if !self.tray_managed {
                    self.timer.set_interval(value.saturating_mul(1000));
                    self.timer.start();
                }
                self.set_status("刷新间隔已保存。");
            }
            Err(error) => self.set_status(&format!("保存刷新间隔失败：{error}")),
        }
    }

    /// Saves the low-battery percent. `0` turns the reminder off.
    fn commit_alert(&mut self) {
        let typed = self.alert.text();
        let shown = self.low_percent.to_string();
        if typed.trim() == shown {
            return;
        }
        let Some(percent) = typed
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|value| *value <= 100)
        else {
            self.alert.set_text(&shown);
            self.set_status("请填写 0 到 100。0 表示关闭提醒。");
            return;
        };
        match self.store.set_low_percent(percent) {
            Ok(value) => {
                self.low_percent = value;
                self.alert.set_text(&value.to_string());
                let message = if value == 0 {
                    "已关闭低电量提醒。"
                } else {
                    "低电量提醒已保存。低于该值时通知一次。"
                };
                self.set_status(message);
            }
            Err(error) => self.set_status(&format!("保存低电量提醒失败：{error}")),
        }
    }

    fn scroll_cards(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let notches = delta / WHEEL_STEP;
        let steps = if notches == 0 {
            delta.signum()
        } else {
            notches
        };
        let before = self.scroll_rows;
        let distance = steps.unsigned_abs() as usize;
        if steps > 0 {
            self.scroll_rows = self.scroll_rows.saturating_sub(distance);
        } else {
            self.scroll_rows = self.scroll_rows.saturating_add(distance);
        }
        self.scroll_rows = self.scroll_rows.min(self.scroll_max);
        if self.scroll_rows != before {
            self.layout();
            self.redraw();
        }
    }

    fn close(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.timer.stop();
        self.anim.stop();
        nwg::stop_thread_dispatch();
    }

    fn cleanup(&mut self) {
        self.timer.stop();
        self.anim.stop();
        // Drop the render target while the window still exists.
        self.painter = None;
        if let Some(hook) = self.paint_hook.take() {
            if let Err(error) = nwg::unbind_raw_event_handler(&hook) {
                crate::diag!("解除面板绘制钩子失败：{error}");
            }
        }
        for handler in self.handlers.drain(..) {
            nwg::unbind_event_handler(&handler);
        }
    }

}

impl Drop for PanelState {
    fn drop(&mut self) {
        if !self.closing {
            self.cleanup();
        }
    }
}

fn toolbar_at(width: f32) -> Toolbar {
    let y = 16.0;
    let h = 32.0;
    let about = Rect {
        x: width - 18.0 - 64.0,
        y,
        w: 64.0,
        h,
    };
    let switch = Rect {
        x: about.x - 10.0 - 118.0,
        y,
        w: 118.0,
        h,
    };
    let unit = Rect {
        x: switch.x - 8.0 - 36.0,
        y,
        w: 36.0,
        h,
    };
    let field = Rect {
        x: unit.x - 4.0 - 48.0,
        y: y + 2.0,
        w: 48.0,
        h: 28.0,
    };
    let label = Rect {
        x: field.x - 6.0 - 36.0,
        y,
        w: 36.0,
        h,
    };
    // The reminder field sits left of the interval group. A narrow window
    // hides it rather than covering the refresh button; the saved value remains.
    let alert_unit = Rect {
        x: label.x - 8.0 - 16.0,
        y,
        w: 16.0,
        h,
    };
    let alert_field = Rect {
        x: alert_unit.x - 4.0 - 40.0,
        y: y + 2.0,
        w: 40.0,
        h: 28.0,
    };
    let alert_label = Rect {
        x: alert_field.x - 6.0 - 36.0,
        y,
        w: 36.0,
        h,
    };
    // The reminder is per device now. The old global field stays off screen.
    let fits = false;
    let hidden = Rect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };
    Toolbar {
        add: Rect {
            x: 18.0,
            y,
            w: 72.0,
            h,
        },
        refresh: Rect {
            x: 98.0,
            y,
            w: 72.0,
            h,
        },
        about,
        switch,
        label,
        field,
        unit,
        alert_label: if fits { alert_label } else { hidden },
        alert_field: if fits { alert_field } else { hidden },
        alert_unit: if fits { alert_unit } else { hidden },
    }
}

fn card_layout(
    width: f32,
    height: f32,
    count: usize,
    scroll: usize,
) -> (Vec<(usize, Rect)>, usize) {
    let gap = 16.0;
    let card_h = 220.0;
    let content_w = (width - 36.0).max(220.0);
    let columns: usize = if content_w < 520.0 { 1 } else { 2 };
    let card_w = (content_w - gap * (columns.saturating_sub(1) as f32)) / columns as f32;
    let top = 16.0 + 32.0 + 8.0 + 18.0 + 12.0;
    let available = (height - top - 16.0).max(card_h);
    let visible_rows = ((available + gap) / (card_h + gap)).max(1.0) as usize;
    let rows = count.div_ceil(columns);
    let max_scroll = rows.saturating_sub(visible_rows);
    let scroll = scroll.min(max_scroll);
    let mut visible = Vec::new();
    for index in 0..count {
        let row = index / columns;
        if row < scroll || row >= scroll + visible_rows {
            continue;
        }
        let col = index % columns;
        visible.push((
            index,
            Rect {
                x: 18.0 + col as f32 * (card_w + gap),
                y: top + (row - scroll) as f32 * (card_h + gap),
                w: card_w,
                h: card_h,
            },
        ));
    }
    (visible, max_scroll)
}

fn minutes_from(seconds: u32) -> u32 {
    (seconds / 60).clamp(1, 30)
}

fn set_hand_cursor() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{LoadCursorW, SetCursor, IDC_HAND};
    // SAFETY: IDC_HAND is a system cursor; no module handle is required.
    let Ok(cursor) = (unsafe { LoadCursorW(None, IDC_HAND) }) else {
        return false;
    };
    // SAFETY: the cursor remains valid for the process lifetime.
    let _previous = unsafe { SetCursor(cursor) };
    true
}

fn cursor_logical(window: &nwg::Window) -> Option<(f32, f32)> {
    let raw = window.handle.hwnd()?;
    let hwnd = windows::Win32::Foundation::HWND(raw as *mut std::ffi::c_void);
    let mut point = windows::Win32::Foundation::POINT::default();
    // SAFETY: point is a local; hwnd is the panel window.
    unsafe {
        if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point).is_err() {
            return None;
        }
        if !windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point).as_bool() {
            return None;
        }
    }
    let scale = crate::platform::gui::ui_scale() as f32;
    Some((point.x as f32 / scale, point.y as f32 / scale))
}

struct PaintGuard {
    paint: windows::Win32::Graphics::Gdi::PAINTSTRUCT,
}

fn begin_paint(hwnd: windows::Win32::Foundation::HWND) -> PaintGuard {
    let mut paint = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
    // SAFETY: paint is a local; BeginPaint validates the update region.
    unsafe {
        windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut paint);
    }
    PaintGuard { paint }
}

fn end_paint(hwnd: windows::Win32::Foundation::HWND, guard: PaintGuard) {
    // SAFETY: pairs with begin_paint on the same HWND.
    let ended = unsafe { windows::Win32::Graphics::Gdi::EndPaint(hwnd, &guard.paint).as_bool() };
    if !ended {
        crate::diag!("结束面板绘制失败");
    }
}

fn validate_paint(raw_hwnd: *mut std::ffi::c_void) {
    let hwnd = windows::Win32::Foundation::HWND(raw_hwnd);
    let guard = begin_paint(hwnd);
    end_paint(hwnd, guard);
}

#[cfg(test)]
mod tests {
    use super::{card_layout, toolbar_at};

    #[test]
    fn toolbar_keeps_the_field_between_the_label_and_the_unit() {
        let bar = toolbar_at(840.0);
        assert!(bar.label.x < bar.field.x);
        assert!(bar.field.x + bar.field.w <= bar.unit.x);
        assert!(bar.switch.x + bar.switch.w <= bar.about.x);
        assert!(bar.add.x < bar.refresh.x);
    }

    #[test]
    fn cards_share_rows_and_scroll_hides_the_rest() {
        let (visible, max_scroll) = card_layout(840.0, 530.0, 8, 0);
        assert!(visible.len() < 8 || max_scroll == 0);
        assert!(visible.iter().all(|(_, rect)| rect.w >= 220.0));
    }
}
