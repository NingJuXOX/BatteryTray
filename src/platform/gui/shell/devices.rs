//! Painting for the panel's "设备" (devices) page and page dispatch.
//!
//! `paint_page` selects the paint routine for devices/settings/connect;
//! `paint_devices` lays out device cards in a wrapping row and delegates card
//! details to `paint_device_card`.
use super::*;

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
        if self.cards.is_empty() {
            widgets::body_text(paint, Rect::new(origin.x, origin.y + 24.0, 240.0, 28.0), "还没有设备。");
            btn(paint, self, Rect::new(origin.x, origin.y + 64.0, 128.0, 38.0), "接入一台", Role::Primary, ID_ADD);
            self.scroll.set_max(0.0);
            self.clear_areas();
            return;
        }
        let mut x = origin.x;
        let mut y = origin.y + 8.0 - self.scroll.offset;
        let (mut row_top, mut row_bottom) = (y, y + CARD_H);
        for index in 0..self.cards.len() {
            let art = self.cards[index].art.clone();
            let card_w = self.card_width(paint, &art, CARD_H, 12.0);
            if x > origin.x && x + card_w > origin.x + origin.w {
                row_bottom = row_bottom.max(row_top + CARD_H);
                x = origin.x;
                y += CARD_H + GAP;
                row_top = y;
            }
            let rect = Rect::new(x, y, card_w, CARD_H);
            if rect.bottom() >= origin.y && rect.y <= origin.bottom() {
                self.paint_device_card(paint, rect, index);
            }
            x += card_w + GAP;
        }
        row_bottom = row_bottom.max(row_top + CARD_H);
        self.scroll.set_max((row_bottom + 8.0 - origin.bottom()).max(0.0));
        self.clear_areas();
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

    pub(super) fn paint_device_choice(&mut self, paint: &mut P<'_>, rect: Rect, index: usize) {
        let art = self.cards[index].art.clone();
        let on = self.session.focus() == Some(self.cards[index].key.as_str());
        let bw = 1.0;
        if on {
            paint::fill(paint.target, rect, 8.0, paint.palette.accent, 1.0);
            paint::fill(paint.target, rect.inset(bw), 8.0 - bw, paint.palette.control, 1.0);
        } else {
            paint::fill(paint.target, rect, 8.0, paint.palette.control, 1.0);
        }
        let well = Rect::new(rect.x + 6.0, rect.y + 6.0, 30.0, 30.0);
        if art.is_empty() {
            widgets::device_icon(paint, well, glyph_of(&self.cards[index].icon), true);
        } else {
            draw_fit(paint.target, &art, well, 64);
        }
        widgets::body_text(paint, Rect::new(rect.x + 42.0, rect.y, rect.w - 48.0, rect.h), &self.cards[index].name);
        hit(paint, rect, ID_CARD + index as u32 * 10);
    }

    pub(super) fn paint_device_card(&mut self, paint: &mut P<'_>, rect: Rect, index: usize) {
        let art = self.cards[index].art.clone();
        let name = self.cards[index].name.clone();
        let icon = self.cards[index].icon.clone();
        let id = ID_CARD + index as u32 * 10;
        let (pad, text_w, bw) = (12.0, 108.0, 1.0);
        let glow = self.visual(id).hover;
        paint::fill(paint.target, rect, 16.0, mix(paint.palette.line, paint.palette.accent, glow), 1.0);
        paint::fill(paint.target, rect.inset(bw), 16.0 - bw, paint.palette.card, 1.0);
        paint::clip_push(paint.target, rect);
        let icon_box = Rect::new(rect.x + pad, rect.y + pad, rect.w - 2.0 * pad - 12.0 - text_w, rect.h - 2.0 * pad);
        if art.is_empty() {
            widgets::device_icon(paint, icon_box, glyph_of(&icon), true);
        } else {
            let px = ((icon_box.h * self.dpi as f32 / 96.0).round() as u32).clamp(96, 640);
            draw_fit(paint.target, &art, icon_box, px);
        }
        paint::clip_pop(paint.target);
        let tx = icon_box.right() + 12.0;
        widgets::heading(paint, Rect::new(tx, rect.y + pad, text_w + 12.0, 22.0), &name);
        widgets::battery_vertical(
            paint,
            Rect::new(tx, rect.y + pad + 34.0, text_w + 12.0, rect.h - 2.0 * pad - 46.0),
            self.cards[index].percent,
            self.cards[index].charging,
        );
        hit(paint, rect, id);
    }
}
