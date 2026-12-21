//! HID++ 2.x ROOT discovery and battery reads (0x1004, then 0x1000).
//!
//! Wire contract: Logitech Web Connect main.js, Feature0000/1000/1004,
//! GetProtocolVersionRequest and HidppFapRequest. No feature index is persisted:
//! each poll discovers it again, including after receiver reconnects.
//! SOC capability and charging enums are cross-checked against Linux
//! drivers/hid/hid-logitech-hidpp.c (Unified Battery protocol definitions).
use crate::battery::HidDevice;
use crate::profiles::DeviceProfile;
use crate::protocol::{hex_dump, Reading, ReadingStatus};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

static SOFTWARE_ID: AtomicU8 = AtomicU8::new(0);

struct Query<'a> {
    device: &'a mut dyn HidDevice,
    slot: u8,
    timeout_ms: u32,
    trace: Vec<Value>,
}

impl Query<'_> {
    fn exchange(&mut self, feature: u8, function: u8, payload: [u8; 3]) -> Result<Vec<u8>, String> {
        let software = SOFTWARE_ID.fetch_add(1, Ordering::Relaxed) % 15 + 1;
        let request = [
            0x10,
            self.slot,
            feature,
            function << 4 | software,
            payload[0],
            payload[1],
            payload[2],
        ];
        let mut record = json!({"sent_hex": hex_dump(&request), "device_index": self.slot});
        let result = (|| {
            if !self.device.write_output(&request).map_err(|error| error.to_string())? {
                return Err("HID++ Output 查询失败".to_owned());
            }
            let deadline = Instant::now() + Duration::from_millis(u64::from(self.timeout_ms));
            while Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now()).as_millis().max(1) as u32;
                let Some(response) = self.device.read_input(remaining).map_err(|error| error.to_string())? else {
                    break;
                };
                if response.len() < 7
                    || ![0x10, 0x11].contains(&response[0])
                    || response[1] != self.slot
                    || (response[0] == 0x11 && response.len() < 20)
                {
                    continue;
                }
                if response[2] == feature && response[3] == request[3] {
                    record["received_hex"] = hex_dump(&response).into();
                    return Ok(response);
                }
                if [0x8F, 0xFF].contains(&response[2]) && response[3] == feature && response[4] == request[3] {
                    record["received_hex"] = hex_dump(&response).into();
                    return Err(format!("HID++ 错误 0x{:02X}", response[5]));
                }
            }
            Err("HID++ 查询超时；请唤醒设备并检查接口".to_owned())
        })();
        if let Err(error) = &result {
            record["error"] = error.clone().into();
        }
        self.trace.push(record);
        result
    }

    fn battery(&mut self) -> Result<(u16, Vec<u8>), String> {
        // A version ping both verifies HID++ 2.x and wakes its request channel.
        let ping = self.exchange(0, 1, [0, 0, 0x5A])?;
        if ping[4] < 2 || ping[6] != 0x5A {
            return Err("设备未确认 HID++ 2.x；不继续发送功能查询".to_owned());
        }
        for (feature_id, function) in [(0x1004_u16, 1), (0x1000, 0)] {
            let descriptor = self.exchange(0, 0, [(feature_id >> 8) as u8, feature_id as u8, 0])?;
            let index = descriptor[4];
            if index != 0 {
                if feature_id == 0x1004 {
                    let capability = self.exchange(index, 0, [0, 0, 0])?;
                    if capability[5] & 2 == 0 {
                        continue;
                    }
                }
                return self
                    .exchange(index, function, [0, 0, 0])
                    .map(|response| (feature_id, response));
            }
        }
        Err("设备未提供 HID++ 0x1004 / 0x1000 电池功能".to_owned())
    }
}

