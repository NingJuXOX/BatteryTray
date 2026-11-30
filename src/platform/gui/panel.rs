#![allow(deprecated)]

use super::{init_gui, status_text, Toggle};
use crate::battery::{BatteryReader, SharedReadingCache};
use crate::config::{ConfigStore, INTERVAL_CHOICES};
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
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum number of device cards the panel can show. Matches the number of
/// devices a config file may hold, so no enabled device is left out; when the
/// grid does not fit the window the cards scroll with the mouse wheel.
const MAX_CARDS: usize = crate::profiles::MAX_PROFILES;
/// Wheel notch reported by Windows; one notch scrolls one card row.
const WHEEL_STEP: i32 = 120;
/// How often an open panel checks the tray's published snapshot.
const SUBSCRIBE_INTERVAL_MS: u32 = 1500;
/// Older snapshots are ignored (for example left over after a tray crash).
const SNAPSHOT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(2 * 3600);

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
    let mut refresh = nwg::Button::default();
    nwg::Button::builder()
        .text(&crate::platform::gui::theme::ghost_text("刷新"))
        .parent(&window)
        .build(&mut refresh)?;
    let mut add = nwg::Button::default();
    nwg::Button::builder()
        .text(&crate::platform::gui::theme::primary_text("新增"))
        .parent(&window)
        .build(&mut add)?;
    let mut about = nwg::Button::default();
    nwg::Button::builder()
        .text(&crate::platform::gui::theme::ghost_text("关于"))
        .parent(&window)
        .build(&mut about)?;
    let mut interval_label = nwg::Label::default();
    nwg::Label::builder()
        .text("间隔")
        .parent(&window)
        .build(&mut interval_label)?;
    let labels: Vec<String> = INTERVAL_CHOICES
        .iter()
        .map(|(_, label)| (*label).to_owned())
        .collect();
    let mut interval = nwg::ComboBox::default();
    nwg::ComboBox::builder()
        .parent(&window)
        .collection(labels)
        .build(&mut interval)?;
    let autostart_on = shell::autostart_state() == shell::AutostartState::Enabled;
    let autostart = Toggle::build(&window, "开机自启", autostart_on)?;
    let mut status = nwg::Label::default();
    nwg::Label::builder()
        .text("")
        .parent(&window)
        .build(&mut status)?;
    let mut cards = Vec::with_capacity(MAX_CARDS);
    for _ in 0..MAX_CARDS {
        let mut card = nwg::Button::default();
        nwg::Button::builder()
            .text("")
            .parent(&window)
            .build(&mut card)?;
        card.set_visible(false);
        cards.push(card);
    }
    let mut notice = nwg::Notice::default();
    nwg::Notice::builder().parent(&window).build(&mut notice)?;
    let mut timer = nwg::Timer::default();
    nwg::Timer::builder()
        .parent(&window)
        .interval(60_000)
        .stopped(true)
        .build(&mut timer)?;
    let tray_managed = NamedMutex::exists(TRAY_MUTEX_NAME);
    let store = ConfigStore::from_env();
    let interval_seconds = store
        .load()
        .get("interval")
        .and_then(|value| value.as_u64())
        .unwrap_or(60)
        .clamp(30, 1800) as u32;
    let initial_index = INTERVAL_CHOICES
        .iter()
        .position(|(seconds, _)| *seconds == interval_seconds)
        .unwrap_or(1);
    interval.set_selection(Some(initial_index));
    let state = Rc::new(RefCell::new(PanelState {
        window,
        refresh,
        add,
        about,
        interval_label,
        interval,
        autostart,
        status,
        cards,
        card_keys: vec![None; MAX_CARDS],
        card_active: vec![false; MAX_CARDS],
        scroll_rows: 0,
        notice,
        timer,
        store,
        interval_seconds,
        tray_managed,
        snapshot_sequence: None,
        busy: Arc::new(AtomicBool::new(false)),
        reload_pending: Arc::new(AtomicBool::new(false)),
        queue: Arc::new(Mutex::new(VecDeque::new())),
        reading_cache: SharedReadingCache::default(),
        handlers: Vec::new(),
        closing: false,
    }));
    {
        let weak: Weak<RefCell<PanelState>> = Rc::downgrade(&state);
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
        state.borrow_mut().handlers.push(handler);
    }
    {
        let state_ref = state.borrow();
        let interval = if tray_managed {
            SUBSCRIBE_INTERVAL_MS
        } else {
            interval_seconds.saturating_mul(1000)
        };
        state_ref.timer.set_interval(interval);
        state_ref.timer.start();
    }
    state.borrow_mut().apply_layout();
    state.borrow_mut().start();
    // Shown only after the cards exist and the theme has been applied, so the
    // first paint is the finished window instead of controls appearing one by one.
    crate::platform::gui::show_window(&state.borrow().window);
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

