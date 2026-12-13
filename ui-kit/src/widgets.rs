//! Components. Each one paints from a Visual plus a value; motion lives in AnimationManager.
//!
//! Specimens pass a forced Visual and no id, so they never join the hit list.
//! Live controls pass an id and the gallery records one hit. That is the only
//! interaction path.

use crate::geom::{mix, Rect};
use crate::interact::{CheckMark, Glyph, Hot, HotKind, LinkState, Role, StatusKind, Visual};
use crate::paint::{self, Fonts};
use crate::theme::{level_color, Palette, CARD_RADIUS, CONTROL_RADIUS};
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;

pub struct Paint<'a> {
    pub target: &'a ID2D1HwndRenderTarget,
    pub fonts: &'a Fonts,
    pub palette: Palette,
    pub hits: &'a mut Vec<Hot>,
}

impl Paint<'_> {
    fn hit(&mut self, id: Option<u32>, rect: Rect, visual: Visual, kind: HotKind) {
        let Some(id) = id else {
            return;
        };
        self.hits.push(Hot {
            id,
            rect,
            disabled: visual.disabled,
            kind,
        });
    }
}

fn alpha_of(visual: Visual) -> f32 {
    if visual.disabled {
        0.45
    } else {
        1.0
    }
}

fn press_mix(color: [u8; 3], palette: &Palette, visual: Visual) -> [u8; 3] {
    mix(color, palette.bg, visual.press * 0.25)
}

pub fn button(
    paint: &mut Paint<'_>,
    rect: Rect,
    label: &str,
    role: Role,
    visual: Visual,
    id: Option<u32>,
) {
    let palette = paint.palette;
    let fill_color = match role {
        Role::Primary => mix(palette.accent, palette.text, visual.hover * 0.12),
        Role::Danger => mix(
            mix(palette.control, palette.bad, 0.14),
            palette.bad,
            visual.hover * 0.12,
        ),
        Role::Subtle => mix(palette.control, palette.control_hover, visual.hover),
    };
    let fill_color = if visual.disabled {
        mix(palette.control, palette.bg, 0.35)
    } else {
        press_mix(fill_color, &palette, visual)
    };
    let ink = if visual.disabled {
        palette.muted
    } else {
        match role {
            Role::Primary => palette.accent_ink,
            Role::Danger => palette.bad,
            Role::Subtle => palette.text,
        }
    };
    paint::fill(
        paint.target,
        rect,
        CONTROL_RADIUS,
        fill_color,
        alpha_of(visual),
    );
    if !matches!(role, Role::Primary) {
        let border = if visual.disabled {
            palette.line
        } else if matches!(role, Role::Danger) {
            palette.bad
        } else {
            mix(palette.line, palette.muted, 0.22 + visual.hover * 0.3)
        };
        paint::stroke(
            paint.target,
            rect,
            CONTROL_RADIUS,
            border,
            alpha_of(visual),
            1.0,
        );
    }
    paint::text(
        paint.target,
        &paint.fonts.control,
        label,
        rect,
        ink,
        alpha_of(visual),
    );
    if !visual.disabled {
        paint::focus_ring(
            paint.target,
            rect,
            CONTROL_RADIUS,
            palette.accent,
            visual.focus,
        );
    }
    paint.hit(id, rect, visual, HotKind::Click);
}

fn fluent_mark(glyph: Glyph) -> Option<&'static str> {
    match glyph {
        Glyph::Add => Some("\u{E710}"),
        Glyph::Refresh => Some("\u{E72C}"),
        Glyph::Close => Some("\u{E711}"),
        Glyph::More => Some("\u{E712}"),
        _ => None,
    }
}

pub fn icon_button(
    paint: &mut Paint<'_>,
    rect: Rect,
    glyph: Glyph,
    visual: Visual,
    id: Option<u32>,
) {
    let palette = paint.palette;
    let fill_color = if visual.disabled {
        mix(palette.control, palette.bg, 0.4)
    } else {
        press_mix(
            mix(palette.control, palette.control_hover, visual.hover),
            &palette,
            visual,
        )
    };
    let ink = if visual.disabled {
        palette.muted
    } else {
        palette.text
    };
    paint::fill(
        paint.target,
        rect,
        CONTROL_RADIUS,
        fill_color,
        alpha_of(visual),
    );
    paint::stroke(
        paint.target,
        rect,
        CONTROL_RADIUS,
        mix(palette.line, palette.muted, 0.2 + visual.hover * 0.35),
        alpha_of(visual),
        1.0,
    );
    if let Some(mark) = fluent_mark(glyph) {
        paint::text(
            paint.target,
            &paint.fonts.icon,
            mark,
            rect,
            ink,
            alpha_of(visual),
        );
    } else {
        paint::glyph(paint.target, glyph, rect.inset(6.0), ink, fill_color);
    }
    if !visual.disabled {
        paint::focus_ring(
            paint.target,
            rect,
            CONTROL_RADIUS,
            palette.accent,
            visual.focus,
        );
    }
    paint.hit(id, rect, visual, HotKind::Click);
}

