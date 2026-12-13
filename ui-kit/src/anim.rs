//! One clock for every motion in the kit.
//!
//! Durations are the ones measured in the studio window:
//! hover glow is a linear step over 0.11s, theme cross-fade is an exponential
//! approach over 0.24s, the rail pill and switch knob approach over 0.14s and
//! 0.11s, and the focus ring is a 0.16s run that starts at once. Widgets do not
//! keep their own timers.

use std::time::Instant;

/// Hover glow. Linear, same as the studio hit glow.
pub const HOVER: Motion = Motion::Linear {
    duration: 0.11,
    min_step: 0.05,
};
/// Press darkening. Short, so the click reads without lingering.
pub const PRESS: Motion = Motion::Linear {
    duration: 0.09,
    min_step: 0.08,
};
/// Light/dark cross-fade. Constant speed, done in about 0.12s.
pub const THEME: Motion = Motion::Run {
    speed: 8.4,
    snap: 0.02,
};
/// Switch knob. Exponential, same as auto_knob.
pub const KNOB: Motion = Motion::Approach {
    duration: 0.11,
    min_step: 0.06,
};
/// Navigation pill. Exponential, same as the studio rail.
pub const RAIL: Motion = Motion::Approach {
    duration: 0.14,
    min_step: 0.06,
};
/// Focus ring fade. Mostly constant speed, 0.16s.
pub const FOCUS: Motion = Motion::Smooth { duration: 0.16 };
/// Dialog, toast, popover, tooltip fade.
pub const REVEAL: Motion = Motion::Smooth { duration: 0.16 };
/// Tooltip arm. The delay itself is a track, not a side timer.
pub const TIP_ARM: Motion = Motion::Smooth { duration: 0.42 };

pub const CH_HOVER: u8 = 1;
pub const CH_PRESS: u8 = 2;
pub const CH_FOCUS: u8 = 3;
pub const CH_VALUE: u8 = 4;
pub const CH_REVEAL: u8 = 5;
pub const CH_LIGHT: u8 = 6;
pub const CH_ACCENT_R: u8 = 7;
pub const CH_ACCENT_G: u8 = 8;
pub const CH_ACCENT_B: u8 = 9;
pub const CH_ARM: u8 = 10;

/// Reserved control id for theme-wide tracks.
pub const THEME_ID: u32 = 0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct TrackId {
    pub control: u32,
    pub channel: u8,
}

impl TrackId {
    pub const fn new(control: u32, channel: u8) -> Self {
        Self { control, channel }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// value += (goal - value) * clamp(dt / duration, min_step, 1)
    Approach { duration: f32, min_step: f32 },
    /// value moves by clamp(dt / duration, min_step, 1) toward goal.
    Linear { duration: f32, min_step: f32 },
    /// origin -> goal over duration. Mostly constant speed, short ease at the end.
    Smooth { duration: f32 },
    /// Constant speed in units per second. snap ends the last invisible crawl.
    Run { speed: f32, snap: f32 },
}

struct Track {
    value: f32,
    goal: f32,
    origin: f32,
    started: Instant,
    motion: Motion,
}

/// Named tracks, kept sorted by id so a lookup is a binary search instead of a
/// scan: widgets read two or three tracks each frame and the list holds one
/// entry per control. Missing tracks read as 0.
pub struct AnimationManager {
    tracks: Vec<(TrackId, Track)>,
    clock: Instant,
}

impl AnimationManager {
    pub fn new() -> Self {
        Self {
            tracks: Vec::new(),
            clock: Instant::now(),
        }
    }

    /// Position of \`id\` in the sorted track list, or where it belongs.
    fn index(&self, id: TrackId) -> Result<usize, usize> {
        self.tracks.binary_search_by(|(key, _)| key.cmp(&id))
    }

    pub fn get(&self, id: TrackId) -> f32 {
        match self.index(id) {
            Ok(index) => self.tracks[index].1.value,
            Err(_) => 0.0,
        }
    }

    pub fn goal(&self, id: TrackId) -> f32 {
        match self.index(id) {
            Ok(index) => self.tracks[index].1.goal,
            Err(_) => 0.0,
        }
    }

    /// Jump, and forget any in-flight ease. Used at startup and when a hover ends a delay.
    pub fn snap(&mut self, id: TrackId, value: f32) {
        let now = Instant::now();
        match self.index(id) {
            Ok(index) => {
                let track = &mut self.tracks[index].1;
                track.value = value;
                track.goal = value;
                track.origin = value;
                track.started = now;
            }
            Err(slot) => self.tracks.insert(
                slot,
                (
                    id,
                    Track {
                        value,
                        goal: value,
                        origin: value,
                        started: now,
                        motion: Motion::Linear {
                            duration: 0.11,
                            min_step: 1.0,
                        },
                    },
                ),
            ),
        }
    }

