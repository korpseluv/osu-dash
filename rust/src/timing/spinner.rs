//! Forward osu!standard spinner scoring from an exported replay's map clock.
//!
//! Scoring mechanics are pinned to osu!lazer 2026.1117.0 (078f5a2263):
//! Spinner, DrawableSpinner, SpinnerRotationTracker, and SpinnerSpinHistory.
//! Playback cadence and interpolated positions are estimates from replay frames.

use serde::Serialize;

use crate::replay::{Frame, LEFT_BUTTONS, RIGHT_BUTTONS};

const FULL_SPIN_DEGREES: f32 = 360.0;
const ORDINARY_SPINS_AFTER_CLEAR: usize = 2;

#[derive(Debug, Serialize)]
pub(super) struct SpinnerResult {
    pub result: &'static str,
    pub spins: usize,
    pub required_spins: usize,
    pub normal_spins: usize,
    pub max_normal_spins: usize,
    pub bonus_spins: usize,
    pub max_bonus_spins: usize,
    pub rotation_degrees: f32,
    pub recorded_input_spacing_max_ms: f64,
    pub interpolated_boundary_count: usize,
    pub end_boundary_sensitive: bool,
    pub moving_action_change_count: usize,
    pub ambiguous_center_crossing_count: usize,
}

/// Rebuild a native lazer spinner from chronologically ordered replay samples.
/// Stable spinner playback and SO's frame-driven automation are unavailable here.
/// The result is estimated even when it agrees with recorded aggregate statistics.
pub(super) fn reconstruct(
    samples: &[Frame],
    start_ms: f64,
    end_ms: f64,
    center: [f64; 2],
    od: f64,
    clock_rate: impl Fn(f64) -> f64,
    spun_out: bool,
) -> Option<SpinnerResult> {
    if spun_out
        || ![start_ms, end_ms, center[0], center[1], od]
            .into_iter()
            .all(f64::is_finite)
        || start_ms > end_ms
        || !(0.0..=11.0).contains(&od)
        || (samples.last()?.time_ms as f64) < end_ms
    {
        return None;
    }

    let rate_at = |time| {
        let rate = clock_rate(time);
        (0.01..=10.0).contains(&rate).then_some(rate)
    };
    let duration_seconds = (end_ms - start_ms) / 1000.0;
    let od = f64::from(od as f32);
    let required = spin_requirement([90.0, 150.0, 225.0], od, duration_seconds);
    let max_normal = required.checked_add(ORDINARY_SPINS_AFTER_CLEAR)?;
    let max_bonus =
        spin_requirement([250.0, 380.0, 430.0], od, duration_seconds).saturating_sub(max_normal);

    let first = samples.partition_point(|frame| (frame.time_ms as f64) < start_ms);
    let after_last = samples.partition_point(|frame| (frame.time_ms as f64) < end_ms);
    let mut previous = first.checked_sub(1).map(|index| &samples[index]);
    let mut motion = SpinnerMotion::default();
    for frame in &samples[first..after_last] {
        if let Some(prior) = previous {
            let segment = Segment::new(prior, frame, center)?;
            motion.max_spacing_ms = motion.max_spacing_ms.max(segment.elapsed);
            if held(prior) != held(frame) && segment.from != segment.to {
                // The input action changes at the later event. The previous action is
                // active during cursor interpolation, but the exact playback cadence
                // determines how close to the later position a held sample can reach.
                motion.moving_action_changes += 1;
            }
            let tracking = if segment.elapsed == 0.0 {
                held(frame)
            } else {
                held(prior)
            };
            if tracking {
                let from_time = start_ms.max(segment.prior_time);
                if from_time > segment.prior_time {
                    motion.interpolated_boundaries += 1;
                }
                let from = if from_time > segment.prior_time {
                    segment.position(from_time)
                } else {
                    segment.from
                };
                motion.rotate(from, segment.to, rate_at(segment.next_time)?);
            }
        }
        previous = Some(frame);
    }

    // Stock replay playback interpolates before the first frame at/after the end.
    // Use the last integer map millisecond before end as a deterministic estimate.
    // The true final update can be earlier, so retain cutoff sensitivity separately.
    let mut end_boundary_sensitive = false;
    if let Some(prior) = previous.filter(|prior| held(prior)) {
        let next = samples.get(after_last)?;
        let segment = Segment::new(prior, next, center)?;
        motion.max_spacing_ms = motion.max_spacing_ms.max(segment.elapsed);
        let from_time = start_ms.max(segment.prior_time);
        if from_time < end_ms {
            let from = segment.position(from_time);
            let without = spin_outcome(motion.history.total_rotation(), required);
            let mut limit = motion.clone();
            limit.rotate(from, segment.position(end_ms), rate_at(end_ms)?);
            end_boundary_sensitive =
                without != spin_outcome(limit.history.total_rotation(), required);
            let estimated_time = end_ms.ceil() - 1.0;
            if from_time < estimated_time {
                motion.interpolated_boundaries += 1;
                motion.rotate(
                    from,
                    segment.position(estimated_time),
                    rate_at(estimated_time)?,
                );
            }
        }
    }

    let rotation = motion.history.total_rotation();
    let (result, spins) = spin_outcome(rotation, required);
    Some(SpinnerResult {
        result,
        spins,
        required_spins: required,
        normal_spins: spins.min(max_normal),
        max_normal_spins: max_normal,
        bonus_spins: spins.saturating_sub(max_normal).min(max_bonus),
        max_bonus_spins: max_bonus,
        rotation_degrees: rotation,
        recorded_input_spacing_max_ms: motion.max_spacing_ms,
        interpolated_boundary_count: motion.interpolated_boundaries,
        end_boundary_sensitive,
        moving_action_change_count: motion.moving_action_changes,
        ambiguous_center_crossing_count: motion.ambiguous_center_crossings,
    })
}

