//! Studio operations for the Direct2D window.
//!
//! `run` opens that window. Device, tray, and snapshot work stays here.

use crate::battery::BatteryReader;
use crate::config::{clamp_interval, clamp_low_percent, ConfigStore, CONFIG_INTERVAL_MAX, CONFIG_INTERVAL_MIN};
use crate::error::Result;
use crate::platform::hid::WindowsHidBackend;
use crate::platform::sync::{NamedMutex, PANEL_MUTEX_NAME};
use crate::platform::system::{self, AutostartState};
use crate::profiles::{
    custom_profile, load_profiles, make_ai_prompt_for, normalize_profile, protocol_document, save_profiles, validate_profile,
    DeviceProfile, ICON_KINDS, MAX_PROFILES, SUPPORTED_PROTOCOLS,
};
use crate::protocol::ReadingStatus;
use crate::snapshot;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NAV_FILE: &str = "ui.nav";

struct Jobs {
    next: u64,
    running: bool,
    finished: HashMap<u64, Value>,
}

enum JobKind {
    Catalog,
    Candidates,
    Scan {
        vid: u16,
        pid: u16,
        mi: Option<i16>,
        passive_ms: u32,
    },
    Test {
        profile: Box<DeviceProfile>,
    },
    Update,
    DownloadUpdate {
        url: String,
        tag: String,
    },
}

struct Host {
    store: ConfigStore,
    proof: Option<String>,
    jobs: Arc<Mutex<Jobs>>,
    seen_nav: u64,
    page: String,
    focus: Option<String>,
    hwnd: isize,
    /// 开机自启的真实状态和读到它的时刻。COM 建 ShellLink、开注册表、
    /// 读 .lnk 一次要几毫秒，而结果几乎不动；设置之后会显式清掉。
    autostart: Option<(AutostartState, Instant)>,
    /// Bumped by every mutation that can change the reported state.
    revision: u64,
    /// Last payload handed to the window, plus the inputs it was built from.
    state_cache: Option<StateCache>,
}

/// What `state_value` is allowed to reuse its previous answer for: the three
/// files it reads and the mutation counter. Everything else it reports (page,
/// focus, config values) follows from those.
#[derive(Clone, Copy, PartialEq, Eq)]
struct StateKey {
    config: (u128, u64),
    snapshot: (u128, u64),
    revision: u64,
}

struct StateCache {
    key: StateKey,
    value: Value,
}

#[derive(Deserialize)]
struct Call {
    op: String,
    #[serde(flatten)]
    args: Map<String, Value>,
}

/// Native studio session. The window calls `call`; it does not talk to WebView.
pub(crate) struct Session {
    host: Host,
}

impl Session {
    pub(crate) fn open(page: &str, focus: Option<String>, store: ConfigStore) -> Self {
        Self {
            host: Host {
                store,
                proof: None,
                jobs: Arc::new(Mutex::new(Jobs { next: 1, running: false, finished: HashMap::new() })),
                seen_nav: 0,
                page: normalize_page(page).to_owned(),
                focus,
                hwnd: 0,
                autostart: None,
                revision: 0,
                state_cache: None,
            },
        }
    }

    /// Records that something the window is told about changed, so the next
    /// `state` call rebuilds instead of replaying the cached payload.
    fn touch(host: &mut Host) {
        host.revision = host.revision.wrapping_add(1);
        host.state_cache = None;
    }

    pub(crate) fn set_hwnd(&mut self, hwnd: isize) {
        self.host.hwnd = hwnd;
    }

    pub(crate) fn call(&mut self, op: &str, args: Map<String, Value>) -> Value {
        let value = dispatch(&mut self.host, Call { op: op.to_owned(), args });
        if mutates_state(op) {
            Self::touch(&mut self.host);
        }
        value
    }

    pub(crate) fn state(&mut self) -> Value {
        state_value(&mut self.host)
    }

    pub(crate) fn page(&self) -> &str {
        &self.host.page
    }

    pub(crate) fn set_page(&mut self, page: &str) {
        self.host.page = normalize_page(page).to_owned();
        Self::touch(&mut self.host);
    }

    pub(crate) fn focus(&self) -> Option<&str> {
        self.host.focus.as_deref()
    }

    pub(crate) fn set_focus(&mut self, focus: Option<String>) {
        if self.host.focus == focus {
            return;
        }
        self.host.focus = focus;
        Self::touch(&mut self.host);
    }

