use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use crate::beatmap::{Beatmap, HitObject, ObjectKind};
use crate::replay::{Frame, LEFT_BUTTONS, RIGHT_BUTTONS, pressed};

mod trends;
pub(crate) use trends::score_accuracy;
pub use trends::{
    REPLAY_TREND_MODEL_VERSION, ReplayTrendMetrics, TrendChoke, longitudinal,
    longitudinal_with_metrics,
};

const WINDOW_SIZES: [usize; 3] = [16, 32, 64];
const MAX_TARGETS: usize = 25_000;
const MAX_CURSOR_SAMPLES: usize = 100_000;
const MAX_INTERVAL_SAMPLES: usize = 10_000;

#[derive(Clone, Copy)]
struct Hit {
    offset_ms: f64,
    aim_error: f64,
    signed_aim_error: Option<f64>,
}

struct Timing {
    hits: Vec<Option<Hit>>,
    source: &'static str,
    clock_rate: f64,
    great_window_ms: f64,
    ok_window_ms: f64,
    radius: f64,
}

impl Timing {
    fn from_report(report: &Value, map: &Beatmap, frames: &[Frame]) -> Option<Self> {
        let (timing, source) = if let Some(timing) = report.pointer("/beatmap/timing") {
            (timing, "timing")
        } else {
            (report.pointer("/beatmap/staged_timing")?, "staged_timing")
        };
        let clock_rate = timing.get("clock_rate")?.as_f64()?;
        if clock_rate <= 0.0 {
            return None;
        }
        let mut hits = vec![None; map.objects.len()];
        let target_events = timing.get("target_events")?.as_array()?;
        let mut previous_circle = None;
        for event in target_events {
            let Some(index) = event["target_index"]
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
            else {
                continue;
            };
            let Some(slot) = hits.get_mut(index) else {
                continue;
            };
            let current_circle = (map.objects[index].kind == ObjectKind::Circle)
                .then(|| event["x"].as_f64().zip(event["y"].as_f64()))
                .flatten()
                .map(|position| (index, position));
            let previous = std::mem::replace(&mut previous_circle, current_circle);
            if let (Some(offset_ms), Some(aim_error)) =
                (event["offset_ms"].as_f64(), event["aim_error"].as_f64())
            {
                let signed_aim_error = current_circle.zip(previous).and_then(
                    |((index, target), (prior_index, prior))| {
                        if index != prior_index + 1 {
                            return None;
                        }
                        let frame = event["frame_index"]
                            .as_u64()
                            .and_then(|index| frames.get(usize::try_from(index).ok()?))?;
                        let dx = target.0 - prior.0;
                        let dy = target.1 - prior.1;
                        let length = dx.hypot(dy);
                        (length > 0.0).then(|| {
                            ((frame.x - target.0) * dx + (frame.y - target.1) * dy) / length
                        })
                    },
                );
                *slot = Some(Hit {
                    offset_ms,
                    aim_error,
                    signed_aim_error,
                });
            }
        }
        Some(Self {
            hits,
            source,
            clock_rate,
            great_window_ms: timing["great_window_ms"].as_f64()?,
            ok_window_ms: timing["ok_window_ms"].as_f64()?,
            radius: timing["radius_playfield_units"].as_f64()?,
        })
    }
}

#[derive(Default, Serialize)]
struct Counts {
    great: usize,
    ok: usize,
    meh: usize,
    unmatched: usize,
}

#[derive(Serialize)]
struct Metric {
    start_ms: i64,
    end_ms: i64,
    targets: usize,
    counts: Option<Counts>,
    estimated_accuracy_pct: Option<f64>,
    timing_targets: usize,
    unmatched: Option<usize>,
    matched: Option<usize>,
    mean_offset_ms: Option<f64>,
    estimated_ur: Option<f64>,
    offset_variance_ms2: Option<f64>,
    mean_aim_error: Option<f64>,
    median_aim_error: Option<f64>,
    mean_signed_aim_offset: Option<f64>,
    signed_aim_samples: usize,
    aim_overshoots: usize,
    aim_undershoots: usize,
    median_map_spacing: Option<f64>,
    median_map_interval_ms: Option<f64>,
    circle_fraction: f64,
    offset_ms_quantiles: Option<BTreeMap<&'static str, f64>>,
    offset_histogram: BTreeMap<i64, usize>,
    early: usize,
    late: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    cadence: Option<Taps>,
}

struct Analysis<'a> {
    objects: &'a [HitObject],
    timing: Option<Timing>,
}

