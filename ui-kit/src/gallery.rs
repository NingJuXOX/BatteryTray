//! Showcase page. It owns the theme, the clock, and every live value.
//! Widgets only paint. That keeps hover, press, and focus in one place.

use crate::anim::{
    AnimationManager, Indicator, TrackId, CH_ARM, CH_REVEAL, CH_VALUE, KNOB, RAIL, REVEAL, TIP_ARM,
};
use crate::geom::{place_popup, Rect};
use crate::interact::{
    hit_at, sync_visual, visual_of, CheckMark, Glyph, Hot, HotKind, LinkState, Role, StatusKind,
    Visual,
};
use crate::paint::{self, Fonts};
use crate::theme::{Theme, ThemeMode, ACCENTS};
use crate::widgets::{self, caret_index, slider_value_at, DeviceSample, MarkSide, Paint};
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;

pub const HEADER: f32 = 124.0;

pub const THEME_SYSTEM: u32 = 1;
pub const THEME_LIGHT: u32 = 2;
pub const THEME_DARK: u32 = 3;
pub const ACCENT_BASE: u32 = 10;
pub const DPI_FOLLOW: u32 = 20;
pub const DPI_100: u32 = 21;
pub const DPI_125: u32 = 22;
pub const DPI_150: u32 = 23;
pub const DPI_175: u32 = 24;
pub const DPI_200: u32 = 25;
pub const BTN_SUBTLE: u32 = 40;
pub const BTN_PRIMARY: u32 = 41;
pub const BTN_DANGER: u32 = 42;
pub const BTN_DISABLED: u32 = 43;
pub const ICON_ADD: u32 = 50;
pub const ICON_REFRESH: u32 = 51;
pub const ICON_CLOSE: u32 = 52;
pub const ICON_MORE: u32 = 53;
pub const SWITCH: u32 = 60;
pub const CHECK: u32 = 70;
pub const SLIDER: u32 = 80;
pub const TIP: u32 = 90;
pub const TIP_PLATE: u32 = 91;
pub const HEADER_PLATE: u32 = 92;
pub const FIELD_NAME: u32 = 160;
pub const FIELD_NOTE: u32 = 161;
pub const NAV_BASE: u32 = 100;
pub const NAV_ROW_BASE: u32 = 170;
pub const MARK_START: u32 = 165;
pub const MARK_END: u32 = 166;
pub const OPEN_DIALOG: u32 = 110;
pub const OPEN_POPOVER: u32 = 111;
pub const OPEN_TOAST: u32 = 112;
pub const DIALOG_OK: u32 = 120;
pub const DIALOG_CANCEL: u32 = 121;
pub const DIALOG_PLATE: u32 = 122;
pub const POP_REFRESH: u32 = 130;
pub const POP_DETAIL: u32 = 131;
pub const POP_REMOVE: u32 = 132;
pub const POP_PLATE: u32 = 133;
pub const DEVICE_BASE: u32 = 140;
pub const NAV_PILL: u32 = 220;
pub const DIALOG_TRACK: u32 = 221;
pub const POP_TRACK: u32 = 222;
pub const SCROLL: u32 = 300;
pub const TOAST_BASE: u32 = 400;

const LIVE: &[u32] = &[
    THEME_SYSTEM,
    THEME_LIGHT,
    THEME_DARK,
    10,
    11,
    12,
    13,
    14,
    15,
    DPI_FOLLOW,
    DPI_100,
    DPI_125,
    DPI_150,
    DPI_175,
    DPI_200,
    BTN_SUBTLE,
    BTN_PRIMARY,
    BTN_DANGER,
    BTN_DISABLED,
    ICON_ADD,
    ICON_REFRESH,
    ICON_CLOSE,
    ICON_MORE,
    SWITCH,
    CHECK,
    SLIDER,
    FIELD_NAME,
    FIELD_NOTE,
    TIP,
    100,
    101,
    102,
    MARK_START,
    MARK_END,
    170,
    171,
    172,
    OPEN_DIALOG,
    OPEN_POPOVER,
    OPEN_TOAST,
    DIALOG_OK,
    DIALOG_CANCEL,
    POP_REFRESH,
    POP_DETAIL,
    POP_REMOVE,
    140,
    141,
    142,
    143,
];

const FOCUS_ORDER: &[u32] = &[
    THEME_SYSTEM,
    THEME_LIGHT,
    THEME_DARK,
    10,
    11,
    12,
    13,
    14,
    15,
    DPI_FOLLOW,
    DPI_100,
    DPI_125,
    DPI_150,
    DPI_175,
    DPI_200,
    BTN_SUBTLE,
    BTN_PRIMARY,
    BTN_DANGER,
    ICON_ADD,
    ICON_REFRESH,
    ICON_CLOSE,
    ICON_MORE,
    SWITCH,
    CHECK,
    SLIDER,
    FIELD_NAME,
    FIELD_NOTE,
    TIP,
    100,
    101,
    102,
    MARK_START,
    MARK_END,
    170,
    171,
    172,
    OPEN_DIALOG,
    OPEN_POPOVER,
    OPEN_TOAST,
    140,
    141,
    142,
    143,
];

