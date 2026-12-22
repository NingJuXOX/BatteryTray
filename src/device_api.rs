//! Agent-facing device onboarding API.
//!
//! The point of this module is to replace "guess a protocol from the device
//! name" with a short evidence loop: enumerate the candidate interfaces, collect
//! raw reports without writing anything, send one controlled read command, then
//! validate and persist the profile. Every function returns JSON so an agent can
//! call the CLI and keep the evidence in its context.

use crate::battery::{HidBackend, HidInterface, OpenOptions};
use crate::config::ConfigStore;
use crate::platform::hid::{enumerate_hid, WindowsHidBackend};
use crate::profiles::{
    custom_profile, import_protocol, load_profiles, next_uid, private_query, protocol_document, save_profiles, slug,
};
use crate::protocol::{hex_dump, parse_hex};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::time::{Duration, Instant};

/// Default passive listening window for one interface.
const DEFAULT_PASSIVE_MS: u32 = 1200;
/// Number of report IDs probed during a feature scan.
const FEATURE_REPORT_IDS: [u8; 4] = [0, 1, 2, 3];

/// Returns the configuration path, profiles and every present HID interface.
pub fn catalog() -> Value {
    let store = ConfigStore::from_env();
    let profiles = load_profiles(&store);
    let interfaces = enumerate_hid()
        .map(|items| items.iter().map(interface_json).collect::<Vec<_>>())
        .unwrap_or_default();
    json!({
        "ok": true,
        "config_path": store.path().display().to_string(),
        "profiles": profiles.iter().map(|item| item.to_value().unwrap_or(Value::Null)).collect::<Vec<_>>(),
        "interfaces": interfaces,
    })
}

/// Describes one interface for agents; numbers are hex strings to avoid unit
/// confusion when pasting VID/PID/usage into a prompt.
fn interface_json(item: &HidInterface) -> Value {
    json!({
        "vid": format!("0x{:04X}", item.vendor_id),
        "pid": format!("0x{:04X}", item.product_id),
        "product": item.product.clone(),
        "manufacturer": item.manufacturer.clone(),
        "mi": item.interface_number,
        "usage_page": format!("0x{:04X}", item.usage_page),
        "usage": format!("0x{:04X}", item.usage),
        "input_len": item.input_len,
        "output_len": item.output_len,
        "feature_len": item.feature_len,
        "path": item.path.clone(),
    })
}

/// Read-only evidence collection for one device.
///
/// Two passive techniques are used: `HidD_GetFeature` for the first few report
/// IDs (a read, not a write) and listening for unsolicited input reports. No
/// Output or SetFeature command is ever sent from this function.
pub fn scan(vid: u16, pid: u16, mi: Option<i16>, passive_ms: u32) -> Value {
    let started = Instant::now();
    let interfaces = match enumerate_hid() {
        Ok(items) => items
            .into_iter()
            .filter(|item| {
                item.vendor_id == vid && item.product_id == pid && mi.is_none_or(|wanted| item.interface_number == wanted)
            })
            .collect::<Vec<_>>(),
        Err(error) => {
            return json!({
                "ok": false,
                "error": format!("HID 枚举失败：{error}"),
                "hint": "枚举失败不是独占证据，请用 --analyze 保存原始错误和接口诊断。",
            })
        }
    };
    if interfaces.is_empty() {
        return json!({
            "ok": false,
            "error": format!("没有找到 VID=0x{vid:04X} PID=0x{pid:04X} 的接口"),
            "hint": "确认设备已连接；接收器离线时先动一下设备再扫描。",
        });
    }
    let listen_ms = if passive_ms == 0 { DEFAULT_PASSIVE_MS } else { passive_ms };
    // Every interface spends up to `listen_ms` waiting for unsolicited reports,
    // so scanning them one by one made a two-second scan of eight interfaces
    // take sixteen. Each worker opens its own handles, so they can run at once.
    let mut results: Vec<Option<Value>> = interfaces.iter().map(|_| None).collect();
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(interfaces.len());
        for (index, interface) in interfaces.iter().enumerate() {
            let task = move || (index, scan_interface(interface, listen_ms));
            match std::thread::Builder::new().spawn_scoped(scope, task) {
                Ok(handle) => handles.push(handle),
                Err(error) => crate::diag_err!("无法启动接口扫描线程：{error}"),
            }
        }
        for handle in handles {
            match handle.join() {
                Ok((index, value)) => results[index] = Some(value),
                Err(_) => crate::diag_err!("接口扫描线程意外退出"),
            }
        }
    });
    let mut scanned = Vec::with_capacity(interfaces.len());
    for (index, interface) in interfaces.iter().enumerate() {
        scanned.push(match results[index].take() {
            Some(value) => value,
            None => scan_interface(interface, listen_ms),
        });
    }
    json!({
        "ok": true,
        "vid": format!("0x{vid:04X}"),
        "pid": format!("0x{pid:04X}"),
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "interfaces": scanned,
        "notes": [
            "scan 只读：不会发送 Output 或 SetFeature。",
            "feature_reads 含 report ID 0..3；passive_reports 是设备主动推送的报告。",
            "没有数据时先动一下设备再扫描，休眠中的设备不会回应。",
        ],
    })
}

/// A bounded prompt excerpt. Full raw responses remain available via --scan.
pub(crate) fn scan_evidence(scan: &Value) -> String {
    let mut lines = vec!["- 本次被动扫描（未发送 Output/SetFeature 查询；无报告不代表不支持电量）：".to_owned()];
    if let Some(interfaces) = scan.get("interfaces").and_then(Value::as_array) {
        for interface in interfaces.iter().take(12) {
            lines.push(format!("  MI={} Usage={}:{}", interface["mi"], interface["usage_page"], interface["usage"]));
            for kind in ["feature_reads", "passive_reports"] {
                if let Some(reports) = interface.get(kind).and_then(Value::as_array) {
                    for report in reports.iter().take(8) {
                        let raw = report.get("hex").and_then(Value::as_str).unwrap_or("");
                        let bytes = raw.split_whitespace().collect::<Vec<_>>();
                        let excerpt = bytes.iter().take(128).copied().collect::<Vec<_>>().join(" ");
                        lines.push(format!(
                            "  {kind} id={} status={} hex={}{}",
                            report["report_id"],
                            report["status"],
                            excerpt,
                            if bytes.len() > 128 {
                                " [截断：仅前128字节，不能据此推断后续偏移]"
                            } else {
                                ""
                            }
                        ));
                    }
                }
            }
            if let Some(errors) = interface.get("errors").and_then(Value::as_array) {
                for error in errors.iter().take(4) {
                    lines.push(format!("  error={}", error.as_str().unwrap_or("").chars().take(180).collect::<String>()));
                }
            }
        }
        if interfaces.len() > 12 {
            lines.push("- 另有接口未列出，请用扫描命令读取完整结果。".to_owned());
        }
    }
    lines.join("\n")
}