    pub(crate) fn directory(&self) -> &Path {
        self.host.store.directory()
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

fn dispatch(host: &mut Host, call: Call) -> Value {
    match call.op.as_str() {
        "boot" | "state" => json!({"ok": true, "state": state_value(host)}),
        "refresh" => refresh(host),
        "set_interval" => set_interval(host, &call.args),
        "set_low" => set_global_low(host, &call.args),
        "autostart" => set_autostart(host, &call.args),
        "set_notify" => set_notify(host, &call.args),
        "set_device_notify" => set_device_notify(host, &call.args),
        "check_update" => check_update(host),
        "download_update" => download_update(host, &call.args),
        "open" => open_target(&call.args),
        "caption" => json!({"ok": true}),
        "patch" => patch_device(host, &call.args),
        "delete" => delete_device(host, &call.args),
        "check" => check_device(host, &call.args),
        "prompt" => prompt_for(host, &call.args),
        "save" => save_device(host, &call.args),
        "pick_icon" => pick_icon_call(),
        "catalog" => spawn_job(host, JobKind::Catalog),
        "candidates" => spawn_job(host, JobKind::Candidates),
        "scan" => spawn_scan(host, &call.args),
        "test" => spawn_test(host, &call.args),
        "job" => poll_job(host, &call.args),
        _ => fail("不认识的操作。"),
    }
}

/// Operations that can change what `state` reports. Pure reads are excluded so
/// a polling window does not invalidate its own cache.
fn mutates_state(op: &str) -> bool {
    !matches!(op, "boot" | "state" | "job" | "caption" | "prompt" | "pick_icon")
}

fn state_value(host: &mut Host) -> Value {
    let nav = take_nav(host);
    let key = StateKey {
        config: crate::config::file_signature(&host.store.path()),
        snapshot: crate::config::file_signature(&snapshot::path(host.store.directory())),
        revision: host.revision,
    };
    if let Some(cache) = host.state_cache.as_ref() {
        if cache.key == key {
            // Nothing the window can see changed since the last poll: hand back
            // the same payload instead of rebuilding a few dozen JSON objects.
            let mut value = cache.value.clone();
            attach_nav(&mut value, nav);
            return value;
        }
    }
    let value = build_state(host, nav);
    host.state_cache = Some(StateCache { key, value: value.clone() });
    value
}

fn attach_nav(value: &mut Value, nav: Option<Value>) {
    if let (Some(nav), Some(object)) = (nav, value.as_object_mut()) {
        object.insert("nav".to_owned(), nav);
    }
}

fn build_state(host: &mut Host, nav: Option<Value>) -> Value {
    let profiles = load_profiles(&host.store);
    // One read serves both settings: the store clones its whole map on every
    // load, and this runs on each 1.5 second poll from the window.
    let config = host.store.load();
    let interval = clamp_interval(config.get("interval"));
    let low_percent = clamp_low_percent(config.get("low_percent"));
    let snapshot = snapshot::load(host.store.directory());
    let max_age = Duration::from_secs(u64::from(interval).saturating_mul(3).max(90));
    let stale = snapshot
        .as_ref()
        .map(|item| !snapshot::is_fresh(item, max_age))
        .unwrap_or(false);
    let autostart = autostart_name(cached_autostart(host));
    let focus = host.focus.clone().unwrap_or_default();
    let mut body = json!({
        "page": host.page,
        "focus": focus,
        "version": env!("CARGO_PKG_VERSION"),
        "summary": system::ABOUT_SUMMARY,
        "project": system::PROJECT_URL,
        "log_path": host.store.directory().join(crate::log::LOG_FILE).display().to_string(),
        "interval": interval,
        "low_percent": low_percent,
        "autostart": autostart,
        "notify": config.get("notify").and_then(Value::as_bool).unwrap_or(true),
        "notify_devices": config.get("notify_devices").cloned().unwrap_or(Value::Null),
        "icons": ICON_KINDS,
        "max_profiles": MAX_PROFILES,
        "sequence": snapshot.as_ref().map(|item| item.sequence).unwrap_or(0),
        "published_ms": snapshot.as_ref().map(|item| item.published_ms).unwrap_or(0),
        "stale": stale,
        "snapshot_missing": snapshot.is_none(),
        // 只有正在编辑的那台设备需要可读的协议 JSON；给每台都重新序列化一遍，
        // 每 1.5 秒就是几十份全新的字符串，而没人读。
        "profiles": profiles
            .iter()
            .map(|profile| profile_value(profile, profile.key == focus))
            .collect::<Vec<_>>(),
        "readings": snapshot.map(|item| item.readings).unwrap_or_default(),
    });
    attach_nav(&mut body, nav);
    body
}

fn autostart_name(state: AutostartState) -> &'static str {
    match state {
        AutostartState::Enabled => "enabled",
        AutostartState::Disabled => "disabled",
        AutostartState::Mismatch => "mismatch",
    }
}

fn profile_value(profile: &DeviceProfile, with_protocol: bool) -> Value {
    let mut value = match profile.to_value() {
        Ok(value) => value,
        Err(error) => {
            return json!({"key": profile.key, "name": profile.name, "error": error.to_string()});
        }
    };
    if !with_protocol {
        return value;
    }
    if let (Some(object), Ok(document)) = (value.as_object_mut(), protocol_document(profile)) {
        let pretty = serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_owned());
        object.insert("protocol_json".to_owned(), Value::String(pretty));
    }
    value
}

