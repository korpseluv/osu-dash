use std::collections::{BTreeMap, VecDeque};

use anyhow::{Result, ensure};
use rosu_map::{
    Beatmap,
    section::hit_objects::{Curve, CurveBuffers, HitObjectKind, SliderEventType, SliderEventsIter},
    util::Pos,
};
use serde::Serialize;

use crate::replay::{Frame, LEFT_BUTTONS, RIGHT_BUTTONS};

use super::spinner::{self, SpinnerResult};

pub const REFERENCE_REVISION: &str = "078f5a226368e62fd2974f8eb167303b41d71cab";
const TAIL_LENIENCY_MS: f64 = 36.0;
// Continuous playback can update within replay gaps. A sample at the beginning
// of a narrow tail window is not guaranteed by the replay.
const NARROW_REPLAY_GAP_MS: f64 = 20.0;
const MAX_CHECKS: usize = 6_000_000;
const MAX_EVENTS_PER_SLIDER: f64 = 4096.0;
const MAX_MAP_OBJECTS: usize = 100_000;
const LEFT: u8 = 1;
const RIGHT: u8 = 2;

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Clock {
    Fixed { rate: f64 },
    Ramp { initial: f64, final_rate: f64 },
}

#[derive(Clone, Copy)]
struct PlaybackClock {
    settings: Clock,
    map_start_ms: f64,
    ramp_duration_ms: f64,
}

impl PlaybackClock {
    fn new(settings: Clock, objects: &[Object]) -> Self {
        let map_start_ms = objects.first().map_or(0.0, |object| object.start_ms);
        let map_end_ms = objects
            .iter()
            .map(|object| object.end_ms)
            .fold(map_start_ms, f64::max);
        Self {
            settings,
            map_start_ms,
            ramp_duration_ms: (0.75 * (map_end_ms - map_start_ms)).max(1.0),
        }
    }

