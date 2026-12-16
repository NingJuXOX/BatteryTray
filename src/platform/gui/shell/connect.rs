use super::*;

impl Shell {
    pub(super) fn paint_connect(&mut self, paint: &mut widgets::Paint<'_>, origin: Rect) {
        let editing = self.session.focus().is_some();
        self.paint_device_list(paint, origin, editing);
        let card = self.paint_connect_card(paint, origin, editing);
        paint::clip_push(paint.target, card);
        let column = if !editing && self.step == 2 {
            640.0
        } else {
            520.0
        };
        let (left, inner_w) = centered_column(card, column);
        let top = card.y + if editing { 20.0 } else { 84.0 };
        self.output_box = Rect::new(0.0, 0.0, 0.0, 0.0);
        if editing {
            self.paint_edit_step(paint, card, left, inner_w, top);
        } else {
            match self.step {
                0 => self.paint_method_step(paint, left, inner_w, top),
                1 => self.paint_candidate_step(paint, card, left, inner_w, top),
                2 => self.paint_protocol_step(paint, card, left, inner_w, top),
                _ => self.paint_identity_step(paint, card, left, inner_w, top),
            }
        }
        paint::clip_pop(paint.target);
    }

    /// Left column of the connect page: the new-device button and the saved
    /// device list.
    pub(super) fn paint_device_list(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        origin: Rect,
        editing: bool,
    ) {
        let list_w = 220.0;
        widgets::button(
            paint,
            Rect::new(origin.x, origin.y, list_w, 36.0),
            "新建设备",
            if editing { Role::Subtle } else { Role::Primary },
            self.visual(ID_ADD),
            Some(ID_ADD),
        );
        let mut list_y = origin.y + 48.0;
        for index in 0..self.cards.len() {
            self.paint_device_choice(paint, Rect::new(origin.x, list_y, list_w, 42.0), index);
            list_y += 48.0;
        }
    }

    /// Right column of the connect page, including the step header.
    pub(super) fn paint_connect_card(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        origin: Rect,
        editing: bool,
    ) -> Rect {
        let list_w = 220.0;
        let card = Rect::new(
            origin.x + list_w + 16.0,
            origin.y,
            (origin.w - list_w - 16.0).max(280.0),
            origin.h.max(120.0),
        );
        paint::fill(paint.target, card, 16.0, paint.palette.card, 1.0);
        if !editing {
            widgets::stepper(
                paint,
                card,
                &["方式", "选择", "协议", "显示"],
                self.step as usize,
            );
            widgets::plate(paint, Rect::new(card.x, card.y, card.w, 72.0), ID_STEPPER);
        }
        card
    }

    /// Step 1: pick how the protocol will be produced.
    pub(super) fn paint_method_step(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        left: f32,
        inner_w: f32,
        y: f32,
    ) {
        paint::text(
            paint.target,
            &paint.fonts.section,
            "先选择一种导入方式",
            Rect::new(left, y + 28.0, inner_w, 28.0),
            paint.palette.text,
            1.0,
        );
        paint::text(
            paint.target,
            &paint.fonts.body,
            "两种方式都会验证设备是否真的能读出电量，读到之前不能保存。",
            Rect::new(left, y + 60.0, inner_w, 24.0),
            paint.palette.muted,
            1.0,
        );
        widgets::button(
            paint,
            Rect::new(left, y + 100.0, inner_w, 52.0),
            "AI 分析",
            Role::Primary,
            self.visual(ID_METHOD_AI),
            Some(ID_METHOD_AI),
        );
        paint::text(
            paint.target,
            &paint.fonts.caption,
            "选择设备 → 复制提示词 → AI 生成协议",
            Rect::new(left, y + 156.0, inner_w, 22.0),
            paint.palette.muted,
            1.0,
        );
        widgets::button(
            paint,
            Rect::new(left, y + 188.0, inner_w, 52.0),
            "JSON 导入",
            Role::Subtle,
            self.visual(ID_METHOD_JSON),
            Some(ID_METHOD_JSON),
        );
        paint::text(
            paint.target,
            &paint.fonts.caption,
            "粘贴已有 JSON，直接验证",
            Rect::new(left, y + 244.0, inner_w, 22.0),
            paint.palette.muted,
            1.0,
        );
        self.protocol_box = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.max_scroll = 0.0;
    }

