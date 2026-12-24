//! User actions, message dispatch, wizard transitions, and command/result
//! wiring between the declarative pages and `Session`.

use super::{
    parse_u64, preview_color, DialogKind, Pending, Shell, UiMessage, ICON_KINDS, ID_ACCENT, ID_ACCENT_HEX, ID_ADD, ID_AUTOSTART,
    ID_BACK, ID_CANDIDATE, ID_CORRECTION, ID_DELETE, ID_DELETE_CANCEL, ID_DELETE_CONFIRM, ID_DELETE_PLATE, ID_FORM_ENABLED,
    ID_FORM_NOTIFY, ID_FORM_TRAY, ID_GAUGE_MOTION, ID_ICON, ID_ICON_TRAY, ID_INTERVAL, ID_INTERVAL_APPLY, ID_LOW, ID_LOW_APPLY,
    ID_METHOD_AI, ID_METHOD_JSON, ID_MODE, ID_NAME, ID_NEXT, ID_NOTIFY, ID_OPEN_LOG, ID_OPEN_PROJECT, ID_OPEN_RELEASE, ID_PICK,
    ID_PICK_ACCENT, ID_PICK_TRAY, ID_PREFER, ID_PROMPT, ID_PROTOCOL, ID_REFERENCE, ID_REFRESH, ID_REUSE, ID_SAVE, ID_SAVE_CANCEL,
    ID_SAVE_FORCE, ID_SAVE_RETRY, ID_SCAN, ID_TEST, ID_THEME, ID_UNLINK, ID_UPDATE, ID_UPDATE_CANCEL, ID_UPDATE_OK,
    ID_UPDATE_PLATE, NAV_CONNECT, NAV_DEVICES, NAV_SETTINGS,
};
use crate::platform::gui::studio::{Command, DeviceDraft, Effect, OpenTarget, Outcome, TestPlan};
use crate::platform::system::AutostartState;
use ningora::clipboard;
use ningora::frame::Scene;
use ningora::theme::{ThemeMode, ACCENTS};
use serde_json::Value;
use std::time::{Duration, Instant};

impl Shell {
    pub(super) fn load_form(&mut self) {
        self.scan_request = self.scan_request.wrapping_add(1);
        let selected = self
            .state
            .focus
            .as_deref()
            .and_then(|key| self.state.cards.iter().find(|c| c.device.key == key));
        self.draft = selected.map_or_else(|| DeviceDraft::blank(self.state.low), |c| c.device.clone());
        self.step = if selected.is_some() { 2 } else { 0 };
        self.protocol_changed();
        self.name_auto = false;
    }

    pub(super) fn protocol_changed(&mut self) {
        self.trial_draft = None;
        self.correction = None;
        self.protocol_notes = self.draft.warnings();
    }

    fn switch_connection(&mut self, reuse: bool) {
        if self.session.busy() {
            self.raise_toast("请等待当前读取结束。");
            return;
        }
        if self.draft.editing_alternate {
            self.draft.json = std::mem::take(&mut self.draft.seed_json);
            self.draft.editing_alternate = false;
            self.draft.prefer_alternate = false;
            self.draft.reference.clear();
        } else {
            if !self
                .state
                .cards
                .iter()
                .any(|c| c.device.key == self.draft.key && c.device.json == self.draft.json)
            {
                self.raise_toast("请先保存主协议的修改。");
                return;
            }
            let target = if reuse {
                let Some(candidate) = self.candidates.get(self.pick) else {
                    self.raise_toast("请先选择备用连接。");
                    return;
                };
                Some(candidate)
            } else {
                None
            };
            if let Err(e) = self.draft.begin_alternate(target) {
                self.raise_toast(&e);
                return;
            }
        }
        self.step = 2;
        self.protocol_changed();
    }

    // Keep the draft separate from one-shot window actions. Only a test
    // accepted by the single worker may arm a save.
    pub(super) fn prepare_test(&mut self, draft: DeviceDraft, save: bool) {
        if self.session.busy() {
            self.raise_toast("已有读取在进行，等它结束再试。");
            return;
        }
        match self.session.preview(&draft, save) {
            Err(e) => self.raise_toast(&e),
            Ok(TestPlan::Metadata) => self.call(Command::Save(draft)),
            Ok(TestPlan::Read) => self.start_test(draft, save, false),
            Ok(TestPlan::Confirm(text)) => {
                self.review_text = text;
                self.save_draft = Some(draft);
                self.open_dialog(DialogKind::SendQuery(save));
            }
        }
    }

