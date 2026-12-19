//! Declarative "设置" (settings) page.
//!
//! The view tree is rebuilt from Shell's model every frame. Layout, hover,
//! press, focus, text cursors, animation and page scrolling belong to Ui;
//! business changes still go through Shell::activate / Shell::call.
use super::*;
use ningora::ui::{Align, Size2, TextFilter, View};

/// One message from the settings view. String changes carry the complete new
/// field value; Shell remains the single source of truth.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum UiMessage {
    Activate(u32),
    Text(u32, String),
}

fn label<M>(title: &str, hint: &str) -> View<M> {
    View::column()
        .gap(2.0)
        .min_height(48.0)
        .grow(1.0)
        .basis(0.0)
        .child(View::text(title.to_owned()))
        .child(View::caption(hint.to_owned()))
}

fn choice(label_text: &str, id: u32, selected: bool, width: f32) -> View<UiMessage> {
    let button = View::button(label_text, UiMessage::Activate(id))
        .key(format!("choice-{id}"))
        .accessible_selected(selected)
        .width(width)
        .height(38.0);
    if selected {
        button.primary()
    } else {
        button
    }
}

fn number_row(title: &str, hint: &str, text: &str, placeholder: &str, id: u32, apply: u32) -> View<UiMessage> {
    View::row()
        .width_percent(100.0)
        .align_items(Align::Center)
        .gap(8.0)
        .min_height(48.0)
        .child(label(title, hint))
        .child(
            View::text_input(text.to_owned(), placeholder, move |value| UiMessage::Text(id, value))
                .key(format!("input-{id}"))
                .accessible_name(title.to_owned())
                .accessible_description(hint.to_owned())
                .text_filter(TextFilter::Digits)
                .width(96.0)
                .height(34.0),
        )
        .child(
            View::primary_button("应用", UiMessage::Activate(apply))
                .key(format!("apply-{id}"))
                .accessible_name(format!("应用{title}"))
                .width(72.0)
                .height(34.0),
        )
}

fn toggle_row(title: &str, hint: &str, value: bool, id: u32) -> View<UiMessage> {
    View::row()
        .width_percent(100.0)
        .align_items(Align::Center)
        .gap(12.0)
        .min_height(48.0)
        .child(label(title, hint))
        .child(
            View::toggle(value, UiMessage::Activate(id))
                .key(format!("toggle-{id}"))
                .accessible_name(title.to_owned())
                .accessible_description(hint.to_owned())
                .width(56.0)
                .height(30.0),
        )
}

