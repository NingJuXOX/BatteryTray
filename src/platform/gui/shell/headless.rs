//! Run the product's page builders and message handler with a simulated client area.
use super::*;
use crate::config::ConfigStore;
use ningora::testing::{Key, TestApp};

type Panel = TestApp<Shell, UiMessage>;
type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn panel(shell: Shell) -> Panel {
    ningora::App::new("BatteryTray", shell)
        .view_with_size(|state, size| state.page_view(Rect::new(0., 0., size.width, size.height)))
        .update(Shell::apply_message)
        .test()
}

fn check_sizes(app: &mut Panel) {
    for (width, height) in [(640, 440), (740, 492), (996, 652), (1460, 800)] {
        app.resize_pixels(width * 3 / 2, height * 3 / 2, 144);
        let report = app.snapshot();
        assert!(report.issues.is_empty(), "{report}");
    }
}

#[test]
fn settings_reflow_and_apply_without_a_window() -> TestResult {
    let dir = crate::test_support::temp_dir()?;
    let store = ConfigStore::new(dir.path().to_owned());
    let mut shell = Shell::new(Session::open("settings", None, store));
    shell.update.tag = "v2".into();
    shell.update.hint = "检测到新版本，可前往项目主页查看更新说明".into();
    let mut app = panel(shell);
    check_sizes(&mut app);
    app.resize(740, 492);
    app.focus("input-220")?;
    assert!(app.press(Key::SelectAll));
    app.type_text("input-220", "90")?;
    app.click("apply-220")?;
    assert_eq!(app.state().state.interval, 90);
    let notify = app.state().state.notify;
    let row = app.node("toggle-225")?.bounds;
    app.click_at(row.x + 16., row.center().1);
    assert_eq!(app.state().state.notify, !notify);
    app.focus("check-update")?;
    assert!(app.node("check-update")?.visible && app.scroll_offset() > 0.);
    assert!(!app.state().session.busy());
    Ok(())
}

#[test]
fn new_device_wizard_keeps_inputs_when_resized() -> TestResult {
    let dir = crate::test_support::temp_dir()?;
    let store = ConfigStore::new(dir.path().to_owned());
    let mut app = panel(Shell::new(Session::open("devices", None, store)));
    check_sizes(&mut app);
    app.click("devices-empty-add")?;
    check_sizes(&mut app);
    let ai = app.node("method-ai")?.bounds;
    assert!(app.node("method-json")?.bounds.x >= ai.right());
    app.resize(640, 440);
    assert!(app.node("method-json")?.bounds.y >= app.node("method-ai")?.bounds.bottom());
    app.click("method-json")?;
    app.type_text("reference-input", "75")?;
    app.type_text("protocol-input", r#"{"name":"键盘"}"#)?;
    check_sizes(&mut app);
    app.click(&format!("action-{ID_NEXT}"))?;
    check_sizes(&mut app);
    assert_eq!(app.state().draft.name, "键盘");
    app.resize(640, 440);
    app.click("panel-icon-keyboard")?;
    app.click("tray-icon-pick")?;
    assert!(matches!(app.state().pending, Pending::PickIcon { tray: true }));
    assert_eq!(app.state().draft.icon, "keyboard");
    app.click("form-notify")?;
    app.click(&format!("action-{ID_BACK}"))?;
    assert_eq!(app.state().draft.reference, "75");
    assert!(app.state().draft.json.contains("键盘"));
    Ok(())
}

#[test]
fn candidate_list_and_editor_fit_with_feedback() -> TestResult {
    let dir = crate::test_support::temp_dir()?;
    let store = ConfigStore::new(dir.path().to_owned());
    let profiles = crate::profiles::sample_profiles();
    crate::profiles::save_profiles(&store, &profiles)?;
    let mut shell = Shell::new(Session::open("connect", Some(profiles[0].key.clone()), store));
    shell.correction = Some("feedback".into());
    shell.protocol_notes = vec!["检查连接模式和设备型号", "保存前请先确认设备返回的电量和参考值一致"];
    shell.draft.alternate_json = "{}".into();
    let mut app = panel(shell);
    check_sizes(&mut app);
    app.resize(740, 492);
    let save = app.node(&format!("action-{ID_SAVE}"))?.bounds;
    assert!(save.bottom() <= app.snapshot().viewport.height);
    assert!(app.node(&format!("action-{ID_DELETE}"))?.bounds.right() < save.x);
    let area = app.node("protocol-input")?.bounds;
    app.resize(996, 652);
    assert!(app.node("protocol-input")?.bounds.h > area.h);
    let mut shell = Shell::new(Session::open("connect", None, ConfigStore::new(dir.path().to_owned())));
    shell.step = 1;
    shell.candidates = (0..24)
        .map(|i| CandidateState { name: format!("无线键盘和鼠标接收器 {i}"), ..Default::default() })
        .collect();
    let mut app = panel(shell);
    check_sizes(&mut app);
    app.click("candidate-23")?;
    assert_eq!(app.state().pick, 23);
    Ok(())
}

#[test]
fn device_grid_balances_rows_and_opens_the_selected_device() -> TestResult {
    let dir = crate::test_support::temp_dir()?;
    let store = ConfigStore::new(dir.path().to_owned());
    let devices: Vec<_> = (0..5)
        .map(|i| json!({"key":format!("demo-{i}"), "name":format!("无线设备 {i}")}))
        .collect();
    store.update([("devices".to_owned(), json!(devices))])?;
    let mut app = panel(Shell::new(Session::open("devices", None, store)));
    check_sizes(&mut app);
    let first = app.node("device-demo-0")?.bounds;
    let fourth = app.node("device-demo-3")?.bounds;
    assert_eq!(app.node("device-demo-2")?.bounds.y, first.y);
    assert!(fourth.y > first.bottom());
    assert_eq!(fourth.y, app.node("device-demo-4")?.bounds.y);
    app.resize(640, 440);
    app.click("device-demo-4")?;
    assert_eq!(app.state().session.focus(), Some("demo-4"));
    assert_eq!(app.state().draft.name, "无线设备 4");
    Ok(())
}

#[test]
fn hidden_spinner_does_not_keep_requesting_frames() -> TestResult {
    let dir = crate::test_support::temp_dir()?;
    let mut shell = Shell::new(Session::open("connect", None, ConfigStore::new(dir.path().to_owned())));
    shell.page_ui_mut().prepare_scrolled(
        &ningora::ui::View::spinner(),
        ningora::ui::Size2::new(740., 492.),
        &ningora::testing::TestMeter,
    );
    assert!(shell.controls_moving());
    shell.show_page("devices");
    assert!(!shell.controls_moving());
    Ok(())
}