/// Probes one interface: feature reads first, then a passive listen.
///
/// Returns the JSON object stored for the interface. Split out of [`scan`] so
/// the interfaces can be probed concurrently.
fn scan_interface(interface: &HidInterface, listen_ms: u32) -> Value {
    {
        let mut backend = WindowsHidBackend::new();
        let _lock = match backend.lock(&crate::battery::interface_lock_key(interface), 1000) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                return json!({"mi":interface.interface_number,"classification":"batterytray_internal_contention","error":"本程序读取锁等待超时；不是厂商独占的证据"})
            }
            Err(error) => {
                return json!({"mi":interface.interface_number,"error":error.to_string(),"win32_code":error.win32_code()})
            }
        };
        let mut feature = Vec::new();
        let mut passive = Vec::new();
        let mut errors = Vec::new();

        // Only interfaces that declare feature reports are worth probing;
        // keyboards and plain collections reject the open anyway.
        if interface.feature_len > 0 {
            match backend.open(interface, OpenOptions { write: true, read: false }) {
                Ok(mut device) => {
                    for report_id in FEATURE_REPORT_IDS {
                        let attempt_started = Instant::now();
                        match device.get_feature(None, report_id) {
                            Ok(Some(bytes)) => feature.push(json!({
                                "report_id": report_id,
                                "status": "ok",
                                "hex": hex_dump(&bytes),
                                "elapsed_ms": attempt_started.elapsed().as_millis() as u64,
                            })),
                            Ok(None) => feature.push(json!({
                                "report_id": report_id,
                                "status": "no_data",
                            })),
                            Err(error) => feature.push(json!({
                                "report_id": report_id,
                                "status": "error",
                                "error": error.to_string(),
                            })),
                        }
                    }
                }
                Err(error) => errors.push(format!("无法打开接口读取 Feature：{error}")),
            }
        }

        if interface.input_len > 0 {
            match backend.open(interface, OpenOptions { write: false, read: true }) {
                Ok(mut device) => {
                    let deadline = Instant::now() + Duration::from_millis(u64::from(listen_ms));
                    while Instant::now() < deadline {
                        let remaining = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis()
                            .clamp(10, u128::from(u32::MAX)) as u32;
                        match device.read_input(remaining) {
                            Ok(Some(bytes)) => {
                                passive.push(json!({
                                    "hex": hex_dump(&bytes),
                                    "report_id": bytes.first().copied(),
                                }));
                                if passive.len() >= 8 {
                                    break;
                                }
                            }
                            Ok(None) => break,
                            Err(error) => {
                                errors.push(format!("被动监听失败：{error}"));
                                break;
                            }
                        }
                    }
                }
                Err(error) => errors.push(format!("无法打开接口监听 Input：{error}")),
            }
        }

        json!({
            "mi": interface.interface_number,
            "usage_page": format!("0x{:04X}", interface.usage_page),
            "usage": format!("0x{:04X}", interface.usage),
            "input_len": interface.input_len,
            "output_len": interface.output_len,
            "feature_len": interface.feature_len,
            "product": interface.product.clone(),
            "feature_reads": feature,
            "passive_reports": passive,
            "errors": errors,
            "path": interface.path.clone(),
        })
    }
}

/// One controlled request/response round trip.
pub struct SendSpec {
    pub vid: u16,
    pub pid: u16,
    pub mi: Option<i16>,
    pub hex: String,
    pub mode: String,
    pub settle_ms: u32,
    pub timeout_ms: u32,
    pub read_len: u16,
    pub read_report_id: u8,
    pub confirm_query: bool,
}

/// Sends one read-only query and returns the raw reports.
///
/// This is the only function in the module that writes to a device, and it only
/// sends bytes supplied by the caller. Firmware upgrade, pairing and factory
/// reset commands must never be issued through this entry point.
pub fn send(spec: &SendSpec) -> Value {
    if !spec.confirm_query {
        return json!({"ok":false,"error":"请核实目标及只读命令后显式提供 --confirm-query"});
    }
    if !matches!(spec.mode.as_str(), "feature" | "output")
        || spec.vid == 0
        || spec.pid == 0
        || spec.settle_ms > 5000
        || !(50..=10000).contains(&spec.timeout_ms)
        || spec.read_len > 4096
        || spec.mi.is_some_and(|mi| !(0..=255).contains(&mi))
    {
        return json!({"ok":false,"error":"请检查 VID/PID、MI、mode、等待时间或长度"});
    }
    if spec.mode == "output" && (spec.read_len != 0 || spec.read_report_id != 0) {
        return json!({"ok":false,"error":"--read-len 和 --read-report-id 仅适用于 Feature"});
    }
    let payload = match parse_hex(&spec.hex) {
        Ok(payload) if !payload.is_empty() => payload,
        Ok(_) => return json!({"ok": false, "error": "请求字节为空"}),
        Err(error) => return json!({"ok": false, "error": error.to_string()}),
    };
    let interface = match pick_interface(spec) {
        Ok(interface) => interface,
        Err(error) => {
            return json!({"ok": false, "error": error});
        }
    };
    let mut backend = WindowsHidBackend::new();
    let _lock = match backend.lock(&crate::battery::interface_lock_key(&interface), 1000) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            return json!({"ok":false,"classification":"batterytray_internal_contention","hint":"请先用 --analyze 收集诊断；不要据此关闭厂商驱动"})
        }
        Err(error) => return json!({"ok":false,"error":error.to_string(),"win32_code":error.win32_code()}),
    };
    let output_mode = spec.mode == "output";
    let mut device = match backend.open(&interface, OpenOptions { write: true, read: output_mode }) {
        Ok(device) => device,
        Err(error) => {
            return json!({
                "ok": false,
                "error": format!("无法打开接口：{error}"),
                "hint": "打开失败不能直接归因于独占；先用 --analyze 核对各访问模式和原始错误码。",
                "win32_code": error.win32_code(),
            })
        }
    };

    let mut responses = Vec::new();
    let sent_at = Instant::now();
    let error = if output_mode {
        match device.write_output(&payload) {
            Ok(true) => {
                std::thread::sleep(Duration::from_millis(u64::from(spec.settle_ms)));
                let deadline = Instant::now() + Duration::from_millis(u64::from(spec.timeout_ms));
                let mut last_error = None;
                while Instant::now() < deadline {
                    let remaining = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .clamp(10, u128::from(u32::MAX)) as u32;
                    match device.read_input(remaining) {
                        Ok(Some(bytes)) => {
                            responses.push(json!({
                                "kind": "input",
                                "hex": hex_dump(&bytes),
                                "elapsed_ms": sent_at.elapsed().as_millis() as u64,
                            }));
                            if responses.len() >= 16 {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            last_error = Some(error.to_string());
                            break;
                        }
                    }
                }
                last_error
            }
            Ok(false) => Some("Output 写入失败".to_owned()),
            Err(error) => Some(error.to_string()),
        }
    } else {
        match device.set_feature(&payload) {
            Ok(true) => {
                std::thread::sleep(Duration::from_millis(u64::from(spec.settle_ms)));
                let read_len = (spec.read_len > 0).then_some(usize::from(spec.read_len));
                match device.get_feature(read_len, spec.read_report_id) {
                    Ok(Some(bytes)) => responses.push(json!({
                        "kind": "feature",
                        "hex": hex_dump(&bytes),
                        "elapsed_ms": sent_at.elapsed().as_millis() as u64,
                    })),
                    Ok(None) => {}
                    Err(error) => return json!({"ok": false, "error": format!("Feature 读取失败：{error}")}),
                }
                None
            }
            Ok(false) => Some("Feature 写入失败".to_owned()),
            Err(error) => Some(error.to_string()),
        }
    };

    json!({
        "ok": error.is_none() && !responses.is_empty(),
        "mode": spec.mode,
        "sent": hex_dump(&payload),
        "mi": interface.interface_number,
        "input_len": interface.input_len,
        "output_len": interface.output_len,
        "feature_len": interface.feature_len,
        "responses": responses,
        "error": error.clone(),
        "hint": "响应为空时调整 settle_ms/timeout_ms，或换另一个 MI 接口重试。",
    })
}

fn pick_interface(spec: &SendSpec) -> std::result::Result<HidInterface, String> {
    let interfaces = enumerate_hid().map_err(|e| format!("HID 枚举失败：{e}"))?;
    let mut p = custom_profile("send", "原始查询", 1);
    p.match_.vid = spec.vid;
    p.match_.pid = spec.pid;
    p.match_.interface_number = spec.mi.unwrap_or(-1);
    p.protocol = if spec.mode == "feature" {
        "hid_feature"
    } else {
        "hid_output_input"
    }
    .into();
    p.request.bytes_hex = spec.hex.clone();
    p.request.read_len = spec.read_len;
    crate::battery::select_interface(&p, &interfaces)?
        .cloned()
        .ok_or_else(|| "未找到目标 HID 接口".into())
}

/// Validate the entire batch before I/O. A missing confirmation never writes config.
fn apply_profile_json(text: &str, dry_run: bool, confirm_apply: bool, confirm_query: bool) -> Value {
    let store = ConfigStore::from_env();
    apply_with_reader(&store, text, dry_run, confirm_apply, confirm_query, |wanted| {
        crate::battery::BatteryReader::new(WindowsHidBackend::new(), store.clone()).read_profiles(wanted)
    })
}