impl Shell {
    fn settings_view(&self) -> View<UiMessage> {
        let modes = [
            ("跟随系统", ID_THEME, self.theme.mode == ThemeMode::System),
            ("深色", ID_THEME + 2, self.theme.mode == ThemeMode::Dark),
            ("浅色", ID_THEME + 1, self.theme.mode == ThemeMode::Light),
        ];
        let mut mode_row = View::row().gap(10.0).align_items(Align::Center);
        for (text, id, selected) in modes {
            mode_row = mode_row.child(choice(text, id, selected, 116.0));
        }
        let mut accent_row = View::row().gap(10.0).align_items(Align::Center);
        for (index, accent) in ACCENTS.iter().take(3).enumerate() {
            accent_row = accent_row.child(
                choice(accent.1, ID_ACCENT + index as u32, self.theme.accent == accent.0, 90.0)
                    .accessible_name(format!("主题色：{}", accent.1)),
            );
        }
        accent_row = accent_row.child(
            View::text_input(self.accent_text.clone(), "1B6B4A", |value| UiMessage::Text(ID_ACCENT_HEX, value))
                .key("accent-hex")
                .accessible_name("自定义主题色")
                .accessible_description("六位十六进制颜色，例如 1B6B4A")
                .text_filter(TextFilter::HexColor)
                .width(110.0)
                .height(38.0),
        );
        if let Some(color) = preview_color(&self.accent_text) {
            accent_row = accent_row.child(
                View::swatch(color)
                    .key("accent-preview")
                    .accessible_name("主题色预览")
                    .width(28.0)
                    .height(28.0),
            );
        }

        let mut actions = View::row()
            .gap(12.0)
            .align_items(Align::Center)
            .child(
                View::button("打开项目主页", UiMessage::Activate(ID_OPEN_PROJECT))
                    .key("open-project")
                    .width(140.0)
                    .height(36.0),
            )
            .child(
                View::button("打开日志", UiMessage::Activate(ID_OPEN_LOG))
                    .key("open-log")
                    .width(116.0)
                    .height(36.0),
            )
            .child(
                View::button("检查更新", UiMessage::Activate(ID_UPDATE))
                    .key("check-update")
                    .width(116.0)
                    .height(36.0),
            );
        if self.update_new {
            actions = actions.child(
                View::primary_button("下载新版本", UiMessage::Activate(ID_OPEN_RELEASE))
                    .key("download-release")
                    .width(132.0)
                    .height(36.0),
            );
        }
        let mut about = View::column()
            .width_percent(100.0)
            .gap(8.0)
            .child(View::text(format!("关于 {}", self.version)));
        if !self.update_hint.is_empty() {
            about = about.child(View::caption(self.update_hint.clone()));
        }
        about = about.child(actions);

        View::column()
            .width_percent(100.0)
            .padding_xy(28.0, 22.0)
            .gap(14.0)
            .child(label("外观", "跟随系统，或固定深色、浅色。"))
            .child(mode_row)
            .child(label("主题色", "默认绿色。不写入设备配置。"))
            .child(accent_row)
            .child(number_row(
                "刷新间隔",
                "自己填秒数，30 到 1800 之间。托盘按它读设备。",
                &self.interval_text,
                "60",
                ID_INTERVAL,
                ID_INTERVAL_APPLY,
            ))
            .child(number_row(
                "全局低电量",
                "仍写入配置。托盘提醒用的是每台设备自己的阈值。",
                &self.low_text,
                "20",
                ID_LOW,
                ID_LOW_APPLY,
            ))
            .child(toggle_row("开机自启", &autostart_hint(&self.autostart), self.autostart == "enabled", ID_AUTOSTART))
            .child(toggle_row("通知", "低电量、设备接入与断开时弹系统通知。", self.notify, ID_NOTIFY))
            .child(View::divider().width_percent(100.0))
            .child(about)
    }

    /// Paint the card and its scrollable declarative viewport.
    pub(super) fn paint_settings(&mut self, paint: &mut P<'_>, origin: Rect) {
        let card = Rect::new(origin.x, origin.y, origin.w, origin.h.max(120.0));
        paint::fill(paint.target, card, 16.0, paint.palette.card, 1.0);
        let view = self.settings_view();
        let viewport = Size2::new(origin.w, origin.h.max(120.0));
        let target = paint.target;
        let fonts = paint.fonts;
        let palette = paint.palette;
        let _maximum = self
            .settings_ui
            .paint_scrolled_at(&view, target, fonts, palette, viewport, origin.x, origin.y);
    }

    /// Dispatch one round of Ui messages into the existing Shell actions.
    pub(super) fn apply_settings_messages(&mut self) {
        let events = self.settings_ui.take_events();
        for event in events {
            match event.message {
                UiMessage::Activate(id) => self.activate(id),
                UiMessage::Text(id, value) => self.settings_text_changed(id, value),
            }
        }
    }

    fn settings_text_changed(&mut self, id: u32, value: String) {
        match id {
            ID_INTERVAL => self.interval_text = value,
            ID_LOW => self.low_text = value,
            ID_ACCENT_HEX => {
                if value.chars().count() > 6 {
                    return;
                }
                self.accent_text = value;
                self.apply_accent_hex();
            }
            _ => {}
        }
    }

