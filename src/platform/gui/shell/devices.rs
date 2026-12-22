//! Bind the Devices grid to the latest tray snapshot. The card and animation
//! are drawn by ningora. A drag keeps each track attached to its device key.
use super::super::studio::Card;
use super::*;
use crate::protocol::ReadingStatus;
use ningora::prelude::{col, Align, Justify, View};
use ningora::widgets::{PowerCard, PowerTone};
use std::collections::HashMap;

pub(super) const STYLES: [(GaugeStyle, &str, &str); 3] = [
    (GaugeStyle::Orbit, "orbit", "星轨"),
    (GaugeStyle::Tide, "tide", "潮汐"),
    (GaugeStyle::Pulse, "pulse", "脉冲"),
];

pub(super) struct Gauges {
    pub style: GaugeStyle,
    pub animate: bool,
    pub high_contrast: bool,
    tracks: HashMap<String, GaugeMotion>,
    pub preview: GaugeMotion,
}

impl Gauges {
    pub fn new(style: GaugeStyle, animate: bool, high_contrast: bool, state: &PanelState) -> Self {
        let mut gauges = Self { style, animate, high_contrast, tracks: HashMap::new(), preview: GaugeMotion::still(Some(76)) };
        gauges.sync(state);
        gauges
    }

    pub fn sync(&mut self, state: &PanelState) {
        // No animation track for missing readings. Zero is a valid reading.
        self.tracks.retain(|key, _| {
            state
                .cards
                .iter()
                .any(|card| card.device.key == *key && displayed_percent(card).is_some())
        });
        for (index, card) in state.cards.iter().enumerate() {
            let key = &card.device.key;
            let Some(percent) = displayed_percent(card) else {
                continue;
            };
            if let Some(track) = self.tracks.get_mut(key) {
                track.retarget(percent);
            } else {
                let mut track = GaugeMotion::still(Some(percent));
                if state.page == "devices" {
                    track.reveal(index);
                }
                self.tracks.insert(key.clone(), track);
            }
        }
    }

    pub fn enter(&mut self, page: &str, state: &PanelState) {
        if page == "devices" {
            for (index, card) in state.cards.iter().enumerate() {
                if let Some(m) = self.tracks.get_mut(&card.device.key) {
                    m.reveal(index);
                }
            }
        }
    }

    pub fn highlight(&mut self) {
        for track in self.tracks.values_mut() {
            track.highlight();
        }
    }

    pub fn hover(&mut self, key: &str) {
        if let Some(track) = key.strip_prefix("device-").and_then(|k| self.tracks.get_mut(k)) {
            track.highlight();
        }
    }

    pub fn enabled(&self) -> bool {
        self.animate && !self.high_contrast
    }

    pub fn moving(&self, page: &str) -> bool {
        self.enabled()
            && match page {
                "devices" => self.tracks.values().any(|m| m.moving()),
                "settings" => self.preview.moving(),
                _ => false,
            }
    }

    pub fn tick(&mut self, page: &str, dt: f32) -> bool {
        if !self.enabled() {
            return false;
        }
        match page {
            "settings" => self.preview.tick(dt),
            "devices" => {
                let mut changed = false;
                for track in self.tracks.values_mut() {
                    changed |= track.tick(dt);
                }
                changed
            }
            _ => false,
        }
    }
}

/// Cache one image per DPI instead of decoding it while resizing or dragging.
pub(super) fn artwork_px(dpi: u32) -> u32 {
    (264 * dpi / 96).clamp(192, 512)
}

fn displayed_percent(card: &Card) -> Option<u8> {
    card.percent
        .filter(|_| card.device.enabled && card.status != ReadingStatus::Disabled)
}

fn power_state(card: &Card, stale: bool) -> (&'static str, PowerTone) {
    use ReadingStatus::*;
    if !card.device.enabled || card.status == Disabled {
        return ("已停用", PowerTone::Muted);
    }
    if stale {
        return ("已过期", PowerTone::Muted);
    }
    match card.status {
        Charging => ("充电中", PowerTone::Charging),
        Ok if card.percent.is_some_and(|n| n <= card.device.low_percent) => ("低电量", PowerTone::Low),
        Ok if card.percent.is_some() => ("已连接", PowerTone::Normal),
        Offline | NotFound => ("未连接", PowerTone::Muted),
        Sleeping => ("休眠中", PowerTone::Muted),
        Busy => ("设备忙", PowerTone::Muted),
        Error => ("读取失败", PowerTone::Muted),
        Unsupported => ("不支持", PowerTone::Muted),
        _ => ("等待读取", PowerTone::Muted),
    }
}

