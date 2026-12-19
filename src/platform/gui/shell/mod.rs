//! Studio window drawn with ningora.
//!
//! All three pages render from the typed PanelState through a declarative
//! ningora Ui. Theme is local; there is no theme operation.

use super::studio::{CandidateState, Command, DeviceDraft, DevicePatch, OpenTarget, PanelState, Receipt, Session};
use super::update;
use crate::error::{BatteryTrayError, Result};
#[cfg(not(test))]
use crate::platform::sync::{NamedMutex, TRAY_MUTEX_NAME};
use crate::platform::system::PANEL_TITLE;
use ningora::anim::{Indicator, TrackId, CH_HOVER, CH_LIGHT, CH_PRESS, CH_REVEAL, HOVER, PRESS, REVEAL, THEME_ID};
use ningora::clipboard;
use ningora::frame::{self, Scene};
use ningora::geom::{mix, Rect};
use ningora::interact::{Glyph, Hot, HotKind, Role, Visual};
use ningora::paint::{self, Fonts};
use ningora::theme::{Theme, ThemeMode, ACCENTS};
use ningora::widgets;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};

use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONQUESTION, MB_YESNO};

mod connect;
mod devices;
#[cfg(test)]
mod live_uia;
mod settings;

const CLASS_NAME: &str = "BatteryTrayStudioKit";
const HEADER: f32 = 96.0;
const RAIL_W: f32 = 92.0;
const NAV_DEVICES: u32 = 1;
const NAV_SETTINGS: u32 = 2;
const NAV_CONNECT: u32 = 3;
// Host-owned semantic IDs live outside the hashed IDs produced by the
// declarative runtime for page nodes. Keys below are their stable UIA IDs.
const A11Y_NAV_BASE: u64 = 0xFFFF_0000_0000_0001;
const A11Y_NAV: [(u32, &str, &str, &str); 3] = [
    (NAV_DEVICES, "nav-devices", "devices", "切换到设备页"),
    (NAV_CONNECT, "nav-connect", "connect", "切换到接入页"),
    (NAV_SETTINGS, "nav-settings", "settings", "切换到设置页"),
];
// Stable host-owned modal nodes. Only the dialog subtree is published while
// modal; its action IDs still route through Shell::activate.
const A11Y_DIALOG_ROOT: u64 = 0xFFFF_0000_0000_0100;
const A11Y_DIALOG_CONFIRM: u64 = A11Y_DIALOG_ROOT + 1;
const A11Y_DIALOG_CANCEL: u64 = A11Y_DIALOG_ROOT + 2;
const A11Y_DIALOG_EXTRA: u64 = A11Y_DIALOG_ROOT + 3;
/// Host-painted transient toast, published only while it is visibly shown.
const A11Y_STATUS: u64 = 0xFFFF_0000_0000_0200;
const ID_REFRESH: u32 = 10;
const ID_ADD: u32 = 11;
const ID_INTERVAL: u32 = 220;
const ID_INTERVAL_APPLY: u32 = 221;
const ID_LOW: u32 = 222;
const ID_LOW_APPLY: u32 = 223;
const ID_AUTOSTART: u32 = 224;
const ID_NOTIFY: u32 = 225;
const ID_OPEN_PROJECT: u32 = 230;
const ID_OPEN_LOG: u32 = 231;
const ID_UPDATE: u32 = 232;
const ID_OPEN_RELEASE: u32 = 233;
const ID_UPDATE_OK: u32 = 234;
const ID_UPDATE_CANCEL: u32 = 235;
const ID_UPDATE_PLATE: u32 = 236;
const ID_METHOD_AI: u32 = 300;
const ID_METHOD_JSON: u32 = 301;
const ID_SCAN: u32 = 310;
const ID_NEXT: u32 = 311;
const ID_BACK: u32 = 312;

const ID_TEST: u32 = 331;
const ID_PROMPT: u32 = 332;
const ID_SAVE: u32 = 333;
const ID_DELETE: u32 = 334;
const ID_PICK: u32 = 335;
const ID_PICK_TRAY: u32 = 336;
const ID_SAVE_CANCEL: u32 = 345;
const ID_SAVE_RETRY: u32 = 346;
const ID_SAVE_FORCE: u32 = 347;
const ID_NAME: u32 = 350;
const ID_FORM_ENABLED: u32 = 360;
const ID_FORM_TRAY: u32 = 361;
const ID_FORM_NOTIFY: u32 = 362;
// Reserve 24 consecutive actions for candidates, above the wizard buttons.
const ID_CANDIDATE: u32 = 400;
const ID_ICON: u32 = 340;
const ID_ICON_TRAY: u32 = 380;
const TOAST_ID: u32 = 900;
const UPDATE_DIALOG_ID: u32 = 950;
// Card actions grow by ten per device and must stay above all fixed actions.
const ID_CARD: u32 = 1000;
const ID_THEME: u32 = 200;
const ID_ACCENT: u32 = 210;
const ID_ACCENT_HEX: u32 = 216;
const ID_PROTOCOL: u32 = 370;

struct Card {
    key: String,
    name: String,
    icon: String,
    enabled: bool,
    tray: bool,
    percent: Option<u8>,
    charging: bool,
    art: String,
    tray_icon: String,
    tray_art: String,
}

/// Which modal overlay is on screen: one slot, two specs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Update,
    SaveUnread,
}

enum Pending {
    None,
    PickIcon {
        tray: bool,
    },
    Delete,
    Open(OpenTarget),
    ReplaceExe {
        path: String,
        digest: [u8; 32],
        size: u64,
    },
    /// Args of a save whose test-read gate is still unresolved.
    SaveAfterTest(DeviceDraft),
}

pub(crate) struct Shell {
    session: Session,
    hwnd: isize,
    theme: Theme,
    accent_text: String,
    anim: ningora::anim::AnimationManager,
    indicator: Indicator,
    marker_ready: bool,
    cards: Vec<Card>,
    summary: String,
    version: String,
    sequence: u64,
    published_ms: i64,
    stale: bool,
    interval: u64,
    low: u64,
    autostart: String,
    notify: bool,
    notify_devices: std::collections::HashMap<String, bool>,

    notify_form: bool,
    update_hint: String,
    update_new: bool,
    dialog: Option<DialogKind>,
    update_tag: String,
    update_asset: String,
    update_digest: String,
    update_size: u64,
    update_body: String,
    interval_text: String,
    low_text: String,
    name: String,
    /// 名字是程序自动填的（候选设备名或 JSON 的 name），用户手动改过后为 false。
    name_auto: bool,
    icon: String,
    icon_path: String,
    tray_icon: String,
    tray_icon_path: String,
    enabled: bool,
    tray: bool,
    device_low: String,
    evidence: String,
    expected: String,
    driver: String,
    protocol: String,
    method: String,
    step: u8,
    candidates: Vec<CandidateState>,
    pick: usize,
    job: Option<u64>,
    proved: bool,
    loaded_focus: String,
    hits: Vec<Hot>,
    hover: u32,
    press: u32,
    pointer: (f32, f32),
    settings_ui: ningora::ui::Ui<settings::UiMessage>,
    settings_press: bool,
    devices_ui: ningora::ui::Ui<settings::UiMessage>,
    devices_press: bool,
    connect_ui: ningora::ui::Ui<settings::UiMessage>,
    connect_press: bool,
    /// Page runtime nodes followed by host-owned rail/dialog semantics.
    accessibility_nodes: Vec<ningora::ui::AccessibilityNode>,
    /// UIA focus can land on the host-painted rail without stealing focus
    /// from a page control; it also draws the same ring as keyboard focus.
    nav_focus: Option<u32>,
    /// Focus is trapped inside the host-painted modal and drawn on its button.
    dialog_focus: Option<u32>,
    toast: String,
    toast_until: Instant,
    pending: Pending,
    dpi: u32,
    cache_path: PathBuf,
    caption_bg: Option<[u8; 3]>,
    caption_ink: Option<[u8; 3]>,
    caption_dark: bool,
    idle_snapshot: PanelState,
    last_rect: Rect,
    probe: Option<Probe>,
}

pub(crate) fn run(session: Session) -> Result<()> {
    frame::run_scene(Box::new(Shell::new(session))).map_err(BatteryTrayError::Gui)
}

/// Closes the window once the tray process is gone. The panel is a separate
/// process and learns nothing from the tray's own exit; the tray holds
/// TRAY_MUTEX_NAME for its whole life, so the named object vanishes when that
/// handle dies and a panel left open after the tray exits closes with it.
#[cfg(not(test))]
fn watch_tray_liveness() {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(500));
        if !NamedMutex::exists(TRAY_MUTEX_NAME) {
            std::process::exit(0);
        }
    });
}

impl Shell {
    fn new(session: Session) -> Self {
        let cache_path = session.directory().join("ui-cache.json");
        let (mode, accent) = load_theme(&cache_path);
        let mut theme = Theme::new(true);
        theme.mode = mode;
        theme.accent = accent;
        let mut anim = ningora::anim::AnimationManager::new();
        theme.snap(&mut anim);
        let page = session.page().to_owned();
        let mut shell = Self {
            session,
            hwnd: 0,
            theme,
            accent_text: hex_color(accent),
            anim,
            indicator: Indicator::new(),
            marker_ready: false,
            cards: Vec::new(),
            summary: String::new(),
            version: String::new(),
            sequence: 0,
            published_ms: 0,
            stale: false,
            interval: 60,
            low: 20,
            autostart: String::new(),
            notify: true,
            notify_devices: std::collections::HashMap::new(),

            notify_form: true,
            update_hint: String::new(),
            update_new: false,
            dialog: None,
            update_tag: String::new(),
            update_asset: String::new(),
            update_digest: String::new(),
            update_size: 0,
            update_body: String::new(),
            interval_text: "60".to_owned(),
            low_text: "20".to_owned(),
            name: String::new(),
            name_auto: false,
            icon: "mouse".to_owned(),
            icon_path: String::new(),
            tray_icon: "mouse".to_owned(),
            tray_icon_path: String::new(),
            enabled: true,
            tray: true,
            device_low: "20".to_owned(),
            evidence: String::new(),
            expected: String::new(),
            driver: String::new(),
            protocol: String::new(),
            method: "ai".to_owned(),
            step: 0,
            candidates: Vec::new(),
            pick: 0,
            job: None,
            proved: false,
            loaded_focus: "\u{0}".to_owned(),
            hits: Vec::new(),
            hover: 0,
            press: 0,
            pointer: (0.0, 0.0),
            settings_ui: ningora::ui::Ui::new(),
            settings_press: false,
            devices_ui: ningora::ui::Ui::new(),
            devices_press: false,
            connect_ui: ningora::ui::Ui::new(),
            connect_press: false,
            accessibility_nodes: Vec::new(),
            nav_focus: None,
            dialog_focus: None,
            toast: String::new(),
            toast_until: Instant::now(),
            pending: Pending::None,
            dpi: 96,
            cache_path,
            caption_bg: None,
            caption_ink: None,
            caption_dark: !theme.wants_light(),
            idle_snapshot: PanelState::default(),
            last_rect: Rect::new(0.0, 0.0, 1120.0, 760.0),
            probe: Probe::from_args(),
        };
        let state = shell.session.state();
        shell.idle_snapshot = state.clone();
        shell.ingest(state);
        let _page = page;
        shell
    }