const DEVICES: [DeviceSample<'static>; 4] = [
    DeviceSample {
        name: "办公鼠标",
        kind: Glyph::Mouse,
        percent: Some(86),
        charging: false,
        status: StatusKind::Online,
    },
    DeviceSample {
        name: "头戴耳机",
        kind: Glyph::Headphone,
        percent: Some(42),
        charging: true,
        status: StatusKind::Charging,
    },
    DeviceSample {
        name: "机械键盘",
        kind: Glyph::Keyboard,
        percent: Some(12),
        charging: false,
        status: StatusKind::Sleep,
    },
    DeviceSample {
        name: "手柄",
        kind: Glyph::Gamepad,
        percent: None,
        charging: false,
        status: StatusKind::Missing,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpiChoice {
    Follow,
    Fixed(u32),
}

struct Toast {
    id: u32,
    text: String,
    born: Instant,
}

/// Geometry every gallery section block needs: the left inset and width of the
/// column, the current top offset, and the scroll window used to cull rows.
#[derive(Clone, Copy)]
struct Block {
    x: f32,
    y: f32,
    w: f32,
    top: f32,
    bottom: f32,
}

impl Block {
    /// Same column and scroll window, moved down to y.
    fn at(self, y: f32) -> Self {
        Self { y, ..self }
    }

    /// True when a row of h at content_y intersects the scroll window.
    fn shows(&self, content_y: f32, h: f32, scroll: f32) -> bool {
        let y = HEADER + content_y - scroll;
        y + h >= self.top && y <= self.bottom
    }
}

pub struct Gallery {
    pub theme: Theme,
    pub anim: AnimationManager,
    pub dpi_choice: DpiChoice,
    pub system_dpi: u32,
    pub scroll: f32,
    pub max_scroll: f32,
    pointer_down: bool,
    px: f32,
    py: f32,
    hover: Option<u32>,
    press: Option<u32>,
    focus: Option<u32>,
    capture: Option<u32>,
    scroll_grab: f32,
    switch_on: bool,
    checked: bool,
    slider: f32,
    nav: usize,
    nav_row: usize,
    mark_end: bool,
    dialog: bool,
    popover: bool,
    toasts: Vec<Toast>,
    toast_seq: u32,
    hits: Vec<Hot>,
    anchors: Vec<(u32, Rect)>,
    pulse_visible: bool,
    keyboard_focus: bool,
    tip_closing: bool,
    tip_suppressed: bool,
    view_w: f32,
    view_h: f32,
    name: String,
    note: String,
    caret_name: usize,
    caret_note: usize,
    indicator: Indicator,
    indicator_row: Indicator,
    now: Instant,
}

impl Gallery {
    pub fn new(system_light: bool, system_dpi: u32) -> Self {
        let theme = Theme::new(system_light);
        let mut anim = AnimationManager::new();
        theme.snap(&mut anim);
        Self {
            theme,
            anim,
            dpi_choice: DpiChoice::Follow,
            system_dpi,
            scroll: 0.0,
            max_scroll: 0.0,
            pointer_down: false,
            px: -1.0,
            py: -1.0,
            hover: None,
            press: None,
            focus: None,
            capture: None,
            scroll_grab: 0.0,
            switch_on: true,
            checked: true,
            slider: 0.62,
            nav: 0,
            nav_row: 0,
            mark_end: true,
            dialog: false,
            popover: false,
            toasts: Vec::new(),
            toast_seq: 0,
            hits: Vec::new(),
            anchors: Vec::new(),
            pulse_visible: false,
            keyboard_focus: false,
            tip_closing: false,
            tip_suppressed: false,
            view_w: 0.0,
            view_h: 0.0,
            name: String::new(),
            note: String::new(),
            caret_name: 0,
            caret_note: 0,
            indicator: Indicator::new(),
            indicator_row: Indicator::new(),
            now: Instant::now(),
        }
    }

    pub fn desired_dpi(&self) -> u32 {
        match self.dpi_choice {
            DpiChoice::Follow => self.system_dpi.max(96),
            DpiChoice::Fixed(dpi) => dpi,
        }
    }

    pub fn set_system_light(&mut self, light: bool) {
        self.theme.system_light = light;
    }

    pub fn set_system_dpi(&mut self, dpi: u32) {
        self.system_dpi = dpi.max(96);
    }

    pub fn hand_cursor(&self) -> bool {
        self.hover
            .is_some_and(|id| id != SCROLL && id != DIALOG_PLATE && id != POP_PLATE)
    }

    pub fn frame(&mut self, now: Instant, dt: f32) -> bool {
        self.now = now;
        self.sync_goals();
        self.anim.tick(now, dt);
        self.indicator.tick(dt);
        self.indicator_row.tick(dt);
        self.reap_toasts(now);
        self.wants_frames()
    }

    pub fn wants_frames(&self) -> bool {
        self.anim.moving()
            || self.pulse_visible
            || self.dialog
            || self.popover
            || !self.toasts.is_empty()
            || self.anim.get(TrackId::new(TIP, CH_REVEAL)) > 0.01
            || self.anim.get(TrackId::new(TIP, CH_ARM)) > 0.01
            || !self.indicator.settled()
            || !self.indicator_row.settled()
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        self.px = x;
        self.py = y;
        if self.capture == Some(SCROLL) {
            self.drag_scroll(y);
            return true;
        }
        if self.capture == Some(SLIDER) {
            if let Some(rect) = self.anchor(SLIDER) {
                self.slider = slider_value_at(rect, x);
            }
            return true;
        }
        let next = self.top_hit(x, y);
        let changed = next != self.hover;
        self.hover = next;
        changed
    }

    pub fn pointer_leave(&mut self) {
        self.hover = None;
        self.px = -1.0;
        self.py = -1.0;
    }

    pub fn pointer_down(&mut self, x: f32, y: f32) -> bool {
        self.px = x;
        self.py = y;
        self.pointer_down = true;
        let hit = self.top_hit(x, y);
        self.press = hit;
        self.hover = hit;
        self.keyboard_focus = false;
        if let Some(id) = hit {
            if let Some(rect) = self.anchor(id) {
                if let Some((text, caret)) = self.field_text_mut(id) {
                    *caret = caret_index(text, rect, x);
                }
            }
        }
        if hit == Some(SCROLL) {
            self.capture = Some(SCROLL);
            self.scroll_grab = y - self.anchor(SCROLL).map(|rect| rect.y).unwrap_or(y);
            return true;
        }
        if hit == Some(SLIDER) {
            self.capture = Some(SLIDER);
            self.focus = Some(SLIDER);
            if let Some(rect) = self.anchor(SLIDER) {
                self.slider = slider_value_at(rect, x);
            }
            return true;
        }
        if let Some(id) = hit {
            if id != DIALOG_PLATE && id != POP_PLATE && id != TIP_PLATE {
                self.focus = Some(id);
            }
        } else if self.dialog {
            self.dialog = false;
        } else if self.popover {
            self.popover = false;
        }
        true
    }

    pub fn pointer_up(&mut self, x: f32, y: f32) -> bool {
        self.pointer_down = false;
        let released = self.top_hit(x, y);
        let press = self.press.take();
        let was_slider = self.capture == Some(SLIDER);
        let was_scroll = self.capture == Some(SCROLL);
        self.capture = None;
        self.hover = released;
        if was_slider || was_scroll {
            return true;
        }
        if press.is_some() && press == released {
            if let Some(id) = press {
                self.activate(id);
            }
        }
        true
    }

    pub fn wheel(&mut self, delta: i32) {
        let step = delta as f32 / 120.0 * 72.0;
        self.scroll = (self.scroll - step).clamp(0.0, self.max_scroll.max(0.0));
    }

    pub(crate) fn bench_scroll_ratio(&mut self, ratio: f32) {
        self.scroll = self.max_scroll * ratio.clamp(0.0, 1.0);
    }

    pub(crate) fn bench_nav(&mut self, index: usize) {
        self.nav = index % 3;
    }

    pub fn key(&mut self, vk: u16, shift: bool) -> bool {
        const TAB: u16 = 0x09;
        const RETURN: u16 = 0x0d;
        const ESCAPE: u16 = 0x1b;
        const SPACE: u16 = 0x20;
        const LEFT: u16 = 0x25;
        const UP: u16 = 0x26;
        const RIGHT: u16 = 0x27;
        const DOWN: u16 = 0x28;
        const BACK: u16 = 0x08;
        const DELETE: u16 = 0x2e;
        const HOME: u16 = 0x24;
        const END: u16 = 0x23;
        match vk {
            ESCAPE => {
                if self.dialog {
                    self.dialog = false;
                    return true;
                }
                if self.popover {
                    self.popover = false;
                    return true;
                }
                if self.tip_visible() {
                    self.tip_suppressed = true;
                    self.tip_closing = true;
                    return true;
                }
                if self.editing() {
                    self.focus = None;
                    return true;
                }
                false
            }
            TAB => {
                self.keyboard_focus = true;
                let next = self.step_focus(shift);
                self.focus = Some(next);
                self.ensure_visible(next);
                true
            }
            RETURN | SPACE if self.editing() => true,
            RETURN | SPACE => {
                if let Some(id) = self.focus {
                    if id == SLIDER {
                        return false;
                    }
                    self.activate(id);
                    true
                } else {
                    false
                }
            }
            BACK | DELETE | HOME | END if self.editing() => {
                self.edit_key(vk);
                true
            }
            LEFT | RIGHT if self.editing() => {
                self.edit_key(vk);
                true
            }
            LEFT | DOWN if self.focus == Some(SLIDER) => {
                self.slider = (self.slider - 0.05).clamp(0.0, 1.0);
                true
            }
            RIGHT | UP if self.focus == Some(SLIDER) => {
                self.slider = (self.slider + 0.05).clamp(0.0, 1.0);
                true
            }
            _ => false,
        }
    }

    pub fn paint(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        fonts: &Fonts,
        width: f32,
        height: f32,
    ) {
        self.view_w = width;
        self.view_h = height;
        let palette = self.theme.palette(&self.anim);
        paint::clear(target, palette.bg);
        let mut hits = Vec::new();
        let mut anchors = Vec::new();
        let body_stamp = paint::meter_stamp();
        let (content_h, pulse) = {
            let mut paint = Paint {
                target,
                fonts,
                palette,
                hits: &mut hits,
            };
            self.paint_body(&mut paint, &mut anchors, width, height)
        };
        paint::meter_add_body(body_stamp);
        paint::bar_shadow(target, width, 0.0, 200.0, palette.bg);
        hits.push(Hot {
            id: HEADER_PLATE,
            rect: Rect::new(0.0, 0.0, width, HEADER),
            disabled: false,
            kind: HotKind::Click,
        });
        {
            let mut paint = Paint {
                target,
                fonts,
                palette,
                hits: &mut hits,
            };
            self.paint_header(&mut paint, width);
        }
        self.max_scroll = (content_h - (height - HEADER)).max(0.0);
        if self.scroll > self.max_scroll {
            self.scroll = self.max_scroll;
        }
        {
            let mut paint = Paint {
                target,
                fonts,
                palette,
                hits: &mut hits,
            };
            self.paint_scrollbar(&mut paint, &mut anchors, width, height, content_h);
            self.paint_overlays(&mut paint, &anchors, width, height);
        }
        self.hits = hits;
        self.anchors = anchors;
        self.pulse_visible = pulse;
    }

    fn paint_header(&self, paint: &mut Paint<'_>, width: f32) {
        let left = 24.0;
        widgets::body_text(
            paint,
            Rect::new(left, 10.0, 280.0, 28.0),
            "BatteryTray 组件库",
        );
        let dpi = self.desired_dpi();
        let status = format!(
            "绘制 {}%   系统 {}%",
            dpi * 100 / 96,
            self.system_dpi * 100 / 96
        );
        widgets::muted(paint, Rect::new(width - 280.0, 14.0, 256.0, 20.0), &status);
        let mut x = left;
        for (id, mode) in [
            (THEME_SYSTEM, ThemeMode::System),
            (THEME_LIGHT, ThemeMode::Light),
            (THEME_DARK, ThemeMode::Dark),
        ] {
            let rect = Rect::new(x, 46.0, 84.0, 28.0);
            self.chip(paint, rect, mode.label(), self.theme.mode == mode, id);
            x += 90.0;
        }
        x += 12.0;
        widgets::muted(paint, Rect::new(x, 46.0, 52.0, 28.0), "主题色");
        x += 52.0;
        for (index, (color, _)) in ACCENTS.iter().enumerate() {
            let rect = Rect::new(x, 48.0, 24.0, 24.0);
            let on = self.theme.accent == *color;
            paint::fill(paint.target, rect, 12.0, *color, 1.0);
            if on {
                paint::stroke(
                    paint.target,
                    rect.inset(-3.0),
                    15.0,
                    paint.palette.accent,
                    1.0,
                    1.5,
                );
            }
            let visual = visual_of(&self.anim, ACCENT_BASE + index as u32, false);
            paint::focus_ring(paint.target, rect, 12.0, paint.palette.text, visual.focus);
            paint.hits.push(Hot {
                id: ACCENT_BASE + index as u32,
                rect,
                disabled: false,
                kind: HotKind::Click,
            });
            x += 32.0;
        }
        let choices = [
            (DPI_FOLLOW, "跟随", self.dpi_choice == DpiChoice::Follow),
            (DPI_100, "100%", self.dpi_choice == DpiChoice::Fixed(96)),
            (DPI_125, "125%", self.dpi_choice == DpiChoice::Fixed(120)),
            (DPI_150, "150%", self.dpi_choice == DpiChoice::Fixed(144)),
            (DPI_175, "175%", self.dpi_choice == DpiChoice::Fixed(168)),
            (DPI_200, "200%", self.dpi_choice == DpiChoice::Fixed(192)),
        ];
        x = left;
        for (id, label, on) in choices {
            let rect = Rect::new(x, 84.0, 64.0, 28.0);
            self.chip(paint, rect, label, on, id);
            x += 70.0;
        }
    }

    fn chip(&self, paint: &mut Paint<'_>, rect: Rect, label: &str, on: bool, id: u32) {
        let role = if on { Role::Primary } else { Role::Subtle };
        widgets::button(
            paint,
            rect,
            label,
            role,
            visual_of(&self.anim, id, false),
            Some(id),
        );
    }

    fn paint_body(
        &mut self,
        paint: &mut Paint<'_>,
        anchors: &mut Vec<(u32, Rect)>,
        width: f32,
        height: f32,
    ) -> (f32, bool) {
        let column = (width - 56.0).max(520.0);
        let area = Block {
            x: 28.0,
            y: 18.0,
            w: column,
            top: -24.0,
            bottom: height + 8.0,
        };
        let mut y = area.y;

        y = self.section(
            paint,
            area.x,
            y,
            column,
            "基础组件",
            "五种状态并排，右侧是可点的实物",
        );
        y = self.state_note(paint, area.x, y);
        y = self.button_block(paint, area.at(y));
        y = self.icon_block(paint, area.at(y));
        y = self.switch_block(paint, area.at(y));
        y = self.check_block(paint, area.at(y));
        y = self.slider_block(paint, anchors, area.at(y));
        y = self.field_block(paint, anchors, area.at(y));
        y = self.tip_block(paint, anchors, area.at(y));
        y = self.divider_block(paint, area.at(y));

        y += 8.0;
        y = self.section(
            paint,
            area.x,
            y,
            column,
            "设备组件",
            "电量色带和 studio 一致：充电、低于 20、低于 60、其余用主题色",
        );
        y = self.battery_block(paint, area.at(y));
        y = self.icon_well_block(paint, area.at(y));
        y = self.badge_block(paint, area.at(y));
        let (next, pulse) = self.link_block(paint, area.at(y));
        y = next;
        y = self.card_block(paint, area.at(y));

        y += 8.0;
        y = self.section(
            paint,
            area.x,
            y,
            column,
            "容器组件",
            "对话框、提示和菜单的淡入都走同一条 Reveal 轨道",
        );
        y = self.container_block(paint, anchors, area.at(y));
        y += 28.0;
        let ruler = area.at(y);
        if ruler.shows(y, 20.0, self.scroll) {
            widgets::muted(paint, self.at(ruler.x, y, column, 20.0), "标尺 96 DIP");
            paint::fill(
                paint.target,
                self.at(ruler.x, y + 22.0, 96.0, 8.0),
                2.0,
                paint.palette.accent,
                0.85,
            );
            paint::stroke(
                paint.target,
                self.at(ruler.x, y + 22.0, 192.0, 8.0),
                2.0,
                paint.palette.line,
                1.0,
                1.0,
            );
        }
        y += 48.0;
        (y, pulse)
    }

    fn section(
        &self,
        paint: &mut Paint<'_>,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        hint: &str,
    ) -> f32 {
        widgets::section_title(paint, self.at(x, y, w, 32.0), title, hint);
        y + 40.0
    }

    fn state_note(&self, paint: &mut Paint<'_>, x: f32, y: f32) -> f32 {
        let labels = ["默认", "悬停", "按下", "禁用", "焦点"];
        for (index, label) in labels.iter().enumerate() {
            widgets::caption(
                paint,
                self.at(x + index as f32 * 96.0, y, 88.0, 16.0),
                label,
            );
        }
        y + 20.0
    }

    fn button_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "Button");
        y += 22.0;
        if block.shows(y, 36.0, self.scroll) {
            let roles = [Role::Subtle, Role::Primary, Role::Danger];
            let labels = ["次要", "主要", "危险"];
            for (row, (role, label)) in roles.iter().zip(labels).enumerate() {
                let states = [
                    Visual::rest(),
                    Visual::hover(),
                    Visual::pressed(),
                    Visual::disabled(),
                    Visual::focused(),
                ];
                for (col, visual) in states.iter().enumerate() {
                    widgets::button(
                        paint,
                        self.at(x + col as f32 * 96.0, y + row as f32 * 42.0, 88.0, 32.0),
                        label,
                        *role,
                        *visual,
                        None,
                    );
                }
            }
        }
        y += 132.0;
        if block.shows(y, 36.0, self.scroll) {
            widgets::button(
                paint,
                self.at(x, y, 108.0, 34.0),
                "次要按钮",
                Role::Subtle,
                visual_of(&self.anim, BTN_SUBTLE, false),
                Some(BTN_SUBTLE),
            );
            widgets::button(
                paint,
                self.at(x + 118.0, y, 108.0, 34.0),
                "主要按钮",
                Role::Primary,
                visual_of(&self.anim, BTN_PRIMARY, false),
                Some(BTN_PRIMARY),
            );
            widgets::button(
                paint,
                self.at(x + 236.0, y, 108.0, 34.0),
                "危险按钮",
                Role::Danger,
                visual_of(&self.anim, BTN_DANGER, false),
                Some(BTN_DANGER),
            );
            widgets::button(
                paint,
                self.at(x + 354.0, y, 108.0, 34.0),
                "禁用",
                Role::Subtle,
                visual_of(&self.anim, BTN_DISABLED, true),
                Some(BTN_DISABLED),
            );
        }
        let _ = w;
        y + 52.0
    }

    fn icon_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "IconButton");
        y += 22.0;
        let glyphs = [Glyph::Add, Glyph::Refresh, Glyph::Close, Glyph::More];
        if block.shows(y, 36.0, self.scroll) {
            let states = [
                Visual::rest(),
                Visual::hover(),
                Visual::pressed(),
                Visual::disabled(),
                Visual::focused(),
            ];
            for (col, visual) in states.iter().enumerate() {
                widgets::icon_button(
                    paint,
                    self.at(x + col as f32 * 96.0, y, 36.0, 36.0),
                    glyphs[col % 4],
                    *visual,
                    None,
                );
            }
        }
        y += 48.0;
        if block.shows(y, 36.0, self.scroll) {
            let ids = [ICON_ADD, ICON_REFRESH, ICON_CLOSE, ICON_MORE];
            for (index, id) in ids.iter().enumerate() {
                widgets::icon_button(
                    paint,
                    self.at(x + index as f32 * 44.0, y, 36.0, 36.0),
                    glyphs[index],
                    visual_of(&self.anim, *id, false),
                    Some(*id),
                );
            }
        }
        y + 52.0
    }

    fn switch_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "Switch");
        y += 22.0;
        if block.shows(y, 28.0, self.scroll) {
            let knobs = [0.0, 0.0, 1.0, 1.0, 0.0];
            let states = [
                Visual::rest(),
                Visual::hover(),
                Visual::pressed(),
                Visual::disabled(),
                Visual::focused(),
            ];
            for (col, visual) in states.iter().enumerate() {
                widgets::switch(
                    paint,
                    self.at(x + col as f32 * 96.0, y, 44.0, 24.0),
                    knobs[col],
                    *visual,
                    None,
                );
            }
        }
        y += 40.0;
        if block.shows(y, 28.0, self.scroll) {
            let knob = self.anim.get(TrackId::new(SWITCH, CH_VALUE));
            widgets::switch(
                paint,
                self.at(x, y, 44.0, 24.0),
                knob,
                visual_of(&self.anim, SWITCH, false),
                Some(SWITCH),
            );
            widgets::body_text(
                paint,
                self.at(x + 56.0, y, 180.0, 24.0),
                if self.switch_on {
                    "已打开"
                } else {
                    "已关闭"
                },
            );
        }
        y + 44.0
    }

    fn check_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "Checkbox");
        y += 22.0;
        if block.shows(y, 28.0, self.scroll) {
            let marks = [
                CheckMark::Off,
                CheckMark::On,
                CheckMark::On,
                CheckMark::Off,
                CheckMark::On,
            ];
            let amounts = [0.0, 1.0, 1.0, 0.0, 1.0];
            let states = [
                Visual::rest(),
                Visual::hover(),
                Visual::pressed(),
                Visual::disabled(),
                Visual::focused(),
            ];
            for (col, visual) in states.iter().enumerate() {
                widgets::checkbox(
                    paint,
                    self.at(x + col as f32 * 96.0, y, 88.0, 28.0),
                    marks[col],
                    amounts[col],
                    "",
                    *visual,
                    None,
                );
            }
        }
        y += 36.0;
        if block.shows(y, 28.0, self.scroll) {
            widgets::checkbox(
                paint,
                self.at(x, y, 160.0, 28.0),
                CheckMark::Off,
                0.0,
                "未选",
                Visual::rest(),
                None,
            );
            widgets::checkbox(
                paint,
                self.at(x + 150.0, y, 160.0, 28.0),
                CheckMark::On,
                1.0,
                "已选",
                Visual::rest(),
                None,
            );
            widgets::checkbox(
                paint,
                self.at(x + 300.0, y, 160.0, 28.0),
                CheckMark::Mixed,
                1.0,
                "不定",
                Visual::rest(),
                None,
            );
        }
        y += 36.0;
        if block.shows(y, 28.0, self.scroll) {
            let amount = self.anim.get(TrackId::new(CHECK, CH_VALUE));
            let mark = if self.checked {
                CheckMark::On
            } else {
                CheckMark::Off
            };
            widgets::checkbox(
                paint,
                self.at(x, y, w.min(280.0), 28.0),
                mark,
                amount,
                "记住这台设备",
                visual_of(&self.anim, CHECK, false),
                Some(CHECK),
            );
        }
        y + 44.0
    }

    fn slider_block(
        &self,
        paint: &mut Paint<'_>,
        anchors: &mut Vec<(u32, Rect)>,
        block: Block,
    ) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "Slider");
        y += 22.0;
        if block.shows(y, 28.0, self.scroll) {
            let values = [0.0, 0.35, 0.72, 0.5, 0.5];
            let states = [
                Visual::rest(),
                Visual::hover(),
                Visual::pressed(),
                Visual::disabled(),
                Visual::focused(),
            ];
            for (col, visual) in states.iter().enumerate() {
                widgets::slider(
                    paint,
                    self.at(x + col as f32 * 96.0, y, 88.0, 28.0),
                    values[col],
                    *visual,
                    None,
                );
            }
        }
        y += 40.0;
        if block.shows(y, 28.0, self.scroll) {
            let rect = self.at(x, y, w.min(360.0), 28.0);
            remember(anchors, SLIDER, rect);
            widgets::slider(
                paint,
                rect,
                self.slider,
                visual_of(&self.anim, SLIDER, false),
                Some(SLIDER),
            );
            let label = format!("{}%", (self.slider * 100.0).round() as u32);
            widgets::body_text(paint, self.at(rect.right() + 12.0, y, 64.0, 28.0), &label);
        }
        y + 44.0
    }

    fn field_block(
        &self,
        paint: &mut Paint<'_>,
        anchors: &mut Vec<(u32, Rect)>,
        block: Block,
    ) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        widgets::muted(
            paint,
            self.at(x, y, 240.0, 18.0),
            "TextField  单击输入，Tab 才出焦点环",
        );
        y += 26.0;
        let width = w.min(360.0);
        let name = self.at(x, y, width, 36.0);
        remember(anchors, FIELD_NAME, name);
        if block.shows(y, 36.0, self.scroll) {
            let editing = self.focus == Some(FIELD_NAME) && !self.dialog && !self.popover;
            widgets::text_field(
                paint,
                name,
                &self.name,
                "设备名称",
                if editing { Some(self.caret_name) } else { None },
                visual_of(&self.anim, FIELD_NAME, false),
                Some(FIELD_NAME),
            );
        }
        y += 48.0;
        let note = self.at(x, y, width, 36.0);
        remember(anchors, FIELD_NOTE, note);
        if block.shows(y, 36.0, self.scroll) {
            let editing = self.focus == Some(FIELD_NOTE) && !self.dialog && !self.popover;
            widgets::text_field(
                paint,
                note,
                &self.note,
                "备注，可留空",
                if editing { Some(self.caret_note) } else { None },
                visual_of(&self.anim, FIELD_NOTE, false),
                Some(FIELD_NOTE),
            );
        }
        y + 52.0
    }

    fn tip_block(
        &self,
        paint: &mut Paint<'_>,
        anchors: &mut Vec<(u32, Rect)>,
        block: Block,
    ) -> f32 {
        let x = block.x;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 320.0, 18.0), "Tooltip  悬停约半秒");
        y += 28.0;
        if block.shows(y, 34.0, self.scroll) {
            let rect = self.at(x, y, 132.0, 34.0);
            remember(anchors, TIP, rect);
            widgets::button(
                paint,
                rect,
                "悬停查看",
                Role::Subtle,
                visual_of(&self.anim, TIP, false),
                Some(TIP),
            );
        }
        y + 56.0
    }

    fn divider_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "Divider");
        y += 24.0;
        if block.shows(y, 24.0, self.scroll) {
            widgets::divider(paint, self.at(x, y, w.min(420.0), 20.0), None);
            widgets::divider(
                paint,
                self.at(x, y + 28.0, w.min(420.0), 20.0),
                Some("或者"),
            );
        }
        y + 64.0
    }

    fn battery_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        let top = block.top;
        let bottom = block.bottom;
        widgets::muted(
            paint,
            self.at(x, y, 240.0, 18.0),
            "BatteryIndicator / BatteryProgress",
        );
        y += 24.0;
        let levels = [
            (Some(100u8), false),
            (Some(72), false),
            (Some(45), false),
            (Some(18), false),
            (Some(64), true),
            (None, false),
        ];
        if block.shows(y, 36.0, self.scroll) {
            for (index, (percent, charging)) in levels.iter().enumerate() {
                let col = index % 3;
                let row = index / 3;
                widgets::battery_indicator(
                    paint,
                    self.at(x + col as f32 * 180.0, y + row as f32 * 32.0, 168.0, 28.0),
                    *percent,
                    *charging,
                );
            }
        }
        y += 72.0;
        let bar_w = w.min(420.0);
        let row_h = 32.0;
        if self.visible(y, row_h * levels.len() as f32, top, bottom) {
            for (index, (percent, charging)) in levels.iter().enumerate() {
                widgets::battery_progress(
                    paint,
                    self.at(x, y + index as f32 * row_h, bar_w, 28.0),
                    *percent,
                    *charging,
                );
            }
        }
        y + row_h * levels.len() as f32 + 8.0
    }

    fn icon_well_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "DeviceIcon");
        y += 24.0;
        if block.shows(y, 48.0, self.scroll) {
            let kinds = [
                (Glyph::Mouse, "鼠标"),
                (Glyph::Keyboard, "键盘"),
                (Glyph::Headphone, "耳机"),
                (Glyph::Gamepad, "手柄"),
            ];
            for (index, (kind, name)) in kinds.iter().enumerate() {
                let column = x + index as f32 * 72.0;
                widgets::device_icon(paint, self.at(column, y, 48.0, 48.0), *kind, index == 0);
                paint::text(
                    paint.target,
                    &paint.fonts.caption_center,
                    name,
                    self.at(column, y + 50.0, 48.0, 16.0),
                    paint.palette.muted,
                    1.0,
                );
            }
        }
        y + 80.0
    }

    fn badge_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "StatusBadge");
        y += 24.0;
        if block.shows(y, 24.0, self.scroll) {
            let kinds = [
                StatusKind::Online,
                StatusKind::Charging,
                StatusKind::Sleep,
                StatusKind::Offline,
                StatusKind::Missing,
            ];
            for (index, kind) in kinds.iter().enumerate() {
                widgets::status_badge(
                    paint,
                    self.at(x + index as f32 * 92.0, y, 84.0, 24.0),
                    *kind,
                );
            }
        }
        y + 40.0
    }

    fn link_block(&self, paint: &mut Paint<'_>, block: Block) -> (f32, bool) {
        let x = block.x;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 240.0, 18.0), "ConnectionStatus");
        y += 24.0;
        let visible = block.shows(y, 36.0, self.scroll);
        if visible {
            let pulse = self.anim.pulse(1.2);
            widgets::connection_status(
                paint,
                self.at(x, y, 148.0, 36.0),
                LinkState::Connected,
                1.0,
            );
            widgets::connection_status(
                paint,
                self.at(x + 160.0, y, 148.0, 36.0),
                LinkState::Connecting,
                pulse,
            );
            widgets::connection_status(
                paint,
                self.at(x + 320.0, y, 148.0, 36.0),
                LinkState::Disconnected,
                1.0,
            );
        }
        (y + 52.0, visible)
    }

    fn card_block(&self, paint: &mut Paint<'_>, block: Block) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        let top = block.top;
        let bottom = block.bottom;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "DeviceCard");
        y += 24.0;
        let card_w = ((w - 16.0) * 0.5).clamp(240.0, 340.0);
        for (index, sample) in DEVICES.iter().enumerate() {
            let col = index % 2;
            let row = index / 2;
            let rect = self.at(
                x + col as f32 * (card_w + 16.0),
                y + row as f32 * 108.0,
                card_w,
                96.0,
            );
            if self.visible(rect.y - HEADER + self.scroll, 96.0, top, bottom)
                || block.shows(y, 96.0, self.scroll)
            {
                let id = DEVICE_BASE + index as u32;
                widgets::device_card(
                    paint,
                    rect,
                    sample,
                    visual_of(&self.anim, id, false),
                    Some(id),
                );
            }
        }
        y + 228.0
    }

    fn container_block(
        &mut self,
        paint: &mut Paint<'_>,
        anchors: &mut Vec<(u32, Rect)>,
        block: Block,
    ) -> f32 {
        let x = block.x;
        let w = block.w;
        let mut y = block.y;
        widgets::muted(paint, self.at(x, y, 200.0, 18.0), "Card / Navigation");
        y += 24.0;
        if block.shows(y, 120.0, self.scroll) {
            widgets::card(
                paint,
                self.at(x, y, w.min(280.0), 112.0),
                "今日概览",
                "4 台设备在线，1 台电量偏低。",
            );
            let nav = self.at(x + w.min(280.0) + 24.0, y, 112.0, 148.0);
            let selected = self.nav as f32;
            let visuals = [
                visual_of(&self.anim, NAV_BASE, false),
                visual_of(&self.anim, NAV_BASE + 1, false),
                visual_of(&self.anim, NAV_BASE + 2, false),
            ];
            let (mark_top, mark_bottom) = widgets::nav_marker_span(nav, 3, self.nav);
            let scroll = self.scroll;
            self.indicator
                .retarget(mark_top - HEADER + scroll, mark_bottom - HEADER + scroll);
            let (content_top, content_bottom) = self.indicator.span();
            widgets::navigation(
                paint,
                nav,
                &widgets::Nav {
                    items: &["设备", "接入", "设置"],
                    ids: &[NAV_BASE, NAV_BASE + 1, NAV_BASE + 2],
                    visuals: &visuals,
                    selected,
                    marker: Some((
                        HEADER + content_top - scroll,
                        HEADER + content_bottom - scroll,
                    )),
                    side: self.mark_side(),
                    icons: None,
                },
            );
        }
        y += 160.0;
        if block.shows(y, 80.0, self.scroll) {
            self.chip(
                paint,
                self.at(x, y, 72.0, 28.0),
                "靠前",
                !self.mark_end,
                MARK_START,
            );
            self.chip(
                paint,
                self.at(x + 80.0, y, 72.0, 28.0),
                "靠后",
                self.mark_end,
                MARK_END,
            );
            let row = self.at(x, y + 36.0, w.min(420.0), 44.0);
            let row_visuals = [
                visual_of(&self.anim, NAV_ROW_BASE, false),
                visual_of(&self.anim, NAV_ROW_BASE + 1, false),
                visual_of(&self.anim, NAV_ROW_BASE + 2, false),
            ];
            let (mark_left, mark_right) = widgets::nav_marker_span(row, 3, self.nav_row);
            self.indicator_row.retarget(mark_left, mark_right);
            let (content_left, content_right) = self.indicator_row.span();
            widgets::navigation(
                paint,
                row,
                &widgets::Nav {
                    items: &["设备", "接入", "设置"],
                    ids: &[NAV_ROW_BASE, NAV_ROW_BASE + 1, NAV_ROW_BASE + 2],
                    visuals: &row_visuals,
                    selected: self.nav_row as f32,
                    marker: Some((content_left, content_right)),
                    side: self.mark_side(),
                    icons: None,
                },
            );
        }
        y += 92.0;
        if block.shows(y, 36.0, self.scroll) {
            let dialog = self.at(x, y, 132.0, 34.0);
            let pop = self.at(x + 144.0, y, 132.0, 34.0);
            let toast = self.at(x + 288.0, y, 132.0, 34.0);
            remember(anchors, OPEN_POPOVER, pop);
            widgets::button(
                paint,
                dialog,
                "打开对话框",
                Role::Primary,
                visual_of(&self.anim, OPEN_DIALOG, false),
                Some(OPEN_DIALOG),
            );
            widgets::button(
                paint,
                pop,
                "弹出菜单",
                Role::Subtle,
                visual_of(&self.anim, OPEN_POPOVER, false),
                Some(OPEN_POPOVER),
            );
            widgets::button(
                paint,
                toast,
                "显示提示",
                Role::Subtle,
                visual_of(&self.anim, OPEN_TOAST, false),
                Some(OPEN_TOAST),
            );
        }
        y + 56.0
    }

    fn paint_scrollbar(
        &self,
        paint: &mut Paint<'_>,
        anchors: &mut Vec<(u32, Rect)>,
        width: f32,
        height: f32,
        content_h: f32,
    ) {
        if self.max_scroll <= 1.0 {
            return;
        }
        let track_h = (height - HEADER - 16.0).max(40.0);
        let thumb_h = (track_h * (height - HEADER) / content_h.max(1.0)).clamp(28.0, track_h);
        let t = if self.max_scroll <= 0.0 {
            0.0
        } else {
            self.scroll / self.max_scroll
        };
        let thumb = Rect::new(
            width - 10.0,
            HEADER + 8.0 + t * (track_h - thumb_h),
            4.0,
            thumb_h,
        );
        paint::fill(paint.target, thumb, 2.0, paint.palette.muted, 0.55);
        let grab = Rect::new(width - 16.0, thumb.y, 14.0, thumb.h);
        remember(anchors, SCROLL, grab);
        paint.hits.push(Hot {
            id: SCROLL,
            rect: grab,
            disabled: false,
            kind: HotKind::Click,
        });
    }

    fn paint_overlays(
        &self,
        paint: &mut Paint<'_>,
        anchors: &[(u32, Rect)],
        width: f32,
        height: f32,
    ) {
        let client = Rect::new(0.0, 0.0, width, height);
        let dialog_reveal = self.anim.get(TrackId::new(DIALOG_TRACK, CH_REVEAL));
        if dialog_reveal > 0.01 {
            let plate = Rect::new((width - 420.0) * 0.5, (height - 220.0) * 0.5, 420.0, 220.0);
            paint.hits.push(Hot {
                id: DIALOG_PLATE,
                rect: plate,
                disabled: false,
                kind: HotKind::Click,
            });
            widgets::dialog(
                paint,
                client,
                dialog_reveal,
                &widgets::Dialog {
                    title: "移除这台设备？",
                    body: "只从列表里拿掉，设备本身不受影响。",
                    confirm: (
                        visual_of(&self.anim, DIALOG_OK, false),
                        visual_of(&self.anim, DIALOG_CANCEL, false),
                    ),
                    ids: (DIALOG_OK, DIALOG_CANCEL),
                },
            );
        }
        let popup_bounds = Rect::new(
            8.0,
            8.0,
            (width - 16.0).max(32.0),
            (height - 16.0).max(32.0),
        );
        let content = Rect::new(
            8.0,
            HEADER + 4.0,
            (width - 16.0).max(32.0),
            (height - HEADER - 12.0).max(32.0),
        );
        let pop_reveal = self.anim.get(TrackId::new(POP_TRACK, CH_REVEAL));
        if pop_reveal > 0.01 {
            if let Some(anchor) = lookup(anchors, OPEN_POPOVER) {
                let rows = [
                    (
                        "刷新电量",
                        visual_of(&self.anim, POP_REFRESH, false),
                        POP_REFRESH,
                    ),
                    (
                        "查看详情",
                        visual_of(&self.anim, POP_DETAIL, false),
                        POP_DETAIL,
                    ),
                    (
                        "从列表移除",
                        visual_of(&self.anim, POP_REMOVE, false),
                        POP_REMOVE,
                    ),
                ];
                let plate = place_popup(
                    anchor,
                    188.0,
                    12.0 + 36.0 * rows.len() as f32,
                    popup_bounds,
                    true,
                );
                paint.hits.push(Hot {
                    id: POP_PLATE,
                    rect: plate,
                    disabled: false,
                    kind: HotKind::Click,
                });
                widgets::popover(paint, plate, pop_reveal, &rows);
            }
        }
        let tip = self.anim.get(TrackId::new(TIP, CH_REVEAL));
        if tip > 0.01 {
            if let Some(anchor) = lookup(anchors, TIP) {
                let bubble = place_popup(anchor, 196.0, 32.0, content, false);
                paint.hits.push(Hot {
                    id: TIP_PLATE,
                    rect: bubble,
                    disabled: false,
                    kind: HotKind::Click,
                });
                widgets::tooltip_bubble(paint, bubble, "悬停延迟也是一条轨道", tip);
            }
        }
        let mut stack = 0.0;
        for toast in self.toasts.iter().rev().take(3) {
            let reveal = self.anim.get(TrackId::new(toast.id, CH_REVEAL));
            let rect = Rect::new((width - 320.0) * 0.5, height - 64.0 - stack, 320.0, 44.0);
            widgets::toast_bubble(paint, rect, &toast.text, reveal);
            stack += 52.0 * reveal;
        }
    }

    fn at(&self, x: f32, content_y: f32, w: f32, h: f32) -> Rect {
        Rect::new(x, HEADER + content_y - self.scroll, w, h)
    }

    fn visible(&self, content_y: f32, h: f32, top: f32, bottom: f32) -> bool {
        let y = HEADER + content_y - self.scroll;
        y + h >= top && y <= bottom
    }

    /// Which edge the sliding marker hugs.
    fn mark_side(&self) -> MarkSide {
        if self.mark_end {
            MarkSide::End
        } else {
            MarkSide::Start
        }
    }

    fn anchor(&self, id: u32) -> Option<Rect> {
        lookup(&self.anchors, id)
    }

    fn top_hit(&self, x: f32, y: f32) -> Option<u32> {
        hit_at(&self.hits, x, y)
            .map(|hot| hot.id)
            .filter(|id| *id != HEADER_PLATE)
    }

    fn drag_scroll(&mut self, y: f32) {
        let thumb = self.anchor(SCROLL);
        let Some(thumb) = thumb else {
            return;
        };
        let track_top = HEADER + 8.0;
        let track_h = (thumb.h + self.max_scroll).max(1.0);
        let _ = track_h;
        let travel = (self.max_scroll + thumb.h).max(1.0);
        let next = y - self.scroll_grab - track_top;
        let t = if travel - thumb.h <= 1.0 {
            0.0
        } else {
            next / (travel - thumb.h)
        };
        self.scroll = (t.clamp(0.0, 1.0)) * self.max_scroll;
    }

    fn editing(&self) -> bool {
        matches!(self.focus, Some(FIELD_NAME | FIELD_NOTE)) && !self.dialog && !self.popover
    }

    fn field_text_mut(&mut self, id: u32) -> Option<(&mut String, &mut usize)> {
        match id {
            FIELD_NAME => Some((&mut self.name, &mut self.caret_name)),
            FIELD_NOTE => Some((&mut self.note, &mut self.caret_note)),
            _ => None,
        }
    }

    pub fn insert_char(&mut self, ch: char) -> bool {
        if self.dialog || self.popover || ch.is_control() || !self.editing() {
            return false;
        }
        let Some(id) = self.focus else {
            return false;
        };
        let Some((text, caret)) = self.field_text_mut(id) else {
            return false;
        };
        let index = (*caret).min(text.chars().count());
        let byte = text
            .char_indices()
            .nth(index)
            .map(|(offset, _)| offset)
            .unwrap_or(text.len());
        text.insert(byte, ch);
        *caret = index + 1;
        true
    }

    fn edit_key(&mut self, vk: u16) {
        let Some(id) = self.focus else {
            return;
        };
        let Some((text, caret)) = self.field_text_mut(id) else {
            return;
        };
        let len = text.chars().count();
        let index = (*caret).min(len);
        match vk {
            0x08 if index > 0 => {
                let start = text
                    .char_indices()
                    .nth(index - 1)
                    .map(|(offset, _)| offset)
                    .unwrap_or(0);
                let end = text
                    .char_indices()
                    .nth(index)
                    .map(|(offset, _)| offset)
                    .unwrap_or(text.len());
                text.replace_range(start..end, "");
                *caret = index - 1;
            }
            0x2e if index < len => {
                let start = text
                    .char_indices()
                    .nth(index)
                    .map(|(offset, _)| offset)
                    .unwrap_or(text.len());
                let end = text
                    .char_indices()
                    .nth(index + 1)
                    .map(|(offset, _)| offset)
                    .unwrap_or(text.len());
                text.replace_range(start..end, "");
            }
            0x25 => *caret = index.saturating_sub(1),
            0x27 => *caret = (index + 1).min(len),
            0x24 => *caret = 0,
            0x23 => *caret = len,
            _ => {}
        }
    }

    fn tip_visible(&self) -> bool {
        self.anim.get(TrackId::new(TIP, CH_REVEAL)) > 0.02
            || self.anim.get(TrackId::new(TIP, CH_ARM)) > 0.02
    }

    fn sync_tip(&mut self) {
        let over = matches!(self.hover, Some(TIP) | Some(TIP_PLATE))
            && !self.dialog
            && !self.popover
            && !self.tip_suppressed;
        if self.tip_suppressed {
            self.tip_closing = true;
        }
        if over && !self.tip_closing {
            self.anim.set_goal(TrackId::new(TIP, CH_ARM), 1.0, TIP_ARM);
            if self.anim.get(TrackId::new(TIP, CH_ARM)) > 0.98 {
                self.anim
                    .set_goal(TrackId::new(TIP, CH_REVEAL), 1.0, REVEAL);
            }
            return;
        }
        if self.anim.get(TrackId::new(TIP, CH_REVEAL)) > 0.02
            || self.anim.get(TrackId::new(TIP, CH_ARM)) > 0.02
        {
            self.tip_closing = true;
        }
        if self.tip_closing {
            self.anim
                .set_goal(TrackId::new(TIP, CH_REVEAL), 0.0, REVEAL);
            if self.anim.get(TrackId::new(TIP, CH_REVEAL)) < 0.02 {
                self.anim.snap(TrackId::new(TIP, CH_ARM), 0.0);
                self.tip_closing = false;
                if !matches!(self.hover, Some(TIP) | Some(TIP_PLATE)) {
                    self.tip_suppressed = false;
                }
            }
        } else {
            self.anim.snap(TrackId::new(TIP, CH_ARM), 0.0);
        }
    }

    fn ensure_visible(&mut self, id: u32) {
        let Some(rect) = self.anchor(id) else {
            return;
        };
        let top = HEADER + 12.0;
        let bottom = (self.view_h - 12.0).max(top + 40.0);
        if rect.y < top {
            self.scroll = (self.scroll - (top - rect.y)).max(0.0);
        } else if rect.bottom() > bottom {
            self.scroll = (self.scroll + rect.bottom() - bottom).min(self.max_scroll);
        }
    }

    fn step_focus(&self, backward: bool) -> u32 {
        let order: Vec<u32> = if self.dialog {
            vec![DIALOG_CANCEL, DIALOG_OK]
        } else if self.popover {
            vec![POP_REFRESH, POP_DETAIL, POP_REMOVE]
        } else {
            FOCUS_ORDER.to_vec()
        };
        let current = self
            .focus
            .and_then(|id| order.iter().position(|item| *item == id));
        let len = order.len().max(1);
        let next = match current {
            Some(index) if backward => (index + len - 1) % len,
            Some(index) => (index + 1) % len,
            None => 0,
        };
        order[next]
    }

    fn activate(&mut self, id: u32) {
        match id {
            THEME_SYSTEM => self.theme.mode = ThemeMode::System,
            THEME_LIGHT => self.theme.mode = ThemeMode::Light,
            THEME_DARK => self.theme.mode = ThemeMode::Dark,
            10..=15 => {
                let index = (id - ACCENT_BASE) as usize;
                if let Some((color, name)) = ACCENTS.get(index) {
                    self.theme.accent = *color;
                    self.push_toast(format!("主题色已改为{name}"));
                }
            }
            DPI_FOLLOW => self.dpi_choice = DpiChoice::Follow,
            DPI_100 => self.dpi_choice = DpiChoice::Fixed(96),
            DPI_125 => self.dpi_choice = DpiChoice::Fixed(120),
            DPI_150 => self.dpi_choice = DpiChoice::Fixed(144),
            DPI_175 => self.dpi_choice = DpiChoice::Fixed(168),
            DPI_200 => self.dpi_choice = DpiChoice::Fixed(192),
            BTN_SUBTLE => self.push_toast("次要点击".to_owned()),
            BTN_PRIMARY => self.push_toast("主要点击".to_owned()),
            BTN_DANGER => self.push_toast("危险点击".to_owned()),
            BTN_DISABLED | DIALOG_PLATE | POP_PLATE | SCROLL => {}
            ICON_ADD => self.push_toast("添加设备".to_owned()),
            ICON_REFRESH => self.push_toast("已刷新".to_owned()),
            ICON_CLOSE => self.push_toast("关闭".to_owned()),
            ICON_MORE => self.push_toast("更多".to_owned()),
            SWITCH => self.switch_on = !self.switch_on,
            CHECK => self.checked = !self.checked,
            TIP => self.push_toast("提示目标被点击".to_owned()),
            100..=102 => self.nav = (id - NAV_BASE) as usize,
            170..=172 => self.nav_row = (id - NAV_ROW_BASE) as usize,
            MARK_START => self.mark_end = false,
            MARK_END => self.mark_end = true,
            OPEN_DIALOG => {
                self.dialog = true;
                self.popover = false;
                self.focus = Some(DIALOG_OK);
            }
            OPEN_POPOVER => self.popover = !self.popover,
            OPEN_TOAST => self.push_toast("这是一条提示".to_owned()),
            DIALOG_OK => {
                self.dialog = false;
                self.push_toast("已确认".to_owned());
            }
            DIALOG_CANCEL => self.dialog = false,
            POP_REFRESH | POP_DETAIL | POP_REMOVE => {
                let label = match id {
                    POP_REFRESH => "刷新电量",
                    POP_DETAIL => "查看详情",
                    _ => "从列表移除",
                };
                self.popover = false;
                self.push_toast(label.to_owned());
            }
            140..=143 => {
                let index = (id - DEVICE_BASE) as usize;
                if let Some(sample) = DEVICES.get(index) {
                    self.push_toast(format!("选中{}", sample.name));
                }
            }
            _ => {}
        }
    }

    fn push_toast(&mut self, text: String) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let id = TOAST_BASE + (self.toast_seq % 24);
        self.anim.snap(TrackId::new(id, CH_REVEAL), 0.0);
        self.toasts.push(Toast {
            id,
            text,
            born: self.now,
        });
        if self.toasts.len() > 3 {
            let extra = self.toasts.len() - 3;
            self.toasts.drain(0..extra);
        }
    }

    fn sync_goals(&mut self) {
        self.theme.sync(&mut self.anim);
        let hover = self.hover;
        let press = self.press;
        let focus = self.focus;
        let down = self.pointer_down;
        for id in LIVE {
            let overlay = matches!(
                *id,
                DIALOG_OK | DIALOG_CANCEL | POP_REFRESH | POP_DETAIL | POP_REMOVE
            );
            let layer_ok = if self.dialog {
                matches!(*id, DIALOG_OK | DIALOG_CANCEL)
            } else if self.popover {
                overlay || matches!(*id, OPEN_POPOVER)
            } else {
                !matches!(
                    *id,
                    DIALOG_OK | DIALOG_CANCEL | POP_REFRESH | POP_DETAIL | POP_REMOVE
                )
            };
            let disabled = *id == BTN_DISABLED;
            let hovered = hover == Some(*id) && layer_ok && !disabled;
            let pressed = if *id == SLIDER {
                self.capture == Some(SLIDER)
            } else {
                down && press == Some(*id) && hover == Some(*id) && layer_ok && !disabled
            };
            let focused = self.keyboard_focus && focus == Some(*id) && layer_ok && !disabled;
            sync_visual(&mut self.anim, *id, hovered, pressed, focused, disabled);
        }
        self.anim.set_goal(
            TrackId::new(SWITCH, CH_VALUE),
            if self.switch_on { 1.0 } else { 0.0 },
            KNOB,
        );
        self.anim.set_goal(
            TrackId::new(CHECK, CH_VALUE),
            if self.checked { 1.0 } else { 0.0 },
            KNOB,
        );
        self.anim
            .set_goal(TrackId::new(NAV_PILL, CH_VALUE), self.nav as f32, RAIL);
        self.anim.set_goal(
            TrackId::new(DIALOG_TRACK, CH_REVEAL),
            if self.dialog { 1.0 } else { 0.0 },
            REVEAL,
        );
        self.anim.set_goal(
            TrackId::new(POP_TRACK, CH_REVEAL),
            if self.popover { 1.0 } else { 0.0 },
            REVEAL,
        );
        self.sync_tip();
        for toast in &self.toasts {
            let age = self.now.saturating_duration_since(toast.born).as_secs_f32();
            let goal = if age < 2.2 { 1.0 } else { 0.0 };
            self.anim
                .set_goal(TrackId::new(toast.id, CH_REVEAL), goal, REVEAL);
        }
    }

    fn reap_toasts(&mut self, now: Instant) {
        self.toasts.retain(|toast| {
            let age = now.saturating_duration_since(toast.born).as_secs_f32();
            let reveal = self.anim.get(TrackId::new(toast.id, CH_REVEAL));
            age < 2.7 || reveal > 0.02
        });
    }
}