impl Shell {
    pub(super) fn devices_summary(&self) -> String {
        if self.state.cards.is_empty() {
            return String::new();
        }
        let updated = summary_line(self.state.sequence, self.state.published_ms, self.state.stale);
        if self.state.cards.len() == 1 || self.state.stale {
            return updated;
        }
        let low = self
            .state
            .cards
            .iter()
            .filter(|card| power_state(card, false).1 == PowerTone::Low)
            .count();
        if low == 0 {
            updated
        } else {
            format!("{low} 台低电量  ·  {updated}")
        }
    }

    pub(super) fn devices_view(&self, origin: Rect) -> View<UiMessage> {
        const GAP: f32 = 16.;
        let cards = &self.state.cards;
        if cards.is_empty() {
            let add = View::primary_button("接入第一台设备", UiMessage::Activate(ID_ADD))
                .key("devices-empty-add")
                .width(160.0)
                .height(38.0);
            let empty = col![
                View::custom(260., 128., |paint, rect, _| widgets::device_group(paint, rect)),
                View::empty_state("还没有设备", "接入后即可在托盘查看电量").padding(0.0),
                add,
            ]
            .align_items(Align::Center)
            .gap(18.0);
            return View::center(empty).min_height(origin.h);
        }
        let space = origin.w - 20.;
        // Use the fewest columns that keep the same row count: 5 devices
        // fit better as 3 + 2 than as 4 + 1 on a wide monitor.
        let fit = (((space + GAP) / (290. + GAP)) as usize).clamp(1, cards.len());
        let columns = cards.len().div_ceil(cards.len().div_ceil(fit));
        let width = ((space + GAP) / columns as f32 - GAP).min(488.);
        let height = if cards.len() <= columns {
            (width * 1.055).min((origin.h - 20.).max(280.))
        } else {
            width.min(((origin.h - 20. - GAP) * 0.5).max(242.))
        };
        let mut root = View::column().width_percent(100.).padding_xy(10., 10.).gap(GAP);
        for start in (0..cards.len()).step_by(columns) {
            let row =
                View::row()
                    .height(height)
                    .gap(GAP)
                    .justify_content(if width >= 488. { Justify::Center } else { Justify::Start });
            let range = start..(start + columns).min(cards.len());
            root = root.child(row.children(range.map(|i| self.device_card(i, origin, width, height))));
        }
        root
    }