    fn ingest(&mut self, state: PanelState) {
        self.summary = state.summary;
        self.version = state.version;
        self.interval = state.interval;
        let editing_interval = self.settings_active() && self.settings_ui.focused_key() == Some("input-220");
        if !editing_interval {
            self.interval_text = state.interval.to_string();
        }
        self.low = state.low;
        let editing_low = self.settings_active() && self.settings_ui.focused_key() == Some("input-222");
        if !editing_low {
            self.low_text = state.low.to_string();
        }
        self.autostart = state.autostart;
        self.notify = state.notify;
        self.notify_devices = state.notify_devices.unwrap_or_default();
        self.notify_form = self
            .session
            .focus()
            .map(|key| self.notify_devices.get(key).copied().unwrap_or(true))
            .unwrap_or(true);
        self.sequence = state.sequence;
        self.published_ms = state.published_ms;
        self.stale = state.stale;
        self.cards.clear();
        for profile in &state.profiles {
            let reading = state.readings.iter().find(|item| item.key == profile.key);
            self.cards.push(Card {
                name: profile.name.clone(),
                icon: profile.icon.clone(),
                enabled: profile.enabled,
                tray: profile.show_in_tray,
                percent: reading.and_then(|item| item.percent),
                charging: reading.is_some_and(|item| item.status == "charging"),
                art: custom_path(&profile.icon, &profile.icon_path),
                tray_icon: profile.tray_icon.clone(),
                tray_art: custom_path(&profile.tray_icon, &profile.tray_icon_path),
                key: profile.key.clone(),
            });
        }
        self.load_form();
    }

    fn load_form(&mut self) {
        let focus = self.session.focus().unwrap_or("").to_owned();
        if focus == self.loaded_focus {
            return;
        }
        self.loaded_focus = focus.clone();
        let Some(card) = self.cards.iter().find(|card| card.key == focus) else {
            if focus.is_empty() {
                self.name.clear();
                self.name_auto = false;
                self.icon = "mouse".to_owned();
                self.icon_path.clear();
                self.tray_icon = "mouse".to_owned();
                self.tray_icon_path.clear();
                self.enabled = true;
                self.tray = true;
                self.device_low = self.low.to_string();
                self.protocol.clear();
            }
            return;
        };
        self.name = card.name.clone();
        self.name_auto = false;
        self.icon = if card.icon.is_empty() {
            "mouse".to_owned()
        } else {
            card.icon.clone()
        };
        self.icon_path = card.art.clone();
        self.tray_icon = if card.tray_icon.is_empty() {
            self.icon.clone()
        } else {
            card.tray_icon.clone()
        };
        self.tray_icon_path = card.tray_art.clone();
        self.enabled = card.enabled;
        self.tray = card.tray;
        self.step = 2;
        self.pull_protocol_seed();
    }

    fn pull_protocol_seed(&mut self) {
        let state = self.session.state();
        let json = state
            .profile(self.session.focus().unwrap_or(""))
            .map(|profile| profile.protocol_json.clone())
            .unwrap_or_default();
        if !json.is_empty() {
            self.protocol = json;
        }
    }

    fn note(&mut self, value: &Receipt) {
        if let Some(text) = value.text.as_deref().filter(|text| !text.is_empty()) {
            if clipboard::copy(text) {
                self.raise_toast("提示词已复制。");
            } else {
                self.raise_toast("提示词没能复制到剪贴板。");
            }
        }
        if let Some(line) = value.line.as_deref().filter(|line| !line.is_empty()) {
            self.raise_toast(line);
        }
        if let Some(message) = value
            .message
            .as_deref()
            .or(value.error.as_deref())
            .filter(|message| !message.is_empty())
        {
            self.raise_toast(message);
        }
        if let Some(state) = value.state.clone() {
            self.ingest(state);
        }
    }

    fn raise_toast(&mut self, message: &str) {
        self.show_toast(message, Duration::from_millis(2400));
    }

    /// Shows a toast that stays for `life`, waking the reveal animation so it is
    /// actually painted. Long jobs use this for their progress message.
    fn show_toast(&mut self, message: &str, life: Duration) {
        self.toast = message.to_owned();
        self.toast_until = Instant::now() + life;
        self.anim.set_goal(TrackId::new(TOAST_ID, CH_REVEAL), 1.0, REVEAL);
    }

    fn retire_toast(&mut self) {
        if self.toast.is_empty() || Instant::now() < self.toast_until {
            return;
        }
        self.anim.set_goal(TrackId::new(TOAST_ID, CH_REVEAL), 0.0, REVEAL);
        if self.anim.get(TrackId::new(TOAST_ID, CH_REVEAL)) < 0.01 {
            self.toast.clear();
        }
    }

    fn dialog_track(kind: DialogKind) -> TrackId {
        match kind {
            DialogKind::Update => TrackId::new(UPDATE_DIALOG_ID, CH_REVEAL),
            DialogKind::SaveUnread => TrackId::new(ID_SAVE_CANCEL, CH_REVEAL),
        }
    }

    /// Single source for the text painted by widgets::dialog and published
    /// to assistive technology, including the update excerpt length limit.
    fn dialog_text(&self, kind: DialogKind) -> (&'static str, String) {
        match kind {
            DialogKind::Update => {
                // 只取 release 概述段（首段纯文本）；完整变更留在 release 页。
                let mut excerpt = self.update_body.split("\n\n").next().unwrap_or("").trim().replace('`', "");
                if excerpt.chars().count() > 140 {
                    excerpt = excerpt.chars().take(140).collect::<String>() + "…";
                }
                (
                    "发现新版本",
                    format!("发现新版本 {}，当前 {}。是否下载并安装更新？\n{}", self.update_tag, self.version, excerpt),
                )
            }
            DialogKind::SaveUnread => ("未读取到电量", "试读没读到电量。仍要保存这台设备的协议吗？".to_owned()),
        }
    }

    fn open_dialog(&mut self, kind: DialogKind) {
        self.dialog = Some(kind);
        // The modal starts on its safe action, not on a destructive confirm.
        self.dialog_focus = Some(Self::dialog_cancel_id(kind));
        self.nav_focus = None;
        self.settings_press = false;
        self.devices_press = false;
        self.connect_press = false;
        self.settings_ui.pointer_leave();
        self.devices_ui.pointer_leave();
        self.connect_ui.pointer_leave();
        if self.hover != 0 {
            self.aim(self.hover, CH_HOVER, 0.0);
            self.hover = 0;
        }
        if self.press != 0 {
            self.aim(self.press, CH_PRESS, 0.0);
            self.press = 0;
        }
        self.anim.set_goal(Self::dialog_track(kind), 1.0, REVEAL);
    }

    fn close_dialog(&mut self) {
        if let Some(kind) = self.dialog {
            self.dialog = None;
            self.dialog_focus = None;
            self.anim.set_goal(Self::dialog_track(kind), 0.0, REVEAL);
        }
    }

    fn dialog_reveal(&self, kind: DialogKind) -> f32 {
        self.anim.get(Self::dialog_track(kind))
    }

    fn dialog_plate_id(kind: DialogKind) -> u32 {
        match kind {
            DialogKind::Update => ID_UPDATE_PLATE,
            DialogKind::SaveUnread => ID_SAVE_CANCEL,
        }
    }

    fn dialog_cancel_id(kind: DialogKind) -> u32 {
        match kind {
            DialogKind::Update => ID_UPDATE_CANCEL,
            DialogKind::SaveUnread => ID_SAVE_CANCEL,
        }
    }