impl Analysis<'_> {
    fn has_timing_target(&self, index: usize) -> bool {
        self.timing.as_ref().is_some_and(|timing| {
            timing.source == "timing" || self.objects[index].kind == ObjectKind::Circle
        })
    }

    fn metric(&self, indices: &[usize]) -> Option<Metric> {
        let start_ms = self.objects[*indices.first()?].time_ms;
        let end_ms = self.objects[*indices.last()?].time_ms;
        let mut offsets = Vec::new();
        let mut aims = Vec::new();
        let mut signed_aims = Vec::new();
        let mut histogram = BTreeMap::new();
        let mut counts = None;
        let mut timing_targets = 0;
        let mut early = 0;
        let mut late = 0;

        if let Some(timing) = &self.timing {
            let mut breakdown = Counts::default();
            for &index in indices
                .iter()
                .filter(|&&index| self.has_timing_target(index))
            {
                timing_targets += 1;
                let Some(hit) = timing.hits[index] else {
                    breakdown.unmatched += 1;
                    continue;
                };
                offsets.push(hit.offset_ms);
                aims.push(hit.aim_error);
                signed_aims.extend(hit.signed_aim_error);
                early += usize::from(hit.offset_ms < 0.0);
                late += usize::from(hit.offset_ms > 0.0);
                *histogram
                    .entry((hit.offset_ms / 10.0).floor() as i64 * 10)
                    .or_insert(0) += 1;

                let signed_distance = hit.offset_ms.abs();
                if signed_distance <= timing.great_window_ms {
                    breakdown.great += 1;
                } else if signed_distance <= timing.ok_window_ms {
                    breakdown.ok += 1;
                } else {
                    breakdown.meh += 1;
                }
            }
            counts = (timing_targets > 0).then_some(breakdown);
        }

        let mut spacing = Vec::new();
        let mut intervals = Vec::new();
        for pair in indices.windows(2).filter(|pair| pair[1] == pair[0] + 1) {
            let previous = &self.objects[pair[0]];
            let next = &self.objects[pair[1]];
            spacing.push((next.x - previous.x).hypot(next.y - previous.y));
            intervals.push((next.time_ms - previous.time_ms) as f64);
        }

        let mean_offset = mean(&offsets);
        let variance = mean_offset.filter(|_| offsets.len() > 1).map(|mean| {
            offsets
                .iter()
                .map(|offset| (offset - mean).powi(2))
                .sum::<f64>()
                / offsets.len() as f64
        });
        let estimated_accuracy_pct = counts.as_ref().map(|counts| {
            100.0 * (300 * counts.great + 100 * counts.ok + 50 * counts.meh) as f64
                / (300 * timing_targets) as f64
        });
        let offset_ms_quantiles = if offsets.is_empty() {
            None
        } else {
            offsets.sort_by(f64::total_cmp);
            Some(
                [
                    ("p10", 0.1),
                    ("p25", 0.25),
                    ("p50", 0.5),
                    ("p75", 0.75),
                    ("p90", 0.9),
                ]
                .into_iter()
                .map(|(key, p)| (key, interpolate(&offsets, p)))
                .collect(),
            )
        };

        Some(Metric {
            start_ms,
            end_ms,
            targets: indices.len(),
            estimated_accuracy_pct,
            timing_targets,
            unmatched: counts.as_ref().map(|counts| counts.unmatched),
            matched: counts.as_ref().map(|_| offsets.len()),
            counts,
            mean_offset_ms: mean_offset,
            estimated_ur: variance.map(|variance| variance.sqrt() * 10.0),
            offset_variance_ms2: variance,
            mean_aim_error: mean(&aims),
            median_aim_error: quantile(&mut aims, 0.5),
            mean_signed_aim_offset: mean(&signed_aims),
            signed_aim_samples: signed_aims.len(),
            aim_overshoots: signed_aims.iter().filter(|&&value| value > 0.0).count(),
            aim_undershoots: signed_aims.iter().filter(|&&value| value < 0.0).count(),
            median_map_spacing: quantile(&mut spacing, 0.5),
            median_map_interval_ms: quantile(&mut intervals, 0.5),
            circle_fraction: indices
                .iter()
                .filter(|&&i| self.objects[i].kind == ObjectKind::Circle)
                .count() as f64
                / indices.len() as f64,
            offset_ms_quantiles,
            offset_histogram: histogram,
            early,
            late,
            cadence: None,
        })
    }
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn interpolate(sorted: &[f64], percentile: f64) -> f64 {
    let index = (sorted.len() - 1) as f64 * percentile;
    let low = sorted[index.floor() as usize];
    let high = sorted[index.ceil() as usize];
    low + (high - low) * index.fract()
}

fn quantile(values: &mut [f64], percentile: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some(interpolate(values, percentile))
}

type Position = (f64, f64);

struct Press {
    time_ms: i64,
    left: Option<Position>,
    right: Option<Position>,
}

impl Press {
    fn single_side(&self) -> Option<bool> {
        match (self.left.is_some(), self.right.is_some()) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }
}

fn collect_presses(frames: &[Frame]) -> Vec<Press> {
    let mut presses: Vec<Press> = Vec::new();
    for pair in frames.windows(2) {
        let (previous, next) = (pair[0], pair[1]);
        let left = pressed(previous.buttons, next.buttons, LEFT_BUTTONS);
        let right = pressed(previous.buttons, next.buttons, RIGHT_BUTTONS);
        if !left && !right {
            continue;
        }
        if presses
            .last()
            .is_none_or(|press| press.time_ms != next.time_ms)
        {
            presses.push(Press {
                time_ms: next.time_ms,
                left: None,
                right: None,
            });
        }
        let press = presses.last_mut().expect("press was just added");
        if left {
            press.left = Some((next.x, next.y));
        }
        if right {
            press.right = Some((next.x, next.y));
        }
    }
    presses
}

fn segment<T>(events: &[T], time: impl Fn(&T) -> i64, start: f64, end: f64) -> &[T] {
    let first = events.partition_point(|event| (time(event) as f64) < start);
    let last = events.partition_point(|event| (time(event) as f64) <= end);
    &events[first..last]
}