    fn rate_at(self, time_ms: f64) -> f64 {
        match self.settings {
            Clock::Fixed { rate } => rate,
            Clock::Ramp {
                initial,
                final_rate,
            } => {
                let progress =
                    ((time_ms - self.map_start_ms) / self.ramp_duration_ms).clamp(0.0, 1.0);
                let rate = initial + (final_rate - initial) * progress;
                (rate * 100.0).round_ties_even() / 100.0
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Settings {
    pub clock: Clock,
    pub radius: f32,
    pub preempt_ms: f64,
    pub od: f64,
    pub mirror_x: bool,
    pub mirror_y: bool,
    pub spun_out: bool,
    pub classic_note_lock: bool,
    pub classic_slider_scoring: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Circle,
    Slider,
    Spinner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum HitResult {
    Great,
    Ok,
    Meh,
    Miss,
    LargeTickHit,
    LargeTickMiss,
}

impl HitResult {
    fn label(self) -> &'static str {
        match self {
            Self::Great => "great",
            Self::Ok => "ok",
            Self::Meh => "meh",
            Self::Miss => "miss",
            Self::LargeTickHit => "large_tick_hit",
            Self::LargeTickMiss => "large_tick_miss",
        }
    }

    fn is_miss(self) -> bool {
        matches!(self, Self::Miss | Self::LargeTickMiss)
    }
}

#[derive(Clone, Copy, Serialize)]
struct Judgement {
    result: HitResult,
    cause: &'static str,
    judgement_map_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    playback_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offset_ms: Option<f64>,
    #[serde(skip)]
    action: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SubKind {
    Tick,
    Repeat,
    Tail,
}

#[derive(Clone, Copy, Serialize)]
struct SubEvent {
    kind: SubKind,
    time_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    hit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'static str>,
    sample_dependent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    judgement_map_ms: Option<f64>,
}

struct Slider {
    curve: Curve,
    span_ms: f64,
    span_count: i32,
    events: Vec<SubEvent>,
}

fn slider_position(curve: &Curve, span_ms: f64, span_count: i32, elapsed: f64) -> Pos {
    let span_progress = (elapsed / span_ms).clamp(0.0, f64::from(span_count));
    let progress = 1.0 - (1.0 - span_progress.rem_euclid(2.0)).abs();
    curve.position_at(progress)
}

struct Object {
    kind: Kind,
    start_ms: f64,
    end_ms: f64,
    pos: Pos,
    end_pos: Pos,
    path_end_pos: Pos,
    slider: Option<Slider>,
    stack: i32,
}

impl Object {
    fn stacked_pos(&self, radius: f32) -> Pos {
        let shift = -(self.stack as f32) * radius / 10.0;
        self.pos + Pos::new(shift, shift)
    }
}

#[derive(Serialize)]
struct ObjectJudgement {
    target_index: usize,
    kind: Kind,
    time_ms: f64,
    end_time_ms: f64,
    x: f32,
    y: f32,
    stack_height: i32,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    judgement: Option<Judgement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    head: Option<Judgement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slider_events: Option<Vec<SubEvent>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    spinner: Option<SpinnerResult>,
}

#[derive(Serialize)]
pub struct Reconstruction {
    source: &'static str,
    reference_revision: &'static str,
    status: &'static str,
    clock_rate: Option<f64>,
    clock: Clock,
    classic_note_lock: bool,
    classic_slider_scoring: bool,
    counted_objects: usize,
    observed_through_map_ms: f64,
    combo_events: Vec<ComboEvent>,
    estimated_max_combo: Option<usize>,
    objects: Vec<ObjectJudgement>,
    reconstructed: BTreeMap<&'static str, usize>,
    recorded: BTreeMap<&'static str, usize>,
    discrepancies: BTreeMap<&'static str, i64>,
    limitations: &'static [&'static str],
}

#[derive(Serialize)]
struct ComboEvent {
    target_index: usize,
    kind: &'static str,
    judgement_map_ms: f64,
    result: &'static str,
    combo_before: usize,
    combo_after: usize,
}

fn estimated_combo(
    outcomes: &[ObjectJudgement],
    classic_slider: bool,
    unavailable_from: Option<f64>,
) -> (Vec<ComboEvent>, Option<usize>) {
    let mut trace = Vec::new();
    for object in outcomes {
        if let Some(judgement) = object.judgement {
            trace.push(ComboEvent {
                target_index: object.target_index,
                kind: match object.kind {
                    Kind::Circle => "circle",
                    Kind::Slider if classic_slider => "slider",
                    Kind::Slider => "slider_head",
                    Kind::Spinner => "spinner",
                },
                judgement_map_ms: judgement.judgement_map_ms,
                result: judgement.result.label(),
                combo_before: 0,
                combo_after: 0,
            });
        }
        if classic_slider && let Some(head) = object.head {
            trace.push(ComboEvent {
                target_index: object.target_index,
                kind: "slider_head",
                judgement_map_ms: head.judgement_map_ms,
                result: head.result.label(),
                combo_before: 0,
                combo_after: 0,
            });
        }
        for event in object.slider_events.iter().flatten() {
            if let (Some(result), Some(judgement_map_ms)) = (event.result, event.judgement_map_ms) {
                let kind = match event.kind {
                    SubKind::Tick => "slider_tick",
                    SubKind::Repeat => "slider_repeat",
                    SubKind::Tail => "slider_tail",
                };
                trace.push(ComboEvent {
                    target_index: object.target_index,
                    kind,
                    judgement_map_ms,
                    result,
                    combo_before: 0,
                    combo_after: 0,
                });
            }
        }
    }
    if let Some(cutoff) = unavailable_from {
        trace.retain(|event| event.judgement_map_ms < cutoff);
    }
    trace.sort_by(|first, second| {
        first
            .judgement_map_ms
            .total_cmp(&second.judgement_map_ms)
            .then_with(|| (first.kind == "slider").cmp(&(second.kind == "slider")))
    });
    let mut combo = 0;
    let mut maximum = 0;
    for event in &mut trace {
        event.combo_before = combo;
        match event.result {
            "miss" | "large_tick_miss" => combo = 0,
            "ignore_miss" | "small_tick_hit" | "small_tick_miss" => {}
            _ => combo += 1,
        }
        event.combo_after = combo;
        maximum = maximum.max(combo);
    }
    (trace, unavailable_from.is_none().then_some(maximum))
}

#[derive(Clone, Copy)]
struct Windows {
    great: f64,
    ok: f64,
    meh: f64,
    miss: f64,
}

impl Windows {
    fn new(od: f64) -> Self {
        Self {
            great: (80.0 - 6.0 * od).floor() - 0.5,
            ok: (140.0 - 8.0 * od).floor() - 0.5,
            meh: (200.0 - 10.0 * od).floor() - 0.5,
            miss: 400.0,
        }
    }

    fn result(self, offset: f64) -> Option<HitResult> {
        let offset = offset.abs();
        if offset <= self.great {
            Some(HitResult::Great)
        } else if offset <= self.ok {
            Some(HitResult::Ok)
        } else if offset <= self.meh {
            Some(HitResult::Meh)
        } else if offset <= self.miss {
            Some(HitResult::Miss)
        } else {
            None
        }
    }
}

pub fn reconstruct(
    bytes: &[u8],
    frames: &[Frame],
    settings: Settings,
    recorded: &serde_json::Value,
) -> Result<Reconstruction> {
    let beatmap = Beatmap::from_bytes(bytes)?;
    ensure!(
        beatmap.format_version >= 5,
        "lazer reconstruction requires map format v5 or newer"
    );
    ensure!(
        !beatmap.hit_objects.is_empty(),
        "beatmap contains no parsed hit objects"
    );
    ensure!(
        beatmap.hit_objects.len() <= MAX_MAP_OBJECTS,
        "beatmap object limit exceeded"
    );
    ensure!(
        !frames.is_empty(),
        "replay contains no playable input samples"
    );
    let threshold = f64::from(settings.preempt_ms as f32 * beatmap.stack_leniency);
    let legacy_stacks = beatmap.format_version < 6;
    let mut budget = MAX_CHECKS;
    let mut objects = prepare_objects(beatmap, settings, &mut budget)?;
    if legacy_stacks {
        apply_legacy_stacking(&mut objects, threshold, &mut budget)?;
    } else {
        apply_stacking(&mut objects, threshold, &mut budget)?;
    }
    let clock = PlaybackClock::new(settings.clock, &objects);
    let heads = judge_heads(&objects, frames, settings, clock, &mut budget)?;
    let mut counts = BTreeMap::new();
    let mut outcomes = Vec::with_capacity(objects.len());
    let mut counted_objects = 0;
    let observed_through_map_ms = frames.last().map_or(0.0, |frame| frame.time_ms as f64);
    for (index, (object, head)) in objects.into_iter().zip(heads).enumerate() {
        if object.start_ms > observed_through_map_ms && head.is_none() {
            continue;
        }
        let pos = object.stacked_pos(settings.radius);
        let mut outcome = ObjectJudgement {
            target_index: index,
            kind: object.kind,
            time_ms: object.start_ms,
            end_time_ms: object.end_ms,
            x: pos.x,
            y: pos.y,
            stack_height: object.stack,
            judgement: head,
            head: None,
            slider_events: None,
            spinner: None,
        };
        if object.kind == Kind::Spinner {
            let from = frames.partition_point(|frame| (frame.time_ms as f64) < object.start_ms);
            let until = frames.partition_point(|frame| (frame.time_ms as f64) < object.end_ms);
            charge(&mut budget, until.saturating_sub(from))?;
            if let Some(spinner) = spinner::reconstruct(
                frames,
                object.start_ms,
                object.end_ms,
                [f64::from(pos.x), f64::from(pos.y)],
                settings.od,
                |time_ms| clock.rate_at(time_ms),
                settings.spun_out,
            ) {
                let result = match spinner.result {
                    "great" => HitResult::Great,
                    "ok" => HitResult::Ok,
                    "meh" => HitResult::Meh,
                    _ => HitResult::Miss,
                };
                outcome.judgement = Some(Judgement {
                    result,
                    cause: "spinner_rotation",
                    judgement_map_ms: object.end_ms,
                    playback_rate: None,
                    offset_ms: None,
                    action: 0,
                });
                *counts.entry("small_bonus").or_insert(0) += spinner.normal_spins;
                *counts.entry("large_bonus").or_insert(0) += spinner.bonus_spins;
                outcome.spinner = Some(spinner);
            }
        }
        if let Some(mut slider) = object.slider {
            judge_slider(
                &mut slider,
                frames,
                settings,
                pos,
                object.start_ms,
                head,
                &mut budget,
            )?;
            outcome.head = head;
            if settings.classic_slider_scoring {
                outcome.judgement = classic_slider_result(head, &slider.events, object.end_ms);
                if let Some(head) = head {
                    *counts.entry(head.result.label()).or_insert(0) += 1;
                }
            }
            for event in &mut slider.events {
                let label = match (event.kind, event.hit) {
                    (SubKind::Tail, Some(true)) if settings.classic_slider_scoring => {
                        "small_tick_hit"
                    }
                    (SubKind::Tail, Some(false)) if settings.classic_slider_scoring => {
                        "small_tick_miss"
                    }
                    (SubKind::Tail, Some(true)) => "slider_tail_hit",
                    (SubKind::Tail, Some(false)) => "ignore_miss",
                    (_, Some(true)) => "large_tick_hit",
                    (_, Some(false)) => "large_tick_miss",
                    (_, None) => continue,
                };
                event.result = Some(label);
                *counts
                    .entry(if label == "ignore_miss" {
                        "slider_tail_miss"
                    } else {
                        label
                    })
                    .or_insert(0) += 1;
            }
            outcome.slider_events = Some(slider.events);
        }
        if let Some(judgement) = outcome.judgement {
            *counts.entry(judgement.result.label()).or_insert(0) += 1;
            counted_objects += 1;
        }
        outcomes.push(outcome);
    }
    ensure!(
        !counts.is_empty(),
        "No judgements could be reconstructed from the supported objects in the observed replay."
    );
    // Stop the combo trace before an unresolved object could change it.
    let unavailable_from = outcomes
        .iter()
        .filter_map(|object| {
            if object.judgement.is_none() {
                return Some(if object.kind == Kind::Spinner {
                    object.end_time_ms
                } else {
                    object.time_ms
                });
            }
            object
                .slider_events
                .iter()
                .flatten()
                .find(|event| event.hit.is_none())
                .map(|event| {
                    if event.kind == SubKind::Tail {
                        event.time_ms - TAIL_LENIENCY_MS
                    } else {
                        event.time_ms
                    }
                })
        })
        .min_by(f64::total_cmp);
    let (combo_events, estimated_max_combo) =
        estimated_combo(&outcomes, settings.classic_slider_scoring, unavailable_from);
    let mut recorded_counts = BTreeMap::new();
    let mut discrepancies = BTreeMap::new();
    for key in [
        "great",
        "ok",
        "meh",
        "miss",
        "large_tick_hit",
        "large_tick_miss",
        "slider_tail_hit",
        "small_bonus",
        "large_bonus",
        "small_tick_hit",
        "small_tick_miss",
    ] {
        let count = recorded
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default();
        let count = usize::try_from(count)?;
        recorded_counts.insert(key, count);
        if unavailable_from.is_none() {
            let reconstructed = *counts.entry(key).or_insert(0);
            discrepancies.insert(key, i64::try_from(reconstructed)? - i64::try_from(count)?);
        }
    }
    Ok(Reconstruction {
        source: "exact_beatmap_and_recorded_replay_inputs",
        reference_revision: REFERENCE_REVISION,
        status: if unavailable_from.is_some() {
            "partial_reconstruction"
        } else {
            "experimental_reconstruction"
        },
        clock_rate: match settings.clock {
            Clock::Fixed { rate } => Some(rate),
            Clock::Ramp { .. } => None,
        },
        clock: settings.clock,
        classic_note_lock: settings.classic_note_lock,
        classic_slider_scoring: settings.classic_slider_scoring,
        counted_objects,
        observed_through_map_ms,
        combo_events,
        estimated_max_combo,
        objects: outcomes,
        reconstructed: counts,
        recorded: recorded_counts,
        discrepancies,
        limitations: &[
            "reconstructed_outcomes_are_estimates",
            "slider_tracking_depends_on_playback_sampling",
            "combo_order_depends_on_playback_sampling_for_simultaneous_judgements",
            "spinner_rotation_depends_on_playback_sampling",
            "spun_out_spinner_judgements_unavailable",
            "classic_note_lock_approximates_drawable_lifetimes",
        ],
    })
}

fn prepare_objects(
    beatmap: Beatmap,
    settings: Settings,
    budget: &mut usize,
) -> Result<Vec<Object>> {
    let mut curve_buffers = CurveBuffers::default();
    let mut ticks_buffer = Vec::new();
    let mut objects = Vec::with_capacity(beatmap.hit_objects.len());
    for object in beatmap.hit_objects {
        let start_ms = object.start_time;
        let mut slider = None;
        let (kind, pos, end_ms, local_end) = match object.kind {
            HitObjectKind::Circle(circle) => (Kind::Circle, circle.pos, start_ms, Pos::default()),
            HitObjectKind::Spinner(spinner) => (
                Kind::Spinner,
                Pos::new(256.0, 192.0),
                start_ms + spinner.duration,
                Pos::default(),
            ),
            HitObjectKind::Slider(source) => {
                let span_count = source.span_count();
                let velocity = source.velocity;
                ensure!(
                    span_count > 0 && velocity.is_finite() && velocity > 0.0,
                    "invalid slider duration"
                );
                charge(budget, source.path.control_points().len())?;
                let curve = source
                    .path
                    .borrowed_curve(&mut curve_buffers)
                    .to_owned_curve();
                let len = curve.dist();
                let span_ms = len / velocity;
                ensure!(span_ms.is_finite() && span_ms > 0.0, "invalid slider path");
                let timing = beatmap.control_points.timing_point_at(start_ms);
                let difficulty = beatmap.control_points.difficulty_point_at(start_ms);
                let beat_ms = timing.map_or(1000.0, |point| point.beat_len);
                let tick_rate = beatmap.slider_tick_rate;
                ensure!(
                    tick_rate.is_finite() && tick_rate > 0.0,
                    "invalid slider tick rate"
                );
                let mut tick_dist = velocity * beat_ms / tick_rate;
                if beatmap.format_version < 8 {
                    tick_dist /= difficulty.map_or(1.0, |point| point.slider_velocity);
                }
                if difficulty.is_some_and(|point| !point.generate_ticks) {
                    tick_dist = f64::INFINITY;
                }
                ensure!(
                    tick_dist > 0.0
                        && f64::from(span_count) * (len / tick_dist + 1.0) <= MAX_EVENTS_PER_SLIDER,
                    "slider subobject limit exceeded"
                );
                let end_ms = start_ms + span_ms * f64::from(span_count);
                let local_end = curve.position_at(f64::from(span_count % 2));
                let events: Vec<_> = SliderEventsIter::new(
                    start_ms,
                    span_ms,
                    velocity,
                    tick_dist,
                    len,
                    span_count,
                    &mut ticks_buffer,
                )
                .filter_map(|event| {
                    let kind = match event.kind {
                        SliderEventType::Tick => SubKind::Tick,
                        SliderEventType::Repeat => SubKind::Repeat,
                        SliderEventType::Tail => SubKind::Tail,
                        _ => return None,
                    };
                    Some(SubEvent {
                        kind,
                        time_ms: event.time,
                        hit: None,
                        result: None,
                        sample_dependent: false,
                        judgement_map_ms: None,
                    })
                })
                .collect();
                charge(budget, events.len())?;
                slider = Some(Slider {
                    curve,
                    span_ms,
                    span_count,
                    events,
                });
                (Kind::Slider, source.pos, end_ms, local_end)
            }
            HitObjectKind::Hold(_) => anyhow::bail!("unsupported osu!standard hold object"),
        };
        let mut path_end_pos = pos
            + slider
                .as_ref()
                .map_or_else(Pos::default, |slider| slider.curve.position_at(1.0));
        let mut end_pos = pos + local_end;
        let mut pos = pos;
        if settings.mirror_x {
            pos.x = 512.0 - pos.x;
            end_pos.x = 512.0 - end_pos.x;
            path_end_pos.x = 512.0 - path_end_pos.x;
        }
        if settings.mirror_y {
            pos.y = 384.0 - pos.y;
            end_pos.y = 384.0 - end_pos.y;
            path_end_pos.y = 384.0 - path_end_pos.y;
        }
        objects.push(Object {
            kind,
            start_ms,
            end_ms,
            pos,
            end_pos,
            path_end_pos,
            slider,
            stack: 0,
        });
    }
    Ok(objects)
}

fn charge(budget: &mut usize, amount: usize) -> Result<()> {
    *budget = budget
        .checked_sub(amount)
        .ok_or_else(|| anyhow::anyhow!("lazer reconstruction work limit exceeded"))?;
    Ok(())
}

fn distance_sq(a: Pos, b: Pos) -> f32 {
    let delta = a - b;
    delta.x * delta.x + delta.y * delta.y
}

fn apply_stacking(objects: &mut [Object], threshold: f64, budget: &mut usize) -> Result<()> {
    for index in (1..objects.len()).rev() {
        let mut anchor = index;
        let kind = objects[index].kind;
        if kind == Kind::Spinner || objects[index].stack != 0 {
            continue;
        }
        for previous in (0..index).rev() {
            charge(budget, 1)?;
            let older = &objects[previous];
            let newer = &objects[anchor];
            if older.kind == Kind::Spinner {
                continue;
            }
            if kind == Kind::Circle {
                if newer.start_ms.trunc() - older.end_ms.trunc() > threshold {
                    break;
                }
                if older.kind == Kind::Slider && distance_sq(older.end_pos, newer.pos) < 9.0 {
                    let end = older.end_pos;
                    let shift = newer.stack - older.stack + 1;
                    charge(budget, index - previous)?;
                    for object in &mut objects[previous + 1..=index] {
                        if distance_sq(end, object.pos) < 9.0 {
                            object.stack -= shift;
                        }
                    }
                    break;
                }
                if distance_sq(older.pos, newer.pos) >= 9.0 {
                    continue;
                }
            } else {
                if newer.start_ms - older.start_ms > threshold {
                    break;
                }
                if distance_sq(older.end_pos, newer.pos) >= 9.0 {
                    continue;
                }
            }
            objects[previous].stack = objects[anchor].stack + 1;
            anchor = previous;
        }
    }
    Ok(())
}

// v5 maps use the forward legacy pass and the path end regardless of repeat parity.
fn apply_legacy_stacking(objects: &mut [Object], threshold: f64, budget: &mut usize) -> Result<()> {
    for index in 0..objects.len() {
        let (processed, later) = objects.split_at_mut(index + 1);
        let object = &mut processed[index];
        if object.stack != 0 && object.kind != Kind::Slider {
            continue;
        }
        let mut last_time = object.end_ms;
        let mut tail_count = 0;
        for next in later {
            charge(budget, 1)?;
            if next.start_ms - threshold > last_time {
                break;
            }
            if distance_sq(object.pos, next.pos) < 9.0 {
                object.stack += 1;
                last_time = next.start_ms;
            } else if distance_sq(object.path_end_pos, next.pos) < 9.0 {
                tail_count += 1;
                next.stack -= tail_count;
                last_time = next.start_ms;
            }
        }
    }
    Ok(())
}

fn actions(frame: &Frame) -> u8 {
    u8::from(frame.buttons & LEFT_BUTTONS != 0) * LEFT
        + u8::from(frame.buttons & RIGHT_BUTTONS != 0) * RIGHT
}

fn judge_heads(
    objects: &[Object],
    frames: &[Frame],
    settings: Settings,
    clock: PlaybackClock,
    budget: &mut usize,
) -> Result<Vec<Option<Judgement>>> {
    let windows = Windows::new(settings.od);
    let radius_sq = settings.radius * settings.radius;
    let mut results = vec![None; objects.len()];
    let mut frontier = 0;
    let mut deadline_frontier = 0;
    let mut queue = VecDeque::new();
    let mut prior = 0;
    let deadline = |object: &Object| object.start_ms + windows.meh;
    let latest = |object: &Object| {
        if settings.classic_note_lock {
            object.end_ms.max(deadline(object))
        } else {
            deadline(object)
        }
    };
    for frame in frames {
        let time_ms = frame.time_ms as f64;
        while deadline_frontier < objects.len() && deadline(&objects[deadline_frontier]) < time_ms {
            let object = &objects[deadline_frontier];
            if object.kind != Kind::Spinner && results[deadline_frontier].is_none() {
                results[deadline_frontier] = Some(miss_for_head(
                    object,
                    settings,
                    deadline(object),
                    "expired_window",
                ));
            }
            deadline_frontier += 1;
        }
        while queue
            .front()
            .is_some_and(|&index: &usize| latest(&objects[index]) < time_ms)
        {
            queue.pop_front();
        }
        while frontier < objects.len() && objects[frontier].start_ms <= time_ms + windows.miss {
            let object = &objects[frontier];
            if latest(object) >= time_ms
                && (object.kind != Kind::Spinner || settings.classic_note_lock)
            {
                queue.push_back(frontier);
            }
            frontier += 1;
        }
        let current = actions(frame);
        let pressed = current & !prior;
        prior = current;
        let cursor = Pos::new(frame.x as f32, frame.y as f32);
        for action in [LEFT, RIGHT] {
            if pressed & action == 0 {
                continue;
            }
            let mut last_pending = None;
            for &index in &queue {
                charge(budget, 1)?;
                let object = &objects[index];
                let hovered = distance_sq(cursor, object.stacked_pos(settings.radius)) <= radius_sq;
                if object.kind == Kind::Spinner || latest(object) < time_ms {
                    continue;
                }
                if results[index].is_some() {
                    if settings.classic_note_lock
                        && object.kind == Kind::Slider
                        && hovered
                        && time_ms <= object.end_ms
                    {
                        break;
                    }
                    last_pending = Some(time_ms);
                    continue;
                }
                let offset = time_ms - object.start_ms;
                if time_ms + settings.preempt_ms < object.start_ms {
                    break;
                }
                if hovered {
                    let blocked = if settings.classic_note_lock {
                        offset.abs() >= windows.miss
                            || legacy_blocks(objects, &results, &queue, index, time_ms, budget)?
                    } else {
                        last_pending.is_some_and(|start| time_ms < start && start < object.start_ms)
                    };
                    if !blocked && let Some(result) = windows.result(offset) {
                        let result =
                            if settings.classic_slider_scoring && object.kind == Kind::Slider {
                                if result.is_miss() {
                                    HitResult::LargeTickMiss
                                } else {
                                    HitResult::LargeTickHit
                                }
                            } else {
                                result
                            };
                        results[index] = Some(Judgement {
                            result,
                            cause: "replay_press",
                            judgement_map_ms: time_ms,
                            playback_rate: Some(clock.rate_at(time_ms)),
                            offset_ms: Some(offset / clock.rate_at(time_ms)),
                            action,
                        });
                        if !settings.classic_note_lock {
                            for &before in &queue {
                                charge(budget, 1)?;
                                if objects[before].start_ms >= object.start_ms {
                                    break;
                                }
                                if results[before].is_none() {
                                    results[before] = Some(miss_for_head(
                                        &objects[before],
                                        settings,
                                        time_ms,
                                        "note_lock",
                                    ));
                                }
                            }
                        }
                    }
                    // Hovering consumes the input even if it is blocked by the hit policy.
                    break;
                }
                last_pending = Some(object.start_ms);
            }
        }
    }
    let last = frames.last().map_or(0.0, |frame| frame.time_ms as f64);
    for (object, result) in objects.iter().zip(&mut results) {
        let deadline = object.start_ms + windows.meh;
        if result.is_none() && object.kind != Kind::Spinner && last > deadline {
            *result = Some(miss_for_head(object, settings, deadline, "expired_window"));
        }
    }
    Ok(results)
}

fn legacy_blocks(
    objects: &[Object],
    results: &[Option<Judgement>],
    queue: &VecDeque<usize>,
    index: usize,
    time_ms: f64,
    budget: &mut usize,
) -> Result<bool> {
    let candidate = &objects[index];
    let mut previous_is_unfinished_stack = false;
    for &earlier in queue {
        if earlier == index {
            return Ok(previous_is_unfinished_stack);
        }
        charge(budget, 1)?;
        let prior = &objects[earlier];
        let pending = match prior.kind {
            Kind::Circle => results[earlier].is_none(),
            Kind::Slider => time_ms < prior.end_ms || results[earlier].is_none(),
            Kind::Spinner => time_ms < prior.end_ms,
        };
        if pending && prior.end_ms + 3.0 < candidate.start_ms {
            return Ok(true);
        }
        previous_is_unfinished_stack = pending && prior.stack > 0;
    }
    Ok(false)
}

fn classic_slider_result(
    head: Option<Judgement>,
    events: &[SubEvent],
    end_ms: f64,
) -> Option<Judgement> {
    let head = head?;
    if events.iter().any(|event| event.hit.is_none()) {
        return None;
    }
    let hits = events
        .iter()
        .filter(|event| event.hit == Some(true))
        .count()
        + usize::from(!head.result.is_miss());
    let total = events.len() + 1;
    let judgement_map_ms = events
        .iter()
        .filter_map(|event| event.judgement_map_ms)
        .fold(end_ms.max(head.judgement_map_ms), f64::max);
    Some(Judgement {
        result: if hits == total {
            HitResult::Great
        } else if hits == 0 {
            HitResult::Miss
        } else if hits * 2 >= total {
            HitResult::Ok
        } else {
            HitResult::Meh
        },
        cause: "classic_slider_subjudgements",
        judgement_map_ms,
        playback_rate: None,
        offset_ms: None,
        action: 0,
    })
}

fn miss_for_head(
    object: &Object,
    settings: Settings,
    time_ms: f64,
    cause: &'static str,
) -> Judgement {
    Judgement {
        result: if settings.classic_slider_scoring && object.kind == Kind::Slider {
            HitResult::LargeTickMiss
        } else {
            HitResult::Miss
        },
        cause,
        judgement_map_ms: time_ms,
        playback_rate: None,
        offset_ms: None,
        action: 0,
    }
}

fn judge_slider(
    slider: &mut Slider,
    frames: &[Frame],
    settings: Settings,
    pos: Pos,
    start_ms: f64,
    head: Option<Judgement>,
    budget: &mut usize,
) -> Result<()> {
    let Some(head) = head else { return Ok(()) };
    let end_ms = start_ms + slider.span_ms * f64::from(slider.span_count);
    let max_ms = end_ms.max(head.judgement_map_ms);
    let follow = settings.radius * 2.4;
    let radius_sq = settings.radius * settings.radius;
    let follow_sq = follow * follow;
    let start_frame = frames
        .partition_point(|frame| (frame.time_ms as f64) < start_ms.min(head.judgement_map_ms));
    let mut frame_index = start_frame;
    let mut counter = 0;
    let mut held = frames.get(start_frame.wrapping_sub(1)).map_or(0, actions);
    let mut tracked = false;
    let head_button = if head.result.is_miss() {
        0
    } else {
        head.action
    };
    let mut switch_at = None;
    while let Some(frame) = frames.get(frame_index) {
        let time_ms = frame.time_ms as f64;
        // The last update may be slightly past the tail, but must come from the replay.
        if time_ms > max_ms && counter == slider.events.len() {
            break;
        }
        charge(budget, 1)?;
        let current = actions(frame);
        if head_button != 0
            && time_ms >= head.judgement_map_ms
            && switch_at.is_none()
            && held & !head_button == 0
        {
            switch_at = Some(time_ms);
        }
        let cursor = Pos::new(frame.x as f32, frame.y as f32);
        let local = |time| {
            let mut offset = slider_position(
                &slider.curve,
                slider.span_ms,
                slider.span_count,
                time - start_ms,
            );
            if settings.mirror_x {
                offset.x = -offset.x;
            }
            if settings.mirror_y {
                offset.y = -offset.y;
            }
            pos + offset
        };
        let follow_pos = local(time_ms);
        let head_is_judged = time_ms >= head.judgement_map_ms;

        // Late heads can recover only the nested objects within the expanded follow area.
        let retroactive = head_button != 0
            && time_ms == head.judgement_map_ms
            && distance_sq(cursor, follow_pos) <= follow_sq;
        if retroactive {
            let through = slider
                .events
                .partition_point(|event| event.time_ms <= time_ms);
            charge(budget, through.saturating_sub(counter))?;
            let recovered = slider.events[counter..through]
                .iter()
                .all(|event| distance_sq(cursor, local(event.time_ms)) <= follow_sq);
            for event in &mut slider.events[counter..through] {
                event.hit = Some(recovered);
                event.judgement_map_ms = Some(time_ms);
            }
            counter = through;
            tracked = recovered || distance_sq(cursor, follow_pos) <= radius_sq;
        }
        let valid_button = if !head_is_judged
            || head_button == 0
            || switch_at.is_some_and(|switch| time_ms > switch)
        {
            current != 0
        } else {
            current & head_button != 0
        };
        tracked = valid_button
            && distance_sq(cursor, follow_pos) <= if tracked { follow_sq } else { radius_sq };

        if head_is_judged {
            while let Some(event) = slider.events.get_mut(counter) {
                let early_tail =
                    event.kind == SubKind::Tail && time_ms >= event.time_ms - TAIL_LENIENCY_MS;
                if time_ms < event.time_ms && !(early_tail && tracked) {
                    break;
                }
                event.hit = Some(tracked);
                event.sample_dependent &= !tracked;
                event.judgement_map_ms = Some(time_ms);
                counter += 1;
            }
        }
        // Stock replay playback interpolates the cursor while keeping actions from the preceding sample.
        if head_is_judged && let Some(next) = frames.get(frame_index + 1) {
            let next_ms = next.time_ms as f64;
            while let Some(event) = slider.events.get(counter).copied() {
                let trigger = if event.kind == SubKind::Tail {
                    (event.time_ms - TAIL_LENIENCY_MS).max(time_ms)
                } else {
                    event.time_ms
                };
                if trigger <= time_ms || trigger >= next_ms {
                    break;
                }
                let ratio = ((trigger - time_ms) / (next_ms - time_ms)) as f32;
                let next_cursor = Pos::new(next.x as f32, next.y as f32);
                let interpolated = cursor + (next_cursor - cursor) * ratio;
                let valid_button =
                    if head_button == 0 || switch_at.is_some_and(|switch| trigger > switch) {
                        current != 0
                    } else {
                        current & head_button != 0
                    };
                let would_track = valid_button
                    && distance_sq(interpolated, local(trigger))
                        <= if tracked { follow_sq } else { radius_sq };
                if current != 0 && next_ms - trigger <= NARROW_REPLAY_GAP_MS {
                    if event.kind == SubKind::Tail && would_track {
                        slider.events[counter].sample_dependent = true;
                    }
                    break;
                }
                tracked = would_track;
                if event.kind == SubKind::Tail && !tracked {
                    break;
                }
                let event = &mut slider.events[counter];
                event.hit = Some(tracked);
                event.sample_dependent = true;
                event.judgement_map_ms = Some(trigger);
                counter += 1;
            }
        }
        held = current;
        frame_index += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const CIRCLES: &[u8] = b"osu file format v14

[Difficulty]
CircleSize:5
OverallDifficulty:5

[HitObjects]
100,192,1000,1,0,0:0:0:0:
250,192,1100,1,0,0:0:0:0:
300,192,3000,1,0,0:0:0:0:
";
    const SLIDER: &[u8] = b"osu file format v14

[Difficulty]
CircleSize:5
OverallDifficulty:5
SliderMultiplier:1
SliderTickRate:1

[TimingPoints]
0,500,4,0,0,100,1,0

[HitObjects]
100,192,1000,2,0,L|300:192,1,200
";

    fn settings() -> Settings {
        Settings {
            clock: Clock::Fixed { rate: 1.0 },
            radius: 32.0,
            preempt_ms: 1200.0,
            od: 5.0,
            mirror_x: false,
            mirror_y: false,
            spun_out: false,
            classic_note_lock: false,
            classic_slider_scoring: false,
        }
    }

    fn frame(time_ms: i64, x: f64, buttons: i32) -> Frame {
        Frame {
            time_ms,
            x,
            y: 192.0,
            buttons,
        }
    }

    #[test]
    fn native_note_lock_waits_for_previous_start_and_keeps_failed_prefix() {
        let frames = [
            frame(900, 250.0, 0),
            frame(980, 250.0, 1),
            frame(1010, 250.0, 0),
            frame(1050, 250.0, 1),
            frame(1200, 250.0, 0),
        ];
        let report = reconstruct(CIRCLES, &frames, settings(), &json!({"miss":1,"ok":1})).unwrap();
        assert_eq!(report.objects.len(), 2);
        let prior = report.objects[0].judgement.unwrap();
        assert_eq!(prior.result, HitResult::Miss);
        assert_eq!(prior.cause, "note_lock");
        let later = report.objects[1].judgement.unwrap();
        assert_eq!(later.result, HitResult::Ok);
        assert_eq!(later.offset_ms, Some(-50.0));
        assert_eq!(report.estimated_max_combo, Some(1));
    }

    // Reproduces the pinned native replay release-at-end-minus-30 boundary case.
    #[test]
    fn slider_tail_possible_between_frames_is_marked_without_awarding_combo() {
        let frames = [
            frame(950, 100.0, 0),
            frame(1000, 100.0, 1),
            frame(1500, 200.0, 1),
            frame(1960, 292.0, 1),
            frame(1970, 294.0, 0),
            frame(2000, 300.0, 0),
            frame(2100, 300.0, 0),
        ];
        let report = reconstruct(SLIDER, &frames, settings(), &json!({})).unwrap();
        let slider = &report.objects[0];
        let events = slider.slider_events.as_ref().unwrap();
        assert_eq!(events[0].hit, Some(true));
        assert_eq!(events[0].judgement_map_ms, Some(1500.0));
        assert_eq!(events[1].result, Some("ignore_miss"));
        assert!(events[1].sample_dependent);
        assert_eq!(report.estimated_max_combo, Some(2));
    }

    #[test]
    fn classic_slider_uses_proportion_and_does_not_add_combo_on_small_tick() {
        let frames = [
            frame(950, 100.0, 0),
            frame(1000, 100.0, 1),
            frame(1500, 200.0, 1),
            frame(1960, 292.0, 1),
            frame(1970, 294.0, 1),
            frame(2000, 300.0, 0),
            frame(2100, 300.0, 0),
        ];
        let settings = Settings {
            classic_note_lock: true,
            classic_slider_scoring: true,
            ..settings()
        };
        let report = reconstruct(SLIDER, &frames, settings, &json!({})).unwrap();
        let slider = &report.objects[0];
        assert_eq!(slider.judgement.unwrap().result, HitResult::Great);
        assert_eq!(slider.head.unwrap().result, HitResult::LargeTickHit);
        assert_eq!(
            slider.slider_events.as_ref().unwrap()[1].result,
            Some("small_tick_hit")
        );
        assert_eq!(report.estimated_max_combo, Some(3));
    }

    #[test]
    fn rate_ramps_leave_map_windows_fixed_and_use_rate_at_hit_for_offsets() {
        let frames = [
            frame(900, 100.0, 0),
            frame(1020, 100.0, 1),
            frame(1090, 250.0, 0),
            frame(1120, 250.0, 1),
            frame(1200, 250.0, 0),
        ];
        let settings = Settings {
            clock: Clock::Ramp {
                initial: 0.8,
                final_rate: 1.4,
            },
            ..settings()
        };
        let report = reconstruct(CIRCLES, &frames, settings, &json!({})).unwrap();
        let earlier = report.objects[0].judgement.unwrap();
        let later = report.objects[1].judgement.unwrap();
        assert_eq!(earlier.result, HitResult::Great);
        assert_eq!(later.result, HitResult::Great);
        assert_eq!(earlier.playback_rate, Some(0.81));
        assert_eq!(later.playback_rate, Some(0.85));
        assert_eq!(later.offset_ms, Some(20.0 / 0.85));
    }

    #[test]
    fn unavailable_judgements_do_not_publish_a_zero_estimate() {
        let spinner = b"osu file format v14

[HitObjects]
256,192,1000,8,0,1800,0:0:0:0:
";
        let frames = [frame(900, 256.0, 0), frame(2000, 256.0, 0)];
        let so = Settings {
            spun_out: true,
            ..settings()
        };
        let error = reconstruct(spinner, &frames, so, &json!({"great":1}))
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("No judgements could be reconstructed")
        );

        let report = reconstruct(spinner, &frames, settings(), &json!({"miss":1})).unwrap();
        let data = serde_json::to_value(report).unwrap();
        assert_eq!(data["reconstructed"]["miss"], 1);
        assert_eq!(data["estimated_max_combo"], 0);
    }

    #[test]
    fn partial_model_keeps_known_counts_and_cuts_combo_at_unknown_spinner() {
        let mixed_map = b"osu file format v14

[HitObjects]
100,192,1000,1,0,0:0:0:0:
256,192,1800,8,0,2700,0:0:0:0:
100,192,3000,1,0,0:0:0:0:
";
        let frames = [
            frame(900, 100.0, 0),
            frame(1000, 100.0, 1),
            frame(1200, 100.0, 0),
            frame(3000, 100.0, 1),
        ];
        let so = Settings {
            spun_out: true,
            ..settings()
        };
        let report = reconstruct(mixed_map, &frames, so, &json!({"great":3})).unwrap();
        let data = serde_json::to_value(report).unwrap();
        assert_eq!(data["status"], "partial_reconstruction");
        assert_eq!(data["reconstructed"], json!({"great":2}));
        assert_eq!(data["recorded"]["great"], 3);
        assert_eq!(data["discrepancies"], json!({}));
        assert!(data["estimated_max_combo"].is_null());
        let combo = data["combo_events"].as_array().unwrap();
        assert_eq!(combo.len(), 1);
        assert_eq!(combo[0]["target_index"], 0);
    }
}
