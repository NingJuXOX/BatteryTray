//! Reading/status value types and low-level protocol helpers.
//!
//! Defines `Reading`/`ReadingStatus`, hex parsing/dumping for CLI and scans,
//! and generic response decoding (`decode_generic_response`). Per-protocol
//! exchange/event sequences are executed in `battery`.
use crate::error::{BatteryTrayError, Result};
use crate::profiles::DeviceProfile;
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Device reading state shared by tray, panel and CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingStatus {
    /// A fresh battery value was read.
    Ok,
    /// A fresh battery value was read while charging.
    Charging,
    /// The receiver exists but the device is offline.
    Offline,
    /// No matching HID interface was found.
    NotFound,
    /// The mouse is sleeping and may have a cached value.
    Sleeping,
    /// The configured protocol is unsupported.
    Unsupported,
    /// The device reported busy or another process holds the device lock.
    Busy,
    /// Reading failed.
    Error,
    /// Querying is disabled for this device.
    Disabled,
    /// No state is available.
    Unknown,
}

/// A normalized battery reading.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reading {
    /// Stable device key.
    pub key: String,
    /// Display name.
    pub name: String,
    /// Battery percentage, absent when no current value is available.
    pub percent: Option<u8>,
    /// Reading state.
    pub status: ReadingStatus,
    /// User-facing diagnostic or cache note.
    pub message: String,
    /// Protocol/source label.
    pub source: String,
    /// Original acquisition time.
    pub updated: chrono::DateTime<Local>,
    /// Protocol-specific raw details.
    pub detail: Map<String, Value>,
}

impl Reading {
    /// Creates a reading with the current local time and empty details.
    pub fn new(profile: &DeviceProfile, percent: Option<u8>, status: ReadingStatus, message: impl Into<String>) -> Self {
        Self {
            key: profile.key.clone(),
            name: profile.name.clone(),
            percent,
            status,
            message: message.into(),
            source: String::new(),
            updated: Local::now(),
            detail: Map::new(),
        }
    }

    /// Formats the same one-line output as the Python CLI.
    pub fn line(&self) -> String {
        match self.percent {
            None => format!(
                "{}：--（{}）",
                self.name,
                if self.message.is_empty() {
                    format!("{:?}", self.status)
                } else {
                    self.message.clone()
                }
            ),
            Some(percent) => {
                let charging = if self.status == ReadingStatus::Charging {
                    "，充电中"
                } else {
                    ""
                };
                if self.source.is_empty() {
                    format!("{}：{percent}%{charging}", self.name)
                } else {
                    format!("{}：{percent}%{charging}（数据来源：{}）", self.name, self.source)
                }
            }
        }
    }
}

/// Parses flexible hexadecimal request text.
pub fn parse_hex(text: &str) -> Result<Vec<u8>> {
    let mut cleaned = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '0' && matches!(chars.peek(), Some('x' | 'X')) {
            chars.next();
            continue;
        }
        if !matches!(ch, ' ' | '\t' | '\r' | '\n' | ',' | ';' | ':' | '_' | '-') {
            cleaned.push(ch);
        }
    }
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if cleaned.len() % 2 != 0 {
        return Err(BatteryTrayError::Invalid("请求字节长度为奇数".to_owned()));
    }
    cleaned
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let high = (pair[0] as char)
                .to_digit(16)
                .ok_or_else(|| BatteryTrayError::Invalid("请求字节包含非十六进制字符".to_owned()))?;
            let low = (pair[1] as char)
                .to_digit(16)
                .ok_or_else(|| BatteryTrayError::Invalid("请求字节包含非十六进制字符".to_owned()))?;
            Ok(((high << 4) | low) as u8)
        })
        .collect()
}

/// Converts bytes to uppercase diagnostic hex.
pub fn hex_dump(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(" ")
}

fn bytes_match(rules: &[crate::profiles::ResponseByteMatch], response: &[u8]) -> bool {
    rules.iter().all(|rule| {
        rule.offset >= 0
            && (1..=255).contains(&rule.mask)
            && (0..=255).contains(&rule.value)
            && response
                .get(rule.offset as usize)
                .is_some_and(|byte| i32::from(*byte) & rule.mask == rule.value)
    })
}

/// Checks report identity before status flags, sleep handling, or offsets.
pub fn response_matches(profile: &DeviceProfile, response: &[u8]) -> bool {
    let cfg = &profile.response;
    (cfg.report_id < 0 || response.first().copied().map(i32::from) == Some(cfg.report_id))
        && bytes_match(&cfg.match_bytes, response)
}

