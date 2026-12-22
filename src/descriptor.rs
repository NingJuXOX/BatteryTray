//! Standard HID Battery Strength field model and pure report-descriptor parser.
//!
//! Windows discovery populates [`StandardBatteryField`] through the native HID
//! parser in `platform::hid`; [`parse_standard_battery_fields`] is the portable
//! parser for descriptor bytes supplied by other sources. A discovered field
//! only suggests a profile: a normal live read and user confirmation are still
//! required before saving.

use crate::battery::HidInterface;
use crate::profiles::{custom_profile, DeviceProfile, MatchConfig, RequestConfig, ResponseConfig};

/// Usage Page Generic Device Controls.
const PAGE_GENERIC_DEVICE_CONTROLS: u32 = 0x06;
/// Usage Battery Strength.
const USAGE_BATTERY_STRENGTH: u32 = 0x20;
const BATTERY_USAGE: u32 = (PAGE_GENERIC_DEVICE_CONTROLS << 16) | USAGE_BATTERY_STRENGTH;

/// Report type carrying a discovered battery field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportKind {
    Input,
    Feature,
}

impl ReportKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Input => "Input",
            Self::Feature => "Feature",
        }
    }

    pub fn read_mode(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Feature => "feature",
        }
    }
}

/// A standard Battery Strength field from native HID value metadata or a report descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandardBatteryField {
    pub report_kind: ReportKind,
    pub report_id: u8,
    /// Bit offset in the report payload, excluding the report-ID byte.
    pub bit_offset: u32,
    pub bit_size: u16,
    pub report_count: u32,
    pub logical_min: i32,
    pub logical_max: i32,
}

/// Battery value layout accepted by `ResponseConfig`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryLayout {
    pub report_id: i32,
    pub battery_offset: i32,
    pub battery_bytes: u8,
    pub battery_mask: u16,
    pub battery_shift: u8,
}

impl StandardBatteryField {
    /// Converts a discovered field to the existing byte/mask decoder layout.
    /// Only fields with the standard 0–100 range and an unambiguous span of at
    /// most 16 bits are accepted.
    pub fn layout(&self) -> Option<BatteryLayout> {
        if self.logical_min != 0 || self.logical_max != 100 {
            return None;
        }
        if self.bit_size == 0 || self.bit_size > 16 || self.report_count == 0 {
            return None;
        }
        let shift = self.bit_offset % 8;
        let span = shift + u32::from(self.bit_size);
        if span > 16 {
            return None;
        }
        let bytes = span.div_ceil(8) as u8;
        let low_mask = if self.bit_size == 16 {
            u32::from(u16::MAX)
        } else {
            (1_u32 << self.bit_size) - 1
        };
        let mask = (low_mask << shift) as u16;
        Some(BatteryLayout {
            report_id: i32::from(self.report_id),
            // Windows HID transfer buffers always start with the report-ID
            // byte, including the zero placeholder for unnumbered reports.
            battery_offset: 1 + (self.bit_offset / 8) as i32,
            battery_bytes: bytes,
            battery_mask: if self.bit_size == 16 && shift == 0 { 0 } else { mask },
            battery_shift: shift as u8,
        })
    }

    pub fn describe(&self) -> String {
        format!(
            "HID 标准 Battery Strength（Usage Page 0x06 / Usage 0x20），{} 报告，report_id={}，位偏移 {}，{} bit，逻辑范围 {}..{}",
            self.report_kind.label(),
            self.report_id,
            self.bit_offset,
            self.bit_size,
            self.logical_min,
            self.logical_max
        )
    }
}

/// Converts a standard battery field on a concrete HID interface into a
/// candidate `hid_exchange` profile. Returns `None` when its range or bit span
/// cannot be decoded unambiguously by the generic decoder.
pub fn profile_from_standard_battery(
    interface: &HidInterface,
    field: &StandardBatteryField,
    key: &str,
    name: &str,
    uid: u32,
) -> Option<DeviceProfile> {
    let layout = field.layout()?;
    let mut profile = custom_profile(key, name, uid);
    profile.protocol = "hid_exchange".to_owned();
    profile.match_ = MatchConfig {
        vid: interface.vendor_id,
        pid: interface.product_id,
        usage_page: Some(interface.usage_page),
        usage: Some(interface.usage),
        interface_number: interface.interface_number,
        product_contains: String::new(),
        input_len: interface.input_len,
        output_len: interface.output_len,
        feature_len: interface.feature_len,
    };
    profile.request = RequestConfig {
        output_method: "control".into(),
        input_before_output: false,
        bytes_hex: String::new(),
        settle_ms: 20,
        timeout_ms: 1000,
        feature_len: 0,
        read_len: 0,
        read_report_id: None,
        device_index: None,
        cmd: None,
        write: "none".to_owned(),
        read: field.report_kind.read_mode().to_owned(),
        attempts: 1,
        interval_ms: 0,
    };
    profile.response = ResponseConfig {
        battery_offset: layout.battery_offset,
        battery_bytes: layout.battery_bytes,
        battery_endian: "le".to_owned(),
        battery_mask: layout.battery_mask,
        battery_shift: layout.battery_shift,
        battery_scale: 1.0,
        battery_adjust: 0,
        report_id: layout.report_id,
        ..ResponseConfig::default()
    };
    Some(profile)
}