    fn start_test(&mut self, draft: DeviceDraft, save: bool, confirmed: bool) {
        if self.session.busy() {
            return;
        }
        self.correction = None;
        self.trial_draft = Some(draft.clone());
        self.call(Command::Test { draft: draft.clone(), confirmed });
        self.save_draft = (save && self.session.busy()).then_some(draft);
    }

    pub(super) fn finish_save_test(&mut self, eligible: bool) {
        let Some(draft) = self.save_draft.take() else { return };
        if draft != self.draft {
            self.raise_toast("设备信息已变化，请重新保存。");
            return;
        }
        if !eligible && draft.editing_alternate {
            self.raise_toast("备用连接试读未通过，主协议已保留。可复制纠错提示词。");
            return;
        }
        self.save_draft = Some(draft);
        self.open_dialog(if eligible {
            DialogKind::ConfirmRead
        } else {
            DialogKind::SaveUnread
        });
    }

    pub(super) fn call(&mut self, command: Command) {
        let result = self.session.execute(command);
        self.apply_result(result);
    }

    pub(super) fn apply_result(&mut self, result: Outcome) {
        match result {
            Err(message) | Ok(Effect::Notice(message)) => self.raise_toast(&message),
            Ok(Effect::None) => {}
            Ok(Effect::Started) => self.show_toast("正在读取…", Duration::from_secs(30)),
            Ok(Effect::Changed(message)) => {
                self.raise_toast(&message);
                self.sync_state(false);
            }
            Ok(Effect::Reordered) => {
                self.sync_state(false);
            }
            Ok(Effect::Saved) => {
                self.raise_toast(if self.draft.enabled {
                    "已保存。托盘下一次刷新会用到。"
                } else {
                    "已停用保存，启用时请重新试读。"
                });
                self.show_page("devices");
                self.sync_state(true);
            }
            Ok(Effect::Prompt(text)) => {
                self.raise_toast(if clipboard::copy(&text) {
                    "提示词已复制。"
                } else {
                    "提示词没能复制到剪贴板。"
                });
            }
            Ok(Effect::Icon { tray, path }) => {
                if tray {
                    self.draft.tray_icon = "custom".to_owned();
                    self.draft.tray_icon_path = path;
                } else {
                    self.draft.icon = "custom".to_owned();
                    self.draft.icon_path = path;
                }
            }
            Ok(Effect::Candidates(mut devices)) => {
                if self.session.focus().is_some() && self.step == 1 {
                    let target = serde_json::from_str::<Value>(&self.draft.json).unwrap_or_default();
                    devices.retain(|item| target["match"]["vid"] == item.vid && target["match"]["pid"] != item.pid);
                }
                self.pick = 0;
                self.candidates = devices;
            }
            Ok(Effect::Scanned { request_id, evidence }) => {
                if request_id == self.scan_request {
                    self.draft.evidence.push('\n');
                    self.draft.evidence.push_str(&evidence);
                    self.raise_toast("设备证据已更新，可以复制提示词。");
                }
            }
            Ok(Effect::Tested { line, eligible, correction }) => {
                self.correction = correction.filter(|_| self.trial_draft.as_ref() == Some(&self.draft));
                self.trial_draft = None;
                if self.save_draft.is_some() {
                    self.review_text = line;
                } else {
                    self.raise_toast(&line);
                }
                self.finish_save_test(eligible);
            }
            Ok(Effect::Update(info)) => {
                self.update = info;
                if self.update.asset.is_some() {
                    self.open_dialog(DialogKind::Update);
                }
            }
            Ok(Effect::Downloaded { path, digest, size }) => {
                self.pending = Pending::ReplaceExe { path, digest, size };
                self.raise_toast("下载完成，校验通过，正在准备替换。");
            }
        }
    }

    pub(super) fn poll_job(&mut self) -> bool {
        let Some(result) = self.session.poll() else { return false };
        if self.toast == "正在读取…" {
            self.toast_until = Instant::now();
        }
        if result.is_err() {
            self.save_draft = None;
        }
        self.apply_result(result);
        true
    }