struct PanelState {
    window: nwg::Window,
    refresh: nwg::Button,
    add: nwg::Button,
    about: nwg::Button,
    interval_label: nwg::Label,
    interval: nwg::ComboBox<String>,
    autostart: Toggle,
    status: nwg::Label,
    cards: Vec<nwg::Button>,
    card_keys: Vec<Option<String>>,
    // Whether a slot currently carries a reading; layout decides visibility so
    // that scrolling and the "no device" case cannot fight over `set_visible`.
    card_active: Vec<bool>,
    scroll_rows: usize,
    notice: nwg::Notice,
    timer: nwg::Timer,
    // Kept alive so the layouts stay bound to the window for its lifetime.
    store: ConfigStore,
    interval_seconds: u32,
    tray_managed: bool,
    snapshot_sequence: Option<u64>,
    busy: Arc<AtomicBool>,
    reload_pending: Arc<AtomicBool>,
    queue: Arc<Mutex<VecDeque<Vec<Reading>>>>,
    reading_cache: SharedReadingCache,
    handlers: Vec<nwg::EventHandler>,
    closing: bool,
}

impl PanelState {
    /// Single source of geometry for the panel: toolbar, a responsive grid of
    /// device cards and a compact hint on the toolbar. Re-run on every resize.
    fn apply_layout(&mut self) {
        let (width, _) = self.window.size();
        let scale = crate::platform::gui::ui_scale();
        let width = (width as f64 / scale).round() as u32;
        let width = width.max(620);
        let pad = 18_u32;

        let y = 16_i32;
        let tool_h = 32_i32;
        crate::place!(self.add, pad as i32, y, 88, tool_h as u32);
        crate::place!(self.refresh, pad as i32 + 88 + 8, y, 72, tool_h as u32);
        // Settings sit on the right. The status line is its own row, so it no
        // longer competes with the buttons for the leftover gap.
        let about_w = 64_i32;
        let about_x = width as i32 - pad as i32 - about_w;
        crate::place!(self.about, about_x, y, about_w, tool_h as u32);
        let auto_w = 112_i32;
        let auto_x = about_x - 12 - auto_w;
        crate::place!(self.autostart.button, auto_x, y + 3, auto_w, 26);
        let combo_w = 108_i32;
        let combo_x = auto_x - 12 - combo_w;
        // Combo box height reserves the dropdown area; a short value makes the
        // interval list impossible to open.
        crate::place!(self.interval, combo_x, y, combo_w, 240);
        crate::place!(self.interval_label, combo_x - 8 - 40, y + 5, 40, 22);
        crate::place!(self.status, pad as i32, y + tool_h + 8, width - pad * 2, 18);

        self.layout_cards();
        crate::platform::gui::theme::polish(&self.window);
    }

    /// Places the cards in a grid and shows only the rows the window can hold;
    /// devices past that stay reachable by scrolling the wheel.
    fn layout_cards(&mut self) {
        let (width, height) = self.window.size();
        let scale = crate::platform::gui::ui_scale();
        let width = ((width as f64 / scale).round() as u32).max(620);
        let height = (height as f64 / scale).round() as u32;
        let pad = 18_u32;
        let content_w = width.saturating_sub(pad * 2);
        let gap = 14_u32;
        let card_h = 100_u32;
        let min_card_w = 220_u32;
        let columns = ((content_w + gap) / (min_card_w + gap)).clamp(1, 4);
        let card_w = content_w.saturating_sub(gap * (columns - 1)) / columns;
        // Toolbar (16 + 32) plus the status row (8 + 18) plus a gap.
        let top = 16 + 32 + 8 + 18 + 12;
        let available = height.saturating_sub(top + pad);
        let rows_visible = ((available + gap) / (card_h + gap)).max(1);
        let max_scroll = self
            .rows_used(columns)
            .saturating_sub(rows_visible as usize);
        self.scroll_rows = self.scroll_rows.min(max_scroll);
        for (index, card) in self.cards.iter().enumerate() {
            let column = (index % columns as usize) as u32;
            let row = index / columns as usize;
            let offset = row.saturating_sub(self.scroll_rows) as u32;
            let card_x = pad + column * (card_w + gap);
            let card_y = top + offset * (card_h + gap);
            crate::place!(card, card_x as i32, card_y as i32, card_w, card_h);
            let filled = self.card_active.get(index).copied().unwrap_or(false);
            card.set_visible(
                filled && row >= self.scroll_rows && row < self.scroll_rows + rows_visible as usize,
            );
        }
    }