    /// Left-to-right visual order; Tab and Shift+Tab cycle only these actions.
    fn dialog_actions(kind: DialogKind) -> &'static [u32] {
        match kind {
            DialogKind::Update => &[ID_UPDATE_CANCEL, ID_UPDATE_OK],
            DialogKind::SaveUnread => &[ID_SAVE_CANCEL, ID_SAVE_RETRY, ID_SAVE_FORCE],
        }
    }

    fn dialog_node_for(kind: DialogKind, action_id: u32) -> Option<u64> {
        match kind {
            DialogKind::Update => match action_id {
                ID_UPDATE_OK => Some(A11Y_DIALOG_CONFIRM),
                ID_UPDATE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                _ => None,
            },
            DialogKind::SaveUnread => match action_id {
                ID_SAVE_FORCE => Some(A11Y_DIALOG_CONFIRM),
                ID_SAVE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                ID_SAVE_RETRY => Some(A11Y_DIALOG_EXTRA),
                _ => None,
            },
        }
    }

    fn dialog_action_for_node(&self, node: u64) -> Option<u32> {
        let kind = self.dialog?;
        let action_id = match node {
            A11Y_DIALOG_CONFIRM => match kind {
                DialogKind::Update => ID_UPDATE_OK,
                DialogKind::SaveUnread => ID_SAVE_FORCE,
            },
            A11Y_DIALOG_CANCEL => Self::dialog_cancel_id(kind),
            A11Y_DIALOG_EXTRA if kind == DialogKind::SaveUnread => ID_SAVE_RETRY,
            _ => return None,
        };
        (Self::dialog_node_for(kind, action_id) == Some(node)).then_some(action_id)
    }

    fn dialog_key(&mut self, vk: u16, shift: bool) -> bool {
        let Some(kind) = self.dialog else {
            return false;
        };
        match vk {
            0x1B => {
                if kind == DialogKind::SaveUnread {
                    self.take_save_args();
                }
                self.close_dialog();
            }
            0x09 => {
                let actions = Self::dialog_actions(kind);
                let current = actions.iter().position(|id| Some(*id) == self.dialog_focus).unwrap_or(0);
                let next = if shift {
                    (current + actions.len() - 1) % actions.len()
                } else {
                    (current + 1) % actions.len()
                };
                self.dialog_focus = Some(actions[next]);
            }
            0x0D | 0x20 => {
                if let Some(id) = self.dialog_focus.filter(|id| Self::dialog_actions(kind).contains(id)) {
                    self.activate(id);
                }
            }
            // Background pages cannot receive navigation keys, wheel or typed
            // text while they are visually covered by the modal.
            _ => {}
        }
        true
    }

    /// Unwraps the pending save args, clearing the pending slot.
    fn take_save_args(&mut self) -> DeviceDraft {
        match std::mem::replace(&mut self.pending, Pending::None) {
            Pending::SaveAfterTest(args) => args,
            other => {
                self.pending = other;
                DeviceDraft::default()
            }
        }
    }

    fn call(&mut self, command: Command) {
        let receipt = self.session.execute(command);
        if let Some(id) = receipt.job {
            self.job = Some(id);
            self.show_toast("正在读取…", Duration::from_secs(30));
            return;
        }
        self.note(&receipt);
    }

    fn poll_job(&mut self) {
        let Some(id) = self.job else {
            return;
        };
        let reply = self.session.poll(id);
        if reply.done {
            self.job = None;
            if let Some(result) = reply.result {
                let result = *result;
                if result.proved {
                    self.proved = true;
                }
                if matches!(self.pending, Pending::SaveAfterTest(_)) {
                    if result.proved {
                        let draft = self.take_save_args();
                        self.call(Command::Save(draft));
                    } else {
                        self.open_dialog(DialogKind::SaveUnread);
                    }
                }
                self.candidates = result.devices.clone();
                if let Some(hint) = result.hint.clone() {
                    self.update_hint = hint;
                    self.update_new = result.new;
                    self.update_body = result.body.clone().unwrap_or_default();
                    if self.update_new {
                        self.update_tag = result.tag.clone().unwrap_or_default();
                        self.update_asset = result.asset.clone().unwrap_or_default();
                        self.update_digest = result.digest.clone().unwrap_or_default();
                        self.update_size = result.size;
                        if !self.update_asset.is_empty() {
                            self.open_dialog(DialogKind::Update);
                        }
                    }
                }
                if let Some(path) = result.path.clone() {
                    let digest = result.digest.as_deref().and_then(update::parse_sha256);
                    let size = result.size;
                    match (digest, size > 0) {
                        (Some(digest), true) => {
                            self.pending = Pending::ReplaceExe { path, digest, size };
                        }
                        _ => self.raise_toast("更新包缺少校验信息，未安装。"),
                    }
                }
                self.note(&result);
                if result.saved {
                    // 保存成功就回设备页，新卡片当场可见。
                    self.show_page("devices");
                }
            }
            if self.toast == "正在读取…" {
                self.toast_until = Instant::now();
            }
        } else if !reply.ok {
            self.job = None;
            self.note(&reply);
        }
    }

    /// JSON 导入时名字框空着（或还是上次自动填的）就取 JSON 的 name，省得再手打一遍。
    fn adopt_json_name(&mut self) {
        if !self.name.is_empty() && !self.name_auto {
            return;
        }
        let Some(name) = json_device_name(&self.protocol) else {
            return;
        };
        if self.name != name {
            self.name = name;
            self.name_auto = true;
        }
    }

    fn form(&mut self) -> DeviceDraft {
        DeviceDraft {
            key: self.session.focus().unwrap_or("").to_owned(),
            name: self.name.clone(),
            icon: self.icon.clone(),
            icon_path: self.icon_path.clone(),
            tray_icon: self.tray_icon.clone(),
            tray_icon_path: self.tray_icon_path.clone(),
            enabled: self.enabled,
            notify: self.notify_form,
            show_in_tray: self.tray,
            low_percent: parse_u64(&self.device_low).unwrap_or(self.low),
            json: self.protocol.clone(),
            evidence: self.evidence.clone(),
            expected: self.expected.clone(),
            driver: self.driver.clone(),
        }
    }

    fn show_page(&mut self, page: &str) {
        if self.session.page() != page {
            self.hits.clear();
            self.hover = 0;
            self.press = 0;
            if page == "settings" {
                self.settings_press = false;
                self.settings_ui.pointer_leave();
                // 更新结果不缓存：进设置页就现拉一次 release 对比。
                self.update_hint.clear();
                self.call(Command::CheckUpdate);
            }
            if page == "devices" {
                self.devices_press = false;
                self.devices_ui.pointer_leave();
            }
            if page == "connect" {
                self.connect_press = false;
                self.connect_ui.pointer_leave();
                // Drop any editor focus left from a previous visit, without
                // consuming Escape on the freshly opened wizard.
                let _ = self.connect_ui.key_with_modifiers(0x1B, false, false);
                let _ = self.connect_ui.take_events();
            }
        }
        self.session.set_page(page);
    }

    fn page_owns(&self, id: u32) -> bool {
        // A worker may finish after the user has switched pages. While a
        // dialog is visible, it alone owns its buttons and backdrop.
        if let Some(kind) = self.dialog {
            return Self::dialog_actions(kind).contains(&id) || id == Self::dialog_plate_id(kind);
        }
        if matches!(id, NAV_DEVICES | NAV_CONNECT | NAV_SETTINGS) {
            return true;
        }
        match self.session.page() {
            "settings" => {
                matches!(
                    id,
                    ID_INTERVAL
                        | ID_INTERVAL_APPLY
                        | ID_LOW
                        | ID_LOW_APPLY
                        | ID_AUTOSTART
                        | ID_NOTIFY
                        | ID_OPEN_PROJECT
                        | ID_OPEN_LOG
                        | ID_UPDATE
                        | ID_OPEN_RELEASE
                        | ID_ACCENT_HEX
                ) || (ID_THEME..ID_THEME + 3).contains(&id)
                    || (ID_ACCENT..ID_ACCENT + 6).contains(&id)
            }
            "connect" => {
                matches!(
                    id,
                    ID_ADD
                        | ID_METHOD_AI
                        | ID_METHOD_JSON
                        | ID_SCAN
                        | ID_NEXT
                        | ID_BACK
                        | ID_TEST
                        | ID_PROMPT
                        | ID_SAVE
                        | ID_DELETE
                        | ID_PICK
                        | ID_PICK_TRAY
                        | ID_NAME
                        | ID_FORM_ENABLED
                        | ID_FORM_TRAY
                        | ID_FORM_NOTIFY
                        | ID_PROTOCOL
                ) || (ID_CANDIDATE..ID_CANDIDATE + 24).contains(&id)
                    || (ID_ICON..ID_ICON + 5).contains(&id)
                    || (ID_ICON_TRAY..ID_ICON_TRAY + 5).contains(&id)
                    || (id >= ID_CARD && (id - ID_CARD) % 10 == 0)
            }
            _ => matches!(id, ID_REFRESH | ID_ADD) || id >= ID_CARD,
        }
    }

    fn activate(&mut self, id: u32) {
        if !self.page_owns(id) {
            return;
        }
        match id {
            NAV_DEVICES => self.show_page("devices"),
            NAV_SETTINGS => self.show_page("settings"),
            NAV_CONNECT => self.show_page("connect"),
            ID_REFRESH => self.call(Command::Refresh),
            ID_ADD => {
                self.session.set_focus(None);
                self.show_page("connect");
                self.loaded_focus = "\u{0}".to_owned();
                self.step = 0;
                self.proved = false;
                let state = self.session.state();
                self.ingest(state);
            }
            ID_INTERVAL_APPLY => {
                if let Some(seconds) = parse_u64(&self.interval_text) {
                    self.call(Command::SetInterval(seconds));
                }
            }
            ID_LOW_APPLY => {
                if let Some(percent) = parse_u64(&self.low_text) {
                    self.call(Command::SetLow(percent.min(100)));
                }
            }
            ID_AUTOSTART => {
                let enabled = self.autostart != "enabled";
                self.call(Command::SetAutostart(enabled));
            }
            ID_NOTIFY => {
                let enabled = !self.notify;
                self.call(Command::SetNotify(enabled));
            }
            ID_OPEN_PROJECT => self.pending = Pending::Open(OpenTarget::Project),
            ID_OPEN_LOG => self.pending = Pending::Open(OpenTarget::Log),
            ID_UPDATE => self.call(Command::CheckUpdate),
            ID_OPEN_RELEASE => self.pending = Pending::Open(OpenTarget::Release),
            ID_UPDATE_OK => {
                let tag = self.update_tag.clone();
                let url = self.update_asset.clone();
                let digest = self.update_digest.clone();
                let size = self.update_size;
                self.close_dialog();
                if !url.is_empty() && !digest.is_empty() && size > 0 {
                    self.show_toast("正在下载新版本…", Duration::from_secs(300));
                    self.call(Command::DownloadUpdate { url, tag, digest, size });
                }
            }
            ID_UPDATE_CANCEL | ID_UPDATE_PLATE => self.close_dialog(),
            ID_METHOD_AI => {
                self.method = "ai".to_owned();
                self.proved = false;
                self.step = 1;
                self.call(Command::Candidates);
            }
            ID_METHOD_JSON => {
                self.method = "json".to_owned();
                self.proved = false;
                self.step = 2;
            }
            ID_SCAN => self.call(Command::Candidates),
            ID_NEXT => {
                if self.step == 1 {
                    self.accept_pick();
                }
                if self.step == 2 {
                    // 不点「试读」直接「下一步」也要把 JSON 里的名字带过去。
                    self.adopt_json_name();
                }
                self.step = self.step.saturating_add(1).min(3);
            }
            ID_BACK => {
                self.step = match self.step {
                    1 => 0,
                    2 => {
                        if self.method == "ai" {
                            1
                        } else {
                            0
                        }
                    }
                    3 => 2,
                    _ => 0,
                };
            }
            ID_TEST => {
                self.adopt_json_name();
                let draft = self.form();
                self.call(Command::Test(draft));
            }
            ID_PROMPT => {
                let draft = self.form();
                self.call(Command::Prompt(draft));
            }
            ID_SAVE => {
                // Save is gated behind a test-read: proved saves go straight
                // through, a failed read asks the user in a dialog.
                self.adopt_json_name();
                let draft = self.form();
                self.pending = Pending::SaveAfterTest(draft.clone());
                self.call(Command::Test(draft));
            }
            ID_SAVE_CANCEL => {
                self.take_save_args();
                self.close_dialog();
            }
            ID_SAVE_RETRY => {
                let args = self.take_save_args();
                self.close_dialog();
                self.pending = Pending::SaveAfterTest(args.clone());
                self.call(Command::Test(args));
            }
            ID_SAVE_FORCE => {
                let args = self.take_save_args();
                self.close_dialog();
                self.call(Command::Save(args));
            }
            ID_DELETE => self.pending = Pending::Delete,
            ID_PICK => self.pending = Pending::PickIcon { tray: false },
            ID_PICK_TRAY => self.pending = Pending::PickIcon { tray: true },
            ID_FORM_ENABLED => self.enabled = !self.enabled,
            ID_FORM_TRAY => self.tray = !self.tray,
            ID_FORM_NOTIFY => self.notify_form = !self.notify_form,
            _ => self.activate_dynamic(id),
        }
    }

    fn activate_dynamic(&mut self, id: u32) {
        if (ID_THEME..ID_THEME + 3).contains(&id) {
            self.theme.mode = match id - ID_THEME {
                1 => ThemeMode::Light,
                2 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
            self.theme.sync(&mut self.anim);
            save_theme(&self.cache_path, &self.theme);
            return;
        }
        if (ID_ACCENT..ID_ACCENT + 6).contains(&id) {
            let index = (id - ID_ACCENT) as usize;
            if let Some(accent) = ACCENTS.get(index) {
                self.theme.accent = accent.0;
                self.accent_text = hex_color(accent.0);
                self.theme.sync(&mut self.anim);
                save_theme(&self.cache_path, &self.theme);
            }
            return;
        }
        if (ID_ICON..ID_ICON + 5).contains(&id) {
            self.icon = ICON_KINDS[(id - ID_ICON) as usize].0.to_owned();
            if self.icon != "custom" {
                self.icon_path.clear();
            }
            return;
        }
        if (ID_ICON_TRAY..ID_ICON_TRAY + 5).contains(&id) {
            self.tray_icon = ICON_KINDS[(id - ID_ICON_TRAY) as usize].0.to_owned();
            if self.tray_icon != "custom" {
                self.tray_icon_path.clear();
            }
            return;
        }
        if (ID_CANDIDATE..ID_CANDIDATE + 24).contains(&id) {
            self.pick = (id - ID_CANDIDATE) as usize;
            return;
        }
        if id >= ID_CARD {
            let index = ((id - ID_CARD) / 10) as usize;
            let slot = (id - ID_CARD) % 10;
            let Some(card) = self.cards.get(index) else {
                return;
            };
            let key = card.key.clone();
            let enabled = card.enabled;
            let tray = card.tray;
            match slot {
                1 => self.call(Command::Patch { key, change: DevicePatch::Enabled(!enabled) }),
                2 => self.call(Command::Patch { key, change: DevicePatch::ShowInTray(!tray) }),
                _ => {
                    self.session.set_focus(Some(key));
                    self.show_page("connect");
                    self.loaded_focus = "\u{0}".to_owned();
                    let state = self.session.state();
                    self.ingest(state);
                }
            }
        }
    }

    fn accept_pick(&mut self) {
        let Some(item) = self.candidates.get(self.pick) else {
            return;
        };
        let vid = item.vid;
        let pid = item.pid;
        let name = item.name.clone();
        let evidence = item.evidence.clone();
        if self.name.is_empty() || self.name_auto {
            self.name = name;
            self.name_auto = true;
        }
        self.evidence = evidence;
        // The protocol box stays empty until the user pastes their own JSON;
        // the 提示词 button covers the "I need a starting point" case.
        self.call(Command::Scan { vid, pid });
    }

    fn visual(&self, id: u32) -> Visual {
        Visual {
            hover: self.anim.get(TrackId::new(id, CH_HOVER)),
            press: self.anim.get(TrackId::new(id, CH_PRESS)),
            focus: if self.dialog_focus == Some(id) || self.nav_focus == Some(id) {
                1.0
            } else {
                0.0
            },
            disabled: false,
        }
    }

    fn aim(&mut self, id: u32, channel: u8, goal: f32) {
        let motion = if channel == CH_PRESS { PRESS } else { HOVER };
        self.anim.set_goal(TrackId::new(id, channel), goal, motion);
    }

    /// Host-painted buttons (rail or modal actions) reuse hover/press tracks.
    fn update_hover(&mut self, x: f32, y: f32) -> bool {
        let next = self.hit_at(x, y).unwrap_or(0);
        if next == self.hover {
            return false;
        }
        if self.hover != 0 {
            self.aim(self.hover, CH_HOVER, 0.0);
        }
        self.hover = next;
        if next != 0 {
            self.aim(next, CH_HOVER, 1.0);
        }
        true
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<u32> {
        if let Some(kind) = self.dialog {
            let plate = Rect::new((self.last_rect.w - 420.0) * 0.5, (self.last_rect.h - 220.0) * 0.5, 420.0, 220.0);
            if !plate.contains(x, y) {
                return Some(Self::dialog_plate_id(kind));
            }
        }
        for hot in self.hits.iter().rev() {
            if let Some(kind) = self.dialog {
                if !Self::dialog_actions(kind).contains(&hot.id) {
                    continue;
                }
            }
            if hot.disabled || !hot.rect.contains(x, y) {
                continue;
            }
            if hot.id >= ID_CARD && y < HEADER {
                continue;
            }
            return Some(hot.id);
        }
        None
    }

    fn nav_index(&self) -> usize {
        match self.session.page() {
            "connect" => 1,
            "settings" => 2,
            _ => 0,
        }
    }

    fn page_title(&self) -> &'static str {
        match self.session.page() {
            "connect" => "接入",
            "settings" => "设置",
            _ => "设备",
        }
    }

    fn page_sub(&self) -> String {
        match self.session.page() {
            "settings" => "外观、间隔、自启和关于。主题只保存在这台电脑上。".to_owned(),
            "connect" => {
                if self.session.focus().is_some() {
                    "改名称、图标和协议。协议有改动时，要先试读到电量才能保存。".to_owned()
                } else {
                    match self.step {
                        0 => "先选择一种导入方式。两种方式都会验证设备是否真的能读出电量。",
                        1 => "列表每 2 秒自动刷新，可以插拔设备确认；选中后点「下一步」。",
                        2 => {
                            if self.method == "ai" {
                                "复制提示词交给 AI，或直接粘贴协议 JSON；试读到电量后才能进入下一步。"
                            } else {
                                "粘贴协议 JSON 后点「读取并试读」；读到电量后才能进入下一步。"
                            }
                        }
                        _ => "改好名称和图标再保存。协议已经通过实机试读验证。",
                    }
                    .to_owned()
                }
            }
            _ => summary_line(self.sequence, self.published_ms, self.stale),
        }
    }

    fn paint_rail(&mut self, paint: &mut widgets::Paint<'_>) {
        let nav = Self::rail_rect();
        let index = self.nav_index();
        let span = widgets::nav_marker_span(nav, 3, index);
        if !self.marker_ready {
            self.indicator.snap(span.0, span.1);
            self.marker_ready = true;
        } else {
            self.indicator.retarget(span.0, span.1);
        }
        let visuals = [self.visual(NAV_DEVICES), self.visual(NAV_CONNECT), self.visual(NAV_SETTINGS)];
        widgets::navigation(
            paint,
            nav,
            &widgets::Nav {
                items: &["设备", "接入", "设置"],
                ids: &[NAV_DEVICES, NAV_CONNECT, NAV_SETTINGS],
                visuals: &visuals,
                selected: index as f32,
                marker: Some(self.indicator.span()),
                side: widgets::MarkSide::Start,
                icons: Some(&[Glyph::Mouse, Glyph::Keyboard, Glyph::Gear]),
            },
        );
    }

    /// Same rectangle used by paint_rail, so UIA bounds cover the painted
    /// pills rather than separate invisible hit targets.
    fn rail_rect() -> Rect {
        Rect::new(8.0, 14.0, RAIL_W - 16.0, 252.0)
    }

    fn refresh_accessibility(&mut self) {
        use ningora::ui::{AccessibilityNode, AccessibilityRole, NodeId};
        if let Some(kind) = self.dialog {
            // The painted dialog is host-owned (legacy widgets). Publish only
            // its subtree: background page and rail controls must not remain
            // actionable through assistive technology while the modal is open.
            let reveal = self.dialog_reveal(kind).clamp(0.0, 1.0);
            let card = Rect::new(
                (self.last_rect.w - 420.0) * 0.5,
                (self.last_rect.h - 220.0) * 0.5 + (1.0 - reveal) * 10.0,
                420.0,
                220.0,
            );
            let (title, body) = self.dialog_text(kind);
            let root = NodeId::from_raw(A11Y_DIALOG_ROOT);
            let root_key = match kind {
                DialogKind::Update => "dialog-update",
                DialogKind::SaveUnread => "dialog-save-unread",
            };
            let mut nodes = vec![AccessibilityNode {
                id: root,
                parent: None,
                key: Some(root_key.to_owned()),
                role: AccessibilityRole::Dialog,
                name: title.to_owned(),
                description: Some(body),
                value: None,
                numeric_value: None,
                checked: None,
                selected: None,
                enabled: true,
                focused: false,
                bounds: card,
                visible: true,
            }];
            // Geometry mirrors widgets::dialog: cancel is always 92x34 at the
            // card bottom; the middle action shifts cancel left in SaveUnread.
            let mut button = |node: u64, key: &str, action_id: u32, label: &str, x: f32| {
                nodes.push(AccessibilityNode {
                    id: NodeId::from_raw(node),
                    parent: Some(root),
                    key: Some(key.to_owned()),
                    role: AccessibilityRole::Button,
                    name: label.to_owned(),
                    description: None,
                    value: None,
                    numeric_value: None,
                    checked: None,
                    selected: None,
                    enabled: true,
                    focused: self.dialog_focus == Some(action_id),
                    bounds: Rect::new(x, card.bottom() - 56.0, 92.0, 34.0),
                    visible: true,
                });
            };
            button(
                A11Y_DIALOG_CANCEL,
                "dialog-cancel",
                Self::dialog_cancel_id(kind),
                "取消",
                card.right() - if kind == DialogKind::SaveUnread { 324.0 } else { 220.0 },
            );
            if kind == DialogKind::SaveUnread {
                button(A11Y_DIALOG_EXTRA, "dialog-retry", ID_SAVE_RETRY, "再次试读", card.right() - 220.0);
            }
            let confirm_label = if kind == DialogKind::SaveUnread {
                "直接保存"
            } else {
                "确定"
            };
            let confirm_action = if kind == DialogKind::SaveUnread {
                ID_SAVE_FORCE
            } else {
                ID_UPDATE_OK
            };
            button(A11Y_DIALOG_CONFIRM, "dialog-confirm", confirm_action, confirm_label, card.right() - 116.0);
            self.accessibility_nodes = nodes;
            return;
        }
        let page_nodes: &[AccessibilityNode] = if self.connect_active() {
            self.connect_ui.accessibility()
        } else if self.devices_active() {
            self.devices_ui.accessibility()
        } else if self.settings_active() {
            self.settings_ui.accessibility()
        } else {
            &[]
        };
        let mut nodes = Vec::with_capacity(page_nodes.len() + A11Y_NAV.len());
        nodes.extend_from_slice(page_nodes);
        let nav = Self::rail_rect();
        let page = self.session.page();
        for (index, (id, key, target, description)) in A11Y_NAV.iter().enumerate() {
            nodes.push(AccessibilityNode {
                id: NodeId::from_raw(A11Y_NAV_BASE + index as u64),
                parent: None,
                key: Some((*key).to_owned()),
                role: AccessibilityRole::Tab,
                name: ["设备", "接入", "设置"][index].to_owned(),
                description: Some((*description).to_owned()),
                value: None,
                numeric_value: None,
                checked: None,
                selected: Some(page == *target),
                enabled: true,
                focused: self.nav_focus == Some(*id),
                bounds: widgets::nav_slot(nav, A11Y_NAV.len(), index),
                visible: true,
            });
        }
        // Toast bubbles are painted by legacy widgets, not by a declarative
        // page. Publish the same text and geometry as a non-interactive polite
        // status only while it is visible; the modal branch above deliberately
        // excludes it, so a covered background message cannot leak into the tree.
        if self.anim.get(TrackId::new(TOAST_ID, CH_REVEAL)) > 0.01 && !self.toast.is_empty() {
            nodes.push(AccessibilityNode {
                id: NodeId::from_raw(A11Y_STATUS),
                parent: None,
                key: Some("status-toast".to_owned()),
                role: AccessibilityRole::Status,
                name: self.toast.clone(),
                description: None,
                value: None,
                numeric_value: None,
                checked: None,
                selected: None,
                enabled: true,
                focused: false,
                bounds: Rect::new(self.last_rect.w - 360.0, self.last_rect.h - 64.0, 320.0, 40.0),
                visible: true,
            });
        }
        self.accessibility_nodes = nodes;
    }

    fn rail_for_node(node: u64) -> Option<u32> {
        let offset = node.checked_sub(A11Y_NAV_BASE)?;
        usize::try_from(offset)
            .ok()
            .and_then(|index| A11Y_NAV.get(index))
            .map(|item| item.0)
    }

    fn theme_settled(&self) -> bool {
        let id = TrackId::new(THEME_ID, CH_LIGHT);
        (self.anim.get(id) - self.anim.goal(id)).abs() <= 0.02
    }

    /// Hands the swap to a detached cmd script: this process must exit before
    /// Windows lets anyone overwrite the running exe, so the script waits for
    /// the copy to succeed, then launches the fresh build. The tray runs from
    /// the same file, so it is stopped by path before the copy.
    ///
    /// Paths travel through environment variables and the script stays pure
    /// ASCII: cmd.exe reads batch files in the system code page, so a UTF-8
    /// written Chinese path would be mangled. Sleep uses ping because timeout
    /// fails without a console, and retries are capped so a stuck swap ends in
    /// a log line instead of looping forever.
    fn replace_executable(&mut self, staged: &str, digest: &[u8; 32], size: u64) {
        // The download worker already verified these bytes. Check again here
        // because the staged file lives on disk until the user's confirm path
        // runs, and a mismatch must never reach the replacement script.
        if !update::verify_file(Path::new(staged), size, digest) {
            let _removed = std::fs::remove_file(staged);
            self.raise_toast("更新包校验失败，已取消安装。");
            return;
        }
        let Ok(current) = std::env::current_exe() else {
            self.raise_toast("无法定位当前程序，更新未安装。");
            return;
        };
        let script = std::env::temp_dir().join("BatteryTray-update.cmd");
        let pid = std::process::id();
        let lines = [
            "@echo off",
            "powershell -NoProfile -ExecutionPolicy Bypass -Command \"Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -eq $env:BT_TARGET -and $_.ProcessId -ne $env:BT_PID } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }\"",
            "ping -n 2 127.0.0.1 >nul",
            "set BT_TRIES=0",
            ":retry",
            "copy /Y \"%BT_STAGED%\" \"%BT_TARGET%\" >nul 2>&1",
            "if not errorlevel 1 goto done",
            "ping -n 2 127.0.0.1 >nul",
            "set /a BT_TRIES+=1",
            "if %BT_TRIES% LSS 60 goto retry",
            "if not exist \"%APPDATA%\\BatteryTray\" mkdir \"%APPDATA%\\BatteryTray\"",
            ">>\"%APPDATA%\\BatteryTray\\update.log\" echo [%DATE% %TIME%] replace failed: %BT_TARGET%",
            "del \"%~f0\" >nul 2>&1",
            "exit /b 1",
            ":done",
            "start \"\" \"%BT_TARGET%\"",
            "del \"%BT_STAGED%\" >nul 2>&1",
            "del \"%~f0\" >nul 2>&1",
            "exit /b 0",
        ];
        if std::fs::write(&script, lines.join("\r\n")).is_err() {
            self.raise_toast("无法写入更新脚本，更新未安装。");
            return;
        }
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        let spawned = std::process::Command::new("cmd.exe")
            .args(["/C", &script.display().to_string()])
            .env("BT_TARGET", &current)
            .env("BT_PID", pid.to_string())
            .env("BT_STAGED", staged)
            .creation_flags(NO_WINDOW)
            .spawn();
        match spawned {
            Ok(_) => std::process::exit(0),
            Err(error) => {
                self.raise_toast(&format!("无法启动更新程序：{error}"));
            }
        }
    }
}