fn apply_with_reader(
    store: &ConfigStore,
    text: &str,
    dry_run: bool,
    confirm_apply: bool,
    confirm_query: bool,
    read: impl FnOnce(&[crate::profiles::DeviceProfile]) -> Vec<crate::protocol::Reading>,
) -> Value {
    if !dry_run && !confirm_apply {
        return json!({"ok":false,"config_written":false,"error":"请先 --dry-run，核实读数后显式提供 --confirm-apply 才能写入配置"});
    }
    let parsed: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => return json!({"ok": false, "error": format!("JSON 解析失败：{error}")}),
    };
    let entries = match &parsed {
        Value::Array(items) => items.clone(),
        Value::Object(_) => vec![parsed.clone()],
        _ => return json!({"ok": false, "error": "输入必须是 JSON 对象或数组"}),
    };
    if entries.is_empty() {
        return json!({"ok": false, "error": "没有设备配置"});
    }

    let previous = load_profiles(store);
    let mut profiles = previous.clone();
    let mut applied = Vec::new();
    let mut errors = Vec::new();

    for (index, value) in entries.iter().enumerate() {
        let object = match value.as_object() {
            Some(object) => object.clone(),
            None => {
                errors.push(format!("第 {} 项不是对象", index + 1));
                continue;
            }
        };
        let name = object.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
        let existing_key = object.get("key").and_then(Value::as_str).map(str::to_owned);
        let key = existing_key.unwrap_or_else(|| slug(&name));
        let existing = profiles.iter().position(|item| item.key == key);
        if existing.is_some() && !object.contains_key("key") {
            errors.push(format!("设备 {key} 已存在，更新协议必须显式指定 key"));
            continue;
        }
        if existing.is_none() && profiles.len() >= crate::profiles::MAX_PROFILES {
            errors.push("设备数量已达上限".into());
            continue;
        }
        let uid = existing
            .map(|index| profiles[index].uid)
            .unwrap_or_else(|| next_uid(&profiles));
        if applied.iter().any(|item: &Value| item["key"] == key) {
            errors.push(format!("重复的设备 key：{key}"));
            continue;
        }
        let seed = existing
            .map(|i| profiles[i].clone())
            .unwrap_or_else(|| custom_profile(&key, &name, uid));
        let profile = match import_protocol(&seed, value) {
            Ok(p) => p,
            Err(e) => {
                errors.push(format!("第 {} 项：{e}", index + 1));
                continue;
            }
        };
        if private_query(&profile) && !confirm_query {
            errors.push(format!("{key} 涉及自定义写报文，核实只读用途后需 --confirm-query"));
            continue;
        }
        let item_errors = crate::profiles::validate_profile(&profile);
        if !item_errors.is_empty() {
            errors.extend(item_errors);
            continue;
        }
        applied.push(json!({
            "key": profile.key,
            "name": profile.name,
            "uid": profile.uid,
            "protocol": profile.protocol,
            "warning": crate::profiles::identity_warning(&profile),
            "warnings": crate::profiles::protocol_warnings(&profile),
        }));
        match existing {
            Some(index) => profiles[index] = profile,
            None => profiles.push(profile),
        }
    }
    if !errors.is_empty() {
        return json!({
            "ok": false,
            "errors": errors,
            "config_written":false,
            "hint": "修正后再提交；未写入任何配置。",
        });
    }

    let errors = crate::profiles::validate_profiles(&profiles);
    if !errors.is_empty() {
        return json!({"ok":false,"config_written":false,"errors":errors});
    }
    let wanted = applied
        .iter()
        .filter_map(|item| item.get("key").and_then(Value::as_str))
        .filter_map(|key| profiles.iter().find(|profile| profile.key == key))
        .cloned()
        .map(|mut p| {
            p.alternate_protocol = None;
            p
        })
        .collect::<Vec<_>>();
    let results = read(&wanted);
    let passed = results.len() == wanted.len() && results.iter().all(crate::analysis::decoded_reading);
    let readings = results
        .into_iter()
        .map(|reading| {
            json!({
                "key": reading.key,
                "name": reading.name,
                "percent": reading.percent,
                "status": format!("{:?}", reading.status),
                "message": reading.message,
                "source": reading.source,
            })
        })
        .collect::<Vec<_>>();
    if !passed {
        return json!({"ok":false,"config_written":false,"dry_run":dry_run,"test_readings":readings,"applied":applied,"error":"有设备未通过试读，本批次未写入"});
    }
    if !dry_run {
        if load_profiles(store) != previous {
            return json!({"ok":false,"config_written":false,"error":"试读期间配置已更改，请重新核对设备"});
        }
        if let Err(error) = save_profiles(store, &profiles) {
            return json!({"ok":false,"error":error.to_string(),"config_written":false});
        }
    }
    json!({"ok":true,"config_path":store.path().display().to_string(),"applied":applied,"device_count":profiles.len(),
        "test_readings":readings,"dry_run":dry_run,"config_written":!dry_run,"freshness_verified":false,
        "next_step":if dry_run{"请人工核实当前电量及在线状态，再用 --confirm-apply 写入。"}else{"配置已写入，托盘下次刷新时生效。"}})
}

/// Protocol-only exports have no display name or persisted key. Supply temporary
/// metadata for validation without asking an agent to invent saved identities.
fn protocol_probe_profile(value: &Value) -> std::result::Result<crate::profiles::DeviceProfile, String> {
    import_protocol(&custom_profile("protocol_probe", "协议试读", 1), value)
}

/// A probe never writes config. Private writes require explicit confirmation.
fn try_protocol_json(text: &str, expect: Option<u8>, confirm_query: bool) -> Value {
    let parsed: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            return refusal(
                &format!("JSON 解析失败：{error}"),
                "输出一个 JSON 对象，不要 Markdown，不要解释。不要写配置。",
                expect,
            )
        }
    };
    if !parsed.is_object() {
        return refusal(
            "输入必须是一个 JSON 对象",
            "不要输出数组或说明文字。只保留 protocol、match、request、response 能通过校验的对象。",
            expect,
        );
    }
    let profile = match protocol_probe_profile(&parsed) {
        Ok(p) => p,
        Err(error) => return refusal(&error, "按错误修正协议 JSON。不要删除响应身份字段。", expect),
    };
    let errors = crate::profiles::validate_profile(&profile);
    if !errors.is_empty() {
        return json!({
            "ok": false,
            "wrote_config": false,
            "protocol_ok":false,"verification_status":"rejected","retry_recommended":false,
            "expect": expect,
            "errors": errors,
        "revise": "按 errors 改字段。protocol 只能是 hid_feature、hid_output_input、hid_event、hid_exchange 或 logitech_hidpp；新设备优先只读候选，不要写配置。",
        });
    }

    if private_query(&profile) && !confirm_query {
        return refusal(
            "私有写报文尚未确认",
            "核实只读来源与目标后提供 --confirm-query，或用 --analyze --protocol 和 --evidence 留存依据。",
            expect,
        );
    }
    let store = ConfigStore::from_env();
    let mut reader = crate::battery::BatteryReader::new(WindowsHidBackend::new(), store);
    let reading = reader.read_profile(&profile);
    protocol_probe_result(&profile, &reading, expect)
}