    /// JSON 导入时名字框空着（或还是上次自动填的）就取 JSON 的 name，省得再手打一遍。
    fn adopt_json_name(&mut self) {
        if !self.draft.name.is_empty() && !self.name_auto {
            return;
        }
        let Some(name) = json_device_name(&self.draft.json) else {
            return;
        };
        if self.draft.name != name {
            self.draft.name = name;
            self.name_auto = true;
        }
    }

    pub(super) fn apply_page_messages(&mut self) {
        for event in self.page_ui_mut().take_events() {
            self.apply_message(event.message);
        }
    }

    pub(super) fn apply_message(&mut self, message: UiMessage) {
        match message {
            UiMessage::Activate(id) => self.activate(id),
            UiMessage::Tray(style) => {
                if self.page_owns(ID_GAUGE_MOTION) && self.tray_style != style {
                    self.tray_style = style;
                    self.save_theme();
                    #[cfg(not(test))]
                    crate::platform::tray::notify_style_changed();
                }
            }
            UiMessage::Gauge(style) => {
                if self.page_owns(ID_GAUGE_MOTION) {
                    self.gauges.style = style;
                    self.gauges.preview.reveal(0);
                    self.save_theme();
                }
            }
            UiMessage::SelectDevice(_) | UiMessage::MoveDevice(..)
                if self.dialog.is_some() || !matches!(self.session.page(), "devices" | "connect") => {}
            UiMessage::SelectDevice(key) => {
                if self.state.cards.iter().any(|card| card.device.key == key) {
                    self.session.set_focus(Some(key));
                    self.show_page("connect");
                    self.sync_state(true);
                }
            }
            UiMessage::MoveDevice(key, target) => self.call(Command::MoveDevice { key, target }),
            UiMessage::Text(ID_NAME, value) => {
                self.draft.name = value;
                self.name_auto = false;
            }
            UiMessage::Text(ID_REFERENCE, value) => {
                self.draft.reference = value;
                self.protocol_changed();
            }
            UiMessage::Text(ID_PROTOCOL, value) => {
                self.draft.json = value;
                self.protocol_changed();
            }
            UiMessage::Text(ID_INTERVAL, value) => self.interval_text = value,
            UiMessage::Text(ID_LOW, value) => self.low_text = value,
            UiMessage::Text(ID_ACCENT_HEX, value) if value.chars().count() <= 6 => {
                self.accent_text = value;
                if self.accent_text.len() == 6 {
                    if let Some(color) = preview_color(&self.accent_text) {
                        self.choose_accent(color);
                    }
                }
            }
            UiMessage::Text(..) => {}
        }
    }

    pub(super) fn show_page(&mut self, page: &str) {
        if self.session.page() == page {
            return;
        }
        self.hits.clear();
        self.pointer_leave();
        self.press = 0;
        self.cancel_page_pointer();
        self.session.set_page(page);
        self.gauges.enter(page, &self.state);
        if page == "connect" {
            // Drop focus left in an editor without consuming the next Escape.
            let _ = self.page_ui_mut().key_with_modifiers(0x1B, false, false);
            let _ = self.page_ui_mut().take_events();
        }
    }