    /// Pointer/keyboard ownership for the runtime page. Rail navigation stays in Shell.
    pub(super) fn settings_active(&self) -> bool {
        self.session.page() == "settings" && self.dialog.is_none()
    }

    pub(super) fn settings_owns_pointer(&self, x: f32, y: f32) -> bool {
        self.settings_active()
            && Rect::new(
                RAIL_W + 16.0,
                HEADER,
                (self.last_rect.w - RAIL_W - 32.0).max(240.0),
                (self.last_rect.h - HEADER - 12.0).max(80.0),
            )
            .contains(x, y)
    }

    pub(super) fn apply_accent_hex(&mut self) {
        let text = self.accent_text.trim().trim_start_matches('#').to_ascii_uppercase();
        if text.len() != 6 || !text.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return;
        }
        let Ok(value) = u32::from_str_radix(&text, 16) else {
            return;
        };
        self.theme.accent = [(value >> 16) as u8, (value >> 8) as u8, value as u8];
        self.theme.sync(&mut self.anim);
        save_theme(&self.cache_path, &self.theme);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigStore;
    use ningora::ui::{AccessibilityRole, TextMeasure, TextRequest, Ui};

    fn test_shell() -> std::io::Result<(tempfile::TempDir, Shell)> {
        let directory = tempfile::tempdir()?;
        let store = ConfigStore::new(directory.path().to_path_buf());
        let session = Session::open("settings", None, store);
        Ok((directory, Shell::new(session)))
    }

    #[test]
    fn edited_number_fields_persist_through_existing_shell_actions() -> std::io::Result<()> {
        let (directory, mut shell) = test_shell()?;
        shell.settings_text_changed(ID_INTERVAL, "90".to_owned());
        shell.activate(ID_INTERVAL_APPLY);
        shell.settings_text_changed(ID_LOW, "15".to_owned());
        shell.activate(ID_LOW_APPLY);
        assert_eq!(shell.interval, 90);
        assert_eq!(shell.interval_text, "90");
        assert_eq!(shell.low, 15);
        assert_eq!(shell.low_text, "15");
        let config = ConfigStore::new(directory.path().to_path_buf()).load();
        assert_eq!(config.get("interval").and_then(Value::as_u64), Some(90));
        assert_eq!(config.get("low_percent").and_then(Value::as_u64), Some(15));
        Ok(())
    }

    struct TestMeter;

    impl TextMeasure for TestMeter {
        fn measure(&self, request: &TextRequest<'_>) -> Size2 {
            let width = request.text.chars().count() as f32 * 12.0;
            Size2::new(width.min(request.max_width.unwrap_or(width)), 20.0)
        }
    }

    #[test]
    fn settings_semantics_name_every_control_and_expose_state_without_repaint() -> std::io::Result<()> {
        let (_directory, shell) = test_shell()?;
        let view = shell.settings_view();
        let mut ui = Ui::new();
        ui.prepare_scrolled(&view, Size2::new(640.0, 260.0), &TestMeter);
        assert!(ui.scroll_max() > 0.0, "settings must exercise the clipped view");
        let input_key = format!("input-{}", ID_INTERVAL);
        assert!(ui.accessibility_node(&input_key).is_some_and(|node| {
            node.role == AccessibilityRole::TextInput
                && node.name == "刷新间隔"
                && node.description.as_deref().is_some_and(|text| text.contains("30 到 1800"))
                && node.value.as_deref() == Some(shell.interval_text.as_str())
        }));
        let toggle_key = format!("toggle-{}", ID_AUTOSTART);
        assert!(ui.accessibility_node(&toggle_key).is_some_and(|node| {
            node.role == AccessibilityRole::Switch && node.name == "开机自启" && node.checked.is_some()
        }));
        let apply_key = format!("apply-{}", ID_LOW);
        assert!(ui
            .accessibility_node(&apply_key)
            .is_some_and(|node| { node.role == AccessibilityRole::Button && node.name == "应用全局低电量" }));
        assert!(ui
            .accessibility_node("accent-hex")
            .is_some_and(|node| { node.role == AccessibilityRole::TextInput && node.name == "自定义主题色" }));
        assert!(ui.accessibility_node("accent-preview").is_some_and(|node| {
            node.role == AccessibilityRole::Swatch
                && node.name == "主题色预览"
                && node.value.as_deref().is_some_and(|text| text.starts_with('#'))
        }));
        assert!(ui.accessibility_node(&format!("choice-{}", ID_THEME)).is_some_and(|node| {
            node.role == AccessibilityRole::Button && node.selected == Some(true) && node.name == "跟随系统"
        }));
        let update = ui.accessibility_node("check-update");
        assert!(
            update.is_some_and(|node| { node.role == AccessibilityRole::Button && node.name == "检查更新" && !node.visible }),
            "a below-fold action stays in the semantic tree with its name and visibility"
        );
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
        Ok(())
    }