/// 开机自启状态，带一个短缓存。
///
/// `autostart_state` 每问一次都要建 COM 对象、开注册表、解析 .lnk，
/// 而窗口在面板打开时每 1.5 秒问一次，结果却几乎永远不变。
fn cached_autostart(host: &mut Host) -> AutostartState {
    const TTL: Duration = Duration::from_secs(30);
    if let Some((state, at)) = host.autostart {
        if at.elapsed() < TTL {
            return state;
        }
    }
    let state = system::autostart_state();
    host.autostart = Some((state, Instant::now()));
    state
}

fn take_nav(host: &mut Host) -> Option<Value> {
    let path = host.store.directory().join(NAV_FILE);
    // 绝大多数轮询根本没有跳转请求，先看签名就不必付一次注定失败的 open。
    if crate::config::file_signature(&path).1 == 0 {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let stamp = value.get("stamp")?.as_u64()?;
    if stamp <= host.seen_nav {
        return None;
    }
    host.seen_nav = stamp;
    if let Err(error) = fs::remove_file(&path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            crate::diag_err!("清理界面跳转文件失败：{error}");
        }
    }
    let page = value.get("page").and_then(Value::as_str).unwrap_or("devices");
    host.page = normalize_page(page).to_owned();
    let focus = value.get("focus").and_then(Value::as_str).unwrap_or("");
    if !focus.is_empty() {
        host.focus = Some(focus.to_owned());
    }
    Some(json!({"page": host.page, "focus": host.focus.clone().unwrap_or_default()}))
}

fn refresh(host: &Host) -> Value {
    match snapshot::request(host.store.directory()) {
        Ok(()) => json!({"ok": true, "message": "已请求托盘刷新。"}),
        Err(error) => fail(format!("请求刷新失败：{error}")),
    }
}

fn set_interval(host: &mut Host, args: &Map<String, Value>) -> Value {
    let Some(seconds) = arg_u64(args, "seconds") else {
        return fail("缺少间隔。");
    };
    let seconds = u32::try_from(seconds).unwrap_or(u32::MAX);
    // 界面上是自己的输入框，这里只做范围检查，具体夹取交给 store。
    if !(CONFIG_INTERVAL_MIN..=CONFIG_INTERVAL_MAX).contains(&seconds) {
        return fail(format!("间隔要在 {} 到 {} 秒之间。", CONFIG_INTERVAL_MIN, CONFIG_INTERVAL_MAX));
    }
    match host.store.set_interval(seconds) {
        Ok(value) => ok_state(host, &format!("间隔已改为 {value} 秒。")),
        Err(error) => fail(format!("保存失败：{error}")),
    }
}

fn set_global_low(host: &mut Host, args: &Map<String, Value>) -> Value {
    let Some(percent) = arg_u64(args, "percent") else {
        return fail("缺少百分比。");
    };
    let percent = u8::try_from(percent.min(100)).unwrap_or(100);
    match host.store.set_low_percent(percent) {
        Ok(value) => ok_state(host, &format!("全局低电量已改为 {value}%。")),
        Err(error) => fail(format!("保存失败：{error}")),
    }
}

fn set_autostart(host: &mut Host, args: &Map<String, Value>) -> Value {
    let Some(enabled) = arg_bool(args, "enabled") else {
        return fail("缺少开关状态。");
    };
    match system::set_autostart(enabled) {
        Ok(message) => {
            host.autostart = None;
            ok_state(host, &message)
        }
        Err(error) => fail(format!("自启设置失败：{error}")),
    }
}

fn set_notify(host: &mut Host, args: &Map<String, Value>) -> Value {
    let Some(enabled) = arg_bool(args, "enabled") else {
        return fail("缺少开关状态。");
    };
    let mut config = host.store.load();
    config.insert("notify".to_owned(), Value::from(enabled));
    match host.store.save(config) {
        Ok(()) => ok_state(host, if enabled { "通知已开启。" } else { "通知已关闭。" }),
        Err(error) => fail(format!("保存失败：{error}")),
    }
}

fn set_device_notify(host: &mut Host, args: &Map<String, Value>) -> Value {
    let key = arg_str(args, "key");
    let Some(enabled) = arg_bool(args, "enabled") else {
        return fail("缺少开关状态。");
    };
    if key.is_empty() {
        return fail("缺少设备键。");
    }
    let mut config = host.store.load();
    let mut map = config
        .get("notify_devices")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    map.insert(key, Value::from(enabled));
    config.insert("notify_devices".to_owned(), Value::from(map));
    match host.store.save(config) {
        Ok(()) => ok_state(host, "设备通知已更新。"),
        Err(error) => fail(format!("保存失败：{error}")),
    }
}

/// Asks GitHub for the newest BatteryTray release and compares it with the
/// running version. curl.exe ships with Windows, so no new dependency is
/// pulled in for one request per button press.
fn check_update(host: &Host) -> Value {
    spawn_job(host, JobKind::Update)
}