/// knob is 0..1, already eased by AnimationManager.
pub fn switch(paint: &mut Paint<'_>, rect: Rect, knob: f32, visual: Visual, id: Option<u32>) {
    let palette = paint.palette;
    let knob = knob.clamp(0.0, 1.0);
    let track = mix(palette.control, palette.accent, knob);
    let track = if visual.disabled {
        mix(palette.control, palette.bg, 0.25)
    } else {
        mix(track, palette.control_hover, visual.hover * 0.2)
    };
    let radius = rect.h * 0.5;
    paint::fill(paint.target, rect, radius, track, alpha_of(visual));
    paint::stroke(
        paint.target,
        rect,
        radius,
        mix(palette.line, palette.accent, knob),
        alpha_of(visual),
        1.0,
    );
    let dot = rect.h * 0.5 - 3.0;
    let cx = rect.x + rect.h * 0.5 + knob * (rect.w - rect.h);
    let cy = rect.y + rect.h * 0.5;
    paint::ellipse(
        paint.target,
        cx,
        cy + 0.6,
        dot + 0.8,
        dot + 0.8,
        [0, 0, 0],
        0.10 * alpha_of(visual),
    );
    paint::ellipse(
        paint.target,
        cx,
        cy,
        dot,
        dot,
        [0xff, 0xff, 0xff],
        alpha_of(visual),
    );
    if !visual.disabled {
        paint::focus_ring(paint.target, rect, radius, palette.accent, visual.focus);
    }
    paint.hit(id, rect, visual, HotKind::Click);
}

pub fn checkbox(
    paint: &mut Paint<'_>,
    rect: Rect,
    mark: CheckMark,
    amount: f32,
    label: &str,
    visual: Visual,
    id: Option<u32>,
) {
    let palette = paint.palette;
    let square = Rect::new(rect.x, rect.y + (rect.h - 18.0) * 0.5, 18.0, 18.0);
    let on = amount.clamp(0.0, 1.0);
    let rest = mix(palette.control, palette.control_hover, visual.hover);
    let lit = press_mix(
        mix(palette.accent, palette.text, visual.hover * 0.08),
        &palette,
        visual,
    );
    let fill_color = if visual.disabled {
        mix(palette.control, palette.bg, 0.3)
    } else if matches!(mark, CheckMark::Mixed) {
        lit
    } else {
        mix(rest, lit, on)
    };
    paint::fill(paint.target, square, 4.0, fill_color, alpha_of(visual));
    let border = if visual.disabled {
        palette.line
    } else if matches!(mark, CheckMark::Mixed) {
        palette.accent
    } else {
        mix(
            mix(palette.line, palette.muted, 0.35 + visual.hover * 0.3),
            palette.accent,
            on,
        )
    };
    paint::stroke(paint.target, square, 4.0, border, alpha_of(visual), 1.0);
    let ink = if visual.disabled {
        palette.muted
    } else {
        palette.accent_ink
    };
    if matches!(mark, CheckMark::Mixed) {
        paint::fill(
            paint.target,
            Rect::new(square.x + 4.0, square.y + 8.0, 10.0, 2.0),
            1.0,
            ink,
            alpha_of(visual),
        );
    } else if on > 0.02 {
        paint::line(
            paint.target,
            square.x + 4.0,
            square.y + 9.0,
            square.x + 7.5,
            square.y + 12.5,
            ink,
            on * alpha_of(visual),
            1.8,
        );
        paint::line(
            paint.target,
            square.x + 7.5,
            square.y + 12.5,
            square.x + 14.0,
            square.y + 5.5,
            ink,
            on * alpha_of(visual),
            1.8,
        );
    }
    let text_rect = Rect::new(
        square.right() + 8.0,
        rect.y,
        (rect.w - 26.0).max(0.0),
        rect.h,
    );
    let text_ink = if visual.disabled {
        palette.muted
    } else {
        palette.text
    };
    paint::text(
        paint.target,
        &paint.fonts.body,
        label,
        text_rect,
        text_ink,
        alpha_of(visual),
    );
    if !visual.disabled {
        paint::focus_ring(paint.target, square, 4.0, palette.accent, visual.focus);
    }
    paint.hit(id, rect, visual, HotKind::Click);
}

pub fn slider(paint: &mut Paint<'_>, rect: Rect, value: f32, visual: Visual, id: Option<u32>) {
    let palette = paint.palette;
    let value = value.clamp(0.0, 1.0);
    let track = Rect::new(
        rect.x + 8.0,
        rect.y + rect.h * 0.5 - 2.0,
        (rect.w - 16.0).max(8.0),
        4.0,
    );
    let fill_w = track.w * value;
    paint::fill(paint.target, track, 2.0, palette.line, alpha_of(visual));
    if fill_w > 0.5 {
        paint::fill(
            paint.target,
            Rect::new(track.x, track.y, fill_w, track.h),
            2.0,
            if visual.disabled {
                palette.muted
            } else {
                palette.accent
            },
            alpha_of(visual),
        );
    }
    let cx = track.x + fill_w;
    let cy = rect.y + rect.h * 0.5;
    let radius = 7.0 + visual.hover;
    paint::ellipse(
        paint.target,
        cx,
        cy + 1.0,
        radius + 1.0,
        radius + 1.0,
        palette.shadow,
        0.12 * alpha_of(visual),
    );
    paint::ellipse(
        paint.target,
        cx,
        cy,
        radius,
        radius,
        [0xff, 0xff, 0xff],
        alpha_of(visual),
    );
    paint::stroke(
        paint.target,
        Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0),
        radius,
        if visual.disabled {
            palette.line
        } else {
            mix(palette.line, palette.accent, 0.35)
        },
        alpha_of(visual),
        1.0,
    );
    if !visual.disabled {
        paint::focus_ring(
            paint.target,
            Rect::new(
                cx - radius - 1.0,
                cy - radius - 1.0,
                radius * 2.0 + 2.0,
                radius * 2.0 + 2.0,
            ),
            radius + 1.0,
            palette.accent,
            visual.focus,
        );
    }
    paint.hit(id, rect, visual, HotKind::Slider);
}