impl Scene for Shell {
    fn title(&self) -> &str {
        PANEL_TITLE
    }

    fn class_name(&self) -> &str {
        CLASS_NAME
    }

    fn design_size(&self) -> (f32, f32) {
        (1120.0, 760.0)
    }

    fn min_size(&self) -> (f32, f32) {
        (880.0, 640.0)
    }

    fn attach(&mut self, hwnd: isize) {
        self.hwnd = hwnd;
        self.session.set_hwnd(hwnd);
        super::apply_raw_icon(hwnd);
        // Tests and standalone animation probes have no parent tray. Normal
        // panels still close themselves when their tray disappears.
        #[cfg(not(test))]
        if self.probe.is_none() {
            watch_tray_liveness();
        }
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
    }

    fn set_system_light(&mut self, light: bool) {
        self.theme.system_light = light;
        self.theme.sync(&mut self.anim);
    }

    fn set_system_contrast(&mut self, contrast: Option<ningora::theme::Palette>) {
        if self.theme.set_system_contrast(contrast) {
            self.theme.sync(&mut self.anim);
        }
    }

    fn accessibility(&self) -> &[ningora::ui::AccessibilityNode] {
        &self.accessibility_nodes
    }

    fn accessibility_action(&mut self, node: u64, action: &ningora::ui::AccessibilityAction) -> bool {
        use ningora::ui::AccessibilityAction;
        if self.dialog.is_some() {
            let Some(action_id) = self.dialog_action_for_node(node) else {
                // Unknown/stale targets, the dialog root, and every background
                // page or rail node are rejected while the modal is open.
                return false;
            };
            match action {
                AccessibilityAction::Click => {
                    self.dialog_focus = Some(action_id);
                    self.activate(action_id);
                }
                AccessibilityAction::Focus => self.dialog_focus = Some(action_id),
                _ => return false,
            }
            return true;
        }
        // A queued request for a dialog control must not fall through to a
        // same-numbered runtime node after the dialog has closed.
        if (A11Y_DIALOG_ROOT..=A11Y_DIALOG_EXTRA).contains(&node) {
            return false;
        }
        if node == A11Y_STATUS {
            return false;
        }
        if self.dialog.is_none() {
            if let Some(id) = Self::rail_for_node(node) {
                match action {
                    AccessibilityAction::Click => {
                        self.nav_focus = Some(id);
                        self.activate(id);
                    }
                    AccessibilityAction::Focus => self.nav_focus = Some(id),
                    _ => return false,
                }
                return true;
            }
        }
        // Moving AT focus into the page clears the rail's visible focus.
        self.nav_focus = None;
        if self.connect_active() {
            if !self.connect_ui.accessibility_action(node, action.clone()) {
                return false;
            }
            self.apply_connect_messages();
            true
        } else if self.devices_active() {
            if !self.devices_ui.accessibility_action(node, action.clone()) {
                return false;
            }
            self.apply_devices_messages();
            true
        } else if self.settings_active() {
            if !self.settings_ui.accessibility_action(node, action.clone()) {
                return false;
            }
            self.apply_settings_messages();
            true
        } else {
            false
        }
    }