    pub(super) fn page_owns(&self, id: u32) -> bool {
        // A worker may finish after the user has switched pages. While a
        // dialog is visible, it alone owns its buttons and backdrop.
        if let Some(kind) = self.dialog {
            return Self::dialog_actions(kind).contains(&id) || id == Self::dialog_plate_id(kind);
        }
        if matches!(id, NAV_DEVICES | NAV_CONNECT | NAV_SETTINGS) {
            return true;
        }
        match self.session.page() {
            "settings" => {
                matches!(
                    id,
                    ID_INTERVAL
                        | ID_INTERVAL_APPLY
                        | ID_LOW
                        | ID_LOW_APPLY
                        | ID_AUTOSTART
                        | ID_NOTIFY
                        | ID_GAUGE_MOTION
                        | ID_OPEN_PROJECT
                        | ID_OPEN_LOG
                        | ID_UPDATE
                        | ID_OPEN_RELEASE
                        | ID_ACCENT_HEX
                        | ID_PICK_ACCENT
                ) || (ID_THEME..ID_THEME + 3).contains(&id)
                    || (ID_ACCENT..ID_ACCENT + 6).contains(&id)
            }
            "connect" => {
                matches!(
                    id,
                    ID_ADD
                        | ID_METHOD_AI
                        | ID_METHOD_JSON
                        | ID_CORRECTION
                        | ID_REUSE
                        | ID_MODE
                        | ID_UNLINK
                        | ID_PREFER
                        | ID_SCAN
                        | ID_NEXT
                        | ID_BACK
                        | ID_TEST
                        | ID_PROMPT
                        | ID_SAVE
                        | ID_DELETE
                        | ID_PICK
                        | ID_PICK_TRAY
                        | ID_REFERENCE
                        | ID_NAME
                        | ID_FORM_ENABLED
                        | ID_FORM_TRAY
                        | ID_FORM_NOTIFY
                        | ID_PROTOCOL
                ) || (ID_CANDIDATE..ID_CANDIDATE + 24).contains(&id)
                    || (ID_ICON..ID_ICON + ICON_KINDS.len() as u32).contains(&id)
                    || (ID_ICON_TRAY..ID_ICON_TRAY + ICON_KINDS.len() as u32).contains(&id)
            }
            _ => matches!(id, ID_REFRESH | ID_ADD),
        }
    }