/// Map a pointer x into 0..1 for a slider hit rect.
pub fn slider_value_at(rect: Rect, x: f32) -> f32 {
    let pad = 8.0;
    ((x - rect.x - pad) / (rect.w - pad * 2.0).max(1.0)).clamp(0.0, 1.0)
}

pub fn divider(paint: &mut Paint<'_>, rect: Rect, label: Option<&str>) {
    let y = rect.y + rect.h * 0.5;
    if let Some(label) = label {
        let text_w = 72.0;
        let mid = rect.x + rect.w * 0.5;
        paint::line(
            paint.target,
            rect.x,
            y,
            mid - text_w * 0.5,
            y,
            paint.palette.line,
            1.0,
            1.0,
        );
        paint::line(
            paint.target,
            mid + text_w * 0.5,
            y,
            rect.right(),
            y,
            paint.palette.line,
            1.0,
            1.0,
        );
        paint::text(
            paint.target,
            &paint.fonts.caption_center,
            label,
            Rect::new(mid - text_w * 0.5, rect.y, text_w, rect.h),
            paint.palette.muted,
            1.0,
        );
    } else {
        paint::line(
            paint.target,
            rect.x,
            y,
            rect.right(),
            y,
            paint.palette.line,
            1.0,
            1.0,
        );
    }
}

pub fn caret_index(value: &str, rect: Rect, x: f32) -> usize {
    let rel = (x - rect.x - 12.0).max(0.0);
    crate::paint::text_hit_index(value, rel).unwrap_or(value.chars().count())
}

fn caret_x(value: &str, index: usize) -> f32 {
    crate::paint::text_prefix_width(value, index)
}

pub fn text_field(
    paint: &mut Paint<'_>,
    rect: Rect,
    value: &str,
    placeholder: &str,
    caret: Option<usize>,
    visual: Visual,
    id: Option<u32>,
) {
    let editing = caret.is_some();
    let border = if visual.focus > 0.05 {
        paint.palette.accent
    } else if editing {
        mix(paint.palette.line, paint.palette.accent, 0.55)
    } else {
        mix(
            paint.palette.line,
            paint.palette.muted,
            0.15 + visual.hover * 0.25,
        )
    };
    paint::fill(
        paint.target,
        rect,
        CONTROL_RADIUS,
        paint.palette.control,
        1.0,
    );
    paint::stroke(paint.target, rect, CONTROL_RADIUS, border, 1.0, 1.0);
    let text_rect = Rect::new(rect.x + 12.0, rect.y, (rect.w - 20.0).max(8.0), rect.h);
    paint::clip_push(paint.target, rect.inset(8.0));
    if value.is_empty() && !editing {
        paint::text(
            paint.target,
            &paint.fonts.body,
            placeholder,
            text_rect,
            paint.palette.muted,
            1.0,
        );
    } else {
        paint::text(
            paint.target,
            &paint.fonts.body,
            value,
            text_rect,
            paint.palette.text,
            1.0,
        );
        if let Some(index) = caret {
            let x = text_rect.x + caret_x(value, index);
            paint::line(
                paint.target,
                x,
                rect.y + 8.0,
                x,
                rect.bottom() - 8.0,
                paint.palette.accent,
                1.0,
                1.25,
            );
        }
    }
    paint::clip_pop(paint.target);
    if visual.focus > 0.01 {
        paint::focus_ring(
            paint.target,
            rect,
            CONTROL_RADIUS,
            paint.palette.accent,
            visual.focus,
        );
    }
    paint.hit(id, rect, visual, HotKind::Click);
}