    #[test]
    fn accent_text_validates_length_and_appearance_actions_persist() -> std::io::Result<()> {
        let (directory, mut shell) = test_shell()?;
        shell.settings_text_changed(ID_ACCENT_HEX, "12abef".to_owned());
        assert_eq!(shell.theme.accent, [0x12, 0xab, 0xef]);
        shell.settings_text_changed(ID_ACCENT_HEX, "1234567".to_owned());
        assert_eq!(shell.accent_text, "12abef");
        assert_eq!(shell.theme.accent, [0x12, 0xab, 0xef]);
        shell.activate(ID_THEME + 1);
        let (mode, accent) = load_theme(&directory.path().join("ui-cache.json"));
        assert_eq!(mode, ThemeMode::Light);
        assert_eq!(accent, [0x12, 0xab, 0xef]);
        Ok(())
    }

    #[test]
    fn update_modal_hides_runtime_tree_and_routes_only_dialog_actions() -> std::io::Result<()> {
        use ningora::ui::AccessibilityAction;
        let (_directory, mut shell) = test_shell()?;
        let view = shell.settings_view();
        shell
            .settings_ui
            .prepare_scrolled(&view, Size2::new(640.0, 260.0), &TestMeter);
        let stale = shell
            .settings_ui
            .accessibility()
            .iter()
            .find(|node| node.role == AccessibilityRole::Button && node.enabled)
            .map(|node| node.id.raw());
        let stale = stale.ok_or_else(|| std::io::Error::other("missing background button"))?;
        shell.last_rect = Rect::new(0.0, 0.0, 1000.0, 700.0);
        shell.open_dialog(DialogKind::Update);
        shell.update_tag = "v9.0.0".to_owned();
        shell.version = "v1.0.0".to_owned();
        shell.update_body = "重要更新\n详情".to_owned();
        shell.refresh_accessibility();
        let nodes = shell.accessibility();
        assert_eq!(nodes.len(), 3, "only the modal container and its two actions are exposed");
        assert!(nodes
            .iter()
            .all(|node| node.role != AccessibilityRole::Tab && node.role != AccessibilityRole::TextInput));
        let root = &nodes[0];
        assert_eq!(root.role, AccessibilityRole::Dialog);
        assert_eq!(root.name, "发现新版本");
        assert!(root
            .description
            .as_deref()
            .is_some_and(|text| text.contains("v9.0.0") && text.contains("v1.0.0") && text.contains("重要更新")));
        assert_eq!(nodes[1].parent, Some(root.id));
        assert_eq!(nodes[1].name, "取消");
        assert!(nodes[1].focused);
        assert_eq!(nodes[2].name, "确定");
        assert!(!nodes[2].focused);
        let card = root.bounds;
        assert!((card.w - 420.0).abs() < 0.01 && (card.h - 220.0).abs() < 0.01);
        assert!((nodes[1].bounds.x - (card.right() - 220.0)).abs() < 0.01);
        assert!((nodes[2].bounds.x - (card.right() - 116.0)).abs() < 0.01);
        assert!((nodes[1].bounds.y - (card.bottom() - 56.0)).abs() < 0.01);
        assert!((nodes[1].bounds.w - 92.0).abs() < 0.01 && (nodes[1].bounds.h - 34.0).abs() < 0.01);
        assert!(!shell.accessibility_action(stale, &AccessibilityAction::Click));
        assert!(!shell.accessibility_action(A11Y_DIALOG_ROOT, &AccessibilityAction::Focus));
        assert!(shell.dialog.is_some());
        assert!(shell.accessibility_action(A11Y_DIALOG_CONFIRM, &AccessibilityAction::Focus));
        shell.refresh_accessibility();
        assert!(shell.accessibility()[2].focused);
        assert!(!shell.accessibility()[1].focused);
        assert!(shell.accessibility_action(A11Y_DIALOG_CANCEL, &AccessibilityAction::Click));
        assert!(shell.dialog.is_none());
        assert!(!shell.accessibility_action(A11Y_DIALOG_CANCEL, &AccessibilityAction::Focus));
        shell.refresh_accessibility();
        assert!(shell
            .accessibility()
            .iter()
            .all(|node| node.role != AccessibilityRole::Dialog));
        assert!(
            shell
                .accessibility()
                .iter()
                .filter(|node| node.role == AccessibilityRole::Tab)
                .count()
                == 3
        );
        assert!(shell
            .accessibility()
            .iter()
            .any(|node| node.role == AccessibilityRole::TextInput));
        Ok(())
    }

