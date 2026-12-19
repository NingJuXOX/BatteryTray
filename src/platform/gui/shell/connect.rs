//! Declarative "接入" (connect/add-device) wizard and profile editor.
//!
//! Ui owns layout, scrolling, pointer/keyboard focus and text editing. The
//! product only maps messages back to Shell actions and keeps its own model.
use super::settings::UiMessage;
use super::*;
use ningora::interact::Visual;
use ningora::ui::{Align, Justify, Size2, View};

const PROTOCOL_HINT: &str = "操作说明：点提示词复制模板 → 粘贴 AI 返回的 JSON → 试读验证 → 下一步";
const IDENTITY_H: f32 = 258.0;
const FOOTER_H: f32 = 36.0;
const GAP: f32 = 16.0;

fn spacer(height: f32) -> View<UiMessage> {
    View::column().height(height.max(0.0))
}

fn footer(items: &[(&str, u32, Role)]) -> View<UiMessage> {
    let mut row = View::row()
        .gap(8.0)
        .height(FOOTER_H)
        .width_percent(100.0)
        .justify_content(Justify::Center);
    for (label, id, role) in items {
        let width = if label.chars().count() > 2 { 84.0 } else { 72.0 };
        let button = View::button(*label, UiMessage::Activate(*id)).width(width).height(36.0);
        row = row.child(match *role {
            Role::Primary => button.primary(),
            Role::Danger => button.danger(),
            _ => button,
        });
    }
    row
}

impl Shell {
    pub(super) fn paint_connect(&mut self, paint: &mut P<'_>, origin: Rect) {
        let view = self.connect_view(origin);
        let viewport = Size2::new(origin.w, origin.h.max(1.0));
        let (target, fonts, palette) = (paint.target, paint.fonts, paint.palette);
        self.connect_ui
            .paint_scrolled_at(&view, target, fonts, palette, viewport, origin.x, origin.y);
    }