    /// Step 2: choose one of the inserted devices.
    pub(super) fn paint_candidate_step(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        card: Rect,
        left: f32,
        inner_w: f32,
        top: f32,
    ) {
        let mut y = top;
        let bottom = card.bottom() - 64.0;
        paint::clip_push(
            paint.target,
            Rect::new(left, top, inner_w, (bottom - top).max(40.0)),
        );
        if self.candidates.is_empty() {
            paint::text(
                paint.target,
                &paint.fonts.body,
                "正在列出已经插入的设备。",
                Rect::new(left, y, inner_w, 24.0),
                paint.palette.muted,
                1.0,
            );
            y += 36.0;
        }
        for (index, item) in self.candidates.iter().enumerate().take(24) {
            let id = ID_CANDIDATE + index as u32;
            let label = format!("{}  {:04X}:{:04X}", item.name, item.vid, item.pid);
            let role = if index == self.pick {
                Role::Primary
            } else {
                Role::Subtle
            };
            widgets::button(
                paint,
                Rect::new(left, y - self.scroll, inner_w, 36.0),
                &label,
                role,
                self.visual(id),
                Some(id),
            );
            y += 44.0;
        }
        paint::clip_pop(paint.target);
        self.max_scroll = (y - (bottom - top)).max(0.0);
        self.protocol_box = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.paint_footer(
            paint,
            card,
            &[
                ("上一步", ID_BACK, Role::Subtle),
                ("下一步", ID_NEXT, Role::Primary),
            ],
        );
    }

    /// Step 3: edit and test the protocol.
    pub(super) fn paint_protocol_step(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        card: Rect,
        left: f32,
        inner_w: f32,
        top: f32,
    ) {
        let edit = Rect::new(left, top, inner_w, (card.bottom() - 64.0 - top).max(80.0));
        self.paint_protocol_box(paint, edit);
        self.max_scroll = 0.0;
        let mut items: Vec<(&str, u32, Role)> = vec![
            ("检查", ID_CHECK, Role::Subtle),
            ("试读", ID_TEST, Role::Primary),
        ];
        if self.protocol.trim().is_empty() {
            items.push(("提示词", ID_PROMPT, Role::Subtle));
        }
        items.extend_from_slice(&[
            ("上一步", ID_BACK, Role::Subtle),
            ("下一步", ID_NEXT, Role::Primary),
        ]);
        self.paint_footer(paint, card, &items);
    }

    /// Step 4: name and icon for a profile whose protocol already works.
    pub(super) fn paint_identity_step(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        card: Rect,
        left: f32,
        inner_w: f32,
        top: f32,
    ) {
        self.paint_identity(paint, left, top, inner_w);
        self.protocol_box = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.max_scroll = 0.0;
        self.paint_footer(
            paint,
            card,
            &[
                ("上一步", ID_BACK, Role::Subtle),
                ("保存", ID_SAVE, Role::Primary),
            ],
        );
    }

    /// Editing an existing profile: identity fields above, protocol below.
    pub(super) fn paint_edit_step(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        card: Rect,
        left: f32,
        inner_w: f32,
        top: f32,
    ) {
        let next = self.paint_identity(paint, left, top, inner_w);
        let edit = Rect::new(left, next, inner_w, (card.bottom() - 64.0 - next).max(80.0));
        self.paint_protocol_box(paint, edit);
        self.max_scroll = 0.0;
        let mut items: Vec<(&str, u32, Role)> = vec![
            ("检查", ID_CHECK, Role::Subtle),
            ("试读", ID_TEST, Role::Primary),
        ];
        if self.protocol.trim().is_empty() {
            items.push(("提示词", ID_PROMPT, Role::Subtle));
        }
        items.extend_from_slice(&[
            ("保存", ID_SAVE, Role::Primary),
            ("删除", ID_DELETE, Role::Danger),
        ]);
        self.paint_footer(paint, card, &items);
    }

    pub(super) fn paint_identity(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        x: f32,
        mut y: f32,
        w: f32,
    ) -> f32 {
        widgets::text_field(
            paint,
            Rect::new(x, y, w.min(280.0), 36.0),
            &self.name,
            "设备名",
            caret_for(self, ID_NAME),
            self.visual(ID_NAME),
            Some(ID_NAME),
        );
        y += 48.0;
        y = self.paint_icon_line(paint, x, y, w, false);
        y = self.paint_icon_line(paint, x, y, w, true);
        let on = if self.enabled {
            Role::Primary
        } else {
            Role::Subtle
        };
        let tray_role = if self.tray {
            Role::Primary
        } else {
            Role::Subtle
        };
        widgets::button(
            paint,
            Rect::new(x, y, 72.0, 34.0),
            "启用",
            on,
            self.visual(ID_FORM_ENABLED),
            Some(ID_FORM_ENABLED),
        );
        widgets::button(
            paint,
            Rect::new(x + 80.0, y, 72.0, 34.0),
            "托盘",
            tray_role,
            self.visual(ID_FORM_TRAY),
            Some(ID_FORM_TRAY),
        );
        let notify_role = if self.notify_form {
            Role::Primary
        } else {
            Role::Subtle
        };
        widgets::button(
            paint,
            Rect::new(x + 160.0, y, 72.0, 34.0),
            "通知",
            notify_role,
            self.visual(ID_FORM_NOTIFY),
            Some(ID_FORM_NOTIFY),
        );
        y + 46.0
    }