#[derive(Clone, Default)]
struct GlobalState {
    usage_page: u16,
    report_size: u32,
    report_count: u32,
    report_id: u8,
    logical_min: i32,
    logical_max: i32,
}

#[derive(Default)]
struct LocalState {
    usages: Vec<(u32, u32)>,
    usage_min: Option<u32>,
}

impl LocalState {
    fn clear(&mut self) {
        self.usages.clear();
        self.usage_min = None;
    }

    fn battery_index(&self) -> Option<u64> {
        let mut index = 0_u64;
        for &(first, last) in &self.usages {
            if first > last {
                continue;
            }
            if (first..=last).contains(&BATTERY_USAGE) {
                return Some(index + u64::from(BATTERY_USAGE - first));
            }
            index = index.checked_add(u64::from(last - first) + 1)?;
        }
        None
    }
}

fn unsigned(data: &[u8]) -> u32 {
    let mut value = 0_u32;
    for (shift, byte) in data.iter().take(4).enumerate() {
        value |= u32::from(*byte) << (shift * 8);
    }
    value
}

fn signed(data: &[u8]) -> i32 {
    let raw = unsigned(data);
    match data.len() {
        1 => i32::from(raw as u8 as i8),
        2 => i32::from(raw as u16 as i16),
        4 => raw as i32,
        _ => 0,
    }
}

fn usage_value(data: &[u8], usage_page: u16) -> u32 {
    let raw = unsigned(data);
    if data.len() == 4 {
        raw
    } else {
        (u32::from(usage_page) << 16) | (raw & 0xFFFF)
    }
}

