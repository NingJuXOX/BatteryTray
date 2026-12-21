//! Studio window drawn with ningora.
//!
//! All three pages render from the typed PanelState through a declarative
//! ningora Ui. Theme is local; there is no theme operation.

use super::studio::{
    CandidateState, Command, DeviceDraft, Effect, OpenTarget, Outcome, PanelState, Session, TestPlan, UpdateInfo,
};
use super::update;
use crate::error::{BatteryTrayError, Result};
use crate::icon::TrayStyle;
#[cfg(not(test))]
use crate::platform::sync::{NamedMutex, TRAY_MUTEX_NAME};
use crate::platform::system::{AutostartState, PANEL_TITLE};
use ningora::anim::{Indicator, TrackId, CH_HOVER, CH_LIGHT, CH_PRESS, CH_REVEAL, HOVER, PRESS, REVEAL, THEME_ID};
use ningora::clipboard;
use ningora::frame::{self, Scene};
use ningora::geom::{mix, Rect};
use ningora::interact::{Glyph, Hot, HotKind, Role, Visual};
use ningora::paint::{self, Fonts};
use ningora::theme::{Theme, ThemeMode, ACCENTS};
use ningora::widgets;
use ningora::widgets::{GaugeMotion, GaugeStyle};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};

use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;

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
const ID_GAUGE_MOTION: u32 = 226;
const ID_OPEN_PROJECT: u32 = 230;
const ID_OPEN_LOG: u32 = 231;
const ID_UPDATE: u32 = 232;
const ID_OPEN_RELEASE: u32 = 233;
const ID_UPDATE_OK: u32 = 234;
const ID_UPDATE_CANCEL: u32 = 235;
const ID_UPDATE_PLATE: u32 = 236;
const ID_METHOD_AI: u32 = 300;
const ID_METHOD_JSON: u32 = 301;
const ID_REUSE: u32 = 302;
const ID_MODE: u32 = 303;
const ID_PREFER: u32 = 306;
const ID_UNLINK: u32 = 304;
const ID_CORRECTION: u32 = 305;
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
const ID_DELETE_CONFIRM: u32 = 348;
const ID_DELETE_CANCEL: u32 = 349;
const ID_DELETE_PLATE: u32 = 351;
const ID_NAME: u32 = 350;
const ID_REFERENCE: u32 = 352;
const ID_FORM_ENABLED: u32 = 360;
const ID_FORM_TRAY: u32 = 361;
const ID_FORM_NOTIFY: u32 = 362;
// Reserve 24 consecutive actions for candidates, above the wizard buttons.
const ID_CANDIDATE: u32 = 400;
const ID_ICON: u32 = 340;
const ID_ICON_TRAY: u32 = 380;
const TOAST_ID: u32 = 900;
const UPDATE_DIALOG_ID: u32 = 950;
const ID_THEME: u32 = 200;
const ID_ACCENT: u32 = 210;
const ID_ACCENT_HEX: u32 = 216;
const ID_PICK_ACCENT: u32 = 217;
const ID_PROTOCOL: u32 = 370;

/// Which modal overlay is on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    Update,
    SaveUnread,
    SendQuery(bool),
    ConfirmRead,
    Delete,
}

enum Pending {
    None,
    PickAccent,
    PickIcon { tray: bool },
    Open(OpenTarget),
    ReplaceExe { path: String, digest: [u8; 32], size: u64 },
}

#[derive(Clone, Debug, PartialEq)]
enum UiMessage {
    Activate(u32),
    Gauge(GaugeStyle),
    Tray(TrayStyle),
    SelectDevice(String),
    MoveDevice(String, String),
    Text(u32, String),
}

type PageUi = ningora::ui::Ui<UiMessage>;

pub(crate) struct Shell {
    session: Session,
    hwnd: isize,
    theme: Theme,
    accent_text: String,
    custom_colors: [u32; 16],
    anim: ningora::anim::AnimationManager,
    indicator: Indicator,
    gauges: devices::Gauges,
    tray_style: TrayStyle,
    state: Rc<PanelState>,
    draft: DeviceDraft,
    update: UpdateInfo,
    dialog: Option<DialogKind>,
    interval_text: String,
    low_text: String,
    /// 名字是程序自动填的（候选设备名或 JSON 的 name），用户手动改过后为 false。
    name_auto: bool,
    method: String,
    step: u8,
    candidates: Vec<CandidateState>,
    pick: usize,
    scan_request: u64,
    save_draft: Option<DeviceDraft>,
    trial_draft: Option<DeviceDraft>,
    correction: Option<String>,
    protocol_notes: Vec<&'static str>,
    review_text: String,
    delete_key: Option<String>,
    hits: Vec<Hot>,
    hover: u32,
    press: u32,
    pointer: (f32, f32),
    pages: [PageUi; A11Y_NAV.len()],
    page_press: bool,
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
    fn new(mut session: Session) -> Self {
        let cache_path = session.directory().join("ui-cache.json");
        let cache = read_appearance(&cache_path);
        let (mode, accent, style, animate) = load_theme(&cache);
        let custom_colors = serde_json::from_value(cache["custom_colors"].clone()).unwrap_or([0xFFFFFF; 16]);
        let mut theme = Theme::new(true);
        theme.mode = mode;
        theme.accent = accent;
        let mut anim = ningora::anim::AnimationManager::new();
        theme.snap(&mut anim);
        let state = session.state();
        let mut shell = Self {
            session,
            hwnd: 0,
            theme,
            accent_text: hex_color(accent),
            custom_colors,
            anim,
            indicator: Indicator::new(),
            gauges: devices::Gauges::new(style, animate, theme.high_contrast.is_some(), &state),
            tray_style: cached_tray_style(&cache),
            interval_text: state.interval.to_string(),
            low_text: state.low.to_string(),
            draft: DeviceDraft::blank(state.low),
            state,
            update: UpdateInfo::default(),
            dialog: None,
            name_auto: false,
            method: "ai".to_owned(),
            step: 0,
            candidates: Vec::new(),
            pick: 0,
            scan_request: 0,
            save_draft: None,
            trial_draft: None,
            correction: None,
            protocol_notes: Vec::new(),
            review_text: String::new(),
            delete_key: None,
            hits: Vec::new(),
            hover: 0,
            press: 0,
            pointer: (0.0, 0.0),
            pages: std::array::from_fn(|_| PageUi::new()),
            page_press: false,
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
            last_rect: Rect::new(0.0, 0.0, 1120.0, 760.0),
            probe: Probe::from_args(),
        };
        shell.load_form();
        shell
    }

    fn sync_state(&mut self, reload_form: bool) -> bool {
        let page = self.nav_index();
        let state = self.session.state();
        if !reload_form && self.state == state {
            return false;
        }
        let focus_changed = self.state.focus != state.focus;
        if page != self.nav_index() {
            self.cancel_page_pointer();
        }
        let editing = if self.dialog.is_none() && state.page == "settings" {
            self.page_ui().focused_key()
        } else {
            None
        };
        let editing_low = editing == Some("input-222");
        if editing != Some("input-220") {
            self.interval_text = state.interval.to_string();
        }
        if !editing_low {
            self.low_text = state.low.to_string();
        }
        self.gauges.sync(&state);
        if page != self.nav_index() {
            self.gauges.enter(self.session.page(), &state);
        }
        self.state = state;
        if reload_form || focus_changed {
            self.load_form();
        }
        true
    }

