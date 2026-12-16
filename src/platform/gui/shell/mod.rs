//! Studio window drawn with ningora.
//!
//! Devices, settings and connect all go through Session::call. Long protocol
//! text is a kit text area. Theme is local; there is no theme operation.

use super::studio::Session;
use crate::error::{BatteryTrayError, Result};
use crate::platform::shell::PANEL_TITLE;
use crate::platform::sync::{NamedMutex, TRAY_MUTEX_NAME};
use ningora::anim::{
    Indicator, TrackId, CH_FOCUS, CH_HOVER, CH_LIGHT, CH_PRESS, CH_REVEAL, FOCUS, HOVER, PRESS,
    REVEAL, THEME_ID,
};
use ningora::clipboard;
use ningora::frame::{self, Scene};
use ningora::geom::{mix, Rect};
use ningora::interact::{Glyph, Hot, HotKind, Role, Visual};
use ningora::paint::{self, Fonts};
use ningora::theme::{Theme, ThemeMode, ACCENTS};
use ningora::widgets;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};

use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONQUESTION, MB_YESNO};

mod connect;
mod devices;
mod settings;

const CLASS_NAME: &str = "BatteryTrayStudioKit";
const HEADER: f32 = 96.0;
const RAIL_W: f32 = 92.0;
const NAV_DEVICES: u32 = 1;
const NAV_SETTINGS: u32 = 2;
const NAV_CONNECT: u32 = 3;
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
const ID_CHECK: u32 = 330;
const ID_TEST: u32 = 331;
const ID_PROMPT: u32 = 332;
const ID_SAVE: u32 = 333;
const ID_DELETE: u32 = 334;
const ID_PICK: u32 = 335;
const ID_PICK_TRAY: u32 = 336;
const ID_NAME: u32 = 350;
const ID_FORM_ENABLED: u32 = 360;
const ID_FORM_TRAY: u32 = 361;
const ID_FORM_NOTIFY: u32 = 362;
const ID_CANDIDATE: u32 = 320;
const ID_ICON: u32 = 340;
const ID_ICON_TRAY: u32 = 380;
const TOAST_ID: u32 = 900;
const UPDATE_DIALOG_ID: u32 = 950;
const ID_CARD: u32 = 100;
const ID_THEME: u32 = 200;
const ID_ACCENT: u32 = 210;
const ID_ACCENT_HEX: u32 = 216;
const ID_PROTOCOL: u32 = 370;
const ID_OUTPUT: u32 = 371;
const ID_STEPPER: u32 = 399;

/// One settings row that edits a number in place: label, hint, current text,
/// placeholder, and the ids of the field and its apply button.
struct NumberRow<'a> {
    label: &'a str,
    hint: &'a str,
    text: &'a str,
    placeholder: &'a str,
    id: u32,
    apply: u32,
}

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

struct Candidate {
    name: String,
    vid: u16,
    pid: u16,
    seed: String,
    evidence: String,
}

