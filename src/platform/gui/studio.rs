//! Studio operations for the Direct2D window.
//!
//! `run` opens that window. Device, tray, and snapshot work stays here.

use crate::config::{clamp_interval, clamp_low_percent, ConfigStore, CONFIG_INTERVAL_MAX, CONFIG_INTERVAL_MIN};
use crate::error::Result;
use crate::platform::hid::WindowsHidBackend;
use crate::platform::sync::{NamedMutex, PANEL_MUTEX_NAME};
use crate::platform::system::{self, AutostartState};
use crate::profiles::{
    custom_profile, load_profiles, make_ai_prompt_for, next_uid, normalize_profile, protocol_document, save_profiles, slug,
    unique_key, validate_profile, DeviceProfile, ICON_KINDS, MAX_PROFILES,
};
use crate::protocol::ReadingStatus;
use crate::snapshot;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod release;
mod types;
pub(crate) use types::{CandidateState, Card, Command, DeviceDraft, Effect, OpenTarget, Outcome, PanelState, UpdateInfo};

const NAV_FILE: &str = "ui.nav";
const AUTOSTART_TTL: Duration = Duration::from_secs(30);

pub(crate) struct Session {
    store: ConfigStore,
    worker: Option<Receiver<Outcome>>,
    pending_test: Option<DeviceProfile>,
    tested: Option<DeviceProfile>,
    seen_nav: u64,
    page: String,
    focus: Option<String>,
    hwnd: isize,
    autostart: Option<(AutostartState, Instant)>,
    cache: Option<StateCache>,
}

struct StateCache {
    config: (u128, u64),
    snapshot: (u128, u64),
    has_snapshot: bool,
    panel: Rc<PanelState>,
}

fn max_snapshot_age(interval: u32) -> Duration {
    Duration::from_secs((u64::from(interval) * 3).max(90))
}

impl Session {
    pub(crate) fn open(page: &str, focus: Option<String>, store: ConfigStore) -> Self {
        Self {
            store,
            worker: None,
            pending_test: None,
            tested: None,
            seen_nav: 0,
            page: normalize_page(page).to_owned(),
            focus,
            hwnd: 0,
            autostart: None,
            cache: None,
        }
    }

    pub(crate) fn set_hwnd(&mut self, hwnd: isize) {
        self.hwnd = hwnd;
    }

    pub(crate) fn preview(&self, draft: &DeviceDraft, save: bool) -> std::result::Result<TestPlan, String> {
        let snapshot = self.store.snapshot();
        let p = validated_profile(snapshot.profiles(), draft)?;
        if save && !draft.editing_alternate && unchanged_protocol(snapshot.profiles(), &p) {
            return Ok(TestPlan::Metadata);
        }
        draft.reference_percent()?;
        if !crate::profiles::private_query(&p) {
            return Ok(TestPlan::Read);
        }
        let bytes = crate::protocol::parse_hex(&p.request.bytes_hex).map_err(|e| e.to_string())?;
        let header = crate::protocol::hex_dump(&bytes[..bytes.len().min(10)]);
        let target = &p.match_;
        let mi = if target.interface_number < 0 {
            "自动".into()
        } else {
            target.interface_number.to_string()
        };
        let caution = if crate::profiles::identity_warning(&p).is_some() {
            "匹配弱，请补齐 match_bytes 并核实只读用途。"
        } else {
            "请对照协议原文核实来源和只读用途。"
        };
        let attempts = crate::profiles::exchange_attempts(&p);
        let rounds = if attempts > 1 {
            format!(" × 最多{attempts}次")
        } else {
            String::new()
        };
        Ok(TestPlan::Confirm(format!(
            "{:04X}:{:04X} MI={} · {} {} 字节{rounds}\n{}{}\n{}",
            target.vid,
            target.pid,
            mi,
            crate::profiles::transfer_modes(&p).0,
            bytes.len(),
            header,
            if bytes.len() > 10 { " …" } else { "" },
            caution
        )))
    }