    /// Number of grid rows needed for the slots that currently hold a reading.
    fn rows_used(&self, columns: u32) -> usize {
        let columns = columns.max(1) as usize;
        self.card_active
            .iter()
            .rposition(|active| *active)
            .map_or(0, |index| index / columns + 1)
    }

    /// Scrolls the card grid by whole rows. Windows reports a positive delta
    /// when the wheel turns away from the user, which reveals earlier devices.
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
        if self.scroll_rows != before {
            self.layout_cards();
        }
    }

    fn on_event(&mut self, event: nwg::Event, data: nwg::EventData, handle: nwg::ControlHandle) {
        if event == nwg::Event::OnMouseWheel {
            if let nwg::EventData::OnMouseWheel(delta) = data {
                self.scroll_cards(delta);
            }
        } else if handle == self.notice.handle && event == nwg::Event::OnNotice {
            self.drain_readings();
            if self.reload_pending.swap(false, Ordering::AcqRel) {
                self.request_refresh();
            }
        } else if handle == self.refresh.handle && event == nwg::Event::OnButtonClick {
            self.request_refresh();
        } else if handle == self.add.handle && event == nwg::Event::OnButtonClick {
            self.launch_editor(None);
        } else if handle == self.about.handle && event == nwg::Event::OnButtonClick {
            self.launch_about();
        } else if handle == self.autostart.button.handle && event == nwg::Event::OnButtonClick {
            self.toggle_autostart();
        } else if handle == self.interval.handle && event == nwg::Event::OnComboxBoxSelection {
            self.change_interval();
        } else if handle == self.timer.handle && event == nwg::Event::OnTimerTick {
            if self.tray_managed {
                self.poll_snapshot();
            } else {
                self.request_refresh();
            }
        } else if handle == self.window.handle && event == nwg::Event::OnResize {
            self.apply_layout();
        } else if handle == self.window.handle && event == nwg::Event::OnWindowClose {
            self.close();
        } else if event == nwg::Event::OnButtonClick {
            for (index, card) in self.cards.iter().enumerate() {
                if card.handle == handle {
                    let key = self.card_keys.get(index).cloned().flatten();
                    if let Some(key) = key {
                        self.launch_editor(Some(&key));
                    }
                    return;
                }
            }
        }
    }

    /// Opens the add/settings window and refreshes the cards once it closes.
    fn launch_editor(&mut self, key: Option<&str>) {
        let Ok(executable) = std::env::current_exe() else {
            self.status.set_text("无法定位程序自身路径。");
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
                std::thread::Builder::new()
                    .name("battery-tray-editor-wait".to_owned())
                    .spawn(move || {
                        _ = child.wait();
                        reload.store(true, Ordering::Release);
                        sender.notice();
                    })
                    .ok();
            }
            Err(error) => self
                .status
                .set_text(&format!("打开添加设备窗口失败：{error}")),
        }
    }

    /// Opens the about window; it reads the same icon resource as this panel.
    fn launch_about(&mut self) {
        let Ok(executable) = std::env::current_exe() else {
            self.status.set_text("无法定位程序自身路径。");
            return;
        };
        if let Err(error) = std::process::Command::new(executable)
            .arg("--about")
            .spawn()
        {
            self.status.set_text(&format!("打开关于窗口失败：{error}"));
        }
    }

    /// Initial load: either ask the tray for its snapshot, or read HID locally.
    fn start(&mut self) {
        if self.tray_managed {
            self.poll_snapshot();
            if self.snapshot_sequence.is_none() {
                self.status.set_text("正在等待托盘首次刷新…");
            }
            if let Err(error) = snapshot::request(self.store.directory()) {
                self.status.set_text(&format!("请求托盘刷新失败：{error}"));
            }
        } else {
            self.request_refresh();
        }
    }

    /// Applies a newly published snapshot, if it changed since the last tick.
    fn poll_snapshot(&mut self) {
        let directory = self.store.directory();
        let Some(published) = snapshot::load(directory) else {
            // A tray that exits removes its snapshot. Panels that had already
            // received one fall back to reading locally instead of freezing.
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
        self.status.set_text("托盘已退出，面板改为本地读取。");
        self.request_refresh();
    }

    fn request_refresh(&mut self) {
        if self.tray_managed {
            // The tray owns the HID handles; a manual refresh is a request,
            // answered by the tray's 500 ms poller.
            match snapshot::request(self.store.directory()) {
                Ok(()) => self.status.set_text("已通知托盘刷新…"),
                Err(error) => self.status.set_text(&format!("请求托盘刷新失败：{error}")),
            }
            self.poll_snapshot();
            return;
        }
        if self.closing || self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        self.refresh.set_enabled(false);
        self.status.set_text("正在读取设备…");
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
            self.refresh.set_enabled(true);
            self.status.set_text("无法启动后台读取任务，请稍后重试。");
        }
    }

    fn drain_readings(&mut self) {
        let results = self
            .queue
            .lock()
            .map(|mut queue| queue.drain(..).collect::<Vec<_>>())
            .unwrap_or_default();
        if results.is_empty() {
            self.refresh.set_enabled(true);
            return;
        }
        let mut latest = Vec::new();
        for readings in results {
            latest = readings;
        }
        self.populate(&latest);
        self.refresh.set_enabled(true);
    }

    fn populate(&mut self, readings: &[Reading]) {
        let profiles = crate::profiles::load_profiles(&self.store);
        for (index, card) in self.cards.iter().enumerate() {
            if let Some(reading) = readings.get(index) {
                let percent = reading
                    .percent
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "-".to_owned());
                // Same glyph kind as the tray icon; custom images fall back to
                // the generic device silhouette for now.
                let kind = profiles
                    .iter()
                    .find(|profile| profile.key == reading.key)
                    .map(|profile| {
                        if profile.icon == "custom" {
                            "device"
                        } else {
                            profile.icon.as_str()
                        }
                    })
                    .unwrap_or("device");
                // Four newline-separated fields read by theme::draw_card.
                let text = format!(
                    "{}\n{}\n{}\n{}",
                    reading.name,
                    percent,
                    status_text(reading.status),
                    kind
                );
                card.set_text(&text);
                if let Some(slot) = self.card_keys.get_mut(index) {
                    *slot = Some(reading.key.clone());
                }
                if let Some(active) = self.card_active.get_mut(index) {
                    *active = true;
                }
            } else {
                if let Some(slot) = self.card_keys.get_mut(index) {
                    *slot = None;
                }
                if let Some(active) = self.card_active.get_mut(index) {
                    *active = false;
                }
            }
        }
        self.layout_cards();
        // The old "已读取 X/Y 台设备" bottom line is intentionally gone; this
        // toolbar hint only carries transient messages.
        self.status.set_text(if readings.is_empty() {
            "没有启用的设备，点“新增”添加设备。"
        } else {
            ""
        });
    }

    fn toggle_autostart(&mut self) {
        let enable = self.autostart.flip();
        match shell::set_autostart(enable) {
            Ok(message) => self.status.set_text(&message),
            Err(error) => {
                self.status.set_text(&format!("设置开机自启失败：{error}"));
                self.autostart.set(!enable);
            }
        }
    }

    fn change_interval(&mut self) {
        let Some(index) = self.interval.selection() else {
            return;
        };
        let Some((seconds, _)) = INTERVAL_CHOICES.get(index) else {
            return;
        };
        match self.store.set_interval(*seconds) {
            Ok(value) => {
                self.interval_seconds = value;
                if !self.tray_managed {
                    self.timer.set_interval(value.saturating_mul(1000));
                    self.timer.start();
                }
                self.status.set_text("刷新间隔已保存。");
            }
            Err(error) => self.status.set_text(&format!("保存刷新间隔失败：{error}")),
        }
    }

    fn close(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.timer.stop();
        nwg::stop_thread_dispatch();
    }

    fn cleanup(&mut self) {
        self.timer.stop();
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