fn update_result() -> Value {
    let current = env!("CARGO_PKG_VERSION");
    let Some(release) = fetch_latest_release() else {
        return fail("检查更新失败：没读到 release 信息（检查网络）。");
    };
    let tag = release.tag;
    if version_tuple(tag.trim_start_matches('v')) > version_tuple(current) {
        json!({
            "ok": true,
            "hint": format!("发现新版本 {tag}，当前 {current}。"),
            "new": true,
            "tag": tag,
            "asset": release.asset.unwrap_or_else(|| download_url(&tag)),
            "body": release.body,
        })
    } else {
        json!({
            "ok": true,
            "hint": format!("已是最新版本 {current}。"),
            "new": false,
        })
    }
}

/// Downloads the release asset for a tag to the temp directory and verifies
/// that something executable-sized landed there.
fn download_update(host: &Host, args: &Map<String, Value>) -> Value {
    let url = arg_str(args, "url");
    let tag = arg_str(args, "tag");
    if tag.is_empty() || !url.starts_with("https://") || !url.contains("/releases/download/") {
        return fail("下载地址无效。");
    }
    spawn_job(host, JobKind::DownloadUpdate { url, tag })
}

/// Candidate download URLs for one asset: the canonical github.com URL plus
/// mirrors that work on slow networks. Path mirrors substitute the host;
/// proxy mirrors prepend the full github URL.
fn download_candidates(url: &str) -> Vec<String> {
    let mut urls = vec![url.to_owned()];
    let Some(rest) = url.strip_prefix("https://github.com/") else {
        return urls;
    };
    urls.push(format!("https://kkgithub.com/{rest}"));
    urls.push(format!("https://githubfast.com/{rest}"));
    urls.push(format!("https://ghfast.top/{url}"));
    urls.push(format!("https://gh-proxy.com/{url}"));
    urls
}

/// Measures throughput of one candidate with a short ranged fetch. Bytes that
/// land before the deadline count; a dead mirror scores 0.
fn probe_speed(url: &str) -> f64 {
    use std::os::windows::process::CommandExt;
    use std::time::Instant;
    const NO_WINDOW: u32 = 0x0800_0000;
    let probe = std::env::temp_dir().join("BatteryTray-speedprobe.tmp");
    let probe_text = probe.display().to_string();
    let started = Instant::now();
    let _probed = std::process::Command::new("curl.exe")
        .args(["-L", "-s", "--max-time", "5", "-r", "0-262143", "-o", &probe_text, url])
        .creation_flags(NO_WINDOW)
        .status()
        .is_ok();
    let bytes = fs::metadata(&probe).map(|meta| meta.len()).unwrap_or(0);
    let _removed = fs::remove_file(&probe).is_ok();
    let elapsed = started.elapsed().as_secs_f64();
    if bytes == 0 || elapsed <= 0.0 {
        return 0.0;
    }
    bytes as f64 / elapsed
}

/// Full download of one candidate. `--speed-limit/--speed-time` abort the
/// transfer when it crawls below 20 KiB/s for 15 s, so a slow mirror is
/// abandoned instead of stalling for the whole max-time budget.
fn download_asset(url: &str, path_text: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("curl.exe")
        .args([
            "-L",
            "-s",
            "--max-time",
            "300",
            "--speed-limit",
            "20480",
            "--speed-time",
            "15",
            "-o",
            path_text,
            url,
        ])
        .creation_flags(NO_WINDOW)
        .output();
    let Ok(output) = output else {
        return false;
    };
    output.status.success()
}

fn download_update_result(url: &str, tag: &str) -> Value {
    let version = tag.trim_start_matches('v');
    let path = std::env::temp_dir().join(format!("BatteryTray-{version}-x64.exe"));
    let path_text = path.display().to_string();
    // Probe all candidates in parallel, then download fastest first; any
    // failed attempt falls through to the next candidate.
    let mut scored: Vec<(f64, String)> = download_candidates(url)
        .into_iter()
        .filter_map(|candidate| std::thread::spawn(move || (probe_speed(&candidate), candidate)).join().ok())
        .collect();
    scored.sort_by(|left, right| right.0.total_cmp(&left.0));
    for (_, candidate) in scored {
        if !download_asset(&candidate, &path_text) {
            continue;
        }
        let length = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if length >= 1_000_000 {
            return json!({
                "ok": true,
                "path": path_text,
                "message": "下载完成，正在准备替换。",
            });
        }
    }
    fail("下载新版本失败：所有镜像都太慢或不可用，请检查网络后重试。")
}

fn version_tuple(text: &str) -> (u64, u64, u64) {
    let mut parts = [0u64; 3];
    for (index, item) in text.split('.').take(3).enumerate() {
        parts[index] = item.trim().parse::<u64>().unwrap_or(0);
    }
    (parts[0], parts[1], parts[2])
}

/// Tries the REST API first; when it is rate-limited or unreachable the
/// tags feed on github.com (not behind the API rate limit) answers instead.
struct LatestRelease {
    tag: String,
    asset: Option<String>,
    body: String,
}