    pub(crate) fn execute(&mut self, command: Command) -> Outcome {
        let effect = match command {
            Command::Refresh => {
                snapshot::request(self.directory()).map_err(|error| format!("请求刷新失败：{error}"))?;
                Effect::Notice("已请求托盘刷新。".into())
            }
            Command::SetInterval(seconds) => {
                let seconds = u32::try_from(seconds).unwrap_or(u32::MAX);
                if !(CONFIG_INTERVAL_MIN..=CONFIG_INTERVAL_MAX).contains(&seconds) {
                    return Err(format!("间隔要在 {CONFIG_INTERVAL_MIN} 到 {CONFIG_INTERVAL_MAX} 秒之间。"));
                }
                let value = self.store.set_interval(seconds).map_err(save_error)?;
                Effect::Changed(format!("间隔已改为 {value} 秒。"))
            }
            Command::SetLow(percent) => {
                let value = self
                    .store
                    .set_low_percent(u8::try_from(percent.min(100)).unwrap_or(100))
                    .map_err(save_error)?;
                Effect::Changed(format!("全局低电量已改为 {value}%。"))
            }
            Command::SetAutostart(enabled) => {
                let message = system::set_autostart(enabled).map_err(|error| format!("自启设置失败：{error}"))?;
                self.autostart = None;
                Effect::Changed(message)
            }
            Command::SetNotify(enabled) => {
                self.store
                    .update([("notify".to_owned(), Value::Bool(enabled))])
                    .map_err(save_error)?;
                Effect::Changed(if enabled { "通知已开启。" } else { "通知已关闭。" }.into())
            }
            Command::CheckUpdate => self.start(|| {
                if cfg!(test) {
                    Ok(Effect::Update(UpdateInfo { hint: "离线测试".into(), ..Default::default() }))
                } else {
                    release::update_result()
                }
            })?,
            Command::DownloadUpdate { tag, asset } => {
                if super::update::safe_version(&tag).is_none()
                    || !super::update::trusted_download_url(&asset.url)
                    || asset.size == 0
                {
                    return Err("下载地址无效。".into());
                }
                self.start(move || release::download_update_result(&tag, asset))?
            }
            Command::Candidates => self.start(list_candidates)?,
            Command::Scan { vid, pid, request_id } => {
                if vid == 0 {
                    return Err("VID 要用 1..65535，十进制或 0x 开头。".into());
                }
                if pid == 0 {
                    return Err("PID 要用 1..65535，十进制或 0x 开头。".into());
                }
                self.start(move || {
                    let scan = crate::device_api::scan(vid, pid, None, 0);
                    match scan.get("error").and_then(Value::as_str) {
                        Some(error) => Err(error.to_owned()),
                        None => Ok(Effect::Scanned { request_id, evidence: crate::device_api::scan_evidence(&scan) }),
                    }
                })?
            }
            Command::Test { draft, confirmed } => {
                let profile = validated_profile(self.store.snapshot().profiles(), &draft)?;
                if crate::profiles::private_query(&profile) && !confirmed {
                    return Err("请先确认自定义查询报文".into());
                }
                let reference = draft.reference_percent()?;
                let target = profile.clone();
                let started = self.start(move || run_test(profile, reference))?;
                self.tested = None;
                self.pending_test = Some(target);
                started
            }
            Command::Prompt(draft) => {
                if self.busy() {
                    return Err("正在收集设备证据，完成后再复制提示词。".to_owned());
                }
                let profile = compose(self.store.snapshot().profiles(), &draft).unwrap_or_else(|_| {
                    let name = draft.name.trim();
                    let mut seed = serde_json::from_str::<Value>(&draft.seed_json)
                        .ok()
                        .map(|value| normalize_profile(&value, Some("new_device"), Some(1)))
                        .unwrap_or_else(|| custom_profile("new_device", "新设备", 1));
                    if !name.is_empty() {
                        seed.name = name.to_owned();
                    }
                    seed
                });
                draft.reference_percent()?;
                Effect::Prompt(make_ai_prompt_for(&profile, draft.evidence.trim(), &draft.reference, ""))
            }
            Command::Save(draft) => self.save_device(draft)?,
            Command::MoveDevice { key, target } => {
                crate::profiles::move_device(&self.store, &key, &target).map_err(save_error)?;
                #[cfg(not(test))]
                crate::platform::tray::notify_order_changed();
                Effect::Reordered
            }
            Command::Delete(key) => {
                let key = key.trim();
                let mut profiles = load_profiles(&self.store);
                if profiles.len() <= 1 {
                    return Err("至少需要保留一台设备。".into());
                }
                let before = profiles.len();
                profiles.retain(|item| item.key != key);
                if before == profiles.len() {
                    return Err("没有这台设备。".into());
                }
                save_profiles(&self.store, &profiles).map_err(|error| format!("删除失败：{error}"))?;
                if self.focus() == Some(key) {
                    self.focus = None;
                }
                Effect::Changed("已删除。".into())
            }
            Command::PickIcon { tray } => match pick_icon_path().map_err(|error| format!("无法选择图片：{error}"))? {
                Some(path) if !path.is_empty() => Effect::Icon { tray, path },
                _ => Effect::None,
            },
            Command::Open(target) => {
                let url = match target {
                    OpenTarget::Project => system::PROJECT_URL.to_owned(),
                    OpenTarget::Log => self.directory().join(crate::log::LOG_FILE).display().to_string(),
                    OpenTarget::Release => "https://github.com/NingJuXOX/BatteryTray/releases/latest".to_owned(),
                };
                system::open_url(&url).map_err(|error| format!("打开失败：{error}"))?;
                Effect::None
            }
        };
        if matches!(effect, Effect::Changed(_) | Effect::Saved | Effect::Reordered) {
            self.cache = None;
        }
        Ok(effect)
    }

    fn save_device(&mut self, draft: DeviceDraft) -> Outcome {
        let mut profiles = load_profiles(&self.store);
        let mut profile = validated_profile(&profiles, &draft).inspect_err(|error| crate::diag_warn!("保存未落盘：{error}"))?;
        let tested = self.tested.take();
        if (draft.editing_alternate || (profile.enabled && !unchanged_protocol(&profiles, &profile)))
            && tested.as_ref() != Some(&profile)
        {
            return Err("设备或协议已变化，请重新试读并确认电量。".into());
        }
        let key = profile.key.clone();
        if let Some(slot) = profiles.iter_mut().find(|item| item.key == key) {
            if draft.editing_alternate && draft.prefer_alternate {
                profile.alternate_protocol = Some(protocol_document(slot).map_err(save_error)?);
            } else if draft.editing_alternate {
                let doc = protocol_document(&profile).map_err(save_error)?;
                profile.protocol.clone_from(&slot.protocol);
                profile.match_.clone_from(&slot.match_);
                profile.request.clone_from(&slot.request);
                profile.response.clone_from(&slot.response);
                profile.alternate_protocol = Some(doc);
            }
            *slot = profile;
        } else {
            profiles.push(profile);
        }
        crate::profiles::save_profiles_with_notification(&self.store, &profiles, Some((&key, draft.notify)))
            .map_err(save_error)?;
        crate::diag!("saved {key}");
        self.focus = Some(key);
        Ok(Effect::Saved)
    }