#[derive(Serialize)]
struct Taps {
    press_timestamps: usize,
    left: usize,
    right: usize,
    median_interval_ms: Option<f64>,
    interval_iqr_ms: Option<f64>,
    intervals: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    percentile_sample_stride: Option<usize>,
    eligible_pairs: usize,
    alternate_pairs: usize,
    within_20ms_of_expected: Option<usize>,
}

fn tap_metrics(presses: &[Press], expected_ms: Option<f64>, clock_rate: f64) -> Taps {
    let interval_count = presses.len().saturating_sub(1);
    let stride = interval_count.div_ceil(MAX_INTERVAL_SAMPLES).max(1);
    let mut intervals = Vec::new();
    let mut eligible_pairs = 0;
    let mut alternate_pairs = 0;
    let mut within_20ms = 0;
    for (index, pair) in presses.windows(2).enumerate() {
        let duration = (pair[1].time_ms - pair[0].time_ms) as f64;
        if index.is_multiple_of(stride) {
            intervals.push(duration);
        }
        within_20ms += usize::from(
            expected_ms.is_some_and(|expected| ((duration - expected) / clock_rate).abs() <= 20.0),
        );
        if let (Some(previous), Some(next)) = (pair[0].single_side(), pair[1].single_side()) {
            eligible_pairs += 1;
            alternate_pairs += usize::from(previous != next);
        }
    }
    intervals.sort_by(f64::total_cmp);
    let median_interval_ms = (!intervals.is_empty()).then(|| interpolate(&intervals, 0.5));
    let interval_iqr_ms =
        median_interval_ms.map(|_| interpolate(&intervals, 0.75) - interpolate(&intervals, 0.25));
    Taps {
        press_timestamps: presses.len(),
        left: presses.iter().filter(|press| press.left.is_some()).count(),
        right: presses.iter().filter(|press| press.right.is_some()).count(),
        median_interval_ms,
        interval_iqr_ms,
        intervals: interval_count,
        percentile_sample_stride: (stride > 1).then_some(stride),
        eligible_pairs,
        alternate_pairs,
        within_20ms_of_expected: expected_ms.map(|_| within_20ms),
    }
}

struct StreamRun {
    range: std::ops::Range<usize>,
    expected: f64,
}

fn stream_runs(beatmap: &Beatmap, object_limit: usize) -> Vec<StreamRun> {
    let mut runs = Vec::new();
    if beatmap.timing_points.is_empty() {
        return runs;
    }
    let mut sequence_start = None;
    let push = |run: &mut Vec<StreamRun>, start: Option<usize>, end: usize| {
        if let Some(start) = start.filter(|&start| end - start >= 8) {
            let expected = (beatmap.objects[end - 1].time_ms - beatmap.objects[start].time_ms)
                as f64
                / (end - start - 1) as f64;
            run.push(StreamRun {
                range: start..end,
                expected,
            });
        }
    };
    for (index, object) in beatmap.objects.iter().take(object_limit).enumerate() {
        if object.kind != ObjectKind::Circle {
            push(&mut runs, sequence_start.take(), index);
            continue;
        }
        let point = beatmap
            .timing_points
            .partition_point(|point| point.start_map_ms <= object.time_ms as f64 + 0.001)
            .saturating_sub(1);
        let expected = beatmap.timing_points[point].beat_length_ms / 4.0;
        if sequence_start.is_some() {
            let interval = (object.time_ms - beatmap.objects[index - 1].time_ms) as f64;
            if (interval - expected).abs() <= (expected * 0.12).max(3.0) {
                continue;
            }
        }
        push(&mut runs, sequence_start.replace(index), index);
    }
    push(&mut runs, sequence_start, object_limit);
    runs
}

fn stream_segment<'a>(presses: &'a [Press], metric: &Metric, expected_ms: f64) -> &'a [Press] {
    segment(
        presses,
        |press| press.time_ms,
        metric.start_ms as f64 - expected_ms / 2.0,
        metric.end_ms as f64 + expected_ms / 2.0,
    )
}

fn render_stream(
    analysis: &Analysis<'_>,
    indices: &[usize],
    presses: &[Press],
    expected_ms: f64,
    clock_rate: f64,
) -> Value {
    let metric = analysis.metric(indices).expect("a stream has targets");
    let taps = tap_metrics(
        stream_segment(presses, &metric, expected_ms),
        Some(expected_ms),
        clock_rate,
    );
    let mut value = serde_json::to_value(metric).expect("serializable stream statistics");
    value["taps"] = json!(taps);
    value
}