fn release_asset(body: &str, tag: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(body).ok()?;
    let wanted = format!("BatteryTray-{}-x64.exe", tag.trim_start_matches('v'));
    let assets = value.get("assets")?.as_array()?;
    for asset in assets {
        let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
        let url = asset.get("browser_download_url").and_then(Value::as_str).unwrap_or("");
        if name.eq_ignore_ascii_case(&wanted) && !url.is_empty() {
            return Some(url.to_owned());
        }
    }
    assets.iter().find_map(|asset| {
        let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
        let url = asset.get("browser_download_url").and_then(Value::as_str).unwrap_or("");
        (name.to_ascii_lowercase().ends_with(".exe") && !url.is_empty()).then(|| url.to_owned())
    })
}

fn download_url(tag: &str) -> String {
    format!(
        "https://github.com/NingJuXOX/BatteryTray/releases/download/{tag}/BatteryTray-{}-x64.exe",
        tag.trim_start_matches('v')
    )
}

fn fetch_latest_release() -> Option<LatestRelease> {
    let body = curl_output("https://api.github.com/repos/NingJuXOX/BatteryTray/releases/latest");
    if let Some(body) = body {
        let parsed = serde_json::from_str::<Value>(&body).ok();
        if let Some(tag) = parsed
            .as_ref()
            .and_then(|value| value.get("tag_name"))
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            let asset = release_asset(&body, &tag);
            let body = parsed
                .as_ref()
                .and_then(|value| value.get("body"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            return Some(LatestRelease { tag, asset, body });
        }
    }
    for base in ["https://github.com", "https://kkgithub.com", "https://githubfast.com"] {
        let Some(feed) = curl_output(&format!("{base}/NingJuXOX/BatteryTray/tags.atom")) else {
            continue;
        };
        if let Some(title) = feed_tag(&feed) {
            return Some(LatestRelease { tag: title, asset: None, body: String::new() });
        }
    }
    None
}

/// Reads the first entry title from a tags feed; titles read like
/// "BatteryTray v0.7.0", so the tag is the last word.
fn feed_tag(feed: &str) -> Option<String> {
    let start = feed.find("<entry>")? + "<entry>".len();
    let title_start = feed[start..].find("<title>")? + "<title>".len();
    let title_end = feed[title_start..].find("</title>")?;
    let title = feed[title_start..title_start + title_end]
        .trim()
        .rsplit_once(' ')
        .map(|(_, tail)| tail)
        .unwrap_or_default()
        .to_owned();
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

fn curl_output(url: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("curl.exe")
        .args(["-s", "--max-time", "8", url])
        .creation_flags(NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn open_target(args: &Map<String, Value>) -> Value {
    let target = arg_str(args, "target");
    let url = if target == "project" {
        system::PROJECT_URL.to_owned()
    } else if target == "log" {
        ConfigStore::from_env()
            .directory()
            .join(crate::log::LOG_FILE)
            .display()
            .to_string()
    } else if target == "release" {
        "https://github.com/NingJuXOX/BatteryTray/releases/latest".to_owned()
    } else {
        return fail("不能打开这个目标。");
    };
    match system::open_url(&url) {
        Ok(()) => json!({"ok": true}),
        Err(error) => fail(format!("打开失败：{error}")),
    }
}

fn patch_device(host: &mut Host, args: &Map<String, Value>) -> Value {
    let key = arg_str(args, "key");
    if key.is_empty() {
        return fail("缺少设备。");
    }
    let mut profiles = load_profiles(&host.store);
    let Some(profile) = profiles.iter_mut().find(|item| item.key == key) else {
        return fail("没有这台设备。");
    };
    if let Some(enabled) = arg_bool(args, "enabled") {
        profile.enabled = enabled;
    }
    if let Some(show) = arg_bool(args, "show_in_tray") {
        profile.show_in_tray = show;
    }
    match save_profiles(&host.store, &profiles) {
        Ok(_) => ok_state(host, "已更新。"),
        Err(error) => fail(format!("保存失败：{error}")),
    }
}

fn delete_device(host: &mut Host, args: &Map<String, Value>) -> Value {
    let key = arg_str(args, "key");
    let mut profiles = load_profiles(&host.store);
    if profiles.len() <= 1 {
        return fail("至少需要保留一台设备。");
    }
    let before = profiles.len();
    profiles.retain(|item| item.key != key);
    if profiles.len() == before {
        return fail("没有这台设备。");
    }
    match save_profiles(&host.store, &profiles) {
        Ok(_) => {
            if host.focus.as_deref() == Some(key.as_str()) {
                host.focus = None;
            }
            ok_state(host, "已删除。")
        }
        Err(error) => fail(format!("删除失败：{error}")),
    }
}

fn check_device(host: &Host, args: &Map<String, Value>) -> Value {
    let profile = match compose(host, args) {
        Ok(profile) => profile,
        Err(error) => return fail(error),
    };
    let errors = validate_profile(&profile);
    if errors.is_empty() {
        json!({"ok": true, "message": "协议结构可以用。"})
    } else {
        fail(errors.join("\n"))
    }
}

fn prompt_for(host: &Host, args: &Map<String, Value>) -> Value {
    let profile = match compose(host, args) {
        Ok(profile) => profile,
        Err(_) => {
            let name = arg_str(args, "name");
            let name = if name.is_empty() { "新设备".to_owned() } else { name };
            custom_profile("new_device", &name, 1)
        }
    };
    let evidence = arg_str(args, "evidence");
    let expected = arg_str(args, "expected");
    let driver = arg_str(args, "driver");
    let text = make_ai_prompt_for(&profile, &evidence, &expected, &driver);
    json!({"ok": true, "text": text})
}

fn save_device(host: &mut Host, args: &Map<String, Value>) -> Value {
    let profile = match compose(host, args) {
        Ok(profile) => profile,
        Err(error) => {
            crate::diag_warn!("保存未落盘：{error}");
            return fail(error);
        }
    };
    let mut profiles = load_profiles(&host.store);
    let errors = validate_profile(&profile);
    if !errors.is_empty() {
        crate::diag_warn!("保存未落盘：{}: {errors:?}", profile.key);
        return fail(errors.join("\n"));
    }
    if let Some(slot) = profiles.iter_mut().find(|item| item.key == profile.key) {
        *slot = profile.clone();
    } else if profiles.len() >= MAX_PROFILES {
        return fail(format!("最多支持 {MAX_PROFILES} 台设备。"));
    } else {
        profiles.push(profile.clone());
    }
    match save_profiles(&host.store, &profiles) {
        Ok(_) => {
            crate::diag!("saved {}", profile.key);
            let notify = arg_bool(args, "notify").unwrap_or(true);
            let mut config = host.store.load();
            let mut map = config
                .get("notify_devices")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            map.insert(profile.key.clone(), Value::from(notify));
            config.insert("notify_devices".to_owned(), Value::from(map));
            drop(host.store.save(config));
            host.focus = Some(profile.key.clone());
            let mut value = ok_state(host, "已保存。托盘下一次刷新会用到。");
            value
                .as_object_mut()
                .map(|map| map.insert("saved".to_owned(), Value::from(true)));
            value
        }
        Err(error) => fail(format!("保存失败：{error}")),
    }
}

fn compose(host: &Host, args: &Map<String, Value>) -> std::result::Result<DeviceProfile, String> {
    let profiles = load_profiles(&host.store);
    let key = arg_str(args, "key");
    let json_text = arg_str(args, "json");
    let mut name = arg_str(args, "name");
    if name.is_empty() {
        name = serde_json::from_str::<Value>(&json_text)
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
            let (new_key, uid) = allocate_identity(&profiles, &name);
            custom_profile(&new_key, &name, uid)
        };
        merge_protocol(&seed, &json_text)?
    };
    profile.name = name;
    profile.icon = accept_icon(&arg_str(args, "icon"), &profile)?;
    if profile.icon == "custom" {
        let picked = arg_str(args, "icon_path");
        if !picked.is_empty() {
            crate::icon::validate_image_file(Path::new(&picked)).map_err(|error| error.to_string())?;
            profile.icon_path = picked;
        }
    } else {
        profile.icon_path.clear();
    }
    let tray_requested = arg_str(args, "tray_icon");
    if !tray_requested.is_empty() {
        profile.tray_icon = accept_icon(&tray_requested, &profile)?;
    }
    if profile.tray_icon == "custom" {
        let picked = arg_str(args, "tray_icon_path");
        if !picked.is_empty() {
            crate::icon::validate_image_file(Path::new(&picked)).map_err(|error| error.to_string())?;
            profile.tray_icon_path = picked;
        }
    } else if !profile.tray_icon.is_empty() {
        profile.tray_icon_path.clear();
    }
    if let Some(enabled) = arg_bool(args, "enabled") {
        profile.enabled = enabled;
    }
    if let Some(show) = arg_bool(args, "show_in_tray") {
        profile.show_in_tray = show;
    }
    if let Some(low) = arg_u64(args, "low_percent") {
        profile.low_percent = u8::try_from(low.min(100)).unwrap_or(100);
    }
    Ok(profile)
}

fn pick_icon_call() -> Value {
    match pick_icon_path() {
        Ok(Some(path)) => json!({"ok": true, "path": path}),
        Ok(None) => json!({"ok": true}),
        Err(error) => fail(format!("无法选择图片：{error}")),
    }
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
    let mut key = slug(name);
    let base = key.clone();
    let mut suffix = 2u32;
    while profiles.iter().any(|item| item.key == key) {
        key = format!("{base}_{suffix}");
        suffix = suffix.saturating_add(1);
        if suffix == u32::MAX {
            break;
        }
    }
    let uid = profiles
        .iter()
        .map(|item| item.uid)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1);
    (key, uid)
}

fn slug(name: &str) -> String {
    let mut key = String::new();
    let mut separator = false;
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            key.push(ch);
            separator = false;
        } else if !key.is_empty() && !separator {
            key.push('_');
            separator = true;
        }
    }
    let key = key.trim_matches('_').to_owned();
    if key.is_empty() {
        "device".to_owned()
    } else {
        key
    }
}