fn spin_outcome(rotation: f32, required: usize) -> (&'static str, usize) {
    let progress = if required == 0 {
        1.0
    } else {
        rotation / FULL_SPIN_DEGREES / required as f32
    };
    let result = if progress >= 1.0 {
        "great"
    } else if progress > 0.9 {
        "ok"
    } else if progress > 0.75 {
        "meh"
    } else {
        "miss"
    };
    // DrawableSpinner uses the truncated total for tick counters, rather than a
    // rounded UI estimate of rotation or RPM.
    (result, (rotation / FULL_SPIN_DEGREES) as usize)
}

fn held(frame: &Frame) -> bool {
    frame.buttons & (LEFT_BUTTONS | RIGHT_BUTTONS) != 0
}

fn spin_requirement(rpm: [f64; 3], od: f64, duration_seconds: f64) -> usize {
    let rpm = if od <= 5.0 {
        rpm[1] + (rpm[1] - rpm[0]) * ((od - 5.0) / 5.0)
    } else {
        rpm[1] + (rpm[2] - rpm[1]) * ((od - 5.0) / 5.0)
    };
    (rpm / 60.0 * duration_seconds + 0.0001).floor() as usize
}

struct Segment {
    from: [f32; 2],
    to: [f32; 2],
    prior_time: f64,
    next_time: f64,
    elapsed: f64,
}

impl Segment {
    fn new(prior: &Frame, next: &Frame, center: [f64; 2]) -> Option<Self> {
        let prior_time = prior.time_ms as f64;
        let next_time = next.time_ms as f64;
        let center = center.map(|point| point as f32);
        let from = [prior.x as f32 - center[0], prior.y as f32 - center[1]];
        let to = [next.x as f32 - center[0], next.y as f32 - center[1]];
        (prior_time <= next_time && from.into_iter().chain(to).all(f32::is_finite)).then_some(
            Self {
                from,
                to,
                prior_time,
                next_time,
                elapsed: next_time - prior_time,
            },
        )
    }

    fn position(&self, time: f64) -> [f32; 2] {
        if self.elapsed == 0.0 {
            return self.to;
        }
        let weight = ((time - self.prior_time) / self.elapsed) as f32;
        [
            self.from[0] + (self.to[0] - self.from[0]) * weight,
            self.from[1] + (self.to[1] - self.from[1]) * weight,
        ]
    }
}

#[derive(Clone, Default)]
struct SpinnerMotion {
    history: SpinHistory,
    max_spacing_ms: f64,
    interpolated_boundaries: usize,
    moving_action_changes: usize,
    ambiguous_center_crossings: usize,
}

impl SpinnerMotion {
    fn rotate(&mut self, from: [f32; 2], to: [f32; 2], clock_rate: f64) {
        if from == to {
            return;
        }
        // A straight line through the exact spinner center has no defined angular
        // direction at the intersection. Native input can choose either sign.
        let [fx, fy] = from.map(f64::from);
        let [tx, ty] = to.map(f64::from);
        let dot = fx * tx + fy * ty;
        let cross = fx * ty - fy * tx;
        if from == [0.0, 0.0] || to == [0.0, 0.0] || (dot < 0.0 && cross.abs() <= dot.abs() * 1e-6)
        {
            self.ambiguous_center_crossings += 1;
        }
        let angle = |[x, y]: [f32; 2]| -x.atan2(y).to_degrees();
        let mut delta = angle(to) - angle(from);
        if delta > 180.0 {
            delta -= FULL_SPIN_DEGREES;
        }
        if delta < -180.0 {
            delta += FULL_SPIN_DEGREES;
        }
        self.history.add((f64::from(delta) * clock_rate) as f32);
    }
}

/// Native scoring retains the best partial revolution until a full spin crosses
/// a boundary. Reversal backtracks the current revolution instead of granting
/// progress for absolute movement in both directions.
#[derive(Clone, Default)]
struct SpinHistory {
    accumulated: f32,
    last_completed: f32,
    partial_max: f32,
    full_spins: usize,
}

impl SpinHistory {
    fn add(&mut self, delta: f32) {
        self.accumulated += delta;
        let mut partial = self.accumulated - self.last_completed;
        self.partial_max = self.partial_max.max(partial.abs());
        while self.partial_max >= FULL_SPIN_DEGREES {
            self.full_spins += 1;
            self.last_completed += partial.signum() * FULL_SPIN_DEGREES;
            partial = self.accumulated - self.last_completed;
            self.partial_max = partial.abs();
        }
    }