    fn load_form(&mut self) {
        self.scan_request = self.scan_request.wrapping_add(1);
        let selected = self
            .state
            .focus
            .as_deref()
            .and_then(|key| self.state.cards.iter().find(|c| c.device.key == key));
        self.draft = selected.map_or_else(|| DeviceDraft::blank(self.state.low), |c| c.device.clone());
        self.step = if selected.is_some() { 2 } else { 0 };
        self.protocol_changed();
        self.name_auto = false;
    }

    fn protocol_changed(&mut self) {
        self.trial_draft = None;
        self.correction = None;
        self.protocol_notes = self.draft.warnings();
    }

    fn switch_connection(&mut self, reuse: bool) {
        if self.session.busy() {
            self.raise_toast("请等待当前读取结束。");
            return;
        }
        if self.draft.editing_alternate {
            self.draft.json = std::mem::take(&mut self.draft.seed_json);
            self.draft.editing_alternate = false;
            self.draft.prefer_alternate = false;
            self.draft.reference.clear();
        } else {
            if !self
                .state
                .cards
                .iter()
                .any(|c| c.device.key == self.draft.key && c.device.json == self.draft.json)
            {
                self.raise_toast("请先保存主协议的修改。");
                return;
            }
            let target = if reuse {
                let Some(candidate) = self.candidates.get(self.pick) else {
                    self.raise_toast("请先选择备用连接。");
                    return;
                };
                Some(candidate)
            } else {
                None
            };
            if let Err(e) = self.draft.begin_alternate(target) {
                self.raise_toast(&e);
                return;
            }
        }
        self.step = 2;
        self.protocol_changed();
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
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => {
                TrackId::new(ID_SAVE_CANCEL, CH_REVEAL)
            }
            DialogKind::Delete => TrackId::new(ID_DELETE_CONFIRM, CH_REVEAL),
        }
    }

    /// Single source for the text painted by widgets::dialog and published
    /// to assistive technology, including the update excerpt length limit.
    fn dialog_text(&self, kind: DialogKind) -> (&'static str, String) {
        match kind {
            DialogKind::Update => {
                // 只取 release 概述段（首段纯文本）；完整变更留在 release 页。
                let mut excerpt = self.update.body.split("\n\n").next().unwrap_or("").trim().replace('`', "");
                if excerpt.chars().count() > 140 {
                    excerpt = excerpt.chars().take(140).collect::<String>() + "…";
                }
                (
                    "发现新版本",
                    format!(
                        "发现新版本 {}，当前 {}。是否下载并安装更新？\n{}",
                        self.update.tag,
                        env!("CARGO_PKG_VERSION"),
                        excerpt
                    ),
                )
            }
            DialogKind::SaveUnread => {
                let mut reason = self.review_text.chars().take(42).collect::<String>();
                if self.review_text.chars().count() > 42 {
                    reason.push('…')
                }
                if !reason.is_empty() {
                    reason.push('\n')
                }
                ("试读未通过", format!("{reason}只能保存为停用设备，重新启用时需试读。"))
            }
            DialogKind::SendQuery(_) => ("确认发送自定义查询", self.review_text.clone()),
            DialogKind::ConfirmRead => ("确认设备电量", format!("{}\n接收器可能返回旧值。读数一致后再保存。", self.review_text)),
            DialogKind::Delete => {
                let name = self
                    .state
                    .cards
                    .iter()
                    .find(|card| Some(&card.device.key) == self.delete_key.as_ref())
                    .map_or("这台设备", |card| card.device.name.as_str());
                ("删除设备", format!("确定删除「{name}」吗？托盘图标会在下一次刷新时移除。"))
            }
        }
    }

    fn open_dialog(&mut self, kind: DialogKind) {
        self.dialog = Some(kind);
        // The modal starts on its safe action, not on a destructive confirm.
        self.dialog_focus = Some(Self::dialog_cancel_id(kind));
        self.nav_focus = None;
        self.cancel_page_pointer();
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
            self.delete_key = None;
            self.dialog_focus = None;
            self.anim.set_goal(Self::dialog_track(kind), 0.0, REVEAL);
        }
    }

    fn dialog_layout(&self, kind: DialogKind) -> widgets::DialogLayout {
        widgets::dialog_layout(self.last_rect, self.dialog_reveal(kind), kind == DialogKind::SaveUnread)
    }

    fn dialog_reveal(&self, kind: DialogKind) -> f32 {
        self.anim.get(Self::dialog_track(kind))
    }

    fn dialog_plate_id(kind: DialogKind) -> u32 {
        match kind {
            DialogKind::Update => ID_UPDATE_PLATE,
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => ID_SAVE_CANCEL,
            DialogKind::Delete => ID_DELETE_PLATE,
        }
    }

    fn dialog_cancel_id(kind: DialogKind) -> u32 {
        match kind {
            DialogKind::Update => ID_UPDATE_CANCEL,
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => ID_SAVE_CANCEL,
            DialogKind::Delete => ID_DELETE_CANCEL,
        }
    }

    /// Left-to-right visual order; Tab and Shift+Tab cycle only these actions.
    fn dialog_actions(kind: DialogKind) -> &'static [u32] {
        match kind {
            DialogKind::Update => &[ID_UPDATE_CANCEL, ID_UPDATE_OK],
            DialogKind::SaveUnread => &[ID_SAVE_CANCEL, ID_SAVE_RETRY, ID_SAVE_FORCE],
            DialogKind::SendQuery(_) | DialogKind::ConfirmRead => &[ID_SAVE_CANCEL, ID_SAVE_FORCE],
            DialogKind::Delete => &[ID_DELETE_CANCEL, ID_DELETE_CONFIRM],
        }
    }

    fn dialog_node_for(kind: DialogKind, action_id: u32) -> Option<u64> {
        match kind {
            DialogKind::Delete => match action_id {
                ID_DELETE_CONFIRM => Some(A11Y_DIALOG_CONFIRM),
                ID_DELETE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                _ => None,
            },
            DialogKind::Update => match action_id {
                ID_UPDATE_OK => Some(A11Y_DIALOG_CONFIRM),
                ID_UPDATE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                _ => None,
            },
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => match action_id {
                ID_SAVE_FORCE => Some(A11Y_DIALOG_CONFIRM),
                ID_SAVE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                ID_SAVE_RETRY if kind == DialogKind::SaveUnread => Some(A11Y_DIALOG_EXTRA),
                _ => None,
            },
        }
    }

    fn dialog_action_for_node(&self, node: u64) -> Option<u32> {
        let kind = self.dialog?;
        let action_id = match node {
            A11Y_DIALOG_CONFIRM => match kind {
                DialogKind::Update => ID_UPDATE_OK,
                DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => ID_SAVE_FORCE,
                DialogKind::Delete => ID_DELETE_CONFIRM,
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
                if matches!(kind, DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead) {
                    self.save_draft = None;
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

    // Keep the draft separate from one-shot window actions. Only a test
    // accepted by the single worker may arm a save.
    fn prepare_test(&mut self, draft: DeviceDraft, save: bool) {
        if self.session.busy() {
            self.raise_toast("已有读取在进行，等它结束再试。");
            return;
        }
        match self.session.preview(&draft, save) {
            Err(e) => self.raise_toast(&e),
            Ok(TestPlan::Metadata) => self.call(Command::Save(draft)),
            Ok(TestPlan::Read) => self.start_test(draft, save, false),
            Ok(TestPlan::Confirm(text)) => {
                self.review_text = text;
                self.save_draft = Some(draft);
                self.open_dialog(DialogKind::SendQuery(save));
            }
        }
    }

    fn start_test(&mut self, draft: DeviceDraft, save: bool, confirmed: bool) {
        if self.session.busy() {
            return;
        }
        self.correction = None;
        self.trial_draft = Some(draft.clone());
        self.call(Command::Test { draft: draft.clone(), confirmed });
        self.save_draft = (save && self.session.busy()).then_some(draft);
    }

    fn finish_save_test(&mut self, eligible: bool) {
        let Some(draft) = self.save_draft.take() else { return };
        if draft != self.draft {
            self.raise_toast("设备信息已变化，请重新保存。");
            return;
        }
        if !eligible && draft.editing_alternate {
            self.raise_toast("备用连接试读未通过，主协议已保留。可复制纠错提示词。");
            return;
        }
        self.save_draft = Some(draft);
        self.open_dialog(if eligible {
            DialogKind::ConfirmRead
        } else {
            DialogKind::SaveUnread
        });
    }

    fn call(&mut self, command: Command) {
        let result = self.session.execute(command);
        self.apply_result(result);
    }

    fn apply_result(&mut self, result: Outcome) {
        match result {
            Err(message) | Ok(Effect::Notice(message)) => self.raise_toast(&message),
            Ok(Effect::None) => {}
            Ok(Effect::Started) => self.show_toast("正在读取…", Duration::from_secs(30)),
            Ok(Effect::Changed(message)) => {
                self.raise_toast(&message);
                self.sync_state(false);
            }
            Ok(Effect::Reordered) => {
                self.sync_state(false);
            }
            Ok(Effect::Saved) => {
                self.raise_toast(if self.draft.enabled {
                    "已保存。托盘下一次刷新会用到。"
                } else {
                    "已停用保存，启用时请重新试读。"
                });
                self.show_page("devices");
                self.sync_state(true);
            }
            Ok(Effect::Prompt(text)) => {
                self.raise_toast(if clipboard::copy(&text) {
                    "提示词已复制。"
                } else {
                    "提示词没能复制到剪贴板。"
                });
            }
            Ok(Effect::Icon { tray, path }) => {
                if tray {
                    self.draft.tray_icon = "custom".to_owned();
                    self.draft.tray_icon_path = path;
                } else {
                    self.draft.icon = "custom".to_owned();
                    self.draft.icon_path = path;
                }
            }
            Ok(Effect::Candidates(mut devices)) => {
                if self.session.focus().is_some() && self.step == 1 {
                    let target = serde_json::from_str::<Value>(&self.draft.json).unwrap_or_default();
                    devices.retain(|item| target["match"]["vid"] == item.vid && target["match"]["pid"] != item.pid);
                }
                self.pick = 0;
                self.candidates = devices;
            }
            Ok(Effect::Scanned { request_id, evidence }) => {
                if request_id == self.scan_request {
                    self.draft.evidence.push('\n');
                    self.draft.evidence.push_str(&evidence);
                    self.raise_toast("设备证据已更新，可以复制提示词。");
                }
            }
            Ok(Effect::Tested { line, eligible, correction }) => {
                self.correction = correction.filter(|_| self.trial_draft.as_ref() == Some(&self.draft));
                self.trial_draft = None;
                if self.save_draft.is_some() {
                    self.review_text = line;
                } else {
                    self.raise_toast(&line);
                }
                self.finish_save_test(eligible);
            }
            Ok(Effect::Update(info)) => {
                self.update = info;
                if self.update.asset.is_some() {
                    self.open_dialog(DialogKind::Update);
                }
            }
            Ok(Effect::Downloaded { path, digest, size }) => {
                self.pending = Pending::ReplaceExe { path, digest, size };
                self.raise_toast("下载完成，校验通过，正在准备替换。");
            }
        }
    }

    fn poll_job(&mut self) -> bool {
        let Some(result) = self.session.poll() else { return false };
        if self.toast == "正在读取…" {
            self.toast_until = Instant::now();
        }
        if result.is_err() {
            self.save_draft = None;
        }
        self.apply_result(result);
        true
    }

    /// JSON 导入时名字框空着（或还是上次自动填的）就取 JSON 的 name，省得再手打一遍。
    fn adopt_json_name(&mut self) {
        if !self.draft.name.is_empty() && !self.name_auto {
            return;
        }
        let Some(name) = json_device_name(&self.draft.json) else {
            return;
        };
        if self.draft.name != name {
            self.draft.name = name;
            self.name_auto = true;
        }
    }

    fn page_ui(&self) -> &PageUi {
        &self.pages[self.nav_index()]
    }

    fn page_ui_mut(&mut self) -> &mut PageUi {
        &mut self.pages[self.nav_index()]
    }

    fn content_rect(&self) -> Rect {
        Rect::new(
            RAIL_W + 16.0,
            HEADER,
            (self.last_rect.w - RAIL_W - 32.0).max(240.0),
            (self.last_rect.h - HEADER - 12.0).max(80.0),
        )
    }

    fn cancel_page_pointer(&mut self) {
        self.page_press = false;
        for page in &mut self.pages {
            page.cancel_pointer();
        }
    }

    fn apply_page_messages(&mut self) {
        for event in self.page_ui_mut().take_events() {
            self.apply_message(event.message);
        }
    }

    fn apply_message(&mut self, message: UiMessage) {
        match message {
            UiMessage::Activate(id) => self.activate(id),
            UiMessage::Tray(style) => {
                if self.page_owns(ID_GAUGE_MOTION) && self.tray_style != style {
                    self.tray_style = style;
                    self.save_theme();
                    #[cfg(not(test))]
                    crate::platform::tray::notify_style_changed();
                }
            }
            UiMessage::Gauge(style) => {
                if self.page_owns(ID_GAUGE_MOTION) {
                    self.gauges.style = style;
                    self.gauges.preview.reveal(0);
                    self.save_theme();
                }
            }
            UiMessage::SelectDevice(_) | UiMessage::MoveDevice(..)
                if self.dialog.is_some() || !matches!(self.session.page(), "devices" | "connect") => {}
            UiMessage::SelectDevice(key) => {
                if self.state.cards.iter().any(|card| card.device.key == key) {
                    self.session.set_focus(Some(key));
                    self.show_page("connect");
                    self.sync_state(true);
                }
            }
            UiMessage::MoveDevice(key, target) => self.call(Command::MoveDevice { key, target }),
            UiMessage::Text(ID_NAME, value) => {
                self.draft.name = value;
                self.name_auto = false;
            }
            UiMessage::Text(ID_REFERENCE, value) => {
                self.draft.reference = value;
                self.protocol_changed();
            }
            UiMessage::Text(ID_PROTOCOL, value) => {
                self.draft.json = value;
                self.protocol_changed();
            }
            UiMessage::Text(ID_INTERVAL, value) => self.interval_text = value,
            UiMessage::Text(ID_LOW, value) => self.low_text = value,
            UiMessage::Text(ID_ACCENT_HEX, value) if value.chars().count() <= 6 => {
                self.accent_text = value;
                if self.accent_text.len() == 6 {
                    if let Some(color) = preview_color(&self.accent_text) {
                        self.choose_accent(color);
                    }
                }
            }
            UiMessage::Text(..) => {}
        }
    }

    fn show_page(&mut self, page: &str) {
        if self.session.page() == page {
            return;
        }
        self.hits.clear();
        self.pointer_leave();
        self.press = 0;
        self.cancel_page_pointer();
        self.session.set_page(page);
        self.gauges.enter(page, &self.state);
        if page == "connect" {
            // Drop focus left in an editor without consuming the next Escape.
            let _ = self.page_ui_mut().key_with_modifiers(0x1B, false, false);
            let _ = self.page_ui_mut().take_events();
        }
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
                        | ID_GAUGE_MOTION
                        | ID_OPEN_PROJECT
                        | ID_OPEN_LOG
                        | ID_UPDATE
                        | ID_OPEN_RELEASE
                        | ID_ACCENT_HEX
                        | ID_PICK_ACCENT
                ) || (ID_THEME..ID_THEME + 3).contains(&id)
                    || (ID_ACCENT..ID_ACCENT + 6).contains(&id)
            }
            "connect" => {
                matches!(
                    id,
                    ID_ADD
                        | ID_METHOD_AI
                        | ID_METHOD_JSON
                        | ID_CORRECTION
                        | ID_REUSE
                        | ID_MODE
                        | ID_UNLINK
                        | ID_PREFER
                        | ID_SCAN
                        | ID_NEXT
                        | ID_BACK
                        | ID_TEST
                        | ID_PROMPT
                        | ID_SAVE
                        | ID_DELETE
                        | ID_PICK
                        | ID_PICK_TRAY
                        | ID_REFERENCE
                        | ID_NAME
                        | ID_FORM_ENABLED
                        | ID_FORM_TRAY
                        | ID_FORM_NOTIFY
                        | ID_PROTOCOL
                ) || (ID_CANDIDATE..ID_CANDIDATE + 24).contains(&id)
                    || (ID_ICON..ID_ICON + 5).contains(&id)
                    || (ID_ICON_TRAY..ID_ICON_TRAY + 5).contains(&id)
            }
            _ => matches!(id, ID_REFRESH | ID_ADD),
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
            ID_GAUGE_MOTION => {
                self.gauges.animate = !self.gauges.animate;
                self.gauges.preview.reveal(0);
                self.save_theme();
            }
            ID_REFRESH => {
                self.gauges.highlight();
                self.call(Command::Refresh);
            }
            ID_ADD => {
                self.session.set_focus(None);
                self.show_page("connect");
                self.sync_state(true);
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
                let enabled = self.state.autostart != AutostartState::Enabled;
                self.call(Command::SetAutostart(enabled));
            }
            ID_NOTIFY => {
                let enabled = !self.state.notify;
                self.call(Command::SetNotify(enabled));
            }
            ID_OPEN_PROJECT => self.pending = Pending::Open(OpenTarget::Project),
            ID_OPEN_LOG => self.pending = Pending::Open(OpenTarget::Log),
            ID_UPDATE => self.call(Command::CheckUpdate),
            ID_OPEN_RELEASE => self.pending = Pending::Open(OpenTarget::Release),
            ID_UPDATE_OK => {
                self.close_dialog();
                if let Some(asset) = self.update.asset.clone() {
                    self.show_toast("正在下载新版本…", Duration::from_secs(300));
                    self.call(Command::DownloadUpdate { tag: self.update.tag.clone(), asset });
                }
            }
            ID_UPDATE_CANCEL | ID_UPDATE_PLATE => self.close_dialog(),
            ID_DELETE_CANCEL | ID_DELETE_PLATE => self.close_dialog(),
            ID_DELETE_CONFIRM => {
                let target = self.delete_key.take();
                self.close_dialog();
                if let Some(key) = target.filter(|key| self.state.cards.iter().any(|card| &card.device.key == key)) {
                    self.call(Command::Delete(key));
                    self.session.set_focus(None);
                    self.show_page("devices");
                }
            }
            ID_CORRECTION => {
                if let Some(text) = self.correction.clone() {
                    self.apply_result(Ok(Effect::Prompt(text)))
                }
            }
            ID_REUSE if self.session.focus().is_some() && !self.draft.editing_alternate => {
                if self.session.busy() {
                    self.raise_toast("请等待当前读取结束。");
                    return;
                }
                self.step = 1;
                self.candidates.clear();
                self.call(Command::Candidates);
            }
            ID_MODE if self.session.focus().is_some() => self.switch_connection(false),
            ID_PREFER if self.draft.editing_alternate => {
                self.draft.prefer_alternate = !self.draft.prefer_alternate;
                self.raise_toast(if self.draft.prefer_alternate {
                    "确认保存后优先使用此连接。"
                } else {
                    "已恢复主连接优先。"
                });
            }
            ID_UNLINK if self.session.focus().is_some() && !self.draft.editing_alternate => {
                self.draft.remove_alternate = !self.draft.remove_alternate;
                self.raise_toast(if self.draft.remove_alternate {
                    "保存后移除备用连接。"
                } else {
                    "已撤销移除。"
                });
            }
            ID_METHOD_AI => {
                self.scan_request = self.scan_request.wrapping_add(1);
                self.draft.seed_json.clear();
                self.draft.evidence.clear();
                self.method = "ai".to_owned();
                self.step = 1;
                self.call(Command::Candidates);
            }
            ID_METHOD_JSON => {
                self.scan_request = self.scan_request.wrapping_add(1);
                self.draft.seed_json.clear();
                self.draft.evidence.clear();
                self.method = "json".to_owned();
                self.step = 2;
            }
            ID_SCAN => self.call(Command::Candidates),
            ID_NEXT if self.session.focus().is_some() && self.step == 1 => self.switch_connection(true),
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
            ID_BACK if self.session.focus().is_some() => self.step = 2,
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
                if self.draft.key.is_empty() && self.draft.name.trim().is_empty() && !self.draft.json.trim().is_empty() {
                    self.draft.name = "新设备".into();
                    self.name_auto = true;
                }
                let draft = self.draft.clone();
                self.prepare_test(draft, false);
            }
            ID_PROMPT => {
                let draft = self.draft.clone();
                self.call(Command::Prompt(draft));
            }
            ID_SAVE => {
                self.adopt_json_name();
                let draft = self.draft.clone();
                self.prepare_test(draft, true);
            }
            ID_SAVE_CANCEL => {
                self.save_draft = None;
                self.close_dialog();
            }
            ID_SAVE_RETRY => {
                self.close_dialog();
                if let Some(draft) = self.save_draft.take() {
                    self.prepare_test(draft, true);
                }
            }
            ID_SAVE_FORCE => {
                let kind = self.dialog;
                self.close_dialog();
                if let Some(mut draft) = self.save_draft.take() {
                    if draft != self.draft {
                        self.raise_toast("设备信息已变化，请重新试读。");
                        return;
                    }
                    match kind {
                        Some(DialogKind::SendQuery(save)) => self.start_test(draft, save, true),
                        Some(DialogKind::ConfirmRead) => self.call(Command::Save(draft)),
                        Some(DialogKind::SaveUnread) => {
                            draft.enabled = false;
                            draft.show_in_tray = false;
                            self.draft.enabled = false;
                            self.draft.show_in_tray = false;
                            self.call(Command::Save(draft));
                        }
                        _ => {}
                    }
                }
            }
            ID_DELETE => {
                self.delete_key = self.session.focus().map(str::to_owned);
                if self.delete_key.is_some() {
                    self.open_dialog(DialogKind::Delete);
                } else {
                    self.raise_toast("先选中一台设备。");
                }
            }
            ID_PICK_ACCENT => self.pending = Pending::PickAccent,
            ID_PICK => self.pending = Pending::PickIcon { tray: false },
            ID_PICK_TRAY => self.pending = Pending::PickIcon { tray: true },
            ID_FORM_ENABLED => self.draft.enabled = !self.draft.enabled,
            ID_FORM_TRAY => self.draft.show_in_tray = !self.draft.show_in_tray,
            ID_FORM_NOTIFY => self.draft.notify = !self.draft.notify,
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
            self.save_theme();
            return;
        }
        if (ID_ACCENT..ID_ACCENT + 6).contains(&id) {
            let index = (id - ID_ACCENT) as usize;
            if let Some(accent) = ACCENTS.get(index) {
                self.choose_accent(accent.0);
            }
            return;
        }
        if (ID_ICON..ID_ICON + 5).contains(&id) {
            self.draft.icon = ICON_KINDS[(id - ID_ICON) as usize].0.to_owned();
            if self.draft.icon != "custom" {
                self.draft.icon_path.clear();
            }
            return;
        }
        if (ID_ICON_TRAY..ID_ICON_TRAY + 5).contains(&id) {
            self.draft.tray_icon = ICON_KINDS[(id - ID_ICON_TRAY) as usize].0.to_owned();
            if self.draft.tray_icon != "custom" {
                self.draft.tray_icon_path.clear();
            }
            return;
        }
        if (ID_CANDIDATE..ID_CANDIDATE + 24).contains(&id) {
            self.pick = (id - ID_CANDIDATE) as usize;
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
        if self.draft.name.is_empty() || self.name_auto {
            self.draft.name = name;
            self.name_auto = true;
        }
        if self.draft.seed_json != item.seed_json {
            self.draft.reference.clear();
        }
        self.draft.seed_json = item.seed_json.clone();
        self.draft.evidence = evidence;
        self.protocol_changed();
        self.scan_request = self.scan_request.wrapping_add(1);
        // The protocol box stays empty until the user pastes their own JSON;
        // the 提示词 button covers the "I need a starting point" case.
        self.call(Command::Scan { vid, pid, request_id: self.scan_request });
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
            let plate = self.dialog_layout(kind).card;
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

    fn controls_moving(&self) -> bool {
        self.anim.moving() || self.pages.iter().any(PageUi::wants_frames) || !self.indicator.settled() || self.probe_hot()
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
            "settings" => "外观和电量动效仅保存在这台电脑上。".to_owned(),
            "connect" => {
                if self.session.focus().is_some() {
                    if self.step == 1 {
                        "选择同一设备的另一种连接模式。请核对型号和 PID。"
                    } else if self.draft.editing_alternate {
                        "正在编辑备用连接。确认后单独保存，返回主连接会放弃本次更改。"
                    } else if self.draft.remove_alternate {
                        "保存后将移除备用连接，主连接保持不变。"
                    } else if self.draft.alternate_json.is_empty() {
                        "可将已验证的协议复用到同一设备的另一种连接模式。"
                    } else {
                        "已绑定备用连接。两种连接同时存在时优先使用主连接。"
                    }
                    .to_owned()
                } else {
                    match self.step {
                        0 => "先选择一种导入方式。两种方式都会验证设备是否真的能读出电量。",
                        1 => "插拔设备后点「刷新」核对列表，选中后点「下一步」。",
                        2 => {
                            if self.method == "ai" {
                                "复制提示词交给 AI，或直接粘贴协议 JSON。可以先试读，再进入下一步。"
                            } else {
                                "粘贴协议 JSON 后，可以先试读，再进入下一步。"
                            }
                        }
                        _ => "改好名称和图标再保存。保存时会先试读电量。",
                    }
                    .to_owned()
                }
            }
            _ => summary_line(self.state.sequence, self.state.published_ms, self.state.stale),
        }
    }

    fn paint_page(&mut self, paint: &mut widgets::Paint<'_>, mut origin: Rect) {
        let view = match self.session.page() {
            "settings" => {
                origin.h = origin.h.max(120.0);
                paint::fill(paint.target, origin, 16.0, paint.palette.card, 1.0);
                self.settings_view()
            }
            "connect" => self.connect_view(origin),
            _ => self.devices_view(origin),
        };
        let viewport = ningora::ui::Size2::new(origin.w, origin.h.max(1.0));
        self.page_ui_mut()
            .paint_scrolled_at(&view, paint.target, paint.fonts, paint.palette, viewport, origin.x, origin.y);
    }

    fn paint_rail(&mut self, paint: &mut widgets::Paint<'_>) {
        let nav = Self::rail_rect();
        let index = self.nav_index();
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
                icons: Some(&[Glyph::Devices, Glyph::Plug, Glyph::Gear]),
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
            let layout = self.dialog_layout(kind);
            let (title, body) = self.dialog_text(kind);
            let root = NodeId::from_raw(A11Y_DIALOG_ROOT);
            let root_key = match kind {
                DialogKind::Update => "dialog-update",
                DialogKind::SaveUnread => "dialog-save-unread",
                DialogKind::SendQuery(_) => "dialog-query",
                DialogKind::ConfirmRead => "dialog-confirm-read",
                DialogKind::Delete => "dialog-delete",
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
                bounds: layout.card,
                visible: true,
            }];
            let mut button = |node: u64, key: &str, action_id: u32, label: &str, bounds: Rect| {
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
                    bounds,
                    visible: true,
                });
            };
            button(A11Y_DIALOG_CANCEL, "dialog-cancel", Self::dialog_cancel_id(kind), "取消", layout.cancel);
            if let Some(extra) = layout.extra {
                button(A11Y_DIALOG_EXTRA, "dialog-retry", ID_SAVE_RETRY, "再次试读", extra);
            }
            let (confirm_action, confirm_label) = match kind {
                DialogKind::SaveUnread => (ID_SAVE_FORCE, "停用保存"),
                DialogKind::SendQuery(_) => (ID_SAVE_FORCE, "确认发送"),
                DialogKind::ConfirmRead => (ID_SAVE_FORCE, "一致，保存"),
                DialogKind::Update => (ID_UPDATE_OK, "确定"),
                DialogKind::Delete => (ID_DELETE_CONFIRM, "删除"),
            };
            button(A11Y_DIALOG_CONFIRM, "dialog-confirm", confirm_action, confirm_label, layout.confirm);
            self.accessibility_nodes = nodes;
            return;
        }
        let page_nodes = self.page_ui().accessibility();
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

    fn replace_executable(&mut self, staged: &str, digest: &[u8; 32], size: u64) {
        match update::start_install(Path::new(staged), size, digest) {
            Ok(()) => std::process::exit(0),
            Err(error) => self.raise_toast(&error),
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
        // Apply DWM colours before the first frame, outside the entrance animation.
        self.sync_caption(hwnd);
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
        self.gauges.high_contrast = contrast.is_some();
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
        let handled = self.page_ui_mut().accessibility_action(node, action.clone());
        if handled {
            self.apply_page_messages();
        }
        handled
    }

    fn hand_cursor(&self) -> bool {
        self.hover != 0 || (self.dialog.is_none() && self.page_ui().hovered_interactive() && !self.page_ui().hovered_text())
    }

    fn text_cursor(&self) -> bool {
        self.dialog.is_none() && self.page_ui().hovered_text()
    }

    fn ime_caret(&self) -> Option<Rect> {
        if self.dialog.is_none() {
            self.page_ui().text_caret()
        } else {
            None
        }
    }

    fn inline_ime(&self) -> bool {
        self.dialog.is_none() && self.page_ui().inline_ime()
    }

    fn ime_preedit(&mut self, text: &str, cursor: usize) -> bool {
        self.page_ui_mut().ime_preedit(text, cursor)
    }

    fn ime_commit(&mut self, text: &str) -> bool {
        let handled = self.page_ui_mut().ime_commit(text);
        self.apply_page_messages();
        handled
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
        self.poll_job();
        self.theme.sync(&mut self.anim);
        let now = Instant::now();
        let mut moving = self.anim.tick(now, dt);
        for page in &mut self.pages {
            moving |= page.tick(now, dt);
        }
        let line = self.indicator.tick(dt);
        moving |= self.gauges.tick(self.session.page(), dt);
        // A settled toast stays visible without a frame loop. The idle timer
        // starts its fade-out, and a completed worker posts its own wake-up.
        moving || line || self.probe_hot()
    }

    fn wants_frames(&self) -> bool {
        self.controls_moving() || self.gauges.moving(self.session.page())
    }

    fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        self.pointer = (x, y);
        if self.dialog.is_none() {
            if self.page_press || self.content_rect().contains(x, y) {
                if self.hover != 0 {
                    self.aim(self.hover, CH_HOVER, 0.0);
                    self.hover = 0;
                }
                let before = self.page_ui().hovered();
                self.page_ui_mut().pointer_move(x, y);
                if self.session.page() == "devices" && !self.page_press && before != self.page_ui().hovered() {
                    if let Some(key) = self.pages[self.nav_index()].hovered_key() {
                        self.gauges.hover(key);
                    }
                }
                return true;
            }
            self.page_ui_mut().pointer_leave();
        }
        self.update_hover(x, y)
    }

    fn pointer_leave(&mut self) {
        self.page_ui_mut().pointer_leave();
        if self.hover != 0 {
            self.aim(self.hover, CH_HOVER, 0.0);
            self.hover = 0;
        }
    }

    fn pointer_down(&mut self, x: f32, y: f32) -> bool {
        self.nav_focus = None;
        if self.dialog.is_none() && self.content_rect().contains(x, y) {
            self.page_ui_mut().pointer_down(x, y);
            if self.state.cards.len() > 1 {
                match self.session.page() {
                    "devices" => {
                        self.page_ui_mut()
                            .begin_reorder_with_radius("device-", widgets::power_card_radius, UiMessage::MoveDevice)
                    }
                    "connect" => self.page_ui_mut().begin_reorder("device-choice-", 8.0, UiMessage::MoveDevice),
                    _ => {}
                }
            }
            self.page_press = true;
        } else {
            let id = self.hit_at(x, y).unwrap_or(0);
            self.press = id;
            if id != 0 {
                self.aim(id, CH_PRESS, 1.0);
            }
            if self.dialog.is_some_and(|kind| Self::dialog_actions(kind).contains(&id)) {
                self.dialog_focus = Some(id);
            }
        }
        true
    }

    fn pointer_up(&mut self, x: f32, y: f32) -> bool {
        if std::mem::take(&mut self.page_press) && self.dialog.is_none() {
            self.page_ui_mut().pointer_up(x, y);
            self.apply_page_messages();
        } else {
            let pressed = std::mem::take(&mut self.press);
            if pressed != 0 {
                self.aim(pressed, CH_PRESS, 0.0);
                if self.hit_at(x, y) == Some(pressed) {
                    self.activate(pressed);
                }
            }
        }
        true
    }

    fn wheel(&mut self, delta: i32) {
        let (x, y) = self.pointer;
        if self.dialog.is_none() && self.content_rect().contains(x, y) {
            self.page_ui_mut().wheel(delta, 48.0);
        }
    }

    fn key(&mut self, vk: u16, shift: bool) -> bool {
        if self.dialog.is_some() {
            return self.dialog_key(vk, shift);
        }
        if vk == 0x1B && self.page_press && self.page_ui().focused_key().is_some_and(|key| key.starts_with("device-")) {
            self.cancel_page_pointer();
            return true;
        }
        let handled = self.page_ui_mut().key_with_modifiers(vk, shift, ctrl_down());
        self.apply_page_messages();
        if handled || vk != 0x1B {
            return handled;
        }
        if self.session.page() == "connect" && self.session.focus().is_some() && self.step == 1 {
            self.step = 2;
        } else if self.session.page() == "connect" && self.session.focus().is_none() && self.step > 0 {
            self.step -= 1;
        } else if self.session.page() != "devices" {
            self.show_page("devices");
        }
        true
    }

    fn insert_char(&mut self, ch: char) -> bool {
        if self.dialog.is_some() {
            return true;
        }
        let handled = self.page_ui_mut().insert_char(ch);
        if handled {
            self.apply_page_messages();
        }
        handled
    }

    fn paint(&mut self, target: &ID2D1HwndRenderTarget, fonts: &Fonts, w: f32, h: f32) {
        let start = self.probe.as_ref().map(|_| Instant::now());
        self.last_rect = Rect::new(0.0, 0.0, w, h);
        let palette = self.theme.palette(&self.anim);
        paint::clear(target, palette.bg);
        let mut hits = std::mem::take(&mut self.hits);
        hits.clear();
        let content = self.content_rect();
        let span = widgets::nav_marker_span(Self::rail_rect(), A11Y_NAV.len(), self.nav_index());
        self.indicator.retarget(span.0, span.1);
        let transition = self.indicator.page_transition();
        let dy = transition.offset_y;
        {
            let mut paint = widgets::Paint { target, fonts, palette, hits: &mut hits };
            // Match the UI runtime's allowance for outer focus rings.
            paint::clip_push(target, content.inset(-7.0));
            let prepare_start = self.probe.as_ref().filter(|probe| probe.warmup_left == 0).map(|_| {
                paint::meter_set(true);
                Instant::now()
            });
            self.paint_page(&mut paint, Rect { y: content.y + dy, ..content });
            if let Some(start) = prepare_start {
                paint::meter_set(false);
                if let (Some(end), Some(probe)) = (self.page_ui().prepared_at(), &mut self.probe) {
                    probe.prepare_us.push(end.saturating_duration_since(start).as_micros());
                }
            }
            paint::clip_pop(target);
        }
        hits.retain(|hot| overlaps(hot.rect, content));
        {
            let mut paint = widgets::Paint { target, fonts, palette, hits: &mut hits };
            paint::fill(target, Rect::new(0.0, 0.0, RAIL_W, h), 0.0, palette.rail, 1.0);
            paint::fill(target, Rect::new(RAIL_W - 1.0, 0.0, 1.0, h), 0.0, palette.line, 0.50);
            paint::fill(target, Rect::new(RAIL_W, 0.0, (w - RAIL_W).max(0.0), HEADER - 7.0), 0.0, palette.bg, 1.0);
            self.paint_rail(&mut paint);
            let title = self.page_title();
            let sub = self.page_sub();
            paint::text(target, &fonts.title, title, Rect::new(RAIL_W + 28.0, 16.0 + dy, 280.0, 40.0), palette.text, 1.0);
            let subtitle = Rect::new(RAIL_W + 28.0, 58.0 + dy, (w - RAIL_W - 250.0).max(160.0), 24.0);
            widgets::muted(&mut paint, subtitle, &sub);
            if self.session.page() == "devices" {
                if self.state.cards.len() > 1 {
                    widgets::accent_suffix(&mut paint, subtitle, &sub, "·  拖动卡片可排序，顺序自动保存");
                }
                let count = self.state.cards.len();
                let amount = format!("{count} 台");
                let chip = Rect::new(RAIL_W + 83., 25. + dy, if count < 10 { 42. } else { 58. }, 22.);
                paint::fill(target, chip, 11., palette.muted, 0.09);
                paint::text(target, &fonts.caption_center, &amount, chip, palette.muted, 1.);
                widgets::action_button(
                    &mut paint,
                    Rect::new(w - 228.0, 28.0 + dy, 96.0, 38.0),
                    "刷新",
                    Some(Glyph::Refresh),
                    Role::Subtle,
                    self.visual(ID_REFRESH),
                    Some(ID_REFRESH),
                );
                widgets::action_button(
                    &mut paint,
                    Rect::new(w - 122.0, 28.0 + dy, 96.0, 38.0),
                    "接入",
                    Some(Glyph::Add),
                    Role::Primary,
                    self.visual(ID_ADD),
                    Some(ID_ADD),
                );
            }
            if transition.fade > 0.0 {
                paint::fill(target, Rect::new(RAIL_W, 0.0, w - RAIL_W, h), 0.0, palette.bg, transition.fade);
            }
            let reveal = self.anim.get(TrackId::new(TOAST_ID, CH_REVEAL));
            if reveal > 0.01 && !self.toast.is_empty() {
                widgets::toast_bubble(&mut paint, Rect::new(w - 360.0, h - 64.0, 320.0, 40.0), &self.toast, reveal);
            }
            if let Some(kind) = self.dialog {
                let reveal = self.dialog_reveal(kind);
                if reveal > 0.01 {
                    let plate = self.dialog_layout(kind).card;
                    paint
                        .hits
                        .push(Hot { id: Self::dialog_plate_id(kind), rect: plate, disabled: false, kind: HotKind::Click });
                    let (title, body) = self.dialog_text(kind);
                    let (danger, confirm_label, ok_id, extra) = match kind {
                        DialogKind::Update => (false, "", ID_UPDATE_OK, None),
                        DialogKind::Delete => (true, "删除", ID_DELETE_CONFIRM, None),
                        DialogKind::SendQuery(_) => (true, "确认发送", ID_SAVE_FORCE, None),
                        DialogKind::ConfirmRead => (false, "一致，保存", ID_SAVE_FORCE, None),
                        DialogKind::SaveUnread => (
                            true,
                            "停用保存",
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
        if let Some(probe) = self.probe.as_mut() {
            if probe.idle_until.is_some_and(|until| Instant::now() >= until) {
                probe.idle_until = None;
                return true;
            }
        }
        // session.state() reads profiles, config and the snapshot. Doing that
        // on the UI thread while a transition is on screen drops one frame.
        // A card highlight can last longer than a refresh. Keep receiving
        // new snapshots during it so a hovering pointer cannot stall updates.
        if self.controls_moving() {
            return false;
        }
        let had_toast = !self.toast.is_empty();
        self.retire_toast();
        let toast_changed = had_toast && (self.toast.is_empty() || self.anim.moving());
        let completed = self.poll_job();
        self.sync_state(false) || toast_changed || completed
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
            Pending::PickIcon { tray } => self.call(Command::PickIcon { tray }),
            Pending::Open(target) => self.call(Command::Open(target)),
            Pending::None => {}
            Pending::PickAccent => self.pick_accent(),
            Pending::ReplaceExe { path, digest, size } => self.replace_executable(&path, &digest, size),
        }
    }
}

fn draw_art(paint: &mut widgets::Paint<'_>, rect: Rect, icon: &str, path: &str, px: u32) {
    if !draw_picture(paint, rect, path, px) {
        widgets::device_icon(paint, rect, glyph_of(icon), true);
    }
}

fn draw_picture(paint: &widgets::Paint<'_>, rect: Rect, path: &str, px: u32) -> bool {
    if path.is_empty() {
        return false;
    }
    // custom_glyph_rgba centres the source on a square canvas at this scale.
    let key = image_key(path, px);
    let dest = rect.fit(px, px);
    if paint::image(paint.target, key, &[], 0, 0, dest, 1.0) {
        return true;
    }
    // An unavailable image should not cause a filesystem read on every animation frame.
    thread_local! {
        static FAILED:std::cell::RefCell<Vec<(u64,Instant)>>=const {std::cell::RefCell::new(Vec::new())};
    }
    let skip = FAILED.with(|slot| {
        let mut misses = slot.borrow_mut();
        misses.retain(|(_, at)| at.elapsed() < Duration::from_secs(3));
        misses.iter().any(|&(id, _)| id == key)
    });
    if skip {
        return false;
    }
    let Ok(image) = crate::icon::custom_glyph_rgba(Path::new(path), px) else {
        FAILED.with(|slot| slot.borrow_mut().push((key, Instant::now())));
        return false;
    };
    paint::image(paint.target, key, image.as_raw(), image.width(), image.height(), dest, 1.)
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

fn summary_line(sequence: u64, published_ms: i64, stale: bool) -> String {
    if stale {
        return "读数已过期".to_owned();
    }
    if sequence == 0 {
        return "等待首次读取".to_owned();
    }
    let age = (chrono::Local::now().timestamp_millis() - published_ms).max(0) / 1000;
    let when = if age < 5 {
        "刚刚".to_owned()
    } else if age < 60 {
        format!("{age} 秒前")
    } else {
        format!("{} 分钟前", age / 60)
    };
    format!("{when}更新")
}

fn autostart_hint(state: AutostartState) -> &'static str {
    match state {
        AutostartState::Enabled => "已开启。下次登录会启动托盘。",
        AutostartState::Disabled => "快捷方式在，但启动项被关掉了。",
        AutostartState::Mismatch => "和系统不一致。",
    }
}

const ICON_KINDS: [(&str, &str); 5] = [
    ("mouse", "鼠标"),
    ("keyboard", "键盘"),
    ("headphone", "耳机"),
    ("gamepad", "手柄"),
    ("custom", "图片"),
];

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

fn hex_color(color: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", color[0], color[1], color[2])
}

fn ctrl_down() -> bool {
    // SAFETY: GetKeyState reads the calling thread's key state. VK_CONTROL is 0x11.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0 }
}

fn read_appearance(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

fn motion_preference(value: &Value) -> bool {
    value.get("gauge_motion").and_then(Value::as_bool).unwrap_or(true)
}

fn cached_tray_style(cache: &Value) -> TrayStyle {
    serde_json::from_value(cache["tray_style"].clone()).unwrap_or_default()
}

pub(crate) fn tray_style(directory: &Path) -> TrayStyle {
    cached_tray_style(&read_appearance(&directory.join("ui-cache.json")))
}

fn load_theme(value: &Value) -> (ThemeMode, [u8; 3], GaugeStyle, bool) {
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
    let style = devices::STYLES
        .iter()
        .find(|(_, key, _)| value.get("gauge").and_then(Value::as_str) == Some(*key))
        .map(|&(style, _, _)| style)
        .unwrap_or_default();
    (mode, accent, style, motion_preference(value))
}

impl Shell {
    fn save_theme(&self) {
        let mode = match self.theme.mode {
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
            ThemeMode::System => "system",
        };
        let value = json!({
            "theme": mode,
            "accent": self.theme.accent,
            "custom_colors": self.custom_colors,
            "gauge": devices::STYLES.iter().find(|(style,_,_)|*style==self.gauges.style).map(|(_,key,_)|key),
            "gauge_motion": self.gauges.animate,
            "tray_style":self.tray_style,
        });
        if let Ok(text) = serde_json::to_string_pretty(&value) {
            let _wrote = std::fs::write(&self.cache_path, text);
        }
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
    idle_until: Option<Instant>,
    idle_frames: usize,
    rounds: u8,
    prepare_us: Vec<u128>,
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
        let mut probe = Self::new(args.iter().any(|item| item == "--inject"));
        if args.iter().any(|item| item == "--probe-idle") {
            probe.idle_until = Some(Instant::now() + Duration::from_secs(10));
        }
        if args.iter().any(|item| item == "--probe-long") {
            probe.rounds = 64;
        }
        Some(probe)
    }

    fn new(inject: bool) -> Self {
        Self {
            inject,
            started: None,
            idle_until: None,
            idle_frames: 0,
            rounds: PROBE_ROUNDS,
            prepare_us: Vec::new(),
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

    fn timeout(&self) -> Duration {
        Duration::from_secs(20 * u64::from(self.rounds) / u64::from(PROBE_ROUNDS))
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
            ("prepare", self.prepare_us.clone()),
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
        self.probe
            .as_ref()
            .is_some_and(|probe| !probe.done && probe.idle_until.is_none())
    }

    fn record_probe(&mut self, at: Instant) -> ProbeAction {
        let (top, bottom) = self.indicator.span();
        let light = self.anim.get(TrackId::new(THEME_ID, CH_LIGHT));
        let marker_settled = self.indicator.settled();
        let theme_done = self.theme_settled();
        let Some(probe) = self.probe.as_mut() else {
            return ProbeAction::None;
        };
        if probe.idle_until.is_some() {
            probe.idle_frames += 1;
            return ProbeAction::None;
        }
        if probe.started.is_none() {
            probe.started = Some(at);
        }
        let origin = probe.started.unwrap_or(at);
        let elapsed = at.saturating_duration_since(origin);
        let t_us = i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX);
        if elapsed > probe.timeout() {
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
                if probe.round >= probe.rounds {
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
        text.push_str(&format!(
            "devices={} custom={} readings={} idle_frames={}\n",
            self.state.cards.len(),
            self.state
                .cards
                .iter()
                .filter(|card| !card.device.icon_path.is_empty())
                .count(),
            self.state.cards.iter().filter(|card| card.percent.is_some()).count(),
            probe.idle_frames,
        ));
        if probe.timed_out {
            let line = format!(
                "FAIL timeout round={} segment={} frame=0 dt_ms={}.0 median_ms=0.0\n",
                probe.round,
                ningora::hitch::segment_name(probe.segment),
                probe.timeout().as_millis(),
            );
            text.insert_str(0, &line);
        }
        let failed = probe.timed_out || ningora::hitch::failed(&probe.samples);
        let report = std::env::var_os("BATTERYTRAY_PROBE_REPORT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(PROBE_REPORT));
        let directory = report.parent().unwrap_or_else(|| Path::new("."));
        if std::fs::create_dir_all(directory)
            .and_then(|()| std::fs::write(&report, &text))
            .is_err()
        {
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
        println!("report={}", report.display());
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
    use super::{image_key, json_device_name, summary_line, ICON_KINDS};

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
    fn summary_line_covers_empty_stale_and_fresh_snapshots() {
        assert_eq!(summary_line(0, 0, false), "等待首次读取");
        assert_eq!(summary_line(7, 0, true), "读数已过期");
        let now = chrono::Local::now().timestamp_millis();
        assert_eq!(summary_line(3, now, false), "刚刚更新");
        assert_eq!(summary_line(3, now - 42_000, false), "42 秒前更新");
        assert_eq!(summary_line(3, now - 5 * 60_000, false), "5 分钟前更新");
        // A clock that went backwards must clamp to zero instead of a huge age.
        assert_eq!(summary_line(3, now + 10_000, false), "刚刚更新");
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

    #[test]
    fn scan_evidence_is_applied_only_to_the_current_selection() -> Result<(), Box<dyn std::error::Error>> {
        let directory = crate::test_support::temp_dir()?;
        let session = super::Session::open("connect", None, crate::config::ConfigStore::new(directory.path().to_path_buf()));
        let mut shell = super::Shell::new(session);
        shell.scan_request = 42;
        shell.draft.evidence = "selected device".to_owned();
        shell.apply_result(Ok(super::Effect::Scanned { request_id: 41, evidence: "wrong device".to_owned() }));
        assert_eq!(shell.draft.evidence, "selected device");
        shell.apply_result(Ok(super::Effect::Scanned { request_id: 42, evidence: "raw feature bytes".to_owned() }));
        assert!(shell.draft.evidence.contains("raw feature bytes"));
        shell.load_form();
        shell.apply_result(Ok(super::Effect::Scanned { request_id: 42, evidence: "late evidence".to_owned() }));
        assert!(!shell.draft.evidence.contains("late evidence"));
        Ok(())
    }
}
