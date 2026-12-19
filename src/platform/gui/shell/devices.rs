//! Declarative "设备" (devices) page and page dispatch.
//!
//! Ui lays out rows, owns card hit-testing/hover motion and page scrolling.
//! Device artwork and the battery gauge remain product-rendered custom leaves.
use super::settings::UiMessage;
use super::*;
use ningora::interact::Visual;
use ningora::ui::{Align, Size2, View};

impl Shell {
    pub(super) fn paint_page(&mut self, paint: &mut P<'_>, origin: Rect) {
        match self.session.page() {
            "settings" => self.paint_settings(paint, origin),
            "connect" => self.paint_connect(paint, origin),
            _ => self.paint_devices(paint, origin),
        }
    }

    pub(super) fn paint_devices(&mut self, paint: &mut P<'_>, origin: Rect) {
        const GAP: f32 = 16.0;
        const CARD_H: f32 = 160.0;
        let viewport = Size2::new(origin.w, origin.h.max(1.0));
        let (target, fonts, palette) = (paint.target, paint.fonts, paint.palette);
        if self.cards.is_empty() {
            let view = View::<UiMessage>::column()
                .padding_xy(0.0, 24.0)
                .gap(20.0)
                .child(View::text("还没有设备。"))
                .child(
                    View::primary_button("接入一台", UiMessage::Activate(ID_ADD))
                        .key("devices-empty-add")
                        .width(128.0)
                        .height(38.0),
                );
            self.devices_ui
                .paint_scrolled_at(&view, target, fonts, palette, viewport, origin.x, origin.y);
            return;
        }
        let widths: Vec<f32> = self
            .cards
            .iter()
            .map(|card| self.card_width(paint, &card.art, CARD_H, 12.0))
            .collect();
        let mut rows: Vec<View<UiMessage>> = Vec::new();
        let mut row: Option<View<UiMessage>> = None;
        let mut used = 0.0;
        for (index, &card_w) in widths.iter().enumerate() {
            if used > 0.0 && used + card_w > origin.w {
                if let Some(finished) = row.take() {
                    rows.push(finished);
                }
                used = 0.0;
            }
            let card = &self.cards[index];
            let (art, name, icon, percent, charging, dpi) =
                (card.art.clone(), card.name.clone(), card.icon.clone(), card.percent, card.charging, self.dpi);
            let accessible_name = match percent {
                Some(level) => format!("{name}，电量 {level}%{}", if charging { "，正在充电" } else { "" }),
                None => format!("{name}，电量未知"),
            };
            let renderer = move |paint: &mut widgets::Paint<'_>, rect: Rect, visual: Visual| {
                let (pad, text_w, border) = (12.0, 108.0, 1.0);
                paint::fill(paint.target, rect, 16.0, mix(paint.palette.line, paint.palette.accent, visual.hover), 1.0);
                paint::fill(paint.target, rect.inset(border), 16.0 - border, paint.palette.card, 1.0);
                paint::clip_push(paint.target, rect);
                let icon_box = Rect::new(rect.x + pad, rect.y + pad, rect.w - 2.0 * pad - 12.0 - text_w, rect.h - 2.0 * pad);
                if art.is_empty() {
                    widgets::device_icon(paint, icon_box, glyph_of(&icon), true);
                } else {
                    let px = ((icon_box.h * dpi as f32 / 96.0).round() as u32).clamp(96, 640);
                    draw_fit(paint.target, &art, icon_box, px);
                }
                paint::clip_pop(paint.target);
                let tx = icon_box.right() + 12.0;
                widgets::heading(paint, Rect::new(tx, rect.y + pad, text_w + 12.0, 22.0), &name);
                widgets::battery_vertical(
                    paint,
                    Rect::new(tx, rect.y + pad + 34.0, text_w + 12.0, rect.h - 2.0 * pad - 46.0),
                    percent,
                    charging,
                );
            };
            let leaf = View::<UiMessage>::custom(card_w, CARD_H, renderer)
                .key(format!("device-{index}"))
                .accessible_name(accessible_name)
                .accessible_description("打开这台设备的设置")
                .on_click(UiMessage::Activate(ID_CARD + index as u32 * 10));
            let next = row
                .take()
                .unwrap_or_else(|| View::row().gap(GAP).align_items(Align::Start))
                .child(leaf);
            row = Some(next);
            used += card_w + GAP;
        }
        if let Some(last) = row {
            rows.push(last);
        }
        let mut root = View::<UiMessage>::column().width_percent(100.0).padding_xy(0.0, 8.0).gap(GAP);
        for row in rows {
            root = root.child(row);
        }
        self.devices_ui
            .paint_scrolled_at(&root, target, fonts, palette, viewport, origin.x, origin.y);
    }

    /// Card width follows the icon aspect ratio so the artwork fills the left box.
    fn card_width(&self, paint: &P<'_>, art: &str, card_h: f32, pad: f32) -> f32 {
        let box_h = card_h - 2.0 * pad;
        let aspect = if art.is_empty() {
            1.0
        } else {
            let px = ((box_h * self.dpi as f32 / 96.0).round() as u32).clamp(96, 640);
            match ensure_image(paint.target, image_key(art, px), art, px) {
                Some((w, h)) if h > 0 => w as f32 / h as f32,
                _ => 1.0,
            }
        };
        (box_h * aspect + 132.0 + 2.0 * pad).clamp(260.0, 420.0)
    }

    pub(super) fn devices_active(&self) -> bool {
        self.session.page() == "devices" && self.dialog.is_none()
    }

    pub(super) fn devices_owns_pointer(&self, x: f32, y: f32) -> bool {
        self.devices_active()
            && Rect::new(
                RAIL_W + 16.0,
                HEADER,
                (self.last_rect.w - RAIL_W - 32.0).max(240.0),
                (self.last_rect.h - HEADER - 12.0).max(80.0),
            )
            .contains(x, y)
    }

    /// Route one round of card activations through the existing Shell actions.
    pub(super) fn apply_devices_messages(&mut self) {
        for event in self.devices_ui.take_events() {
            if let UiMessage::Activate(id) = event.message {
                self.activate(id);
            }
        }
    }
}