/// Multiline field. Background follows the theme. `caret` is None when read-only.
pub fn text_area(
    paint: &mut Paint<'_>,
    rect: Rect,
    value: &str,
    scroll: f32,
    caret: Option<usize>,
    visual: Visual,
    id: Option<u32>,
) -> f32 {
    let radius = CONTROL_RADIUS;
    paint::fill(paint.target, rect, radius, paint.palette.control, 1.0);
    paint::stroke(
        paint.target,
        rect,
        radius,
        mix(paint.palette.line, paint.palette.accent, visual.focus),
        1.0,
        1.0,
    );
    let inner = rect.inset(10.0);
    let content = paint::area_height(value, inner.w);
    paint::clip_push(paint.target, inner);
    paint::draw_area(
        paint.target,
        value,
        inner.x,
        inner.y - scroll,
        inner.w,
        paint.palette.text,
        1.0,
    );
    if let Some(index) = caret {
        let (x, y) = paint::area_caret(value, inner.w, index);
        let caret_y = inner.y - scroll + y;
        if caret_y < inner.bottom() && caret_y + 22.0 > inner.y {
            paint::fill(
                paint.target,
                Rect::new(inner.x + x, caret_y, 1.5, 22.0),
                0.0,
                paint.palette.accent,
                1.0,
            );
        }
    }
    paint::clip_pop(paint.target);
    if content > inner.h + 1.0 {
        let track = Rect::new(rect.right() - 8.0, rect.y + 6.0, 4.0, rect.h - 12.0);
        paint::fill(paint.target, track, 2.0, paint.palette.line, 0.7);
        let thumb_h = (track.h * inner.h / content).clamp(18.0, track.h);
        let span = (content - inner.h).max(1.0);
        let thumb_y = track.y + (track.h - thumb_h) * (scroll / span).clamp(0.0, 1.0);
        paint::fill(
            paint.target,
            Rect::new(track.x, thumb_y, track.w, thumb_h),
            2.0,
            paint.palette.muted,
            0.9,
        );
    }
    paint::focus_ring(
        paint.target,
        rect,
        radius,
        paint.palette.accent,
        visual.focus,
    );
    paint.hit(id, rect, visual, HotKind::Click);
    content
}

pub fn tooltip_bubble(paint: &mut Paint<'_>, rect: Rect, label: &str, reveal: f32) -> Rect {
    let reveal = reveal.clamp(0.0, 1.0);
    if reveal <= 0.01 || rect.w < 8.0 {
        return Rect::new(0.0, 0.0, 0.0, 0.0);
    }
    paint::shadow(paint.target, rect, 6.0, &paint.palette);
    let fill = mix(
        paint.palette.card,
        paint.palette.text,
        if paint.palette.dark { 0.08 } else { 0.04 },
    );
    paint::fill(paint.target, rect, 6.0, fill, 0.96 * reveal);
    paint::stroke(paint.target, rect, 6.0, paint.palette.line, reveal, 1.0);
    paint::text(
        paint.target,
        &paint.fonts.caption_center,
        label,
        rect,
        paint.palette.text,
        reveal,
    );
    rect
}

pub fn battery_indicator(paint: &mut Paint<'_>, rect: Rect, percent: Option<u8>, charging: bool) {
    let body = Rect::new(rect.x + 4.0, rect.y + rect.h * 0.5 - 10.0, 36.0, 20.0);
    let nub = Rect::new(body.right() + 1.0, body.y + 6.0, 3.0, 8.0);
    paint::fill(paint.target, nub, 1.0, paint.palette.muted, 1.0);
    paint::stroke(paint.target, body, 3.0, paint.palette.muted, 1.0, 1.25);
    let color = level_color(&paint.palette, percent, charging);
    if let Some(value) = percent {
        let inner = body.inset(3.0);
        let w = inner.w * (f32::from(value) / 100.0).clamp(0.0, 1.0);
        if w > 0.5 {
            paint::fill(
                paint.target,
                Rect::new(inner.x, inner.y, w, inner.h),
                1.5,
                color,
                1.0,
            );
        }
    }
    let label = match percent {
        Some(value) => format!("{value}%"),
        None => "--".to_owned(),
    };
    paint::text(
        paint.target,
        &paint.fonts.caption,
        &label,
        Rect::new(nub.right() + 6.0, rect.y, (rect.w - 52.0).max(24.0), rect.h),
        if percent.is_some() {
            color
        } else {
            paint.palette.muted
        },
        1.0,
    );
}

pub fn battery_progress(paint: &mut Paint<'_>, rect: Rect, percent: Option<u8>, charging: bool) {
    let label_w = 44.0;
    let track = Rect::new(
        rect.x,
        rect.y + rect.h * 0.5 - 3.0,
        (rect.w - label_w - 12.0).max(24.0),
        6.0,
    );
    let color = level_color(&paint.palette, percent, charging);
    if percent.is_some() {
        paint::fill(
            paint.target,
            track,
            3.0,
            mix(paint.palette.line, paint.palette.control, 0.4),
            1.0,
        );
    }
    if let Some(value) = percent {
        let w = track.w * (f32::from(value) / 100.0).clamp(0.0, 1.0);
        if w > 0.5 {
            paint::fill(
                paint.target,
                Rect::new(track.x, track.y, w, track.h),
                3.0,
                color,
                1.0,
            );
        }
    }
    if let Some(value) = percent {
        paint::text(
            paint.target,
            &paint.fonts.caption,
            &format!("{value}%"),
            Rect::new(rect.right() - label_w, rect.y, label_w, rect.h),
            color,
            1.0,
        );
    }
}

pub fn device_icon(paint: &mut Paint<'_>, rect: Rect, kind: Glyph, selected: bool) {
    let well = mix(
        paint.palette.card,
        paint.palette.accent,
        if selected { 0.16 } else { 0.0 },
    );
    paint::fill(paint.target, rect, 8.0, well, 1.0);
    paint::stroke(
        paint.target,
        rect,
        8.0,
        if selected {
            paint.palette.accent
        } else {
            paint.palette.line
        },
        1.0,
        1.0,
    );
    let ink = if selected {
        paint.palette.accent
    } else {
        paint.palette.text
    };
    let mark = rect.inset(6.0);
    if !crate::tray_icon::draw(paint.target, kind, mark, ink, 1.0) {
        paint::glyph(paint.target, kind, mark, ink, well);
    }
}