fn merge_protocol(seed: &DeviceProfile, text: &str) -> std::result::Result<DeviceProfile, String> {
    let incoming: Value =
        serde_json::from_str(text).map_err(|error| format!("JSON 格式错误：第 {} 行第 {} 列", error.line(), error.column()))?;
    let Some(incoming) = incoming.as_object() else {
        return Err("JSON 顶层必须是对象".to_owned());
    };
    let mut value = seed.to_value().map_err(|_| "设备结构序列化失败".to_owned())?;
    let Some(target) = value.as_object_mut() else {
        return Err("设备结构序列化失败".to_owned());
    };
    for field in ["match", "request", "response"] {
        if let Some(item) = incoming.get(field) {
            if !item.is_object() {
                return Err(format!("{field} 必须是对象"));
            }
            target.insert(field.to_owned(), item.clone());
        }
    }
    if let Some(protocol) = incoming.get("protocol").and_then(Value::as_str) {
        if !SUPPORTED_PROTOCOLS.contains(&protocol) {
            return Err(format!("不支持的协议：{protocol}"));
        }
        target.insert("protocol".to_owned(), Value::String(protocol.to_owned()));
    }
    Ok(normalize_profile(&value, Some(seed.key.as_str()), Some(seed.uid)))
}

fn protocol_fingerprint(profile: &DeviceProfile) -> String {
    match protocol_document(profile) {
        Ok(value) => serde_json::to_string(&value).unwrap_or_default(),
        Err(_) => String::new(),
    }
}