    fn device_card(&self, index: usize, origin: Rect, width: f32, height: f32) -> View<UiMessage> {
        let state = Rc::clone(&self.state);
        let card = &self.state.cards[index];
        let key = &card.device.key;
        let (status, tone) = power_state(card, self.state.stale);
        let percent = displayed_percent(card);
        let caption = match percent {
            None => "暂无电量",
            Some(_) if tone == PowerTone::Muted => "上次电量",
            Some(_) => "剩余电量",
        };
        let value = percent.map_or_else(String::new, |n| format!(" {n}%"));
        let accessible_name = format!("{}，{status}，{caption}{value}", card.device.name);
        let px = artwork_px(self.dpi);
        let style = self.gauges.style;
        let high_contrast = self.gauges.high_contrast;
        let motion = if self.gauges.enabled() {
            self.gauges
                .tracks
                .get(key)
                .copied()
                .unwrap_or_else(|| GaugeMotion::still(percent))
        } else {
            GaugeMotion::still(percent)
        };
        let renderer = move |paint: &mut widgets::Paint<'_>, rect: Rect, visual: Visual| {
            if !overlaps(rect, origin) {
                return;
            }
            let device = &state.cards[index].device;
            let gauge = PowerCard { name: &device.name, percent, status, caption, tone, style, motion, high_contrast };
            widgets::power_card(paint, rect, visual, &gauge, |paint, area| {
                if !draw_picture(paint, area, &device.icon_path, px) {
                    widgets::power_glyph(paint, area, glyph_of(&device.icon));
                }
            });
        };
        View::custom(width, height, renderer)
            .key(format!("device-{key}"))
            .accessible_name(accessible_name)
            .accessible_description("打开这台设备的设置")
            .on_click(UiMessage::SelectDevice(key.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(key: &str, percent: Option<u8>, status: ReadingStatus) -> Card {
        let device = DeviceDraft { key: key.into(), enabled: true, low_percent: 35, ..Default::default() };
        Card { device, percent, status }
    }

    #[test]
    fn gauge_distinguishes_zero_cached_missing_and_disabled_readings() {
        let mut device = card("a", Some(35), ReadingStatus::Ok);
        assert_eq!(power_state(&device, false), ("低电量", PowerTone::Low));
        device.percent = Some(36);
        assert_eq!(power_state(&device, false).1, PowerTone::Normal);
        device.percent = Some(0);
        assert_eq!(displayed_percent(&device), Some(0));
        assert_eq!(power_state(&device, false).1, PowerTone::Low);
        device.status = ReadingStatus::Charging;
        assert_eq!(power_state(&device, false).1, PowerTone::Charging);
        assert_eq!(power_state(&device, true).1, PowerTone::Muted);
        device.status = ReadingStatus::NotFound;
        assert_eq!(power_state(&device, false), ("未连接", PowerTone::Muted));
        assert_eq!(displayed_percent(&device), Some(0));
        device.device.enabled = false;
        assert_eq!(displayed_percent(&device), None);
        assert_eq!(power_state(&device, true).0, "已停用");
        let missing = card("b", None, ReadingStatus::Unknown);
        assert_eq!(displayed_percent(&missing), None);
        assert_eq!(power_state(&missing, false).1, PowerTone::Muted);
    }

    #[test]
    fn summary_counts_only_current_low_readings() -> std::io::Result<()> {
        let dir = crate::test_support::temp_dir()?;
        let store = crate::config::ConfigStore::new(dir.path().to_owned());
        let mut shell = Shell::new(Session::open("devices", None, store));
        let state = Rc::make_mut(&mut shell.state);
        state.stale = false;
        state.sequence = 1;
        state.cards = vec![
            card("a", Some(35), ReadingStatus::Ok),
            card("b", Some(10), ReadingStatus::Charging),
            card("c", Some(5), ReadingStatus::Offline),
            card("d", Some(0), ReadingStatus::Disabled),
        ];
        assert!(shell.devices_summary().starts_with("1 台低电量"));
        Rc::make_mut(&mut shell.state).stale = true;
        assert_eq!(shell.devices_summary(), "读数已过期");
        Ok(())
    }

    #[test]
    fn tracks_follow_reordered_devices_and_sleep_when_hidden() -> std::io::Result<()> {
        let dir = crate::test_support::temp_dir()?;
        let store = crate::config::ConfigStore::new(dir.path().to_owned());
        let mut session = Session::open("devices", None, store);
        let mut snapshot = session.state();
        let state = Rc::make_mut(&mut snapshot);
        state.cards = vec![
            card("a", Some(45), ReadingStatus::Ok),
            card("b", None, ReadingStatus::Unknown),
        ];
        let mut g = Gauges::new(GaugeStyle::Orbit, true, false, state);
        assert!(g.moving("devices"));
        assert!(!g.tick("connect", 2.));
        assert!(g.tick("devices", 2.));
        assert!(!g.moving("devices"));
        g.hover("device-b");
        assert!(!g.moving("devices"));
        g.hover("device-a");
        state.cards.swap(0, 1);
        g.sync(state);
        assert!(g.tracks.get("a").is_some_and(GaugeMotion::moving));
        g.high_contrast = true;
        assert!(!g.moving("devices"));
        g.high_contrast = false;
        g.tick("devices", 2.);
        state.cards[0].percent = Some(0);
        g.sync(state);
        assert!(g.tracks.get("b").is_some_and(GaugeMotion::moving));
        g.tick("devices", 2.);
        state.cards[1].percent = Some(20);
        g.sync(state);
        assert!(g.tracks.get("a").is_some_and(GaugeMotion::moving));
        state.cards.pop();
        g.sync(state);
        assert!(!g.moving("devices"));
        assert_eq!(g.tracks.len(), 1);
        g.enter("devices", state);
        assert!(g.moving("devices"));
        g.animate = false;
        assert!(!g.tick("devices", 0.01));
        assert!(!g.moving("devices"));
        Ok(())
    }
}
