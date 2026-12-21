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
pub const SUPPORTED_PROTOCOLS: &[&str] = &[
    "hid_feature",
    "hid_output_input",
    "hid_event",
    "hid_exchange",
    "logitech_hidpp",
];
/// Generic protocol identifiers.
pub const CUSTOM_PROTOCOLS: &[&str] = &["hid_feature", "hid_output_input", "hid_event", "hid_exchange"];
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
    /// GetFeature report ID, independent of the expected response ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_report_id: Option<i32>,
    /// HID++ receiver slot (1..=6), direct device (255), or automatic discovery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_index: Option<i32>,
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
            read_report_id: None,
            device_index: None,
            cmd: None,
            write: String::new(),
            read: String::new(),
            attempts: 1,
            interval_ms: 0,
        }
    }
}

/// One masked identity byte in a complete HID response, including report ID.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResponseByteMatch {
    pub offset: i32,
    pub mask: i32,
    pub value: i32,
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
    /// Percent rounding: `round` (legacy default) or `floor`.
    pub battery_round: String,
    /// All identity bytes must match before any status or battery is decoded.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub match_bytes: Vec<ResponseByteMatch>,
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
            battery_round: "round".to_owned(),
            match_bytes: Vec::new(),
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

fn optional_query_id(data: &Map<String, Value>, key: &str) -> Option<i32> {
    data.get(key).filter(|value| !value.is_null()).map(|_| {
        optional_integer(data, key)
            .and_then(|value| i32::try_from(value).ok())
            .unwrap_or(-1)
    })
}

fn normalize_request(data: &Map<String, Value>) -> RequestConfig {
    RequestConfig {
        bytes_hex: text(data, "bytes_hex", ""),
        settle_ms: integer(data, "settle_ms", 20, 0, 5000) as u32,
        timeout_ms: integer(data, "timeout_ms", 1000, 50, 10000) as u32,
        feature_len: integer(data, "feature_len", 0, 0, 4096) as u16,
        read_len: integer(data, "read_len", 0, 0, 4096) as u16,
        read_report_id: optional_query_id(data, "read_report_id"),
        device_index: optional_query_id(data, "device_index"),
        cmd: optional_integer(data, "cmd").map(|value| value.clamp(0, 255) as u8),
        write: text(data, "write", ""),
        read: text(data, "read", ""),
        attempts: integer(data, "attempts", 1, 1, i64::from(MAX_EXCHANGE_ATTEMPTS)) as u8,
        interval_ms: integer(data, "interval_ms", 0, 0, 5000) as u32,
    }
}

fn normalize_response_matches(value: Option<&Value>) -> Vec<ResponseByteMatch> {
    let invalid = || ResponseByteMatch { offset: -1, mask: -1, value: -1 };
    let Some(value) = value else { return Vec::new() };
    let Some(items) = value.as_array() else {
        return vec![invalid()];
    };
    // Reject an oversized list instead of silently accepting a truncated matcher.
    if items.len() > 32 {
        return vec![invalid()];
    }
    items
        .iter()
        .map(|item| {
            let Some(item) = item.as_object() else { return invalid() };
            let number = |key: &str| optional_integer(item, key).and_then(|v| i32::try_from(v).ok()).unwrap_or(-1);
            ResponseByteMatch {
                offset: number("offset"),
                mask: if item.contains_key("mask") { number("mask") } else { 255 },
                value: number("value"),
            }
        })
        .collect()
}