    fn hand_cursor(&self) -> bool {
        if self.connect_active() {
            return self.connect_ui.hovered_interactive() && !self.connect_ui.hovered_text();
        }
        if self.devices_active() && self.devices_ui.hovered_interactive() {
            return true;
        }
        if self.settings_active() {
            return self.settings_ui.hovered_interactive() && !self.settings_ui.hovered_text();
        }
        self.hover != 0
    }

    fn text_cursor(&self) -> bool {
        if self.connect_active() {
            return self.connect_ui.hovered_text();
        }
        if self.devices_active() {
            return self.devices_ui.hovered_text();
        }
        if self.settings_active() {
            return self.settings_ui.hovered_text();
        }
        false
    }

    fn ime_caret(&self) -> Option<Rect> {
        if self.connect_active() {
            return self.connect_ui.text_caret();
        }
        if self.devices_active() {
            return None;
        }
        if self.settings_active() {
            return self.settings_ui.text_caret();
        }
        None
    }

    fn dark_caption(&self) -> bool {
        // palette.dark flips at 0.5. Reporting that mid-fade makes DWM
        // restyle the frame once, in the middle of the crossfade.
        if self.theme_settled() {
            !self.theme.wants_light()
        } else {
            self.caption_dark
        }
    }

    fn frame(&mut self, dt: f32) -> bool {
        self.retire_toast();
        if self.job.is_some() {
            self.poll_job();
        }
        self.theme.sync(&mut self.anim);
        let now = Instant::now();
        let moving = self.anim.tick(now, dt);
        let settings_moving = self.settings_ui.tick(now, dt);
        let devices_moving = self.devices_ui.tick(now, dt);
        let connect_moving = self.connect_ui.tick(now, dt);
        let line = self.indicator.tick(dt);
        // A settled toast stays visible without a frame loop. The idle timer
        // starts its fade-out, and a completed worker posts its own wake-up.
        moving || settings_moving || devices_moving || connect_moving || line || self.probe_hot()
    }

    fn wants_frames(&self) -> bool {
        self.anim.moving()
            || self.settings_ui.wants_frames()
            || self.devices_ui.wants_frames()
            || self.connect_ui.wants_frames()
            || !self.indicator.settled()
            || self.probe_hot()
    }

    fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        self.pointer = (x, y);
        if self.dialog.is_some() {
            return self.update_hover(x, y);
        }
        if self.connect_active() {
            if self.connect_owns_pointer(x, y) || self.connect_press {
                if self.hover != 0 {
                    self.aim(self.hover, CH_HOVER, 0.0);
                    self.hover = 0;
                }
                self.connect_ui.pointer_move(x, y);
                return true;
            }
            self.connect_ui.pointer_leave();
        }
        if self.settings_active() {
            if self.settings_owns_pointer(x, y) || self.settings_press {
                if self.hover != 0 {
                    self.aim(self.hover, CH_HOVER, 0.0);
                    self.hover = 0;
                }
                self.settings_ui.pointer_move(x, y);
                return true;
            }
            self.settings_ui.pointer_leave();
        }
        if self.devices_active() {
            if self.devices_owns_pointer(x, y) || self.devices_press {
                if self.hover != 0 {
                    self.aim(self.hover, CH_HOVER, 0.0);
                    self.hover = 0;
                }
                self.devices_ui.pointer_move(x, y);
                return true;
            }
            self.devices_ui.pointer_leave();
        }
        self.update_hover(x, y)
    }

    fn pointer_leave(&mut self) {
        if self.dialog.is_some() {
            if self.hover != 0 {
                self.aim(self.hover, CH_HOVER, 0.0);
                self.hover = 0;
            }
            return;
        }
        if self.connect_active() {
            self.connect_ui.pointer_leave();
        }
        if self.settings_active() {
            self.settings_ui.pointer_leave();
        }
        if self.devices_active() {
            self.devices_ui.pointer_leave();
        }
        if self.hover != 0 {
            self.aim(self.hover, CH_HOVER, 0.0);
            self.hover = 0;
        }
    }

    fn pointer_down(&mut self, x: f32, y: f32) -> bool {
        self.nav_focus = None;
        if let Some(kind) = self.dialog {
            let id = self.hit_at(x, y).unwrap_or(0);
            self.press = id;
            if id != 0 {
                self.aim(id, CH_PRESS, 1.0);
            }
            if Self::dialog_actions(kind).contains(&id) {
                self.dialog_focus = Some(id);
            }
            return true;
        }
        if self.connect_owns_pointer(x, y) {
            self.connect_ui.pointer_down(x, y);
            self.connect_press = true;
            return true;
        }
        if self.settings_owns_pointer(x, y) {
            self.settings_ui.pointer_down(x, y);
            self.settings_press = true;
            return true;
        }
        if self.devices_owns_pointer(x, y) {
            self.devices_ui.pointer_down(x, y);
            self.devices_press = true;
            return true;
        }
        let id = self.hit_at(x, y).unwrap_or(0);
        self.press = id;
        if id != 0 {
            self.aim(id, CH_PRESS, 1.0);
        }
        true
    }

    fn pointer_up(&mut self, x: f32, y: f32) -> bool {
        if self.dialog.is_some() {
            let id = self.hit_at(x, y).unwrap_or(0);
            if self.press != 0 {
                self.aim(self.press, CH_PRESS, 0.0);
            }
            let pressed = self.press;
            self.press = 0;
            if id != 0 && id == pressed {
                self.activate(id);
            }
            return true;
        }
        if self.connect_active() && self.connect_press {
            self.connect_ui.pointer_up(x, y);
            self.connect_press = false;
            self.apply_connect_messages();
            return true;
        }
        if self.settings_active() && self.settings_press {
            self.settings_ui.pointer_up(x, y);
            self.settings_press = false;
            self.apply_settings_messages();
            return true;
        }
        if self.devices_active() && self.devices_press {
            self.devices_ui.pointer_up(x, y);
            self.devices_press = false;
            self.apply_devices_messages();
            return true;
        }
        let id = self.hit_at(x, y).unwrap_or(0);
        if self.press != 0 {
            self.aim(self.press, CH_PRESS, 0.0);
        }
        let pressed = self.press;
        self.press = 0;
        if id != 0 && id == pressed {
            self.activate(id);
        }
        true
    }

    fn wheel(&mut self, delta: i32) {
        if self.dialog.is_some() {
            return;
        }
        let (x, y) = self.pointer;
        if self.connect_active() && self.connect_owns_pointer(x, y) {
            let _ = self.connect_ui.wheel(delta, -48.0);
            return;
        }
        if self.settings_active() && self.settings_owns_pointer(x, y) {
            let _ = self.settings_ui.wheel(delta, -48.0);
            return;
        }
        if self.devices_active() && self.devices_owns_pointer(x, y) {
            let _ = self.devices_ui.wheel(delta, -48.0);
            return;
        }
        let _ = delta;
    }

    fn key(&mut self, vk: u16, shift: bool) -> bool {
        if self.dialog.is_some() {
            return self.dialog_key(vk, shift);
        }
        if self.connect_active() {
            let handled = self.connect_ui.key_with_modifiers(vk, shift, ctrl_down());
            self.apply_connect_messages();
            if handled {
                return true;
            }
        }
        if self.settings_active() && self.settings_ui.key_with_modifiers(vk, shift, ctrl_down()) {
            self.apply_settings_messages();
            return true;
        }
        if self.devices_active() && self.devices_ui.key_with_modifiers(vk, shift, ctrl_down()) {
            self.apply_devices_messages();
            return true;
        }
        if vk == 0x1B {
            if self.session.page() == "connect" && self.session.focus().is_none() && self.step > 0 {
                self.step -= 1;
            } else if self.session.page() != "devices" {
                self.show_page("devices");
            }
            return true;
        }
        false
    }

    fn insert_char(&mut self, ch: char) -> bool {
        if self.dialog.is_some() {
            return true;
        }
        if self.connect_active() && self.connect_ui.insert_char(ch) {
            self.apply_connect_messages();
            return true;
        }
        if self.settings_active() && self.settings_ui.insert_char(ch) {
            self.apply_settings_messages();
            return true;
        }
        if self.devices_active() && self.devices_ui.insert_char(ch) {
            self.apply_devices_messages();
            return true;
        }
        let _ = ch;
        false
    }

    fn paint(&mut self, target: &ID2D1HwndRenderTarget, fonts: &Fonts, w: f32, h: f32) {
        let start = self.probe.as_ref().map(|_| Instant::now());
        self.last_rect = Rect::new(0.0, 0.0, w, h);
        let palette = self.theme.palette(&self.anim);
        paint::clear(target, palette.bg);
        let mut hits = std::mem::take(&mut self.hits);
        hits.clear();
        let content = Rect::new(RAIL_W + 16.0, HEADER, (w - RAIL_W - 32.0).max(240.0), (h - HEADER - 12.0).max(80.0));
        {
            let mut paint = widgets::Paint { target, fonts, palette, hits: &mut hits };
            paint::clip_push(target, content);
            self.paint_page(&mut paint, content);
            paint::clip_pop(target);
        }
        hits.retain(|hot| overlaps(hot.rect, content));
        {
            let mut paint = widgets::Paint { target, fonts, palette, hits: &mut hits };
            paint::fill(target, Rect::new(0.0, 0.0, RAIL_W, h), 0.0, palette.rail, 1.0);
            paint::fill(target, Rect::new(RAIL_W - 1.0, 0.0, 1.0, h), 0.0, palette.line, 1.0);
            paint::fill(target, Rect::new(RAIL_W, 0.0, (w - RAIL_W).max(0.0), HEADER), 0.0, palette.bg, 1.0);
            self.paint_rail(&mut paint);
            let title = self.page_title();
            let sub = self.page_sub();
            paint::text(target, &fonts.title, title, Rect::new(RAIL_W + 28.0, 16.0, 280.0, 40.0), palette.text, 1.0);
            widgets::muted(&mut paint, Rect::new(RAIL_W + 28.0, 58.0, (w - RAIL_W - 250.0).max(160.0), 24.0), &sub);
            if self.session.page() == "devices" {
                widgets::button(
                    &mut paint,
                    Rect::new(w - 208.0, 22.0, 88.0, 36.0),
                    "刷新",
                    Role::Subtle,
                    self.visual(ID_REFRESH),
                    Some(ID_REFRESH),
                );
                widgets::button(
                    &mut paint,
                    Rect::new(w - 112.0, 22.0, 92.0, 36.0),
                    "接入",
                    Role::Primary,
                    self.visual(ID_ADD),
                    Some(ID_ADD),
                );
            }
            let reveal = self.anim.get(TrackId::new(TOAST_ID, CH_REVEAL));
            if reveal > 0.01 && !self.toast.is_empty() {
                widgets::toast_bubble(&mut paint, Rect::new(w - 360.0, h - 64.0, 320.0, 40.0), &self.toast, reveal);
            }
            if let Some(kind) = self.dialog {
                let reveal = self.dialog_reveal(kind);
                if reveal > 0.01 {
                    let plate = Rect::new((w - 420.0) * 0.5, (h - 220.0) * 0.5, 420.0, 220.0);
                    paint
                        .hits
                        .push(Hot { id: Self::dialog_plate_id(kind), rect: plate, disabled: false, kind: HotKind::Click });
                    let (title, body) = self.dialog_text(kind);
                    let (danger, confirm_label, ok_id, extra) = match kind {
                        DialogKind::Update => (false, "", ID_UPDATE_OK, None),
                        DialogKind::SaveUnread => (
                            true,
                            "直接保存",
                            ID_SAVE_FORCE,
                            Some(("再次试读", Role::Primary, self.visual(ID_SAVE_RETRY), ID_SAVE_RETRY)),
                        ),
                    };
                    let cancel_id = Self::dialog_cancel_id(kind);
                    widgets::dialog(
                        &mut paint,
                        Rect::new(0.0, 0.0, w, h),
                        reveal,
                        &widgets::Dialog {
                            title,
                            body: &body,
                            confirm: (self.visual(ok_id), self.visual(cancel_id)),
                            ids: (ok_id, cancel_id),
                            danger,
                            extra,
                            confirm_label,
                        },
                    );
                }
            }
        }
        self.hits = hits;
        self.refresh_accessibility();
        if let (Some(probe), Some(start)) = (&mut self.probe, start) {
            probe.paint = Some((start, Instant::now()));
        }
    }

    fn idle(&mut self) -> bool {
        // session.state() reads profiles, config and the snapshot. Doing that
        // on the UI thread while a transition is on screen drops one frame.
        if self.wants_frames() {
            return false;
        }
        let had_toast = !self.toast.is_empty();
        self.retire_toast();
        let toast_changed = had_toast && (self.toast.is_empty() || self.anim.moving());
        let job = self.job;
        if self.job.is_some() {
            self.poll_job();
        }
        let state = self.session.state();
        if state == self.idle_snapshot {
            return toast_changed || (job.is_some() && self.job.is_none());
        }
        self.idle_snapshot = state.clone();
        self.ingest(state);
        true
    }

    fn sync_caption(&mut self, hwnd: isize) {
        if !self.theme_settled() {
            return;
        }
        self.caption_dark = !self.theme.wants_light();
        let palette = self.theme.palette(&self.anim);
        if self.caption_bg == Some(palette.bg) && self.caption_ink == Some(palette.text) {
            return;
        }
        self.caption_bg = Some(palette.bg);
        self.caption_ink = Some(palette.text);
        paint_caption(hwnd, palette.bg, palette.text);
    }

    fn on_presented(&mut self, at: Instant) -> bool {
        if self.probe.is_none() {
            return false;
        }
        if self.probe.as_ref().is_some_and(|probe| probe.done) {
            return true;
        }
        let action = self.record_probe(at);
        self.apply_probe(action);
        self.probe.as_ref().is_some_and(|probe| probe.done)
    }

    fn needs_flush(&self) -> bool {
        // SaveAfterTest waits for poll_job (the save gate); flush must not eat it.
        !matches!(self.pending, Pending::None | Pending::SaveAfterTest(_))
    }

    fn flush(&mut self) {
        let pending = std::mem::replace(&mut self.pending, Pending::None);
        match pending {
            Pending::PickIcon { tray } => {
                let receipt = self.session.execute(Command::PickIcon);
                if let Some(path) = receipt.path.clone().filter(|path| !path.is_empty()) {
                    if tray {
                        self.tray_icon = "custom".to_owned();
                        self.tray_icon_path = path;
                    } else {
                        self.icon = "custom".to_owned();
                        self.icon_path = path;
                    }
                }
                self.note(&receipt);
            }
            Pending::Open(target) => {
                let value = self.session.execute(Command::Open(target));
                self.note(&value);
            }
            Pending::Delete => {
                let Some(key) = self.session.focus().map(str::to_owned) else {
                    self.raise_toast("先选中一台设备。");
                    return;
                };
                let text = wide("删除这台设备？托盘图标会在下一次刷新时去掉。");
                let title = wide("电量托盘");
                let owner = HWND(self.hwnd as *mut core::ffi::c_void);
                // SAFETY: both strings outlive the call. The dialog is owned by this window.
                let answer =
                    unsafe { MessageBoxW(owner, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_YESNO | MB_ICONQUESTION) };
                if answer.0 != 6 {
                    return;
                }
                self.call(Command::Delete(key));
                self.session.set_focus(None);
                self.loaded_focus = "\u{0}".to_owned();
                self.show_page("devices");
            }
            // Resolved in poll_job (save gate) or the dialog arms, never here.
            Pending::SaveAfterTest(_) => {}
            Pending::None => {}
            Pending::ReplaceExe { path, digest, size } => self.replace_executable(&path, &digest, size),
        }
    }
}