pub(crate) fn protocol_probe_result(
    profile: &crate::profiles::DeviceProfile,
    reading: &crate::protocol::Reading,
    expect: Option<u8>,
) -> Value {
    let received = reading.detail.get("raw").and_then(Value::as_str).unwrap_or("").to_owned();
    let sent = profile.request.bytes_hex.clone();
    let decoded = crate::analysis::decoded_reading(reading);
    let check = crate::analysis::freshness_check(std::slice::from_ref(reading), &[], None);
    let close = match (reading.percent, expect) {
        (Some(got), Some(want)) => (i16::from(got) - i16::from(want)).abs() <= 10,
        (Some(_), None) => true,
        _ => false,
    };
    let failure = reading.detail.get("failure_reason").and_then(Value::as_str);
    let selector = reading.detail.get("read_report_id").and_then(Value::as_u64);
    let revise = if decoded && close && expect.is_none() {
        "已解码，未提供参考电量，新鲜度未确认。停止修改 JSON 和自动重试，请用户核对设备当前电量及在线状态。".to_owned()
    } else if decoded && close {
        "协议已解码，新鲜度未确认。停止修改 JSON 和自动重试，请用户核对设备当前电量、在线状态，手动唤醒或重连后再核实。"
            .to_owned()
    } else if decoded {
        format!("{} 新鲜度未确认，不能作为验证成功：请用 --analyze --protocol 保存独立双轮读取及可用的无发送对照；私有查询需 --evidence。不要因为读到数值而省略官方必要查询；需用户手动唤醒、重连或冷启动后另留报告。", revise_hint(reading.status, reading.percent, expect, &received, &reading.message, reading.detail.get("matched").and_then(Value::as_bool)))
    } else if failure == Some("device_busy") {
        "已收到设备忙响应。稍后重试，核对厂商规定的等待时间，保留身份校验。".into()
    } else if failure == Some("device_offline") {
        "设备报告离线或休眠，请手动唤醒或重连后核对。不要修改电量偏移。".into()
    } else if let (Some("no_response"), Some(id)) = (failure, selector) {
        format!("GetFeature 请求 Report ID 0x{id:02X} 未收到响应。请核对接口、声明的 Feature ID、request.read_report_id 和 read_len，不要遍历 ID。")
    } else if reading.detail.get("win32_code").and_then(Value::as_u64) == Some(31) {
        let mut hint = "Win32 31 是本轮传输的通用失败，不能证明独占或休眠。保留完整候选和 --analyze 报告，核对 Output 路径、接口、Report ID 和补零后的长度；不要删除身份校验或盲目修改偏移。".to_owned();
        if crate::profiles::transfer_modes(profile) == ("output", "input")
            && profile.protocol != "logitech_hidpp"
            && profile.request.output_method == "control"
        {
            hint.push_str(crate::profiles::OUTPUT_GUIDANCE);
        }
        hint
    } else if reading.message.contains("本地拒绝") {
        "本轮在本地长度校验时被拒绝，尚未执行设备传输。按接口完整长度修正报文；不要归因为设备占用或休眠。".to_owned()
    } else {
        revise_hint(
            reading.status,
            reading.percent,
            expect,
            &received,
            &reading.message,
            reading.detail.get("matched").and_then(Value::as_bool),
        )
    };
    json!({
        "ok": decoded && close && check["freshness_verified"] == true,
        "decoded_read": decoded,
        "protocol_ok": decoded && close,
        "freshness_verified":check["freshness_verified"],
        "needs_user_freshness_check": decoded && close && check["freshness_verified"]!=true,
        "retry_recommended": !decoded && reading.status==crate::protocol::ReadingStatus::Busy,
        "warning":crate::profiles::identity_warning(profile),
        "warnings":crate::profiles::protocol_warnings(profile),
        "read_len_scope":"feature",
        "read_report_id":selector,
        "read_report_id_source":reading.detail.get("read_report_id_source"),
        "feature_len":reading.detail.get("feature_len"),
        "attempts_used":reading.detail.get("attempts_used"),
        "failure_reason":failure,
        "reference_matches": expect.map(|_| decoded && close),
        "verification_status": if !decoded {"no_valid_reading"} else if !close {"reference_mismatch"} else {"decoded_unverified"},
        "freshness_check": check,
        "wrote_config": false,
        "expect": expect,
        "percent": reading.percent,
        "status": status_name(reading.status),
        "message": reading.message,
        "sent_hex": sent,
        "received_hex": received,
        "received_len": received.split_whitespace().count(),
        "detail": reading.detail,
        "revise": revise,
    })
}

fn refusal(error: &str, revise: &str, expect: Option<u8>) -> Value {
    json!({
        "ok": false,
        "wrote_config": false,
        "protocol_ok":false,"retry_recommended":false,"verification_status":"rejected",
        "expect": expect,
        "error": error,
        "revise": revise,
    })
}

fn status_name(status: crate::protocol::ReadingStatus) -> &'static str {
    match status {
        crate::protocol::ReadingStatus::Ok => "ok",
        crate::protocol::ReadingStatus::Charging => "charging",
        crate::protocol::ReadingStatus::Offline => "offline",
        crate::protocol::ReadingStatus::NotFound => "not_found",
        crate::protocol::ReadingStatus::Sleeping => "sleeping",
        crate::protocol::ReadingStatus::Unsupported => "unsupported",
        crate::protocol::ReadingStatus::Busy => "busy",
        crate::protocol::ReadingStatus::Error => "error",
        crate::protocol::ReadingStatus::Disabled => "disabled",
        crate::protocol::ReadingStatus::Unknown => "unknown",
    }
}

fn revise_hint(
    status: crate::protocol::ReadingStatus,
    percent: Option<u8>,
    expect: Option<u8>,
    received: &str,
    message: &str,
    matched: Option<bool>,
) -> String {
    let fresh = matches!(status, crate::protocol::ReadingStatus::Ok | crate::protocol::ReadingStatus::Charging);
    if fresh {
        if let (Some(got), Some(want)) = (percent, expect) {
            if (i16::from(got) - i16::from(want)).abs() > 10 {
                return format!(
                    "读到 {got}%，用户看到大约 {want}%。对照 received_hex 改 battery_offset、battery_scale 或 battery_mask。相差超过 10 不算通过。不要写配置。"
                );
            }
        }
        return if expect.is_some() {
            "读数和提供的参考电量接近，仍不能证明协议正确。核对回包身份后交给向导确认，不要写配置。"
        } else {
            "已取得本轮读数，但未提供参考电量，尚未与实际电量核对。核对回包身份后交给向导确认，不要写配置。"
        }
        .to_owned();
    }
    if matched == Some(false) {
        return "收到的报文未通过响应身份校验，本轮没有有效电量。先核对查询、接口、Report ID 和 match_bytes 的来源；不要为凑出电量而放宽校验或更改电量偏移。".to_owned();
    }
    match status {
        crate::protocol::ReadingStatus::NotFound => {
            "没有找到匹配接口。核对 vid、pid、interface_number。不要改电量偏移。".to_owned()
        }
        crate::protocol::ReadingStatus::Busy => "本程序设备锁等待超时，不能证明厂商独占。先用 --analyze 记录诊断，不退出其他软件。".to_owned(),
        crate::protocol::ReadingStatus::Unsupported => {
            "protocol 只能是 hid_feature、hid_output_input、hid_event、hid_exchange 或 logitech_hidpp。".to_owned()
        }
        crate::protocol::ReadingStatus::Offline | crate::protocol::ReadingStatus::Sleeping => {
            "离线或缓存不是本轮成功读数，也不能证明休眠/独占。先用 --analyze 收集接口、访问错误和查询证据，不盲改 JSON。".to_owned()
        }
        _ if received.is_empty() => format!(
            "没有收到响应：{message}。请用户先动一下设备或按一下按键再试。醒了仍没有 received_hex，先用 --analyze 诊断；没有官方命令证据不更换报文，不改解码偏移。"
        ),
        _ => format!("收到了报文但没有解出合理电量：{message}。对照 received_hex 改 battery_offset 或 read_len。"),
    }
}

fn read_json_input(path: &str, kind: &str) -> std::result::Result<String, String> {
    if path == "-" {
        let mut buffer = String::new();
        std::io::stdin()
            .read_to_string(&mut buffer)
            .map_err(|error| format!("读取标准输入失败：{error}"))?;
        Ok(buffer)
    } else {
        std::fs::read_to_string(path).map_err(|error| format!("读取{kind}失败：{error}"))
    }
}