pub fn status_badge(paint: &mut Paint<'_>, rect: Rect, status: StatusKind) {
    let color = match status {
        StatusKind::Online => paint.palette.accent,
        StatusKind::Charging => paint.palette.charge,
        StatusKind::Sleep => paint.palette.warn,
        StatusKind::Offline => paint.palette.muted,
        StatusKind::Missing => paint.palette.bad,
    };
    paint::fill(
        paint.target,
        rect,
        rect.h * 0.5,
        mix(paint.palette.card, color, 0.16),
        1.0,
    );
    paint::stroke(
        paint.target,
        rect,
        rect.h * 0.5,
        mix(paint.palette.line, color, 0.55),
        1.0,
        1.0,
    );
    paint::ellipse(
        paint.target,
        rect.x + 12.0,
        rect.y + rect.h * 0.5,
        3.5,
        3.5,
        color,
        1.0,
    );
    paint::text(
        paint.target,
        &paint.fonts.caption_center,
        status.label(),
        Rect::new(rect.x + 18.0, rect.y, rect.w - 22.0, rect.h),
        paint.palette.text,
        1.0,
    );
}

pub fn connection_status(paint: &mut Paint<'_>, rect: Rect, state: LinkState, pulse: f32) {
    let color = match state {
        LinkState::Connected => paint.palette.charge,
        LinkState::Connecting => paint.palette.accent,
        LinkState::Disconnected => paint.palette.muted,
    };
    let alpha = match state {
        LinkState::Connecting => 0.35 + 0.65 * pulse,
        _ => 1.0,
    };
    paint::fill(paint.target, rect, CONTROL_RADIUS, paint.palette.card, 1.0);
    paint::stroke(
        paint.target,
        rect,
        CONTROL_RADIUS,
        paint.palette.line,
        1.0,
        1.0,
    );
    let cy = rect.y + rect.h * 0.5;
    if matches!(state, LinkState::Disconnected) {
        paint::stroke(
            paint.target,
            Rect::new(rect.x + 10.0, cy - 4.0, 8.0, 8.0),
            4.0,
            color,
            1.0,
            1.25,
        );
    } else {
        paint::ellipse(paint.target, rect.x + 14.0, cy, 4.0, 4.0, color, alpha);
    }
    paint::text(
        paint.target,
        &paint.fonts.body,
        state.label(),
        Rect::new(rect.x + 28.0, rect.y, rect.w - 36.0, rect.h),
        paint.palette.text,
        1.0,
    );
}

pub struct DeviceSample<'a> {
    pub name: &'a str,
    pub kind: Glyph,
    pub percent: Option<u8>,
    pub charging: bool,
    pub status: StatusKind,
}

pub fn device_card(
    paint: &mut Paint<'_>,
    rect: Rect,
    sample: &DeviceSample<'_>,
    visual: Visual,
    id: Option<u32>,
) {
    let fill_color = if visual.disabled {
        mix(paint.palette.card, paint.palette.bg, 0.4)
    } else {
        press_mix(
            mix(paint.palette.card, paint.palette.card_hover, visual.hover),
            &paint.palette,
            visual,
        )
    };
    if visual.hover > 0.05 && !visual.disabled {
        paint::shadow(paint.target, rect, CARD_RADIUS, &paint.palette);
    }
    paint::fill(paint.target, rect, CARD_RADIUS, fill_color, 1.0);
    let border = mix(
        paint.palette.line,
        paint.palette.accent,
        visual.hover * 0.45 + visual.focus * 0.35,
    );
    paint::stroke(
        paint.target,
        rect,
        CARD_RADIUS,
        border,
        if visual.disabled { 0.5 } else { 1.0 },
        1.0,
    );
    device_icon(
        paint,
        Rect::new(rect.x + 14.0, rect.y + 16.0, 44.0, 44.0),
        sample.kind,
        visual.hover > 0.5,
    );
    paint::text(
        paint.target,
        &paint.fonts.section,
        sample.name,
        Rect::new(rect.x + 70.0, rect.y + 12.0, rect.w - 84.0, 22.0),
        if visual.disabled {
            paint.palette.muted
        } else {
            paint.palette.text
        },
        1.0,
    );
    status_badge(
        paint,
        Rect::new(rect.x + 70.0, rect.y + 36.0, 72.0, 22.0),
        sample.status,
    );
    if sample.percent.is_some() {
        battery_progress(
            paint,
            Rect::new(rect.x + 14.0, rect.y + rect.h - 28.0, rect.w - 28.0, 18.0),
            sample.percent,
            sample.charging,
        );
    }
    if !visual.disabled {
        paint::focus_ring(
            paint.target,
            rect,
            CARD_RADIUS,
            paint.palette.accent,
            visual.focus,
        );
    }
    paint.hit(id, rect, visual, HotKind::Click);
}

