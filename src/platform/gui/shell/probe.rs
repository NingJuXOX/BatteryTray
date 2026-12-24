//! Animation hitch probe (`--anim-probe`), compiled only with the `anim-probe` feature.

use super::{Shell, CH_LIGHT, THEME_ID};
use ningora::anim::TrackId;
use ningora::theme::ThemeMode;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

const PROBE_ROUNDS: u8 = 8;

// Closing the window before the report is written cannot count as a pass.
static PROBE_EXIT: AtomicI32 = AtomicI32::new(1);

/// Exit code written by the last `--anim-probe` run. 0 is clean, 1 is a hitch.
pub(crate) fn probe_exit_code() -> i32 {
    PROBE_EXIT.load(Ordering::SeqCst)
}

pub(super) enum ProbeAction {
    None,
    NavDown,
    NavUp,
    Theme,
    Finish,
}

pub(super) struct Probe {
    inject: bool,
    started: Option<Instant>,
    pub(super) idle_until: Option<Instant>,
    idle_frames: usize,
    rounds: u8,
    pub(super) prepare_us: Vec<u128>,
    pub(super) warmup_left: u8,
    round: u8,
    segment: u8,
    arm: Option<u8>,
    seg_index: u16,
    settle_frames: u8,
    samples: Vec<ningora::hitch::Presented>,
    pub(super) paint: Option<(Instant, Instant)>,
    timings: Vec<(Duration, Duration)>,
    pub(super) done: bool,
    timed_out: bool,
}

impl Probe {
    pub(super) fn from_args() -> Option<Self> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if !args.iter().any(|item| item == "--anim-probe") {
            return None;
        }
        let mut probe = Self::new(args.iter().any(|item| item == "--inject"));
        if args.iter().any(|item| item == "--probe-idle") {
            probe.idle_until = Some(Instant::now() + Duration::from_secs(10));
        }
        if args.iter().any(|item| item == "--probe-long") {
            probe.rounds = 64;
        }
        Some(probe)
    }

    fn new(inject: bool) -> Self {
        Self {
            inject,
            started: None,
            idle_until: None,
            idle_frames: 0,
            rounds: PROBE_ROUNDS,
            prepare_us: Vec::new(),
            warmup_left: 3,
            round: 0,
            segment: 0,
            arm: None,
            seg_index: 0,
            settle_frames: 0,
            samples: Vec::new(),
            paint: None,
            timings: Vec::new(),
            done: false,
            timed_out: false,
        }
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(20 * u64::from(self.rounds) / u64::from(PROBE_ROUNDS))
    }

    fn timing_report(&self) -> String {
        // Unlike the hitch detector, include the first interval and segment
        // boundaries. A stable slow cadence can pass hitch detection.
        let mut gaps = Vec::new();
        let mut paint = Vec::new();
        let mut submit = Vec::new();
        let mut total = Vec::new();
        for pair in self.samples.windows(2).filter(|pair| pair[1].segment != 0) {
            gaps.push((pair[1].t_us - pair[0].t_us).max(0) as u128);
        }
        for &(draw, end) in &self.timings {
            paint.push(draw.as_micros());
            submit.push(end.as_micros());
            total.push((draw + end).as_micros());
        }
        let over = gaps.iter().filter(|&&gap| gap > 10_000).count();
        let mut text = format!("budget_us=10000 intervals={} over_budget={over}\n", gaps.len());
        for (name, mut values) in [
            ("interval", gaps),
            ("prepare", self.prepare_us.clone()),
            ("paint", paint),
            ("uia_end_draw", submit),
            ("combined", total),
        ] {
            if values.is_empty() {
                continue;
            }
            values.sort_unstable();
            let n = values.len();
            let percentile = |p: usize| values[(n * p).div_ceil(100) - 1];
            text.push_str(&format!(
                "timing={name} count={n} p50_us={} p95_us={} max_us={}\n",
                percentile(50),
                percentile(95),
                values[n - 1]
            ));
        }
        text
    }
}

impl Shell {
    pub(super) fn probe_hot(&self) -> bool {
        self.probe
            .as_ref()
            .is_some_and(|probe| !probe.done && probe.idle_until.is_none())
    }