fn parse_analysis_options(
    arguments: &[String],
    options: &HashMap<String, String>,
) -> std::result::Result<crate::analysis::AnalyzeOptions, String> {
    let mut seen = std::collections::HashSet::new();
    for argument in arguments.iter().filter(|argument| argument.starts_with("--")) {
        let key = argument.split('=').next().unwrap_or("");
        if ![
            "--analyze",
            "--vid",
            "--pid",
            "--mi",
            "--device-id",
            "--interface-id",
            "--passive-only",
            "--raw-only",
            "--output-method",
            "--input-interface-ids",
            "--feature-id",
            "--listen-ms",
            "--protocol",
            "--evidence",
            "--budget-ms",
            "--out",
        ]
        .contains(&key)
        {
            return Err(format!("未知分析参数：{key}"));
        }
        if !seen.insert(key) {
            return Err(format!("分析参数重复：{key}"));
        }
        if ["--analyze", "--passive-only", "--raw-only"].contains(&key) && argument.contains('=') {
            return Err(format!("{key} 是开关，不接受参数值"));
        }
    }
    let mut result = crate::analysis::AnalyzeOptions::default();
    let has = |flag: &str| arguments.iter().any(|item| item == flag);
    if options.contains_key("--vid") || options.contains_key("--pid") {
        result.vid = Some(parse_number(options.get("--vid"), "VID")?);
        result.pid = Some(parse_number(options.get("--pid"), "PID")?);
        if result.vid == Some(0) || result.pid == Some(0) {
            return Err("VID/PID 不能是 0".to_owned());
        }
    }
    for flag in [
        "--vid",
        "--pid",
        "--mi",
        "--device-id",
        "--interface-id",
        "--budget-ms",
        "--feature-id",
        "--listen-ms",
        "--protocol",
        "--evidence",
        "--out",
        "--output-method",
        "--input-interface-ids",
    ] {
        if has(flag) && !options.contains_key(flag) {
            return Err(format!("{flag} 缺少参数值"));
        }
    }
    result.mi = options
        .get("--mi")
        .map(|value| {
            value
                .parse::<i16>()
                .ok()
                .filter(|value| (0..=255).contains(value))
                .ok_or_else(|| "--mi 必须是0..255".to_owned())
        })
        .transpose()?;
    result.budget_ms = options
        .get("--budget-ms")
        .map(|value| {
            value
                .parse::<u32>()
                .ok()
                .filter(|value| (1000..=60000).contains(value))
                .ok_or_else(|| "--budget-ms 必须在1000..60000".to_owned())
        })
        .transpose()?
        .unwrap_or(20000);
    result.device_id = options.get("--device-id").cloned();
    result.interface_id = options.get("--interface-id").cloned();
    result.passive_only = has("--passive-only");
    result.raw_only = has("--raw-only");
    result.output_method = options.get("--output-method").cloned();
    if result
        .output_method
        .as_deref()
        .is_some_and(|value| !["control", "interrupt"].contains(&value))
    {
        return Err("--output-method 必须是 control 或 interrupt".into());
    }
    if let Some(value) = options.get("--input-interface-ids") {
        result.input_interface_ids = value.split(',').map(|id| id.trim().to_ascii_lowercase()).collect();
        let ids = &result.input_interface_ids;
        if ids.len() > 3
            || ids
                .iter()
                .any(|id| id.len() != 16 || !id.bytes().all(|c| c.is_ascii_hexdigit()))
            || ids.iter().collect::<std::collections::BTreeSet<_>>().len() != ids.len()
        {
            return Err("--input-interface-ids 接受最多3个不重复的16位接口ID，以逗号分隔".into());
        }
    }
    result.feature_id = options
        .get("--feature-id")
        .map(|value| {
            parse_number(Some(value), "Feature ID")
                .and_then(|id| u8::try_from(id).map_err(|_| "Feature ID 必须在0..255".to_owned()))
        })
        .transpose()?;
    result.listen_ms = options
        .get("--listen-ms")
        .map(|value| {
            value
                .parse::<u32>()
                .ok()
                .filter(|value| (50..=5000).contains(value))
                .ok_or_else(|| "--listen-ms 必须在50..5000".to_owned())
        })
        .transpose()?
        .unwrap_or(180);
    if let Some(path) = options.get("--protocol") {
        if result.vid.is_none() || result.passive_only {
            return Err("--protocol 必须与明确 VID/PID 一起使用，且不能与 --passive-only 同用".to_owned());
        }
        let metadata = std::fs::metadata(path).map_err(|error| format!("读取候选失败：{error}"))?;
        if metadata.len() > 131072 {
            return Err("候选 JSON 不能超过128KiB".to_owned());
        }
        result.protocol =
            Some(serde_json::from_str(&read_json_input(path, "候选")?).map_err(|error| format!("候选 JSON 错误：{error}"))?);
    }
    if let Some(path) = options.get("--evidence") {
        if result.protocol.is_none() {
            return Err("--evidence 必须与 --protocol 同用".to_owned());
        }
        if std::fs::metadata(path).map_err(|error| error.to_string())?.len() > 32768 {
            return Err("来源说明不能超过32KiB".to_owned());
        }
        result.evidence = Some(serde_json::from_str(&read_json_input(path, "来源")?).map_err(|error| error.to_string())?);
    }
    if result.raw_only && result.protocol.is_none() {
        return Err("--raw-only 必须与 --protocol 查询 JSON 同用".to_owned());
    }
    if (result.output_method.is_some() || !result.input_interface_ids.is_empty())
        && (!result.raw_only || result.passive_only || result.vid.is_none())
    {
        return Err("显式 Output/多集合诊断需要 VID/PID、--raw-only 和 --protocol，不能配合 --passive-only".into());
    }
    if result.feature_id.is_some() && result.vid.is_none() {
        return Err("--feature-id 必须指定 VID/PID".to_owned());
    }
    if result.vid.is_none() && (result.mi.is_some() || result.device_id.is_some() || result.interface_id.is_some()) {
        return Err("接口/设备选择必须同时指定 VID 和 PID".to_owned());
    }
    Ok(result)
}

fn run_analysis(arguments: &[String], options: &HashMap<String, String>) -> i32 {
    let parsed = parse_analysis_options(arguments, options);
    let report = match parsed {
        Ok(options) => crate::analysis::analyze(&options),
        Err(error) => {
            json!({"schema_version":1,"tool_version":env!("CARGO_PKG_VERSION"),"ok":false,"analysis_status":"input_error","summary":error,"wrote_config":false})
        }
    };
    let output = options.get("--out").map(std::path::Path::new);
    match crate::analysis::save_report(report, output) {
        Ok(report) => emit_json(report),
        Err(error) => emit_json(
            json!({"ok":false,"analysis_status":"report_write_failed","error":error.to_string(),"hint":"报告输出必须是可写目录中的新 .json 文件；不要覆盖现有报告或配置。","wrote_config":false}),
        ),
    }
}

/// Handles all command-line work inside the main executable.
///
/// Returns `Some(exit_code)` when a command was handled, or `None` when the
/// caller should start the GUI. Keeping these in the main binary means there is
/// only one exe to distribute and share.
pub fn run_command(arguments: &[String]) -> Option<i32> {
    let has = |key: &str| arguments.iter().any(|item| item == key);
    if has("--version") {
        println!("BatteryTray {}", env!("CARGO_PKG_VERSION"));
        return Some(0);
    }
    if has("--help") || has("-h") {
        print_help();
        return Some(0);
    }
    let options = parse_options(arguments);
    if has("--analyze") {
        return Some(run_analysis(arguments, &options));
    }
    // GUI modes are handled by platform::gui::run.
    if has("--panel") || has("--editor") || has("--about") || has("--anim-probe") {
        return None;
    }

    if has("--catalog") {
        return Some(emit_json(catalog()));
    }
    if has("--export-protocol") {
        let Some(index) = arguments.iter().position(|item| item == "--export-protocol") else {
            return Some(fail("缺少 --export-protocol"));
        };
        let Some(key) = arguments.iter().skip(index + 1).find(|item| !item.starts_with("--")) else {
            return Some(fail("缺少设备 key"));
        };
        return Some(print_protocol(key));
    }
    if has("--scan") {
        let vid = match parse_number(options.get("--vid"), "VID") {
            Ok(value) => value,
            Err(error) => return Some(fail(&error)),
        };
        let pid = match parse_number(options.get("--pid"), "PID") {
            Ok(value) => value,
            Err(error) => return Some(fail(&error)),
        };
        let mi = options.get("--mi").and_then(|value| value.parse::<i16>().ok());
        let passive = number_option(&options, "--passive-ms", 0);
        return Some(emit_json(scan(vid, pid, mi, passive)));
    }
    if has("--send") {
        let vid = match parse_number(options.get("--vid"), "VID") {
            Ok(value) => value,
            Err(error) => return Some(fail(&error)),
        };
        let pid = match parse_number(options.get("--pid"), "PID") {
            Ok(value) => value,
            Err(error) => return Some(fail(&error)),
        };
        let hex = match options.get("--hex") {
            Some(value) => value.clone(),
            None => return Some(fail("缺少参数 --hex")),
        };
        let bounded = |key: &str, default: u16, max: u16| -> std::result::Result<u16, String> {
            if !has(key) && !options.contains_key(key) {
                return Ok(default);
            }
            let n = parse_number(options.get(key), key)?;
            if n > max {
                return Err(format!("{key} 必须在 0..={max}"));
            }
            Ok(n)
        };
        let parsed = (|| -> std::result::Result<SendSpec, String> {
            Ok(SendSpec {
                vid,
                pid,
                mi: if has("--mi") || options.contains_key("--mi") {
                    Some(bounded("--mi", 0, 255)? as i16)
                } else {
                    None
                },
                hex,
                mode: options
                    .get("--mode")
                    .cloned()
                    .unwrap_or_else(|| if has("--mode") { String::new() } else { "feature".into() }),
                settle_ms: u32::from(bounded("--settle-ms", 50, 5000)?),
                timeout_ms: u32::from(bounded("--timeout-ms", 1000, 10000)?),
                read_len: bounded("--read-len", 0, 4096)?,
                read_report_id: bounded("--read-report-id", 0, 255)? as u8,
                confirm_query: has("--confirm-query"),
            })
        })();
        let spec = match parsed {
            Ok(s) => s,
            Err(e) => return Some(fail(&e)),
        };
        return Some(emit_json(send(&spec)));
    }
    if has("--try-protocol") {
        let index = arguments.iter().position(|item| item == "--try-protocol").unwrap_or(0);
        let path = arguments.iter().skip(index + 1).find(|item| !item.starts_with("--"));
        let Some(path) = path else {
            return Some(fail("缺少协议文件；用 - 表示从标准输入读取"));
        };
        let text = match read_json_input(path, "协议") {
            Ok(text) => text,
            Err(error) => return Some(fail(&error)),
        };
        let expect = match options.get("--expect") {
            Some(text) => match text.trim().parse::<u8>() {
                Ok(value) if value <= 100 => Some(value),
                _ => return Some(fail("--expect 必须是 0 到 100 的整数")),
            },
            None if has("--expect") => return Some(fail("缺少 --expect 参考电量")),
            None => None,
        };
        let mut value = try_protocol_json(&text, expect, has("--confirm-query"));
        if path != "-" {
            let result_path = format!("{path}.result.json");
            if let Some(object) = value.as_object_mut() {
                object.insert("result_path".into(), Value::from(result_path.clone()));
            }
            match serde_json::to_string_pretty(&value) {
                Ok(body) => {
                    if let Err(error) = std::fs::write(&result_path, body) {
                        crate::diag_err!("写入试读结果失败：{error}");
                    }
                }
                Err(error) => crate::diag_err!("试读结果无法序列化：{error}"),
            }
        }
        return Some(emit_result(value, if has("--protocol-exit") { "protocol_ok" } else { "ok" }));
    }
    if has("--apply-profile") {
        let index = arguments.iter().position(|item| item == "--apply-profile").unwrap_or(0);
        let path = arguments.iter().skip(index + 1).find(|item| !item.starts_with("--"));
        let Some(path) = path else {
            return Some(fail("缺少配置路径；用 - 表示从标准输入读取"));
        };
        let text = match read_json_input(path, "配置") {
            Ok(text) => text,
            Err(error) => return Some(fail(&error)),
        };
        let dry_run = has("--dry-run");
        return Some(emit_json(apply_profile_json(&text, dry_run, has("--confirm-apply"), has("--confirm-query"))));
    }

    // Human-readable commands inherited from the former standalone CLI.
    if has("--list-hid") {
        return Some(match list_hid() {
            Ok(()) => 0,
            Err(error) => fail(&error.to_string()),
        });
    }
    if has("--install-desktop") {
        return Some(match crate::platform::system::install_desktop_shortcut("电量托盘 Rust") {
            Ok(link) => {
                println!("桌面快捷方式：{}", link.display());
                println!("未修改开机自启。");
                0
            }
            Err(error) => fail(&error.to_string()),
        });
    }
    if has("--install") {
        return Some(match install(has("--no-startup")) {
            Ok(()) => 0,
            Err(error) => fail(&error.to_string()),
        });
    }
    if has("--probe") {
        probe_profile();
        return Some(0);
    }
    if has("--once") {
        print_once(has("--debug"));
        return Some(0);
    }
    None
}