pub fn card(paint: &mut Paint<'_>, rect: Rect, title: &str, body: &str) {
    paint::shadow(paint.target, rect, CARD_RADIUS, &paint.palette);
    paint::fill(paint.target, rect, CARD_RADIUS, paint.palette.card, 1.0);
    paint::stroke(
        paint.target,
        rect,
        CARD_RADIUS,
        paint.palette.line,
        1.0,
        1.0,
    );
    paint::text(
        paint.target,
        &paint.fonts.section,
        title,
        Rect::new(rect.x + 16.0, rect.y + 12.0, rect.w - 32.0, 24.0),
        paint.palette.text,
        1.0,
    );
    paint::text(
        paint.target,
        &paint.fonts.body,
        body,
        Rect::new(rect.x + 16.0, rect.y + 40.0, rect.w - 32.0, rect.h - 52.0),
        paint.palette.muted,
        1.0,
    );
}

/// Start is the left or top edge. End is the right or bottom edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkSide {
    Start,
    End,
}

const EM: f32 = 14.0;

/// Visual pill for item `index`. Size is one cell; only its position should move.
pub fn nav_slot(rect: Rect, count: usize, index: usize) -> Rect {
    let count = count.max(1);
    let index = index.min(count - 1);
    let vertical = rect.h > rect.w;
    if vertical {
        let gap = 8.0;
        let inner = rect.inset(8.0);
        let slot_h = (inner.h - gap * (count as f32 - 1.0)) / count as f32;
        let slot_y = inner.y + index as f32 * (slot_h + gap);
        Rect::new(inner.x, slot_y, inner.w, slot_h)
    } else {
        let inner = rect.inset(4.0);
        let slot_w = inner.w / count as f32;
        let slot_x = inner.x + index as f32 * slot_w;
        Rect::new(slot_x + 2.0, inner.y, (slot_w - 4.0).max(2.0), inner.h)
    }
}

/// Along-axis span of item `index`. Vertical nav returns Y; horizontal returns X.
/// Vertical length stays inside the cell and never exceeds two character sides.
/// Horizontal length never exceeds three character sides.
pub fn nav_marker_span(rect: Rect, count: usize, index: usize) -> (f32, f32) {
    let slot = nav_slot(rect, count, index);
    let vertical = rect.h > rect.w;
    if vertical {
        let available = (slot.h - 4.0).max(2.0);
        let len = (slot.h - 16.0).clamp(2.0, EM * 2.0).min(available);
        let mid = slot.y + slot.h * 0.5;
        (mid - len * 0.5, mid + len * 0.5)
    } else {
        let available = (slot.w - 4.0).max(2.0);
        let len = (EM * 3.0).min(available);
        let mid = slot.x + slot.w * 0.5;
        (mid - len * 0.5, mid + len * 0.5)
    }
}

/// Four-step (or fewer) wizard marks. Circles sit on `rect.y + 28`.
/// A hit that eats the pointer and does nothing. Later hits still win.
pub fn plate(paint: &mut Paint<'_>, rect: Rect, id: u32) {
    paint.hit(Some(id), rect, Visual::rest(), HotKind::Click);
}

pub fn stepper(paint: &mut Paint<'_>, rect: Rect, labels: &[&str], step: usize) {
    let count = labels.len().max(1);
    let gap = if count <= 1 {
        0.0
    } else {
        ((rect.w - 160.0) / (count - 1) as f32).clamp(72.0, 120.0)
    };
    let start = rect.x + (rect.w - gap * (count - 1) as f32) * 0.5;
    let y = rect.y + 28.0;
    for (index, label) in labels.iter().enumerate() {
        let x = start + index as f32 * gap;
        if index + 1 < count {
            paint::line(
                paint.target,
                x + 14.0,
                y,
                x + gap - 14.0,
                y,
                paint.palette.line,
                1.0,
                1.0,
            );
        }
        let on = index == step;
        let ink = if on {
            paint.palette.accent
        } else {
            paint.palette.line
        };
        paint::ellipse(paint.target, x, y, 11.0, 11.0, ink, 1.0);
        let number = Rect::new(x - 11.0, y - 10.0, 22.0, 20.0);
        let digit = format!("{}", index + 1);
        if on {
            paint::text(
                paint.target,
                &paint.fonts.caption_center,
                &digit,
                number,
                [0xff, 0xff, 0xff],
                1.0,
            );
        } else {
            paint::text(
                paint.target,
                &paint.fonts.caption_center,
                &digit,
                number,
                paint.palette.muted,
                1.0,
            );
        }
        paint::text(
            paint.target,
            &paint.fonts.caption_center,
            label,
            Rect::new(x - 28.0, y + 14.0, 56.0, 18.0),
            if on {
                paint.palette.text
            } else {
                paint.palette.muted
            },
            1.0,
        );
    }
}

/// Everything a navigation strip needs besides its rectangle: the labels, their
/// ids and interaction states, which one is selected, where the sliding marker
/// currently sits, and optional icons that sit above the labels.
pub struct Nav<'a> {
    pub items: &'a [&'a str],
    pub ids: &'a [u32],
    pub visuals: &'a [Visual],
    pub selected: f32,
    pub marker: Option<(f32, f32)>,
    pub side: MarkSide,
    pub icons: Option<&'a [Glyph]>,
}

