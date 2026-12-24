//! Declarative "接入" (connect/add-device) wizard and profile editor.
//!
//! Ui owns layout, scrolling, pointer/keyboard focus and text editing. The
//! product only maps messages back to Shell actions and keeps its own model.
use super::*;
use ningora::geom::mix;
use ningora::interact::Visual;
use ningora::prelude::{col, row, Align, Justify, View};

const GAP: f32 = 16.0;

fn footer(items: &[(&str, u32, Role)]) -> View<UiMessage> {
    let mut row = View::row().gap(8.0).justify_content(Justify::End);
    for &(label, id, role) in items {
        let button = View::button(label, UiMessage::Activate(id))
            .key(format!("action-{id}"))
            .min_width(72.0)
            .height(36.0);
        row = match role {
            Role::Primary => row.child(button.primary()),
            Role::Danger => row.child(button.danger()).child(View::spacer()),
            _ => row.child(button),
        };
    }
    row
}

impl Shell {
    pub(super) fn connect_view(&self, origin: Rect) -> View<UiMessage> {
        let editing = self.session.focus().is_some();
        let sidebar = (origin.w * 0.23).clamp(164.0, 220.0);
        let width = (origin.w - sidebar - GAP - 40.0).clamp(360.0, 680.0);
        let mut content = View::column().gap(GAP).align_items(Align::Center);
        if !editing {
            let step = self.step as usize;
            let progress = View::custom(width, 68.0, move |paint, rect, _| {
                widgets::stepper(paint, rect, &["方式", "选择", "协议", "显示"], step);
            })
            .accessible_name(format!("第 {} 步，共 4 步", step + 1));
            content = content.child(progress);
        }
        let body = if self.step == 1 {
            self.candidate_view(width)
        } else if editing {
            let mut items = self.protocol_actions();
            items.push(("保存", ID_SAVE, Role::Primary));
            let mut modes = Vec::new();
            if self.draft.editing_alternate {
                modes.push(("返回主连接", ID_MODE, Role::Subtle));
                modes.push((
                    if self.draft.prefer_alternate {
                        "撤销优先"
                    } else {
                        "设为主连接"
                    },
                    ID_PREFER,
                    Role::Subtle,
                ));
            } else {
                items.insert(0, ("删除", ID_DELETE, Role::Danger));
                if self.draft.alternate_json.is_empty() {
                    modes.push(("复用协议", ID_REUSE, Role::Subtle));
                } else {
                    modes.push(("备用连接", ID_MODE, Role::Subtle));
                    modes.push((
                        if self.draft.remove_alternate {
                            "撤销移除"
                        } else {
                            "移除备用"
                        },
                        ID_UNLINK,
                        Role::Subtle,
                    ));
                }
            }
            col![
                self.identity_view(width),
                View::divider(),
                row![View::text("连接协议"), View::spacer(), footer(&modes)].align_items(Align::Center),
                self.protocol_editor(width, 104.0, "协议 JSON"),
                footer(&items),
            ]
            .width(width)
            .gap(12.0)
        } else {
            match self.step {
                0 => Self::method_view(width),
                2 => {
                    let mut items = self.protocol_actions();
                    items.push(("上一步", ID_BACK, Role::Subtle));
                    items.push(("下一步", ID_NEXT, Role::Primary));
                    col![
                        View::setting_row("协议 JSON", "", self.reference_input(204.0)),
                        self.protocol_editor(width, 160.0, "在此粘贴协议 JSON"),
                        footer(&items),
                    ]
                    .width(width)
                    .gap(GAP)
                }
                _ => {
                    let mut items = vec![("上一步", ID_BACK, Role::Subtle), ("保存", ID_SAVE, Role::Primary)];
                    if self.correction.is_some() {
                        items.insert(0, ("复制纠错提示词", ID_CORRECTION, Role::Subtle));
                    }
                    col![self.identity_view(width), View::divider(), footer(&items)]
                        .width(width)
                        .gap(GAP)
                }
            }
        };
        // Leave the footer in the normal flow. Only the protocol editor
        // consumes spare height, so notes can wrap without hiding actions.
        let card = View::card(content.child(body.grow(1.0)).grow(1.0))
            .min_height(if self.step == 2 { origin.h } else { 0.0 })
            .padding_xy(20.0, 16.0)
            .key("connect-card")
            .accessible_name(if editing { "编辑设备" } else { "设备接入步骤" })
            .grow(1.0);
        let new_button = View::button("新建设备", UiMessage::Activate(ID_ADD))
            .key("new-device")
            .accessible_selected(!editing)
            .height(38.0);
        let mut list = View::column().gap(6.0);
        let artwork_px = devices::artwork_px(self.dpi);
        let sortable = self.state.cards.len() > 1;
        for (index, card) in self.state.cards.iter().enumerate() {
            let state = Rc::clone(&self.state);
            let selected = self.session.focus() == Some(card.device.key.as_str());
            let accessible_name = format!("选择设备：{}", card.device.name);
            let renderer = move |paint: &mut widgets::Paint<'_>, rect: Rect, visual: Visual| {
                if !overlaps(rect, origin) {
                    return;
                }
                let fill = if selected {
                    mix(paint.palette.control, paint.palette.accent, 0.09)
                } else {
                    mix(paint.palette.control, paint.palette.control_hover, visual.hover)
                };
                paint::fill(paint.target, rect, 8.0, fill, 1.0);
                if selected {
                    paint::stroke(paint.target, rect, 8.0, paint.palette.accent, 1.0, 1.0);
                }
                let well = Rect::new(rect.x + 6.0, rect.y + 6.0, 30.0, 30.0);
                let device = &state.cards[index].device;
                draw_art(paint, well, &device.icon, &device.icon_path, artwork_px);
                let mut label = Rect::new(rect.x + 42.0, rect.y, rect.w - 48.0, rect.h);
                if sortable {
                    label.w -= 28.0;
                    widgets::drag_handle(paint, Rect::new(rect.right() - 32.0, rect.y, 28.0, rect.h), visual);
                }
                widgets::device_label(paint, label, &device.name, true);
            };
            list = list.child(
                View::custom(sidebar, 42.0, renderer)
                    .key(format!("device-choice-{}", card.device.key))
                    .accessible_name(accessible_name)
                    .accessible_selected(selected)
                    .on_click(UiMessage::SelectDevice(card.device.key.clone())),
            );
        }
        let left = col![new_button, list].width(sidebar).shrink(0.0).gap(12.0);
        row![left, card].gap(GAP).align_items(Align::Start)
    }

    fn method_view(width: f32) -> View<UiMessage> {
        const BREAKPOINT: f32 = 510.0;
        let item_width = if width < BREAKPOINT { width } else { (width - GAP) * 0.5 };
        let ai = col![
            View::primary_button("AI 分析", UiMessage::Activate(ID_METHOD_AI))
                .key("method-ai")
                .height(46.0),
            View::caption("选择设备，复制提示词让 AI 生成协议"),
        ]
        .gap(8.0)
        .width(item_width);
        let json = col![
            View::button("JSON 导入", UiMessage::Activate(ID_METHOD_JSON))
                .key("method-json")
                .height(46.0),
            View::caption("已有协议，直接粘贴并试读"),
        ]
        .gap(8.0)
        .width(item_width);
        col![
            View::title("先选择一种导入方式"),
            row![ai, json].gap(GAP).stack_below(BREAKPOINT),
        ]
        .width(width)
        .gap(20.0)
        .padding_xy(0.0, 24.0)
    }

    fn candidate_view(&self, width: f32) -> View<UiMessage> {
        let mut rows = View::column().gap(8.0);
        if self.session.busy() {
            rows = rows.child(
                row![View::spinner().accessible_name("正在扫描"), View::text("正在查找设备…")]
                    .align_items(Align::Center)
                    .justify_content(Justify::Center)
                    .gap(10.0),
            );
        } else if self.candidates.is_empty() {
            rows = rows.child(View::empty_state("未找到设备", "连接设备后点击刷新"));
        }
        for (index, item) in self.candidates.iter().enumerate().take(24) {
            let prefix = if item.auto { "标准电量 · " } else { "" };
            let label = format!("{prefix}{}  {:04X}:{:04X}", item.name, item.vid, item.pid);
            let button = View::button(label, UiMessage::Activate(ID_CANDIDATE + index as u32))
                .key(format!("candidate-{index}"))
                .accessible_selected(index == self.pick)
                .height(36.0);
            rows = rows.child(if index == self.pick { button.primary() } else { button });
        }
        let actions = footer(&[
            ("上一步", ID_BACK, Role::Subtle),
            ("刷新", ID_SCAN, Role::Subtle),
            ("下一步", ID_NEXT, Role::Primary),
        ]);
        col![rows, actions].width(width).gap(GAP)
    }

    fn protocol_editor(&self, width: f32, min_height: f32, hint: &str) -> View<UiMessage> {
        col![self.protocol_input(width, min_height, hint).grow(1.0)]
            .grow(1.0)
            .gap(6.0)
            .children(self.protocol_notes.iter().map(|note| View::caption(*note)))
    }

    fn protocol_input(&self, width: f32, height: f32, hint: &str) -> View<UiMessage> {
        View::text_area(self.draft.json.clone(), hint.to_owned(), |text| UiMessage::Text(ID_PROTOCOL, text))
            .key("protocol-input")
            .accessible_name("协议内容")
            .accessible_description("粘贴或编辑读取协议，然后试读验证")
            .width(width)
            .height(height.max(80.0))
    }

    fn reference_input(&self, width: f32) -> View<UiMessage> {
        View::text_input(self.draft.reference.clone(), "参考电量 %（可选）", |v| UiMessage::Text(ID_REFERENCE, v))
            .key("reference-input")
            .accessible_name("参考电量")
            .accessible_description("设备当前电量，0 到 100 的整数，可留空")
            .width(width)
            .height(36.0)
    }

    fn identity_view(&self, width: f32) -> View<UiMessage> {
        let name = View::text_input(&self.draft.name, "设备名", |value| UiMessage::Text(ID_NAME, value))
            .key("name-input")
            .accessible_name("设备名称")
            .accessible_description("显示在设备卡片和托盘提示中的名称")
            .height(36.0);
        let name = if self.session.focus().is_some() {
            row![name.grow(1.0), self.reference_input(204.0)].gap(8.0)
        } else {
            name
        };
        let switch = |title: &str, hint: &str, value, id, key: &str| {
            View::switch_row(title, "", value, UiMessage::Activate(id))
                .key(key)
                .accessible_description(hint)
                .grow(1.0)
                .min_height(34.0)
        };
        let switches = row![
            switch("启用设备", "持续轮询这台设备的电量", self.draft.enabled, ID_FORM_ENABLED, "form-enabled"),
            switch("显示在托盘", "在通知区域显示设备图标", self.draft.show_in_tray, ID_FORM_TRAY, "form-tray"),
            switch("低电量通知", "低电量时发送系统通知", self.draft.notify, ID_FORM_NOTIFY, "form-notify"),
        ]
        .gap(20.0)
        .stack_below(468.0);
        col![name, self.icon_line(false, width), self.icon_line(true, width), switches]
            .width(width)
            .gap(14.0)
    }

    fn icon_line(&self, tray: bool, width: f32) -> View<UiMessage> {
        let (title, selected, path, base, pick, key) = if tray {
            (
                "托盘图标",
                self.draft.tray_icon.as_str(),
                self.draft.tray_icon_path.clone(),
                ID_ICON_TRAY,
                ID_PICK_TRAY,
                "tray-icon",
            )
        } else {
            ("界面图标", self.draft.icon.as_str(), self.draft.icon_path.clone(), ID_ICON, ID_PICK, "panel-icon")
        };
        let mut choices = View::row().gap(6.0).grow(1.0);
        for (offset, &(kind, label)) in ICON_KINDS.iter().enumerate() {
            let button = View::button(label, UiMessage::Activate(base + offset as u32))
                .key(format!("{key}-{kind}"))
                .accessible_name(format!("{title}：{label}"))
                .accessible_selected(selected == kind)
                .grow(1.0);
            choices = choices.child(if selected == kind { button.primary() } else { button });
        }
        let custom = selected == "custom";
        let choose = View::button("选图片", UiMessage::Activate(pick))
            .key(format!("{key}-pick"))
            .accessible_name(format!("为{title}选择图片"))
            .accessible_selected(custom)
            .min_width(76.0)
            .grow(1.0);
        choices = choices.child(if custom { choose.primary() } else { choose });
        let selected = selected.to_owned();
        let well = View::custom(32.0, 32.0, move |paint, rect, _| {
            draw_art(paint, rect, &selected, if custom { path.as_str() } else { "" }, 64);
        })
        .key(format!("{key}-preview"));
        let label = row![well, View::text(title)].gap(8.0).align_items(Align::Center).shrink(0.0);
        row![label, choices]
            .width(width)
            .gap(12.0)
            .align_items(Align::Center)
            .stack_below(468.0)
    }

    /// A failed trial replaces the first-pass prompt with its own feedback.
    fn protocol_actions(&self) -> Vec<(&'static str, u32, Role)> {
        let mut items = Vec::new();
        if self.correction.is_some() {
            items.push(("复制纠错提示词", ID_CORRECTION, Role::Subtle));
        } else if self.method == "ai" || self.draft.json.trim().is_empty() {
            items.push(("提示词", ID_PROMPT, Role::Subtle));
        }
        items.push(("试读", ID_TEST, Role::Subtle));
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigStore;
    use crate::platform::gui::studio::Effect;
    use ningora::testing::TestMeter;
    use ningora::ui::{AccessibilityRole, Size2, Ui};

    fn test_shell() -> std::io::Result<(tempfile::TempDir, Shell)> {
        let directory = crate::test_support::temp_dir()?;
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
    fn dragging_on_both_pages_saves_silently_and_keeps_the_draft() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (dir, mut shell) = test_shell()?;
        let store = ConfigStore::new(dir.path().to_owned());
        let devices = json!([
            {"key":"a","uid":1,"name":"A","request":{"extra":42}},
            {"key":"b","uid":2,"name":"B","enabled":false},
            {"key":"c","uid":3,"name":"C","low_percent":35}
        ]);
        store.update([("devices".into(), devices), ("notify_devices".into(), json!({"a":false}))])?;
        let original = store.load_strict()?;
        shell.show_page("devices");
        shell.sync_state(true);
        let viewport = Size2::new(640.0, 500.0);
        let origin = Rect::new(0.0, 0.0, viewport.width, viewport.height);
        let view = shell.devices_view(origin);
        shell.page_ui_mut().prepare_scrolled(&view, viewport, &TestMeter);
        assert_eq!(
            shell
                .page_ui()
                .accessibility()
                .iter()
                .filter(|n| n.role == AccessibilityRole::Button)
                .count(),
            3
        );
        let a = shell.page_ui().accessibility_node("device-a").ok_or("missing A")?.bounds;
        let c = shell.page_ui().accessibility_node("device-c").ok_or("missing C")?.bounds;
        assert!(c.y > a.bottom());
        for cancel in [true, false] {
            shell.pointer_down(a.x + 140.0, a.y + 100.0);
            shell.pointer_move(c.x + 140.0, c.y + 100.0);
            assert!(shell.page_ui().wants_frames());
            assert_eq!(store.load_strict()?, original);
            if cancel {
                shell.key(0x1B, false);
            }
            shell.pointer_up(c.x + 140.0, c.y + 100.0);
            assert_eq!(shell.session.page(), "devices");
            if cancel {
                assert_eq!(store.load_strict()?, original);
            }
        }
        assert!(shell.toast.is_empty());
        assert_eq!(shell.state.cards[2].device.key, "a");
        let mut restarted = Shell::new(Session::open("connect", Some("c".into()), store.clone()));
        restarted.draft.name = "unsaved".into();
        let draft = restarted.draft.clone();
        let view = restarted.connect_view(origin);
        let ui = restarted.page_ui_mut();
        ui.prepare_scrolled(&view, viewport, &TestMeter);
        let names: Vec<_> = ui
            .accessibility()
            .iter()
            .filter_map(|node| node.name.strip_prefix("选择设备："))
            .collect();
        assert_eq!(names, ["B", "C", "A"]);
        let from = ui.accessibility_node("device-choice-a").ok_or("missing A")?.bounds;
        let to = ui.accessibility_node("device-choice-b").ok_or("missing B")?.bounds;
        restarted.pointer_down(from.right() - 18.0, from.center().1);
        restarted.pointer_move(to.center().0, to.center().1);
        assert!(restarted.page_ui().wants_frames());
        assert_ne!(store.load_strict()?, original);
        restarted.pointer_up(to.center().0, to.center().1);
        assert_eq!(restarted.state.cards[0].device.key, "a");
        assert_eq!(restarted.session.focus(), Some("c"));
        assert_eq!(restarted.draft, draft);
        assert!(restarted.toast.is_empty());
        assert_eq!(store.load_strict()?, original);
        restarted.apply_message(UiMessage::SelectDevice("b".into()));
        assert_eq!(restarted.session.focus(), Some("b"));
        assert_eq!(restarted.draft.name, "B");
        Ok(())
    }

    #[test]
    fn reading_refresh_preserves_notification_edits_and_device_threshold() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let (dir, mut shell) = test_shell()?;
        shell.session.set_focus(Some("mouse".to_owned()));
        let store = ConfigStore::new(dir.path().to_owned());
        store.update([
            ("low_percent".into(), json!(20)),
            ("notify_devices".into(), json!({"mouse":false})),
            ("devices".into(), json!([{"key":"mouse","uid":1,"name":"Mouse","low_percent":37}])),
        ])?;
        shell.sync_state(true);
        assert!(!shell.draft.notify);
        assert_eq!(shell.draft.low_percent, 37);
        shell.activate(ID_FORM_NOTIFY);
        shell.draft.json = "edited".to_owned();
        crate::snapshot::publish(
            dir.path(),
            &crate::snapshot::Snapshot { sequence: 1, published_ms: 1000, readings: Vec::new() },
        )?;
        assert!(shell.sync_state(false));
        let draft = shell.draft.clone();
        assert!(draft.notify);
        assert_eq!(draft.json, "edited");
        assert_eq!(draft.low_percent, 37);
        Ok(())
    }

    #[test]
    fn rejected_and_changed_drafts_cannot_trigger_an_unrelated_save() -> std::io::Result<()> {
        let (_dir, mut shell) = test_shell()?;
        shell.call(Command::CheckUpdate);
        shell.activate(ID_SAVE);
        assert!(shell.save_draft.is_none());
        assert!(shell.session.busy());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !shell.poll_job() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(shell.dialog.is_none());
        shell.activate(ID_SAVE);
        assert!(!shell.session.busy() && shell.save_draft.is_none());
        shell.finish_save_test(false);
        assert!(shell.dialog.is_none());
        shell.save_draft = Some(shell.draft.clone());
        shell.draft.name = "Changed".to_owned();
        shell.finish_save_test(true);
        assert!(shell.save_draft.is_none() && shell.toast.contains("重新保存"));
        shell.save_draft = Some(shell.draft.clone());
        shell.finish_save_test(false);
        assert!(matches!(shell.dialog, Some(DialogKind::SaveUnread)));
        shell.activate(ID_SAVE_RETRY);
        assert!(shell.dialog.is_none() && !shell.session.busy() && shell.save_draft.is_none());
        Ok(())
    }

    #[test]
    fn corrupted_staged_package_is_discarded_before_replacement() -> std::io::Result<()> {
        let (dir, mut shell) = test_shell()?;
        let file = dir.path().join("test-update.exe");
        for bytes in [b"bad".as_slice(), b"truncated".as_slice()] {
            std::fs::write(&file, bytes)?;
            shell.replace_executable(&file.to_string_lossy(), &[0; 32], 3);
            assert!(!file.exists());
            assert!(shell.toast.contains("校验失败"));
        }
        Ok(())
    }

    #[test]
    fn offscreen_device_can_be_revealed_after_scale_and_modal_changes() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (dir, mut shell) = test_shell()?;
        let profiles: Vec<_> = (0..32)
            .map(|index| json!({"key":format!("demo-{index}"), "name":format!("Device {index}")}))
            .collect();
        ConfigStore::new(dir.path().to_owned()).update([("devices".into(), json!(profiles))])?;
        shell.sync_state(true);
        let viewport = Size2::new(900.0, 520.0);
        for dpi in [96, 120, 144, 192].into_iter().cycle().take(100) {
            shell.set_dpi(dpi);
            let content = shell.content_rect();
            shell.pointer = (content.x + 10.0, content.y + 10.0);
            let offset = shell.page_ui().scroll_offset();
            shell.open_dialog(DialogKind::SaveUnread);
            shell.wheel(120);
            assert_eq!(shell.page_ui().scroll_offset(), offset);
            assert!(shell.dialog_key(0x1B, false));
            assert!(shell.dialog.is_none() && shell.dialog_focus.is_none());
            let view = shell.connect_view(Rect::new(0.0, 0.0, 900.0, 520.0));
            let ui = shell.page_ui_mut();
            ui.wheel(120, 10_000.0);
            ui.prepare_scrolled(&view, viewport, &TestMeter);
            let last = ui.accessibility_node("device-choice-demo-31").ok_or("missing last device")?;
            assert!(!last.visible);
            assert!(ui.accessibility_action(last.id.raw(), ningora::ui::AccessibilityAction::Focus));
            ui.prepare_scrolled(&view, viewport, &TestMeter);
            assert!(ui
                .accessibility_node("device-choice-demo-31")
                .is_some_and(|node| node.visible));
            let bottom = ui.scroll_offset();
            for _ in 0..8 {
                shell.wheel(120);
            }
            let offset = shell.page_ui().scroll_offset();
            assert!(offset < bottom);
            shell.show_page("devices");
            assert_eq!(shell.page_ui().scroll_offset(), 0.0);
            shell.show_page("connect");
            assert_eq!(shell.page_ui().scroll_offset(), offset);
            for _ in 0..8 {
                shell.wheel(-120);
            }
            assert_eq!(shell.page_ui().scroll_offset(), bottom);
        }
        Ok(())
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
        assert!(!shell.session.busy() && matches!(shell.pending, Pending::None));
        shell.show_page("devices");
        assert!(!shell.page_owns(1100), "obsolete numeric card actions must be rejected");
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
            .is_some_and(|node| { node.role == AccessibilityRole::Group && node.name == "设备接入步骤" && node.visible }));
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
                && node.value.as_deref() == Some(shell.draft.name.as_str())
        }));
        assert!(ui.accessibility_node("protocol-input").is_some_and(|node| {
            node.role == AccessibilityRole::TextArea
                && node.name == "协议内容"
                && node.value.as_deref() == Some(shell.draft.json.as_str())
        }));
        assert!(ui.accessibility_node("form-enabled").is_some_and(|node| {
            node.role == AccessibilityRole::Switch && node.name == "启用设备" && node.checked == Some(shell.draft.enabled)
        }));
        assert!(ui.accessibility_node("form-tray").is_some_and(|node| {
            node.role == AccessibilityRole::Switch && node.name == "显示在托盘" && node.checked == Some(shell.draft.show_in_tray)
        }));
        assert!(ui.accessibility_node("form-notify").is_some_and(|node| {
            node.role == AccessibilityRole::Switch && node.name == "低电量通知" && node.checked == Some(shell.draft.notify)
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

    #[test]
    fn editor_offers_reuse_and_forgets_feedback_on_switch() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (dir, mut shell) = test_shell()?;
        let store = ConfigStore::new(dir.path().to_path_buf());
        let profiles = crate::profiles::sample_profiles();
        crate::profiles::save_profiles(&store, &profiles)?;
        shell.session.set_focus(Some(profiles[0].key.clone()));
        shell.sync_state(true);
        let mut target = profiles[0].clone();
        target.match_.pid += 1;
        let candidate = CandidateState {
            name: "Receiver".into(),
            vid: target.match_.vid,
            pid: target.match_.pid,
            seed_json: crate::profiles::protocol_document(&target)?.to_string(),
            ..Default::default()
        };
        let original = shell.draft.clone();
        shell.step = 1;
        shell.apply_result(Ok(Effect::Candidates(vec![candidate])));
        shell.activate(ID_NEXT);
        assert!(shell.draft.editing_alternate);
        shell.activate(ID_PREFER);
        assert!(shell.draft.prefer_alternate);
        shell.activate(ID_MODE);
        assert_eq!(shell.draft, original);
        shell.correction = Some("private feedback".into());
        let mut ui = Ui::<UiMessage>::new();
        let view = shell.connect_view(Rect::new(0., 0., 756., 532.));
        ui.prepare_scrolled(&view, Size2::new(756., 532.), &TestMeter);
        for label in ["复用协议", "复制纠错提示词", "试读", "保存"] {
            assert!(ui.accessibility().iter().any(|node| node.name == label && node.enabled), "{label}");
        }
        shell.apply_message(UiMessage::SelectDevice(profiles[1].key.clone()));
        assert!(shell.correction.is_none());
        Ok(())
    }

    #[test]
    fn correction_action_is_bound_to_the_failed_trial() -> std::io::Result<()> {
        let (_dir, mut shell) = test_shell()?;
        shell.step = 2;
        shell.method = "json".into();
        shell.draft.json = "{}".into();
        shell.trial_draft = Some(shell.draft.clone());
        shell.apply_result(Ok(Effect::Tested { line: "失败".into(), eligible: false, correction: Some("feedback".into()) }));
        assert!(shell.protocol_actions().iter().any(|item| item.1 == ID_CORRECTION));
        shell.apply_message(UiMessage::Text(ID_PROTOCOL, "edited".into()));
        assert!(shell.correction.is_none());
        shell.trial_draft = Some(shell.draft.clone());
        shell.apply_message(UiMessage::Text(ID_REFERENCE, "75".into()));
        shell.apply_result(Ok(Effect::Tested { line: "失败".into(), eligible: false, correction: Some("stale".into()) }));
        assert!(!shell.protocol_actions().iter().any(|item| item.1 == ID_CORRECTION));
        Ok(())
    }

    #[test]
    fn confirm_send_and_read_cannot_silently_save() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (dir, mut shell) = test_shell()?;
        let p = crate::profiles::sample_profiles().remove(0);
        shell.draft.name = p.name.clone();
        shell.draft.json = crate::profiles::protocol_document(&p)?.to_string();
        shell.prepare_test(shell.draft.clone(), true);
        assert!(matches!(shell.dialog, Some(DialogKind::SendQuery(true))));
        assert!(!shell.session.busy());
        assert!(shell.dialog_text(DialogKind::SendQuery(true)).1.contains("00 F7"));
        shell.activate(ID_SAVE_CANCEL);
        assert!(shell.save_draft.is_none());
        shell.save_draft = Some(shell.draft.clone());
        shell.apply_result(Ok(Effect::Tested { line: "试读 75%".into(), eligible: true, correction: None }));
        assert!(matches!(shell.dialog, Some(DialogKind::ConfirmRead)));
        assert!(shell.dialog_text(DialogKind::ConfirmRead).1.contains("75%"));
        assert_eq!(shell.dialog_focus, Some(ID_SAVE_CANCEL));
        shell.activate(ID_SAVE_CANCEL);
        assert!(!dir.path().join("config.json").exists());
        shell.save_draft = Some(shell.draft.clone());
        shell.apply_result(Ok(Effect::Tested { line: "试读 2%，参考 75%。".into(), eligible: false, correction: None }));
        assert!(matches!(shell.dialog, Some(DialogKind::SaveUnread)));
        shell.activate(ID_SAVE_FORCE);
        let store = ConfigStore::new(dir.path().to_path_buf());
        let profiles = crate::profiles::load_profiles(&store);
        assert_eq!(profiles.len(), 1);
        assert!(!profiles[0].enabled);
        Ok(())
    }
}