fn spawn_scan(host: &Host, args: &Map<String, Value>) -> Value {
    let Some(vid) = arg_u16(args, "vid") else {
        return fail("VID 要用 1..65535，十进制或 0x 开头。");
    };
    let Some(pid) = arg_u16(args, "pid") else {
        return fail("PID 要用 1..65535，十进制或 0x 开头。");
    };
    spawn_job(
        host,
        JobKind::Scan {
            vid,
            pid,
            mi: arg_i16(args, "mi"),
            passive_ms: arg_u64(args, "passive_ms")
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(0),
        },
    )
}

fn spawn_test(host: &Host, args: &Map<String, Value>) -> Value {
    let profile = match compose(host, args) {
        Ok(profile) => profile,
        Err(error) => return fail(error),
    };
    // Validate before touching the device: one button now checks then reads.
    let errors = validate_profile(&profile);
    if !errors.is_empty() {
        return fail(errors.join("\n"));
    }
    spawn_job(host, JobKind::Test { profile: Box::new(profile) })
}

fn spawn_job(host: &Host, kind: JobKind) -> Value {
    let mut jobs = lock_jobs(&host.jobs);
    if jobs.running {
        return fail("已有读取在进行，等它结束再试。");
    }
    let id = jobs.next;
    jobs.next = jobs.next.saturating_add(1);
    jobs.running = true;
    drop(jobs);
    let jobs = Arc::clone(&host.jobs);
    let built = std::thread::Builder::new()
        .name("battery-tray-webview".to_owned())
        .spawn(move || {
            let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_job(kind)))
                .unwrap_or_else(|_| json!({"ok": false, "error": "后台读取异常退出"}));
            let mut jobs = lock_jobs(&jobs);
            jobs.running = false;
            jobs.finished.insert(id, value);
        });
    match built {
        Ok(_) => json!({"ok": true, "job": id}),
        Err(error) => {
            let mut jobs = lock_jobs(&host.jobs);
            jobs.running = false;
            fail(format!("无法开始读取：{error}"))
        }
    }
}

fn run_job(kind: JobKind) -> Value {
    match kind {
        JobKind::Catalog => crate::device_api::catalog(),
        JobKind::Candidates => list_candidates(),
        JobKind::Scan { vid, pid, mi, passive_ms } => crate::device_api::scan(vid, pid, mi, passive_ms),
        JobKind::Test { profile } => run_test(*profile),
        JobKind::Update => update_result(),
        JobKind::DownloadUpdate { url, tag } => download_update_result(&url, &tag),
    }
}

fn list_candidates() -> Value {
    match crate::candidates::candidates() {
        Ok(items) => json!({
            "ok": true,
            "devices": items.iter().map(candidate_value).collect::<Vec<_>>(),
        }),
        Err(error) => json!({"ok": false, "error": format!("枚举 HID 设备失败：{error}")}),
    }
}

fn candidate_value(item: &crate::candidates::DeviceCandidate) -> Value {
    let detected = item.standard_battery("new_device", 1);
    let seed = detected
        .as_ref()
        .map(|found| found.profile.clone())
        .unwrap_or_else(|| item.seed_profile("new_device", 1));
    let evidence = match &detected {
        Some(found) => format!("{}\n{}", item.evidence(), found.evidence),
        None => item.evidence(),
    };
    let seed_json = protocol_document(&seed)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_default();
    json!({
        "id": item.id,
        "name": item.name,
        "vid": item.vid,
        "pid": item.pid,
        "serial": item.serial,
        "interfaces": item.interfaces.len(),
        "evidence": evidence,
        "seed": seed_json,
        "auto": detected.is_some(),
    })
}