fn draw_fit(target: &ID2D1HwndRenderTarget, path: &str, dest: Rect, px: u32) {
    let key = image_key(path, px);
    let Some((width, height)) = ensure_image(target, key, path, px) else {
        return;
    };
    let fitted = fitted_rect(dest, width, height);
    paint::image(target, key, &[], 0, 0, fitted, 1.0);
}

/// Loads and uploads the icon once, then reports its pixel size from the cache.
fn ensure_image(target: &ID2D1HwndRenderTarget, key: u64, path: &str, px: u32) -> Option<(u32, u32)> {
    if let Some(size) = paint::image_size(key) {
        return Some(size);
    }
    let image = crate::icon::custom_glyph_rgba(std::path::Path::new(path), px).ok()?;
    paint::image(target, key, image.as_raw(), image.width(), image.height(), Rect::new(-8.0, -8.0, 2.0, 2.0), 1.0);
    paint::image_size(key).or(Some((image.width(), image.height())))
}

/// Identity of a rendered icon. Hashed instead of formatted: this runs once per
/// card per frame and the old `format!("{path}#{px}")` allocated a string each
/// time. FNV-1a is used so the value does not depend on the std hasher seed.
fn image_key(path: &str, px: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_bytes().iter().chain(px.to_le_bytes().iter()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn custom_path(icon: &str, path: &str) -> String {
    if icon == "custom" && !path.is_empty() {
        path.to_owned()
    } else {
        String::new()
    }
}

fn preview_color(text: &str) -> Option<[u8; 3]> {
    let text = text.trim().trim_start_matches('#').to_ascii_uppercase();
    if text.is_empty() || !text.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let expanded = if text.len() == 3 {
        text.chars().flat_map(|ch| [ch, ch]).collect::<String>()
    } else if text.len() == 6 {
        text
    } else {
        return None;
    };
    let value = u32::from_str_radix(&expanded, 16).ok()?;
    Some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

fn fitted_rect(dest: Rect, width: u32, height: u32) -> Rect {
    if width == 0 || height == 0 || dest.w < 1.0 || dest.h < 1.0 {
        return dest;
    }
    let src = width as f32 / height as f32;
    let box_ratio = dest.w / dest.h;
    if src >= box_ratio {
        let h = dest.w / src;
        Rect::new(dest.x, dest.y + (dest.h - h) * 0.5, dest.w, h)
    } else {
        let w = dest.h * src;
        Rect::new(dest.x + (dest.w - w) * 0.5, dest.y, w, dest.h)
    }
}

fn summary_line(sequence: u64, published_ms: i64, stale: bool) -> String {
    if stale {
        return format!("第 {sequence} 次发布 · 快照已过期");
    }
    if sequence == 0 {
        return "还没有快照".to_owned();
    }
    let age = (chrono::Local::now().timestamp_millis() - published_ms).max(0) / 1000;
    let when = if age < 5 {
        "刚刚".to_owned()
    } else if age < 60 {
        format!("{age} 秒前")
    } else {
        format!("{} 分钟前", age / 60)
    };
    format!("第 {sequence} 次发布 · {when}")
}

fn autostart_hint(state: &str) -> String {
    match state {
        "enabled" => "已开启。下次登录会启动托盘。".to_owned(),
        "disabled" => "快捷方式在，但启动项被关掉了。".to_owned(),
        "mismatch" => "和系统不一致。".to_owned(),
        _ => "未开启。".to_owned(),
    }
}

const ICON_KINDS: [(&str, &str); 5] = [
    ("mouse", "鼠标"),
    ("keyboard", "键盘"),
    ("headphone", "耳机"),
    ("gamepad", "手柄"),
    ("custom", "图片"),
];

/// Short alias for the paint context, keeps page signatures on one line.
pub(super) type P<'a> = widgets::Paint<'a>;

fn glyph_of(kind: &str) -> Glyph {
    match kind {
        "keyboard" => Glyph::Keyboard,
        "headphone" => Glyph::Headphone,
        "gamepad" => Glyph::Gamepad,
        "custom" => Glyph::Custom,
        _ => Glyph::Mouse,
    }
}

fn parse_u64(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

fn paint_caption(raw: isize, bg: [u8; 3], ink: [u8; 3]) {
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    let caption = COLORREF(u32::from(bg[2]) << 16 | u32::from(bg[1]) << 8 | u32::from(bg[0]));
    let text = COLORREF(u32::from(ink[2]) << 16 | u32::from(ink[1]) << 8 | u32::from(ink[0]));
    // SAFETY: both colors outlive the call. 35 and 36 are DWMWA_CAPTION_COLOR and DWMWA_TEXT_COLOR.
    unsafe {
        let _bar =
            DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(35), &caption as *const COLORREF as *const core::ffi::c_void, 4);
        let _ink = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(36), &text as *const COLORREF as *const core::ffi::c_void, 4);
        let _border =
            DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(34), &caption as *const COLORREF as *const core::ffi::c_void, 4);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hex_color(color: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", color[0], color[1], color[2])
}

fn ctrl_down() -> bool {
    // SAFETY: GetKeyState reads the calling thread's key state. VK_CONTROL is 0x11.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0 }
}

fn load_theme(path: &std::path::Path) -> (ThemeMode, [u8; 3]) {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let mode = match value.get("theme").and_then(Value::as_str).unwrap_or("system") {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => ThemeMode::System,
    };
    let accent = value
        .get("accent")
        .and_then(Value::as_array)
        .and_then(|items| {
            let r = items.first().and_then(Value::as_u64)?;
            let g = items.get(1).and_then(Value::as_u64)?;
            let b = items.get(2).and_then(Value::as_u64)?;
            Some([u8::try_from(r).ok()?, u8::try_from(g).ok()?, u8::try_from(b).ok()?])
        })
        .unwrap_or(ACCENTS[0].0);
    (mode, accent)
}

fn save_theme(path: &std::path::Path, theme: &Theme) {
    let mode = match theme.mode {
        ThemeMode::Light => "light",
        ThemeMode::Dark => "dark",
        ThemeMode::System => "system",
    };
    let value = json!({
        "theme": mode,
        "accent": theme.accent,
    });
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let _wrote = std::fs::write(path, text);
    }
}

const PROBE_ROUNDS: u8 = 8;
const PROBE_REPORT: &str = r"E:\free\BatteryTray\target\anim-probe.txt";

// Closing the window before the report is written cannot count as a pass.
static PROBE_EXIT: AtomicI32 = AtomicI32::new(1);

/// Exit code written by the last `--anim-probe` run. 0 is clean, 1 is a hitch.
pub(crate) fn probe_exit_code() -> i32 {
    PROBE_EXIT.load(Ordering::SeqCst)
}

enum ProbeAction {
    None,
    NavDown,
    NavUp,
    Theme,
    Finish,
}

struct Probe {
    inject: bool,
    started: Option<Instant>,
    warmup_left: u8,
    round: u8,
    segment: u8,
    arm: Option<u8>,
    seg_index: u16,
    settle_frames: u8,
    samples: Vec<ningora::hitch::Presented>,
    paint: Option<(Instant, Instant)>,
    timings: Vec<(Duration, Duration)>,
    done: bool,
    timed_out: bool,
}

impl Probe {
    fn from_args() -> Option<Self> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if !args.iter().any(|item| item == "--anim-probe") {
            return None;
        }
        Some(Self::new(args.iter().any(|item| item == "--inject")))
    }

    fn new(inject: bool) -> Self {
        Self {
            inject,
            started: None,
            warmup_left: 3,
            round: 0,
            segment: 0,
            arm: None,
            seg_index: 0,
            settle_frames: 0,
            samples: Vec::new(),
            paint: None,
            timings: Vec::new(),
            done: false,
            timed_out: false,
        }
    }

    fn timing_report(&self) -> String {
        // Unlike the hitch detector, include the first interval and segment
        // boundaries. A stable slow cadence can pass hitch detection.
        let mut gaps = Vec::new();
        let mut paint = Vec::new();
        let mut submit = Vec::new();
        let mut total = Vec::new();
        for pair in self.samples.windows(2).filter(|pair| pair[1].segment != 0) {
            gaps.push((pair[1].t_us - pair[0].t_us).max(0) as u128);
        }
        for &(draw, end) in &self.timings {
            paint.push(draw.as_micros());
            submit.push(end.as_micros());
            total.push((draw + end).as_micros());
        }
        let over = gaps.iter().filter(|&&gap| gap > 10_000).count();
        let mut text = format!("budget_us=10000 intervals={} over_budget={over}\n", gaps.len());
        for (name, mut values) in [
            ("interval", gaps),
            ("paint", paint),
            ("uia_end_draw", submit),
            ("combined", total),
        ] {
            if values.is_empty() {
                continue;
            }
            values.sort_unstable();
            let n = values.len();
            let percentile = |p: usize| values[(n * p).div_ceil(100) - 1];
            text.push_str(&format!(
                "timing={name} count={n} p50_us={} p95_us={} max_us={}\n",
                percentile(50),
                percentile(95),
                values[n - 1]
            ));
        }
        text
    }
}

impl Shell {
    fn probe_hot(&self) -> bool {
        self.probe.as_ref().is_some_and(|probe| !probe.done)
    }

    fn record_probe(&mut self, at: Instant) -> ProbeAction {
        let (top, bottom) = self.indicator.span();
        let light = self.anim.get(TrackId::new(THEME_ID, CH_LIGHT));
        let marker_settled = self.indicator.settled();
        let theme_done = self.theme_settled();
        let Some(probe) = self.probe.as_mut() else {
            return ProbeAction::None;
        };
        if probe.started.is_none() {
            probe.started = Some(at);
        }
        let origin = probe.started.unwrap_or(at);
        let elapsed = at.saturating_duration_since(origin);
        let t_us = i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX);
        if elapsed > Duration::from_secs(20) {
            probe.timed_out = true;
            probe.done = true;
            return ProbeAction::Finish;
        }
        if probe.warmup_left > 0 {
            probe.warmup_left -= 1;
            probe
                .samples
                .push(ningora::hitch::Presented { t_us, top, bottom, light, round: 0, segment: 0 });
            if probe.warmup_left == 0 {
                return ProbeAction::NavDown;
            }
            return ProbeAction::None;
        }
        if let Some(segment) = probe.arm.take() {
            probe.segment = segment;
            probe.seg_index = 0;
            probe.settle_frames = 0;
        }
        let segment = probe.segment;
        let round = probe.round;
        if let Some((start, end)) = probe.paint.take() {
            probe.timings.push((end.duration_since(start), at.duration_since(end)));
        }
        probe
            .samples
            .push(ningora::hitch::Presented { t_us, top, bottom, light, round, segment });
        probe.seg_index = probe.seg_index.saturating_add(1);
        if probe.inject && round == 0 && segment == 1 && probe.seg_index == 4 {
            std::thread::sleep(Duration::from_millis(40));
        }
        let settled = if segment == 3 { theme_done } else { marker_settled };
        if settled {
            probe.settle_frames = probe.settle_frames.saturating_add(1);
        } else {
            probe.settle_frames = 0;
        }
        if probe.settle_frames < 2 {
            return ProbeAction::None;
        }
        match segment {
            1 => ProbeAction::NavUp,
            2 => ProbeAction::Theme,
            3 => {
                probe.round = probe.round.saturating_add(1);
                if probe.round >= PROBE_ROUNDS {
                    probe.done = true;
                    ProbeAction::Finish
                } else {
                    ProbeAction::NavDown
                }
            }
            _ => ProbeAction::NavDown,
        }
    }

    fn apply_probe(&mut self, action: ProbeAction) {
        match action {
            ProbeAction::None => {}
            ProbeAction::NavDown => {
                self.show_page("connect");
                if let Some(probe) = self.probe.as_mut() {
                    probe.arm = Some(1);
                    probe.settle_frames = 0;
                }
            }
            ProbeAction::NavUp => {
                self.show_page("devices");
                if let Some(probe) = self.probe.as_mut() {
                    probe.arm = Some(2);
                    probe.settle_frames = 0;
                }
            }
            ProbeAction::Theme => {
                let light = self.theme.wants_light();
                self.theme.mode = if light { ThemeMode::Dark } else { ThemeMode::Light };
                self.theme.sync(&mut self.anim);
                if let Some(probe) = self.probe.as_mut() {
                    probe.arm = Some(3);
                    probe.settle_frames = 0;
                }
            }
            ProbeAction::Finish => self.finish_probe(),
        }
    }

    fn finish_probe(&mut self) {
        let Some(probe) = self.probe.as_mut() else {
            return;
        };
        probe.done = true;
        let mut text = ningora::hitch::report(&probe.samples);
        text.push_str(&probe.timing_report());
        if probe.timed_out {
            let line = format!(
                "FAIL timeout round={} segment={} frame=0 dt_ms=20000.0 median_ms=0.0\n",
                probe.round,
                ningora::hitch::segment_name(probe.segment),
            );
            text.insert_str(0, &line);
        }
        let failed = probe.timed_out || ningora::hitch::failed(&probe.samples);
        let _dir = std::fs::create_dir_all(r"E:\free\BatteryTray\target");
        if std::fs::write(PROBE_REPORT, &text).is_err() {
            PROBE_EXIT.store(1, Ordering::SeqCst);
            println!("anim-probe report write failed");
            return;
        }
        PROBE_EXIT.store(if failed { 1 } else { 0 }, Ordering::SeqCst);
        for line in text.lines() {
            if !line.starts_with("sample ") {
                println!("{line}");
            }
        }
        println!("report={PROBE_REPORT}");
    }
}

