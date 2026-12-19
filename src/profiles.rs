//! Device profile model, validation and persistence.
//!
//! `DeviceProfile` holds identity, HID match rules, protocol kind and the
//! request/response JSON schema. This module normalizes raw JSON, validates
//! profiles and the full list, loads/saves `devices` through `ConfigStore`
//! (with icon materialization), exports protocol documents, and owns the
//! AI prompt template (`make_ai_prompt*`).
use crate::config::ConfigStore;
use crate::error::{BatteryTrayError, Result};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Current device-list schema version.
pub const DEVICES_VERSION: u64 = 1;

fn default_low_percent() -> u8 {
    20
}
/// Maximum number of configured devices.
pub const MAX_PROFILES: usize = 32;
/// Supported protocol identifiers.
pub const SUPPORTED_PROTOCOLS: &[&str] = &["hid_feature", "hid_output_input", "hid_event", "hid_exchange"];
/// Generic protocol identifiers.
pub const CUSTOM_PROTOCOLS: &[&str] = SUPPORTED_PROTOCOLS;
/// Composable HID exchange write modes.
pub const EXCHANGE_WRITE_MODES: &[&str] = &["none", "feature", "output"];
/// Composable HID exchange read modes.
pub const EXCHANGE_READ_MODES: &[&str] = &["feature", "input", "both"];
/// Upper bound for composable exchange attempts.
pub const MAX_EXCHANGE_ATTEMPTS: u8 = 5;

fn is_one(value: &u8) -> bool {
    *value == 1
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}
/// Supported icon identifiers.
pub const ICON_KINDS: &[&str] = &["mouse", "keyboard", "headphone", "gamepad", "device", "custom"];

/// HID interface matching rules.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MatchConfig {
    /// USB vendor ID; zero is invalid when saving.
    pub vid: u16,
    /// USB product ID; zero is invalid when saving.
    pub pid: u16,
    /// Optional HID usage page.
    pub usage_page: Option<u16>,
    /// Optional HID usage.
    pub usage: Option<u16>,
    /// USB interface number, or -1 for any.
    pub interface_number: i16,
    /// Optional case-insensitive product-name substring.
    pub product_contains: String,
    /// Required input report length; zero disables the check.
    pub input_len: u16,
    /// Required output report length; zero disables the check.
    pub output_len: u16,
    /// Required feature report length; zero disables the check.
    pub feature_len: u16,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            vid: 0,
            pid: 0,
            usage_page: None,
            usage: None,
            interface_number: -1,
            product_contains: String::new(),
            input_len: 0,
            output_len: 0,
            feature_len: 0,
        }
    }
}

/// Request bytes and timing for a device protocol.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RequestConfig {
    /// Full request report in hexadecimal, including report ID.
    pub bytes_hex: String,
    /// Delay between write and read.
    pub settle_ms: u32,
    /// Input response timeout.
    pub timeout_ms: u32,
    /// Optional feature report length override.
    pub feature_len: u16,
    /// Optional feature read length override.
    pub read_len: u16,
    /// Optional built-in protocol command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cmd: Option<u8>,
    /// `hid_exchange` write channel: `none`, `feature` or `output`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub write: String,
    /// `hid_exchange` read channel: `feature`, `input` or `both`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub read: String,
    /// `hid_exchange` rounds; omitted legacy fields keep the old single round.
    #[serde(skip_serializing_if = "is_one")]
    pub attempts: u8,
    /// `hid_exchange` delay between rounds, in milliseconds.
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub interval_ms: u32,
}

impl Default for RequestConfig {
    fn default() -> Self {
        Self {
            bytes_hex: String::new(),
            settle_ms: 20,
            timeout_ms: 1000,
            feature_len: 0,
            read_len: 0,
            cmd: None,
            write: String::new(),
            read: String::new(),
            attempts: 1,
            interval_ms: 0,
        }
    }
}

/// Response field offsets and transformations.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ResponseConfig {
    /// Battery byte offset in the complete response.
    pub battery_offset: i32,
    /// Number of bytes holding the raw battery value (1 or 2).
    pub battery_bytes: u8,
    /// Byte order for multi-byte values: `le` (default) or `be`.
    pub battery_endian: String,
    /// Optional bit mask applied to the raw value; 0 means no mask.
    pub battery_mask: u16,
    /// Optional right shift applied after masking.
    pub battery_shift: u8,
    /// Multiplier applied to the raw battery byte.
    pub battery_scale: f64,
    /// Additive adjustment after scaling.
    pub battery_adjust: i32,
    /// Optional valid-flag offset; -1 disables it.
    pub valid_offset: i32,
    /// Expected valid byte; -1 disables the check.
    pub valid_equals: i32,
    /// Optional online-flag offset; -1 disables it.
    pub online_offset: i32,
    /// Expected online byte; -1 disables the check.
    pub online_equals: i32,
    /// Optional charging-flags offset; -1 disables it.
    pub charging_offset: i32,
    /// Charging bit mask.
    pub charging_mask: u8,
    /// Expected masked charging value.
    pub charging_equals: u8,
    /// Expected input report ID; -1 accepts any.
    pub report_id: i32,
}

impl Default for ResponseConfig {
    fn default() -> Self {
        Self {
            battery_offset: 0,
            battery_bytes: 1,
            battery_endian: "le".to_owned(),
            battery_mask: 0,
            battery_shift: 0,
            battery_scale: 1.0,
            battery_adjust: 0,
            valid_offset: -1,
            valid_equals: -1,
            online_offset: -1,
            online_equals: -1,
            charging_offset: -1,
            charging_mask: 0,
            charging_equals: 0,
            report_id: -1,
        }
    }
}

