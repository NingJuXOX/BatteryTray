//! Declarative "设置" (settings) page.
//!
//! The view tree is rebuilt from Shell's model every frame. Layout, hover,
//! press, focus, text cursors, animation and page scrolling belong to Ui;
//! business changes still go through Shell::activate / Shell::call.
use super::*;
use ningora::ui::{Align, TextFilter, View};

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
    pub(super) fn settings_view(&self) -> View<UiMessage> {
        let modes = [
            ("跟随系统", ID_THEME, self.theme.mode == ThemeMode::System),
            ("深色", ID_THEME + 2, self.theme.mode == ThemeMode::Dark),
            ("浅色", ID_THEME + 1, self.theme.mode == ThemeMode::Light),
        ];
        let mut mode_row = View::row()
            .width_percent(100.)
            .gap(10.0)
            .align_items(Align::Center)
            .child(label("外观", "跟随系统或指定明暗模式"));
        for (text, id, selected) in modes {
            mode_row = mode_row.child(choice(text, id, selected, 116.0));
        }
        let mut accent_row = View::row()
            .width_percent(100.)
            .gap(8.0)
            .align_items(Align::Center)
            .child(label("主题色", "选取颜色，或粘贴 #RRGGBB 色号"));
        for (index, &(color, name)) in ACCENTS.iter().enumerate() {
            let selected = self.theme.accent == color;
            let id = ID_ACCENT + index as u32;
            accent_row = accent_row.child(
                View::custom(36., 38., move |paint, rect, visual| widgets::color_choice(paint, rect, visual, color, selected))
                    .key(format!("choice-{id}"))
                    .accessible_selected(selected)
                    .accessible_name(format!("主题色：{name}"))
                    .on_click(UiMessage::Activate(id)),
            );
        }
        accent_row = accent_row.child(
            View::text_input(self.accent_text.clone(), "1B6B4A", |value| UiMessage::Text(ID_ACCENT_HEX, value))
                .key("accent-hex")
                .accessible_name("自定义主题色")
                .accessible_description("输入六位色号，也可直接粘贴 #1B6B4A 或 #ABC")
                .text_filter(TextFilter::HexColor)
                .width(96.0)
                .height(38.0),
        );
        let color = preview_color(&self.accent_text).unwrap_or(self.theme.accent);
        accent_row = accent_row.child(
            View::custom(86., 38., move |paint, rect, visual| widgets::color_picker_button(paint, rect, visual, color, "选色"))
                .key("accent-preview")
                .accessible_name(format!("选取主题色，当前 #{}", hex_color(color)))
                .on_click(UiMessage::Activate(ID_PICK_ACCENT)),
        );

        let mut gauge_row = View::row()
            .width_percent(100.)
            .gap(10.)
            .align_items(Align::Center)
            .child(label("电量样式", "选择设备卡片上的电量显示效果"));
        for (style, key, title) in devices::STYLES {
            let selected = self.gauges.style == style;
            let motion = if selected && self.gauges.enabled() {
                self.gauges.preview
            } else {
                GaugeMotion::still(Some(76))
            };
            gauge_row = gauge_row.child(
                View::custom(116., 50., move |paint, rect, visual| {
                    widgets::gauge_choice(paint, rect, visual, style, title, selected, motion);
                })
                .key(format!("gauge-{key}"))
                .accessible_selected(selected)
                .accessible_name(format!("电量样式：{title}"))
                .on_click(UiMessage::Gauge(style)),
            );
        }
        let mut tray_row = View::row()
            .width_percent(100.)
            .gap(10.)
            .align_items(Align::Center)
            .child(label("托盘电量", "保留设备图标，选择电量的显示方式"));
        for (style, key, title) in [
            (TrayStyle::Device, "tray-device", "底部条"),
            (TrayStyle::Ring, "tray-ring", "电量环"),
            (TrayStyle::Side, "tray-side", "侧边条"),
        ] {
            let selected = self.tray_style == style;
            tray_row = tray_row.child(
                View::custom(116., 50., move |paint, rect, visual| {
                    let (dest, _) = widgets::preview_choice(paint, rect, visual, title, selected);
                    let light = !paint.palette.dark;
                    let id = image_key(key, u32::from(light));
                    if !paint::image(paint.target, id, &[], 0, 0, dest, 1.) {
                        let image = crate::icon::tray_icon_rgba(style, "mouse", "", Some(73), 44, false, light);
                        paint::image(paint.target, id, image.as_raw(), image.width(), image.height(), dest, 1.);
                    }
                })
                .key(key)
                .accessible_name(format!("托盘电量：{title}"))
                .accessible_selected(selected)
                .on_click(UiMessage::Tray(style)),
            );
        }
        let motion_hint = if self.gauges.high_contrast {
            "高对比度模式下暂停动画"
        } else {
            "设备卡片在悬停、电量变化时播放"
        };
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
        if !self.update.tag.is_empty() {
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
            .child(View::text(format!("关于 {}", env!("CARGO_PKG_VERSION"))));
        if !self.update.hint.is_empty() {
            about = about.child(View::caption(self.update.hint.clone()));
        }
        about = about.child(actions);

        View::column()
            .width_percent(100.0)
            .padding_xy(28.0, 22.0)
            .gap(14.0)
            .child(mode_row)
            .child(accent_row)
            .child(gauge_row)
            .child(toggle_row("电量动效", motion_hint, self.gauges.animate, ID_GAUGE_MOTION))
            .child(tray_row)
            .child(View::divider().width_percent(100.0))
            .child(number_row(
                "刷新间隔",
                "每次读取电量的间隔，30 到 1800 秒",
                &self.interval_text,
                "60",
                ID_INTERVAL,
                ID_INTERVAL_APPLY,
            ))
            .child(number_row(
                "全局低电量",
                "新设备的默认阈值（%），已有设备按各自的阈值提醒",
                &self.low_text,
                "20",
                ID_LOW,
                ID_LOW_APPLY,
            ))
            .child(toggle_row(
                "开机自启",
                autostart_hint(self.state.autostart),
                self.state.autostart == AutostartState::Enabled,
                ID_AUTOSTART,
            ))
            .child(toggle_row("通知", "在低电量、设备接入或断开时提醒", self.state.notify, ID_NOTIFY))
            .child(View::divider().width_percent(100.0))
            .child(about)
    }

    pub(super) fn pick_accent(&mut self) {
        use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
        let mut colors = self.custom_colors.map(COLORREF);
        let [r, g, b] = self.theme.accent;
        let mut dialog = CHOOSECOLORW {
            lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
            hwndOwner: HWND(self.hwnd as *mut _),
            rgbResult: COLORREF(u32::from_le_bytes([r, g, b, 0])),
            lpCustColors: colors.as_mut_ptr(),
            Flags: CC_FULLOPEN | CC_RGBINIT,
            ..Default::default()
        };
        // SAFETY: the panel owns the dialog. The 16 COLORREFs live through
        // the synchronous call, outside the window procedure's scene borrow.
        if unsafe { ChooseColorW(&mut dialog) }.as_bool() {
            self.custom_colors = colors.map(|color| color.0);
            let [r, g, b, _] = dialog.rgbResult.0.to_le_bytes();
            self.choose_accent([r, g, b]);
        }
    }

    pub(super) fn choose_accent(&mut self, color: [u8; 3]) {
        self.accent_text = hex_color(color);
        self.theme.accent = color;
        self.theme.sync(&mut self.anim);
        self.save_theme();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigStore;
    use ningora::ui::{AccessibilityRole, Size2, TextMeasure, TextRequest, Ui};

    fn test_shell() -> std::io::Result<(tempfile::TempDir, Shell)> {
        let directory = tempfile::tempdir()?;
        let store = ConfigStore::new(directory.path().to_path_buf());
        let session = Session::open("settings", None, store);
        Ok((directory, Shell::new(session)))
    }

    #[test]
    fn gauge_preferences_are_local_and_preserve_older_theme_files() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ConfigStore::new(dir.path().to_path_buf());
        store.update([("interval".into(), json!(90)), ("notify".into(), json!(false))])?;
        let original = std::fs::read(store.path())?;
        let file = dir.path().join("ui-cache.json");
        std::fs::write(&file, br#"{"theme":"dark","accent":[9,30,80]}"#)?;
        let mut shell = Shell::new(Session::open("settings", None, store.clone()));
        assert_eq!(shell.gauges.style, GaugeStyle::Orbit);
        assert!(shell.gauges.animate);
        shell.apply_message(UiMessage::Gauge(GaugeStyle::Pulse));
        shell.activate(ID_GAUGE_MOTION);
        let mut reopened = Shell::new(Session::open("devices", None, store.clone()));
        assert_eq!(reopened.theme.mode, ThemeMode::Dark);
        assert_eq!(reopened.theme.accent, [9, 30, 80]);
        assert_eq!(reopened.gauges.style, GaugeStyle::Pulse);
        assert!(!reopened.gauges.animate);
        reopened.apply_message(UiMessage::Gauge(GaugeStyle::Tide));
        assert_eq!(reopened.gauges.style, GaugeStyle::Pulse);
        assert_eq!(original, std::fs::read(store.path())?);
        std::fs::write(&file, br#"{"gauge":"future","gauge_motion":123}"#)?;
        let (_, _, style, animate) = load_theme(&read_appearance(&file));
        assert_eq!(style, GaugeStyle::Orbit);
        assert!(animate);
        Ok(())
    }

    #[test]
    fn settings_checks_for_updates_only_on_request() -> std::io::Result<()> {
        let (_dir, mut shell) = test_shell()?;
        assert!(!shell.session.busy());
        shell.update.hint = "上次检查结果".into();
        for from in [NAV_DEVICES, NAV_CONNECT] {
            shell.activate(from);
            shell.activate(NAV_SETTINGS);
            assert_eq!(shell.session.page(), "settings");
            assert!(!shell.session.busy() && shell.toast.is_empty());
            assert_eq!(shell.update.hint, "上次检查结果");
        }
        shell.activate(ID_UPDATE);
        assert!(shell.session.busy());
        Ok(())
    }

    #[test]
    fn edited_number_fields_persist_through_existing_shell_actions() -> std::io::Result<()> {
        let (directory, mut shell) = test_shell()?;
        shell.apply_message(UiMessage::Text(ID_INTERVAL, "90".to_owned()));
        shell.activate(ID_INTERVAL_APPLY);
        shell.apply_message(UiMessage::Text(ID_LOW, "15".to_owned()));
        shell.activate(ID_LOW_APPLY);
        assert_eq!(shell.state.interval, 90);
        assert_eq!(shell.interval_text, "90");
        assert_eq!(shell.state.low, 15);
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
            node.role == AccessibilityRole::Button && node.name.starts_with("选取主题色，当前 #")
        }));
        assert!(ui.accessibility_node(&format!("choice-{}", ID_THEME)).is_some_and(|node| {
            node.role == AccessibilityRole::Button && node.selected == Some(true) && node.name == "跟随系统"
        }));
        for (style, key, label) in devices::STYLES {
            assert!(ui.accessibility_node(&format!("gauge-{key}")).is_some_and(|node| {
                node.role == AccessibilityRole::Button
                    && node.name.contains(label)
                    && node.selected == Some(style == GaugeStyle::Orbit)
            }));
        }
        assert!(ui
            .accessibility_node(&format!("toggle-{ID_GAUGE_MOTION}"))
            .is_some_and(|node| { node.role == AccessibilityRole::Switch && node.checked == Some(true) }));
        for key in ["tray-device", "tray-ring", "tray-side"] {
            assert!(ui
                .accessibility_node(key)
                .is_some_and(|node| node.role == AccessibilityRole::Button && node.selected == Some(key == "tray-device")));
        }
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
    fn picker_and_tray_preferences_persist_independently_of_card_motion() -> std::io::Result<()> {
        let (directory, mut shell) = test_shell()?;
        shell.activate(ID_PICK_ACCENT);
        assert!(matches!(shell.pending, Pending::PickAccent));
        shell.custom_colors[15] = 0xEFAB12;
        shell.choose_accent([0x12, 0xAB, 0xEF]);
        shell.activate(ID_GAUGE_MOTION);
        assert_eq!(tray_style(directory.path()), TrayStyle::Device);
        assert_eq!(cached_tray_style(&json!({"tray_style":"future"})), TrayStyle::Device);
        assert_eq!(cached_tray_style(&json!({"tray_style":"battery"})), TrayStyle::Side);
        assert_eq!(cached_tray_style(&json!({"tray_style":"number"})), TrayStyle::Device);
        shell.apply_message(UiMessage::Tray(TrayStyle::Ring));
        assert_eq!(tray_style(directory.path()), TrayStyle::Ring);
        let reopened = Shell::new(Session::open("settings", None, ConfigStore::new(directory.path().to_owned())));
        assert!(!reopened.gauges.animate);
        assert_eq!(reopened.tray_style, TrayStyle::Ring);
        assert_eq!(reopened.custom_colors[15], 0xEFAB12);
        assert_eq!(reopened.accent_text, "12ABEF");
        assert_eq!(reopened.theme.accent, [0x12, 0xAB, 0xEF]);
        Ok(())
    }

    #[test]
    fn accent_text_validates_length_and_appearance_actions_persist() -> std::io::Result<()> {
        let (directory, mut shell) = test_shell()?;
        shell.apply_message(UiMessage::Text(ID_ACCENT_HEX, "12abef".to_owned()));
        assert_eq!(shell.theme.accent, [0x12, 0xab, 0xef]);
        shell.apply_message(UiMessage::Text(ID_ACCENT_HEX, "1234567".to_owned()));
        assert_eq!(shell.accent_text, "12ABEF");
        assert_eq!(shell.theme.accent, [0x12, 0xab, 0xef]);
        shell.activate(ID_THEME + 1);
        let (mode, accent, ..) = load_theme(&read_appearance(&directory.path().join("ui-cache.json")));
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
            .page_ui_mut()
            .prepare_scrolled(&view, Size2::new(640.0, 260.0), &TestMeter);
        let stale = shell
            .page_ui_mut()
            .accessibility()
            .iter()
            .find(|node| node.role == AccessibilityRole::Button && node.enabled)
            .map(|node| node.id.raw());
        let stale = stale.ok_or_else(|| std::io::Error::other("missing background button"))?;
        shell.last_rect = Rect::new(0.0, 0.0, 1000.0, 700.0);
        shell.open_dialog(DialogKind::Update);
        shell.update.tag = "v9.0.0".to_owned();

        shell.update.body = "重要更新\n详情".to_owned();
        shell.refresh_accessibility();
        let nodes = shell.accessibility();
        assert_eq!(nodes.len(), 3, "only the modal container and its two actions are exposed");
        assert!(nodes
            .iter()
            .all(|node| node.role != AccessibilityRole::Tab && node.role != AccessibilityRole::TextInput));
        let root = &nodes[0];
        assert_eq!(root.role, AccessibilityRole::Dialog);
        assert_eq!(root.name, "发现新版本");
        assert!(root.description.as_deref().is_some_and(|text| text.contains("v9.0.0")
            && text.contains(env!("CARGO_PKG_VERSION"))
            && text.contains("重要更新")));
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
        assert!(!shell.page_press);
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
        for kind in [DialogKind::Update, DialogKind::SaveUnread, DialogKind::Delete] {
            shell.open_dialog(kind);
            assert!(!shell.page_owns(NAV_CONNECT));
            assert!(!shell.page_owns(ID_ADD));
            assert!(!shell.page_owns(1000));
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
    fn delete_modal_defaults_to_cancel_and_keeps_the_original_target() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ConfigStore::new(dir.path().to_path_buf());
        let mut devices = crate::profiles::sample_profiles();
        devices.truncate(2);
        for (profile, (key, name)) in devices.iter_mut().zip([("a", "设备 A"), ("b", "设备 B")]) {
            profile.key = key.into();
            profile.name = name.into();
        }
        crate::profiles::save_profiles(&store, &devices)?;
        let mut shell = Shell::new(Session::open("connect", Some("a".into()), store.clone()));
        let original = store.load_strict()?;
        shell.activate(ID_DELETE);
        assert!(shell.dialog == Some(DialogKind::Delete));
        assert_eq!(shell.dialog_focus, Some(ID_DELETE_CANCEL));
        shell.refresh_accessibility();
        let nodes = shell.accessibility();
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].key.as_deref(), Some("dialog-delete"));
        assert!(nodes[0].description.as_deref().unwrap_or("").contains("设备 A"));
        assert!(shell.key(0x0D, false));
        assert!(shell.dialog.is_none());
        assert!(shell.delete_key.is_none());
        assert_eq!(store.load_strict()?, original);
        shell.activate(ID_DELETE_CONFIRM);
        assert_eq!(store.load_strict()?, original, "stale confirm cannot delete");
        shell.activate(ID_DELETE);
        shell.session.set_focus(Some("b".into()));
        shell.activate(ID_DELETE_CONFIRM);
        let profiles = crate::profiles::load_profiles(&store);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].key, "b", "confirm must use the target captured when opened");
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
