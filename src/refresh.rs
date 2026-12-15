use crate::policy::FailurePolicy;
use crate::protocol::{Reading, ReadingStatus};
use chrono::Local;
use std::collections::HashSet;

/// Formats a tray tooltip with acquisition time and optional cache note.
pub fn format_tooltip(reading: &Reading) -> String {
    let name = if reading.name.trim().is_empty() {
        "设备"
    } else {
        reading.name.trim()
    };
    match reading.percent {
        None => format!(
            "{}：--（{}）",
            name,
            if reading.message.trim().is_empty() {
                "读取失败"
            } else {
                reading.message.trim()
            }
        ),
        Some(percent) => {
            let stamp = reading.updated.format("%H:%M");
            if reading.message.trim().is_empty() {
                format!("{}：{percent}%（{stamp} 更新）", name)
            } else {
                format!(
                    "{}：{percent}%（{stamp} 更新，{}）",
                    name,
                    reading.message.trim()
                )
            }
        }
    }
}

/// Clips a tooltip to the 127 UTF-16 code units available in NOTIFYICONDATAW.
pub fn clip_tooltip(text: &str) -> String {
    let units = text.encode_utf16().count();
    if units <= 127 {
        return text.to_owned();
    }
    let mut output = String::new();
    let mut used = 0_usize;
    for ch in text.chars() {
        let width = ch.len_utf16();
        if used + width > 126 {
            break;
        }
        output.push(ch);
        used += width;
    }
    output.push('…');
    output
}

/// Adds suspension information without hiding the last known reading.
pub fn compose_tooltip(reading: &Reading, policy: &FailurePolicy) -> String {
    if !policy.is_suspended(&reading.key) {
        return clip_tooltip(&format_tooltip(reading));
    }
    let streak = policy.streak(&reading.key).max(1);
    let note = if reading.percent.is_some() {
        "自动刷新已暂停（左键点击手动刷新重试）".to_owned()
    } else {
        format!("连续失败 {streak} 次，已暂停自动刷新（左键点击手动刷新重试）")
    };
    let mut adjusted = reading.clone();
    adjusted.message = note;
    clip_tooltip(&format_tooltip(&adjusted))
}

/// What to do with one device's low-battery reminder.
#[derive(Debug, PartialEq, Eq)]
pub enum LowBattery {
    /// First reading of this episode is below the threshold.
    Notify,
    /// A real percent is back at or above the threshold.
    Clear,
    /// Missing percent, already notified, or reminders are off.
    Keep,
}

/// Decides whether this reading should raise a Windows notification.
///
/// `already` stays set until a later reading is at or above the threshold.
/// A missing percent does not clear it, so a sleeping device does not notify
/// again the moment it answers with the same low value.
pub fn low_battery_action(already: bool, percent: Option<u8>, threshold: u8) -> LowBattery {
    if threshold == 0 {
        return LowBattery::Clear;
    }
    let Some(percent) = percent else {
        return LowBattery::Keep;
    };
    if percent >= threshold {
        LowBattery::Clear
    } else if already {
        LowBattery::Keep
    } else {
        LowBattery::Notify
    }
}

/// One episode transition worth notifying about.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum EpisodeEvent {
    Connected,
    Disconnected,
}

/// Per-device connect/disconnect bookkeeping across refresh rounds.
///
/// The connect event fires when a device enters the connected episode: on its
/// first readable battery level, and again after a USB unplug (a debounced
/// enumeration miss). Read loss and sleep keep the episode, so a sleeping
/// device waking up never raises a connect notice.
#[derive(Default)]
pub struct PresenceEpisodes {
    pub connected: HashSet<String>,
}

impl PresenceEpisodes {
    pub fn step(
        &mut self,
        readings: &[Reading],
        absent_hit: &[String],
    ) -> Vec<(String, EpisodeEvent)> {
        let mut events = Vec::new();
        for reading in readings {
            let readable = reading.percent.is_some()
                && matches!(reading.status, ReadingStatus::Ok | ReadingStatus::Charging);
            if !readable {
                continue;
            }
            if self.connected.insert(reading.key.clone()) {
                events.push((reading.key.clone(), EpisodeEvent::Connected));
            }
        }
        for key in absent_hit {
            if self.connected.remove(key) {
                events.push((key.clone(), EpisodeEvent::Disconnected));
            }
        }
        events
    }
}