fn run_test(profile: DeviceProfile) -> Value {
    let store = ConfigStore::from_env();
    let mut reader = BatteryReader::new(WindowsHidBackend::new(), store);
    let reading = reader.read_profile(&profile);
    let line = reading.line();
    let proved = reading.percent.is_some() && matches!(reading.status, ReadingStatus::Ok | ReadingStatus::Charging);
    json!({
        "ok": true,
        "reading": reading,
        "line": line,
        "proved": proved,
        "fingerprint": protocol_fingerprint(&profile),
    })
}

fn poll_job(host: &mut Host, args: &Map<String, Value>) -> Value {
    let Some(id) = arg_u64(args, "job") else {
        return fail("缺少任务编号。");
    };
    let mut jobs = lock_jobs(&host.jobs);
    if let Some(result) = jobs.finished.remove(&id) {
        drop(jobs);
        if result.get("proved").and_then(Value::as_bool) == Some(true) {
            if let Some(fingerprint) = result.get("fingerprint").and_then(Value::as_str) {
                host.proof = Some(fingerprint.to_owned());
            }
        }
        json!({"ok": true, "done": true, "result": result})
    } else if jobs.running {
        json!({"ok": true, "done": false})
    } else {
        fail("没有这个读取任务。")
    }
}

fn ok_state(host: &mut Host, message: &str) -> Value {
    json!({"ok": true, "message": message, "state": state_value(host)})
}

fn fail(message: impl Into<String>) -> Value {
    json!({"ok": false, "error": message.into()})
}

fn arg_str(args: &Map<String, Value>, key: &str) -> String {
    args.get(key).and_then(Value::as_str).unwrap_or("").trim().to_owned()
}

fn arg_bool(args: &Map<String, Value>, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

fn arg_u64(args: &Map<String, Value>, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn arg_u16(args: &Map<String, Value>, key: &str) -> Option<u16> {
    let value = args.get(key)?;
    if let Some(number) = value.as_u64() {
        return u16::try_from(number).ok().filter(|item| *item > 0);
    }
    let text = value.as_str()?.trim();
    let parsed = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).ok()
    } else {
        text.parse::<u16>().ok()
    };
    parsed.filter(|item| *item > 0)
}

fn arg_i16(args: &Map<String, Value>, key: &str) -> Option<i16> {
    let number = args.get(key)?.as_i64()?;
    i16::try_from(number).ok()
}

fn lock_jobs(jobs: &Mutex<Jobs>) -> std::sync::MutexGuard<'_, Jobs> {
    jobs.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(test)]
mod tests {
    use super::{download_candidates, download_url, merge_protocol, mutates_state, release_asset, slug, version_tuple};
    use crate::profiles::custom_profile;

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
                {"name": "BatteryTray-0.8.0-x64.exe", "browser_download_url": "https://example/BatteryTray-0.8.0-x64.exe"}
            ]
        }"#;
        assert_eq!(release_asset(body, "v0.8.0").as_deref(), Some("https://example/BatteryTray-0.8.0-x64.exe"));
        assert_eq!(
            download_url("v0.8.0"),
            "https://github.com/NingJuXOX/BatteryTray/releases/download/v0.8.0/BatteryTray-0.8.0-x64.exe"
        );
    }

    #[test]
    fn download_candidates_keep_the_canonical_url_and_add_mirrors() {
        let url = download_url("v0.8.0");
        let candidates = download_candidates(&url);
        assert_eq!(candidates[0], url, "github.com must stay first");
        assert!(
            candidates
                .iter()
                .any(|item| item.starts_with("https://kkgithub.com/NingJuXOX/")),
            "path mirror missing: {candidates:?}"
        );
        assert!(
            candidates
                .iter()
                .any(|item| item.starts_with("https://ghfast.top/https://github.com/")),
            "proxy mirror missing: {candidates:?}"
        );
    }

    #[test]
    fn download_candidates_pass_through_foreign_urls() {
        let foreign = "https://example.com/BatteryTray-0.8.0-x64.exe";
        assert_eq!(download_candidates(foreign), vec![foreign.to_owned()]);
    }

    #[test]
    fn read_only_operations_do_not_invalidate_the_state_cache() {
        // A listing or caption refresh reuses the cached payload; marking it
        // dirty would rebuild the same JSON every 2 seconds for nothing.
        for op in ["boot", "state", "job", "caption", "prompt", "pick_icon"] {
            assert!(!mutates_state(op), "{op} must not invalidate the cache");
        }
        for op in ["save", "accent", "dpi", "forget", "apply", "paste"] {
            assert!(mutates_state(op), "{op} must invalidate the cache");
        }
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
        let rejected = merge_protocol(&seed, r#"{"protocol":"modbus"}"#);
        assert!(rejected.is_err(), "{rejected:?}");
        let bad_shape = merge_protocol(&seed, r#"{"match":[]}"#);
        assert!(bad_shape.is_err(), "{bad_shape:?}");
    }
}