    /// Build the current wizard page without painting it. Kept separate so
    /// layout and accessibility can be exercised without a Direct2D target.
    fn connect_view(&self, origin: Rect) -> View<UiMessage> {
        let editing = self.session.focus().is_some();
        let right_w = (origin.w - 236.0).max(280.0);
        let top = if editing { 20.0 } else { 84.0 };
        let list_h = if self.candidates.is_empty() {
            24.0
        } else {
            let count = self.candidates.len().min(24) as f32;
            count * 36.0 + (count - 1.0) * 8.0
        };
        let minimum_h = if editing {
            438.0
        } else {
            match self.step {
                0 => 362.0,
                1 => top + list_h + 16.0 + FOOTER_H + 12.0,
                2 => top + 80.0 + GAP + FOOTER_H + 12.0,
                _ => top + IDENTITY_H + GAP + FOOTER_H + 12.0,
            }
        };
        let card_h = origin.h.max(120.0).max(minimum_h);
        let inner_w = (right_w - 56.0)
            .min(if !editing && self.step == 2 { 640.0 } else { 520.0 })
            .max(220.0);
        let body_h = (card_h - top - 12.0).max(1.0);
        let body = if editing {
            let text_h = (body_h - IDENTITY_H - GAP - GAP - FOOTER_H).max(80.0);
            let mut items = self.protocol_actions();
            items.push(("保存", ID_SAVE, Role::Primary));
            items.push(("删除", ID_DELETE, Role::Danger));
            View::column()
                .width(inner_w)
                .height(body_h)
                .gap(GAP)
                .child(self.identity_view(inner_w))
                .child(self.protocol_input(inner_w, text_h, ""))
                .child(footer(&items))
        } else {
            match self.step {
                0 => self.method_view(inner_w, body_h),
                1 => self.candidate_view(inner_w, body_h, list_h),
                2 => {
                    let text_h = (body_h - GAP - FOOTER_H).max(80.0);
                    let mut items = self.protocol_actions();
                    items.push(("上一步", ID_BACK, Role::Subtle));
                    items.push(("下一步", ID_NEXT, Role::Primary));
                    View::column()
                        .width(inner_w)
                        .height(body_h)
                        .gap(GAP)
                        .child(self.protocol_input(inner_w, text_h, PROTOCOL_HINT))
                        .child(footer(&items))
                }
                _ => {
                    let filler = (body_h - IDENTITY_H - FOOTER_H).max(0.0);
                    View::column()
                        .width(inner_w)
                        .height(body_h)
                        .gap(0.0)
                        .child(self.identity_view(inner_w))
                        .child(spacer(filler))
                        .child(footer(&[("上一步", ID_BACK, Role::Subtle), ("保存", ID_SAVE, Role::Primary)]))
                }
            }
        };
        let step = self.step as usize;
        let card = View::<UiMessage>::custom(right_w, card_h, move |paint, rect, _| {
            paint::fill(paint.target, rect, 16.0, paint.palette.card, 1.0);
            if !editing {
                widgets::stepper(paint, rect, &["方式", "选择", "协议", "显示"], step);
            }
        })
        .key("connect-card")
        .accessible_name("设备接入步骤")
        .align_items(Align::Center)
        .padding_xy(0.0, top)
        .child(body);
        let new_button = View::button("新建设备", UiMessage::Activate(ID_ADD))
            .key("new-device")
            .width(220.0)
            .height(36.0);
        let new_button = if editing { new_button } else { new_button.primary() };
        let mut list = View::column().gap(6.0);
        for index in 0..self.cards.len() {
            let card = &self.cards[index];
            let (name, icon, art) = (card.name.clone(), card.icon.clone(), card.art.clone());
            let selected = self.session.focus() == Some(card.key.as_str());
            let accessible_name = format!("选择设备：{name}");
            let renderer = move |paint: &mut widgets::Paint<'_>, rect: Rect, visual: Visual| {
                let fill = if selected {
                    paint.palette.control
                } else {
                    mix(paint.palette.control, paint.palette.control_hover, visual.hover)
                };
                paint::fill(paint.target, rect, 8.0, fill, 1.0);
                if selected {
                    paint::stroke(paint.target, rect, 8.0, paint.palette.accent, 1.0, 1.0);
                }
                let well = Rect::new(rect.x + 6.0, rect.y + 6.0, 30.0, 30.0);
                if art.is_empty() {
                    widgets::device_icon(paint, well, glyph_of(&icon), true);
                } else {
                    draw_fit(paint.target, &art, well, 64);
                }
                widgets::body_text(paint, Rect::new(rect.x + 42.0, rect.y, rect.w - 48.0, rect.h), &name);
            };
            list = list.child(
                View::<UiMessage>::custom(220.0, 42.0, renderer)
                    .key(format!("device-choice-{index}"))
                    .accessible_name(accessible_name)
                    .accessible_selected(selected)
                    .on_click(UiMessage::Activate(ID_CARD + index as u32 * 10)),
            );
        }
        let left = View::<UiMessage>::column()
            .width(220.0)
            .gap(12.0)
            .child(new_button)
            .child(list);
        View::<UiMessage>::row()
            .width_percent(100.0)
            .gap(GAP)
            .align_items(Align::Start)
            .child(left)
            .child(card)
    }

    fn method_view(&self, width: f32, height: f32) -> View<UiMessage> {
        let ai_hint = View::caption("选择设备 → 复制提示词 → AI 生成协议").height(22.0);
        let json_hint = View::caption("粘贴已有 JSON，直接验证").height(22.0);
        View::column()
            .width(width)
            .height(height)
            .gap(0.0)
            .child(spacer(28.0))
            .child(View::title("先选择一种导入方式").height(28.0))
            .child(spacer(4.0))
            .child(View::text("两种方式都会验证设备是否真的能读出电量，读到之前不能保存。").height(24.0))
            .child(spacer(16.0))
            .child(
                View::primary_button("AI 分析", UiMessage::Activate(ID_METHOD_AI))
                    .width(width)
                    .height(52.0),
            )
            .child(spacer(4.0))
            .child(ai_hint)
            .child(spacer(10.0))
            .child(
                View::button("JSON 导入", UiMessage::Activate(ID_METHOD_JSON))
                    .width(width)
                    .height(52.0),
            )
            .child(spacer(4.0))
            .child(json_hint)
    }

    fn candidate_view(&self, width: f32, height: f32, list_h: f32) -> View<UiMessage> {
        let mut rows = View::column().gap(8.0);
        if self.candidates.is_empty() {
            rows = rows.child(View::caption("正在列出已经插入的设备。").height(24.0));
        }
        for (index, item) in self.candidates.iter().enumerate().take(24) {
            let label = if item.auto {
                format!("标准电量 · {}  {:04X}:{:04X}", item.name, item.vid, item.pid)
            } else {
                format!("{}  {:04X}:{:04X}", item.name, item.vid, item.pid)
            };
            let button = View::button(label, UiMessage::Activate(ID_CANDIDATE + index as u32))
                .key(format!("candidate-{index}"))
                .accessible_selected(index == self.pick)
                .width(width)
                .height(36.0);
            rows = rows.child(if index == self.pick { button.primary() } else { button });
        }
        let filler = (height - list_h - GAP - FOOTER_H).max(0.0);
        View::column()
            .width(width)
            .height(height)
            .gap(0.0)
            .child(rows)
            .child(spacer(GAP))
            .child(spacer(filler))
            .child(footer(&[("上一步", ID_BACK, Role::Subtle), ("下一步", ID_NEXT, Role::Primary)]))
    }

    fn protocol_input(&self, width: f32, height: f32, hint: &str) -> View<UiMessage> {
        View::text_area(self.protocol.clone(), hint.to_owned(), |text| UiMessage::Text(ID_PROTOCOL, text))
            .key("protocol-input")
            .accessible_name("协议内容")
            .accessible_description("粘贴或编辑读取协议，然后试读验证")
            .width(width)
            .height(height.max(80.0))
    }

    fn identity_view(&self, width: f32) -> View<UiMessage> {
        let name = View::text_input(self.name.clone(), "设备名", |value| UiMessage::Text(ID_NAME, value))
            .key("name-input")
            .accessible_name("设备名称")
            .accessible_description("显示在设备卡片和托盘提示中的名称")
            .width(width.min(280.0))
            .height(36.0)
            .align_self(Align::Start);
        let enabled = View::row()
            .gap(8.0)
            .align_items(Align::Center)
            .child(View::text("启用"))
            .child(
                View::toggle(self.enabled, UiMessage::Activate(ID_FORM_ENABLED))
                    .key("form-enabled")
                    .accessible_name("启用设备")
                    .accessible_description("持续轮询这台设备的电量"),
            );
        let tray = View::row()
            .gap(8.0)
            .align_items(Align::Center)
            .child(View::text("托盘"))
            .child(
                View::toggle(self.tray, UiMessage::Activate(ID_FORM_TRAY))
                    .key("form-tray")
                    .accessible_name("显示在托盘")
                    .accessible_description("在通知区域显示设备图标"),
            );
        let notify = View::row()
            .gap(8.0)
            .align_items(Align::Center)
            .child(View::text("通知"))
            .child(
                View::toggle(self.notify_form, UiMessage::Activate(ID_FORM_NOTIFY))
                    .key("form-notify")
                    .accessible_name("低电量通知")
                    .accessible_description("低电量时发送系统通知"),
            );
        let switches = View::row()
            .height(30.0)
            .gap(24.0)
            .align_items(Align::Center)
            .child(enabled)
            .child(tray)
            .child(notify);
        View::column()
            .width(width)
            .height(IDENTITY_H)
            .gap(12.0)
            .child(name)
            .child(self.icon_line(false, width))
            .child(self.icon_line(true, width))
            .child(View::text("启用=持续轮询电量 · 托盘=在托盘区显示 · 通知=低电量提醒").height(20.0))
            .child(switches)
    }

    fn icon_line(&self, tray: bool, width: f32) -> View<UiMessage> {
        let (title, selected, path, base, pick, key) = if tray {
            ("托盘图标", self.tray_icon.as_str(), self.tray_icon_path.clone(), ID_ICON_TRAY, ID_PICK_TRAY, "tray-icon")
        } else {
            ("界面图标", self.icon.as_str(), self.icon_path.clone(), ID_ICON, ID_PICK, "panel-icon")
        };
        let mut glyphs = View::row().gap(6.0).height(32.0);
        for (offset, (kind, label)) in ICON_KINDS.iter().enumerate() {
            let button = View::button(*label, UiMessage::Activate(base + offset as u32))
                .key(format!("{key}-{}", kind))
                .accessible_name(format!("{title}：{label}"))
                .accessible_selected(selected == *kind)
                .width(62.0)
                .height(32.0);
            glyphs = glyphs.child(if selected == *kind { button.primary() } else { button });
        }
        let choose = View::button("选图片", UiMessage::Activate(pick))
            .key(format!("{key}-pick"))
            .accessible_name(format!("为{title}选择图片"))
            .width(84.0)
            .height(32.0);
        let art = selected == "custom" && !path.is_empty();
        let selected = selected.to_owned();
        let well = View::<UiMessage>::custom(32.0, 32.0, move |paint, rect, _| {
            if art {
                draw_fit(paint.target, &path, rect, 64);
            } else {
                widgets::device_icon(paint, rect, glyph_of(&selected), true);
            }
        })
        .key(format!("{key}-preview"));
        let row = View::row()
            .width(width)
            .height(32.0)
            .gap(10.0)
            .align_items(Align::Center)
            .child(glyphs)
            .child(choose)
            .child(well);
        View::column()
            .width(width)
            .height(62.0)
            .gap(2.0)
            .child(View::caption(title).height(18.0))
            .child(row)
    }

    /// Shared protocol actions: the prompt (only while no protocol is pasted)
    /// then test-read; callers append their own navigation buttons.
    fn protocol_actions(&self) -> Vec<(&'static str, u32, Role)> {
        let mut items = Vec::new();
        if self.method == "ai" || self.protocol.trim().is_empty() {
            items.push(("提示词", ID_PROMPT, Role::Subtle));
        }
        items.push(("试读", ID_TEST, Role::Primary));
        items
    }

    pub(super) fn connect_active(&self) -> bool {
        self.session.page() == "connect" && self.dialog.is_none()
    }

    pub(super) fn connect_owns_pointer(&self, x: f32, y: f32) -> bool {
        self.connect_active()
            && Rect::new(
                RAIL_W + 16.0,
                HEADER,
                (self.last_rect.w - RAIL_W - 32.0).max(240.0),
                (self.last_rect.h - HEADER - 12.0).max(80.0),
            )
            .contains(x, y)
    }

    /// Dispatch one round of Ui messages into existing Shell actions.
    pub(super) fn apply_connect_messages(&mut self) {
        for event in self.connect_ui.take_events() {
            match event.message {
                UiMessage::Activate(id) => self.activate(id),
                UiMessage::Text(id, value) => self.connect_text_changed(id, value),
            }
        }
    }

    fn connect_text_changed(&mut self, id: u32, value: String) {
        match id {
            ID_NAME => {
                self.name = value;
                self.name_auto = false;
            }
            ID_PROTOCOL => self.protocol = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigStore;
    use ningora::ui::{AccessibilityRole, TextMeasure, TextRequest, Ui};

    struct TestMeter;

    impl TextMeasure for TestMeter {
        fn measure(&self, request: &TextRequest<'_>) -> Size2 {
            let width = request.text.chars().count() as f32 * 12.0;
            Size2::new(width.min(request.max_width.unwrap_or(width)), 20.0)
        }
    }

    fn test_shell() -> std::io::Result<(tempfile::TempDir, Shell)> {
        let directory = tempfile::tempdir()?;
        let store = ConfigStore::new(directory.path().to_path_buf());
        Ok((directory, Shell::new(Session::open("connect", None, store))))
    }

    fn assert_interactive_nodes_named(ui: &Ui<UiMessage>) {
        for node in ui.accessibility().iter().filter(|node| {
            node.enabled
                && matches!(
                    node.role,
                    AccessibilityRole::Button
                        | AccessibilityRole::Switch
                        | AccessibilityRole::Slider
                        | AccessibilityRole::TextInput
                        | AccessibilityRole::TextArea
                )
        }) {
            assert!(!node.name.trim().is_empty(), "unnamed interactive node {:?}", node.id);
        }
    }

    #[test]
    fn candidate_and_card_actions_do_not_overlap_wizard_commands() -> std::io::Result<()> {
        let (_directory, mut shell) = test_shell()?;
        for index in 0..24 {
            let id = ID_CANDIDATE + index;
            // Do not dispatch a colliding command even in a failing test.
            assert!(!matches!(id, ID_TEST | ID_PROMPT | ID_SAVE | ID_DELETE | ID_PICK | ID_PICK_TRAY));
            shell.activate(id);
            assert_eq!(shell.pick, index as usize);
        }
        assert!(shell.job.is_none() && matches!(shell.pending, Pending::None));
        shell.show_page("devices");
        assert!(shell.page_owns(ID_CARD + 10 * 10));
        for id in [ID_THEME, ID_INTERVAL, ID_METHOD_AI, ID_ICON, ID_CANDIDATE, ID_SAVE_FORCE] {
            assert!(!shell.page_owns(id));
        }
        Ok(())
    }

    #[test]
    fn connect_method_semantics_expose_wizard_group_and_named_actions() -> std::io::Result<()> {
        let (_directory, shell) = test_shell()?;
        let view = shell.connect_view(Rect::new(0.0, 0.0, 900.0, 560.0));
        let mut ui = Ui::<UiMessage>::new();
        ui.prepare_scrolled(&view, Size2::new(900.0, 520.0), &TestMeter);
        assert!(ui
            .accessibility_node("connect-card")
            .is_some_and(|node| { node.role == AccessibilityRole::Custom && node.name == "设备接入步骤" && node.visible }));
        assert!(ui
            .accessibility_node("new-device")
            .is_some_and(|node| { node.role == AccessibilityRole::Button && node.name == "新建设备" && node.enabled }));
        assert!(ui
            .accessibility()
            .iter()
            .any(|node| { node.role == AccessibilityRole::Button && node.name == "AI 分析" && node.enabled }));
        assert!(ui
            .accessibility()
            .iter()
            .any(|node| { node.role == AccessibilityRole::Button && node.name == "JSON 导入" && node.enabled }));
        assert!(ui
            .accessibility()
            .iter()
            .any(|node| { node.role == AccessibilityRole::Text && node.name == "先选择一种导入方式" }));
        assert_interactive_nodes_named(&ui);
        Ok(())
    }

    #[test]
    fn connect_editor_semantics_report_field_values_switches_and_selected_icons() -> std::io::Result<()> {
        let (_directory, shell) = test_shell()?;
        let view = View::<UiMessage>::column()
            .gap(12.0)
            .child(shell.identity_view(520.0).accessible_name("设备标识设置"))
            .child(shell.protocol_input(520.0, 160.0, ""));
        let mut ui = Ui::<UiMessage>::new();
        ui.prepare_scrolled(&view, Size2::new(700.0, 500.0), &TestMeter);
        assert!(ui.accessibility_node("name-input").is_some_and(|node| {
            node.role == AccessibilityRole::TextInput
                && node.name == "设备名称"
                && node.value.as_deref() == Some(shell.name.as_str())
        }));
        assert!(ui.accessibility_node("protocol-input").is_some_and(|node| {
            node.role == AccessibilityRole::TextArea
                && node.name == "协议内容"
                && node.value.as_deref() == Some(shell.protocol.as_str())
        }));
        assert!(ui.accessibility_node("form-enabled").is_some_and(|node| {
            node.role == AccessibilityRole::Switch && node.name == "启用设备" && node.checked == Some(shell.enabled)
        }));
        assert!(ui.accessibility_node("form-tray").is_some_and(|node| {
            node.role == AccessibilityRole::Switch && node.name == "显示在托盘" && node.checked == Some(shell.tray)
        }));
        assert!(ui.accessibility_node("form-notify").is_some_and(|node| {
            node.role == AccessibilityRole::Switch && node.name == "低电量通知" && node.checked == Some(shell.notify_form)
        }));
        let icons: Vec<_> = ui
            .accessibility()
            .iter()
            .filter(|node| {
                node.role == AccessibilityRole::Button
                    && node
                        .key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("panel-icon-") || key.starts_with("tray-icon-"))
            })
            .collect();
        assert!(icons
            .iter()
            .any(|node| node.role == AccessibilityRole::Button && node.selected == Some(true)));
        assert!(icons
            .iter()
            .any(|node| node.role == AccessibilityRole::Button && node.selected == Some(false)));
        assert!(icons
            .iter()
            .all(|node| node.role == AccessibilityRole::Button && !node.name.is_empty()));
        assert_interactive_nodes_named(&ui);
        Ok(())
    }
}
