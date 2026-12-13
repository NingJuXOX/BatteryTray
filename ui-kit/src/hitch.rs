//! Presented-frame hitch detector.
//!
//! The studio probe records one sample per EndDraw. These functions decide
//! whether a transition froze in the middle. They do not open a window.

/// One frame that has already been presented.
#[derive(Clone, Copy, Debug)]
pub struct Presented {
    /// Microseconds since the first presented frame of the run.
    pub t_us: i64,
    pub top: f32,
    pub bottom: f32,
    pub light: f32,
    pub round: u8,
    /// 0 warmup (ignored), 1 nav down, 2 nav up, 3 theme.
    pub segment: u8,
}

/// One mid-transition failure.
#[derive(Clone, Copy, Debug)]
pub struct Finding {
    pub kind: &'static str,
    pub round: u8,
    pub segment: u8,
    pub frame: usize,
    pub dt_ms: f64,
    pub median_ms: f64,
}

/// Segment name used in the report.
pub fn segment_name(segment: u8) -> &'static str {
    match segment {
        1 => "nav-down",
        2 => "nav-up",
        3 => "theme",
        _ => "warmup",
    }
}

/// Findings for every measured segment. Warmup (segment 0) is ignored.
pub fn findings(samples: &[Presented]) -> Vec<Finding> {
    let mut out = Vec::new();
    for group in groups(samples) {
        out.extend(inspect(&group));
    }
    out
}

/// True when any measured segment failed.
pub fn failed(samples: &[Presented]) -> bool {
    groups(samples).is_empty() || !findings(samples).is_empty()
}

/// Human-readable report: one summary line per segment, then failures, then samples.
pub fn report(samples: &[Presented]) -> String {
    let found = findings(samples);
    let mut lines = Vec::new();
    if groups(samples).is_empty() {
        lines.push("FAIL none round=0 segment=warmup frame=0 dt_ms=0.0 median_ms=0.0".to_owned());
    }
    for group in groups(samples) {
        let frames = group.len();
        let kept = kept_intervals(&group);
        let median = median_ms(&kept);
        let max_gap = kept.iter().fold(0.0_f64, |acc, (_, dt)| acc.max(*dt));
        let park = found
            .iter()
            .filter(|item| {
                item.round == group[0].round
                    && item.segment == group[0].segment
                    && (item.kind == "park" || item.kind == "lead")
            })
            .count();
        let result = if found
            .iter()
            .any(|item| item.round == group[0].round && item.segment == group[0].segment)
        {
            "fail"
        } else {
            "pass"
        };
        lines.push(format!(
            "round={} segment={} frames={frames} median_ms={median:.1} max_gap_ms={max_gap:.1} park={park} result={result}",
            group[0].round,
            segment_name(group[0].segment),
        ));
    }
    for item in &found {
        lines.push(format!(
            "FAIL {} round={} segment={} frame={} dt_ms={:.1} median_ms={:.1}",
            item.kind,
            item.round,
            segment_name(item.segment),
            item.frame,
            item.dt_ms,
            item.median_ms,
        ));
    }
    for sample in samples {
        lines.push(format!(
            "sample round={} segment={} t_us={} top={:.2} bottom={:.2} light={:.3}",
            sample.round, sample.segment, sample.t_us, sample.top, sample.bottom, sample.light,
        ));
    }
    lines.join("\n") + "\n"
}