fn print_help() {
    println!("电量托盘 —— 用法：不带参数启动托盘；--panel / --editor / --about 打开界面");
    println!();
    println!("设备接入（输出 JSON，agent 可直接调用）：");
    println!("  --analyze [--vid VID --pid PID] [--device-id ID] [--interface-id ID] [--mi N]");
    println!(
        "            [--passive-only] [--protocol candidate.json --evidence source.json] [--budget-ms 20000] [--out 新报告.json]"
    );
    println!("不指定目标仅枚举；指定后自动尝试已知只读路径，生成 JSON 和 Markdown。ok 表示报告生成，不代表电量验证成功。");
    println!("原始证据：--feature-id N 只读已声明 Feature；--listen-ms 50..5000 延长厂商 Input 监听；--protocol query.json --raw-only 只采有依据的交换，不解码电量。");
    println!("单集合协议使用 request.output_method=control/interrupt 和布尔值 request.input_before_output（仅 Output→Input）。--raw-only 的 --output-method 仅覆盖本轮并先挂 Input，交付前将实测参数写回候选 JSON 并用 --try-protocol 验证。");
    println!("多集合原始诊断：--raw-only --protocol query.json --evidence source.json --output-method interrupt --input-interface-ids 事件集合ID；仅同一物理USB的厂商集合，先挂输入再发一次。control为IOCTL，interrupt为有超时WriteFile，不自动切换。");
    println!("报告必须写入新的 .json 文件；默认在 APPDATA/BatteryTray/diagnostics。无终端回显时等待进程退出后读报告。");
    println!(
        "共享冲突保留错误码及相关软件名单，不猜占用者、不退出驱动、不写配置。USB有线/2.4G，含鼠标、键盘、耳机、手柄分析路线。"
    );
    println!("  --catalog                          列出配置、设备与全部 HID 接口");
    println!("  --export-protocol <key>            打印可粘贴的协议 JSON（不含名称和图标）");
    println!("  --scan --vid 0x1234 --pid 0x5678     只读收集原始响应");
    println!("  --send --confirm-query --vid VID --pid PID --hex \"00 20 01\" [--mode feature|output] [--mi N] [--read-report-id N] [--read-len N]（后两项仅 Feature）");
    println!("  --try-protocol device.json [--expect 60] [--protocol-exit]  仅试读。--protocol-exit 按 protocol_ok 返回退出码，不证明新鲜度。");
    println!("  --apply-profile device.json --dry-run  试读电量但不写配置");
    println!("  --apply-profile device.json --confirm-apply  全部试读通过后写入，仅合并协议字段，保留已有设备的名称与图标。自定义写报文均需核实后加 --confirm-query。");
    println!("--try-protocol 把同一份 JSON 再写入 device.json.result.json，终端没有回显时读这个文件。");
    println!("新鲜度未证实时 candidate_read/try-protocol 的 ok 为 false；decoded_read 仅表示解码数值，检查 freshness_check，不能据两次同值声称当前电量读取成功。");
    println!("logitech_hidpp 自动发现 0x1004/0x1000；多个配对设备时按 detail.device_indices 指定 request.device_index。");
    println!("向导复制的提示词要求 AI 用 --try-protocol 自测；保存仍由向导合并 protocol/match/request/response。");
    println!("--export-protocol 的标准输出就是这份 JSON，不是带 ok 字段的信封。");
    println!("  --apply-profile -                     从标准输入读取配置");
    println!();
    println!("其它：--version / --once / --debug / --probe / --list-hid / --install / --install-desktop");
}

fn fail(message: &str) -> i32 {
    crate::diag_err!("错误：{message}");
    1
}

/// Prints the pasteable protocol for `key`. Success is the document itself,
/// not the `{ok: ...}` envelope used by the other commands, so it can be
/// redirected and pasted into another wizard.
fn print_protocol(key: &str) -> i32 {
    let store = ConfigStore::from_env();
    let profiles = load_profiles(&store);
    let Some(profile) = profiles.iter().find(|item| item.key == key) else {
        return fail(&format!("没有 key 为 {key} 的设备"));
    };
    match protocol_document(profile) {
        Ok(document) => match serde_json::to_string_pretty(&document) {
            Ok(text) => {
                println!("{text}");
                0
            }
            Err(error) => fail(&format!("JSON 输出失败：{error}")),
        },
        Err(error) => fail(&error.to_string()),
    }
}

fn emit_json(value: Value) -> i32 {
    emit_result(value, "ok")
}

fn emit_result(value: Value, success_key: &str) -> i32 {
    match serde_json::to_string_pretty(&value) {
        Ok(text) => println!("{text}"),
        Err(error) => return fail(&format!("JSON 输出失败：{error}")),
    }
    if value.get(success_key).and_then(Value::as_bool).unwrap_or(false) {
        0
    } else {
        1
    }
}

fn parse_options(arguments: &[String]) -> HashMap<String, String> {
    let mut options = HashMap::new();
    for argument in arguments {
        if let Some((key, value)) = argument.split_once('=') {
            if key.starts_with("--") {
                options.insert(key.to_owned(), value.to_owned());
            }
        }
    }
    for (index, argument) in arguments.iter().enumerate() {
        if argument.starts_with("--") && !argument.contains('=') {
            if let Some(next) = arguments.get(index + 1) {
                if !next.starts_with("--") {
                    options.entry(argument.clone()).or_insert_with(|| next.clone());
                }
            }
        }
    }
    options
}

