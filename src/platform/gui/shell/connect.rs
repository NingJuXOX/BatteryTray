//! Painting for the "接入" (connect/add-device) wizard page.
//!
//! Renders the device list, method/candidate/protocol/identity steps and the
//! edit-existing-device form through `widgets`, collecting hit regions for
//! `Shell`. Button actions and all business work stay in `Shell::activate` /
//! `studio`.
use super::*;

/// Operating hint for the protocol step, drawn inside the empty box only.
const PROTOCOL_HINT: &str = "操作说明：点提示词复制模板 → 粘贴 AI 返回的 JSON → 试读验证 → 下一步";

impl Shell {
    pub(super) fn paint_connect(&mut self, paint: &mut P<'_>, origin: Rect) {
        let editing = self.session.focus().is_some();
        self.paint_device_list(paint, origin, editing);
        let card = self.paint_connect_card(paint, origin, editing);
        paint::clip_push(paint.target, card);
        let column = if !editing && self.step == 2 { 640.0 } else { 520.0 };
        let (left, inner_w) = centered_column(card, column);
        let top = card.y + if editing { 20.0 } else { 84.0 };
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

    /// Left column: the new-device button plus the saved device list.
    pub(super) fn paint_device_list(&mut self, paint: &mut P<'_>, origin: Rect, editing: bool) {
        let new = Rect::new(origin.x, origin.y, 220.0, 36.0);
        btn(paint, self, new, "新建设备", if editing { Role::Subtle } else { Role::Primary }, ID_ADD);
        let mut list_y = origin.y + 48.0;
        for index in 0..self.cards.len() {
            self.paint_device_choice(paint, Rect::new(origin.x, list_y, 220.0, 42.0), index);
            list_y += 48.0;
        }
    }

    /// Right column, including the step header.
    pub(super) fn paint_connect_card(&mut self, paint: &mut P<'_>, origin: Rect, editing: bool) -> Rect {
        let card = Rect::new(origin.x + 236.0, origin.y, (origin.w - 236.0).max(280.0), origin.h.max(120.0));
        paint::fill(paint.target, card, 16.0, paint.palette.card, 1.0);
        if !editing {
            widgets::stepper(paint, card, &["方式", "选择", "协议", "显示"], self.step as usize);
            widgets::plate(paint, Rect::new(card.x, card.y, card.w, 72.0), ID_STEPPER);
        }
        card
    }

    /// Step 1: pick how the protocol will be produced.
    pub(super) fn paint_method_step(&mut self, paint: &mut P<'_>, left: f32, inner_w: f32, y: f32) {
        widgets::heading(paint, Rect::new(left, y + 28.0, inner_w, 28.0), "先选择一种导入方式");
        widgets::body_muted(
            paint,
            Rect::new(left, y + 60.0, inner_w, 24.0),
            "两种方式都会验证设备是否真的能读出电量，读到之前不能保存。",
        );
        self.method_button(
            paint,
            left,
            inner_w,
            y + 100.0,
            ("AI 分析", "选择设备 → 复制提示词 → AI 生成协议", Role::Primary, ID_METHOD_AI),
        );
        self.method_button(
            paint,
            left,
            inner_w,
            y + 188.0,
            ("JSON 导入", "粘贴已有 JSON，直接验证", Role::Subtle, ID_METHOD_JSON),
        );
        self.edit.hide();
        self.scroll.set_max(0.0);
    }

    /// One method option: a big button with its one-line caption below.
    fn method_button(&mut self, paint: &mut P<'_>, left: f32, w: f32, y: f32, option: (&str, &str, Role, u32)) {
        let (label, hint, role, id) = option;
        btn(paint, self, Rect::new(left, y, w, 52.0), label, role, id);
        widgets::muted(paint, Rect::new(left, y + 56.0, w, 22.0), hint);
    }

    /// Step 2: choose one of the inserted devices.
    pub(super) fn paint_candidate_step(&mut self, paint: &mut P<'_>, card: Rect, left: f32, inner_w: f32, top: f32) {
        let mut y = top;
        let bottom = card.bottom() - 64.0;
        paint::clip_push(paint.target, Rect::new(left, top, inner_w, (bottom - top).max(40.0)));
        if self.candidates.is_empty() {
            widgets::body_muted(paint, Rect::new(left, y, inner_w, 24.0), "正在列出已经插入的设备。");
            y += 36.0;
        }
        for (index, item) in self.candidates.iter().enumerate().take(24) {
            let id = ID_CANDIDATE + index as u32;
            let label = if item.auto {
                format!("标准电量 · {}  {:04X}:{:04X}", item.name, item.vid, item.pid)
            } else {
                format!("{}  {:04X}:{:04X}", item.name, item.vid, item.pid)
            };
            let role = if index == self.pick { Role::Primary } else { Role::Subtle };
            btn(paint, self, Rect::new(left, y - self.scroll.offset, inner_w, 36.0), &label, role, id);
            y += 44.0;
        }
        paint::clip_pop(paint.target);
        self.scroll.set_max((y - (bottom - top)).max(0.0));
        self.edit.hide();
        self.paint_footer(paint, card, &[("上一步", ID_BACK, Role::Subtle), ("下一步", ID_NEXT, Role::Primary)]);
    }

    /// Step 3: edit and test the protocol.
    pub(super) fn paint_protocol_step(&mut self, paint: &mut P<'_>, card: Rect, left: f32, inner_w: f32, top: f32) {
        let area = Rect::new(left, top, inner_w, (card.bottom() - 64.0 - top).max(80.0));
        self.paint_protocol_box(paint, area, PROTOCOL_HINT);
        self.scroll.set_max(0.0);
        let mut items = self.protocol_actions();
        items.extend_from_slice(&[("上一步", ID_BACK, Role::Subtle), ("下一步", ID_NEXT, Role::Primary)]);
        self.paint_footer(paint, card, &items);
    }

    /// Shared protocol actions: the prompt (only while no protocol is pasted)
    /// then test-read; callers append their own navigation buttons.
    pub(super) fn protocol_actions(&self) -> Vec<(&'static str, u32, Role)> {
        let mut items: Vec<(&'static str, u32, Role)> = Vec::new();
        if self.method == "ai" || self.protocol.trim().is_empty() {
            items.push(("提示词", ID_PROMPT, Role::Subtle));
        }
        items.push(("试读", ID_TEST, Role::Primary));
        items
    }

    /// Step 4: name and icon for a profile whose protocol already works.
    pub(super) fn paint_identity_step(&mut self, paint: &mut P<'_>, card: Rect, left: f32, inner_w: f32, top: f32) {
        self.paint_identity(paint, left, top, inner_w);
        self.edit.hide();
        self.scroll.set_max(0.0);
        self.paint_footer(paint, card, &[("上一步", ID_BACK, Role::Subtle), ("保存", ID_SAVE, Role::Primary)]);
    }

    /// Editing an existing profile: identity fields above, protocol below.
    pub(super) fn paint_edit_step(&mut self, paint: &mut P<'_>, card: Rect, left: f32, inner_w: f32, top: f32) {
        let next = self.paint_identity(paint, left, top, inner_w) + 16.0;
        let area = Rect::new(left, next, inner_w, (card.bottom() - 64.0 - next).max(80.0));
        self.paint_protocol_box(paint, area, "");
        self.scroll.set_max(0.0);
        let mut items = self.protocol_actions();
        items.extend_from_slice(&[("保存", ID_SAVE, Role::Primary), ("删除", ID_DELETE, Role::Danger)]);
        self.paint_footer(paint, card, &items);
    }

    /// Identity block: name field, both icon lines, caption, toggle row.
    pub(super) fn paint_identity(&mut self, paint: &mut P<'_>, x: f32, y: f32, w: f32) -> f32 {
        let mut flex = widgets::Flex::column(Rect::new(x, y, w, 400.0), 12.0);
        for height in [36.0, 62.0, 62.0, 20.0, 30.0] {
            flex.push(height);
        }
        let slot = flex.rects();
        field(paint, self, Rect::new(slot[0].x, slot[0].y, w.min(280.0), 36.0), &self.name, "设备名", ID_NAME);
        self.paint_icon_line(paint, slot[1].x, slot[1].y, slot[1].w, false);
        self.paint_icon_line(paint, slot[2].x, slot[2].y, slot[2].w, true);
        widgets::muted(paint, slot[3], "启用=持续轮询电量 · 托盘=在托盘区显示 · 通知=低电量提醒");
        let toggles = [
            ("启用", self.enabled, ID_FORM_ENABLED),
            ("托盘", self.tray, ID_FORM_TRAY),
            ("通知", self.notify_form, ID_FORM_NOTIFY),
        ];
        let mut row = widgets::Flex::row(Rect::new(slot[4].x, slot[4].y, slot[4].w, 30.0), 24.0);
        for (label, _, _) in toggles {
            row.push(paint::text_prefix_width(label, label.chars().count()) + 10.0 + 56.0);
        }
        for ((label, on, id), cell) in toggles.into_iter().zip(row.rects()) {
            widgets::toggle(paint, cell, label, self.switch_knob(id, on), self.visual(id), Some(id));
        }
        slot[4].bottom()
    }

    /// One icon line: glyph buttons, pick button, preview well.
    pub(super) fn paint_icon_line(&mut self, paint: &mut P<'_>, x: f32, y: f32, w: f32, tray: bool) -> f32 {
        let (title, selected, path, base, pick) = if tray {
            ("托盘图标", self.tray_icon.as_str(), self.tray_icon_path.clone(), ID_ICON_TRAY, ID_PICK_TRAY)
        } else {
            ("界面图标", self.icon.as_str(), self.icon_path.clone(), ID_ICON, ID_PICK)
        };
        widgets::icon_row(paint, Rect::new(x, y, w, 62.0), title, &ICON_KINDS, selected, |id| self.visual(id), base, pick);
        let well = Rect::new(x + 440.0, y + 20.0, 32.0, 32.0);
        if selected == "custom" && !path.is_empty() {
            draw_fit(paint.target, &path, well, 64);
        } else {
            widgets::device_icon(paint, well, glyph_of(selected), true);
        }
        y + 62.0
    }

    /// Draws the protocol editor. Caret, drag selection, clipboard and scroll
    /// live in the shared `TextEdit` component; this only wires the value in.
    pub(super) fn paint_protocol_box(&mut self, paint: &mut P<'_>, rect: Rect, hint: &str) {
        let (focused, visual) = (self.focus_field == ID_PROTOCOL, self.visual(ID_PROTOCOL));
        let _height = text_edit::text_area(paint, rect, &self.protocol, hint, &mut self.edit, focused, visual, Some(ID_PROTOCOL));
    }
}
