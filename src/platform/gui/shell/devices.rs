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
        let cols: usize = if origin.w >= 2.0 * 300.0 + gap { 2 } else { 1 };
        let card_w = ((origin.w - gap * (cols as f32 - 1.0)) / cols as f32).max(240.0);
        let card_h = 96.0;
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
        let mut bottom = origin.y;
        for index in 0..self.cards.len() {
            let col = index % cols;
            let row = index / cols;
            let rect = Rect::new(
                origin.x + col as f32 * (card_w + gap),
                origin.y + 8.0 + row as f32 * (card_h + gap) - self.scroll,
                card_w,
                card_h,
            );
            bottom = bottom.max(rect.bottom());
            if rect.bottom() < origin.y || rect.y > origin.bottom() {
                continue;
            }
            self.paint_device_card(paint, rect, index);
        }
        self.max_scroll =
            (origin.y + 8.0 + self.cards.len().div_ceil(cols) as f32 * (card_h + gap)
                - origin.bottom())
            .max(0.0);
        let _unused = bottom;
        self.clear_areas();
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
        if art.is_empty() {
            let selected = self.session.focus() == Some(self.cards[index].key.as_str());
            let status = if charging {
                StatusKind::Charging
            } else if percent.is_some() {
                StatusKind::Online
            } else {
                StatusKind::Missing
            };
            let sample = widgets::DeviceSample {
                name: &name,
                kind: glyph_of(&icon),
                percent,
                charging,
                status,
                selected,
            };
            widgets::device_card(paint, rect, &sample, self.visual(id), Some(id));
            return;
        }
        let glow = self.visual(id).hover;
        paint::fill(paint.target, rect, 16.0, paint.palette.card, 1.0);
        paint::clip_push(paint.target, rect);
        let fitted = Rect::new(rect.x + 12.0, rect.y + 12.0, 72.0, rect.h - 24.0);
        let px = ((72.0 * self.dpi as f32 / 96.0).round() as u32).clamp(96, 640);
        draw_fit(paint.target, &art, fitted, px);
        paint::clip_pop(paint.target);
        paint::stroke(
            paint.target,
            rect,
            16.0,
            mix(paint.palette.line, paint.palette.accent, glow),
            1.0,
            1.0,
        );
        paint::text(
            paint.target,
            &paint.fonts.section,
            &name,
            Rect::new(
                rect.x + 96.0,
                rect.y + 12.0,
                (rect.w - 108.0).max(40.0),
                22.0,
            ),
            paint.palette.text,
            1.0,
        );
        let percent_text = percent
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "—".to_owned());
        let ink = level_color(&paint.palette, percent, charging);
        paint::text(
            paint.target,
            &paint.fonts.percent,
            &percent_text,
            Rect::new(rect.x + 96.0, rect.y + 36.0, 96.0, 24.0),
            if percent.is_some() {
                ink
            } else {
                paint.palette.muted
            },
            1.0,
        );
        let track = Rect::new(
            rect.x + 96.0,
            rect.bottom() - 16.0,
            (rect.w - 108.0).max(40.0),
            4.0,
        );
        paint::fill(paint.target, track, 2.0, paint.palette.line, 1.0);
        if let Some(value) = percent {
            let width = track.w * f32::from(value) / 100.0;
            if width > 0.0 {
                paint::fill(
                    paint.target,
                    Rect::new(track.x, track.y, width, track.h),
                    2.0,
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