fn lookup(anchors: &[(u32, Rect)], id: u32) -> Option<Rect> {
    anchors
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, rect)| *rect)
}

fn remember(anchors: &mut Vec<(u32, Rect)>, id: u32, rect: Rect) {
    if let Some(slot) = anchors.iter_mut().find(|(key, _)| *key == id) {
        slot.1 = rect;
        return;
    }
    anchors.push((id, rect));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{TrackId, CH_REVEAL};

    #[test]
    fn accent_and_dpi_clicks() {
        let mut gallery = Gallery::new(false, 144);
        gallery.hits = vec![Hot {
            id: ACCENT_BASE + 1,
            rect: Rect::new(0.0, 0.0, 20.0, 20.0),
            disabled: false,
            kind: HotKind::Click,
        }];
        gallery.pointer_down(4.0, 4.0);
        gallery.pointer_up(4.0, 4.0);
        assert_eq!(gallery.theme.accent, ACCENTS[1].0);
        gallery.hits = vec![Hot {
            id: DPI_150,
            rect: Rect::new(0.0, 0.0, 20.0, 20.0),
            disabled: false,
            kind: HotKind::Click,
        }];
        gallery.pointer_down(4.0, 4.0);
        gallery.pointer_up(4.0, 4.0);
        assert_eq!(gallery.desired_dpi(), 144);
        assert_eq!(gallery.dpi_choice, DpiChoice::Fixed(144));
    }

    #[test]
    fn a_settled_gallery_asks_for_no_frames() {
        // The window arms its frame timer off this answer, so a static page must
        // never keep the frame loop alive.
        let mut gallery = Gallery::new(false, 96);
        let mut now = Instant::now();
        let mut frames = 0;
        while gallery.frame(now, 0.016) && frames < 600 {
            now += std::time::Duration::from_millis(16);
            frames += 1;
        }
        assert!(frames < 600, "the entry animation must finish, not loop");
        assert!(!gallery.wants_frames(), "a settled gallery must stay still");

        // Opening a dialog brings frames back, and closing it settles again.
        gallery.dialog = true;
        assert!(gallery.wants_frames());
        gallery.dialog = false;
        let mut frames = 0;
        while gallery.frame(now, 0.016) && frames < 600 {
            now += std::time::Duration::from_millis(16);
            frames += 1;
        }
        assert!(frames < 600);
        assert!(!gallery.wants_frames(), "closing the dialog must settle");
    }

    #[test]
    fn release_outside_does_not_activate() {
        let mut gallery = Gallery::new(true, 96);
        gallery.hits = vec![Hot {
            id: SWITCH,
            rect: Rect::new(0.0, 0.0, 40.0, 24.0),
            disabled: false,
            kind: HotKind::Click,
        }];
        assert!(gallery.switch_on);
        gallery.pointer_down(4.0, 4.0);
        gallery.pointer_up(80.0, 80.0);
        assert!(gallery.switch_on);
    }

    #[test]
    fn click_does_not_arm_keyboard_focus() {
        let mut gallery = Gallery::new(true, 96);
        gallery.hits = vec![Hot {
            id: BTN_PRIMARY,
            rect: Rect::new(0.0, 0.0, 40.0, 24.0),
            disabled: false,
            kind: HotKind::Click,
        }];
        gallery.pointer_down(4.0, 4.0);
        assert!(!gallery.keyboard_focus);
        assert_eq!(gallery.focus, Some(BTN_PRIMARY));
        assert!(gallery.key(0x09, false));
        assert!(gallery.keyboard_focus);
    }

    #[test]
    fn escape_suppresses_tooltip_and_closes_popover() {
        let mut gallery = Gallery::new(true, 96);
        gallery.hover = Some(TIP);
        gallery.anim.snap(TrackId::new(TIP, CH_REVEAL), 1.0);
        assert!(gallery.key(0x1b, false));
        assert!(gallery.tip_suppressed);
        gallery.popover = true;
        gallery.dialog = false;
        assert!(gallery.key(0x1b, false));
        assert!(!gallery.popover);
    }

    #[test]
    fn field_inserts_and_backspaces() {
        let mut gallery = Gallery::new(true, 96);
        gallery.focus = Some(FIELD_NAME);
        assert!(gallery.insert_char('鼠'));
        assert_eq!(gallery.name, "鼠");
        assert_eq!(gallery.caret_name, 1);
        assert!(gallery.key(0x08, false));
        assert!(gallery.name.is_empty());
        assert!(!gallery.insert_char('\n'));
    }

    #[test]
    fn escape_closes_dialog_before_popover() {
        let mut gallery = Gallery::new(false, 96);
        gallery.dialog = true;
        gallery.popover = true;
        assert!(gallery.key(0x1b, false));
        assert!(!gallery.dialog);
        assert!(gallery.popover);
    }
}