fn collect_stream_metrics(
    analysis: &Analysis<'_>,
    runs: &[StreamRun],
    thirds: &[Metric],
    presses: &[Press],
    clock_rate: f64,
) -> (Vec<Value>, Vec<Value>) {
    let detailed = runs
        .iter()
        .map(|run| {
            let indices = run.range.clone().collect::<Vec<_>>();
            let mut value = render_stream(analysis, &indices, presses, run.expected, clock_rate);
            value["expected_interval_ms"] = json!(run.expected);
            value["expected_playback_interval_ms"] = json!(run.expected / clock_rate);
            if indices.len() >= 32 {
                value["quarters"] = json!(
                    (0..4)
                        .map(|quarter| {
                            let part = &indices
                                [quarter * indices.len() / 4..(quarter + 1) * indices.len() / 4];
                            render_stream(analysis, part, presses, run.expected, clock_rate)
                        })
                        .collect::<Vec<_>>()
                );
            }
            value
        })
        .collect();

    let mut pooled = Vec::new();
    for section in thirds {
        let mut indices = Vec::new();
        let mut intervals = Vec::new();
        let mut eligible_pairs = 0;
        let mut alternate_pairs = 0;
        let mut run_count = 0;
        for run in runs.iter().filter(|run| run.range.len() <= 16) {
            let start = analysis.objects[run.range.start].time_ms;
            if !(section.start_ms..=section.end_ms).contains(&start) {
                continue;
            }
            let end = analysis.objects[run.range.end - 1].time_ms;
            let nearby = segment(
                presses,
                |press| press.time_ms,
                start as f64 - run.expected / 2.0,
                end as f64 + run.expected / 2.0,
            );
            let taps = tap_metrics(nearby, Some(run.expected), clock_rate);
            intervals.extend(
                nearby
                    .windows(2)
                    .map(|pair| (pair[1].time_ms - pair[0].time_ms) as f64),
            );
            eligible_pairs += taps.eligible_pairs;
            alternate_pairs += taps.alternate_pairs;
            indices.extend(run.range.clone());
            run_count += 1;
        }
        if let Some(metric) = analysis.metric(&indices) {
            let mut value = serde_json::to_value(metric).expect("serializable pooled statistics");
            value["runs"] = json!(run_count);
            value["intervals"] = json!(intervals.len());
            value["median_interval_ms"] = json!(quantile(&mut intervals, 0.5));
            value["eligible_pairs"] = json!(eligible_pairs);
            value["alternate_pairs"] = json!(alternate_pairs);
            pooled.push(value);
        }
    }
    (detailed, pooled)
}

fn cursor(frames: &[Frame], start: i64, end: i64, clock_rate: f64) -> Value {
    let frames = segment(frames, |frame| frame.time_ms, start as f64, end as f64);
    let mut travel = 0.0;
    let mut velocities = Vec::new();
    let mut accelerations = Vec::new();
    let mut previous_velocity: Option<(f64, f64, f64)> = None;
    let mut velocity_samples = 0;
    let mut acceleration_samples = 0;
    let stride = frames.len().div_ceil(MAX_CURSOR_SAMPLES).max(1);
    for (index, pair) in frames.windows(2).enumerate() {
        let dx = pair[1].x - pair[0].x;
        let dy = pair[1].y - pair[0].y;
        let distance = dx.hypot(dy);
        let delta = pair[1].time_ms - pair[0].time_ms;
        travel += distance;
        if delta <= 0 {
            previous_velocity = None;
            continue;
        }
        let delta_seconds = delta as f64 / (1000.0 * clock_rate);
        let (vx, vy) = (dx / delta_seconds, dy / delta_seconds);
        let midpoint_seconds =
            (pair[0].time_ms as f64 + pair[1].time_ms as f64) / (2000.0 * clock_rate);
        velocity_samples += 1;
        if index.is_multiple_of(stride) {
            velocities.push(vx.hypot(vy));
        }
        if let Some((previous_x, previous_y, previous_midpoint)) = previous_velocity {
            let elapsed = midpoint_seconds - previous_midpoint;
            if elapsed > 0.0 {
                acceleration_samples += 1;
                if index.is_multiple_of(stride) {
                    accelerations.push((vx - previous_x).hypot(vy - previous_y) / elapsed);
                }
            }
        }
        previous_velocity = Some((vx, vy, midpoint_seconds));
    }
    velocities.sort_by(f64::total_cmp);
    accelerations.sort_by(f64::total_cmp);
    json!({
        "sample_frames": frames.len(),
        "travel_units_within_map": (frames.len() >= 2).then_some(travel),
        "velocity_samples": velocity_samples,
        "sampled_velocity_p50": (!velocities.is_empty()).then(|| interpolate(&velocities, 0.5)),
        "sampled_velocity_p90": (!velocities.is_empty()).then(|| interpolate(&velocities, 0.9)),
        "acceleration_samples": acceleration_samples,
        "sampled_acceleration_p50": (!accelerations.is_empty()).then(|| interpolate(&accelerations, 0.5)),
        "sampled_acceleration_p90": (!accelerations.is_empty()).then(|| interpolate(&accelerations, 0.9)),
        "percentile_sample_stride": stride,
    })
}