/// A complete device definition compatible with the Python configuration.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DeviceProfile {
    /// Stable internal key.
    pub key: String,
    /// User-facing device name.
    pub name: String,
    /// Protocol identifier.
    pub protocol: String,
    /// Whether this device participates in queries.
    pub enabled: bool,
    /// Whether this device has a notification-area icon.
    pub show_in_tray: bool,
    /// Notification-area icon ID.
    pub uid: u32,
    /// Built-in shape or `custom`. Shown on the panel.
    pub icon: String,
    /// Absolute custom-image path for the panel.
    pub icon_path: String,
    /// Tray shape. Empty means the tray uses [`Self::icon`].
    #[serde(default)]
    pub tray_icon: String,
    /// Tray image. Used only when [`Self::tray_icon`] is `custom`.
    #[serde(default)]
    pub tray_icon_path: String,
    /// Notifies the first time a reading falls below this percent. Zero disables it.
    #[serde(default = "default_low_percent")]
    pub low_percent: u8,
    /// HID matching rules.
    #[serde(rename = "match")]
    pub match_: MatchConfig,
    /// Request settings.
    pub request: RequestConfig,
    /// Response settings.
    pub response: ResponseConfig,
    /// Unknown top-level fields preserved for forward compatibility.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl DeviceProfile {
    /// Tray glyph. An empty choice keeps the panel icon.
    pub fn tray_kind(&self) -> &str {
        if self.tray_icon.is_empty() {
            self.icon.as_str()
        } else {
            self.tray_icon.as_str()
        }
    }

    /// Tray image. Follows [`Self::tray_kind`]: a separate tray icon uses its
    /// own path, otherwise the panel image.
    pub fn tray_image(&self) -> &str {
        if self.tray_icon.is_empty() {
            self.icon_path.as_str()
        } else {
            self.tray_icon_path.as_str()
        }
    }

    /// Serializes using the legacy `match` field name.
    pub fn to_value(&self) -> Result<Value> {
        // `match_` carries `#[serde(rename = "match")]`, so every serializer
        // path writes the legacy name without a second remapping step.
        Ok(serde_json::to_value(self)?)
    }
}

fn parse_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|item| i64::try_from(item).ok())),
        Value::String(text) => {
            let text = text.trim();
            if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                i64::from_str_radix(hex, 16).ok()
            } else {
                text.parse().ok()
            }
        }
        _ => None,
    }
}

fn integer(map: &Map<String, Value>, key: &str, default: i64, low: i64, high: i64) -> i64 {
    map.get(key).and_then(parse_int).unwrap_or(default).clamp(low, high)
}

fn optional_integer(map: &Map<String, Value>, key: &str) -> Option<i64> {
    match map.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        value => value.and_then(parse_int),
    }
}

fn float(map: &Map<String, Value>, key: &str, default: f64) -> f64 {
    let value = match map.get(key) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    };
    value.filter(|number| number.is_finite()).unwrap_or(default)
}

fn text(map: &Map<String, Value>, key: &str, default: &str) -> String {
    map.get(key).and_then(Value::as_str).unwrap_or(default).trim().to_owned()
}

fn boolean(map: &Map<String, Value>, key: &str, default: bool) -> bool {
    map.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn absolute_path(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let expanded = if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|home| home.join(text.trim_start_matches('~').trim_start_matches(['/', '\\'])))
            .unwrap_or_else(|| PathBuf::from(text))
    } else {
        PathBuf::from(text)
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir().unwrap_or_default().join(expanded)
    };
    absolute.to_string_lossy().chars().take(1024).collect()
}

/// Sample devices for unit tests only.
///
/// These use made-up identifiers. Real built-in templates live in
/// [`crate::builtin`] and are added separately when matching hardware is
/// present.
#[cfg(test)]
pub(crate) fn sample_profiles() -> Vec<DeviceProfile> {
    let mut mouse = custom_profile("mouse", "测试鼠标", 1);
    mouse.protocol = "hid_feature".to_owned();
    mouse.icon = "mouse".to_owned();
    mouse.match_ =
        MatchConfig { vid: 0x1234, pid: 0x5678, usage_page: Some(0xFFFF), usage: Some(0x0002), ..MatchConfig::default() };
    mouse.request = RequestConfig { bytes_hex: "00 F7".to_owned(), settle_ms: 50, timeout_ms: 1000, ..RequestConfig::default() };
    mouse.response =
        ResponseConfig { battery_offset: 3, online_offset: 5, online_equals: 0, report_id: 0, ..ResponseConfig::default() };
    let mut headphone = custom_profile("headphone", "测试耳机", 2);
    headphone.protocol = "hid_output_input".to_owned();
    headphone.icon = "headphone".to_owned();
    headphone.match_ = MatchConfig {
        vid: 0x1234,
        pid: 0x9ABC,
        usage_page: Some(0x000C),
        usage: Some(0x0001),
        input_len: 64,
        output_len: 64,
        ..MatchConfig::default()
    };
    headphone.request =
        RequestConfig { bytes_hex: "4B 80 27 00".to_owned(), settle_ms: 20, timeout_ms: 1200, ..RequestConfig::default() };
    headphone.response =
        ResponseConfig { battery_offset: 9, valid_offset: 8, valid_equals: 1, report_id: 0x4B, ..ResponseConfig::default() };
    vec![mouse, headphone]
}

/// Creates an empty generic device with a unique key and icon ID.
pub fn custom_profile(key: &str, name: &str, uid: u32) -> DeviceProfile {
    DeviceProfile {
        key: key.to_owned(),
        name: name.to_owned(),
        protocol: "hid_feature".to_owned(),
        enabled: true,
        show_in_tray: true,
        uid: uid.max(1),
        icon: "device".to_owned(),
        icon_path: String::new(),
        tray_icon: String::new(),
        tray_icon_path: String::new(),
        low_percent: default_low_percent(),
        match_: MatchConfig::default(),
        request: RequestConfig::default(),
        response: ResponseConfig::default(),
        extra: BTreeMap::new(),
    }
}

fn normalize_match(data: &Map<String, Value>) -> MatchConfig {
    MatchConfig {
        vid: integer(data, "vid", 0, 0, 0xFFFF) as u16,
        pid: integer(data, "pid", 0, 0, 0xFFFF) as u16,
        usage_page: optional_integer(data, "usage_page")
            .filter(|value| (0..=0xFFFF).contains(value))
            .map(|value| value as u16),
        usage: optional_integer(data, "usage")
            .filter(|value| (0..=0xFFFF).contains(value))
            .map(|value| value as u16),
        interface_number: integer(data, "interface_number", -1, -1, 255) as i16,
        product_contains: text(data, "product_contains", "").chars().take(80).collect(),
        input_len: integer(data, "input_len", 0, 0, 4096) as u16,
        output_len: integer(data, "output_len", 0, 0, 4096) as u16,
        feature_len: integer(data, "feature_len", 0, 0, 4096) as u16,
    }
}

fn normalize_request(data: &Map<String, Value>) -> RequestConfig {
    RequestConfig {
        bytes_hex: text(data, "bytes_hex", ""),
        settle_ms: integer(data, "settle_ms", 20, 0, 5000) as u32,
        timeout_ms: integer(data, "timeout_ms", 1000, 50, 10000) as u32,
        feature_len: integer(data, "feature_len", 0, 0, 4096) as u16,
        read_len: integer(data, "read_len", 0, 0, 4096) as u16,
        cmd: optional_integer(data, "cmd").map(|value| value.clamp(0, 255) as u8),
        write: text(data, "write", ""),
        read: text(data, "read", ""),
        attempts: integer(data, "attempts", 1, 1, i64::from(MAX_EXCHANGE_ATTEMPTS)) as u8,
        interval_ms: integer(data, "interval_ms", 0, 0, 5000) as u32,
    }
}