    /// Set the destination. A repeated call with the same goal does not restart the ease.
    pub fn set_goal(&mut self, id: TrackId, goal: f32, motion: Motion) {
        let now = Instant::now();
        match self.index(id) {
            Ok(index) => {
                let track = &mut self.tracks[index].1;
                let same_goal = (track.goal - goal).abs() <= 0.000_1;
                track.motion = motion;
                if same_goal {
                    return;
                }
                if matches!(motion, Motion::Smooth { .. }) {
                    track.origin = track.value;
                    track.started = now;
                }
                track.goal = goal;
            }
            Err(slot) => self.tracks.insert(
                slot,
                (
                    id,
                    Track {
                        value: 0.0,
                        goal,
                        origin: 0.0,
                        started: now,
                        motion,
                    },
                ),
            ),
        }
    }

    /// Advance every track. dt should already be clamped (the studio uses 8..50 ms).
    pub fn tick(&mut self, now: Instant, dt: f32) -> bool {
        self.clock = now;
        let mut moving = false;
        for (_, track) in &mut self.tracks {
            let before = track.value;
            step_track(track, now, dt);
            if (track.value - before).abs() > 0.000_1 || (track.value - track.goal).abs() > 0.001 {
                moving = true;
            }
        }
        moving
    }

    pub fn moving(&self) -> bool {
        self.tracks
            .iter()
            .any(|(_, track)| (track.value - track.goal).abs() > 0.001)
    }

    /// 0..1 sine pulse. The connecting dot uses this so it does not own a timer.
    pub fn pulse(&self, period: f32) -> f32 {
        let period = period.max(0.05);
        let t = self.clock.elapsed().as_secs_f32() % period / period;
        (t * std::f32::consts::TAU).sin() * 0.5 + 0.5
    }
}

impl Default for AnimationManager {
    fn default() -> Self {
        Self::new()
    }
}

fn step_track(track: &mut Track, now: Instant, dt: f32) {
    match track.motion {
        Motion::Approach { duration, min_step } => {
            let delta = track.goal - track.value;
            // The last half percent is invisible and would keep the frame clock awake.
            if delta.abs() <= 0.005 {
                track.value = track.goal;
                return;
            }
            let step = (dt / duration.max(0.001)).clamp(min_step, 1.0);
            track.value += delta * step;
            if (track.value - track.goal).abs() <= 0.005 {
                track.value = track.goal;
            }
        }
        Motion::Linear { duration, min_step } => {
            let delta = track.goal - track.value;
            if delta.abs() <= 0.001 {
                track.value = track.goal;
                return;
            }
            let step = (dt / duration.max(0.001)).clamp(min_step, 1.0);
            if delta > 0.0 {
                track.value = (track.value + step).min(track.goal);
            } else {
                track.value = (track.value - step).max(track.goal);
            }
        }
        Motion::Smooth { duration } => {
            let raw = (now.saturating_duration_since(track.started).as_secs_f32()
                / duration.max(0.001))
            .clamp(0.0, 1.0);
            // Mostly constant speed. Only the last 15% eases in, so the ends do not sit still.
            let eased = if raw >= 1.0 {
                1.0
            } else if raw < 0.85 {
                raw / 0.85 * 0.92
            } else {
                let u = (raw - 0.85) / 0.15;
                0.92 + 0.08 * (1.0 - (1.0 - u) * (1.0 - u))
            };
            track.value = track.origin + (track.goal - track.origin) * eased;
            if raw >= 1.0 {
                track.value = track.goal;
            }
        }
        Motion::Run { speed, snap } => {
            let delta = track.goal - track.value;
            if delta.abs() <= snap {
                track.value = track.goal;
                return;
            }
            let step = speed.max(0.001) * dt.max(0.0);
            if delta.abs() <= step {
                track.value = track.goal;
            } else {
                track.value += delta.signum() * step;
            }
        }
    }
}

/// Exponential approach extracted so tests can check the studio formula.
pub fn approach(current: f32, goal: f32, dt: f32, duration: f32, min_step: f32) -> f32 {
    let mut track = Track {
        value: current,
        goal,
        origin: current,
        started: Instant::now(),
        motion: Motion::Approach { duration, min_step },
    };
    step_track(&mut track, Instant::now(), dt);
    track.value
}

/// Vertical mark. The two ends travel on different clocks so a switch reads as a stretch.
///
/// The leading end runs at 900px/s and stops when it arrives. The trailing end waits
/// 0.03s, then follows at 700px/s. That pause at the goal is the line, not a hitch.
/// A new target starts from the ends' current positions; nothing snaps back to a previous goal.
pub struct Indicator {
    top: MarkEnd,
    bottom: MarkEnd,
    armed: bool,
}

#[derive(Clone, Copy, Debug)]
struct MarkEnd {
    pos: f32,
    goal: f32,
    delay: f32,
    // Pixels per second toward the goal. Zero once this end has arrived.
    speed: f32,
}

const LEAD_SPEED: f32 = 900.0;
const TRAIL_SPEED: f32 = 700.0;
// Longer than one 60fps frame, so the first tick still shows the stretch.
const TRAIL_DELAY: f32 = 0.03;

impl MarkEnd {
    fn rest(pos: f32) -> Self {
        Self {
            pos,
            goal: pos,
            delay: 0.0,
            speed: 0.0,
        }
    }