fn unmatched_diagnostics(
    analysis: &Analysis<'_>,
    targets: &[usize],
    presses: &[Press],
) -> Option<Value> {
    let timing = analysis.timing.as_ref()?;
    let mut entries = Vec::new();
    let mut categories = BTreeMap::new();
    let mut streaks = Vec::new();
    let mut current = Vec::new();
    let window = timing.great_window_ms * timing.clock_rate;
    for &index in targets {
        if !analysis.has_timing_target(index) || timing.hits[index].is_some() {
            if !current.is_empty() {
                streaks.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(index);
        let object = &analysis.objects[index];
        let time_ms = object.time_ms;
        let nearby = segment(
            presses,
            |press| press.time_ms,
            time_ms as f64 - window,
            time_ms as f64 + window,
        );
        let nearest = nearby
            .iter()
            .flat_map(|press| {
                [press.left, press.right]
                    .into_iter()
                    .flatten()
                    .map(move |(x, y)| {
                        let distance = (x - object.x).hypot(y - object.y);
                        let offset = (press.time_ms - object.time_ms) as f64 / timing.clock_rate;
                        (distance, offset)
                    })
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let category = match nearest {
            None => "no_press_in_great_window",
            Some((distance, _)) if distance > timing.radius => "press_in_window_outside_raw_radius",
            Some(_) => "press_in_window_inside_raw_radius",
        };
        *categories.entry(category).or_insert(0usize) += 1;
        entries.push(json!({
            "i": index, "ms": time_ms, "kind": object.kind, "category": category, "nearest_press": nearest,
        }));
    }
    if !current.is_empty() {
        streaks.push(current);
    }
    streaks.sort_by_key(|streak| std::cmp::Reverse(streak.len()));
    Some(json!({
        "categories": categories,
        "objects": entries,
        "longest_streaks": streaks.iter().take(10).map(|streak| json!({
            "start_ms": analysis.objects[streak[0]].time_ms,
            "end_ms": analysis.objects[streak[streak.len() - 1]].time_ms,
            "targets": streak.len(),
        })).collect::<Vec<_>>()
    }))
}

fn windows(
    analysis: &Analysis<'_>,
    targets: &[usize],
    width: usize,
    presses: &[Press],
    clock_rate: f64,
) -> Vec<Metric> {
    if targets.len() < width {
        return Vec::new();
    }
    let final_start = targets.len() - width;
    let stride = width / 2;
    (0..=final_start)
        .step_by(stride)
        .chain((!final_start.is_multiple_of(stride)).then_some(final_start))
        .filter_map(|start| {
            let mut metric = analysis.metric(&targets[start..start + width])?;
            let events = segment(
                presses,
                |press| press.time_ms,
                metric.start_ms as f64,
                metric.end_ms as f64,
            );
            metric.cadence = Some(tap_metrics(events, None, clock_rate));
            Some(metric)
        })
        .collect()
}

fn overlaps(first: &Metric, second: &Metric) -> bool {
    first.start_ms <= second.end_ms && second.start_ms <= first.end_ms
}

fn ranked_windows(metrics: &[Metric]) -> Value {
    let mut ranked = metrics
        .iter()
        .filter(|window| window.estimated_accuracy_pct.is_some())
        .collect::<Vec<_>>();
    ranked.sort_by(|first, second| {
        first
            .estimated_accuracy_pct
            .partial_cmp(&second.estimated_accuracy_pct)
            .expect("finite accuracy")
            .then_with(|| second.unmatched.cmp(&first.unmatched))
    });
    let mut worst: Vec<&Metric> = Vec::new();
    for window in &ranked {
        if worst.iter().all(|other| !overlaps(window, other)) {
            worst.push(*window);
            if worst.len() == 5 {
                break;
            }
        }
    }
    ranked.sort_by(|first, second| {
        second
            .unmatched
            .cmp(&first.unmatched)
            .then_with(|| {
                first
                    .estimated_accuracy_pct
                    .partial_cmp(&second.estimated_accuracy_pct)
                    .expect("finite accuracy")
            })
            .then_with(|| first.start_ms.cmp(&second.start_ms))
    });
    json!({
        "windows": metrics,
        "worst_non_overlapping": worst,
        "worst_unmatched": ranked.into_iter().take(3).collect::<Vec<_>>(),
    })
}

#[derive(Default, Serialize)]
struct Baseline {
    estimated_accuracy_pct: f64,
    unmatched_pct: f64,
    mean_offset_ms: Option<f64>,
    estimated_ur: Option<f64>,
    mean_aim_error: Option<f64>,
}

fn baseline<'a>(windows: impl Iterator<Item = &'a Metric>) -> Baseline {
    let mut accuracy = Vec::new();
    let mut unmatched = Vec::new();
    let mut offset = Vec::new();
    let mut ur = Vec::new();
    let mut aim = Vec::new();
    for window in windows {
        accuracy.extend(window.estimated_accuracy_pct);
        unmatched.extend(
            window
                .unmatched
                .map(|n| 100.0 * n as f64 / window.timing_targets as f64),
        );
        offset.extend(window.mean_offset_ms);
        ur.extend(window.estimated_ur);
        aim.extend(window.mean_aim_error);
    }
    Baseline {
        estimated_accuracy_pct: mean(&accuracy).unwrap_or_default(),
        unmatched_pct: mean(&unmatched).unwrap_or_default(),
        mean_offset_ms: mean(&offset),
        estimated_ur: mean(&ur),
        mean_aim_error: mean(&aim),
    }
}

fn similar_geometry(first: &Metric, second: &Metric) -> bool {
    let within_ratio = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => (a + 1.0).max(b + 1.0) / (a + 1.0).min(b + 1.0) <= 1.4,
        _ => false,
    };
    (first.circle_fraction - second.circle_fraction).abs() <= 0.20
        && within_ratio(first.median_map_interval_ms, second.median_map_interval_ms)
        && within_ratio(first.median_map_spacing, second.median_map_spacing)
}

#[derive(Serialize)]
struct Choke<'a> {
    start_ms: i64,
    end_ms: i64,
    severity: f64,
    confidence: &'static str,
    context_windows: usize,
    context: Baseline,
    global_accuracy_drop_pct_points: f64,
    context_accuracy_drop_pct_points: f64,
    unmatched_excess_pct_points: f64,
    offset_shift_ms: Option<f64>,
    ur_increase: Option<f64>,
    aim_error_increase: Option<f64>,
    peak_window: &'a Metric,
    supporting_windows: usize,
}

fn choke_regions(scales: &[Vec<Metric>; 3], whole: &Metric) -> (Vec<Value>, usize) {
    let Some(global_accuracy) = whole.estimated_accuracy_pct else {
        return (Vec::new(), 0);
    };
    let mut candidates = Vec::new();
    let mut evaluated = 0;
    for windows in scales {
        let mut local_candidates = Vec::new();
        // Keep the baseline search bounded on long marathon difficulties.
        let stride = windows.len().div_ceil(96).max(2);
        for (index, window) in windows.iter().enumerate() {
            if window.timing_targets < 16 {
                continue;
            }
            let nearby = index.saturating_sub(12)..index.saturating_add(13).min(windows.len());
            let peers = (0..windows.len())
                .step_by(stride)
                .filter(|other| !nearby.contains(other))
                .chain(nearby.clone().step_by(2))
                .map(|other| &windows[other])
                .filter(|peer| {
                    peer.timing_targets >= 16
                        && !overlaps(window, peer)
                        && similar_geometry(window, peer)
                })
                .collect::<Vec<_>>();
            if peers.len() < 3 {
                continue;
            }
            evaluated += 1;
            let context = baseline(peers.iter().copied());
            let accuracy = window.estimated_accuracy_pct.expect("timed metrics");
            let global_drop = global_accuracy - accuracy;
            let context_drop = context.estimated_accuracy_pct - accuracy;
            let unmatched = window.unmatched.expect("timed metrics");
            let unmatched_excess =
                100.0 * unmatched as f64 / window.timing_targets as f64 - context.unmatched_pct;
            let offset_shift = window
                .mean_offset_ms
                .zip(context.mean_offset_ms)
                .map(|(a, b)| a - b);
            let ur_increase = window
                .estimated_ur
                .zip(context.estimated_ur)
                .map(|(a, b)| a - b);
            let aim_increase = window
                .mean_aim_error
                .zip(context.mean_aim_error)
                .map(|(a, b)| a - b);
            let severity = (0.50 * context_drop.max(0.0)
                + 0.25 * global_drop.max(0.0)
                + 0.25 * unmatched_excess.max(0.0)
                + 0.10 * offset_shift.unwrap_or_default().abs()
                + 0.025 * ur_increase.unwrap_or_default().max(0.0)
                + 0.15 * aim_increase.unwrap_or_default().max(0.0))
            .min(100.0);
            if context_drop < 5.0 || severity < 6.0 {
                continue;
            }

            // Overlapping peer windows inflate their nominal sample count.
            // Confidence here describes context coverage, never judgement fidelity.
            let confidence = if peers.len() >= 8 && window.matched.unwrap_or_default() >= 12 {
                "moderate"
            } else {
                "low"
            };
            local_candidates.push(Choke {
                start_ms: window.start_ms,
                end_ms: window.end_ms,
                severity,
                confidence,
                context_windows: peers.len(),
                context,
                global_accuracy_drop_pct_points: global_drop,
                context_accuracy_drop_pct_points: context_drop,
                unmatched_excess_pct_points: unmatched_excess,
                offset_shift_ms: offset_shift,
                ur_increase,
                aim_error_increase: aim_increase,
                peak_window: window,
                supporting_windows: 1,
            });
        }
        local_candidates.sort_by(|a, b| b.severity.total_cmp(&a.severity));
        candidates.extend(local_candidates.into_iter().take(12));
    }
    candidates.sort_by_key(|candidate| (candidate.start_ms, candidate.end_ms));
    let mut merged: Vec<Choke<'_>> = Vec::new();
    for mut candidate in candidates {
        if let Some(previous) = merged
            .last_mut()
            .filter(|previous| previous.end_ms >= candidate.start_ms)
        {
            let start_ms = previous.start_ms;
            let end_ms = previous.end_ms.max(candidate.end_ms);
            let supporting_windows = previous.supporting_windows + 1;
            if candidate.severity > previous.severity {
                candidate.start_ms = start_ms;
                *previous = candidate;
            }
            previous.end_ms = end_ms;
            previous.supporting_windows = supporting_windows;
        } else {
            merged.push(candidate);
        }
    }
    merged.sort_by(|first, second| second.severity.total_cmp(&first.severity));
    let regions = merged
        .into_iter()
        .take(12)
        .map(|region| serde_json::to_value(region).expect("serializable choke region"))
        .collect();
    (regions, evaluated)
}

fn failed_prefix(
    report: &Value,
    last_frame_ms: i64,
    object_limit: usize,
    total: usize,
) -> Option<Value> {
    let score = report.pointer("/metadata/ScoreInfo")?;
    if !score.get("rank")?.as_str()?.eq_ignore_ascii_case("F") {
        return None;
    }
    let modeled = report.pointer("/beatmap/lazer_reconstruction");
    let last_reconstructed_judgement = modeled
        .and_then(|reconstruction| reconstruction.get("objects")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(|object| object.get("judgement_map_ms")?.as_f64())
        .max_by(f64::total_cmp);
    Some(json!({
        "last_recorded_frame_map_ms": last_frame_ms,
        "map_objects_in_observed_span": object_limit,
        "map_objects_total": total,
        "recorded_end_rank": "F",
        "recorded_judgements": score.get("statistics"),
        "reconstructed_objects": modeled.and_then(|model| model.get("counted_objects")),
        "last_reconstructed_judgement_map_ms": last_reconstructed_judgement,
        "provenance": "Raw input summaries stop at the last recorded frame. Recorded totals come from the export. Reconstructed counts and judgement times are experimental and may differ from the actual fail moment."
    }))
}

/// Analyze map-local replay input and the available head-assignment estimates.
pub fn augment(report: &mut Value, frames: &[Frame], beatmap: &Beatmap) {
    if beatmap.mode != 0 || frames.len() < 2 {
        report["analytics_status"] =
            json!("Replay analytics require osu!standard and recorded input frames.");
        return;
    }
    if beatmap.objects.len() > MAX_TARGETS {
        report["analytics_status"] =
            json!("The beatmap exceeds the replay analytics object limit.");
        return;
    }
    let analysis = Analysis {
        objects: &beatmap.objects,
        timing: Timing::from_report(report, beatmap, frames),
    };
    let last_frame_ms = frames[frames.len() - 1].time_ms;
    let observed_objects = beatmap
        .objects
        .partition_point(|object| object.time_ms <= last_frame_ms);
    let failed = failed_prefix(
        report,
        last_frame_ms,
        observed_objects,
        beatmap.objects.len(),
    );
    let object_limit = if failed.is_some() {
        observed_objects
    } else {
        beatmap.objects.len()
    };
    let (targets, circles, sliders) = beatmap.objects.iter().take(object_limit).enumerate().fold(
        (Vec::new(), Vec::new(), Vec::new()),
        |(mut targets, mut circles, mut sliders), (index, object)| {
            match object.kind {
                ObjectKind::Circle => {
                    circles.push(index);
                    targets.push(index);
                }
                ObjectKind::Slider => {
                    sliders.push(index);
                    targets.push(index);
                }
                _ => {}
            }
            (targets, circles, sliders)
        },
    );
    let Some(whole) = analysis.metric(&targets) else {
        if let Some(prefix) = failed {
            report["failed_prefix"] = prefix;
        }
        report["analytics_status"] = json!("No circle or slider targets found.");
        return;
    };
    let known_rate = analysis
        .timing
        .as_ref()
        .map(|timing| timing.clock_rate)
        .or_else(|| {
            report
                .pointer("/beatmap/lazer_reconstruction/clock_rate")
                .and_then(Value::as_f64)
        });
    let clock_rate = known_rate.unwrap_or(1.0);
    let presses = collect_presses(frames);
    let active_end_ms = if failed.is_some() {
        last_frame_ms
    } else {
        beatmap.objects[object_limit - 1].time_ms
    };
    let runs = stream_runs(beatmap, object_limit);
    let thirds = (0..3)
        .filter_map(|index| {
            analysis.metric(&targets[index * targets.len() / 3..(index + 1) * targets.len() / 3])
        })
        .collect::<Vec<_>>();
    let (run_metrics, short_stream_thirds) =
        collect_stream_metrics(&analysis, &runs, &thirds, &presses, clock_rate);
    let scales =
        WINDOW_SIZES.map(|width| windows(&analysis, &targets, width, &presses, clock_rate));
    let (chokes, choke_context_windows) = choke_regions(&scales, &whole);

    report["analytics"] = json!({
        "provenance": {
            "cadence": "Recorded distinct left/right action timestamps in rolling windows and around circle runs of at least eight quarter-beat objects. A dual press is counted on both sides and excluded from adjacent alternation pairs. Very large interval samples use a reported stride for percentiles.",
            "time_base": "Chart times, expected intervals and raw cadence intervals use map time. Assigned offsets use playback time. Cursor velocity and the 20 ms agreement count use playback time when a supported rate is known and map time otherwise.",
            "timing_and_aim": "Estimated assignments from recorded inputs and exact map coordinates. The original timing model includes circles and slider heads. The staged model contributes only circles. Unavailable fields are null. A nearest press or an unmatched head does not establish a miss or combo break.",
            "local_accuracy": "Head-only 300/100/50 estimator from matched offsets and unmatched objects. Recorded client accuracy includes other ruleset judgements.",
            "choke_regions": "Estimated drop against global and comparable window baselines. Context uses inter-object interval, spacing and circle fraction as difficulty proxies. Severity combines accuracy drop, unmatched heads, timing bias and spread, and aim error. Overlapping candidates are summarized by the strongest window.",
            "unmatched_diagnostics": "Nearest raw press in Great window ranked by distance to unstacked coordinates; it can already be assigned to another object.",
            "signed_aim": "Maps cursor offset along the direction from the previous consecutive circle into the current circle. Positive is beyond the target and negative is short along that axis. Uses the reconstructed press assignment.",
            "acceleration": "Magnitude of the change in sampled cursor velocity per second, measured between adjacent interval midpoints. Uses playback seconds for a known clock rate. Percentiles may use a bounded stride sample.",
        },
        "clock_rate": known_rate,
        "timing_source": analysis.timing.as_ref().map(|timing| timing.source),
        "failed_prefix": failed,
        "whole": whole,
        "thirds": thirds,
        "per_object_type": { "circle": analysis.metric(&circles), "slider": analysis.metric(&sliders) },
        "cursor": cursor(frames, beatmap.objects[0].time_ms, active_end_ms, clock_rate),
        "stream_runs": run_metrics,
        "short_stream_thirds": short_stream_thirds,
        "windows": {
            "16": ranked_windows(&scales[0]), "32": ranked_windows(&scales[1]), "64": ranked_windows(&scales[2]),
        },
        "choke_regions": chokes,
        "choke_context_windows": choke_context_windows,
        "unmatched_diagnostics": unmatched_diagnostics(&analysis, &targets, &presses),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beatmap::ExactBeatmap;

    #[test]
    fn cadence_counts_raw_actions_while_staged_accuracy_excludes_slider_heads() {
        let map = ExactBeatmap {
            path: "synthetic.osu".into(),
            bytes: format!(
                "osu file format v14\n[Difficulty]\nCircleSize:4\nOverallDifficulty:7\n[TimingPoints]\n0,400,4,0,0,100,1,0\n[HitObjects]\n{}\n256,192,1800,2,0,L|320:192,1,64",
                (0..8).map(|i| format!("{},192,{},1,0", 120 + i * 16, 1000 + i * 100)).collect::<Vec<_>>().join("\n")
            ).into_bytes(),
        }.parse().unwrap();
        let mut frames = Vec::new();
        let mut target_events = Vec::new();
        for index in 0..9 {
            let time_ms = 1000 + index * 100;
            let x = if index < 8 {
                (120 + index * 16) as f64
            } else {
                256.0
            };
            let signed = if index % 2 == 0 { 2.0 } else { -2.0 };
            frames.push(Frame {
                time_ms: time_ms - 4,
                x,
                y: 192.0,
                buttons: 0,
            });
            frames.push(Frame {
                time_ms,
                x: x + signed,
                y: 192.0,
                buttons: if index % 2 == 0 { 4 } else { 8 },
            });
            target_events.push(json!({
                "target_index": index, "offset_ms": 0.0, "aim_error": 2.0,
                "frame_index": frames.len() - 1, "x": x, "y": 192.0
            }));
        }
        let mut report = json!({ "beatmap": { "staged_timing": {
            "clock_rate": 1.0,
            "great_window_ms": 37.5,
            "ok_window_ms": 83.5,
            "radius_playfield_units": 36.48,
            "target_events": target_events,
        } } });
        augment(&mut report, &frames, &map);
        let analytics = &report["analytics"];
        assert_eq!(analytics["timing_source"], "staged_timing");
        assert_eq!(analytics["whole"]["targets"], 9);
        assert_eq!(analytics["whole"]["timing_targets"], 8);
        assert_eq!(analytics["whole"]["estimated_accuracy_pct"], 100.0);
        assert_eq!(analytics["whole"]["signed_aim_samples"], 7);
        assert_eq!(analytics["whole"]["aim_overshoots"], 3);
        assert_eq!(analytics["whole"]["aim_undershoots"], 4);
        assert!(analytics["per_object_type"]["slider"]["estimated_accuracy_pct"].is_null());
        let taps = &analytics["stream_runs"][0]["taps"];
        assert_eq!(taps["alternate_pairs"], 7);
        assert_eq!(taps["median_interval_ms"], 100.0);
        assert_eq!(taps["within_20ms_of_expected"], 7);
    }

    #[test]
    fn cursor_acceleration_uses_interval_midpoints_and_playback_clock() {
        let frames = [
            Frame {
                time_ms: 0,
                x: 0.0,
                y: 0.0,
                buttons: 0,
            },
            Frame {
                time_ms: 100,
                x: 1.0,
                y: 0.0,
                buttons: 0,
            },
            Frame {
                time_ms: 200,
                x: 4.0,
                y: 0.0,
                buttons: 0,
            },
        ];
        let metrics = cursor(&frames, 0, 200, 1.5);
        assert_eq!(metrics["sampled_velocity_p50"], 30.0);
        let acceleration = metrics["sampled_acceleration_p50"].as_f64().unwrap();
        assert!((acceleration - 450.0).abs() <= 1e-10);
    }

    #[test]
    fn failed_prefix_keeps_recorded_and_reconstructed_evidence_distinct() {
        let report = json!({
            "metadata": { "ScoreInfo": { "rank": "F", "statistics": { "great": 12, "miss": 4 } } },
            "beatmap": { "lazer_reconstruction": {
                "counted_objects": 14,
                "objects": [{ "judgement_map_ms": 150.0 }, { "judgement_map_ms": 98.0 }, {}],
            } },
        });
        let evidence = failed_prefix(&report, 190, 18, 30).expect("failed replay");
        assert_eq!(evidence["recorded_judgements"]["great"], 12);
        assert_eq!(evidence["recorded_judgements"]["miss"], 4);
        assert_eq!(evidence["reconstructed_objects"], 14);
        assert_eq!(evidence["last_reconstructed_judgement_map_ms"], 150.0);
        assert_eq!(evidence["map_objects_total"], 30);
    }
}
