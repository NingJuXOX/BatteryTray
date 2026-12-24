//! Studio window drawn with ningora.
//!
//! All three pages render from the typed PanelState through a declarative
//! ningora Ui. Theme is local; there is no theme operation. Submodules own
//! actions (`actions.rs`), modal dialogs (`dialog.rs`), host UIA (`a11y.rs`),
//! appearance/theme persistence (`appearance.rs`), the three pages
//! (`devices.rs`, `connect.rs`, `settings.rs`), and the feature-gated
//! animation probe (`probe.rs`).

use super::studio::{CandidateState, Command, DeviceDraft, OpenTarget, PanelState, Session, UpdateInfo};
use super::update;
use crate::error::{BatteryTrayError, Result};
use crate::icon::TrayStyle;
#[cfg(not(test))]
use crate::platform::sync::{NamedMutex, TRAY_MUTEX_NAME};
use crate::platform::system::{AutostartState, PANEL_TITLE};
use ningora::anim::{Indicator, TrackId, CH_HOVER, CH_LIGHT, CH_PRESS, CH_REVEAL, HOVER, PRESS, REVEAL, THEME_ID};
use ningora::frame::{self, Scene};
use ningora::geom::Rect;
use ningora::interact::{Glyph, Hot, Role, Visual};
use ningora::paint::{self, Fonts};
use ningora::theme::Theme;
use ningora::widgets::{self, GaugeMotion, GaugeStyle};
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;

mod a11y;
mod actions;
mod appearance;
mod connect;
mod devices;
mod dialog;
#[cfg(test)]
mod headless;
#[cfg(test)]
mod live_uia;
#[cfg(feature = "anim-probe")]
mod probe;
mod settings;

use a11y::*;
pub(crate) use appearance::tray_style;
use appearance::*;
use dialog::DialogKind;
#[cfg(feature = "anim-probe")]
pub(crate) use probe::probe_exit_code;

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