fn groups(samples: &[Presented]) -> Vec<Vec<Presented>> {
    let mut out = Vec::new();
    let mut current: Vec<Presented> = Vec::new();
    for sample in samples {
        if sample.segment == 0 {
            continue;
        }
        let split = current
            .last()
            .is_some_and(|prev| prev.round != sample.round || prev.segment != sample.segment);
        if split && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        current.push(*sample);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn inspect(group: &[Presented]) -> Vec<Finding> {
    let mut out = Vec::new();
    let Some(first) = group.first() else {
        return out;
    };
    if group.len() < 4 {
        out.push(Finding {
            kind: "short",
            round: first.round,
            segment: first.segment,
            frame: group.len(),
            dt_ms: 0.0,
            median_ms: 0.0,
        });
        return out;
    }
    let kept = kept_intervals(group);
    let median = median_ms(&kept);
    let limit = (median * 1.8).max(median + 8.0);
    for (frame, dt) in &kept {
        if *dt >= 24.0 && *dt > limit {
            out.push(Finding {
                kind: "gap",
                round: first.round,
                segment: first.segment,
                frame: *frame,
                dt_ms: *dt,
                median_ms: median,
            });
        }
    }
    let t0 = first.t_us;
    for index in 1..group.len() {
        let age = group[index].t_us - t0;
        let moved_top = (group[index].top - group[index - 1].top).abs();
        let moved_bottom = (group[index].bottom - group[index - 1].bottom).abs();
        if age < 40_000 || moved_top >= 0.4 || moved_bottom >= 0.4 {
            continue;
        }
        let resumes = group[index + 1..].windows(2).any(|pair| {
            (pair[1].top - pair[0].top).abs() > 1.0 || (pair[1].bottom - pair[0].bottom).abs() > 1.0
        });
        if resumes {
            out.push(Finding {
                kind: "park",
                round: first.round,
                segment: first.segment,
                frame: index,
                dt_ms: (group[index].t_us - group[index - 1].t_us) as f64 / 1000.0,
                median_ms: median,
            });
        }
    }
    out
}

fn kept_intervals(group: &[Presented]) -> Vec<(usize, f64)> {
    let mut all = Vec::new();
    for index in 1..group.len() {
        let dt = (group[index].t_us - group[index - 1].t_us) as f64 / 1000.0;
        all.push((index, dt));
    }
    if all.is_empty() {
        Vec::new()
    } else {
        all.split_off(1)
    }
}

fn median_ms(intervals: &[(usize, f64)]) -> f64 {
    if intervals.is_empty() {
        return 0.0;
    }
    let mut values: Vec<f64> = intervals.iter().map(|(_, dt)| *dt).collect();
    values.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[mid - 1] + values[mid]) * 0.5
    } else {
        values[mid]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(index: usize, top: f32, bottom: f32) -> Presented {
        Presented {
            t_us: index as i64 * 14_000,
            top,
            bottom,
            light: 0.0,
            round: 0,
            segment: 1,
        }
    }

    fn moving(frames: usize) -> Vec<Presented> {
        (0..frames)
            .map(|index| sample(index, index as f32 * 8.0, 30.0 + index as f32 * 8.0))
            .collect()
    }

    #[test]
    fn even_motion_passes() {
        let samples = moving(10);
        assert!(findings(&samples).is_empty(), "{}", report(&samples));
    }

    #[test]
    fn interior_gap_fails() {
        let mut samples = moving(10);
        for sample in samples.iter_mut().skip(5) {
            sample.t_us += 26_000;
        }
        let found = findings(&samples);
        assert!(
            found
                .iter()
                .any(|item| item.kind == "gap" && item.frame == 5),
            "{}",
            report(&samples)
        );
    }

    #[test]
    fn mid_freeze_then_resume_fails() {
        let mut samples = moving(12);
        let frozen_top = samples[5].top;
        let frozen_bottom = samples[5].bottom;
        samples[6].top = frozen_top;
        samples[6].bottom = frozen_bottom;
        samples[7].top = frozen_top;
        samples[7].bottom = frozen_bottom;
        let found = findings(&samples);
        assert!(
            found.iter().any(|item| item.kind == "park"),
            "{}",
            report(&samples)
        );
    }

    #[test]
    fn leading_idle_gap_is_not_a_hitch() {
        let mut samples = moving(10);
        for sample in samples.iter_mut().skip(1) {
            sample.t_us += 66_000;
        }
        assert!(findings(&samples).is_empty(), "{}", report(&samples));
    }

    #[test]
    fn lead_waiting_at_the_goal_is_the_line() {
        let mut samples = Vec::new();
        for index in 0..12 {
            let top = (index as f32 * 8.0).min(40.0);
            let bottom = 30.0 + index as f32 * 8.0;
            samples.push(sample(index, top, bottom));
        }
        assert!(findings(&samples).is_empty(), "{}", report(&samples));
    }

    #[test]
    fn settled_tail_is_not_a_hitch() {
        let mut samples = moving(8);
        let last = samples[samples.len() - 1];
        for extra in 0..4 {
            let mut held = last;
            held.t_us += (extra as i64 + 1) * 14_000;
            samples.push(held);
        }
        assert!(findings(&samples).is_empty(), "{}", report(&samples));
    }
}