pub(crate) fn read(profile: &DeviceProfile, device: &mut dyn HidDevice) -> Reading {
    let slots = match profile.request.device_index {
        Some(index) if (1..=6).contains(&index) || index == 255 => vec![index as u8],
        None => vec![255, 1, 2, 3, 4, 5, 6],
        _ => return Reading::new(profile, None, ReadingStatus::Error, "无效 HID++ device_index"),
    };
    let timeout_ms = if profile.request.device_index.is_some() {
        profile.request.timeout_ms.clamp(50, 2000)
    } else {
        profile.request.timeout_ms.clamp(50, 250)
    };
    let mut query = Query { device, slot: 255, timeout_ms, trace: Vec::new() };
    let mut found = Vec::new();
    let mut last_error = String::new();
    for slot in slots {
        query.slot = slot;
        match query.battery() {
            Ok((feature, response)) => found.push((slot, feature, response)),
            Err(error) => last_error = error,
        }
    }
    let mut reading = Reading::new(profile, None, ReadingStatus::Offline, &last_error);
    reading.source = "Logitech HID++".to_owned();
    reading.detail.insert("exchanges".to_owned(), query.trace.into());
    if found.len() > 1 {
        reading.status = ReadingStatus::Error;
        reading.message = "接收器有多个电池设备，请明确 request.device_index 后再读取".to_owned();
        reading
            .detail
            .insert("device_indices".to_owned(), found.iter().map(|item| item.0).collect::<Vec<_>>().into());
        return reading;
    }
    let Some((slot, feature, response)) = found.pop() else {
        return reading;
    };
    reading.detail.insert("device_index".to_owned(), slot.into());
    reading
        .detail
        .insert("feature_id".to_owned(), format!("0x{feature:04X}").into());
    reading.detail.insert("raw".to_owned(), hex_dump(&response).into());
    let level = response[4];
    let state = response[6];
    if level > 100 {
        reading.message = "HID++ 没有返回有效百分比（不使用电量等级代替百分比）".to_owned();
        return reading;
    }
    let charging = if feature == 0x1000 {
        if state > 4 && state != 8 {
            reading.status = ReadingStatus::Error;
            reading.message = format!("HID++ 电池状态异常：{state}");
            return reading;
        }
        matches!(state, 1 | 2 | 4 | 8)
    } else {
        // Unified Battery: 0 discharging, 1 charging, 2 slow, 3 complete, 4 error.
        reading.detail.insert("charging_status".to_owned(), state.into());
        if state >= 4 {
            reading.status = ReadingStatus::Error;
            reading.message = format!("HID++ 电池状态异常：{state}");
            return reading;
        }
        matches!(state, 1 | 2)
    };
    reading.percent = Some(level);
    reading.status = if charging {
        ReadingStatus::Charging
    } else {
        ReadingStatus::Ok
    };
    reading.message = format!("HID++ 0x{feature:04X}，设备槽位 {slot}");
    reading
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;
    use crate::profiles::custom_profile;
    use std::collections::VecDeque;

    struct Device {
        slots: Vec<u8>,
        feature: u16,
        index: u8,
        capability_flags: u8,
        level: u8,
        charge: u8,
        version: u8,
        long_reply: bool,
        replies: VecDeque<Vec<u8>>,
        sent: Vec<Vec<u8>>,
    }

    impl HidDevice for Device {
        fn set_feature(&mut self, _: &[u8]) -> Result<bool> {
            Ok(false)
        }
        fn get_feature(&mut self, _: Option<usize>, _: u8) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn write_output(&mut self, request: &[u8]) -> Result<bool> {
            self.sent.push(request.to_vec());
            if !self.slots.contains(&request[1]) {
                return Ok(true);
            }
            let mut response = request.to_vec();
            if request[2] == 0 && request[3] >> 4 == 1 {
                response[4] = self.version;
            } else if request[2] == 0 {
                response[4] = if u16::from_be_bytes([request[4], request[5]]) == self.feature {
                    self.index
                } else {
                    0
                };
            } else if self.feature == 0x1004 && request[3] >> 4 == 0 {
                response[4] = 15;
                response[5] = self.capability_flags;
            } else {
                response[4] = self.level;
                response[5] = 8;
                response[6] = self.charge;
            }
            if self.long_reply {
                response[0] = 0x11;
                response.resize(20, 0);
                self.replies.push_back(response[..7].to_vec());
            }
            let mut wrong = response.clone();
            wrong[3] ^= 1;
            wrong[4] = 99;
            self.replies.push_back(wrong);
            self.replies.push_back(response);
            Ok(true)
        }
        fn read_input(&mut self, _: u32) -> Result<Option<Vec<u8>>> {
            Ok(self.replies.pop_front())
        }
    }

    fn device(slots: Vec<u8>, feature: u16, index: u8) -> Device {
        Device {
            slots,
            feature,
            index,
            capability_flags: 2,
            level: 73,
            charge: 0,
            version: 2,
            long_reply: false,
            replies: VecDeque::new(),
            sent: Vec::new(),
        }
    }

    #[test]
    fn discovers_index_again_and_ignores_wrong_transaction() {
        let profile = custom_profile("logi", "Logitech", 1);
        for (index, long) in [(7, false), (19, true)] {
            let mut device = device(vec![2], 0x1004, index);
            device.long_reply = long;
            let reading = read(&profile, &mut device);
            assert_eq!(reading.percent, Some(73));
            assert_eq!(reading.detail["device_index"], 2);
            assert!(device.sent.iter().all(|frame| frame.len() == 7 && frame[0] == 0x10));
            assert!(device.sent.iter().any(|frame| frame[2] == index && frame[3] >> 4 == 1));
        }
    }

    #[test]
    fn falls_back_to_1000_and_rejects_ambiguous_slots() {
        let mut profile = custom_profile("logi", "Logitech", 1);
        let mut multiple = device(vec![1, 2], 0x1000, 9);
        let reading = read(&profile, &mut multiple);
        assert_eq!(reading.percent, None);
        assert!(reading.message.contains("多个"));
        profile.request.device_index = Some(2);
        let reading = read(&profile, &mut multiple);
        assert_eq!(reading.percent, Some(73));
        assert_eq!(reading.detail["feature_id"], "0x1000");
    }

    #[test]
    fn unified_battery_requires_percentage_capability_and_valid_status() {
        let mut profile = custom_profile("logi", "Logitech", 1);
        profile.request.device_index = Some(255);
        let mut device = device(vec![255], 0x1004, 7);
        device.capability_flags = 0;
        assert_eq!(read(&profile, &mut device).percent, None);
        device.capability_flags = 2;
        device.level = 255;
        assert_eq!(read(&profile, &mut device).percent, None);
        device.level = 73;
        device.charge = 1;
        assert_eq!(read(&profile, &mut device).status, ReadingStatus::Charging);
        device.charge = 4;
        assert_eq!(read(&profile, &mut device).status, ReadingStatus::Error);
        device.version = 1;
        device.sent.clear();
        assert_eq!(read(&profile, &mut device).percent, None);
        assert_eq!(device.sent.len(), 1);
    }
}