fn parse_number(value: Option<&String>, label: &str) -> std::result::Result<u16, String> {
    let text = value.ok_or_else(|| format!("缺少参数 {label}"))?.trim();
    let parsed = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16)
    } else {
        text.parse::<u16>()
    };
    parsed.map_err(|_| format!("{label} 无效：{text}（应为 0x1234 或十进制）"))
}

fn number_option(options: &HashMap<String, String>, key: &str, default: u32) -> u32 {
    options
        .get(key)
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(default)
}

fn print_once(debug: bool) {
    let store = ConfigStore::from_env();
    let mut reader = crate::battery::BatteryReader::new(WindowsHidBackend::new(), store);
    reader.set_debug(debug);
    let readings = reader.read_all(None);
    if readings.is_empty() {
        println!("尚未添加设备：请打开面板点「新增」，或用 --apply-profile 导入协议 JSON。");
        return;
    }
    for reading in readings {
        println!("{}", reading.line());
    }
}

fn probe_profile() {
    let store = ConfigStore::from_env();
    let profiles = crate::profiles::load_profiles(&store);
    let mut reader = crate::battery::BatteryReader::new(WindowsHidBackend::new(), store);
    for profile in profiles.iter().filter(|item| item.enabled) {
        println!("{}", reader.read_profile(profile).line());
    }
}

fn list_hid() -> crate::error::Result<()> {
    for interface in enumerate_hid()? {
        println!(
            "{}  usage={:04X}:{:04X} in={} out={} feature={} MI={}",
            interface.label(),
            interface.usage_page,
            interface.usage,
            interface.input_len,
            interface.output_len,
            interface.feature_len,
            interface.interface_number
        );
        println!("  {}", interface.path);
    }
    Ok(())
}