    // One receiver owns the slot until its result is consumed, even if the
    // worker has already returned. Only the UI thread touches the session.
    pub(crate) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    fn start(&mut self, work: impl FnOnce() -> Outcome + Send + 'static) -> Outcome {
        if self.busy() {
            return Err("已有读取在进行，等它结束再试。".into());
        }
        let (sender, receiver) = mpsc::channel();
        let hwnd = self.hwnd;
        std::thread::Builder::new()
            .name("battery-tray-studio".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                    .unwrap_or_else(|_| Err("后台读取异常退出".into()));
                if sender.send(result).is_ok() && hwnd != 0 {
                    let _ = ningora::frame::wake(hwnd);
                }
            })
            .map_err(|error| format!("无法开始读取：{error}"))?;
        self.worker = Some(receiver);
        Ok(Effect::Started)
    }

    pub(crate) fn poll(&mut self) -> Option<Outcome> {
        let outcome = match self.worker.as_ref()?.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("后台读取异常退出".into()),
        };
        self.worker = None;
        if let Some(profile) = self.pending_test.take() {
            self.tested = matches!(outcome, Ok(Effect::Tested { eligible: true, .. })).then_some(profile);
        }
        Some(outcome)
    }

    pub(crate) fn state(&mut self) -> Rc<PanelState> {
        self.state_at(chrono::Local::now().timestamp_millis())
    }

    fn state_at(&mut self, now_ms: i64) -> Rc<PanelState> {
        self.take_nav();
        let config = crate::config::file_signature(&self.store.path());
        let snapshot = crate::config::file_signature(&snapshot::path(self.directory()));
        let autostart = match self.autostart {
            Some((state, at)) if at.elapsed() < AUTOSTART_TTL => state,
            _ => {
                let state = system::autostart_state();
                self.autostart = Some((state, Instant::now()));
                state
            }
        };
        if let Some(cache) = &self.cache {
            let panel = &cache.panel;
            let stale = cache.has_snapshot && !snapshot::fresh_at(panel.published_ms, max_snapshot_age(panel.interval), now_ms);
            if cache.config == config && cache.snapshot == snapshot && panel.stale == stale && panel.autostart == autostart {
                return Rc::clone(panel);
            }
        }
        let current = self.store.snapshot();
        let settings = &current.values;
        let interval = clamp_interval(settings.get("interval"));
        let readings = snapshot::load(self.directory());
        let cards = current
            .profiles()
            .iter()
            .map(|profile| {
                let reading = readings
                    .as_ref()
                    .and_then(|s| s.readings.iter().find(|item| item.key == profile.key));
                let notify = settings
                    .get("notify_devices")
                    .and_then(|items| items.get(&profile.key))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let editing = self.focus() == Some(&profile.key);
                Card {
                    device: DeviceDraft::from_profile(profile, notify, editing),
                    percent: reading.and_then(|item| item.percent),
                    status: reading.map_or(ReadingStatus::Unknown, |item| item.status),
                }
            })
            .collect();
        let panel = Rc::new(PanelState {
            page: self.page.clone(),
            focus: self.focus.clone(),
            interval,
            low: clamp_low_percent(settings.get("low_percent")),
            autostart,
            notify: settings.get("notify").and_then(Value::as_bool).unwrap_or(true),
            sequence: readings.as_ref().map_or(0, |s| s.sequence),
            published_ms: readings.as_ref().map_or(0, |s| s.published_ms),
            stale: readings
                .as_ref()
                .is_some_and(|s| !snapshot::fresh_at(s.published_ms, max_snapshot_age(interval), now_ms)),
            cards,
        });
        self.cache = Some(StateCache { config, snapshot, has_snapshot: readings.is_some(), panel: Rc::clone(&panel) });
        panel
    }

    pub(crate) fn page(&self) -> &str {
        &self.page
    }

    pub(crate) fn set_page(&mut self, page: &str) {
        let page = normalize_page(page);
        if self.page != page {
            self.page = page.to_owned();
            self.cache = None;
        }
    }

    pub(crate) fn focus(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    pub(crate) fn set_focus(&mut self, focus: Option<String>) {
        if self.focus != focus {
            self.focus = focus;
            self.cache = None;
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        self.store.directory()
    }

    fn take_nav(&mut self) -> Option<()> {
        let path = self.store.directory().join(NAV_FILE);
        // 绝大多数轮询根本没有跳转请求，先看签名就不必付一次注定失败的 open。
        if crate::config::file_signature(&path).1 == 0 {
            return None;
        }
        let text = fs::read_to_string(&path).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        let stamp = value.get("stamp")?.as_u64()?;
        if stamp <= self.seen_nav {
            return None;
        }
        self.seen_nav = stamp;
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                crate::diag_err!("清理界面跳转文件失败：{error}");
            }
        }
        let page = value.get("page").and_then(Value::as_str).unwrap_or("devices");
        self.page = normalize_page(page).to_owned();
        let focus = value.get("focus").and_then(Value::as_str).unwrap_or("");
        if !focus.is_empty() || self.page == "connect" {
            self.focus = (!focus.is_empty()).then(|| focus.to_owned());
        }
        self.cache = None;
        Some(())
    }
}

pub(crate) enum TestPlan {
    Metadata,
    Read,
    Confirm(String),
}

fn unchanged_protocol(profiles: &[DeviceProfile], p: &DeviceProfile) -> bool {
    profiles.iter().any(|old| {
        old.key == p.key
            && (!p.enabled || old.enabled)
            && old.protocol == p.protocol
            && old.match_ == p.match_
            && old.request == p.request
            && old.response == p.response
    })
}

impl DeviceDraft {
    fn reference_percent(&self) -> std::result::Result<Option<u8>, String> {
        let text = self.reference.trim();
        if text.is_empty() {
            return Ok(None);
        }
        text.parse::<u8>()
            .ok()
            .filter(|n| *n <= 100)
            .map(Some)
            .ok_or_else(|| "参考电量请输入 0 到 100 的整数，或留空".into())
    }

    pub(crate) fn warnings(&self) -> Vec<&'static str> {
        let Ok(value) = serde_json::from_str::<Value>(&self.json) else {
            return Vec::new();
        };
        crate::profiles::import_protocol(&custom_profile("preview", "preview", 1), &value)
            .map(|p| crate::profiles::protocol_warnings(&p))
            .unwrap_or_default()
    }

    pub(crate) fn begin_alternate(&mut self, target: Option<&CandidateState>) -> std::result::Result<(), String> {
        if self.key.is_empty() || self.editing_alternate {
            return Err("请先选择已保存的设备".into());
        }
        let next = if let Some(item) = target {
            let mut doc: Value = serde_json::from_str(&self.json).map_err(|e| e.to_string())?;
            let seed: Value = serde_json::from_str(&item.seed_json).map_err(|e| e.to_string())?;
            if doc["match"]["vid"] != seed["match"]["vid"] || doc["match"]["pid"] == seed["match"]["pid"] {
                return Err("请选择同一设备另一连接模式的 PID".into());
            }
            doc["match"] = seed["match"].clone();
            serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?
        } else if !self.alternate_json.is_empty() {
            self.alternate_json.clone()
        } else {
            return Err("未绑定备用连接".into());
        };
        self.seed_json = std::mem::replace(&mut self.json, next);
        self.reference.clear();
        self.editing_alternate = true;
        self.remove_alternate = false;
        Ok(())
    }

    pub(crate) fn blank(low_percent: u8) -> Self {
        Self {
            icon: "mouse".into(),
            tray_icon: "mouse".into(),
            enabled: true,
            show_in_tray: true,
            notify: true,
            low_percent,
            ..Self::default()
        }
    }

    fn from_profile(profile: &DeviceProfile, notify: bool, editing: bool) -> Self {
        let json = if editing {
            protocol_document(profile)
                .ok()
                .and_then(|v| serde_json::to_string_pretty(&v).ok())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let icon = if profile.icon.is_empty() {
            "mouse".into()
        } else {
            profile.icon.clone()
        };
        let icon_path = if icon == "custom" {
            profile.icon_path.clone()
        } else {
            String::new()
        };
        let tray_icon = if profile.tray_icon.is_empty() {
            icon.clone()
        } else {
            profile.tray_icon.clone()
        };
        let tray_icon_path = if tray_icon == "custom" {
            profile.tray_icon_path.clone()
        } else {
            String::new()
        };
        Self {
            key: profile.key.clone(),
            name: profile.name.clone(),
            icon,
            icon_path,
            tray_icon,
            tray_icon_path,
            enabled: profile.enabled,
            notify,
            show_in_tray: profile.show_in_tray,
            low_percent: profile.low_percent,
            json,
            alternate_json: profile
                .alternate_protocol
                .as_ref()
                .filter(|_| editing)
                .and_then(|doc| serde_json::to_string_pretty(doc).ok())
                .unwrap_or_default(),
            editing_alternate: false,
            prefer_alternate: false,
            remove_alternate: false,
            reference: String::new(),
            evidence: String::new(),
            seed_json: String::new(),
        }
    }
}