/// 从粘贴的协议 JSON 里取顶层 `name`；空串、非字符串或缺字段都算没有。
pub(super) fn json_device_name(text: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    let name = value.get("name").and_then(Value::as_str)?.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::{fitted_rect, image_key, json_device_name, summary_line, ICON_KINDS};
    use ningora::geom::Rect;

    #[test]
    fn probe_budget_counts_first_frame_and_transitions_but_not_warmup() {
        use std::time::Duration;
        let mut probe = super::Probe::new(false);
        for (segment, t_us) in [(0, 0), (0, 30_000), (1, 41_000), (1, 51_000), (2, 63_000)] {
            probe
                .samples
                .push(ningora::hitch::Presented { t_us, segment, top: 0.0, bottom: 0.0, light: 0.0, round: 0 });
        }
        probe.timings = vec![(Duration::from_micros(20), Duration::from_micros(30)); 3];
        let report = probe.timing_report();
        assert!(report.contains("intervals=3 over_budget=2"), "{report}");
        assert!(report.contains("timing=interval count=3 p50_us=11000 p95_us=12000 max_us=12000"), "{report}");
        assert!(report.contains("timing=combined count=3 p50_us=50"), "{report}");
    }

    #[test]
    fn image_key_is_stable_and_separates_scales() {
        // Fixed FNV-1a so a cached bitmap can be found again after a restart,
        // and a different pixel size must never reuse the same entry.
        let key = image_key("C:\\icons\\mouse.png", 24);
        assert_eq!(key, image_key("C:\\icons\\mouse.png", 24));
        assert_ne!(key, image_key("C:\\icons\\mouse.png", 32));
        assert_ne!(key, image_key("C:\\icons\\mouse.ico", 24));
        // A real path must never hash to zero, which is the "no image" key.
        assert_ne!(key, 0);
    }

    #[test]
    fn fitted_rect_letterboxes_without_stretching() {
        let dest = Rect::new(0.0, 0.0, 100.0, 100.0);
        // Wider than the box: full width, centred vertically.
        let wide = fitted_rect(dest, 200, 100);
        assert_eq!((wide.x, wide.w), (0.0, 100.0));
        assert!((wide.y - 25.0).abs() < 0.01 && (wide.h - 50.0).abs() < 0.01);
        // Taller than the box: full height, centred horizontally.
        let tall = fitted_rect(dest, 100, 200);
        assert_eq!((tall.y, tall.h), (0.0, 100.0));
        assert!((tall.x - 25.0).abs() < 0.01 && (tall.w - 50.0).abs() < 0.01);
        // Degenerate sizes and boxes must pass through untouched.
        let zero = fitted_rect(dest, 0, 0);
        assert_eq!((zero.x, zero.y, zero.w, zero.h), (0.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn summary_line_covers_empty_stale_and_fresh_snapshots() {
        assert_eq!(summary_line(0, 0, false), "还没有快照");
        assert_eq!(summary_line(7, 0, true), "第 7 次发布 · 快照已过期");
        let now = chrono::Local::now().timestamp_millis();
        assert_eq!(summary_line(3, now, false), "第 3 次发布 · 刚刚");
        assert_eq!(summary_line(3, now - 42_000, false), "第 3 次发布 · 42 秒前");
        assert_eq!(summary_line(3, now - 5 * 60_000, false), "第 3 次发布 · 5 分钟前");
        // A clock that went backwards must clamp to zero instead of a huge age.
        assert_eq!(summary_line(3, now + 10_000, false), "第 3 次发布 · 刚刚");
    }

    #[test]
    fn json_device_name_reads_only_a_nonempty_top_level_name() {
        assert_eq!(json_device_name(r#"{"name":"VK M5","protocol":"hid_exchange"}"#), Some("VK M5".to_owned()));
        assert_eq!(json_device_name(r#"{"name":"  VK M5  "}"#), Some("VK M5".to_owned()));
        assert_eq!(json_device_name(r#"{"name":""}"#), None);
        assert_eq!(json_device_name(r#"{"name":"   "}"#), None);
        assert_eq!(json_device_name(r#"{"name":42}"#), None);
        assert_eq!(json_device_name(r#"{"protocol":"hid_exchange"}"#), None);
        assert_eq!(json_device_name("not json"), None);
        assert_eq!(json_device_name(""), None);
    }

    #[test]
    fn icon_kinds_have_labels_and_start_with_the_tray_glyphs() {
        assert_eq!(ICON_KINDS[0].0, "mouse");
        assert_eq!(ICON_KINDS[4].0, "custom");
        assert!(ICON_KINDS.iter().all(|(id, label)| !id.is_empty() && !label.is_empty()));
    }
}