const ICON_KINDS: [(&str, &str); 4] = [
    ("mouse", "鼠标"),
    ("keyboard", "键盘"),
    ("headphone", "耳机"),
    ("gamepad", "手柄"),
];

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
    #[cfg(feature = "anim-probe")]
    probe: Option<probe::Probe>,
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
            #[cfg(feature = "anim-probe")]
            probe: probe::Probe::from_args(),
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
        #[cfg(feature = "anim-probe")]
        let probing = self.probe_hot();
        #[cfg(not(feature = "anim-probe"))]
        let probing = false;
        self.anim.moving() || self.page_ui().wants_frames() || !self.indicator.settled() || probing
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
            "settings" => "外观和动效仅在本机生效".to_owned(),
            "connect" if self.session.focus().is_some() => if self.step == 1 {
                "选择同一设备的另一种连接方式，请核对型号和 PID"
            } else if self.draft.editing_alternate {
                "正在编辑备用连接，返回主连接将放弃更改"
            } else if self.draft.remove_alternate {
                "保存后将移除备用连接"
            } else if self.draft.alternate_json.is_empty() {
                "可复用协议，为同一设备添加另一种连接方式"
            } else {
                "已绑定备用连接，两者同时在线时优先使用主连接"
            }
            .to_owned(),
            "connect" => match self.step {
                0 => "保存前请核对试读电量，未通过时可重试或停用保存",
                1 => "选择要接入的设备，插拔后请刷新列表",
                2 if self.method == "ai" => "复制提示词交给 AI，再粘贴返回的协议并试读",
                2 => "粘贴协议后可试读，核对当前电量",
                _ => "确认名称和图标，保存时会先试读电量",
            }
            .to_owned(),
            _ => self.devices_summary(),
        }
    }

    fn page_view(&self, origin: Rect) -> ningora::ui::View<UiMessage> {
        match self.session.page() {
            "settings" => self.settings_view(),
            "connect" => self.connect_view(origin),
            _ => self.devices_view(origin),
        }
    }

    fn paint_page(&mut self, paint: &mut widgets::Paint<'_>, origin: Rect) {
        let view = self.page_view(origin);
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
        {
            #[cfg(feature = "anim-probe")]
            let standalone = self.probe.is_some();
            #[cfg(not(feature = "anim-probe"))]
            let standalone = false;
            if !standalone {
                watch_tray_liveness();
            }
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
        self.handle_accessibility_action(node, action)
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
        if self.dialog.is_some() {
            return false;
        }
        let handled = self.page_ui_mut().ime_preedit(text, cursor);
        if handled {
            self.apply_page_messages();
        }
        handled
    }

    fn ime_commit(&mut self, text: &str) -> bool {
        if self.dialog.is_some() {
            return false;
        }
        let handled = self.page_ui_mut().ime_commit(text);
        if handled {
            self.apply_page_messages();
        }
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
        // A spinner belongs to the visible page. Hidden pages keep their
        // input state but must not keep the window's frame loop alive.
        moving |= self.page_ui_mut().tick(now, dt);
        let line = self.indicator.tick(dt);
        moving |= self.gauges.tick(self.session.page(), dt);
        // A settled toast stays visible without a frame loop. The idle timer
        // starts its fade-out, and a completed worker posts its own wake-up.
        #[cfg(feature = "anim-probe")]
        let probing = self.probe_hot();
        #[cfg(not(feature = "anim-probe"))]
        let probing = false;
        moving || line || probing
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
        self.key_with_modifiers(vk, shift, false)
    }

    fn key_with_modifiers(&mut self, vk: u16, shift: bool, ctrl: bool) -> bool {
        if self.dialog.is_some() {
            return self.dialog_key(vk, shift);
        }
        if vk == 0x1B && self.page_press && self.page_ui().focused_key().is_some_and(|key| key.starts_with("device-")) {
            self.cancel_page_pointer();
            return true;
        }
        let handled = self.page_ui_mut().key_with_modifiers(vk, shift, ctrl);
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
        #[cfg(feature = "anim-probe")]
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
            #[cfg(feature = "anim-probe")]
            let prepare_start = self.probe.as_ref().filter(|probe| probe.warmup_left == 0).map(|_| {
                paint::meter_set(true);
                Instant::now()
            });
            self.paint_page(&mut paint, Rect { y: content.y + dy, ..content });
            #[cfg(feature = "anim-probe")]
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
            let devices = self.session.page() == "devices" && !self.state.cards.is_empty();
            let right = if devices { 250.0 } else { 28.0 };
            let subtitle = Rect::new(RAIL_W + 28.0, 58.0 + dy, (w - RAIL_W - 28.0 - right).max(160.0), 24.0);
            widgets::muted(&mut paint, subtitle, &sub);
            if devices {
                if self.state.cards.len() > 1 {
                    widgets::accent_suffix(&mut paint, subtitle, &sub, "·  拖动卡片排序");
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
            self.paint_dialog(&mut paint, w, h);
        }
        self.hits = hits;
        self.refresh_accessibility();
        #[cfg(feature = "anim-probe")]
        if let (Some(probe), Some(start)) = (&mut self.probe, start) {
            probe.paint = Some((start, Instant::now()));
        }
    }

    fn idle(&mut self) -> bool {
        #[cfg(feature = "anim-probe")]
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

    #[cfg(feature = "anim-probe")]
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

    #[cfg(not(feature = "anim-probe"))]
    fn on_presented(&mut self, _at: Instant) -> bool {
        false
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

fn parse_u64(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{summary_line, ICON_KINDS};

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
    fn icon_kinds_have_labels_and_start_with_the_tray_glyphs() {
        assert_eq!(ICON_KINDS[0].0, "mouse");
        assert!(ICON_KINDS.iter().all(|(id, _)| *id != "custom"));
        assert!(ICON_KINDS.iter().all(|(id, label)| !id.is_empty() && !label.is_empty()));
    }
}