    #[test]
    fn unread_save_modal_has_three_real_actions_and_traps_keyboard_focus() -> std::io::Result<()> {
        use ningora::ui::AccessibilityAction;
        let (_directory, mut shell) = test_shell()?;
        shell.last_rect = Rect::new(0.0, 0.0, 1000.0, 700.0);
        shell.open_dialog(DialogKind::SaveUnread);
        shell.refresh_accessibility();
        let names: Vec<String> = shell.accessibility().iter().skip(1).map(|node| node.name.clone()).collect();
        assert_eq!(names, ["取消", "再次试读", "直接保存"]);
        let root = &shell.accessibility()[0];
        assert_eq!(root.role, AccessibilityRole::Dialog);
        assert_eq!(root.name, "未读取到电量");
        assert_eq!(root.description.as_deref(), Some("试读没读到电量。仍要保存这台设备的协议吗？"));
        let card = root.bounds;
        for (index, offset) in [324.0, 220.0, 116.0].into_iter().enumerate() {
            let button = &shell.accessibility()[index + 1];
            assert_eq!(button.role, AccessibilityRole::Button);
            assert_eq!(button.parent, Some(root.id));
            assert!((button.bounds.x - (card.right() - offset)).abs() < 0.01);
            assert!((button.bounds.y - (card.bottom() - 56.0)).abs() < 0.01);
        }
        assert_eq!(shell.dialog_focus, Some(ID_SAVE_CANCEL));
        assert!(shell.key(0x09, false));
        assert_eq!(shell.dialog_focus, Some(ID_SAVE_RETRY));
        shell.refresh_accessibility();
        assert!(shell.accessibility()[2].focused);
        assert!(shell.key(0x09, true));
        assert_eq!(shell.dialog_focus, Some(ID_SAVE_CANCEL));
        assert!(shell.insert_char('x'));
        assert_eq!(shell.interval_text, "60", "typing cannot edit the covered settings input");
        assert!(shell.key(b'A' as u16, false));
        assert!(shell.dialog.is_some());
        assert!(shell.key(0x0D, false));
        assert!(shell.dialog.is_none(), "Enter activates the initially focused safe action");
        shell.open_dialog(DialogKind::SaveUnread);
        assert!(shell.key(0x09, false));
        assert!(shell.key(0x09, false));
        assert_eq!(shell.dialog_focus, Some(ID_SAVE_FORCE));
        assert!(shell.key(0x09, false));
        assert_eq!(shell.dialog_focus, Some(ID_SAVE_CANCEL), "Tab wraps to cancel");
        assert!(shell.key(0x09, true));
        assert_eq!(shell.dialog_focus, Some(ID_SAVE_FORCE), "Shift+Tab wraps backward");
        assert!(shell.key(0x1B, false));
        assert!(shell.dialog.is_none());
        shell.open_dialog(DialogKind::SaveUnread);
        shell.refresh_accessibility();
        assert!(shell.accessibility_action(A11Y_DIALOG_EXTRA, &AccessibilityAction::Focus));
        shell.refresh_accessibility();
        assert!(shell.accessibility()[2].focused);
        assert!(shell.accessibility_action(A11Y_DIALOG_CANCEL, &AccessibilityAction::Click));
        assert!(shell.dialog.is_none());
        Ok(())
    }