fn normalize_response(data: &Map<String, Value>) -> ResponseConfig {
    ResponseConfig {
        battery_offset: integer(data, "battery_offset", 0, 0, 1023) as i32,
        battery_bytes: integer(data, "battery_bytes", 1, 1, 2) as u8,
        battery_endian: if text(data, "battery_endian", "le").eq_ignore_ascii_case("be") {
            "be".to_owned()
        } else {
            "le".to_owned()
        },
        battery_mask: integer(data, "battery_mask", 0, 0, 65535) as u16,
        battery_shift: integer(data, "battery_shift", 0, 0, 15) as u8,
        battery_scale: float(data, "battery_scale", 1.0),
        battery_adjust: integer(data, "battery_adjust", 0, -10000, 10000) as i32,
        valid_offset: integer(data, "valid_offset", -1, -1, 1023) as i32,
        valid_equals: integer(data, "valid_equals", -1, -1, 255) as i32,
        online_offset: integer(data, "online_offset", -1, -1, 1023) as i32,
        online_equals: integer(data, "online_equals", -1, -1, 255) as i32,
        charging_offset: integer(data, "charging_offset", -1, -1, 1023) as i32,
        charging_mask: integer(data, "charging_mask", 0, 0, 255) as u8,
        charging_equals: integer(data, "charging_equals", 0, 0, 255) as u8,
        report_id: integer(data, "report_id", -1, -1, 255) as i32,
    }
}