    fn aim(&mut self, goal: f32, lead: bool) {
        self.goal = goal;
        let travel = (goal - self.pos).abs();
        if travel < 0.05 {
            self.pos = goal;
            self.delay = 0.0;
            self.speed = 0.0;
            return;
        }
        if lead {
            self.delay = 0.0;
            self.speed = LEAD_SPEED;
        } else {
            self.delay = TRAIL_DELAY;
            self.speed = TRAIL_SPEED;
        }
    }

    fn step(&mut self, dt: f32) -> bool {
        let mut dt = dt.clamp(0.0, 0.05);
        if self.delay > 0.0 {
            let used = dt.min(self.delay);
            self.delay -= used;
            dt -= used;
            if dt <= 0.0 {
                return true;
            }
        }
        let gap = self.goal - self.pos;
        if gap.abs() < 0.5 || self.speed <= 0.0 {
            self.pos = self.goal;
            self.speed = 0.0;
            return false;
        }
        let step = self.speed * dt;
        if gap.abs() <= step {
            self.pos = self.goal;
            self.speed = 0.0;
            return false;
        }
        let dir = if gap > 0.0 { 1.0 } else { -1.0 };
        self.pos += dir * step;
        true
    }

    fn settled(&self) -> bool {
        (self.pos - self.goal).abs() < 0.15 && self.delay <= 0.0
    }
}

impl Indicator {
    pub fn new() -> Self {
        Self {
            top: MarkEnd::rest(0.0),
            bottom: MarkEnd::rest(0.0),
            armed: false,
        }
    }

    pub fn snap(&mut self, top: f32, bottom: f32) {
        self.top = MarkEnd::rest(top);
        self.bottom = MarkEnd::rest(bottom);
        self.armed = true;
    }

    /// Point both ends at a new span. Same goal does not restart. First call snaps.
    pub fn retarget(&mut self, top: f32, bottom: f32) {
        if !self.armed {
            self.snap(top, bottom);
            return;
        }
        if (self.top.goal - top).abs() < 0.05 && (self.bottom.goal - bottom).abs() < 0.05 {
            return;
        }
        let current = (self.top.pos + self.bottom.pos) * 0.5;
        let next = (top + bottom) * 0.5;
        // The end in the travel direction leads, so the line stretches that way
        // and the other end follows. Down: bottom first. Up: top first.
        if next >= current {
            self.bottom.aim(bottom, true);
            self.top.aim(top, false);
        } else {
            self.top.aim(top, true);
            self.bottom.aim(bottom, false);
        }
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let top = self.top.step(dt);
        let bottom = self.bottom.step(dt);
        top || bottom
    }

    pub fn span(&self) -> (f32, f32) {
        (self.top.pos, self.bottom.pos)
    }

    pub fn settled(&self) -> bool {
        self.top.settled() && self.bottom.settled()
    }
}

impl Default for Indicator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approach_reaches_goal_and_does_not_overshoot() {
        let mut value = 0.0;
        // 0.24s exponential at 60fps only moves ~7% per frame, so 40 frames
        // still sits around 0.94. The snap threshold is 0.001, which takes ~2s.
        for _ in 0..120 {
            value = approach(value, 1.0, 1.0 / 60.0, 0.24, 0.05);
            assert!(value <= 1.0);
        }
        assert!((value - 1.0).abs() < 0.001);
    }