pub fn navigation(paint: &mut Paint<'_>, rect: Rect, nav: &Nav<'_>) {
    let Nav {
        items,
        ids,
        visuals,
        selected,
        marker,
        side,
        icons,
    } = *nav;

    paint::fill(paint.target, rect, 8.0, paint.palette.rail, 1.0);
    let count = items.len().max(1) as f32;
    let vertical = rect.h > rect.w;
    let slots = if vertical {
        let gap = 8.0;
        let inner = rect.inset(8.0);
        let slot_h = (inner.h - gap * (count - 1.0)) / count;
        (0..items.len())
            .map(|i| {
                Rect::new(
                    inner.x,
                    inner.y + i as f32 * (slot_h + gap),
                    inner.w,
                    slot_h,
                )
            })
            .collect::<Vec<_>>()
    } else {
        let inner = rect.inset(4.0);
        let slot_w = inner.w / count;
        (0..items.len())
            .map(|i| Rect::new(inner.x + i as f32 * slot_w, inner.y, slot_w, inner.h))
            .collect::<Vec<_>>()
    };
    for (index, item) in items.iter().enumerate() {
        let slot = slots[index];
        let visual = visuals.get(index).copied().unwrap_or(Visual::rest());
        let on = (selected - index as f32).abs() < 0.5;
        let hot = visual.hover.max(visual.press);
        if hot > 0.01 && !visual.disabled {
            paint::fill(paint.target, slot, 6.0, paint.palette.control_hover, hot);
        }
        let ink = if on {
            paint.palette.accent
        } else {
            mix(paint.palette.muted, paint.palette.text, visual.hover)
        };
        if let Some(kind) = icons.and_then(|list| list.get(index)).copied() {
            let block = 22.0 + 4.0 + 18.0;
            let top = slot.y + (slot.h - block).max(0.0) * 0.5;
            let icon = Rect::new(slot.x + (slot.w - 22.0) * 0.5, top, 22.0, 22.0);
            let hole = if hot > 0.01 && !visual.disabled {
                mix(paint.palette.rail, paint.palette.control_hover, hot)
            } else {
                paint.palette.rail
            };
            paint::glyph(paint.target, kind, icon, ink, hole);
            let label = Rect::new(slot.x, top + 26.0, slot.w, 18.0);
            paint::text(
                paint.target,
                &paint.fonts.caption_center,
                item,
                label,
                ink,
                1.0,
            );
        } else {
            paint::text(paint.target, &paint.fonts.control, item, slot, ink, 1.0);
        }
        if let Some(id) = ids.get(index).copied() {
            paint.hit(Some(id), slot, visual, HotKind::Click);
            if !visual.disabled {
                paint::focus_ring(paint.target, slot, 6.0, paint.palette.accent, visual.focus);
            }
        }
    }
    if let Some((a, b)) = marker {
        let a0 = a.min(b);
        let a1 = a.max(b);
        let bar = if vertical {
            let x = match side {
                MarkSide::Start => rect.x + 14.0,
                MarkSide::End => rect.right() - 17.0,
            };
            Rect::new(x, a0, 3.0, (a1 - a0).max(2.0))
        } else {
            let y = match side {
                MarkSide::Start => rect.y + 8.0,
                MarkSide::End => rect.bottom() - 11.0,
            };
            Rect::new(a0, y, (a1 - a0).max(2.0), 3.0)
        };
        paint::clip_push(paint.target, rect.inset(4.0));
        paint::fill(paint.target, bar, 1.5, paint.palette.accent, 1.0);
        paint::clip_pop(paint.target);
    }
}

/// Content and action wiring of a modal dialog.
pub struct Dialog<'a> {
    pub title: &'a str,
    pub body: &'a str,
    /// Visual state of the confirm and cancel buttons.
    pub confirm: (Visual, Visual),
    /// Hit ids reported for the confirm and cancel buttons.
    pub ids: (u32, u32),
}

pub fn dialog(paint: &mut Paint<'_>, client: Rect, reveal: f32, dialog: &Dialog<'_>) {
    let Dialog {
        title,
        body,
        confirm: (ok, cancel),
        ids: (ok_id, cancel_id),
    } = *dialog;

    let reveal = reveal.clamp(0.0, 1.0);
    if reveal <= 0.01 {
        return;
    }
    let scrim = if paint.palette.dark { 0.55 } else { 0.32 };
    paint::fill(
        paint.target,
        client,
        0.0,
        [0x08, 0x10, 0x18],
        scrim * reveal,
    );
    let card = Rect::new(
        client.x + (client.w - 420.0) * 0.5,
        client.y + (client.h - 220.0) * 0.5 + (1.0 - reveal) * 10.0,
        420.0,
        220.0,
    );
    paint::shadow(paint.target, card, CARD_RADIUS, &paint.palette);
    paint::fill(paint.target, card, CARD_RADIUS, paint.palette.card, reveal);
    paint::stroke(
        paint.target,
        card,
        CARD_RADIUS,
        paint.palette.line,
        reveal,
        1.0,
    );
    paint::text(
        paint.target,
        &paint.fonts.title,
        title,
        Rect::new(card.x + 24.0, card.y + 20.0, card.w - 48.0, 32.0),
        paint.palette.text,
        reveal,
    );
    paint::text(
        paint.target,
        &paint.fonts.body,
        body,
        Rect::new(card.x + 24.0, card.y + 60.0, card.w - 48.0, 72.0),
        paint.palette.muted,
        reveal,
    );
    button(
        paint,
        Rect::new(card.right() - 220.0, card.bottom() - 56.0, 92.0, 34.0),
        "取消",
        Role::Subtle,
        cancel,
        Some(cancel_id),
    );
    button(
        paint,
        Rect::new(card.right() - 116.0, card.bottom() - 56.0, 92.0, 34.0),
        "确定",
        Role::Primary,
        ok,
        Some(ok_id),
    );
}