    pub(super) fn activate(&mut self, id: u32) {
        if !self.page_owns(id) {
            return;
        }
        match id {
            NAV_DEVICES => self.show_page("devices"),
            NAV_SETTINGS => self.show_page("settings"),
            NAV_CONNECT => self.show_page("connect"),
            ID_GAUGE_MOTION => {
                self.gauges.animate = !self.gauges.animate;
                self.gauges.preview.reveal(0);
                self.save_theme();
            }
            ID_REFRESH => {
                self.gauges.highlight();
                self.call(Command::Refresh);
            }
            ID_ADD => {
                self.session.set_focus(None);
                self.show_page("connect");
                self.sync_state(true);
            }
            ID_INTERVAL_APPLY => {
                if let Some(seconds) = parse_u64(&self.interval_text) {
                    self.call(Command::SetInterval(seconds));
                }
            }
            ID_LOW_APPLY => {
                if let Some(percent) = parse_u64(&self.low_text) {
                    self.call(Command::SetLow(percent.min(100)));
                }
            }
            ID_AUTOSTART => {
                let enabled = self.state.autostart != AutostartState::Enabled;
                self.call(Command::SetAutostart(enabled));
            }
            ID_NOTIFY => {
                let enabled = !self.state.notify;
                self.call(Command::SetNotify(enabled));
            }
            ID_OPEN_PROJECT => self.pending = Pending::Open(OpenTarget::Project),
            ID_OPEN_LOG => self.pending = Pending::Open(OpenTarget::Log),
            ID_UPDATE => self.call(Command::CheckUpdate),
            ID_OPEN_RELEASE => self.pending = Pending::Open(OpenTarget::Release),
            ID_UPDATE_OK => {
                self.close_dialog();
                if let Some(asset) = self.update.asset.clone() {
                    self.show_toast("正在下载新版本…", Duration::from_secs(300));
                    self.call(Command::DownloadUpdate { tag: self.update.tag.clone(), asset });
                }
            }
            ID_UPDATE_CANCEL | ID_UPDATE_PLATE => self.close_dialog(),
            ID_DELETE_CANCEL | ID_DELETE_PLATE => self.close_dialog(),
            ID_DELETE_CONFIRM => {
                let target = self.delete_key.take();
                self.close_dialog();
                if let Some(key) = target.filter(|key| self.state.cards.iter().any(|card| &card.device.key == key)) {
                    self.call(Command::Delete(key));
                    self.session.set_focus(None);
                    self.show_page("devices");
                }
            }
            ID_CORRECTION => {
                if let Some(text) = self.correction.clone() {
                    self.apply_result(Ok(Effect::Prompt(text)))
                }
            }
            ID_REUSE if self.session.focus().is_some() && !self.draft.editing_alternate => {
                if self.session.busy() {
                    self.raise_toast("请等待当前读取结束。");
                    return;
                }
                self.step = 1;
                self.candidates.clear();
                self.call(Command::Candidates);
            }
            ID_MODE if self.session.focus().is_some() => self.switch_connection(false),
            ID_PREFER if self.draft.editing_alternate => {
                self.draft.prefer_alternate = !self.draft.prefer_alternate;
                self.raise_toast(if self.draft.prefer_alternate {
                    "确认保存后优先使用此连接。"
                } else {
                    "已恢复主连接优先。"
                });
            }
            ID_UNLINK if self.session.focus().is_some() && !self.draft.editing_alternate => {
                self.draft.remove_alternate = !self.draft.remove_alternate;
                self.raise_toast(if self.draft.remove_alternate {
                    "保存后移除备用连接。"
                } else {
                    "已撤销移除。"
                });
            }
            ID_METHOD_AI => {
                self.scan_request = self.scan_request.wrapping_add(1);
                self.draft.seed_json.clear();
                self.draft.evidence.clear();
                self.method = "ai".to_owned();
                self.step = 1;
                self.call(Command::Candidates);
            }
            ID_METHOD_JSON => {
                self.scan_request = self.scan_request.wrapping_add(1);
                self.draft.seed_json.clear();
                self.draft.evidence.clear();
                self.method = "json".to_owned();
                self.step = 2;
            }
            ID_SCAN => self.call(Command::Candidates),
            ID_NEXT if self.session.focus().is_some() && self.step == 1 => self.switch_connection(true),
            ID_NEXT => {
                if self.step == 1 {
                    self.accept_pick();
                }
                if self.step == 2 {
                    // 不点「试读」直接「下一步」也要把 JSON 里的名字带过去。
                    self.adopt_json_name();
                }
                self.step = self.step.saturating_add(1).min(3);
            }
            ID_BACK if self.session.focus().is_some() => self.step = 2,
            ID_BACK => {
                self.step = match self.step {
                    1 => 0,
                    2 => {
                        if self.method == "ai" {
                            1
                        } else {
                            0
                        }
                    }
                    3 => 2,
                    _ => 0,
                };
            }
            ID_TEST => {
                self.adopt_json_name();
                if self.draft.key.is_empty() && self.draft.name.trim().is_empty() && !self.draft.json.trim().is_empty() {
                    self.draft.name = "新设备".into();
                    self.name_auto = true;
                }
                let draft = self.draft.clone();
                self.prepare_test(draft, false);
            }
            ID_PROMPT => {
                let draft = self.draft.clone();
                self.call(Command::Prompt(draft));
            }
            ID_SAVE => {
                self.adopt_json_name();
                let draft = self.draft.clone();
                self.prepare_test(draft, true);
            }
            ID_SAVE_CANCEL => {
                self.save_draft = None;
                self.close_dialog();
            }
            ID_SAVE_RETRY => {
                self.close_dialog();
                if let Some(draft) = self.save_draft.take() {
                    self.prepare_test(draft, true);
                }
            }
            ID_SAVE_FORCE => {
                let kind = self.dialog;
                self.close_dialog();
                if let Some(mut draft) = self.save_draft.take() {
                    if draft != self.draft {
                        self.raise_toast("设备信息已变化，请重新试读。");
                        return;
                    }
                    match kind {
                        Some(DialogKind::SendQuery(save)) => self.start_test(draft, save, true),
                        Some(DialogKind::ConfirmRead) => self.call(Command::Save(draft)),
                        Some(DialogKind::SaveUnread) => {
                            draft.enabled = false;
                            draft.show_in_tray = false;
                            self.draft.enabled = false;
                            self.draft.show_in_tray = false;
                            self.call(Command::Save(draft));
                        }
                        _ => {}
                    }
                }
            }
            ID_DELETE => {
                self.delete_key = self.session.focus().map(str::to_owned);
                if self.delete_key.is_some() {
                    self.open_dialog(DialogKind::Delete);
                } else {
                    self.raise_toast("先选中一台设备。");
                }
            }
            ID_PICK_ACCENT => self.pending = Pending::PickAccent,
            ID_PICK => self.pending = Pending::PickIcon { tray: false },
            ID_PICK_TRAY => self.pending = Pending::PickIcon { tray: true },
            ID_FORM_ENABLED => self.draft.enabled = !self.draft.enabled,
            ID_FORM_TRAY => self.draft.show_in_tray = !self.draft.show_in_tray,
            ID_FORM_NOTIFY => self.draft.notify = !self.draft.notify,
            _ => self.activate_dynamic(id),
        }
    }

