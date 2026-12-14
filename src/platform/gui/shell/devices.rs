use super::*;

impl Shell {
    pub(super) fn paint_page(&mut self, paint: &mut widgets::Paint<'_>, origin: Rect) {
        match self.session.page() {
            "settings" => self.paint_settings(paint, origin),
            "connect" => self.paint_connect(paint, origin),
            _ => self.paint_devices(paint, origin),
        }
    }

    pub(super) fn paint_devices(&mut self, paint: &mut widgets::Paint<'_>, origin: Rect) {
        let gap = 16.0;
        let pad = 12.0;
        let card_h = 132.0;
        if self.cards.is_empty() {
            paint::text(
                paint.target,
                &paint.fonts.body,
                "还没有设备。",
                Rect::new(origin.x, origin.y + 24.0, 240.0, 28.0),
                paint.palette.text,
                1.0,
            );
            widgets::button(
                paint,
                Rect::new(origin.x, origin.y + 64.0, 128.0, 38.0),
                "接入一台",
                Role::Primary,
                self.visual(ID_ADD),
                Some(ID_ADD),
            );
            self.max_scroll = 0.0;
            self.clear_areas();
            return;
        }
        let mut x = origin.x;
        let mut y = origin.y + 8.0 - self.scroll;
        let mut row_top = y;
        let mut row_bottom = y + card_h;
        for index in 0..self.cards.len() {
            let art = self.cards[index].art.clone();
            let card_w = self.card_width(paint, &art, card_h, pad);
            if x > origin.x && x + card_w > origin.x + origin.w {
                row_bottom = row_bottom.max(row_top + card_h);
                x = origin.x;
                y += card_h + gap;
                row_top = y;
            }
            let rect = Rect::new(x, y, card_w, card_h);
            if rect.bottom() >= origin.y && rect.y <= origin.bottom() {
                self.paint_device_card(paint, rect, index);
            }
            x += card_w + gap;
        }
        row_bottom = row_bottom.max(row_top + card_h);
        self.max_scroll = (row_bottom + 8.0 - origin.bottom()).max(0.0);
        self.clear_areas();
    }

    /// Card width follows the icon aspect ratio so the artwork fills the card.
    fn card_width(&self, paint: &widgets::Paint<'_>, art: &str, card_h: f32, pad: f32) -> f32 {
        let box_h = card_h - pad - 32.0;
        let aspect = if art.is_empty() {
            1.0
        } else {
            let px = ((box_h * self.dpi as f32 / 96.0).round() as u32).clamp(96, 640);
            let key = image_key(art, px);
            match ensure_image(paint.target, key, art, px) {
                Some((w, h)) if h > 0 => w as f32 / h as f32,
                _ => 1.0,
            }
        };
        (box_h * aspect + 2.0 * pad).clamp(220.0, 340.0)
    }

    pub(super) fn paint_device_choice(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        rect: Rect,
        index: usize,
    ) {
        let name = self.cards[index].name.clone();
        let icon = self.cards[index].icon.clone();
        let art = self.cards[index].art.clone();
        let on = self.session.focus() == Some(self.cards[index].key.as_str());
        let id = ID_CARD + index as u32 * 10;
        paint::fill(paint.target, rect, 8.0, paint.palette.control, 1.0);
        if on {
            paint::stroke(paint.target, rect, 8.0, paint.palette.accent, 1.5, 1.0);
        }
        let well = Rect::new(rect.x + 6.0, rect.y + 6.0, 30.0, 30.0);
        if art.is_empty() {
            widgets::device_icon(paint, well, glyph_of(&icon), true);
        } else {
            draw_fit(paint.target, &art, well, 64);
        }
        paint::text(
            paint.target,
            &paint.fonts.body,
            &name,
            Rect::new(rect.x + 42.0, rect.y, rect.w - 48.0, rect.h),
            paint.palette.text,
            1.0,
        );
        paint.hits.push(Hot {
            id,
            rect,
            disabled: false,
            kind: HotKind::Click,
        });
    }

    pub(super) fn paint_device_card(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        rect: Rect,
        index: usize,
    ) {
        let art = self.cards[index].art.clone();
        let name = self.cards[index].name.clone();
        let icon = self.cards[index].icon.clone();
        let percent = self.cards[index].percent;
        let charging = self.cards[index].charging;
        let id = ID_CARD + index as u32 * 10;
        let glow = self.visual(id).hover;
        paint::fill(paint.target, rect, 16.0, paint.palette.card, 1.0);
        paint::clip_push(paint.target, rect);
        let pad = 12.0;
        let art_box = Rect::new(
            rect.x + pad,
            rect.y + pad,
            rect.w - 2.0 * pad,
            rect.h - pad - 32.0,
        );
        if art.is_empty() {
            widgets::device_icon(paint, art_box, glyph_of(&icon), true);
        } else {
            let px = ((art_box.h * self.dpi as f32 / 96.0).round() as u32).clamp(96, 640);
            draw_fit(paint.target, &art, art_box, px);
        }
        paint::clip_pop(paint.target);
        paint::stroke(
            paint.target,
            rect,
            16.0,
            mix(paint.palette.line, paint.palette.accent, glow),
            1.0,
            1.0,
        );
        let ink = level_color(&paint.palette, percent, charging);
        paint::text(
            paint.target,
            &paint.fonts.section,
            &name,
            Rect::new(
                rect.x + pad,
                rect.y + rect.h - 30.0,
                (rect.w * 0.6).max(40.0),
                20.0,
            ),
            paint.palette.text,
            1.0,
        );
        let percent_text = percent
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "—".to_owned());
        paint::text(
            paint.target,
            &paint.fonts.percent,
            &percent_text,
            Rect::new(
                rect.x + rect.w - pad - 76.0,
                rect.y + rect.h - 30.0,
                76.0,
                20.0,
            ),
            if percent.is_some() {
                ink
            } else {
                paint.palette.muted
            },
            1.0,
        );
        let track = Rect::new(rect.x + pad, rect.bottom() - 6.0, rect.w - 2.0 * pad, 3.0);
        paint::fill(paint.target, track, 1.5, paint.palette.line, 1.0);
        if let Some(value) = percent {
            let width = track.w * f32::from(value) / 100.0;
            if width > 0.0 {
                paint::fill(
                    paint.target,
                    Rect::new(track.x, track.y, width, track.h),
                    1.5,
                    ink,
                    1.0,
                );
            }
        }
        paint.hits.push(Hot {
            id,
            rect,
            disabled: false,
            kind: HotKind::Click,
        });
    }
}