pub fn toast_bubble(paint: &mut Paint<'_>, rect: Rect, label: &str, reveal: f32) {
    let reveal = reveal.clamp(0.0, 1.0);
    if reveal <= 0.01 {
        return;
    }
    let rect = Rect::new(rect.x, rect.y + (1.0 - reveal) * 8.0, rect.w, rect.h);
    paint::shadow(paint.target, rect, 8.0, &paint.palette);
    paint::fill(
        paint.target,
        rect,
        8.0,
        mix(paint.palette.card, paint.palette.accent, 0.08),
        0.96 * reveal,
    );
    paint::stroke(paint.target, rect, 8.0, paint.palette.line, reveal, 1.0);
    paint::fill(
        paint.target,
        Rect::new(rect.x + 12.0, rect.y + 14.0, 6.0, 6.0),
        3.0,
        paint.palette.accent,
        reveal,
    );
    paint::text(
        paint.target,
        &paint.fonts.body,
        label,
        Rect::new(rect.x + 28.0, rect.y, rect.w - 40.0, rect.h),
        paint.palette.text,
        reveal,
    );
}

pub fn popover(
    paint: &mut Paint<'_>,
    rect: Rect,
    reveal: f32,
    rows: &[(&str, Visual, u32)],
) -> Rect {
    let reveal = reveal.clamp(0.0, 1.0);
    if reveal <= 0.01 || rows.is_empty() || rect.w < 8.0 {
        return Rect::new(0.0, 0.0, 0.0, 0.0);
    }
    let row_h = 36.0;
    paint::shadow(paint.target, rect, 8.0, &paint.palette);
    paint::fill(paint.target, rect, 8.0, paint.palette.card, 0.98 * reveal);
    paint::stroke(paint.target, rect, 8.0, paint.palette.line, reveal, 1.0);
    for (index, (label, visual, id)) in rows.iter().enumerate() {
        let row = Rect::new(
            rect.x + 6.0,
            rect.y + 6.0 + index as f32 * row_h,
            rect.w - 12.0,
            row_h - 2.0,
        );
        if visual.hover > 0.01 || visual.press > 0.01 {
            paint::fill(
                paint.target,
                row,
                6.0,
                mix(
                    paint.palette.control,
                    paint.palette.control_hover,
                    visual.hover.max(visual.press),
                ),
                reveal,
            );
        }
        paint::text(
            paint.target,
            &paint.fonts.body,
            label,
            row.inset(8.0),
            paint.palette.text,
            reveal,
        );
        paint::focus_ring(
            paint.target,
            row,
            6.0,
            paint.palette.accent,
            visual.focus * reveal,
        );
        paint.hit(Some(*id), row, *visual, HotKind::Click);
    }
    rect
}

pub fn section_title(paint: &mut Paint<'_>, rect: Rect, title: &str, hint: &str) {
    paint::fill(
        paint.target,
        Rect::new(rect.x, rect.y + 6.0, 3.0, 16.0),
        1.5,
        paint.palette.accent,
        1.0,
    );
    paint::text(
        paint.target,
        &paint.fonts.title,
        title,
        Rect::new(rect.x + 12.0, rect.y, 240.0, rect.h),
        paint.palette.text,
        1.0,
    );
    paint::text(
        paint.target,
        &paint.fonts.caption,
        hint,
        Rect::new(rect.x + 250.0, rect.y, (rect.w - 250.0).max(80.0), rect.h),
        paint.palette.muted,
        1.0,
    );
}

pub fn caption(paint: &mut Paint<'_>, rect: Rect, label: &str) {
    paint::text(
        paint.target,
        &paint.fonts.caption_center,
        label,
        rect,
        paint.palette.muted,
        1.0,
    );
}

pub fn body_text(paint: &mut Paint<'_>, rect: Rect, label: &str) {
    paint::text(
        paint.target,
        &paint.fonts.body,
        label,
        rect,
        paint.palette.text,
        1.0,
    );
}

pub fn muted(paint: &mut Paint<'_>, rect: Rect, label: &str) {
    paint::text(
        paint.target,
        &paint.fonts.caption,
        label,
        rect,
        paint.palette.muted,
        1.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_stays_within_character_sides() {
        let tall = Rect::new(0.0, 0.0, 80.0, 400.0);
        let (top, bottom) = nav_marker_span(tall, 3, 1);
        assert!((bottom - top) <= 28.0 + 0.01, "vertical {}", bottom - top);
        let wide = Rect::new(0.0, 0.0, 600.0, 44.0);
        let (left, right) = nav_marker_span(wide, 3, 1);
        assert!((right - left) <= 42.0 + 0.01, "horizontal {}", right - left);
        assert!(right - left > 20.0, "horizontal too short");
        let narrow = Rect::new(0.0, 0.0, 90.0, 40.0);
        let slot = nav_slot(narrow, 3, 0);
        let (a, b) = nav_marker_span(narrow, 3, 0);
        assert!(b - a <= slot.w + 0.01, "line overflowed the cell");
    }
}