    fn total_rotation(&self) -> f32 {
        self.full_spins as f32 * FULL_SPIN_DEGREES + self.partial_max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CENTER: [f64; 2] = [256.0, 192.0];

    fn spin_frames(spins: i32, start: i64, finish: i64) -> Vec<Frame> {
        let angle = f64::from(spins) * std::f64::consts::TAU
            + f64::from(spins.signum()) * std::f64::consts::FRAC_PI_8;
        (start..=finish)
            .step_by(10)
            .map(|time_ms| {
                let progress = (time_ms - start) as f64 / (finish - start) as f64;
                let theta = -std::f64::consts::FRAC_PI_2 + progress * angle;
                Frame {
                    time_ms,
                    x: CENTER[0] + 50.0 * theta.cos(),
                    y: CENTER[1] + 50.0 * theta.sin(),
                    buttons: 4,
                }
            })
            .collect()
    }

    #[test]
    fn pinned_spinner_judgement_fixture_counts_nested_ticks() {
        // Same start, duration and standard OD as TestSceneSpinnerJudgement at
        // 078f5a2263. Its SpinFramesGenerator gives 22.5 degrees of tolerance.
        for spins in 1..=5 {
            let frames = spin_frames(spins, 2_000, 4_000);
            let result =
                reconstruct(&frames, 2_000.0, 4_000.0, CENTER, 5.0, |_| 1.0, false).unwrap();
            assert_eq!(result.spins, spins as usize);
            assert_eq!(result.normal_spins, spins as usize);
            assert_eq!(result.bonus_spins, 0);
            assert_eq!(result.required_spins, 5);
            assert_eq!(result.max_normal_spins, 7);
            assert_eq!(result.max_bonus_spins, 5);
        }
        let frames = spin_frames(20, 2_000, 4_000);
        let result = reconstruct(&frames, 2_000.0, 4_000.0, CENTER, 5.0, |_| 1.0, false).unwrap();
        assert_eq!(result.result, "great");
        assert_eq!(result.normal_spins, 7);
        assert_eq!(result.bonus_spins, 5);
    }

    #[test]
    fn incomplete_rotation_uses_maximum_excursion_and_backtracks_on_reversal() {
        // Forward cases from SpinnerSpinHistoryTest at 078f5a2263.
        for (angles, expected) in [
            ([10.0, -20.0, 0.0], 10.0),
            ([10.0, -360.0, 0.0], 350.0),
            ([360.0, -10.0, 0.0], 370.0),
            ([10.0, -20.0, -350.0], 360.0),
            ([10.0, -20.0, 350.0], 340.0),
        ] {
            let mut history = SpinHistory::default();
            for angle in angles {
                history.add(angle);
            }
            assert_eq!(history.total_rotation(), expected);
        }
    }

    #[test]
    fn rate_normalizes_rotations_and_smoke_does_not_count_as_held() {
        let mut frames = spin_frames(-2, 0, 2_000);
        let faster = reconstruct(&frames, 0.0, 2_000.0, CENTER, 5.0, |_| 1.5, false).unwrap();
        assert_eq!(faster.spins, 3);
        assert_eq!(faster.normal_spins, 3);
        for frame in &mut frames {
            frame.buttons = 16;
        }
        let smoke_only = reconstruct(&frames, 0.0, 2_000.0, CENTER, 5.0, |_| 1.5, false).unwrap();
        assert_eq!(smoke_only.spins, 0);
        assert_eq!(smoke_only.result, "miss");
    }

    #[test]
    fn strict_grade_boundaries_and_variable_rate() {
        assert_eq!(spin_outcome(1350.0, 5).0, "miss");
        assert_eq!(spin_outcome(1350.01, 5).0, "meh");
        assert_eq!(spin_outcome(1620.0, 5).0, "meh");
        assert_eq!(spin_outcome(1620.01, 5).0, "ok");
        let frames = spin_frames(2, 0, 2000);
        let rate = |time| if time < 1000.0 { 1.0 } else { 2.0 };
        let result = reconstruct(&frames, 0.0, 2000.0, CENTER, 5.0, rate, false).unwrap();
        assert_eq!(result.spins, 3);
    }

    #[test]
    fn rejects_truncated_and_automated_spinners_and_scores_zero_required() {
        let frames = spin_frames(0, 0, 500);
        assert!(reconstruct(&frames, 0.0, 510.0, CENTER, 0.0, |_| 1.0, false).is_none());
        assert!(reconstruct(&frames, 0.0, 500.0, CENTER, 0.0, |_| 1.0, true).is_none());
        let short = reconstruct(&frames, 0.0, 500.0, CENTER, 0.0, |_| 1.0, false).unwrap();
        assert_eq!(short.required_spins, 0);
        assert_eq!(short.result, "great");
        let extended = reconstruct(&frames, 0.0, 500.0, CENTER, 11.0, |_| 1.0, false).unwrap();
        assert_eq!(extended.required_spins, 2);
    }
}