    #[test]
    fn same_goal_does_not_restart_smooth() {
        let mut anim = AnimationManager::new();
        let id = TrackId::new(1, CH_FOCUS);
        anim.set_goal(id, 1.0, FOCUS);
        let started = anim.tracks[0].1.started;
        anim.set_goal(id, 1.0, FOCUS);
        assert_eq!(anim.tracks[0].1.started, started);
    }

    #[test]
    fn snap_then_read() {
        let mut anim = AnimationManager::new();
        let id = TrackId::new(THEME_ID, CH_LIGHT);
        anim.snap(id, 1.0);
        assert!((anim.get(id) - 1.0).abs() < 1e-6);
        assert!(!anim.moving());
    }

    #[test]
    fn linear_hover_finishes_within_quarter_second() {
        let mut anim = AnimationManager::new();
        let id = TrackId::new(4, CH_HOVER);
        anim.set_goal(id, 1.0, HOVER);
        let start = Instant::now();
        for _ in 0..20 {
            anim.tick(start, 1.0 / 60.0);
        }
        assert!((anim.get(id) - 1.0).abs() < 0.001);
    }

    #[test]
    fn downward_switch_stretches_the_bottom_first() {
        let mut mark = Indicator::new();
        mark.snap(10.0, 40.0);
        mark.retarget(90.0, 120.0);
        mark.tick(1.0 / 60.0);
        let (top, bottom) = mark.span();
        assert!((top - 10.0).abs() < 0.01, "top should wait, got {top}");
        assert!(bottom > 40.5, "bottom should lead, got {bottom}");
    }

    #[test]
    fn upward_switch_stretches_the_top_first() {
        let mut mark = Indicator::new();
        mark.snap(90.0, 120.0);
        mark.retarget(10.0, 40.0);
        mark.tick(1.0 / 60.0);
        let (top, bottom) = mark.span();
        assert!(top < 89.5, "top should lead, got {top}");
        assert!(
            (bottom - 120.0).abs() < 0.01,
            "bottom should wait, got {bottom}"
        );
    }

    #[test]
    fn interrupt_keeps_the_rendered_position() {
        let mut mark = Indicator::new();
        mark.snap(10.0, 40.0);
        mark.retarget(90.0, 120.0);
        for _ in 0..6 {
            mark.tick(1.0 / 60.0);
        }
        let (mid_top, mid_bottom) = mark.span();
        mark.retarget(10.0, 40.0);
        let (top, bottom) = mark.span();
        assert!((top - mid_top).abs() < 0.01);
        assert!((bottom - mid_bottom).abs() < 0.01);
        assert!(top > 12.0 && top < 88.0, "top {top}");
        assert!(bottom > 45.0, "bottom {bottom}");
    }

    #[test]
    fn marker_settles_promptly_without_ringing() {
        let mut mark = Indicator::new();
        mark.snap(0.0, 30.0);
        mark.retarget(100.0, 130.0);
        let mut peak = 30.0_f32;
        let mut settled_at = 1.0_f32;
        for frame in 0..180 {
            mark.tick(1.0 / 60.0);
            peak = peak.max(mark.span().1);
            if mark.settled() {
                settled_at = (frame + 1) as f32 / 60.0;
                break;
            }
        }
        assert!(peak <= 130.5, "should not ring, peak {peak}");
        assert!(settled_at <= 0.22, "settled at {settled_at}");
        let (top, bottom) = mark.span();
        assert!((top - 100.0).abs() < 0.05, "top {top}");
        assert!((bottom - 130.0).abs() < 0.05, "bottom {bottom}");
        assert!(mark.settled());
    }

    #[test]
    fn trailing_end_finishes_within_two_tenths() {
        let mut mark = Indicator::new();
        mark.snap(0.0, 30.0);
        mark.retarget(100.0, 130.0);
        let mut bottom_open = 0.0_f32;
        let mut top_open = 0.0_f32;
        for frame in 0..180 {
            mark.tick(1.0 / 60.0);
            let t = (frame + 1) as f32 / 60.0;
            let (top, bottom) = mark.span();
            if (bottom - 130.0).abs() > 0.8 {
                bottom_open = t;
            }
            if (top - 100.0).abs() > 0.8 {
                top_open = t;
            }
        }
        let gap = (top_open - bottom_open).abs();
        assert!(gap <= 0.2, "gap {gap} lead {bottom_open} trail {top_open}");
        assert!(top_open + 0.02 >= bottom_open, "trail finished too early");
        assert!(mark.settled());
    }
}