    pub(super) fn paint_icon_line(
        &mut self,
        paint: &mut widgets::Paint<'_>,
        x: f32,
        y: f32,
        w: f32,
        tray: bool,
    ) -> f32 {
        let title = if tray { "托盘图标" } else { "界面图标" };
        let selected = if tray {
            self.tray_icon.as_str()
        } else {
            self.icon.as_str()
        };
        let path = if tray {
            self.tray_icon_path.clone()
        } else {
            self.icon_path.clone()
        };
        let base = if tray { ID_ICON_TRAY } else { ID_ICON };
        let pick = if tray { ID_PICK_TRAY } else { ID_PICK };
        paint::text(
            paint.target,
            &paint.fonts.caption,
            title,
            Rect::new(x, y, w, 18.0),
            paint.palette.muted,
            1.0,
        );
        let row = y + 20.0;
        for (offset, kind) in ICON_KINDS.iter().enumerate() {
            let id = base + offset as u32;
            let role = if selected == kind.0 {
                Role::Primary
            } else {
                Role::Subtle
            };
            widgets::button(
                paint,
                Rect::new(x + offset as f32 * 68.0, row, 62.0, 32.0),
                kind.1,
                role,
                self.visual(id),
                Some(id),
            );
        }
        widgets::button(
            paint,
            Rect::new(x + 348.0, row, 84.0, 32.0),
            "选图片",
            Role::Subtle,
            self.visual(pick),
            Some(pick),
        );
        let well = Rect::new(x + 440.0, row, 32.0, 32.0);
        if selected == "custom" && !path.is_empty() {
            draw_fit(paint.target, &path, well, 64);
        } else {
            widgets::device_icon(paint, well, glyph_of(selected), true);
        }
        row + 42.0
    }

    pub(super) fn paint_protocol_box(&mut self, paint: &mut widgets::Paint<'_>, rect: Rect) {
        let caret = if self.focus_field == ID_PROTOCOL {
            Some(self.protocol_caret)
        } else {
            None
        };
        let _height = widgets::text_area(
            paint,
            rect,
            &self.protocol,
            self.protocol_scroll,
            caret,
            self.visual(ID_PROTOCOL),
            Some(ID_PROTOCOL),
        );
        self.protocol_box = rect;
        if let Some((a, b)) = self.protocol_sel {
            if b > a {
                let width = (rect.w - 20.0).max(40.0);
                let end = b.min(a + 4000);
                let mut groups: Vec<(f32, f32, f32)> = Vec::new();
                for i in a..end {
                    let (x, y) = paint::area_caret(&self.protocol, width, i);
                    let (nx, _) = paint::area_caret(&self.protocol, width, i + 1);
                    let w = (nx - x).max(6.0);
                    if let Some(last) = groups.last_mut() {
                        if (last.0 - y).abs() < 1.0 {
                            last.1 = last.1.min(x);
                            last.2 = last.2.max(x + w);
                            continue;
                        }
                    }
                    groups.push((y, x, x + w));
                }
                paint::clip_push(paint.target, rect);
                for (y, minx, maxx) in groups {
                    paint::fill(
                        paint.target,
                        Rect::new(
                            rect.x + 10.0 + minx,
                            rect.y + 10.0 + y - self.protocol_scroll,
                            maxx - minx,
                            18.0,
                        ),
                        2.0,
                        self.theme.accent,
                        0.3,
                    );
                }
                paint::clip_pop(paint.target);
            }
        }
    }

    pub(super) fn insert_protocol(&mut self, ch: char) {
        self.delete_selection();
        self.protocol_caret = widgets::caret_insert(&mut self.protocol, self.protocol_caret, ch);
        self.reveal_protocol_caret();
    }

    pub(super) fn delete_selection(&mut self) {
        if let Some((a, b)) = self.protocol_sel.take() {
            if b > a {
                let chars: Vec<char> = self.protocol.chars().collect();
                let mut out = String::with_capacity(chars.len().saturating_sub(b - a));
                for (i, ch) in chars.iter().enumerate() {
                    if i < a || i >= b {
                        out.push(*ch);
                    }
                }
                self.protocol = out;
                self.protocol_caret = a;
            }
        }
    }

    pub(super) fn backspace_protocol(&mut self) {
        self.delete_selection();
        self.protocol_caret = widgets::caret_backspace(&mut self.protocol, self.protocol_caret);
        self.reveal_protocol_caret();
    }

    pub(super) fn reveal_protocol_caret(&mut self) {
        let width = (self.protocol_box.w - 20.0).max(40.0);
        let (_x, y) = paint::area_caret(&self.protocol, width, self.protocol_caret);
        let view = (self.protocol_box.h - 20.0).max(20.0);
        if y < self.protocol_scroll {
            self.protocol_scroll = y;
        } else if y + 20.0 > self.protocol_scroll + view {
            self.protocol_scroll = y + 20.0 - view;
        }
    }

    pub(super) fn paste_protocol(&mut self) {
        self.delete_selection();
        let Some(text) = clipboard::text() else {
            return;
        };
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            self.insert_protocol(ch);
        }
    }
}