/// Creates a fallback reading for a missing device response.
pub fn missing_reading(key: &str, name: &str) -> Reading {
    Reading {
        key: key.to_owned(),
        name: name.to_owned(),
        percent: None,
        status: ReadingStatus::NotFound,
        message: "未返回该设备数据".to_owned(),
        source: String::new(),
        updated: Local::now(),
        detail: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::sample_profiles;

    #[test]
    fn tooltip_matches_legacy_format_and_utf16_limit() {
        let profile = sample_profiles()
            .into_iter()
            .next()
            .unwrap_or_else(|| unreachable!());
        let mut reading = Reading::new(&profile, Some(94), ReadingStatus::Ok, "");
        assert!(format_tooltip(&reading).contains("：94%（"));
        reading.percent = None;
        reading.message = "缓存".to_owned();
        assert_eq!(format_tooltip(&reading), "测试鼠标：--（缓存）");
        let clipped = clip_tooltip(&"字".repeat(200));
        assert_eq!(clipped.encode_utf16().count(), 127);
        assert!(clipped.ends_with('…'));
    }

    #[test]
    fn low_battery_notifies_once_until_it_recovers() {
        assert_eq!(low_battery_action(false, Some(19), 20), LowBattery::Notify);
        assert_eq!(low_battery_action(true, Some(15), 20), LowBattery::Keep);
        assert_eq!(low_battery_action(true, None, 20), LowBattery::Keep);
        assert_eq!(low_battery_action(true, Some(20), 20), LowBattery::Clear);
        assert_eq!(low_battery_action(false, Some(8), 0), LowBattery::Clear);
    }

    fn stub_reading(key: &str, percent: Option<u8>, status: ReadingStatus) -> Reading {
        Reading {
            key: key.to_owned(),
            name: key.to_owned(),
            percent,
            status,
            message: String::new(),
            source: String::new(),
            updated: Local::now(),
            detail: Default::default(),
        }
    }

    #[test]
    fn episodes_simulate_usb_plug_and_unplug() {
        let mut episodes = PresenceEpisodes::default();
        // First readable battery level of an existing device: connect notice.
        let events = episodes.step(&[stub_reading("mouse", Some(80), ReadingStatus::Ok)], &[]);
        assert_eq!(events, vec![("mouse".to_owned(), EpisodeEvent::Connected)]);
        assert!(episodes.connected.contains("mouse"));
        // Sleep/read loss: episode stays, no notice.
        assert!(episodes
            .step(&[stub_reading("mouse", None, ReadingStatus::Sleeping)], &[])
            .is_empty());
        assert!(episodes.connected.contains("mouse"));
        // Waking up without a USB unplug: no connect notice either.
        assert!(episodes
            .step(&[stub_reading("mouse", Some(79), ReadingStatus::Ok)], &[])
            .is_empty());
        assert!(episodes.connected.contains("mouse"));
        // USB enumeration miss at the debounce threshold: disconnect notice.
        let events = episodes.step(
            &[stub_reading("mouse", None, ReadingStatus::NotFound)],
            &["mouse".to_owned()],
        );
        assert_eq!(
            events,
            vec![("mouse".to_owned(), EpisodeEvent::Disconnected)]
        );
        assert!(!episodes.connected.contains("mouse"));
        // Re-plug with a readable battery: connect notice.
        let events = episodes.step(&[stub_reading("mouse", Some(42), ReadingStatus::Ok)], &[]);
        assert_eq!(events, vec![("mouse".to_owned(), EpisodeEvent::Connected)]);
        assert!(episodes.connected.contains("mouse"));
    }

    #[test]
    fn unreadable_device_without_episode_is_not_notified() {
        let mut episodes = PresenceEpisodes::default();
        // Startup without a battery value: nothing to announce.
        assert!(episodes
            .step(&[stub_reading("mouse", None, ReadingStatus::Sleeping)], &[])
            .is_empty());
        // Enumeration miss before a readable level: no disconnect notice.
        assert!(episodes.step(&[], &["mouse".to_owned()]).is_empty());
        assert!(!episodes.connected.contains("mouse"));
    }
}