/// Opens the Direct2D studio, or focuses the one already open.
pub fn run(page: &str, focus: Option<String>) -> Result<()> {
    super::enable_dpi_awareness();
    let store = ConfigStore::from_env();
    let _instance = match NamedMutex::create(PANEL_MUTEX_NAME)? {
        Some(mutex) => mutex,
        None => {
            write_nav(store.directory(), page, focus.as_deref())?;
            if !system::focus_window(system::PANEL_TITLE) {
                crate::diag_warn!("已有界面在运行，但未能把它带到前面");
            }
            return Ok(());
        }
    };
    // A leftover jump file belongs to the previous window. Applying it would
    // override the page this process was started with.
    if let Err(error) = fs::remove_file(store.directory().join(NAV_FILE)) {
        if error.kind() != std::io::ErrorKind::NotFound {
            crate::diag_err!("清理界面跳转文件失败：{error}");
        }
    }
    let session = Session::open(page, focus, store);
    super::shell::run(session)
}

/// Opens the studio for `--anim-probe`. A second instance cannot measure frames.
pub fn run_probe() -> Result<i32> {
    super::enable_dpi_awareness();
    let store = ConfigStore::from_env();
    let _instance = match NamedMutex::create(PANEL_MUTEX_NAME)? {
        Some(mutex) => mutex,
        None => {
            return Err(crate::error::BatteryTrayError::Gui("已有界面在运行，动画探测无法开始".to_owned()));
        }
    };
    if let Err(error) = fs::remove_file(store.directory().join(NAV_FILE)) {
        if error.kind() != std::io::ErrorKind::NotFound {
            crate::diag_err!("清理界面跳转文件失败：{error}");
        }
    }
    let session = Session::open("devices", None, store);
    super::shell::run(session)?;
    Ok(super::shell::probe_exit_code())
}

fn write_nav(directory: &Path, page: &str, focus: Option<&str>) -> Result<()> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let payload = json!({
        "page": normalize_page(page),
        "focus": focus.unwrap_or(""),
        "stamp": stamp,
    });
    fs::create_dir_all(directory)?;
    fs::write(directory.join(NAV_FILE), serde_json::to_vec(&payload)?)?;
    Ok(())
}

fn normalize_page(page: &str) -> &str {
    match page {
        "connect" | "settings" => page,
        _ => "devices",
    }
}

fn save_error(error: crate::error::BatteryTrayError) -> String {
    format!("保存失败：{error}")
}

fn validated_profile(profiles: &[DeviceProfile], draft: &DeviceDraft) -> std::result::Result<DeviceProfile, String> {
    let profile = compose(profiles, draft)?;
    let errors = validate_profile(&profile);
    if errors.is_empty() {
        Ok(profile)
    } else {
        Err(errors.join("\n"))
    }
}