/// Parses every standard Battery Strength field in an input or feature report.
pub fn parse_standard_battery_fields(descriptor: &[u8]) -> Vec<StandardBatteryField> {
    let mut fields = Vec::new();
    let mut global = GlobalState::default();
    let mut stack: Vec<GlobalState> = Vec::new();
    let mut local = LocalState::default();
    let mut bits = [[0_u32; 256]; 2];
    let mut position = 0_usize;
    while position < descriptor.len() {
        let prefix = descriptor[position];
        position += 1;
        if prefix == 0xFE {
            // Long item: size byte, long tag, then data.
            let Some(length) = descriptor.get(position).copied().map(usize::from) else {
                break;
            };
            position = position.saturating_add(2).saturating_add(length);
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            other => usize::from(other),
        };
        let Some(end) = position.checked_add(size) else {
            break;
        };
        let Some(data) = descriptor.get(position..end) else {
            break;
        };
        position = end;
        let kind = (prefix >> 2) & 0x03;
        let tag = prefix >> 4;
        match kind {
            1 => match tag {
                0 => global.usage_page = unsigned(data) as u16,
                1 => global.logical_min = signed(data),
                2 => global.logical_max = signed(data),
                7 => global.report_size = unsigned(data),
                8 => global.report_id = unsigned(data) as u8,
                9 => global.report_count = unsigned(data),
                10 => stack.push(global.clone()),
                11 => {
                    if let Some(previous) = stack.pop() {
                        global = previous;
                    }
                }
                _ => {}
            },
            2 => match tag {
                0 => {
                    let usage = usage_value(data, global.usage_page);
                    local.usages.push((usage, usage));
                }
                1 => local.usage_min = Some(usage_value(data, global.usage_page)),
                2 => {
                    if let Some(first) = local.usage_min.take() {
                        let last = usage_value(data, global.usage_page);
                        local.usages.push((first, last));
                    }
                }
                _ => {}
            },
            0 => {
                let is_main = matches!(tag, 8..=12);
                if !is_main {
                    continue;
                }
                let flags = unsigned(data);
                let report_kind = match tag {
                    8 => Some(ReportKind::Input),
                    11 => Some(ReportKind::Feature),
                    _ => None,
                };
                if let Some(report_kind) = report_kind {
                    let kind_index = usize::from(report_kind == ReportKind::Feature);
                    let size = global.report_size;
                    let count = global.report_count;
                    let start = bits[kind_index][usize::from(global.report_id)];
                    let is_constant = flags & 0x01 != 0;
                    let is_variable = flags & 0x02 != 0;
                    if !is_constant && (is_variable || count == 1) && size > 0 && count > 0 {
                        if let Some(index) = local.battery_index() {
                            if index < u64::from(count) {
                                let field_offset = index.saturating_mul(u64::from(size));
                                if let Ok(offset) = u32::try_from(u64::from(start) + field_offset) {
                                    if let Ok(bit_size) = u16::try_from(size) {
                                        fields.push(StandardBatteryField {
                                            report_kind,
                                            report_id: global.report_id,
                                            bit_offset: offset,
                                            bit_size,
                                            report_count: count,
                                            logical_min: global.logical_min,
                                            logical_max: global.logical_max,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    let occupied = size.saturating_mul(count);
                    let slot = &mut bits[kind_index][usize::from(global.report_id)];
                    *slot = slot.saturating_add(occupied);
                }
                local.clear();
            }
            _ => {}
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_interface() -> HidInterface {
        HidInterface {
            path: "test".to_owned(),
            vendor_id: 0x1234,
            product_id: 0x5678,
            product: "Test".to_owned(),
            manufacturer: String::new(),
            serial: String::new(),
            usage_page: 0x0006,
            usage: 0x0001,
            input_len: 8,
            output_len: 0,
            feature_len: 8,
            interface_number: 1,
        }
    }

    #[test]
    fn parses_input_field_with_report_id_and_padding() {
        let descriptor = [
            0x05, 0x06, 0x09, 0x20, 0xA1, 0x01, 0x85, 0x02, 0x05, 0x01, 0x09, 0x30, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0x05,
            0x06, 0x09, 0x20, 0x15, 0x00, 0x25, 0x64, 0x75, 0x07, 0x95, 0x01, 0x81, 0x02, 0xC0,
        ];
        let fields = parse_standard_battery_fields(&descriptor);
        assert_eq!(fields.len(), 1);
        let Some(field) = fields.first() else {
            return;
        };
        assert_eq!(field.report_kind, ReportKind::Input);
        assert_eq!(field.report_id, 2);
        assert_eq!(field.bit_offset, 16);
        assert_eq!(field.bit_size, 7);
        assert_eq!((field.logical_min, field.logical_max), (0, 100));
        assert_eq!(
            field.layout(),
            Some(BatteryLayout { report_id: 2, battery_offset: 3, battery_bytes: 1, battery_mask: 0x7F, battery_shift: 0 })
        );
    }

    #[test]
    fn feature_field_keeps_independent_offset_and_bit_shift() {
        let descriptor = [
            0x05, 0x06, 0x09, 0x20, 0xA1, 0x01, 0x85, 0x05, 0x05, 0x01, 0x09, 0x30, 0x75, 0x04, 0x95, 0x01, 0xB1, 0x03, 0x05,
            0x06, 0x09, 0x20, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0xC0,
        ];
        let fields = parse_standard_battery_fields(&descriptor);
        assert_eq!(fields.len(), 1);
        let Some(field) = fields.first() else {
            return;
        };
        assert_eq!(field.report_kind, ReportKind::Feature);
        assert_eq!(field.report_id, 5);
        assert_eq!(field.bit_offset, 4);
        assert_eq!(
            field.layout(),
            Some(BatteryLayout { report_id: 5, battery_offset: 1, battery_bytes: 2, battery_mask: 0x0FF0, battery_shift: 4 })
        );
        let Some(profile) = profile_from_standard_battery(&test_interface(), field, "discovered", "Discovered", 1) else {
            return;
        };
        assert_eq!(profile.protocol, "hid_exchange");
        assert_eq!(profile.request.write, "none");
        assert_eq!(profile.request.read, "feature");
        assert!(profile.request.bytes_hex.is_empty());
        assert_eq!(profile.response.report_id, 5);
        assert_eq!(profile.response.battery_offset, 1);
        assert_eq!(profile.response.battery_bytes, 2);
        assert_eq!(profile.response.battery_mask, 0x0FF0);
        assert_eq!(profile.response.battery_shift, 4);
    }

    #[test]
    fn usage_ranges_and_nonstandard_ranges_are_not_guessed() {
        let ranged = [
            0x05, 0x06, 0x19, 0x1F, 0x29, 0x21, 0x75, 0x08, 0x95, 0x03, 0x15, 0x00, 0x25, 0x64, 0x81, 0x02,
        ];
        let fields = parse_standard_battery_fields(&ranged);
        assert_eq!(fields.len(), 1);
        assert!(fields.first().map(|field| field.bit_offset) == Some(8));
        // This descriptor has no Report ID item. Windows still includes a zero
        // report-ID placeholder in its HID buffers, so it uses the same layout.
        assert_eq!(
            fields.first().and_then(StandardBatteryField::layout),
            Some(BatteryLayout { report_id: 0, battery_offset: 2, battery_bytes: 1, battery_mask: 0xFF, battery_shift: 0 })
        );

        let mut other_range = fields.clone();
        if let Some(field) = other_range.first_mut() {
            field.logical_max = 255;
        }
        assert!(other_range.first().and_then(StandardBatteryField::layout).is_none());
    }
}