enum Pending {
    None,
    PickIcon { tray: bool },
    Delete,
    Open(String),
    ReplaceExe(String),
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
    update_dialog: bool,
    update_tag: String,
    update_asset: String,
    update_body: String,
    interval_text: String,
    low_text: String,
    name: String,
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
    output: String,
    method: String,
    step: u8,
    candidates: Vec<Candidate>,
    pick: usize,
    job: Option<u64>,
    proved: bool,
    loaded_focus: String,
    hits: Vec<Hot>,
    hover: u32,
    press: u32,
    focus_field: u32,
    caret: usize,
    protocol_caret: usize,
    protocol_anchor: usize,
    protocol_sel: Option<(usize, usize)>,
    protocol_scroll: f32,
    output_scroll: f32,
    protocol_box: Rect,
    output_box: Rect,
    pointer: (f32, f32),
    keyboard_focus: bool,
    scroll: f32,
    max_scroll: f32,
    toast: String,
    toast_until: Instant,
    pending: Pending,
    dpi: u32,
    cache_path: PathBuf,
    caption_bg: Option<[u8; 3]>,
    caption_ink: Option<[u8; 3]>,
    caption_dark: bool,
    idle_snapshot: Value,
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
            update_dialog: false,
            update_tag: String::new(),
            update_asset: String::new(),
            update_body: String::new(),
            interval_text: "60".to_owned(),
            low_text: "20".to_owned(),
            name: String::new(),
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
            output: String::new(),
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
            focus_field: 0,
        caret: 0,
        protocol_caret: 0,
        protocol_anchor: 0,
        protocol_sel: None,
        protocol_scroll: 0.0,
            output_scroll: 0.0,
            protocol_box: Rect::new(0.0, 0.0, 0.0, 0.0),
            output_box: Rect::new(0.0, 0.0, 0.0, 0.0),
            pointer: (0.0, 0.0),
            keyboard_focus: false,
            scroll: 0.0,
            max_scroll: 0.0,
            toast: String::new(),
            toast_until: Instant::now(),
            pending: Pending::None,
            dpi: 96,
            cache_path,
            caption_bg: None,
            caption_ink: None,
            caption_dark: !theme.wants_light(),
            idle_snapshot: Value::Null,
            last_rect: Rect::new(0.0, 0.0, 1120.0, 760.0),
            probe: Probe::from_args(),
        };
        let state = shell.session.state();
        shell.idle_snapshot = state.clone();
        shell.ingest(state);
        let _page = page;
        shell
    }

    fn ingest(&mut self, value: Value) {
        let state = value.get("state").cloned().unwrap_or(value);
        self.summary = text_of(&state, "summary");
        self.version = text_of(&state, "version");
        if let Some(seconds) = state.get("interval").and_then(Value::as_u64) {
            self.interval = seconds;
            if self.focus_field != ID_INTERVAL {
                self.interval_text = seconds.to_string();
            }
        }
        if let Some(low) = state.get("low_percent").and_then(Value::as_u64) {
            self.low = low;
            if self.focus_field != ID_LOW {
                self.low_text = low.to_string();
            }
        }
        self.autostart = text_of(&state, "autostart");
        self.notify = state
            .get("notify")
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        self.notify_devices = state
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
        self.notify_form = self
            .session
            .focus()
            .map(|key| self.notify_devices.get(key).copied().unwrap_or(true))
            .unwrap_or(true);
        self.sequence = state.get("sequence").and_then(Value::as_u64).unwrap_or(0);
        self.published_ms = state
            .get("published_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        self.stale = state.get("stale").and_then(Value::as_bool).unwrap_or(false);
        let readings = state.get("readings").cloned().unwrap_or(Value::Null);
        self.cards.clear();
        if let Some(profiles) = state.get("profiles").and_then(Value::as_array) {
            for profile in profiles {
                let key = text_of(profile, "key");
                let reading = readings.as_array().and_then(|items| {
                    items
                        .iter()
                        .find(|item| item.get("key").and_then(Value::as_str) == Some(key.as_str()))
                });
                let status = reading
                    .map(|item| text_of(item, "status"))
                    .unwrap_or_default();
                self.cards.push(Card {
                    key,
                    name: text_of(profile, "name"),
                    icon: text_of(profile, "icon"),
                    enabled: profile
                        .get("enabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    tray: profile
                        .get("show_in_tray")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    percent: reading
                        .and_then(|item| item.get("percent"))
                        .and_then(Value::as_u64)
                        .and_then(|value| u8::try_from(value).ok()),
                    charging: status == "charging",
                    art: custom_path(profile, "icon", "icon_path"),
                    tray_icon: text_of(profile, "tray_icon"),
                    tray_art: custom_path(profile, "tray_icon", "tray_icon_path"),
                });
            }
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
                self.icon = "mouse".to_owned();
                self.icon_path.clear();
                self.tray_icon = "mouse".to_owned();
                self.tray_icon_path.clear();
                self.enabled = true;
                self.tray = true;
                self.device_low = self.low.to_string();
                self.protocol.clear();
                self.push_protocol();
            }
            return;
        };
        self.name = card.name.clone();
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
        let value = self.session.state();
        let focus = self.session.focus().unwrap_or("");
        let json = value
            .get("profiles")
            .and_then(Value::as_array)
            .and_then(|items| items.iter().find(|item| text_of(item, "key") == focus))
            .map(|item| text_of(item, "protocol_json"))
            .unwrap_or_default();
        if !json.is_empty() {
            self.protocol = json;
            self.push_protocol();
        }
    }

    fn note(&mut self, value: &Value) {
        if let Some(text) = value.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                if clipboard::copy(text) {
                    self.raise_toast("提示词已复制。");
                } else {
                    self.raise_toast("提示词没能复制到剪贴板。");
                }
            }
        }
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| value.get("error").and_then(Value::as_str))
            .unwrap_or("");
        if !message.is_empty() {
            self.raise_toast(message);
        }
        if let Some(state) = value.get("state") {
            self.ingest(state.clone());
        }
    }

    fn raise_toast(&mut self, message: &str) {
        self.toast = message.to_owned();
        self.toast_until = Instant::now() + Duration::from_millis(2400);
        self.anim
            .set_goal(TrackId::new(TOAST_ID, CH_REVEAL), 1.0, REVEAL);
    }

    fn retire_toast(&mut self) {
        if self.toast.is_empty() || Instant::now() < self.toast_until {
            return;
        }
        self.anim
            .set_goal(TrackId::new(TOAST_ID, CH_REVEAL), 0.0, REVEAL);
        if self.anim.get(TrackId::new(TOAST_ID, CH_REVEAL)) < 0.01 {
            self.toast.clear();
        }
    }

    fn open_update_dialog(&mut self) {
        self.update_dialog = true;
        self.focus_field = 0;
        self.keyboard_focus = false;
        self.anim
            .set_goal(TrackId::new(UPDATE_DIALOG_ID, CH_REVEAL), 1.0, REVEAL);
    }

    fn close_update_dialog(&mut self) {
        self.update_dialog = false;
        self.anim
            .set_goal(TrackId::new(UPDATE_DIALOG_ID, CH_REVEAL), 0.0, REVEAL);
    }

    fn update_dialog_reveal(&self) -> f32 {
        self.anim.get(TrackId::new(UPDATE_DIALOG_ID, CH_REVEAL))
    }

    fn toast_alive(&self) -> bool {
        !self.toast.is_empty()
            && (Instant::now() < self.toast_until
                || self.anim.get(TrackId::new(TOAST_ID, CH_REVEAL)) > 0.01)
    }

    fn call(&mut self, op: &str, args: Map<String, Value>) {
        let value = self.session.call(op, args);
        if let Some(id) = value.get("job").and_then(Value::as_u64) {
            self.job = Some(id);
            self.toast = "正在读取…".to_owned();
            self.toast_until = Instant::now() + std::time::Duration::from_secs(30);
            return;
        }
        self.note(&value);
    }

    fn poll_job(&mut self) {
        let Some(id) = self.job else {
            return;
        };
        let value = self.session.call("job", one("job", json!(id)));
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            self.job = None;
            if let Some(result) = value.get("result") {
                if result.get("proved").and_then(Value::as_bool) == Some(true) {
                    self.proved = true;
                }
                if let Some(devices) = result.get("devices").and_then(Value::as_array) {
                    self.candidates = devices.iter().map(candidate_from).collect();
                }
                if let Some(hint) = result.get("hint").and_then(Value::as_str) {
                    self.update_hint = hint.to_owned();
                    self.update_new = result.get("new").and_then(Value::as_bool).unwrap_or(false);
                    self.update_body = result
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if self.update_new {
                        self.update_tag = result
                            .get("tag")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        self.update_asset = result
                            .get("asset")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        if !self.update_asset.is_empty() {
                            self.open_update_dialog();
                        }
                    }
                }
                if let Some(path) = result.get("path").and_then(Value::as_str) {
                    self.pending = Pending::ReplaceExe(path.to_owned());
                }
                self.note(result);
            }
        } else if value.get("ok").and_then(Value::as_bool) == Some(false) {
            self.job = None;
            self.note(&value);
        }
    }

    fn form(&mut self) -> Map<String, Value> {
        self.pull_edits();
        let mut map = Map::new();
        map.insert("key".to_owned(), json!(self.session.focus().unwrap_or("")));
        map.insert("name".to_owned(), json!(self.name));
        map.insert("icon".to_owned(), json!(self.icon));
        map.insert("icon_path".to_owned(), json!(self.icon_path));
        map.insert("tray_icon".to_owned(), json!(self.tray_icon));
        map.insert("tray_icon_path".to_owned(), json!(self.tray_icon_path));
        map.insert("enabled".to_owned(), json!(self.enabled));
        map.insert("notify".to_owned(), json!(self.notify_form));
        map.insert("show_in_tray".to_owned(), json!(self.tray));
        map.insert(
            "low_percent".to_owned(),
            json!(parse_u64(&self.device_low).unwrap_or(self.low)),
        );
        map.insert("json".to_owned(), json!(self.protocol));
        map.insert("evidence".to_owned(), json!(self.evidence));
        map.insert("expected".to_owned(), json!(self.expected));
        map.insert("driver".to_owned(), json!(self.driver));
        map
    }

    fn show_page(&mut self, page: &str) {
        if self.session.page() != page {
            self.hits.clear();
            self.hover = 0;
            self.press = 0;
        }
        self.session.set_page(page);
    }

    fn page_owns(&self, id: u32) -> bool {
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
                        | ID_UPDATE_OK
                        | ID_UPDATE_CANCEL
                        | ID_UPDATE_PLATE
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
                        | ID_CHECK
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
                        | ID_STEPPER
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
            ID_REFRESH => self.call("refresh", Map::new()),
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
                    self.call("set_interval", one("seconds", json!(seconds)));
                }
            }
            ID_LOW_APPLY => {
                if let Some(percent) = parse_u64(&self.low_text) {
                    self.call("set_low", one("percent", json!(percent.min(100))));
                }
            }
            ID_AUTOSTART => {
                let enabled = self.autostart != "enabled";
                self.call("autostart", one("enabled", json!(enabled)));
            }
            ID_NOTIFY => {
                let enabled = !self.notify;
                self.call("set_notify", one("enabled", json!(enabled)));
            }
            ID_OPEN_PROJECT => self.pending = Pending::Open("project".to_owned()),
            ID_OPEN_LOG => self.pending = Pending::Open("log".to_owned()),
            ID_UPDATE => self.call("check_update", Map::new()),
            ID_OPEN_RELEASE => self.pending = Pending::Open("release".to_owned()),
            ID_UPDATE_OK => {
                let tag = self.update_tag.clone();
                let url = self.update_asset.clone();
                self.close_update_dialog();
                if !url.is_empty() {
                    self.toast = "正在下载新版本…".to_owned();
                    self.toast_until = Instant::now() + Duration::from_secs(300);
                    self.anim
                        .set_goal(TrackId::new(TOAST_ID, CH_REVEAL), 1.0, REVEAL);
                    let mut args = Map::new();
                    args.insert("url".to_owned(), json!(url));
                    args.insert("tag".to_owned(), json!(tag));
                    self.call("download_update", args);
                }
            }
            ID_UPDATE_CANCEL | ID_UPDATE_PLATE => self.close_update_dialog(),
            ID_METHOD_AI => {
                self.method = "ai".to_owned();
                self.proved = false;
                self.step = 1;
                self.call("candidates", Map::new());
            }
            ID_METHOD_JSON => {
                self.method = "json".to_owned();
                self.proved = false;
                self.step = 2;
            }
            ID_SCAN => self.call("candidates", Map::new()),
            ID_NEXT => {
                if self.step == 1 {
                    self.accept_pick();
                }
                self.step = self.step.saturating_add(1).min(3);
                self.scroll = 0.0;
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
                self.scroll = 0.0;
            }
            ID_CHECK => {
                let args = self.form();
                self.call("check", args);
            }
            ID_TEST => {
                let args = self.form();
                self.call("test", args);
            }
            ID_PROMPT => {
                let args = self.form();
                self.call("prompt", args);
            }
            ID_SAVE => {
                let args = self.form();
                self.call("save", args);
            }
            ID_DELETE => self.pending = Pending::Delete,
            ID_PICK => self.pending = Pending::PickIcon { tray: false },
            ID_PICK_TRAY => self.pending = Pending::PickIcon { tray: true },
            ID_FORM_ENABLED => self.enabled = !self.enabled,
            ID_FORM_TRAY => self.tray = !self.tray,
            ID_FORM_NOTIFY => self.notify_form = !self.notify_form,
            ID_NAME | ID_INTERVAL | ID_LOW => {
                self.focus_field = id;
                self.keyboard_focus = false;
            }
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
                1 => self.call(
                    "patch",
                    args(&[("key", json!(key)), ("enabled", json!(!enabled))]),
                ),
                2 => self.call(
                    "patch",
                    args(&[("key", json!(key)), ("show_in_tray", json!(!tray))]),
                ),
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
        let seed = item.seed.clone();
        if self.name.is_empty() {
            self.name = name;
        }
        self.evidence = evidence;
        if self.protocol.is_empty() {
            self.protocol = seed;
            self.push_protocol();
        }
        self.call(
            "scan",
            args(&[
                ("vid", json!(vid)),
                ("pid", json!(pid)),
                ("kind", json!("scan")),
            ]),
        );
    }

    fn visual(&self, id: u32) -> Visual {
        Visual {
            hover: self.anim.get(TrackId::new(id, CH_HOVER)),
            press: self.anim.get(TrackId::new(id, CH_PRESS)),
            focus: if self.keyboard_focus && self.focus_field == id {
                self.anim.get(TrackId::new(id, CH_FOCUS))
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

    fn hit_at(&self, x: f32, y: f32) -> Option<u32> {
        if self.update_dialog {
            let plate = Rect::new(
                (self.last_rect.w - 420.0) * 0.5,
                (self.last_rect.h - 220.0) * 0.5,
                420.0,
                220.0,
            );
            if !plate.contains(x, y) {
                return Some(ID_UPDATE_PLATE);
            }
        }
        for hot in self.hits.iter().rev() {
            if self.update_dialog && !matches!(hot.id, ID_UPDATE_OK | ID_UPDATE_CANCEL) {
                continue;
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

    fn paint_footer(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        card: Rect,
        items: &[(&str, u32, Role)],
    ) {
        let y = card.bottom() - 48.0;
        let mut x = card.x + (card.w - footer_width(items)) * 0.5;
        for (label, id, role) in items {
            let width = if label.chars().count() > 2 {
                84.0
            } else {
                72.0
            };
            widgets::button(
                paint,
                Rect::new(x, y, width, 36.0),
                label,
                *role,
                self.visual(*id),
                Some(*id),
            );
            x += width + 8.0;
        }
    }

    fn paint_rail(&mut self, paint: &mut widgets::Paint<'_>) {
        let nav = Rect::new(8.0, 14.0, RAIL_W - 16.0, 252.0);
        let index = self.nav_index();
        let span = widgets::nav_marker_span(nav, 3, index);
        if !self.marker_ready {
            self.indicator.snap(span.0, span.1);
            self.marker_ready = true;
        } else {
            self.indicator.retarget(span.0, span.1);
        }
        let visuals = [
            self.visual(NAV_DEVICES),
            self.visual(NAV_CONNECT),
            self.visual(NAV_SETTINGS),
        ];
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

    fn clear_areas(&mut self) {
        self.protocol_box = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.output_box = Rect::new(0.0, 0.0, 0.0, 0.0);
    }

    fn pull_edits(&mut self) {}

    fn push_protocol(&mut self) {
        self.protocol_caret = self.protocol.chars().count();
        self.protocol_scroll = 0.0;
    }

    fn theme_settled(&self) -> bool {
        let id = TrackId::new(THEME_ID, CH_LIGHT);
        (self.anim.get(id) - self.anim.goal(id)).abs() <= 0.02
    }

    fn move_caret(&mut self, vk: u16) -> bool {
        if self.focus_field == ID_PROTOCOL {
            let len = self.protocol.chars().count();
            self.protocol_caret = widgets::caret_step(self.protocol_caret, len, vk);
            self.reveal_protocol_caret();
            return true;
        }
        if !matches!(
            self.focus_field,
            ID_NAME | ID_INTERVAL | ID_LOW | ID_ACCENT_HEX
        ) {
            return false;
        }
        let len = field_len(self, self.focus_field);
        self.caret = widgets::caret_step(self.caret, len, vk);
        true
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
    fn replace_executable(&mut self, staged: &str) {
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
        watch_tray_liveness();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
    }

    fn set_system_light(&mut self, light: bool) {
        self.theme.system_light = light;
        self.theme.sync(&mut self.anim);
    }

    fn hand_cursor(&self) -> bool {
        self.hover != 0
    }

    fn text_cursor(&self) -> bool {
        matches!(
            self.hover,
            ID_NAME | ID_INTERVAL | ID_LOW | ID_ACCENT_HEX | ID_PROTOCOL
        )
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
        let moving = self.anim.tick(Instant::now(), dt);
        let line = self.indicator.tick(dt);
        moving || line || self.toast_alive() || self.job.is_some() || self.probe_hot()
    }

    fn wants_frames(&self) -> bool {
        self.anim.moving()
            || !self.indicator.settled()
            || self.toast_alive()
            || self.job.is_some()
            || self.probe_hot()
    }

    fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        self.pointer = (x, y);
        if self.press == ID_PROTOCOL && self.focus_field == ID_PROTOCOL && self.protocol_box.contains(x, y) {
            let local_x = x - self.protocol_box.x - 10.0;
            let local_y = y - self.protocol_box.y - 10.0 + self.protocol_scroll;
            let caret = paint::area_hit(
                &self.protocol,
                (self.protocol_box.w - 20.0).max(8.0),
                local_x,
                local_y,
            );
            self.protocol_caret = caret;
            self.protocol_sel = Some((self.protocol_anchor.min(caret), self.protocol_anchor.max(caret)));
            self.reveal_protocol_caret();
            return true;
        }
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

    fn pointer_leave(&mut self) {
        if self.hover != 0 {
            self.aim(self.hover, CH_HOVER, 0.0);
            self.hover = 0;
        }
    }

    fn pointer_down(&mut self, x: f32, y: f32) -> bool {
        let id = self.hit_at(x, y).unwrap_or(0);
        self.press = id;
        if id != 0 {
            self.aim(id, CH_PRESS, 1.0);
        }
        if id == ID_PROTOCOL {
            self.focus_field = id;
            self.keyboard_focus = false;
            let local_x = x - self.protocol_box.x - 10.0;
            let local_y = y - self.protocol_box.y - 10.0 + self.protocol_scroll;
            self.protocol_caret = paint::area_hit(
                &self.protocol,
                (self.protocol_box.w - 20.0).max(8.0),
                local_x,
                local_y,
            );
            self.protocol_anchor = self.protocol_caret;
            self.protocol_sel = None;
        } else if id == ID_NAME || id == ID_INTERVAL || id == ID_LOW || id == ID_ACCENT_HEX {
            self.focus_field = id;
            self.keyboard_focus = false;
            let rect = self
                .hits
                .iter()
                .rev()
                .find(|hot| hot.id == id && !hot.disabled)
                .map(|hot| hot.rect);
            self.caret = match rect {
                Some(rect) => widgets::caret_index(field_value(self, id), rect, x),
                None => field_len(self, id),
            };
        } else if id != 0 && id != ID_STEPPER && id != ID_OUTPUT {
            self.focus_field = 0;
        }
        if id != ID_PROTOCOL {
            self.protocol_sel = None;
        }
        true
    }

    fn pointer_up(&mut self, x: f32, y: f32) -> bool {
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
        let step = if delta > 0 { -48.0 } else { 48.0 };
        let (x, y) = self.pointer;
        if self.protocol_box.contains(x, y) {
            let max = area_max_scroll(&self.protocol, self.protocol_box);
            self.protocol_scroll = (self.protocol_scroll + step).clamp(0.0, max);
            return;
        }
        if self.output_box.contains(x, y) {
            let max = area_max_scroll(&self.output, self.output_box);
            self.output_scroll = (self.output_scroll + step).clamp(0.0, max);
            return;
        }
        self.scroll = (self.scroll + step).clamp(0.0, self.max_scroll);
    }

    fn key(&mut self, vk: u16, _shift: bool) -> bool {
        if matches!(vk, 0x25 | 0x27 | 0x24 | 0x23) {
            return self.move_caret(vk);
        }
        if vk == 0x41 && ctrl_down() && self.focus_field == ID_PROTOCOL {
            let len = self.protocol.chars().count();
            self.protocol_sel = Some((0, len));
            self.protocol_caret = len;
            self.reveal_protocol_caret();
            return true;
        }
        if vk == 0x43 && ctrl_down() && self.focus_field == ID_PROTOCOL {
            if let Some((a, b)) = self.protocol_sel {
                let chars: Vec<char> = self.protocol.chars().collect();
                let text: String = chars
                    .iter()
                    .skip(a)
                    .take(b.saturating_sub(a).min(chars.len().saturating_sub(a)))
                    .copied()
                    .collect();
                if !text.is_empty() {
                    clipboard::copy(&text);
                }
            }
            return true;
        }
        if vk == 0x1B {
            if self.update_dialog {
                self.close_update_dialog();
                return true;
            }
            if self.session.page() == "connect" && self.session.focus().is_none() && self.step > 0 {
                self.step -= 1;
            } else if self.session.page() != "devices" {
                self.show_page("devices");
            }
            return true;
        }
        if vk == 0x08 {
            self.backspace_field();
            return true;
        }
        if vk == 0x56 && ctrl_down() && self.focus_field == ID_PROTOCOL {
            self.paste_protocol();
            return true;
        }
        if vk == 0x09 {
            self.keyboard_focus = true;
            self.focus_field = match self.focus_field {
                ID_NAME => ID_INTERVAL,
                ID_INTERVAL => ID_LOW,
                _ => ID_NAME,
            };
            self.anim
                .set_goal(TrackId::new(self.focus_field, CH_FOCUS), 1.0, FOCUS);
            self.caret = field_len(self, self.focus_field);
            return true;
        }
        false
    }

    fn insert_char(&mut self, ch: char) -> bool {
        if self.focus_field == 0 {
            return false;
        }
        self.edit_field(ch);
        true
    }

    fn paint(&mut self, target: &ID2D1HwndRenderTarget, fonts: &Fonts, w: f32, h: f32) {
        self.last_rect = Rect::new(0.0, 0.0, w, h);
        let palette = self.theme.palette(&self.anim);
        paint::clear(target, palette.bg);
        let mut hits = std::mem::take(&mut self.hits);
        let content = Rect::new(
            RAIL_W + 16.0,
            HEADER,
            (w - RAIL_W - 32.0).max(240.0),
            (h - HEADER - 12.0).max(80.0),
        );
        {
            let mut paint = widgets::Paint {
                target,
                fonts,
                palette,
                hits: &mut hits,
            };
            paint::clip_push(target, content);
            self.paint_page(&mut paint, content);
            paint::clip_pop(target);
        }
        hits.retain(|hot| overlaps(hot.rect, content));
        {
            let mut paint = widgets::Paint {
                target,
                fonts,
                palette,
                hits: &mut hits,
            };
            paint::fill(
                target,
                Rect::new(0.0, 0.0, RAIL_W, h),
                0.0,
                palette.rail,
                1.0,
            );
            paint::fill(
                target,
                Rect::new(RAIL_W - 1.0, 0.0, 1.0, h),
                0.0,
                palette.line,
                1.0,
            );
            paint::fill(
                target,
                Rect::new(RAIL_W, 0.0, (w - RAIL_W).max(0.0), HEADER),
                0.0,
                palette.bg,
                1.0,
            );
            self.paint_rail(&mut paint);
            let title = self.page_title();
            let sub = self.page_sub();
            paint::text(
                target,
                &fonts.title,
                title,
                Rect::new(RAIL_W + 28.0, 16.0, 280.0, 40.0),
                palette.text,
                1.0,
            );
            widgets::muted(
                &mut paint,
                Rect::new(RAIL_W + 28.0, 58.0, (w - RAIL_W - 250.0).max(160.0), 24.0),
                &sub,
            );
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
                widgets::toast_bubble(
                    &mut paint,
                    Rect::new(w - 360.0, h - 64.0, 320.0, 40.0),
                    &self.toast,
                    reveal,
                );
            }
            let dialog_reveal = self.update_dialog_reveal();
            if dialog_reveal > 0.01 {
                let plate = Rect::new((w - 420.0) * 0.5, (h - 220.0) * 0.5, 420.0, 220.0);
                paint.hits.push(Hot {
                    id: ID_UPDATE_PLATE,
                    rect: plate,
                    disabled: false,
                    kind: HotKind::Click,
                });
                let mut excerpt = self.update_body.trim().to_owned();
                if excerpt.chars().count() > 240 {
                    excerpt = excerpt.chars().take(240).collect::<String>() + "…";
                }
                let body = format!(
                    "发现新版本 {}，当前 {}。是否下载并安装更新？\n{}",
                    self.update_tag, self.version, excerpt
                );
                widgets::dialog(
                    &mut paint,
                    Rect::new(0.0, 0.0, w, h),
                    dialog_reveal,
                    &widgets::Dialog {
                        title: "发现新版本",
                        body: &body,
                        confirm: (self.visual(ID_UPDATE_OK), self.visual(ID_UPDATE_CANCEL)),
                        ids: (ID_UPDATE_OK, ID_UPDATE_CANCEL),
                        danger: false,
                    },
                );
            }
        }
        self.hits = hits;
    }

    fn idle(&mut self) -> bool {
        // session.state() reads profiles, config and the snapshot. Doing that
        // on the UI thread while a transition is on screen drops one frame.
        if self.wants_frames() {
            return false;
        }
        let job = self.job;
        if self.job.is_some() {
            self.poll_job();
        }
        let state = self.session.state();
        if state == self.idle_snapshot {
            return job.is_some() && self.job.is_none();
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
        !matches!(self.pending, Pending::None)
    }

    fn flush(&mut self) {
        let pending = std::mem::replace(&mut self.pending, Pending::None);
        match pending {
            Pending::PickIcon { tray } => {
                let value = self.session.call("pick_icon", Map::new());
                if let Some(path) = value.get("path").and_then(Value::as_str) {
                    if !path.is_empty() {
                        if tray {
                            self.tray_icon = "custom".to_owned();
                            self.tray_icon_path = path.to_owned();
                        } else {
                            self.icon = "custom".to_owned();
                            self.icon_path = path.to_owned();
                        }
                    }
                }
                self.note(&value);
            }
            Pending::Open(target) => {
                let value = self.session.call("open", one("target", json!(target)));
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
                let answer = unsafe {
                    MessageBoxW(
                        owner,
                        PCWSTR(text.as_ptr()),
                        PCWSTR(title.as_ptr()),
                        MB_YESNO | MB_ICONQUESTION,
                    )
                };
                if answer.0 != 6 {
                    return;
                }
                self.call("delete", one("key", json!(key)));
                self.session.set_focus(None);
                self.loaded_focus = "\u{0}".to_owned();
                self.show_page("devices");
            }
            Pending::None => {}
            Pending::ReplaceExe(path) => self.replace_executable(&path),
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
fn ensure_image(
    target: &ID2D1HwndRenderTarget,
    key: u64,
    path: &str,
    px: u32,
) -> Option<(u32, u32)> {
    if let Some(size) = paint::image_size(key) {
        return Some(size);
    }
    let image = crate::icon::custom_glyph_rgba(std::path::Path::new(path), px).ok()?;
    paint::image(
        target,
        key,
        image.as_raw(),
        image.width(),
        image.height(),
        Rect::new(-8.0, -8.0, 2.0, 2.0),
        1.0,
    );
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

fn centered_column(card: Rect, max: f32) -> (f32, f32) {
    let width = (card.w - 56.0).min(max).max(220.0);
    let x = card.x + (card.w - width) * 0.5;
    (x, width)
}

fn footer_width(items: &[(&str, u32, Role)]) -> f32 {
    items
        .iter()
        .map(|(label, _, _)| {
            if label.chars().count() > 2 {
                84.0
            } else {
                72.0
            }
        })
        .sum::<f32>()
        + 8.0 * items.len().saturating_sub(1) as f32
}

fn custom_path(profile: &Value, kind: &str, path_key: &str) -> String {
    let path = text_of(profile, path_key);
    if text_of(profile, kind) == "custom" && !path.is_empty() {
        path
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

fn caret_for(shell: &Shell, id: u32) -> Option<usize> {
    if shell.focus_field == id {
        Some(shell.caret)
    } else {
        None
    }
}

fn field_len(shell: &Shell, id: u32) -> usize {
    match id {
        ID_NAME => shell.name.chars().count(),
        ID_INTERVAL => shell.interval_text.chars().count(),
        ID_LOW => shell.low_text.chars().count(),
        ID_ACCENT_HEX => shell.accent_text.chars().count(),
        _ => 0,
    }
}

fn field_value(shell: &Shell, id: u32) -> &str {
    match id {
        ID_NAME => &shell.name,
        ID_INTERVAL => &shell.interval_text,
        ID_LOW => &shell.low_text,
        ID_ACCENT_HEX => &shell.accent_text,
        _ => "",
    }
}

fn glyph_of(kind: &str) -> Glyph {
    match kind {
        "keyboard" => Glyph::Keyboard,
        "headphone" => Glyph::Headphone,
        "gamepad" => Glyph::Gamepad,
        "custom" => Glyph::Custom,
        _ => Glyph::Mouse,
    }
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn parse_u64(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

fn one(key: &str, value: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(key.to_owned(), value);
    map
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn candidate_from(value: &Value) -> Candidate {
    Candidate {
        name: text_of(value, "name"),
        vid: value.get("vid").and_then(Value::as_u64).unwrap_or(0) as u16,
        pid: value.get("pid").and_then(Value::as_u64).unwrap_or(0) as u16,
        seed: text_of(value, "seed"),
        evidence: text_of(value, "evidence"),
    }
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
        let _bar = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(35),
            &caption as *const COLORREF as *const core::ffi::c_void,
            4,
        );
        let _ink = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(36),
            &text as *const COLORREF as *const core::ffi::c_void,
            4,
        );
        let _border = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(34),
            &caption as *const COLORREF as *const core::ffi::c_void,
            4,
        );
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn area_max_scroll(text: &str, rect: Rect) -> f32 {
    let content = paint::area_height(text, (rect.w - 20.0).max(8.0));
    (content - (rect.h - 20.0)).max(0.0)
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
    let mode = match value
        .get("theme")
        .and_then(Value::as_str)
        .unwrap_or("system")
    {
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
            Some([
                u8::try_from(r).ok()?,
                u8::try_from(g).ok()?,
                u8::try_from(b).ok()?,
            ])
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

static PROBE_EXIT: AtomicI32 = AtomicI32::new(0);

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
    done: bool,
    timed_out: bool,
}

impl Probe {
    fn from_args() -> Option<Self> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if !args.iter().any(|item| item == "--anim-probe") {
            return None;
        }
        Some(Self {
            inject: args.iter().any(|item| item == "--inject"),
            started: None,
            warmup_left: 3,
            round: 0,
            segment: 0,
            arm: None,
            seg_index: 0,
            settle_frames: 0,
            samples: Vec::new(),
            done: false,
            timed_out: false,
        })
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
            probe.samples.push(ningora::hitch::Presented {
                t_us,
                top,
                bottom,
                light,
                round: 0,
                segment: 0,
            });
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
        probe.samples.push(ningora::hitch::Presented {
            t_us,
            top,
            bottom,
            light,
            round,
            segment,
        });
        probe.seg_index = probe.seg_index.saturating_add(1);
        if probe.inject && round == 0 && segment == 1 && probe.seg_index == 4 {
            std::thread::sleep(Duration::from_millis(40));
        }
        let settled = if segment == 3 {
            theme_done
        } else {
            marker_settled
        };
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
                self.theme.mode = if light {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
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

#[cfg(test)]
mod tests {
    use super::{centered_column, fitted_rect, image_key, summary_line, ICON_KINDS};
    use ningora::geom::Rect;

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
    fn centered_column_keeps_a_readable_minimum() {
        let card = Rect::new(200.0, 0.0, 400.0, 600.0);
        let (x, width) = centered_column(card, 560.0);
        assert!((width - 344.0).abs() < 0.01);
        assert!((x - 228.0).abs() < 0.01);
        // A narrow card must not squeeze the column below 220; the column then
        // keeps its minimum width and overflows the card on both sides.
        let narrow = Rect::new(0.0, 0.0, 200.0, 600.0);
        let (x, width) = centered_column(narrow, 560.0);
        assert!((width - 220.0).abs() < 0.01);
        assert!(x < 0.0);
    }

    #[test]
    fn summary_line_covers_empty_stale_and_fresh_snapshots() {
        assert_eq!(summary_line(0, 0, false), "还没有快照");
        assert_eq!(summary_line(7, 0, true), "第 7 次发布 · 快照已过期");
        let now = chrono::Local::now().timestamp_millis();
        assert_eq!(summary_line(3, now, false), "第 3 次发布 · 刚刚");
        assert_eq!(
            summary_line(3, now - 42_000, false),
            "第 3 次发布 · 42 秒前"
        );
        assert_eq!(
            summary_line(3, now - 5 * 60_000, false),
            "第 3 次发布 · 5 分钟前"
        );
        // A clock that went backwards must clamp to zero instead of a huge age.
        assert_eq!(summary_line(3, now + 10_000, false), "第 3 次发布 · 刚刚");
    }

    #[test]
    fn icon_kinds_have_labels_and_start_with_the_tray_glyphs() {
        assert_eq!(ICON_KINDS[0].0, "mouse");
        assert_eq!(ICON_KINDS[4].0, "custom");
        assert!(ICON_KINDS
            .iter()
            .all(|(id, label)| !id.is_empty() && !label.is_empty()));
    }
}