    #[test]
    fn modal_hover_press_and_release_hit_only_visible_actions() -> std::io::Result<()> {
        use ningora::interact::{Hot, HotKind};
        let (_directory, mut shell) = test_shell()?;
        shell.last_rect = Rect::new(0.0, 0.0, 1000.0, 700.0);
        shell.open_dialog(DialogKind::Update);
        let card = Rect::new((1000.0 - 420.0) * 0.5, (700.0 - 220.0) * 0.5, 420.0, 220.0);
        let cancel = Rect::new(card.right() - 220.0, card.bottom() - 56.0, 92.0, 34.0);
        let confirm = Rect::new(card.right() - 116.0, card.bottom() - 56.0, 92.0, 34.0);
        let covered = Rect::new(300.0, 120.0, 400.0, 160.0);
        shell.hits = vec![
            Hot { id: ID_INTERVAL_APPLY, rect: covered, disabled: false, kind: HotKind::Click },
            Hot { id: ID_UPDATE_CANCEL, rect: cancel, disabled: false, kind: HotKind::Click },
            Hot { id: ID_UPDATE_OK, rect: confirm, disabled: false, kind: HotKind::Click },
        ];
        let middle = |rect: Rect| (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        let (mx, my) = middle(cancel);
        assert!(shell.pointer_move(mx, my));
        assert_eq!(shell.hover, ID_UPDATE_CANCEL);
        assert!(shell.pointer_down(mx, my));
        assert_eq!(shell.press, ID_UPDATE_CANCEL);
        assert_eq!(shell.dialog_focus, Some(ID_UPDATE_CANCEL));
        assert!(!shell.settings_press);
        assert!(shell.pointer_up(mx, my));
        assert!(shell.dialog.is_none(), "clicking cancel closes through the existing activation route");
        shell.open_dialog(DialogKind::Update);
        let (cx, cy) = middle(confirm);
        assert!(shell.pointer_move(cx, cy));
        assert_eq!(shell.hover, ID_UPDATE_OK);
        assert!(shell.pointer_down(cx, cy));
        assert!(shell.pointer_up(cx, cy));
        assert!(shell.dialog.is_none(), "confirm is hit-testable without a pointer bypass to the page");
        Ok(())
    }

    #[test]
    fn late_dialog_owns_actions_after_navigation_and_rejects_stale_ids() -> std::io::Result<()> {
        let (_directory, mut shell) = test_shell()?;
        shell.show_page("devices");
        for kind in [DialogKind::Update, DialogKind::SaveUnread] {
            shell.open_dialog(kind);
            assert!(!shell.page_owns(NAV_CONNECT));
            assert!(!shell.page_owns(ID_ADD));
            assert!(!shell.page_owns(ID_CARD));
            for &id in Shell::dialog_actions(kind) {
                assert!(shell.page_owns(id));
            }
            shell.activate(Shell::dialog_cancel_id(kind));
            assert!(shell.dialog.is_none());
            assert_eq!(shell.session.page(), "devices");
            for &id in Shell::dialog_actions(kind) {
                assert!(!shell.page_owns(id));
            }
        }
        Ok(())
    }

    #[test]
    fn settled_progress_toast_sleeps_until_idle_starts_its_fade() -> std::io::Result<()> {
        let (_directory, mut shell) = test_shell()?;
        shell.show_toast("正在读取…", Duration::from_secs(30));
        assert!(shell.wants_frames());
        shell.anim.snap(TrackId::new(TOAST_ID, CH_REVEAL), 1.0);
        assert!(!shell.wants_frames());
        assert!(!shell.frame(0.016));
        assert!(!shell.idle());
        shell.toast_until = Instant::now() - Duration::from_secs(1);
        assert!(shell.idle());
        assert!(shell.wants_frames());
        Ok(())
    }

    #[test]
    fn toast_is_status_only_while_visible_and_never_through_a_modal() -> std::io::Result<()> {
        use ningora::ui::AccessibilityAction;
        let (_directory, mut shell) = test_shell()?;
        let rect = Rect::new(0.0, 0.0, 1000.0, 700.0);
        shell.last_rect = rect;
        shell.show_toast("已应用刷新间隔", Duration::from_secs(30));
        shell.anim.tick(Instant::now() + Duration::from_secs(1), 0.016);
        assert!(shell.anim.get(TrackId::new(TOAST_ID, CH_REVEAL)) > 0.99);
        shell.refresh_accessibility();
        let toast = shell
            .accessibility()
            .iter()
            .find(|node| node.key.as_deref() == Some("status-toast"));
        let toast = toast.ok_or_else(|| std::io::Error::other("missing visible status"))?;
        assert_eq!(toast.id.raw(), A11Y_STATUS);
        assert_eq!(toast.role, AccessibilityRole::Status);
        assert_eq!(toast.name, "已应用刷新间隔");
        assert_eq!(toast.bounds, Rect::new(rect.w - 360.0, rect.h - 64.0, 320.0, 40.0));
        assert!(toast.enabled && toast.visible && !toast.focused && toast.parent.is_none());
        assert!(toast.value.is_none() && toast.selected.is_none() && toast.checked.is_none());
        assert!(!shell.accessibility_action(A11Y_STATUS, &AccessibilityAction::Click));
        assert!(!shell.accessibility_action(A11Y_STATUS, &AccessibilityAction::Focus));
        // The same toast object remains scheduled across a modal, but neither
        // its nodes nor its geometry may appear in the modal-only subtree.
        shell.open_dialog(DialogKind::Update);
        shell.refresh_accessibility();
        assert!(shell.dialog.is_some());
        assert!(shell
            .accessibility()
            .iter()
            .all(|node| node.key.as_deref() != Some("status-toast")));
        assert!(!shell.accessibility_action(A11Y_STATUS, &AccessibilityAction::Click));
        shell.close_dialog();
        shell.refresh_accessibility();
        assert!(shell.accessibility().iter().any(|node| node.id.raw() == A11Y_STATUS));
        // Expiry withdraws it. Retirement and the final animation tick use
        // controlled timestamps, so this test never sleeps for the toast.
        shell.toast_until = Instant::now() - Duration::from_secs(1);
        shell.retire_toast();
        assert!(!shell.toast.is_empty(), "still fading out above the visibility floor");
        shell.anim.tick(Instant::now() + Duration::from_secs(1), 0.016);
        assert!(shell.anim.get(TrackId::new(TOAST_ID, CH_REVEAL)) < 0.01);
        shell.retire_toast();
        assert!(shell.toast.is_empty());
        shell.refresh_accessibility();
        assert!(shell
            .accessibility()
            .iter()
            .all(|node| node.key.as_deref() != Some("status-toast")));
        Ok(())
    }
}