/// Decodes a generic custom-HID response according to configured offsets.
pub fn decode_generic_response(profile: &DeviceProfile, response: &[u8]) -> Reading {
    let cfg = &profile.response;
    let source = format!("HID {}", profile.protocol);
    let mut reading = Reading::new(profile, None, ReadingStatus::Error, "");
    reading.source = source;
    reading.detail.insert("raw".to_owned(), Value::from(hex_dump(response)));
    reading
        .detail
        .insert("protocol".to_owned(), Value::from(profile.protocol.clone()));
    if !response_matches(profile, response) {
        reading.message = "响应与电量查询不匹配".to_owned();
        reading.detail.insert("matched".to_owned(), Value::Bool(false));
        reading.detail.insert("failure_reason".into(), "identity_mismatch".into());
        return reading;
    }
    reading.detail.insert("matched".to_owned(), Value::Bool(true));
    // Status-only replies may be shorter than a successful battery report.
    for (rules, status, reason, message) in [
        (&cfg.busy_bytes, ReadingStatus::Busy, "device_busy", "设备返回忙状态"),
        (&cfg.offline_bytes, ReadingStatus::Offline, "device_offline", "设备报告离线或休眠"),
    ] {
        let alternative = status == ReadingStatus::Offline
            && cfg
                .offline_any
                .iter()
                .any(|group| !group.is_empty() && bytes_match(group, response));
        if alternative || (!rules.is_empty() && bytes_match(rules, response)) {
            reading.status = status;
            reading.message = message.into();
            reading.detail.insert("failure_reason".into(), reason.into());
            return reading;
        }
    }
    if cfg.battery_offset < 0 {
        reading.detail.insert("failure_reason".into(), "missing_offset".into());
        reading.message = "尚未确定电量偏移".to_owned();
        return reading;
    }
    let byte_count = i32::from(cfg.battery_bytes.max(1));
    let max_offset = crate::profiles::last_response_offset(profile);
    if max_offset < 0 || response.len() <= max_offset as usize {
        reading.detail.insert("failure_reason".into(), "short_response".into());
        reading.message = format!("响应长度不足（需要至少 {} 字节，实际 {}）", max_offset + 1, response.len());
        return reading;
    }
    if cfg.valid_offset >= 0 && cfg.valid_equals >= 0 {
        let valid = response[cfg.valid_offset as usize] == cfg.valid_equals as u8;
        reading.detail.insert("valid".to_owned(), Value::from(valid));
        if !valid {
            reading.status = ReadingStatus::Error;
            reading.detail.insert("failure_reason".into(), "invalid_status".into());
            reading.message = "设备尚未返回有效电量".to_owned();
            return reading;
        }
    }
    if cfg.online_offset >= 0 && cfg.online_equals >= 0 {
        let online = response[cfg.online_offset as usize] == cfg.online_equals as u8;
        reading.detail.insert("online".to_owned(), Value::from(online));
        if !online {
            reading.status = ReadingStatus::Offline;
            reading.message = "设备未连接或不在线".to_owned();
            reading.detail.insert("failure_reason".into(), "device_offline".into());
            return reading;
        }
    }
    let offset = cfg.battery_offset as usize;
    let raw = if byte_count == 2 {
        let first = u16::from(response[offset]);
        let second = u16::from(response[offset + 1]);
        if cfg.battery_endian == "be" {
            (first << 8) | second
        } else {
            first | (second << 8)
        }
    } else {
        u16::from(response[offset])
    };
    let masked = if cfg.battery_mask == 0 { raw } else { raw & cfg.battery_mask };
    let value = masked >> cfg.battery_shift.min(15);
    if cfg.invalid_raw.contains(&i32::from(value)) {
        reading.message = format!("设备返回已配置的无效电量原值 {value}");
        reading.detail.insert("failure_reason".into(), "invalid_raw".into());
        reading.detail.insert("battery_raw".into(), value.into());
        return reading;
    }
    let scaled = f64::from(value) * cfg.battery_scale + f64::from(cfg.battery_adjust);
    if !scaled.is_finite() {
        reading.detail.insert("failure_reason".into(), "invalid_scale".into());
        reading.message = "电量字段解析失败".to_owned();
        return reading;
    }
    let percent = if cfg.battery_round == "floor" {
        scaled.floor()
    } else {
        scaled.round()
    } as i32;
    reading.detail.insert("battery_raw".to_owned(), Value::from(value));
    reading
        .detail
        .insert("battery_bytes".to_owned(), Value::from(cfg.battery_bytes.max(1)));
    reading
        .detail
        .insert("battery_offset".to_owned(), Value::from(cfg.battery_offset));
    if !(0..=100).contains(&percent) {
        reading.detail.insert("failure_reason".into(), "percent_out_of_range".into());
        reading.message = format!("电量值超出范围：{percent}");
        return reading;
    }
    reading.percent = Some(percent as u8);
    reading.status = ReadingStatus::Ok;
    if cfg.charging_offset >= 0 && cfg.charging_mask > 0 {
        let value = response[cfg.charging_offset as usize];
        let charging = (value & cfg.charging_mask) == cfg.charging_equals;
        reading.detail.insert("charging".to_owned(), Value::from(charging));
        if charging {
            reading.status = ReadingStatus::Charging;
        }
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::custom_profile;

    #[test]
    fn sixteen_bit_and_bitfield_battery_values_are_decoded() {
        let mut profile = custom_profile("wide", "宽字节", 11);
        profile.response.battery_offset = 2;
        profile.response.battery_bytes = 2;

        let reading = decode_generic_response(&profile, &[0x00, 0x00, 0x64, 0x00]);
        assert_eq!(reading.percent, Some(100), "little-endian 16-bit value");

        profile.response.battery_endian = "be".to_owned();
        let reading = decode_generic_response(&profile, &[0x00, 0x00, 0x00, 0x64]);
        assert_eq!(reading.percent, Some(100), "big-endian 16-bit value");

        // Low 7 bits hold the level, bit 7 is the charging flag.
        let mut packed = custom_profile("packed", "位域", 12);
        packed.response.battery_offset = 1;
        packed.response.battery_mask = 0x7F;
        packed.response.charging_offset = 1;
        packed.response.charging_mask = 0x80;
        packed.response.charging_equals = 0x80;
        let reading = decode_generic_response(&packed, &[0x00, 0xE4]);
        assert_eq!(reading.percent, Some(100));
        assert_eq!(reading.status, ReadingStatus::Charging);

        // A shifted field: bits 4..8 hold 0..15 and are scaled to percent.
        let mut shifted = custom_profile("shifted", "移位", 13);
        shifted.response.battery_offset = 0;
        shifted.response.battery_mask = 0xF0;
        shifted.response.battery_shift = 4;
        shifted.response.battery_scale = 10.0;
        let reading = decode_generic_response(&shifted, &[0x50]);
        assert_eq!(reading.percent, Some(50));

        // Two-byte values must be rejected when the frame is too short.
        let reading = decode_generic_response(&profile, &[0x00, 0x00, 0x64]);
        assert_eq!(reading.percent, None);
        assert!(reading.message.contains("响应长度不足"));
    }

    #[test]
    fn generic_decoder_handles_charging_offline_and_short_frames() {
        let mut profile = custom_profile("custom", "测试", 3);
        profile.response.battery_offset = 3;
        profile.response.valid_offset = 1;
        profile.response.valid_equals = 1;
        profile.response.online_offset = 2;
        profile.response.online_equals = 0;
        profile.response.charging_offset = 4;
        profile.response.charging_mask = 1;
        profile.response.charging_equals = 1;
        let charging = decode_generic_response(&profile, &[0, 1, 0, 87, 1]);
        assert_eq!(charging.percent, Some(87));
        assert_eq!(charging.status, ReadingStatus::Charging);
        let offline = decode_generic_response(&profile, &[0, 1, 1, 87, 0]);
        assert_eq!(offline.status, ReadingStatus::Offline);
        let short = decode_generic_response(&profile, &[0, 1]);
        assert_eq!(short.status, ReadingStatus::Error);
        assert!(short.message.contains("长度不足"));
    }

    #[test]
    fn hex_parser_accepts_separators_and_rejects_bad_input() {
        assert_eq!(parse_hex("0x4B, 80;27_00").unwrap_or_default(), [0x4B, 0x80, 0x27, 0]);
        assert!(parse_hex("ABC").is_err());
        assert!(parse_hex("GG").is_err());
        assert_eq!(parse_hex(" ").unwrap_or_default(), Vec::<u8>::new());
    }

    #[test]
    fn response_identity_and_validity_precede_battery_and_online_state() {
        use crate::profiles::ResponseByteMatch;
        let mut profile = custom_profile("matched", "Device", 1);
        profile.response.battery_offset = 4;
        profile.response.report_id = 3;
        profile.response.match_bytes = vec![
            ResponseByteMatch { offset: 1, mask: 0xF0, value: 0x10 },
            ResponseByteMatch { offset: 2, mask: 255, value: 7 },
        ];
        assert_eq!(decode_generic_response(&profile, &[3, 0x12, 7, 0, 73]).percent, Some(73));
        for data in [&[4, 0x12, 7, 0, 73][..], &[3, 0x12, 8, 0, 73], &[3, 0x12]] {
            let reading = decode_generic_response(&profile, data);
            assert_eq!(reading.percent, None);
            assert_eq!(reading.detail["matched"], false);
        }
        profile.response.valid_offset = 3;
        profile.response.valid_equals = 1;
        profile.response.online_offset = 3;
        profile.response.online_equals = 1;
        let invalid = decode_generic_response(&profile, &[3, 0x12, 7, 0, 73]);
        assert_eq!(invalid.status, ReadingStatus::Error);
        assert_eq!(invalid.detail["valid"], false);
    }

    #[test]
    fn floor_reproduces_vendor_percent_for_all_byte_values() {
        let mut profile = custom_profile("floor", "Device", 1);
        profile.response.battery_scale = 100.0 / 255.0;
        profile.response.battery_round = "floor".to_owned();
        for raw in 0_u8..=255 {
            let reading = decode_generic_response(&profile, &[raw]);
            assert_eq!(reading.percent, Some((f64::from(raw) / 255.0 * 100.0).floor() as u8), "raw={raw}");
        }
    }
}