fn install(no_startup: bool) -> crate::error::Result<()> {
    let executable = crate::platform::system::tray_executable()?;
    let project = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    println!("项目目录：{}", project.display());
    println!("托盘程序：{}", executable.display());
    for path in crate::platform::system::legacy_entries() {
        println!("检测到 Python 版入口（保持原样）：{}", path.display());
    }
    for entry in crate::platform::system::ensure_desktop_entries(&project, &executable)? {
        println!("{}：{} -> {}（{}）", entry.kind, entry.path.display(), entry.target.display(), entry.method);
    }
    if no_startup {
        crate::platform::system::set_autostart(false)?;
        println!("开机自启：已关闭");
    } else {
        println!("开机自启：{}", crate::platform::system::set_autostart(true)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_query_does_not_launch_the_tray() {
        assert_eq!(run_command(&["--version".to_owned()]), Some(0));
    }

    #[test]
    fn slug_matches_expected_rules() {
        assert_eq!(slug("Keychron K8 Pro"), "keychron_k8_pro");
        assert_eq!(slug("  测试鼠标 A5 "), "a5");
        assert_eq!(slug(""), "device");
    }

    #[test]
    fn try_protocol_requires_explicit_protocol_before_io() {
        let value = try_protocol_json(
            r#"{"match":{"vid":1,"pid":2},"request":{"bytes_hex":"00 12"},"response":{"battery_offset":2}}"#,
            None,
            false,
        );
        assert_eq!(value["verification_status"], "rejected");
        assert!(value["error"].as_str().is_some_and(|msg| msg.contains("protocol")));
        assert_eq!(value["wrote_config"], false);
    }

    #[test]
    fn probe_reports_feature_selector_and_device_busy_separately_from_lock_contention() {
        let p = crate::profiles::sample_profiles().remove(0);
        let mut reading = crate::protocol::Reading::new(&p, None, crate::protocol::ReadingStatus::Offline, "");
        reading.detail.insert("failure_reason".into(), "no_response".into());
        reading.detail.insert("read_report_id".into(), 0.into());
        reading.detail.insert("read_report_id_source".into(), "default".into());
        reading.detail.insert("attempts_used".into(), 3.into());
        let report = protocol_probe_result(&p, &reading, None);
        assert_eq!(report["read_report_id_source"], "default");
        assert_eq!(report["attempts_used"], 3);
        assert!(report["revise"].as_str().is_some_and(|s| s.contains("0x00")));
        reading.status = crate::protocol::ReadingStatus::Busy;
        reading.detail.insert("failure_reason".into(), "device_busy".into());
        let report = protocol_probe_result(&p, &reading, None);
        assert_eq!(report["protocol_ok"], false);
        assert!(report["revise"].as_str().is_some_and(|s| s.contains("设备忙")));
    }

    #[test]
    fn try_protocol_rejects_bad_json_without_writing_config() {
        let value = try_protocol_json("{", None, false);
        assert_eq!(value["ok"], false);
        assert_eq!(value["wrote_config"], false);
        let revise = value["revise"].as_str().unwrap_or("");
        assert!(revise.contains("JSON"), "{revise}");
    }

    #[test]
    fn failed_probe_without_matched_detail_still_returns_a_report() {
        let profile = crate::profiles::sample_profiles().remove(0);
        for status in [
            crate::protocol::ReadingStatus::Error,
            crate::protocol::ReadingStatus::NotFound,
            crate::protocol::ReadingStatus::Busy,
        ] {
            let mut reading = crate::protocol::Reading::new(&profile, None, status, "Output 写入失败");
            for code in [None, Some(31)] {
                if let Some(code) = code {
                    reading.detail.insert("win32_code".into(), json!(code));
                }
                let result = protocol_probe_result(&profile, &reading, None);
                assert_eq!(result["ok"], false);
                assert_eq!(result["wrote_config"], false);
                assert_eq!(result["percent"], Value::Null);
                assert_eq!(result["detail"].get("win32_code"), code.map(|code| json!(code)).as_ref());
                if code == Some(31) {
                    assert!(result["revise"].as_str().unwrap_or("").contains("通用失败"));
                }
            }
        }
    }

    #[test]
    fn matching_reference_and_ok_status_cannot_bypass_freshness_gate() {
        let profile = crate::profiles::sample_profiles().remove(0);
        let mut reading = crate::protocol::Reading::new(&profile, Some(60), crate::protocol::ReadingStatus::Ok, "");
        reading.detail.insert("raw".into(), json!("00 3C"));
        reading.detail.insert("matched".into(), true.into());
        let result = protocol_probe_result(&profile, &reading, Some(60));
        assert_eq!(result["ok"], false);
        assert_eq!(result["decoded_read"], true);
        assert_eq!(result["reference_matches"], true);
        assert_eq!(result["protocol_ok"], true);
        assert_eq!(result["needs_user_freshness_check"], true);
        assert_eq!(result["retry_recommended"], false);
        assert_eq!(emit_result(result.clone(), "protocol_ok"), 0);
        assert_eq!(emit_json(result.clone()), 1);
        let mismatch = protocol_probe_result(&profile, &reading, Some(71));
        assert_eq!(mismatch["verification_status"], "reference_mismatch");
        assert_eq!(mismatch["protocol_ok"], false);
        assert_eq!(result["verification_status"], "decoded_unverified");
        assert_eq!(result["freshness_check"]["freshness_verified"], false);
        assert!(result["revise"].as_str().unwrap_or("").contains("新鲜度未确认"));
        reading.detail.insert("cached".into(), true.into());
        let cached = protocol_probe_result(&profile, &reading, Some(60));
        assert_eq!(cached["ok"], false);
        assert_eq!(cached["decoded_read"], false);
    }

    #[test]
    fn mismatch_is_not_a_successful_read() {
        let hint = revise_hint(crate::protocol::ReadingStatus::Ok, Some(12), Some(60), "00 0c", "", Some(true));
        assert!(hint.contains("12%") && hint.contains("60%"), "{hint}");
        assert!(hint.contains("不要写配置"));
    }

    #[test]
    fn probe_advice_distinguishes_unconfirmed_percent_and_unmatched_report() {
        let unconfirmed = revise_hint(crate::protocol::ReadingStatus::Ok, Some(73), None, "00 49", "", Some(true));
        assert!(unconfirmed.contains("未提供参考电量"));
        assert!(!unconfirmed.contains("接近"));
        let unmatched =
            revise_hint(crate::protocol::ReadingStatus::Error, None, None, "00 49", "响应与电量查询不匹配", Some(false));
        assert!(unmatched.contains("身份校验"));
        assert!(unmatched.contains("不要为凑出电量"));
    }

    #[test]
    fn scan_prompt_excerpt_is_bounded_and_keeps_failures_visible() {
        let raw = vec!["AB"; 160].join(" ");
        let scan = json!({"interfaces":[{"mi":2,"usage_page":"0xFF00","usage":"0x0001","feature_reads":[{"report_id":4,"status":"ok","hex":raw}],"passive_reports":[],"errors":["open failed"]}]});
        let excerpt = scan_evidence(&scan);
        assert!(excerpt.contains("id=4"));
        assert!(excerpt.contains("截断"));
        assert!(excerpt.contains("open failed"));
        assert_eq!(excerpt.matches("AB").count(), 128);
    }

    #[test]
    fn interrupt_probe_validates_types_before_confirmation_and_never_writes_config() {
        let candidate = json!({
            "protocol":"hid_output_input",
            "match":{"vid":2821,"pid":6862,"usage_page":65281,"usage":1,"interface_number":2,"input_len":64,"output_len":64},
            "request":{"bytes_hex":"03 12 07","output_method":"interrupt","input_before_output":true},
            "response":{"battery_offset":5,"report_id":3,"match_bytes":[{"offset":1,"value":18,"mask":255},{"offset":2,"value":7,"mask":255}]}
        });
        let blocked = try_protocol_json(&candidate.to_string(), Some(30), false);
        assert_eq!(blocked["error"], "私有写报文尚未确认");
        assert_eq!(blocked["wrote_config"], false);
        for (key, wrong) in [("input_before_output", json!("true")), ("output_method", json!(1))] {
            let mut invalid = candidate.clone();
            invalid["request"][key] = wrong;
            let rejected = try_protocol_json(&invalid.to_string(), Some(30), false);
            assert!(rejected["error"].as_str().is_some_and(|error| error.contains(key)));
            assert_eq!(rejected["wrote_config"], false);
            assert_eq!(rejected["protocol_ok"], false);
        }
    }

    #[test]
    fn protocol_only_document_can_be_probed_without_saved_metadata() {
        let source = json!({"protocol":"hid_exchange","match":{"vid":2821,"pid":6934},"request":{"write":"none","read":"feature"},"response":{"battery_offset":5,"report_id":3}});
        let profile = protocol_probe_profile(&source).unwrap_or_else(|_| unreachable!());
        assert!(crate::profiles::validate_profile(&profile).is_empty());
        assert_eq!(profile.key, "protocol_probe");
        assert_eq!(source.get("key"), None);
    }

    #[test]
    fn explicit_output_options_parse_with_raw_query() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("query.json");
        std::fs::write(&file, r#"{"protocol":"hid_exchange","request":{"write":"output","read":"input"}}"#)?;
        let mut args = [
            "--analyze",
            "--vid",
            "0x0B05",
            "--pid",
            "0x1ACE",
            "--raw-only",
            "--output-method",
            "interrupt",
            "--input-interface-ids",
            "0123456789ABCDEF",
            "--protocol",
        ]
        .map(str::to_owned)
        .to_vec();
        args.push(file.to_string_lossy().into_owned());
        let options = parse_analysis_options(&args, &parse_options(&args))?;
        assert_eq!(options.output_method.as_deref(), Some("interrupt"));
        assert_eq!(options.input_interface_ids, vec!["0123456789abcdef"]);
        Ok(())
    }

    #[test]
    fn analysis_options_are_strict_and_do_not_silently_broaden_target() {
        for args in [
            vec!["--analyze", "--vid", "0x1532"],
            vec!["--analyze", "--mi", "-1"],
            vec!["--analyze", "--unknown"],
            vec!["--analyze", "--vid", "0x1532", "--pid", "190", "--mi", "oops"],
            vec!["--analyze", "--pid", "190", "--pid", "229"],
            vec!["--analyze", "--budget-ms", "999999"],
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(parse_analysis_options(&args, &parse_options(&args)).is_err());
        }
        let args = ["--analyze", "--vid=0x1532", "--pid=190", "--passive-only"].map(str::to_owned);
        let parsed = parse_analysis_options(&args, &parse_options(&args));
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            assert_eq!(parsed.vid, Some(0x1532));
            assert_eq!(parsed.pid, Some(190));
            assert!(parsed.passive_only);
        }
    }

    #[test]
    fn explicit_output_options_cannot_silently_broaden_or_change_mode() {
        for tail in [
            vec!["--output-method", "interrupt"],
            vec!["--raw-only", "--output-method", "auto"],
            vec!["--raw-only", "--output-method"],
            vec!["--raw-only", "--input-interface-ids", ""],
            vec!["--raw-only", "--input-interface-ids", "bad"],
            vec!["--raw-only", "--input-interface-ids", "0123456789abcdef,0123456789abcdef"],
            vec!["--passive-only", "--raw-only", "--output-method", "interrupt"],
        ] {
            let args = [vec!["--analyze", "--vid", "0x0B05", "--pid", "0x1ACE"], tail]
                .concat()
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert!(parse_analysis_options(&args, &parse_options(&args)).is_err());
        }
    }

    #[test]
    fn raw_feature_selection_is_explicit_bounded_and_targeted() {
        for args in [
            vec!["--analyze", "--feature-id", "7"],
            vec!["--analyze", "--vid", "0x1532", "--pid", "190", "--feature-id", "256"],
            vec!["--analyze", "--vid", "0x1532", "--pid", "190", "--raw-only"],
            vec!["--analyze", "--listen-ms", "99999"],
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(parse_analysis_options(&args, &parse_options(&args)).is_err());
        }
        let args = [
            "--analyze",
            "--vid",
            "0x1532",
            "--pid",
            "190",
            "--feature-id",
            "7",
            "--listen-ms",
            "1000",
            "--passive-only",
        ]
        .map(str::to_owned);
        let parsed = parse_analysis_options(&args, &parse_options(&args));
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            assert_eq!(parsed.feature_id, Some(7));
            assert_eq!(parsed.listen_ms, 1000);
        }
    }

    #[test]
    fn private_writes_require_explicit_confirmation() {
        let profile = crate::profiles::sample_profiles().remove(0);
        let text = profile.to_value().unwrap_or_default().to_string();
        let report = try_protocol_json(&text, None, false);
        assert_eq!(report["wrote_config"], false);
        assert!(report["revise"].as_str().is_some_and(|v| v.contains("--confirm-query")));
        let spec = SendSpec {
            vid: 1,
            pid: 2,
            mi: None,
            hex: "00 00".into(),
            mode: "feature".into(),
            settle_ms: 0,
            timeout_ms: 50,
            read_len: 8,
            read_report_id: 7,
            confirm_query: false,
        };
        assert_eq!(send(&spec)["ok"], false);
        assert_eq!(try_protocol_json("{}", None, true)["protocol_ok"], false);
    }

    #[test]
    fn apply_checks_before_writing_and_preserves_local_metadata() -> std::result::Result<(), Box<dyn std::error::Error>> {
        use crate::protocol::{Reading, ReadingStatus};
        let temp = tempfile::tempdir()?;
        let store = ConfigStore::new(temp.path().to_path_buf());
        let initial = crate::profiles::sample_profiles();
        save_profiles(&store, &initial)?;
        let original = std::fs::read(store.path())?;
        let mut changed = initial[0].to_value()?;
        changed["name"] = "external".into();
        changed["request"]["settle_ms"] = 32.into();
        let text = changed.to_string();
        for (dry, save, query) in [(false, false, true), (false, true, false), (true, false, false)] {
            let result = apply_with_reader(&store, &text, dry, save, query, |_| unreachable!());
            assert_eq!(result["ok"], false);
        }
        let batch = json!([changed, initial[1].to_value()?]).to_string();
        let failed = apply_with_reader(&store, &batch, false, true, true, |ps| {
            vec![
                Reading::new(&ps[0], Some(60), ReadingStatus::Ok, ""),
                Reading::new(&ps[1], None, ReadingStatus::Offline, ""),
            ]
        });
        assert_eq!(failed["config_written"], false);
        let ok = |ps: &[crate::profiles::DeviceProfile]| vec![Reading::new(&ps[0], Some(60), ReadingStatus::Ok, "")];
        assert_eq!(apply_with_reader(&store, &text, true, false, true, ok)["config_written"], false);
        assert_eq!(std::fs::read(store.path())?, original);
        assert_eq!(apply_with_reader(&store, &text, false, true, true, ok)["config_written"], true);
        let after = load_profiles(&store);
        assert_eq!(after[0].name, initial[0].name);
        assert_eq!(after[0].request.settle_ms, 32);
        Ok(())
    }
}