/// Normalizes one raw JSON profile, optionally overriding key and icon ID.
pub fn normalize_profile(raw: &Value, key: Option<&str>, uid: Option<u32>) -> DeviceProfile {
    let empty = Map::new();
    let data = raw.as_object().unwrap_or(&empty);
    let resolved_key = key
        .map(str::to_owned)
        .or_else(|| data.get("key").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    // A missing protocol inherits the generic template. Explicit null/invalid
    // values must remain invalid, so the editor can report them.
    let section = |key: &str| data.get(key).and_then(Value::as_object).unwrap_or(&empty);
    let enabled = boolean(data, "enabled", true);
    let icon = text(data, "icon", "device");
    let known = [
        "key",
        "name",
        "protocol",
        "enabled",
        "show_in_tray",
        "uid",
        "icon",
        "icon_path",
        "tray_icon",
        "tray_icon_path",
        "low_percent",
        "match",
        "request",
        "response",
    ];
    let extra = data
        .iter()
        .filter(|(field, _)| !known.contains(&field.as_str()))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect();
    DeviceProfile {
        key: resolved_key,
        name: text(data, "name", "").chars().take(60).collect(),
        protocol: if data.contains_key("protocol") {
            text(data, "protocol", "")
        } else {
            "hid_feature".into()
        },
        enabled,
        show_in_tray: enabled && boolean(data, "show_in_tray", true),
        uid: uid
            .unwrap_or_else(|| integer(data, "uid", 3, 1, u32::MAX as i64) as u32)
            .max(1),
        icon: if ICON_KINDS.contains(&icon.as_str()) {
            icon
        } else {
            "device".to_owned()
        },
        icon_path: absolute_path(&text(data, "icon_path", "")),
        tray_icon: {
            let value = text(data, "tray_icon", "");
            if value.is_empty() || ICON_KINDS.contains(&value.as_str()) {
                value
            } else {
                String::new()
            }
        },
        tray_icon_path: absolute_path(&text(data, "tray_icon_path", "")),
        low_percent: integer(data, "low_percent", 20, 0, 100) as u8,
        match_: normalize_match(section("match")),
        request: normalize_request(section("request")),
        response: normalize_response(section("response")),
        extra,
    }
}

pub(crate) fn slug(name: &str) -> String {
    let key = name
        .to_lowercase()
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if key.is_empty() {
        "device".into()
    } else {
        key
    }
}

pub(crate) fn unique_key(base: String, used: impl Fn(&str) -> bool) -> String {
    let mut candidate = base.clone();
    let mut suffix = 2;
    while used(&candidate) {
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
    candidate
}

// Device lists are capped at 32. If the maximum UID is already used,
// restart at the first available positive ID instead of saturating forever.
pub(crate) fn next_uid(profiles: &[DeviceProfile]) -> u32 {
    let mut uid = profiles.iter().map(|p| p.uid).max().unwrap_or(0).checked_add(1).unwrap_or(1);
    while profiles.iter().any(|p| p.uid == uid) {
        uid += 1;
    }
    uid
}

/// Normalizes, deduplicates and bounds a raw device list.
pub fn normalize_profiles(raw: &[Value]) -> Vec<DeviceProfile> {
    let mut used_keys = HashSet::new();
    let mut result = Vec::with_capacity(raw.len().min(MAX_PROFILES));
    for value in raw.iter().take(MAX_PROFILES) {
        let Some(object) = value.as_object() else {
            continue;
        };
        let raw_key = object.get("key").and_then(Value::as_str).unwrap_or("").trim();
        let name = object.get("name").and_then(Value::as_str).unwrap_or("");
        let key = if !raw_key.is_empty() && !used_keys.contains(raw_key) {
            raw_key.to_owned()
        } else {
            let mut base = slug(name);
            base.truncate(32);
            unique_key(base, |key| used_keys.contains(key))
        };
        let uid = object
            .get("uid")
            .and_then(parse_int)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&uid| uid != 0 && !result.iter().any(|p: &DeviceProfile| p.uid == uid))
            .unwrap_or_else(|| next_uid(&result));
        let profile = normalize_profile(value, Some(&key), Some(uid));
        used_keys.insert(profile.key.clone());
        result.push(profile);
    }
    result
}

/// Return an editable copy. Read-only callers use the shared configuration snapshot.
pub fn load_profiles(store: &ConfigStore) -> Vec<DeviceProfile> {
    store.snapshot().profiles().to_vec()
}

pub(crate) fn profiles_from_config(config: &Map<String, Value>) -> Vec<DeviceProfile> {
    if let Some(version) = config.get("devices_version").and_then(Value::as_u64) {
        if version > DEVICES_VERSION {
            crate::diag_warn!("配置 devices_version={version} 高于本程序的 {DEVICES_VERSION}，仍按当前规则读取，未知字段会保留");
        }
    }
    let raw = config
        .get("devices")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    normalize_profiles(raw)
}

/// Returns only devices enabled for querying.
pub fn enabled_profiles(profiles: &[DeviceProfile]) -> Vec<DeviceProfile> {
    profiles.iter().filter(|item| item.enabled).cloned().collect()
}

/// Returns devices that are enabled and visible in the notification area.
pub fn tray_profiles(profiles: &[DeviceProfile]) -> Vec<DeviceProfile> {
    profiles
        .iter()
        .filter(|item| item.enabled && item.show_in_tray)
        .cloned()
        .collect()
}

/// Validates one device and returns user-facing errors.
pub fn validate_profile(profile: &DeviceProfile) -> Vec<String> {
    let mut errors = Vec::new();
    let name = if profile.name.trim().is_empty() {
        "设备"
    } else {
        profile.name.trim()
    };
    if profile.name.trim().is_empty() {
        errors.push("设备名称不能为空".to_owned());
    }
    if profile.key.trim().is_empty() {
        errors.push(format!("{name} 缺少内部 key"));
    }
    if profile.match_.vid == 0 {
        errors.push(format!("{name} 的 VID 必须是 1..65535"));
    }
    if profile.match_.pid == 0 {
        errors.push(format!("{name} 的 PID 必须是 1..65535"));
    }
    if !SUPPORTED_PROTOCOLS.contains(&profile.protocol.as_str()) {
        errors.push(format!("{name} 的协议类型不受支持：{}", profile.protocol));
    }
    if profile.icon == "custom" {
        if let Err(error) = crate::icon::validate_image_file(Path::new(&profile.icon_path)) {
            errors.push(format!("{name} 的图标无法读取：{error}"));
        }
    }
    if profile.protocol == "hid_exchange" {
        if !EXCHANGE_WRITE_MODES.contains(&profile.request.write.as_str()) {
            errors.push(format!("{name} 的 request.write 必须是 none、feature 或 output"));
        }
        if !EXCHANGE_READ_MODES.contains(&profile.request.read.as_str()) {
            errors.push(format!("{name} 的 request.read 必须是 feature、input 或 both"));
        }
        if profile.request.attempts == 0 || profile.request.attempts > MAX_EXCHANGE_ATTEMPTS {
            errors.push(format!("{name} 的 request.attempts 必须在 1..={MAX_EXCHANGE_ATTEMPTS}"));
        }
    }
    if CUSTOM_PROTOCOLS.contains(&profile.protocol.as_str()) {
        let exchange_without_write =
            profile.protocol == "hid_exchange" && profile.request.write == "none" && !profile.request.bytes_hex.trim().is_empty();
        if exchange_without_write {
            errors.push(format!("{name} 的 request.write 为 none 时 bytes_hex 必须留空"));
        }
        let allows_empty =
            profile.protocol == "hid_event" || (profile.protocol == "hid_exchange" && profile.request.write == "none");
        match crate::protocol::parse_hex(&profile.request.bytes_hex) {
            Ok(payload) if payload.is_empty() && !allows_empty => {
                errors.push(format!("{name} 缺少请求字节"));
            }
            Ok(payload) if payload.len() > 4096 => errors.push(format!("{name} 的请求字节过长")),
            Ok(_) => {}
            Err(error) => errors.push(format!("{name}：{error}")),
        }
        if profile.response.battery_scale == 0.0 || !profile.response.battery_scale.is_finite() {
            errors.push(format!("{name} 的 battery_scale 不能为 0"));
        }
        let max_offset = (profile.response.battery_offset + i32::from(profile.response.battery_bytes.max(1)) - 1)
            .max(profile.response.valid_offset)
            .max(profile.response.online_offset)
            .max(profile.response.charging_offset);
        let match_len = profile
            .match_
            .input_len
            .max(profile.match_.output_len)
            .max(profile.match_.feature_len) as i32;
        if match_len > 0 && max_offset >= match_len {
            errors.push(format!("{name} 的响应偏移 {max_offset} 超出接口长度 {match_len}"));
        }
    }
    errors
}

/// Validates the complete list, including unique IDs.
///
/// An empty list is valid: the tray keeps a placeholder icon so the user can
/// still open the panel and add the first device.
pub fn validate_profiles(profiles: &[DeviceProfile]) -> Vec<String> {
    let mut errors = Vec::new();
    let mut keys = HashSet::new();
    let mut uids = HashSet::new();
    for profile in profiles {
        errors.extend(validate_profile(profile));
        if !keys.insert(&profile.key) {
            errors.push(format!("设备 key 重复：{}", profile.key));
        }
        if !uids.insert(profile.uid) {
            errors.push(format!("托盘图标 ID 重复：{}", profile.uid));
        }
    }
    errors.sort();
    errors.dedup();
    errors
}

fn materialize_icons(store: &ConfigStore, profiles: &mut [DeviceProfile]) -> Result<()> {
    let directory = store.directory().join("icons");
    for profile in profiles.iter_mut().filter(|item| item.icon == "custom") {
        let source = PathBuf::from(&profile.icon_path);
        crate::icon::validate_image_file(&source)?;
        let bytes = fs::read(&source)?;
        let digest = Sha256::digest(&bytes);
        let digest_short = digest[..6].iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let safe_key: String = profile
            .key
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let extension = source
            .extension()
            .and_then(|item| item.to_str())
            .unwrap_or("png")
            .to_lowercase();
        let destination = directory.join(format!("{safe_key}_{digest_short}.{extension}"));
        if source != destination {
            fs::create_dir_all(&directory)?;
            fs::copy(&source, &destination)?;
        }
        profile.icon_path = destination.to_string_lossy().into_owned();
    }
    Ok(())
}

/// JSON another copy of the app can paste into the wizard.
///
/// Only `protocol`, `match`, `request` and `response` are included. Name, key,
/// icon and local paths stay on this machine. The other side still has to read
/// a live battery value before it will save.
pub fn protocol_document(profile: &DeviceProfile) -> Result<Value> {
    let value = profile.to_value()?;
    let Some(object) = value.as_object() else {
        return Err(BatteryTrayError::Invalid("设备结构序列化失败".to_owned()));
    };
    let mut exported = Map::new();
    for field in ["protocol", "match", "request", "response"] {
        if let Some(field_value) = object.get(field) {
            exported.insert(field.to_owned(), field_value.clone());
        }
    }
    Ok(Value::Object(exported))
}

/// Validates and saves profiles without overwriting unrelated configuration.
///
/// A stored `devices_version` newer than [`DEVICES_VERSION`] is left untouched.
/// This build has no migration for that schema, so writing `1` back would hide
/// fields a newer program still needs.
pub fn save_profiles(store: &ConfigStore, profiles: &[DeviceProfile]) -> Result<Vec<DeviceProfile>> {
    save_profiles_with_notification(store, profiles, None)
}

fn check_devices_version(config: &Map<String, Value>) -> Result<()> {
    if let Some(version) = config.get("devices_version").and_then(Value::as_u64) {
        if version > DEVICES_VERSION {
            return Err(BatteryTrayError::Invalid(format!(
                "配置由更新的程序写入（devices_version={version}），当前程序是 {DEVICES_VERSION}，已拒绝覆盖"
            )));
        }
    }
    Ok(())
}

/// Commit the editor's device and its notification preference in one write.
pub(crate) fn save_profiles_with_notification(
    store: &ConfigStore,
    profiles: &[DeviceProfile],
    notification: Option<(&str, bool)>,
) -> Result<Vec<DeviceProfile>> {
    let mut config = store.load();
    check_devices_version(&config)?;
    let raw = profiles.iter().map(DeviceProfile::to_value).collect::<Result<Vec<_>>>()?;
    let mut normalized = normalize_profiles(&raw);
    let errors = validate_profiles(&normalized);
    if !errors.is_empty() {
        return Err(BatteryTrayError::Invalid(errors.join("；")));
    }
    materialize_icons(store, &mut normalized)?;
    let errors = validate_profiles(&normalized);
    if !errors.is_empty() {
        return Err(BatteryTrayError::Invalid(errors.join("；")));
    }
    let devices = normalized.iter().map(DeviceProfile::to_value).collect::<Result<Vec<_>>>()?;
    let mut changes = vec![
        ("devices".to_owned(), Value::Array(devices)),
        ("devices_version".to_owned(), Value::from(DEVICES_VERSION)),
    ];
    if let Some((key, enabled)) = notification {
        let mut overrides = config
            .remove("notify_devices")
            .filter(Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        overrides[key] = Value::Bool(enabled);
        changes.push(("notify_devices".to_owned(), overrides));
    }
    store.update(changes)?;
    Ok(normalized)
}

/// Move the original JSON object, keeping protocol extensions and icon paths intact.
pub(crate) fn move_device(store: &ConfigStore, key: &str, target: &str) -> Result<()> {
    store.edit(|config| {
        check_devices_version(config)?;
        let changed = || BatteryTrayError::Invalid("设备列表已变化，请重新排序。".into());
        let devices = config.get_mut("devices").and_then(Value::as_array_mut).ok_or_else(changed)?;
        let position = |key: &str| {
            devices
                .iter()
                .take(MAX_PROFILES)
                .position(|d| d["key"].as_str().map(str::trim) == Some(key))
                .ok_or_else(changed)
        };
        let (from, to) = (position(key)?, position(target)?);
        let device = devices.remove(from);
        devices.insert(to, device);
        Ok(())
    })
}

/// Builds the device-onboarding prompt copied by the add-device wizard.
///
/// The wizard pastes this into an external model and expects JSON back. It
/// does not ask the model to write `config.json`: the wizard tests the pasted
/// protocol on the live device and merges `protocol` when it is supported,
/// plus `match`, `request` and `response`.
/// `{program_path}` resolves to the running executable at copy time.
/// `{device_block}` carries the evidence for the device the user selected.
const AI_PROMPT_TEMPLATE: &str = r##"你是 Windows USB HID 只读电量协议分析助手。任务：为「电量托盘 BatteryTray」的新增向导生成一份可粘贴的只读电量查询协议 JSON。

用户会把你的输出粘贴回向导，点「读取并导入」。程序会按这份协议在实机上读取。读到 0–100 还不够：用户必须确认数字和设备上看到的一样，才会进入保存。保存时只合并 protocol、match、request、response。protocol 只能是 hid_feature、hid_output_input、hid_event 或 hid_exchange。不会采用你给出的名称、图标或其他字段。不要自己写配置，不要执行 --apply-profile，不要让用户打开第三方网页。

【目标设备与程序】
- 目标设备：{name}
- 设备标识：{vid_pid}
{device_block}
- 操作系统：Windows 10/11
- 主程序：{program_path}
- 配置由向导写入：%APPDATA%\BatteryTray\config.json
- 能执行程序时，用下面的 --try-protocol 自己验证。不能执行时，请用户跑这一条命令，把结果文件贴回来。不要让用户自己编报文，不要打开第三方网页。
- 用户看到的电量大约：{expected_percent}。没填也可以继续分析，填了能对照读数，成功率更高。
- 官方驱动或配套软件：{driver_source}
- {interface_lock}

【硬性约束】
1. 只做只读电量查询；严禁固件升级、恢复出厂、配对清除、重启设备、写存储类命令。优先 hid_exchange 的 write="none"（不发送任何报文）；只有证据表明设备必须接收查询报文时，才允许最小必要的 Feature 或 Output 查询，绝不能猜测或穷举写入命令。
2. 不支持串口、私有 IOCTL。
3. 不得伪造 HID 解析结果、请求响应或实测结果。证据不足时列出缺少项，不要输出 JSON。
4. 无法确认的字段一律填 -1 或 0，绝不猜测。
5. 所有响应偏移一律相对「完整响应」，即包含 Report ID 字节。
6. 字段必须与下方模板一致，不要添加模板里没有的字段。
7. 证据足够时只输出一个 JSON 对象；证据不足时只输出缺少项，不要夹带猜测 JSON。

【取证】
1. 上方已经给出用户选中的设备。如果型号、连接方式（2.4G 接收器 / 有线）仍不清楚，先问，不要凭名称猜测。
2. 接口已经由向导选定，见上方锁定说明。不要另选 MI，除非上一轮失败说明这个接口没有电量报告。
3. 向导已经通过 Windows 原生 HID 解析器查看各接口，并在本地合成缓冲区中推算标准字段的位偏移（不会向设备发送探测报告）。如果证据里有「自动识别」的 HID 标准 Battery Strength（Usage Page 0x06 / Usage 0x20，逻辑范围 0–100），优先原样试读它给出的只读候选；其中的报告类型、Report ID、位偏移、位宽和范围来自系统 HID 解析结果，不要凭空改电池偏移。只有实机结果说明候选不适用时，才依据新的证据调整。
4. 如果上方给出了官方驱动地址（网址或本地路径），优先从那里逆向查询命令、Report ID、报文长度、电量偏移、充电标志。逆向结论必须标明依据：文件名、函数或字节序列。地址没填时，改用接口证据和实机试读，不要因此拒绝分析。
5. 没有官方材料时，优先从只读 Feature 或 Input 候选开始，立刻用【用程序验证】实机试读，再按结果文件改偏移。只有明确证据表明必须写查询时，才给 Feature/Output 写入候选。设备休眠时不回应，请用户先唤醒再读，不要据此断定协议不支持。
6. 充电标志需要插线前后两组响应才能确认。确认不了就不要启用充电判断。
7. 证据不足时先列出缺少项，不要输出 JSON。

【协议与字段】
- hid_feature：旧预设，行为不变。先 SetFeature 发查询，再 GetFeature 读响应；bytes_hex 不能为空。
- hid_output_input：旧预设，行为不变。写 Output 后在超时内读 Input。
- hid_event：旧预设，行为不变。电量靠设备主动推送的事件报告；request 可留空（纯监听）或填 Output 握手报文，读 Input 时按 response.report_id 过滤。
- hid_exchange：组合式 HID 传输，适用于旧预设表达不了的新组合（只读 Feature、读前后重试、Output 写后读 Feature、Feature 失败再听 Input 等）。
  - request.write 只能是 none、feature、output；request.read 只能是 feature、input、both。
  - write="none"：不发送任何报文，bytes_hex 必须为空。read=feature 直接 GetFeature；read=input 只监听 Input；read=both 先试 Feature，没有电量再监听 Input。优先使用这种只读方式。
  - write=feature：每轮先 SetFeature 写 bytes_hex；write=output：每轮先写 Output。写后等 settle_ms，再按 read 从 Feature、Input 或两者读取。只有有依据必须发查询时才用，不要猜写命令。
  - read=feature 或 both：GetFeature 用 response.report_id 作为 Report ID；read=input 或 both：每轮在 timeout_ms 内等待并过滤 Input 报告。
  - request.attempts：1–5 轮，默认 1；request.interval_ms：0–5000 毫秒，默认 0。不要为碰运气盲目加轮数。
  - 返回旧三种协议时，新字段可以省略或保留模板默认值（write/read 留空、attempts=1、interval_ms=0）；它们不会改变旧协议行为。不要给已有设备无故切换 protocol。
- request.bytes_hex：完整发送报文，首字节为 Report ID；无 Report ID 填 00。
- request.feature_len / request.read_len：完整报文长度（含 Report ID）；未知填 0。
- response.report_id：只接受指定 Report ID；-1 表示不限制。
- battery_offset：相对完整响应（含 Report ID）的字节偏移。
- battery_bytes：1 或 2。
- 解码公式：先按 battery_endian 将 battery_bytes 组合为整数 raw；battery_mask=0 表示不掩码，否则 value=(raw & battery_mask)>>battery_shift；电量 = value * battery_scale + battery_adjust。合法范围 0–100，超范围判失败。
- valid_offset/valid_equals、online_offset/online_equals：offset=-1 或 equals=-1 表示不使用。
- charging_offset/charging_mask/charging_equals：charging_mask=0 表示不启用。启用时取 charging_offset 处的单个字节，比较 (byte & charging_mask) == charging_equals。没有移位。无法确认充电位时 charging_mask 填 0，charging_offset 填 -1。
- 匹配优先级：interface_number 精确 > usage_page/usage > input/output/feature_len > product_contains > vid/pid。多候选时列出候选，由用户选择，不要猜一个写进 JSON。
- product_contains 留空。不要把产品全名写进去，全名匹配会在改名或驱动改字符串后失配。
- 模板里的空报文和 -1 不是协议，不要照抄成查询命令或电量偏移。
- 模板里的 write/read/attempts/interval_ms 是 hid_exchange 的字段；若选旧三种协议，按上一条留默认值即可。

【用程序验证】
1. 把候选 JSON 存成文件，执行（--expect 填用户看到的整数，不要百分号）：
   "{program_path}" --try-protocol 候选.json --expect <整数>
2. 这个命令不写配置。结果打印到标准输出，并写到「候选.json.result.json」。窗口程序的终端可能没有回显，以结果文件为准。
3. 试读前请用户动一下设备或按一下按键。没有 received_hex，或状态是 sleeping / offline，先让用户唤醒再试，不要改 JSON。
4. ok 为 false，或 percent 和用户看到的相差超过 10：只根据 revise、sent_hex、received_hex 改 JSON，再试。最多 3 轮。不要执行 --apply-profile。
5. ok 为 true 之后，把同一份 JSON 交给用户粘贴到向导。向导还会再读一次，并要用户确认数字和设备一致，才会保存。
6. 你不能执行程序时，请用户运行上面这一条命令，把结果文件贴回来。

【输出】
还在验证时：不要把未通过的 JSON 当最终答案。
验证通过，或你不能执行程序、又还没有结果文件时：只输出一个 JSON 对象，不要 Markdown，不要解释。
还没有候选时：列出缺少项，不要输出 JSON。

【JSON 模板】
{
  "name": "设备名称", "key": "device_key", "protocol": "hid_exchange",
  "enabled": true, "show_in_tray": true, "icon": "device",
  "match": {"vid": 0, "pid": 0, "usage_page": null, "usage": null,
    "interface_number": -1, "product_contains": "", "input_len": 0,
    "output_len": 0, "feature_len": 0},
  "request": {"bytes_hex": "", "settle_ms": 50,
    "timeout_ms": 1000, "feature_len": 0, "read_len": 0,
    "write": "none", "read": "feature", "attempts": 1, "interval_ms": 0},
  "response": {"battery_offset": -1, "battery_bytes": 1, "battery_endian": "le",
    "battery_mask": 0, "battery_shift": 0, "battery_scale": 1, "battery_adjust": 0,
    "valid_offset": -1, "valid_equals": -1, "online_offset": -1,
    "online_equals": -1, "charging_offset": -1, "charging_mask": 0,
    "charging_equals": 0, "report_id": -1}
}
"##;

/// Builds the prompt with the current executable path filled in.
///
/// `evidence` is an optional bullet list describing the device the user just
/// picked (VID/PID, serial, interfaces); it is inserted right below the target
/// device line so the AI never has to guess the hardware.
pub fn make_ai_prompt_with(profile: &DeviceProfile, evidence: &str) -> String {
    make_ai_prompt_for(profile, evidence, "", "")
}

/// Builds the wizard prompt and fills in the percentage the user can see.
///
/// `expected_percent` is the number the user typed before copying. An empty
/// value is stated as missing so the model does not invent one.
pub fn make_ai_prompt_for(profile: &DeviceProfile, evidence: &str, expected_percent: &str, driver_source: &str) -> String {
    let vid_pid = if profile.match_.vid > 0 && profile.match_.pid > 0 {
        format!("VID=0x{:04X}, PID=0x{:04X}", profile.match_.vid, profile.match_.pid)
    } else {
        "未知，请先确认设备型号与 VID/PID".to_owned()
    };
    let name = if profile.name.is_empty() {
        "未命名设备"
    } else {
        &profile.name
    };
    let interface_lock = if profile.match_.interface_number >= 0 {
        format!(
            "向导已选定接口 MI={}，protocol={}。不要改 interface_number，除非上一轮失败说明这个接口没有电量报告。",
            profile.match_.interface_number, profile.protocol
        )
    } else {
        "向导还没有选定接口。先根据接口列表选定一个 MI，写进 interface_number，不要留 -1。".to_owned()
    };
    let expected = if expected_percent.trim().is_empty() {
        "用户还没填".to_owned()
    } else {
        expected_percent.trim().to_owned()
    };
    let driver = if driver_source.trim().is_empty() {
        "用户还没填。可以继续分析，但有官方驱动时请优先逆向。".to_owned()
    } else {
        format!("{}。这是用户提供的网址或本地路径，优先从这里逆向协议。", driver_source.trim())
    };
    let program_path = std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "电量托盘.exe".to_owned());
    AI_PROMPT_TEMPLATE
        .replace("{name}", name)
        .replace("{vid_pid}", &vid_pid)
        .replace("{program_path}", &program_path)
        .replace("{device_block}", evidence.trim())
        .replace("{interface_lock}", &interface_lock)
        .replace("{expected_percent}", &expected)
        .replace("{driver_source}", &driver)
}

/// Builds the prompt for a profile without extra device evidence.
pub fn make_ai_prompt(profile: &DeviceProfile) -> String {
    make_ai_prompt_with(profile, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_protocol_and_saturated_uids_keep_their_distinct_defaults() {
        let raw = serde_json::json!([
            {"uid":u32::MAX, "name":"A--B"},
            {"name":"A B", "protocol":null, "extra_setting":42},
            {"uid":1, "name":"罗技"},
            {"uid":4294967296_u64}
        ]);
        let profiles = normalize_profiles(raw.as_array().map(Vec::as_slice).unwrap_or_default());
        assert_eq!(profiles.iter().map(|p| p.uid).collect::<Vec<_>>(), [u32::MAX, 1, 2, 3]);
        assert_eq!(profiles.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["a_b", "a_b_2", "device", "device_2"]);
        assert_eq!(profiles[0].protocol, "hid_feature");
        assert_eq!(profiles[1].protocol, "");
        assert_eq!(profiles[1].extra["extra_setting"], 42);
    }

    #[test]
    fn sample_devices_are_valid_and_switches_are_independent() {
        let profiles = sample_profiles();
        assert!(validate_profiles(&profiles).is_empty());
        let mut off = profiles[0].clone();
        off.enabled = false;
        off.show_in_tray = true;
        let normalized = normalize_profile(&off.to_value().unwrap_or(Value::Null), None, None);
        assert!(!normalized.enabled);
        assert!(!normalized.show_in_tray);
    }

    #[test]
    fn duplicate_keys_and_uids_are_reassigned() {
        let raw = vec![
            serde_json::json!({"key":"same","name":"A","uid":1,"match":{"vid":1,"pid":2}}),
            serde_json::json!({"key":"same","name":"B","uid":1,"match":{"vid":1,"pid":2}}),
        ];
        let profiles = normalize_profiles(&raw);
        assert_eq!(profiles.len(), 2);
        assert_ne!(profiles[0].key, profiles[1].key);
        assert_ne!(profiles[0].uid, profiles[1].uid);
    }

    #[test]
    fn save_preserves_unrelated_configuration() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(store) = temporary.ok().map(|dir| ConfigStore::new(dir.path().join("BatteryTray"))) else {
            return;
        };
        assert!(store.set_interval(300).is_ok());
        let saved = save_profiles(&store, &sample_profiles());
        assert!(saved.is_ok(), "save failed: {saved:?}");
        assert_eq!(store.load().get("interval"), Some(&Value::from(300)));
        assert_eq!(load_profiles(&store).len(), 2);
    }

    #[test]
    fn save_refuses_a_newer_devices_version() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(store) = temporary.ok().map(|dir| ConfigStore::new(dir.path().join("BatteryTray"))) else {
            return;
        };
        let saved = save_profiles(&store, &sample_profiles());
        assert!(saved.is_ok(), "save failed: {saved:?}");
        assert!(store
            .update([("devices_version".to_owned(), Value::from(DEVICES_VERSION + 1),)])
            .is_ok());
        let refused = save_profiles(&store, &sample_profiles());
        assert!(refused.is_err(), "newer schema was overwritten");
        assert!(move_device(&store, "mouse", "headphone").is_err());
        assert_eq!(load_profiles(&store).len(), 2);
        assert_eq!(store.load().get("devices_version").and_then(Value::as_u64), Some(DEVICES_VERSION + 1));
    }

    #[test]
    fn protocol_document_keeps_only_shareable_fields() {
        let profile = &sample_profiles()[1];
        let document = protocol_document(profile);
        assert!(document.is_ok(), "export failed: {document:?}");
        let Some(document) = document.ok() else {
            return;
        };
        let Some(object) = document.as_object() else {
            return;
        };
        assert_eq!(object.get("protocol").and_then(Value::as_str), Some("hid_output_input"));
        assert!(object.contains_key("match"));
        assert!(object.contains_key("request"));
        assert!(object.contains_key("response"));
        assert!(!object.contains_key("name"));
        assert!(!object.contains_key("key"));
        assert!(!object.contains_key("icon"));
        assert!(!object.contains_key("uid"));
    }

    #[test]
    fn cached_devices_notice_external_edits() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(store) = temporary.ok().map(|dir| ConfigStore::new(dir.path().join("BatteryTray"))) else {
            return;
        };
        let saved = save_profiles(&store, &sample_profiles());
        assert!(saved.is_ok(), "save failed: {saved:?}");
        assert_eq!(load_profiles(&store).len(), 2);
        // The cached list must not hide an edit made by another window: a
        // stale entry would keep the notification area on the old devices.
        let mut config = store.load();
        config.insert("devices".to_owned(), Value::Array(Vec::new()));
        assert!(store.save(config).is_ok());
        assert!(load_profiles(&store).is_empty(), "cache served the previous device list");
    }

    #[test]
    fn empty_configuration_stays_empty() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(store) = temporary.ok().map(|dir| ConfigStore::new(dir.path().join("BatteryTray"))) else {
            return;
        };
        // A fresh install has no config file, and no devices to show.
        assert!(load_profiles(&store).is_empty(), "fresh install has devices");
        // Deleting every device must persist instead of restoring built-ins.
        assert!(save_profiles(&store, &[]).is_ok());
        assert!(load_profiles(&store).is_empty(), "empty devices array grew");
        // Field defaults must not depend on the key any more.
        let blank = normalize_profile(&serde_json::json!({"key": "mouse", "name": "同名设备"}), None, None);
        assert_eq!(blank.match_.vid, 0);
        assert_eq!(blank.protocol, "hid_feature");
    }

    #[test]
    fn empty_tray_icon_uses_the_panel_icon() {
        let mut profile = custom_profile("mouse", "鼠标", 1);
        profile.icon = "mouse".to_owned();
        profile.icon_path = "panel.png".to_owned();
        assert_eq!(profile.tray_kind(), "mouse");
        assert_eq!(profile.tray_image(), "panel.png");
        profile.tray_icon = "headphone".to_owned();
        profile.tray_icon_path = "tray.png".to_owned();
        assert_eq!(profile.tray_kind(), "headphone");
        assert_eq!(profile.tray_image(), "tray.png");
    }

    #[test]
    fn event_protocol_accepts_empty_handshake_but_others_do_not() {
        let mut profile = custom_profile("event", "测试事件设备", 1);
        profile.match_.vid = 0x1234;
        profile.match_.pid = 0x5678;
        profile.protocol = "hid_event".to_owned();
        profile.request.bytes_hex.clear();
        profile.response.battery_offset = 1;
        assert!(validate_profile(&profile).is_empty());
        for protocol in ["hid_output_input", "hid_feature"] {
            profile.protocol = protocol.to_owned();
            assert!(
                validate_profile(&profile).iter().any(|error| error.contains("缺少请求字节")),
                "{protocol} must still require a request"
            );
        }
    }

    #[test]
    fn exchange_validates_modes_attempts_and_read_only_payload() {
        let mut profile = custom_profile("exchange", "测试组合设备", 1);
        profile.match_.vid = 0x1234;
        profile.match_.pid = 0x5678;
        profile.protocol = "hid_exchange".to_owned();
        profile.request.write = "none".to_owned();
        profile.request.read = "feature".to_owned();
        profile.request.bytes_hex.clear();
        profile.response.battery_offset = 1;
        assert!(validate_profile(&profile).is_empty());

        profile.request.bytes_hex = "00".to_owned();
        assert!(validate_profile(&profile).iter().any(|error| error.contains("必须留空")));
        profile.request.bytes_hex.clear();

        profile.request.read = "unknown".to_owned();
        assert!(validate_profile(&profile).iter().any(|error| error.contains("request.read")));
        profile.request.read = "both".to_owned();
        profile.request.write = "unknown".to_owned();
        assert!(validate_profile(&profile).iter().any(|error| error.contains("request.write")));

        profile.request.write = "feature".to_owned();
        assert!(validate_profile(&profile).iter().any(|error| error.contains("缺少请求字节")));
        profile.request.bytes_hex = "03 12".to_owned();
        assert!(validate_profile(&profile).is_empty());
        profile.request.attempts = MAX_EXCHANGE_ATTEMPTS + 1;
        assert!(validate_profile(&profile)
            .iter()
            .any(|error| error.contains("request.attempts")));
    }

    #[test]
    fn exchange_fields_are_normalized_and_legacy_json_keeps_old_behavior() {
        let raw = serde_json::json!({
            "key": "exchange", "name": "测试组合设备",
            "match": {"vid": 1, "pid": 2}, "protocol": "hid_exchange",
            "request": {"bytes_hex": "03", "write": "output", "read": "both",
                "attempts": 99, "interval_ms": 99999},
            "response": {"battery_offset": 1}
        });
        let normalized = normalize_profile(&raw, None, None);
        assert_eq!(normalized.request.attempts, MAX_EXCHANGE_ATTEMPTS);
        assert_eq!(normalized.request.interval_ms, 5000);
        assert_eq!(normalized.request.write, "output");
        assert_eq!(normalized.request.read, "both");

        let legacy = serde_json::json!({
            "key": "legacy", "name": "旧设备",
            "match": {"vid": 1, "pid": 2}, "protocol": "hid_feature",
            "request": {"bytes_hex": "01 02", "settle_ms": 20, "timeout_ms": 1000},
            "response": {"battery_offset": 1}
        });
        let old = normalize_profile(&legacy, None, None);
        assert_eq!(old.protocol, "hid_feature");
        assert!(old.request.write.is_empty());
        assert!(old.request.read.is_empty());
        assert_eq!(old.request.attempts, 1);
        assert_eq!(old.request.interval_ms, 0);
        assert!(validate_profile(&old).is_empty());
        let serialized = old.to_value();
        assert!(serialized.is_ok());
        if let Ok(value) = serialized {
            let request = value.get("request");
            assert!(request.and_then(|section| section.get("write")).is_none());
            assert!(request.and_then(|section| section.get("read")).is_none());
        }
    }

    #[test]
    fn prompt_contains_protocol_contract() {
        let prompt = make_ai_prompt(&sample_profiles()[0]);
        for token in [
            "读取并导入",
            "battery_offset",
            "bytes_hex",
            "(byte & charging_mask) == charging_equals",
            "不要执行 --apply-profile",
            "官方驱动",
            "--try-protocol",
            ".result.json",
            ".exe",
            "hid_exchange",
            "request.write",
            "request.read",
            "attempts",
            "\"write\": \"none\"",
            "自动识别",
            "不发送任何报文",
        ] {
            assert!(prompt.contains(token), "missing {token}");
        }
        assert!(!prompt.contains("{program_path}") && !prompt.contains("{vid_pid}"), "placeholder unresolved");
        assert!(!prompt.contains("charging_shift"), "prompt invents a field");
        assert!(!prompt.contains("tool.pudiu.com"), "prompt points off-app");
        assert!(!prompt.contains("--dry-run"), "prompt must not drive CLI writes");
        // No machine-specific paths or menu entries that no longer exist.
        assert!(!prompt.contains("C:/Users/"));
        assert!(!prompt.contains("调试版"));
        // Local enumeration evidence and the old CLI workflow must be gone.
        assert!(!prompt.contains("【接口证据】"));
        assert!(!prompt.contains("--catalog"));
        assert!(!prompt.contains("battery-tray-cli"));
        assert!(!prompt.contains("00 F7 00"), "template teaches a fake request");
        assert!(!prompt.contains("\"battery_offset\": 3"), "template teaches a fake offset");
        assert!(!prompt.contains("--send"), "prompt must not send the user to the CLI");
        assert!(prompt.contains("不要照抄"), "missing copy warning");
        assert!(prompt.contains("用户还没填"), "missing expected-percent slot");
        assert!(!prompt.contains("{interface_lock}") && !prompt.contains("{expected_percent}"), "placeholder unresolved");
    }

    #[test]
    fn prompt_locks_the_selected_interface_and_expected_percent() {
        let mut profile = sample_profiles()[0].clone();
        profile.match_.interface_number = 1;
        let prompt = make_ai_prompt_for(&profile, "", "60", "https://example.com/driver");
        assert!(prompt.contains("向导已选定接口 MI=1"));
        assert!(prompt.contains("用户看到的电量大约：60"));
        assert!(!prompt.contains("用户还没填"));
    }
}