    fn activate_dynamic(&mut self, id: u32) {
        if (ID_THEME..ID_THEME + 3).contains(&id) {
            self.theme.mode = match id - ID_THEME {
                1 => ThemeMode::Light,
                2 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
            self.theme.sync(&mut self.anim);
            self.save_theme();
            return;
        }
        if (ID_ACCENT..ID_ACCENT + 6).contains(&id) {
            let index = (id - ID_ACCENT) as usize;
            if let Some(accent) = ACCENTS.get(index) {
                self.choose_accent(accent.0);
            }
            return;
        }
        if (ID_ICON..ID_ICON + ICON_KINDS.len() as u32).contains(&id) {
            self.draft.icon = ICON_KINDS[(id - ID_ICON) as usize].0.to_owned();
            self.draft.icon_path.clear();
            return;
        }
        if (ID_ICON_TRAY..ID_ICON_TRAY + ICON_KINDS.len() as u32).contains(&id) {
            self.draft.tray_icon = ICON_KINDS[(id - ID_ICON_TRAY) as usize].0.to_owned();
            self.draft.tray_icon_path.clear();
            return;
        }
        if (ID_CANDIDATE..ID_CANDIDATE + 24).contains(&id) {
            self.pick = (id - ID_CANDIDATE) as usize;
        }
    }

    fn accept_pick(&mut self) {
        let Some(item) = self.candidates.get(self.pick) else {
            return;
        };
        let vid = item.vid;
        let pid = item.pid;
        let name = item.name.clone();
        let evidence = item.evidence.clone();
        if self.draft.name.is_empty() || self.name_auto {
            self.draft.name = name;
            self.name_auto = true;
        }
        if self.draft.seed_json != item.seed_json {
            self.draft.reference.clear();
        }
        self.draft.seed_json = item.seed_json.clone();
        self.draft.evidence = evidence;
        self.protocol_changed();
        self.scan_request = self.scan_request.wrapping_add(1);
        // The protocol box stays empty until the user pastes their own JSON;
        // the 提示词 button covers the "I need a starting point" case.
        self.call(Command::Scan { vid, pid, request_id: self.scan_request });
    }
}

/// 从粘贴的协议 JSON 里取顶层 `name`；空串、非字符串或缺字段都算没有。
pub(super) fn json_device_name(text: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    let name = value.get("name").and_then(Value::as_str)?.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::json_device_name;
    use crate::config::ConfigStore;
    use crate::platform::gui::studio::{Effect, Session};

    #[test]
    fn json_device_name_reads_only_a_nonempty_top_level_name() {
        assert_eq!(json_device_name(r#"{"name":"VK M5","protocol":"hid_exchange"}"#), Some("VK M5".to_owned()));
        assert_eq!(json_device_name(r#"{"name":"  VK M5  "}"#), Some("VK M5".to_owned()));
        assert_eq!(json_device_name(r#"{"name":""}"#), None);
        assert_eq!(json_device_name(r#"{"name":"   "}"#), None);
        assert_eq!(json_device_name(r#"{"name":42}"#), None);
        assert_eq!(json_device_name(r#"{"protocol":"hid_exchange"}"#), None);
        assert_eq!(json_device_name("not json"), None);
        assert_eq!(json_device_name(""), None);
    }

    #[test]
    fn scan_evidence_is_applied_only_to_the_current_selection() -> Result<(), Box<dyn std::error::Error>> {
        let directory = crate::test_support::temp_dir()?;
        let session = Session::open("connect", None, ConfigStore::new(directory.path().to_path_buf()));
        let mut shell = super::Shell::new(session);
        shell.scan_request = 42;
        shell.draft.evidence = "selected device".to_owned();
        shell.apply_result(Ok(Effect::Scanned { request_id: 41, evidence: "wrong device".to_owned() }));
        assert_eq!(shell.draft.evidence, "selected device");
        shell.apply_result(Ok(Effect::Scanned { request_id: 42, evidence: "raw feature bytes".to_owned() }));
        assert!(shell.draft.evidence.contains("raw feature bytes"));
        shell.load_form();
        shell.apply_result(Ok(Effect::Scanned { request_id: 42, evidence: "late evidence".to_owned() }));
        assert!(!shell.draft.evidence.contains("late evidence"));
        Ok(())
    }
}