fn normalize_response(data: &Map<String, Value>) -> ResponseConfig {
    ResponseConfig {
        battery_offset: integer(data, "battery_offset", 0, -1, 1023) as i32,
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
        battery_round: text(data, "battery_round", "round"),
        match_bytes: normalize_response_matches(data.get("match_bytes")),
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
    if profile.request.read_report_id.is_some_and(|id| !(0..=255).contains(&id)) {
        errors.push(format!("{name} 的 read_report_id 必须在 0..=255"));
    }
    if profile.protocol == "logitech_hidpp" {
        if profile.match_.vid != 0x046D {
            errors.push(format!("{name} 的 HID++ 协议只支持 Logitech VID 0x046D"));
        }
        if profile
            .request
            .device_index
            .is_some_and(|id| !(1..=6).contains(&id) && id != 255)
        {
            errors.push(format!("{name} 的 device_index 必须是 1..=6、255 或 null"));
        }
        if !profile.request.bytes_hex.trim().is_empty() {
            errors.push(format!("{name} 的 HID++ 查询由程序生成，bytes_hex 必须留空"));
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
        if profile.response.battery_offset < 0 {
            errors.push(format!("{name} 尚未确定 battery_offset"));
        }
        if !["round", "floor"].contains(&profile.response.battery_round.as_str()) {
            errors.push(format!("{name} 的 battery_round 必须是 round 或 floor"));
        }
        for rule in &profile.response.match_bytes {
            if !(0..=1023).contains(&rule.offset)
                || !(1..=255).contains(&rule.mask)
                || !(0..=255).contains(&rule.value)
                || rule.value & !rule.mask != 0
            {
                errors.push(format!("{name} 的 match_bytes 包含无效偏移、掩码或匹配值"));
                break;
            }
        }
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
            .max(profile.response.charging_offset)
            .max(
                profile
                    .response
                    .match_bytes
                    .iter()
                    .map(|rule| rule.offset)
                    .max()
                    .unwrap_or(-1),
            );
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
const AI_PROMPT_TEMPLATE: &str = r##"你是 Windows HID 只读电量协议分析助手，为 BatteryTray 接入向导生成协议 JSON。用户会粘贴后点「读取并导入」，实机试读并确认数字后才保存；只合并 protocol、match、request、response。不要自己写配置，不要执行 --apply-profile。

【目标】
- 设备：{name}；{vid_pid}
{device_block}
- Windows 10/11；程序：{program_path}
- 用户看到的电量大约：{expected_percent}
- 官方驱动：{driver_source}
- {interface_lock}
{vendor_route}

【必须先用本 EXE 诊断】
所有实机枚举、读取和查询必须通过本 EXE 完成；不得另写 hidapi/pyusb/Windows HID 脚本或让网页读设备。官方 JS 只作静态取证。
"{program_path}" --analyze {analyze_target}
等待进程退出后读取 %APPDATA%\BatteryTray\diagnostics 下的 JSON 和 .json.md；--out 可指定新.json文件。无终端回显不代表失败；analyze的ok仅表示诊断完成，decoded_read只代表解码数值，不能称为当前电量读取成功。
先尝试报告中的已知候选；无候选则按 brand_guide 继续查目标型号。补读已声明 Feature 用 --feature-id N --passive-only；监听厂商 Input 用 --listen-ms 1000。偏移未知时用 --protocol 查询.json --raw-only，仅填 hid_exchange 的 match/request 和已知响应身份，不编造 battery_offset；此模式只取原始包，不生成电量协议。取得新协议后用同一 EXE --analyze {analyze_target} --protocol 候选.json 重试；发送私有 Feature/Output 查询还必须加 --evidence 来源.json，记录 source/function/read_only_reason（可附sha256）。没有本工具证据，不能声称独占或实测成功。
32/33=共享冲突但所有者未知；5=拒绝访问；超时/无报告不能证明独占；batterytray_internal_contention=本程序锁冲突。相关进程不是占用者证据。普通键鼠集合拒绝不影响继续分析可读厂商接口。目标电量接口访问失败则停止猜命令，报告访问模式、阶段及原码，交用户转维护者；不退出厂商软件、不改服务或提权。

【安全与取证】
未经用户明确允许，绝对禁止通过指令触发按键、鼠标移动/点击、模拟输入或其他操作来唤醒设备；更不得编写或运行自动化输入脚本。需要唤醒时，只能提醒用户手动唤醒，或建议用户自行将设备设为永不休眠；不得代改休眠设置。用户授权读取电量不代表授权唤醒或输入。
1. 只允许电量读取和有官方依据的最小查询；严禁升级、恢复出厂、配对清除、重启或写存储。优先 write="none"（不发送任何报文），但官方链路需要状态查询时必须保留；不能因 GetFeature 曾读到数值就删掉查询，它可能只返回先前状态。未验证重连/冷启动时应明确稳定性未知。不得猜测、穷举写命令。不支持串口或私有 IOCTL。
2. 标准字段「自动识别」候选优先原样试读；其 Report ID、位偏移、范围来自系统 HID 解析器，本地推算不发送报告。其他推荐接口不是接口锁：依据官方代码改 MI 时，同步核实 Usage 和长度限制，match 各条件同时满足。型号/连接方式不清楚或多台设备无法区分时先问。
3. 自行下载官方 JS 静态分析，不让网页连接设备。追踪目标型号的完整调用链：协议类→查询→构帧→传输→解码，记录 URL、SHA-256 和相关函数片段。图标、消息名或共享 bundle 关键词不能证明兼容。
4. WebHID 的 Report ID 参数与 payload 分离；本程序 bytes_hex、长度和偏移均包含 Report ID。payload 偏移移植时通常加 1；USB/RF 分别核实。WebSocket class_id 不是 HID 报文。
5. 缺必需的请求、偏移或接口证据时，列出缺少项，不输出猜测 JSON；不能用 0 凑成协议。可选标志不确认则关闭。不得伪造响应或实测成功。单次配置不能合并多条命令结果；动态索引用内置适配器，不能照抄其他型号索引。

【协议契约】
- protocol：hid_feature、hid_output_input、hid_event、hid_exchange 或 logitech_hidpp。
- hid_feature：SetFeature 后 GetFeature，bytes_hex 必填。
- hid_output_input：Output 后在超时内等匹配的 Input。
- hid_event：监听 Input；bytes_hex 可空，非空则先发有依据的 Output 查询。
- hid_exchange：request.write=none/feature/output，request.read=feature/input/both。none 要求 bytes_hex 为空；feature/output 每轮发送同一报文，等 settle_ms 后读。both 先读 Feature，无有效电量再听 Input。attempts=1–5，interval_ms=0–5000，仅重复同一查询，不能表达多步握手。旧模式勿无故改写。
- logitech_hidpp：仅 VID 0x046D 的厂商 Output/Input 接口。程序确认 HID++ 2.x 并动态发现 0x1004（须支持百分比）或 0x1000。bytes_hex 必须空；response 静态偏移不使用。request.device_index=null 自动查找255直连及1–6接收器；多设备时根据 detail.device_indices 确认槽位，不能猜。成功后可把 detail.device_index 写回候选以减少轮询；其他电池功能不在支持范围。
- bytes_hex：含 ID 的完整十六进制报文，无编号时首字节00。feature_len/read_len：完整长度，0跟随接口。
- Output 短报文会自动补零到接口 output_len，超长则本地拒绝。wire_trace 的 length 是传入长度，buffer_length/prepared_buffer_hex 才是准备传输的缓冲区；不同短长度可能得到相同报文，不能据此排除长度问题。Win32 31 是通用失败，还需核对传输路径/接口/设备状态，不能断言独占或休眠。
- 修订号3支持显式传输对照：仅在 --raw-only --protocol 查询.json --evidence 来源.json 下，加 --output-method interrupt 使用有超时的重叠WriteFile（control为原IOCTL）；--input-interface-ids 事件接口ID 可增加最多3个同物理USB厂商输入集合，先挂输入再发一次。仅采原始包，不解码/导入；不自动换路径重发。接口ID必须来自新枚举，WebHID逻辑设备含多个集合时按声明Report ID选择Windows接口；发送前包不能作为查询响应。
- request.read_report_id：GetFeature 选择的 ID，0–255或null；省略时取 response.report_id，仍未知时用0。response.report_id：校验实际返回ID，-1不限制；Feature/Input都校验。
- response.match_bytes：最多32项 {"offset":整数,"mask":1–255,"value":0–255}，全部满足 (完整响应[offset] & mask)==value；value不能含mask以外位。用于命令、子命令、槽位等身份，先于状态解码；无依据留空。
- battery_offset：完整响应偏移；battery_bytes=1或2；battery_endian=le/be。raw按字节序组合，value=(raw & battery_mask)>>battery_shift（mask=0时不掩码，仍移位）；percent=value*battery_scale+battery_adjust，再按 battery_round=round/floor 取整；默认round。必须0–100；官网floor(raw/255*100)应保留floor。
- valid_offset/valid_equals、online_offset/online_equals：-1关闭；启用则校验单字节。valid失败不可当休眠电量。缓存只能作旧读数，不能证明本轮成功。
- charging_mask=0关闭充电判断；启用时比较 (byte & charging_mask) == charging_equals，byte来自charging_offset，没有额外移位。确认充电位需插线前后两组响应；独立充电查询的偏移不能套在电量响应上。
- product_contains留空；不添加模板以外字段。模板空报文和-1不是查询协议，不要照抄。

【用程序验证】
把候选存文件，执行：
"{program_path}" --try-protocol 候选.json --expect <用户看到的整数>
不知道百分比则省略 --expect。命令不写配置，结果同时写「候选.json.result.json」，无终端回显时读此文件；新鲜度未确认也会退出码1，必须读报告，不能据退出码断言访问失败。
若程序 panic 或未生成结果，保留完整候选和错误交维护者；不得靠删除 match_bytes 等身份校验字段绕过。接收器需确认下游型号、控制/事件接口及 Report ID；hasPowerInfo=false 不能代替对下游设备的分析。
根据 decoded_read、verification_status、freshness_check、sent_hex、received_hex、detail、revise 判断；HID++逐次交换在detail.exchanges。无匹配响应先核对接口；疑似休眠只提醒用户手动唤醒，不盲改偏移。修订号4用独立读取器双轮验证，并为Feature查询记录发送前无发送对照；见baseline和wire_trace.phase。两次同值/不同值、发送成功、静态身份匹配、参考电量接近均不能排除接收器旧状态。query_dependency_observed只代表对照现象，不是实时采样证明。
freshness_verified=false或decoded_unverified时，工具强制candidate_read/try-protocol的ok为false；不得绕过、把status=ok解释成新鲜度已通过，或把同值直接断言为旧数据。当前适配器均无设备采样新鲜度证明，不能仅凭本工具自动宣称接入成功。保留官方必要查询，请用户手动唤醒，并由用户自行重连/冷启动后重新枚举、另存报告，对照官方实时电量及在线状态；程序重启不等于设备冷启动。充电位另做插拔线对照。最多3轮，只按证据修改。
能执行则自行验证，否则请用户运行 --analyze 并反馈两份报告。新鲜度待核验时报告已解码数值、缺少的证明、后续步骤与报告路径；验证失败不给猜测配置、不声称成功。证据充分且用户确认后才输出单个协议JSON。

【JSON 模板】
{
  "protocol": "hid_exchange",
  "match": {"vid": 0, "pid": 0, "usage_page": null, "usage": null,
    "interface_number": -1, "product_contains": "", "input_len": 0,
    "output_len": 0, "feature_len": 0},
  "request": {"bytes_hex": "", "settle_ms": 50, "timeout_ms": 1000,
    "feature_len": 0, "read_len": 0, "write": "none", "read": "feature",
    "attempts": 1, "interval_ms": 0, "read_report_id": null, "device_index": null},
  "response": {"battery_offset": -1, "battery_bytes": 1, "battery_endian": "le",
    "battery_mask": 0, "battery_shift": 0, "battery_scale": 1, "battery_adjust": 0,
    "battery_round": "round", "match_bytes": [], "valid_offset": -1,
    "valid_equals": -1, "online_offset": -1, "online_equals": -1,
    "charging_offset": -1, "charging_mask": 0, "charging_equals": 0, "report_id": -1}
}
"##;

/// Official source routes only; fetching and hardware confirmation stay explicit.
fn vendor_route(vid: u16, pid: u16) -> String {
    match vid {
        0x046D => "- 厂商取证：Logitech https://logiwebconnect.com/main.js；这是 Web Connect，不是 G HUB。追踪 Feature0000/1004/1000。0x1004 的 state_of_charge 是百分比，battery_level 是等级位，不能混用。内置 logitech_hidpp 会动态发现功能索引，不要从其他型号抄索引。".to_owned(),
        0x0B05 => format!("- 厂商取证：ASUS https://gearlink.asus.com/view/{pid}/manifest.json（PID 用十进制）；读取 version/bundleId 后定位 main/preload，再追引用 chunk 中目标型号的 getPowerInfo/fetchPowerInfo、构帧与 sendReport。鼠标/键盘及 USB/RF 布局可能不同。"),
        0x1532 => format!("- 厂商取证：Razer https://synapse.razer.com/dashboard/AvailableDevices.json → https://synapse.razer.com/products/{pid}/ → 页面引用的实际 JS。先确认设备/接收器 PID；追踪实际协议类的 Feature 查询。电量和充电可能分两条命令；当前单次配置不能合并两次响应，不能把另一条命令的充电偏移套在电量响应上。"),
        _ => "- 厂商取证：先定位该型号官方网页配置器或官方驱动；网页入口只负责展示时，继续追踪设备动态模块。不要根据品牌猜查询命令。".to_owned(),
    }
}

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
            "向导推荐接口 MI={}，protocol={}。这是候选，不是接口锁；可以依据官方代码与实机证据改选，并同步调整 Usage/长度约束。",
            profile.match_.interface_number, profile.protocol
        )
    } else {
        "向导尚未推荐接口。先依据接口列表和官方传输代码选择 MI/Usage；如果多个物理设备无法区分，列出缺少项。".to_owned()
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
    let mut device_block = evidence.trim().to_owned();
    if evidence.contains("自动识别") && profile.protocol == "hid_exchange" && profile.request.write == "none" {
        if let Ok(candidate) = protocol_document(profile).and_then(|value| serde_json::to_string(&value).map_err(Into::into)) {
            device_block.push_str("\n- 自动识别只读候选（未实机验证）：");
            device_block.push_str(&candidate);
        }
    }
    AI_PROMPT_TEMPLATE
        .replace("{name}", name)
        .replace("{vid_pid}", &vid_pid)
        .replace("{program_path}", &program_path)
        .replace("{device_block}", &device_block)
        .replace("{vendor_route}", &vendor_route(profile.match_.vid, profile.match_.pid))
        .replace(
            "{analyze_target}",
            &if profile.match_.vid != 0 && profile.match_.pid != 0 {
                format!("--vid 0x{:04X} --pid 0x{:04X}", profile.match_.vid, profile.match_.pid)
            } else {
                String::new()
            },
        )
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
            "freshness_verified=false",
            "query_dependency_observed",
            "程序重启不等于设备冷启动",
            "不得绕过",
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
    fn prompt_recommends_the_selected_interface_and_expected_percent() {
        let mut profile = sample_profiles()[0].clone();
        profile.match_.interface_number = 1;
        let prompt = make_ai_prompt_for(&profile, "", "60", "https://example.com/driver");
        assert!(prompt.contains("向导推荐接口 MI=1"));
        assert!(prompt.contains("用户看到的电量大约：60"));
        assert!(!prompt.contains("用户还没填"));
    }

    #[test]
    fn new_query_fields_roundtrip_and_malformed_identity_is_rejected() {
        let mut source = sample_profiles()[0].to_value().unwrap_or_default();
        source["request"]["read_report_id"] = 4.into();
        source["response"]["battery_round"] = "floor".into();
        source["response"]["match_bytes"] = serde_json::json!([{"offset": 1, "mask": 240, "value": 16}]);
        let profile = normalize_profile(&source, None, None);
        assert!(validate_profile(&profile).is_empty());
        let exported = protocol_document(&profile).unwrap_or_default();
        assert_eq!(exported["request"]["read_report_id"], 4);
        assert_eq!(exported["response"]["battery_round"], "floor");
        assert_eq!(exported["response"]["match_bytes"][0]["mask"], 240);
        for malformed in [
            serde_json::json!({}),
            serde_json::json!([{}]),
            serde_json::json!([{"offset": 1,"mask": 0,"value": 0}]),
            serde_json::json!([{"offset": 1,"mask": 240,"value": 17}]),
        ] {
            source["response"]["match_bytes"] = malformed;
            assert!(!validate_profile(&normalize_profile(&source, None, None)).is_empty());
        }
    }

    #[test]
    fn native_hidpp_has_separate_validation_and_vendor_prompt_routes() {
        let mut profile = custom_profile("native", "Logitech", 1);
        profile.protocol = "logitech_hidpp".to_owned();
        profile.match_.vid = 0x046D;
        profile.match_.pid = 0xC548;
        assert!(validate_profile(&profile).is_empty());
        profile.request.device_index = Some(7);
        assert!(!validate_profile(&profile).is_empty());
        for (vid, needle) in [
            (0x046D, "logiwebconnect.com"),
            (0x0B05, "/view/190/manifest.json"),
            (0x1532, "/products/190/"),
        ] {
            profile.match_.vid = vid;
            profile.match_.pid = 190;
            let prompt = make_ai_prompt(&profile);
            assert!(prompt.contains(needle));
            for field in ["match_bytes", "read_report_id", "battery_round", "device_index", "完整调用链"] {
                assert!(prompt.contains(field));
            }
            assert!(!prompt.contains("{vendor_route}"));
            assert!(!prompt.contains("不要另选 MI"));
        }
    }

    #[test]
    fn automatically_detected_candidate_is_included_without_manual_json() {
        let mut profile = sample_profiles()[0].clone();
        profile.protocol = "hid_exchange".to_owned();
        profile.request.write = "none".to_owned();
        profile.request.read = "feature".to_owned();
        profile.request.bytes_hex.clear();
        let prompt = make_ai_prompt_for(&profile, "自动识别 Battery Strength", "", "");
        assert!(prompt.contains("自动识别只读候选（未实机验证）"));
        let document = protocol_document(&profile)
            .ok()
            .and_then(|value| serde_json::to_string(&value).ok());
        assert!(document.is_some_and(|json| prompt.contains(&json)));
    }

    #[test]
    fn malformed_query_ids_and_unknown_offsets_do_not_become_defaults() {
        let mut source = sample_profiles()[0].to_value().unwrap_or_default();
        for id in [
            serde_json::json!("invalid"),
            serde_json::json!(256),
            serde_json::json!(-1),
            serde_json::json!(1.5),
        ] {
            source["request"]["read_report_id"] = id;
            assert!(!validate_profile(&normalize_profile(&source, None, None)).is_empty());
        }
        source["request"]["read_report_id"] = Value::Null;
        source["response"]["battery_offset"] = (-1).into();
        assert!(!validate_profile(&normalize_profile(&source, None, None)).is_empty());
    }

    #[test]
    fn prompt_requires_exe_diagnostics_before_claiming_access_failure() {
        let prompt = make_ai_prompt(&sample_profiles()[0]);
        for text in [
            "--analyze --vid 0x1234 --pid 0x5678",
            "--evidence",
            "read_only_reason",
            "batterytray_internal_contention",
            "不能声称独占",
            "不退出厂商软件",
        ] {
            assert!(prompt.contains(text), "missing {text}");
        }
        assert!(!prompt.contains("{analyze_target}"));
    }
}