    pub(super) fn record_probe(&mut self, at: Instant) -> ProbeAction {
        let (top, bottom) = self.indicator.span();
        let light = self.anim.get(TrackId::new(THEME_ID, CH_LIGHT));
        let marker_settled = self.indicator.settled();
        let theme_done = self.theme_settled();
        let Some(probe) = self.probe.as_mut() else {
            return ProbeAction::None;
        };
        if probe.idle_until.is_some() {
            probe.idle_frames += 1;
            return ProbeAction::None;
        }
        if probe.started.is_none() {
            probe.started = Some(at);
        }
        let origin = probe.started.unwrap_or(at);
        let elapsed = at.saturating_duration_since(origin);
        let t_us = i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX);
        if elapsed > probe.timeout() {
            probe.timed_out = true;
            probe.done = true;
            return ProbeAction::Finish;
        }
        if probe.warmup_left > 0 {
            probe.warmup_left -= 1;
            probe
                .samples
                .push(ningora::hitch::Presented { t_us, top, bottom, light, round: 0, segment: 0 });
            if probe.warmup_left == 0 {
                return ProbeAction::NavDown;
            }
            return ProbeAction::None;
        }
        if let Some(segment) = probe.arm.take() {
            probe.segment = segment;
            probe.seg_index = 0;
            probe.settle_frames = 0;
        }
        let segment = probe.segment;
        let round = probe.round;
        if let Some((start, end)) = probe.paint.take() {
            probe.timings.push((end.duration_since(start), at.duration_since(end)));
        }
        probe
            .samples
            .push(ningora::hitch::Presented { t_us, top, bottom, light, round, segment });
        probe.seg_index = probe.seg_index.saturating_add(1);
        if probe.inject && round == 0 && segment == 1 && probe.seg_index == 4 {
            std::thread::sleep(Duration::from_millis(40));
        }
        let settled = if segment == 3 { theme_done } else { marker_settled };
        if settled {
            probe.settle_frames = probe.settle_frames.saturating_add(1);
        } else {
            probe.settle_frames = 0;
        }
        if probe.settle_frames < 2 {
            return ProbeAction::None;
        }
        match segment {
            1 => ProbeAction::NavUp,
            2 => ProbeAction::Theme,
            3 => {
                probe.round = probe.round.saturating_add(1);
                if probe.round >= probe.rounds {
                    probe.done = true;
                    ProbeAction::Finish
                } else {
                    ProbeAction::NavDown
                }
            }
            _ => ProbeAction::NavDown,
        }
    }

    pub(super) fn apply_probe(&mut self, action: ProbeAction) {
        match action {
            ProbeAction::None => {}
            ProbeAction::NavDown => {
                self.show_page("connect");
                if let Some(probe) = self.probe.as_mut() {
                    probe.arm = Some(1);
                    probe.settle_frames = 0;
                }
            }
            ProbeAction::NavUp => {
                self.show_page("devices");
                if let Some(probe) = self.probe.as_mut() {
                    probe.arm = Some(2);
                    probe.settle_frames = 0;
                }
            }
            ProbeAction::Theme => {
                let light = self.theme.wants_light();
                self.theme.mode = if light { ThemeMode::Dark } else { ThemeMode::Light };
                self.theme.sync(&mut self.anim);
                if let Some(probe) = self.probe.as_mut() {
                    probe.arm = Some(3);
                    probe.settle_frames = 0;
                }
            }
            ProbeAction::Finish => self.finish_probe(),
        }
    }

    fn finish_probe(&mut self) {
        let Some(probe) = self.probe.as_mut() else {
            return;
        };
        probe.done = true;
        let mut text = ningora::hitch::report(&probe.samples);
        text.push_str(&probe.timing_report());
        text.push_str(&format!(
            "devices={} custom={} readings={} idle_frames={}\n",
            self.state.cards.len(),
            self.state
                .cards
                .iter()
                .filter(|card| !card.device.icon_path.is_empty())
                .count(),
            self.state.cards.iter().filter(|card| card.percent.is_some()).count(),
            probe.idle_frames,
        ));
        if probe.timed_out {
            let line = format!(
                "FAIL timeout round={} segment={} frame=0 dt_ms={}.0 median_ms=0.0\n",
                probe.round,
                ningora::hitch::segment_name(probe.segment),
                probe.timeout().as_millis(),
            );
            text.insert_str(0, &line);
        }
        let failed = probe.timed_out || ningora::hitch::failed(&probe.samples);
        let report = std::env::var_os("BATTERYTRAY_PROBE_REPORT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("battery-tray-anim-probe.txt"));
        let directory = report.parent().unwrap_or_else(|| Path::new("."));
        if std::fs::create_dir_all(directory)
            .and_then(|()| std::fs::write(&report, &text))
            .is_err()
        {
            PROBE_EXIT.store(1, Ordering::SeqCst);
            println!("anim-probe report write failed");
            return;
        }
        PROBE_EXIT.store(if failed { 1 } else { 0 }, Ordering::SeqCst);
        for line in text.lines() {
            if !line.starts_with("sample ") {
                println!("{line}");
            }
        }
        println!("report={}", report.display());
    }
}

#[cfg(test)]
mod tests {
    use super::Probe;
    use std::time::Duration;

    #[test]
    fn probe_budget_counts_first_frame_and_transitions_but_not_warmup() {
        let mut probe = Probe::new(false);
        for (segment, t_us) in [(0, 0), (0, 30_000), (1, 41_000), (1, 51_000), (2, 63_000)] {
            probe
                .samples
                .push(ningora::hitch::Presented { t_us, segment, top: 0.0, bottom: 0.0, light: 0.0, round: 0 });
        }
        probe.timings = vec![(Duration::from_micros(20), Duration::from_micros(30)); 3];
        let report = probe.timing_report();
        assert!(report.contains("intervals=3 over_budget=2"), "{report}");
        assert!(report.contains("timing=interval count=3 p50_us=11000 p95_us=12000 max_us=12000"), "{report}");
        assert!(report.contains("timing=combined count=3 p50_us=50"), "{report}");
    }
}