fn compose(profiles: &[DeviceProfile], draft: &DeviceDraft) -> std::result::Result<DeviceProfile, String> {
    let key = draft.key.trim();
    let json_text = draft.json.trim();
    let mut name = draft.name.trim().to_owned();
    if name.is_empty() {
        name = serde_json::from_str::<Value>(json_text)
            .ok()
            .and_then(|value| value.get("name").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
    }
    if name.is_empty() {
        return Err("请先填写设备名。".to_owned());
    }
    let existing = profiles.iter().find(|item| item.key == key && !key.is_empty());
    let mut profile = if json_text.is_empty() {
        match existing {
            Some(seed) => seed.clone(),
            None => return Err("新设备需要一份协议 JSON，里面要有 VID、PID 和请求字节。".to_owned()),
        }
    } else {
        let seed = if let Some(seed) = existing {
            seed.clone()
        } else {
            if profiles.len() >= MAX_PROFILES {
                return Err(format!("最多支持 {MAX_PROFILES} 台设备。"));
            }
            let (new_key, uid) = allocate_identity(profiles, &name);
            custom_profile(&new_key, &name, uid)
        };
        merge_protocol(&seed, json_text)?
    };
    if draft.editing_alternate {
        let base = existing.ok_or("主设备已变化，请重新选择")?;
        if json_text.is_empty() || profile.match_.vid != base.match_.vid || profile.match_.pid == base.match_.pid {
            return Err("备用连接需填写同一 VID、不同 PID 的协议".into());
        }
        if profiles.iter().any(|item| {
            item.key != base.key
                && item.match_.vid == profile.match_.vid
                && (item.match_.pid == profile.match_.pid
                    || item
                        .alternate()
                        .ok()
                        .flatten()
                        .is_some_and(|alt| alt.match_.pid == profile.match_.pid))
        }) {
            return Err("此连接的 PID 已属于其他设备，请先核对设备列表。".into());
        }
        if !base.enabled || !draft.enabled {
            return Err("请先启用主设备，再单独验证备用连接".into());
        }
        if protocol_document(base).map_err(save_error)?
            != serde_json::from_str::<Value>(&draft.seed_json).map_err(|e| e.to_string())?
        {
            return Err("主协议已变化，请重新选择设备".into());
        }
        profile.alternate_protocol = None;
    } else if draft.remove_alternate {
        profile.alternate_protocol = None;
    }
    profile.name = name;
    profile.icon = accept_icon(draft.icon.trim(), &profile)?;
    if !draft.tray_icon.trim().is_empty() {
        profile.tray_icon = accept_icon(draft.tray_icon.trim(), &profile)?;
    }
    for (icon, path, picked) in [
        (&profile.icon, &mut profile.icon_path, draft.icon_path.trim()),
        (&profile.tray_icon, &mut profile.tray_icon_path, draft.tray_icon_path.trim()),
    ] {
        if icon == "custom" {
            if !picked.is_empty() {
                crate::icon::validate_image_file(Path::new(picked)).map_err(|error| error.to_string())?;
                picked.clone_into(path);
            }
        } else if !icon.is_empty() {
            path.clear();
        }
    }
    profile.enabled = draft.enabled;
    profile.show_in_tray = draft.show_in_tray;
    profile.low_percent = draft.low_percent.min(100);
    Ok(profile)
}

fn pick_icon_path() -> std::result::Result<Option<String>, String> {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    // SAFETY: CoInitializeEx is apartment-threaded, matching the UI thread wry
    // already initialized. A second call returns a known failure and is ignored.
    // The dialog is created, shown, and released on this same thread.
    unsafe {
        let _result = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(|error| error.to_string())?;
        dialog
            .SetOptions(FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)
            .map_err(|error| error.to_string())?;
        let title = HSTRING::from("选择设备图标");
        let _result = dialog.SetTitle(&title);
        if let Err(error) = dialog.Show(GetForegroundWindow()) {
            if error.code().0 as u32 == 0x8007_04C7 {
                return Ok(None);
            }
            return Err(error.to_string());
        }
        let item = dialog.GetResult().map_err(|error| error.to_string())?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(|error| error.to_string())?;
        let text = name.to_string().map_err(|error| error.to_string())?;
        if text.is_empty() {
            Ok(None)
        } else {
            Ok(Some(text))
        }
    }
}

fn accept_icon(requested: &str, seed: &DeviceProfile) -> std::result::Result<String, String> {
    let icon = if requested.is_empty() { seed.icon.as_str() } else { requested };
    if ICON_KINDS.contains(&icon) {
        Ok(icon.to_owned())
    } else {
        Err(format!("不支持的图标：{icon}"))
    }
}

fn allocate_identity(profiles: &[DeviceProfile], name: &str) -> (String, u32) {
    let key = unique_key(slug(name), |key| profiles.iter().any(|item| item.key == key));
    (key, next_uid(profiles))
}

fn merge_protocol(seed: &DeviceProfile, text: &str) -> std::result::Result<DeviceProfile, String> {
    let incoming: Value =
        serde_json::from_str(text).map_err(|error| format!("JSON 格式错误：第 {} 行第 {} 列", error.line(), error.column()))?;
    crate::profiles::import_protocol(seed, &incoming)
}

fn list_candidates() -> Outcome {
    let items = crate::candidates::candidates().map_err(|error| format!("枚举 HID 设备失败：{error}"))?;
    let devices = items
        .into_iter()
        .map(|item| {
            let detected = item.standard_battery("new_device", 1);
            let evidence = match &detected {
                Some(found) => format!("{}\n{}", item.evidence(), found.evidence),
                None => item.evidence(),
            };
            let seed = detected
                .as_ref()
                .map(|found| found.profile.clone())
                .unwrap_or_else(|| item.seed_profile("new_device", 1));
            let seed_json = protocol_document(&seed)
                .and_then(|value| serde_json::to_string(&value).map_err(Into::into))
                .unwrap_or_default();
            CandidateState { name: item.name, vid: item.vid, pid: item.pid, evidence, auto: detected.is_some(), seed_json }
        })
        .collect();
    Ok(Effect::Candidates(devices))
}

fn run_test(mut profile: DeviceProfile, reference: Option<u8>) -> Outcome {
    // A trial must only validate the exact protocol shown in the editor.
    profile.alternate_protocol = None;
    let (reading, evidence) = crate::analysis::wizard_read(WindowsHidBackend::new(), &profile);
    let mut result = test_result(&reading, reference);
    if let Effect::Tested { eligible: false, correction, .. } = &mut result {
        *correction = Some(correction_prompt(&profile, &reading, reference, &evidence)?);
    }
    Ok(result)
}

fn correction_prompt(
    profile: &DeviceProfile,
    reading: &crate::protocol::Reading,
    reference: Option<u8>,
    evidence: &Value,
) -> std::result::Result<String, String> {
    let mut document = protocol_document(profile).map_err(|e| e.to_string())?;
    if let Some(fields) = document["match"].as_object_mut() {
        fields.remove("product_contains");
    }
    let report = crate::device_api::protocol_probe_result(profile, reading, reference);
    let mut fields = json!({"protocol_json":document,"trial":evidence});
    for key in [
        "status",
        "expect",
        "percent",
        "reference_matches",
        "failure_reason",
        "attempts_used",
        "read_report_id",
        "read_report_id_source",
        "feature_len",
        "warnings",
    ] {
        fields[key] = report[key].clone();
    }
    for key in ["win32_code", "ignored_reports", "matched", "valid", "battery_raw"] {
        if let Some(value) = reading.detail.get(key) {
            fields[key] = value.clone();
        }
    }
    // Avoid free-form OS errors, paths and protocol fields not intended for sharing.
    let hint = match report["failure_reason"].as_str() {
        Some("invalid_status") => "请核对成功码和忙、离线规则，不把通用失败一律判为休眠。",
        Some("invalid_raw") => "原值命中排除列表，请核实设备在线和该型号的哨兵值定义。",
        Some("short_response") => "响应长度不足，核对 Report ID、读长度与完整报告偏移。",
        Some("transport_error") => "先排查系统错误码、接口和报文长度，勿放宽响应校验。",
        _ if report["reference_matches"] == false && report["decoded_read"] == true => {
            "读数偏离参考电量，请核对响应来源、偏移、倍率和取整。"
        }
        _ if report["failure_reason"].is_null() => "请核对接口选择、连接状态、访问权限和报告身份。",
        _ => report["revise"].as_str().unwrap_or_default(),
    };
    let output = if crate::profiles::transfer_modes(profile).0 == "output" && profile.protocol != "logitech_hidpp" {
        format!("\ntrial.wire 中 arm_input 表示预监听，output_interrupt 表示 WriteFile，output 表示默认发送路径。按 ok 和 win32_code 定位失败阶段。预监听失败时未发送，已用 interrupt 时勿重复盲试。\n{}", crate::profiles::OUTPUT_GUIDANCE)
    } else {
        String::new()
    };
    Ok(format!("请根据本次 BatteryTray 试读纠正协议。{hint}{output}\n仅用 BatteryTray 实机诊断，仅按目标型号官方只读查询证据修订，保留身份校验。不得遍历命令、自动唤醒或写配置。证据不足时说明还需什么。证据充分时只返回 protocol、match、request、response 组成的单个 JSON。产品字符串条件已省略，请提醒用户保留本地限定。未记录的输入不可猜测。\n{fields}"))
}

fn test_result(reading: &crate::protocol::Reading, reference: Option<u8>) -> Effect {
    let decoded = crate::analysis::decoded_reading(reading);
    let close = reading.percent.zip(reference).is_none_or(|(a, b)| a.abs_diff(b) <= 10);
    let line = match (decoded, reading.percent, reference) {
        (true, Some(n), Some(r)) if !close => format!("试读 {n}%，参考 {r}%，相差超过 10 个百分点。"),
        (true, Some(n), _) => format!(
            "试读 {n}%{}。请核对设备当前电量及在线状态。",
            if reading.status == ReadingStatus::Charging {
                "（充电中）"
            } else {
                ""
            }
        ),
        _ if !reading.message.is_empty() => reading.message.clone(),
        _ => reading.line(),
    };
    Effect::Tested { line, eligible: decoded && close, correction: None }
}

#[cfg(test)]
mod tests {
    use super::release::version_tuple;
    use super::*;
    use std::error::Error;

    fn release_asset(body: &str, tag: &str) -> Option<release::ReleaseAsset> {
        release::release_asset(&serde_json::from_str(body).ok()?, tag)
    }

    fn session(dir: &tempfile::TempDir) -> Session {
        Session::open("devices", None, ConfigStore::new(dir.path().to_owned()))
    }

    #[test]
    fn version_tuple_orders_releases() {
        assert!(version_tuple("0.7.1") > version_tuple("0.7.0"));
        assert!(version_tuple("0.10.0") > version_tuple("0.9.9"));
        assert_eq!(version_tuple("0.7.0"), version_tuple("0.7.0"));
    }

    #[test]
    fn release_asset_prefers_the_versioned_installer() {
        let body = r#"{
            "tag_name": "v0.8.0",
            "assets": [
                {"name": "notes.txt", "browser_download_url": "https://example/notes.txt"},
                {"name": "BatteryTray-0.8.0-x64.exe", "browser_download_url": "https://github.com/NingJuXOX/BatteryTray/releases/download/v0.8.0/BatteryTray-0.8.0-x64.exe", "digest": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "size": 12345}
            ]
        }"#;
        assert!(release_asset(body, "v0.8.0").is_some(), "valid release asset was rejected");
        let Some(asset) = release_asset(body, "v0.8.0") else {
            return;
        };
        assert!(asset.url.ends_with("/BatteryTray-0.8.0-x64.exe"));
        assert_eq!(asset.size, 12345);
    }

    #[test]
    fn release_asset_without_digest_or_size_cannot_feed_the_updater() {
        let digest = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let canonical = "https://github.com/NingJuXOX/BatteryTray/releases/download/v0.8.0/BatteryTray-0.8.0-x64.exe";
        let missing_digest =
            format!(r#"{{"assets":[{{"name":"BatteryTray-0.8.0-x64.exe","browser_download_url":"{canonical}","size":12345}}]}}"#);
        let missing_size = format!(
            r#"{{"assets":[{{"name":"BatteryTray-0.8.0-x64.exe","browser_download_url":"{canonical}","digest":"{digest}"}}]}}"#
        );
        let foreign = format!(
            r#"{{"assets":[{{"name":"BatteryTray-0.8.0-x64.exe","browser_download_url":"https://example.com/BatteryTray-0.8.0-x64.exe","digest":"{digest}","size":12345}}]}}"#
        );
        let zero_size = format!(
            r#"{{"assets":[{{"name":"BatteryTray-0.8.0-x64.exe","browser_download_url":"{canonical}","digest":"{digest}","size":0}}]}}"#
        );
        for body in [missing_digest, missing_size, foreign, zero_size] {
            assert!(release_asset(&body, "v0.8.0").is_none(), "unverifiable asset was accepted: {body}");
        }
    }

    #[test]
    fn unchanged_snapshot_expires_and_detects_clock_changes() -> crate::error::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = ConfigStore::new(dir.path().to_path_buf());
        store.update([("interval".into(), json!(60))])?;
        let snapshot = snapshot::Snapshot { sequence: 1, published_ms: 1000, readings: Vec::new() };
        snapshot::publish(dir.path(), &snapshot)?;
        let mut session = Session::open("devices", None, store);
        assert!(!session.state_at(181_000).stale);
        assert!(session.state_at(181_001).stale);
        assert!(!session.state_at(1000).stale);
        assert!(session.state_at(999).stale);
        assert!(!snapshot::fresh_at(i64::MIN, max_snapshot_age(1), i64::MAX));
        assert_eq!(max_snapshot_age(1).as_secs(), 90);
        Ok(())
    }

    #[test]
    fn external_navigation_refreshes_focus_and_is_consumed_once() -> crate::error::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = ConfigStore::new(dir.path().to_path_buf());
        store.update([("devices".into(), json!([{"key":"mouse","name":"Mouse","uid":1,"icon":"mouse"}]))])?;
        let mut session = Session::open("devices", None, store);
        let previous = session.state();
        assert!(Rc::ptr_eq(&session.state(), &previous));
        write_nav(dir.path(), "connect", Some("mouse"))?;
        let panel = session.state();
        assert_ne!(panel, previous);
        assert_eq!(panel.page, "connect");
        assert_eq!(panel.focus.as_deref(), Some("mouse"));
        assert!(panel
            .cards
            .iter()
            .any(|card| card.device.key == "mouse" && !card.device.json.is_empty()));
        assert!(Rc::ptr_eq(&session.state(), &panel));
        assert!(!dir.path().join(NAV_FILE).exists());
        let stamp = session.seen_nav + 1;
        std::fs::write(dir.path().join(NAV_FILE), json!({"page":"connect","focus":"","stamp":stamp}).to_string())?;
        assert!(session.state().focus.is_none());
        assert!(session.focus().is_none());
        Ok(())
    }

    #[test]
    fn uncollected_job_reserves_the_worker() -> std::result::Result<(), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let mut session = session(&dir);
        let (sender, receiver) = mpsc::channel();
        session.worker = Some(receiver);
        assert!(session.poll().is_none());
        sender.send(Ok(Effect::Tested { line: "done".into(), eligible: true, correction: None }))?;
        assert!(session.execute(Command::CheckUpdate).is_err());
        assert!(matches!(session.poll(), Some(Ok(Effect::Tested { eligible: true, .. }))));
        assert!(!session.busy() && session.poll().is_none());
        Ok(())
    }

    #[test]
    fn only_mutations_invalidate_cached_state() -> std::result::Result<(), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let mut session = session(&dir);
        let previous = session.state();
        assert!(matches!(session.execute(Command::Prompt(DeviceDraft::blank(20)))?, Effect::Prompt(_)));
        assert!(session.execute(Command::SetInterval(0)).is_err());
        assert!(Rc::ptr_eq(&previous, &session.state()));
        session.execute(Command::SetNotify(false))?;
        assert!(!session.state().notify);
        Ok(())
    }

    #[test]
    fn slug_matches_the_existing_editor() {
        assert_eq!(slug("Logitech Mouse"), "logitech_mouse");
        assert_eq!(slug("罗技"), "device");
        assert_eq!(slug("A--B"), "a_b");
    }

    #[test]
    fn merge_rejects_unknown_protocol_and_keeps_identity() {
        let seed = custom_profile("mouse", "鼠标", 3);
        let missing = r#"{"match":{"vid":1,"pid":2},"request":{"bytes_hex":"00 12"},"response":{"battery_offset":2}}"#;
        for protocol in ["hid_feature", "hid_output_input"] {
            let mut existing = seed.clone();
            existing.protocol = protocol.into();
            assert!(merge_protocol(&existing, missing).is_err_and(|e| e.contains("protocol")));
        }
        let rejected = merge_protocol(&seed, r#"{"protocol":"modbus"}"#);
        assert!(rejected.is_err(), "{rejected:?}");
        let bad_shape = merge_protocol(&seed, r#"{"match":[]}"#);
        assert!(bad_shape.is_err(), "{bad_shape:?}");
    }

    #[test]
    fn panel_joins_readings_by_key_with_null_notification_overrides() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut session = session(&dir);
        session.store.update([
            ("devices".into(), json!([{"key":"mouse","uid":1},{"key":"headset","uid":2}])),
            ("notify_devices".into(), Value::Null),
        ])?;
        let profile = custom_profile("headset", "Headset", 2);
        let reading = crate::protocol::Reading::new(&profile, Some(73), ReadingStatus::Charging, "");
        snapshot::publish(dir.path(), &snapshot::Snapshot { sequence: 1, published_ms: 1000, readings: vec![reading] })?;
        let panel = session.state_at(1000);
        assert!(panel.cards.iter().all(|c| c.device.notify && c.device.enabled));
        assert!(panel
            .cards
            .iter()
            .any(|c| c.device.key == "headset" && c.percent == Some(73) && c.status == ReadingStatus::Charging));
        assert!(panel.cards.iter().any(|c| c.device.key == "mouse" && c.percent.is_none()));
        Ok(())
    }

    #[test]
    fn typed_commands_update_only_the_selected_device() -> std::result::Result<(), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let mut session = session(&dir);
        let profiles = crate::profiles::sample_profiles();
        save_profiles(&session.store, &profiles)?;
        let mut draft = session.state().cards.first().ok_or("missing profile")?.device.clone();
        draft.name = "  Renamed  ".into();
        draft.low_percent = 37;
        draft.notify = false;
        let key = draft.key.clone();
        draft.show_in_tray = false;
        assert!(matches!(session.execute(Command::Save(draft))?, Effect::Saved));
        let panel = session.state();
        let saved = &panel.cards.first().ok_or("missing saved profile")?.device;
        assert_eq!(saved.key, key);
        assert_eq!(saved.name, "Renamed");
        assert_eq!(saved.low_percent, 37);
        assert!(!saved.notify && !saved.show_in_tray);
        assert_eq!(panel.cards.len(), profiles.len());
        assert!(session.execute(Command::Scan { vid: 0, pid: 1, request_id: 1 }).is_err());
        assert!(session.execute(Command::Scan { vid: 1, pid: 0, request_id: 2 }).is_err());
        assert!(!session.busy());
        Ok(())
    }

    #[test]
    fn worker_delivers_typed_update_without_network() -> std::result::Result<(), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let mut session = session(&dir);
        assert!(matches!(session.execute(Command::CheckUpdate)?, Effect::Started));
        let result = session
            .worker
            .as_ref()
            .ok_or("no worker")?
            .recv_timeout(Duration::from_secs(5))??;
        assert!(matches!(result, Effect::Update(info) if info.asset.is_none() && info.hint == "离线测试"));
        Ok(())
    }

    #[test]
    fn prompt_uses_selected_candidate_before_protocol_is_pasted() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temporary = crate::test_support::temp_dir()?;
        let mut session = Session::open("connect", None, ConfigStore::new(temporary.path().to_path_buf()));
        let mut draft = DeviceDraft::blank(20);
        draft.name = "Selected mouse".to_owned();
        draft.seed_json = serde_json::json!({"match":{"vid":2821,"pid":6934,"interface_number":2}}).to_string();
        draft.evidence = "passive feature response".to_owned();
        let effect = session.execute(Command::Prompt(draft))?;
        let Effect::Prompt(prompt) = effect else {
            return Err("missing prompt".into());
        };
        assert!(prompt.contains("VID=0x0B05, PID=0x1B16"));
        assert!(prompt.contains("passive feature response"));
        assert!(prompt.contains("向导推荐接口 MI=2"));
        assert!(prompt.contains("/view/6934/manifest.json"));
        Ok(())
    }

    #[test]
    fn reuse_requires_new_trial_and_preserves_local_identity() -> std::result::Result<(), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let mut session = session(&dir);
        let p = crate::profiles::sample_profiles().remove(0);
        save_profiles(&session.store, std::slice::from_ref(&p))?;
        let mut target = p.clone();
        target.match_.pid += 1;
        target.match_.feature_len = 91;
        let candidate = CandidateState { seed_json: protocol_document(&target)?.to_string(), ..Default::default() };
        let mut draft = DeviceDraft::from_profile(&p, true, true);
        draft.begin_alternate(Some(&candidate))?;
        assert!(session.execute(Command::Save(draft.clone())).is_err());
        assert!(matches!(session.preview(&draft, true)?, TestPlan::Confirm(_)));
        session.tested = Some(validated_profile(&load_profiles(&session.store), &draft)?);
        session.execute(Command::Save(draft))?;
        let devices = load_profiles(&session.store);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].key, p.key);
        assert_eq!(devices[0].match_, p.match_);
        assert_eq!(devices[0].alternate()?.ok_or("alternate missing")?.match_, target.match_);
        assert!(protocol_document(&devices[0])?.get("alternate_protocol").is_none());
        let mut draft = DeviceDraft::from_profile(&devices[0], true, true);
        draft.begin_alternate(None)?;
        draft.prefer_alternate = true;
        session.tested = Some(validated_profile(&devices, &draft)?);
        session.execute(Command::Save(draft))?;
        let devices = load_profiles(&session.store);
        assert_eq!(devices[0].match_, target.match_);
        assert_eq!(devices[0].alternate()?.ok_or("original missing")?.match_, p.match_);
        let mut unlink = DeviceDraft::from_profile(&devices[0], true, true);
        unlink.remove_alternate = true;
        session.execute(Command::Save(unlink))?;
        assert!(load_profiles(&session.store)[0].alternate_protocol.is_none());
        Ok(())
    }

    #[test]
    fn output_correction_includes_transport_and_evidence_without_local_identifiers() -> std::result::Result<(), String> {
        let mut p = crate::profiles::sample_profiles().remove(0);
        p.protocol = "hid_output_input".into();
        p.request.output_method = "interrupt".into();
        p.request.input_before_output = true;
        let mut reading = crate::protocol::Reading::new(&p, None, ReadingStatus::Error, "private path");
        reading.detail.insert("win32_code".into(), 31.into());
        reading.detail.insert("failure_reason".into(), "transport_error".into());
        let evidence =
            json!({"wire":[{"operation":"arm_input","ok":true},{"operation":"output_interrupt","ok":false,"win32_code":31}]});
        let text = correction_prompt(&p, &reading, None, &evidence)?;
        assert!(text.contains(crate::profiles::OUTPUT_GUIDANCE) && !text.contains("private path"));
        let fields: Value = serde_json::from_str(text.lines().last().unwrap_or_default()).map_err(|e| e.to_string())?;
        assert_eq!(fields["trial"], evidence);
        assert_eq!(fields["protocol_json"]["request"]["output_method"], "interrupt");
        assert_eq!(fields["protocol_json"]["request"]["input_before_output"], true);
        assert_eq!(fields["win32_code"], 31);
        Ok(())
    }

    #[test]
    fn correction_reports_reference_mismatch_and_excludes_local_identifiers() -> std::result::Result<(), String> {
        let mut p = crate::profiles::sample_profiles().remove(0);
        p.match_.product_contains = "private serial".into();
        let mut reading = crate::protocol::Reading::new(&p, Some(2), ReadingStatus::Ok, "private device path");
        reading.detail.insert("raw".into(), "unrelated input".into());
        let text = correction_prompt(&p, &reading, Some(75), &json!({"wire":[{"hex":"01 02 03"}]}))?;
        assert!(text.contains("参考电量") && text.contains("01 02 03") && text.contains("75"));
        assert!(!text.contains("private") && !text.contains("unrelated"));
        Ok(())
    }

    #[test]
    fn references_cache_and_confirmation_gate_enabled_saves() -> std::result::Result<(), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let mut session = session(&dir);
        let p = crate::profiles::sample_profiles().remove(0);
        let mut draft = DeviceDraft::from_profile(&p, true, true);
        draft.key.clear();
        draft.reference = "101".into();
        assert!(session.preview(&draft, true).is_err());
        draft.reference = "75".into();
        assert!(matches!(session.preview(&draft, true)?, TestPlan::Confirm(_)));
        assert!(session
            .execute(Command::Test { draft: draft.clone(), confirmed: false })
            .is_err());
        assert!(session.execute(Command::Save(draft.clone())).is_err());
        assert!(!session.store.path().exists());
        let mut r = crate::protocol::Reading::new(&p, Some(65), ReadingStatus::Charging, "");
        assert!(matches!(test_result(&r, Some(75)), Effect::Tested { eligible: true, .. }));
        assert!(matches!(test_result(&r, Some(76)), Effect::Tested { eligible: false, .. }));
        r.detail.insert("cached".into(), true.into());
        assert!(matches!(test_result(&r, None), Effect::Tested { eligible: false, .. }));
        draft.enabled = false;
        session.execute(Command::Save(draft))?;
        let saved = load_profiles(&session.store);
        assert!(!saved[0].enabled);
        let mut enable = DeviceDraft::from_profile(&saved[0], true, true);
        enable.enabled = true;
        assert!(matches!(session.preview(&enable, true)?, TestPlan::Confirm(_)));
        assert!(session.execute(Command::Save(enable.clone())).is_err());
        let tested = validated_profile(&saved, &enable)?;
        let (tx, rx) = mpsc::channel();
        session.pending_test = Some(tested);
        session.worker = Some(rx);
        tx.send(Ok(Effect::Tested { line: "75%".into(), eligible: true, correction: None }))?;
        assert!(matches!(session.poll(), Some(Ok(Effect::Tested { eligible: true, .. }))));
        assert!(matches!(session.execute(Command::Save(enable))?, Effect::Saved));
        assert!(load_profiles(&session.store)[0].enabled);
        Ok(())
    }
}
