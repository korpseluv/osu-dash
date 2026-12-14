mod lazer;
mod spinner;

use std::path::Path;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    beatmap::{Beatmap, ExactBeatmap, ObjectKind, map_checksum, resolve_exact},
    replay::{FIRST_LAZER_VERSION, Frame, LEFT_BUTTONS, Metadata, RIGHT_BUTTONS, pressed},
};

const MAX_TARGET_CHECKS: usize = 5_000_000;
const RATE_FAST: u32 = 64 | 512;
const RATE_SLOW: u32 = 256;
const LEGACY_STAGED_MODS: u32 = 1 | 2 | 8 | 16 | RATE_FAST | RATE_SLOW | 1024 | 4096;

const BASELINE_LIMITS: &[&str] = &[
    "unstacked_targets",
    "slider_bodies_excluded",
    "spinner_judgements_excluded",
    "note_lock_unmodeled",
];
const STAGED_LIMITS: &[&str] = &[
    "circle_stacking_for_map_format_6_or_newer",
    "slider_paths_and_endpoint_stacking_unmodeled",
    "slider_judgements_unavailable",
    "spinner_judgements_unavailable",
    "note_lock_unmodeled",
];

pub fn augment(
    report: &mut Value,
    metadata: &Metadata,
    frames: &[Frame],
    path: &Path,
) -> Result<()> {
    augment_exact(
        report,
        metadata,
        frames,
        &resolve_exact(path, &metadata.beatmap_md5)?,
    )
}

pub fn augment_exact(
    report: &mut Value,
    metadata: &Metadata,
    frames: &[Frame],
    exact: &ExactBeatmap,
) -> Result<()> {
    ensure!(
        map_checksum(&exact.bytes).eq_ignore_ascii_case(&metadata.beatmap_md5),
        "beatmap checksum does not match the replay"
    );
    let beatmap = exact.parse()?;
    augment_parsed(report, metadata, frames, &beatmap)?;
    augment_lazer(report, metadata, frames, &beatmap, exact);
    Ok(())
}

/// Reuse an already verified and parsed map. Use augment_exact at public path boundaries.
pub(crate) fn augment_parsed(
    report: &mut Value,
    metadata: &Metadata,
    frames: &[Frame],
    beatmap: &Beatmap,
) -> Result<()> {
    ensure!(
        report.is_object(),
        "timing analysis requires a report object"
    );
    let lazer = metadata.version >= FIRST_LAZER_VERSION;
    let score = metadata
        .score_info
        .as_ref()
        .and_then(|value| RecordedScoreInfo::deserialize(value).ok());
    let recorded = if lazer {
        score.as_ref().and_then(|score| score.statistics)
    } else {
        Some(HitCounts {
            great: usize::from(metadata.count300),
            ok: usize::from(metadata.count100),
            meh: usize::from(metadata.count50),
            miss: usize::from(metadata.count_miss),
        })
    };
    let complete = recorded.is_some_and(|counts| counts.total() == Some(beatmap.objects.len()))
        && score
            .as_ref()
            .is_none_or(|score| !score.rank.eq_ignore_ascii_case("F"));
    let standard = metadata.ruleset == 0 && beatmap.mode == 0 && beatmap.format >= 5;
    let baseline_rate = score
        .as_ref()
        .and_then(|score| score.baseline_rate(metadata.mods));
    let baseline = if standard && complete && lazer {
        baseline_rate.and_then(|rate| {
            let difficulty = Difficulty::unmodified(beatmap, rate);
            let targets = replay_targets(beatmap, difficulty, false)?;
            match_timing(
                &targets,
                frames,
                recorded.unwrap_or_default(),
                difficulty,
                BASELINE_LIMITS,
            )
        })
    } else {
        None
    };
    let timing_status = if !standard || !complete || !lazer {
        "The original estimate covers completed osu!lazer standard replays."
    } else if baseline_rate.is_none() {
        "The original estimate supports unmodded replays and individual constant-rate mods."
    } else if baseline.is_none() {
        "The available input samples could not be matched to enough targets within the analysis limits."
    } else {
        "Estimated from recorded presses and exact map coordinates. Stacking, slider body tracking and spinner judgements are outside this model."
    };

    let mut entry = json!({
        "title": beatmap.title,
        "difficulty": beatmap.difficulty,
        "checksum_verified": true,
        "timing_status": timing_status,
    });
    if let Some(baseline) = &baseline {
        entry["timing"] = serde_json::to_value(baseline)?;
    }

    let staged_difficulty = if lazer {
        score
            .as_ref()
            .and_then(|score| score.staged_difficulty(metadata.mods, beatmap))
    } else {
        legacy_difficulty(metadata.mods, beatmap)
    };
    let staged = if standard && complete {
        staged_difficulty.and_then(|difficulty| {
            let targets = replay_targets(beatmap, difficulty, true)?;
            match_timing(
                &targets,
                frames,
                recorded.unwrap_or_default(),
                difficulty,
                STAGED_LIMITS,
            )
        })
    } else {
        None
    };
    if let Some(staged) = &staged {
        entry["staged_timing"] = serde_json::to_value(staged)?;
        entry["staged_timing"]["client"] = json!(if lazer { "lazer" } else { "stable" });
        entry["staged_timing_status"] = json!(
            "Estimated circle timing from replay inputs and exact map coordinates. Circles are stack-adjusted where possible. Slider heads are press candidates only."
        );
    } else {
        entry["staged_timing_status"] = json!(if !standard || !complete {
            "The staged estimate requires a completed osu!standard replay with recorded judgement totals and a v5 or newer beatmap."
        } else if staged_difficulty.is_none() {
            "The replay's modifiers or settings are outside the staged estimate's supported set."
        } else {
            "The available input samples could not be matched to enough targets within the analysis limits."
        });
    }
    report["beatmap"] = entry;
    if baseline.is_some() || staged.is_some() {
        report["hit_timing_unavailable_reason"] = json!(
            "The beatmap report contains reconstructed timing estimates. Exact per-object judgements are unavailable."
        );
    }
    Ok(())
}

/// Add the pinned lazer reconstruction without replacing the Go-compatible estimates.
pub(crate) fn augment_lazer(
    report: &mut Value,
    metadata: &Metadata,
    frames: &[Frame],
    beatmap: &Beatmap,
    exact: &ExactBeatmap,
) {
    if metadata.ruleset != 0 || metadata.version < FIRST_LAZER_VERSION || beatmap.mode != 0 {
        return;
    }
    let unavailable = |report: &mut Value, message: &str| {
        report["beatmap"]["lazer_reconstruction_status"] = json!(message);
    };
    let Some(score_info) = metadata.score_info.as_ref() else {
        unavailable(report, "The replay has no lazer score information.");
        return;
    };
    let Some(score) = RecordedScoreInfo::deserialize(score_info).ok() else {
        unavailable(
            report,
            "The replay's lazer score information could not be decoded.",
        );
        return;
    };
    if !score_info["statistics"].is_object() {
        unavailable(report, "The replay has no recorded lazer judgement totals.");
        return;
    }
    let Some(settings) = score.lazer_settings(metadata.mods, beatmap) else {
        unavailable(
            report,
            "The replay's modifiers or settings are outside this model.",
        );
        return;
    };
    match lazer::reconstruct(&exact.bytes, frames, settings, &score_info["statistics"])
        .and_then(|reconstruction| Ok(serde_json::to_value(reconstruction)?))
    {
        Ok(reconstruction) => {
            report["beatmap"]["lazer_reconstruction"] = reconstruction;
            report["beatmap"]["lazer_reconstruction_status"] = json!(
                "Experimental reconstruction from the exact beatmap and replay input. Recorded totals and model differences are shown separately."
            );
            report["hit_timing_unavailable_reason"] = json!(
                "The beatmap report contains reconstructed timing estimates. Exact per-object judgements are unavailable."
            );
        }
        Err(error) => unavailable(report, &error.to_string()),
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default)]
struct HitCounts {
    great: usize,
    ok: usize,
    meh: usize,
    miss: usize,
}

impl HitCounts {
    fn hits(self) -> Option<usize> {
        self.great.checked_add(self.ok)?.checked_add(self.meh)
    }

    fn total(self) -> Option<usize> {
        self.hits()?.checked_add(self.miss)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RecordedScoreInfo {
    rank: String,
    statistics: Option<HitCounts>,
    mods: Vec<ScoreMod>,
}

#[derive(Deserialize)]
struct ScoreMod {
    acronym: String,
    #[serde(default)]
    settings: Option<Value>,
}

impl ScoreMod {
    fn rate(&self) -> Option<(f64, u32)> {
        let (default, flags) = match self.acronym.as_str() {
            "DT" | "NC" => (1.5, RATE_FAST),
            "HT" | "DC" => (0.75, RATE_SLOW),
            _ => return None,
        };
        let rate = match self
            .settings
            .as_ref()
            .and_then(|settings| settings.get("speed_change"))
        {
            Some(Value::Null) | None => default,
            Some(rate) => rate.as_f64()?,
        };
        (rate.is_finite() && (0.01..=100.0).contains(&rate)).then_some((rate, flags))
    }

    fn supported_settings(&self) -> bool {
        self.settings.as_ref().is_none_or(|settings| {
            settings.as_object().is_some_and(|settings| {
                settings.keys().all(|key| {
                    matches!(self.acronym.as_str(), "DT" | "NC" | "HT" | "DC")
                        && matches!(key.as_str(), "speed_change" | "adjust_pitch")
                })
            })
        })
    }
}

impl RecordedScoreInfo {
    fn baseline_rate(&self, flags: u32) -> Option<f64> {
        match self.mods.as_slice() {
            [] if flags == 0 => Some(1.0),
            [score_mod] if score_mod.supported_settings() => {
                let (rate, allowed) = score_mod.rate()?;
                (flags & !allowed == 0).then_some(rate)
            }
            _ => None,
        }
    }

    fn staged_difficulty(&self, flags: u32, beatmap: &Beatmap) -> Option<Difficulty> {
        fixed_difficulty(&self.mods, flags, beatmap)
    }

    fn lazer_settings(&self, flags: u32, beatmap: &Beatmap) -> Option<lazer::Settings> {
        let mut extras = ["DA", "MR", "WU", "WD", "CL"].into_iter();
        if extras.any(|acronym| {
            self.mods
                .iter()
                .filter(|item| item.acronym == acronym)
                .count()
                > 1
        }) {
            return None;
        }
        let specials =
            |item: &&ScoreMod| matches!(item.acronym.as_str(), "DA" | "MR" | "WU" | "WD" | "CL");
        let mut difficulty = fixed_difficulty(
            self.mods.iter().filter(|item| !specials(item)),
            flags,
            beatmap,
        )?;
        let mut mirror_x = false;
        let mut mirror_y = difficulty.mirrored;
        let mut clock = lazer::Clock::Fixed {
            rate: difficulty.rate,
        };
        let mut ramp = false;
        let mut classic_note_lock = false;
        let mut classic_slider_scoring = false;
        for item in self.mods.iter().filter(specials) {
            match item.acronym.as_str() {
                "DA" => apply_lazer_difficulty_adjust(item.settings.as_ref(), &mut difficulty)?,
                "CL" => {
                    let settings = checked_mod_settings(
                        item.settings.as_ref(),
                        &[
                            "no_slider_head_accuracy",
                            "classic_note_lock",
                            "always_play_tail_sample",
                            "fade_hit_circle_early",
                            "classic_health",
                        ],
                    )?;
                    classic_note_lock = bool_setting(settings, "classic_note_lock", true)?;
                    classic_slider_scoring =
                        bool_setting(settings, "no_slider_head_accuracy", true)?;
                }
                "MR" => {
                    let settings = checked_mod_settings(item.settings.as_ref(), &["reflection"])?;
                    if mirror_y {
                        return None;
                    }
                    match settings.and_then(|settings| settings.get("reflection")) {
                        None | Some(Value::Null) => mirror_x = true,
                        Some(Value::Number(number)) => match number.as_i64()? {
                            0 => mirror_x = true,
                            1 => mirror_y = true,
                            2 => {
                                mirror_x = true;
                                mirror_y = true;
                            }
                            _ => return None,
                        },
                        Some(Value::String(name)) if name.eq_ignore_ascii_case("horizontal") => {
                            mirror_x = true
                        }
                        Some(Value::String(name)) if name.eq_ignore_ascii_case("vertical") => {
                            mirror_y = true
                        }
                        Some(Value::String(name)) if name.eq_ignore_ascii_case("both") => {
                            mirror_x = true;
                            mirror_y = true;
                        }
                        _ => return None,
                    }
                }
                "WU" | "WD" => {
                    if ramp || self.mods.iter().any(|item| item.rate().is_some()) {
                        return None;
                    }
                    let settings = checked_mod_settings(
                        item.settings.as_ref(),
                        &["initial_rate", "final_rate", "adjust_pitch"],
                    )?;
                    let default_end = if item.acronym == "WU" { 1.5 } else { 0.75 };
                    let initial = number_setting(settings, "initial_rate", 1.0, 0.01..=10.0)?;
                    let final_rate =
                        number_setting(settings, "final_rate", default_end, 0.01..=10.0)?;
                    clock = lazer::Clock::Ramp {
                        initial,
                        final_rate,
                    };
                    ramp = true;
                }
                _ => unreachable!(),
            }
        }
        Some(lazer::Settings {
            clock,
            radius: (54.4 - 4.48 * difficulty.cs) as f32,
            preempt_ms: difficulty.stack_threshold(1.0),
            od: difficulty.od,
            mirror_x,
            mirror_y,
            spun_out: self.mods.iter().any(|item| item.acronym == "SO"),
            classic_note_lock,
            classic_slider_scoring,
        })
    }
}

fn checked_mod_settings<'a>(
    settings: Option<&'a Value>,
    keys: &[&str],
) -> Option<Option<&'a serde_json::Map<String, Value>>> {
    let Some(settings) = settings else {
        return Some(None);
    };
    let settings = settings.as_object()?;
    settings
        .keys()
        .all(|key| keys.contains(&key.as_str()))
        .then_some(Some(settings))
}

fn bool_setting(
    settings: Option<&serde_json::Map<String, Value>>,
    key: &str,
    default: bool,
) -> Option<bool> {
    match settings.and_then(|settings| settings.get(key)) {
        None | Some(Value::Null) => Some(default),
        Some(value) => value.as_bool(),
    }
}

fn number_setting(
    settings: Option<&serde_json::Map<String, Value>>,
    key: &str,
    default: f64,
    allowed: std::ops::RangeInclusive<f64>,
) -> Option<f64> {
    match settings.and_then(|settings| settings.get(key)) {
        None | Some(Value::Null) => Some(default),
        Some(value) => value.as_f64().filter(|value| allowed.contains(value)),
    }
}

fn apply_lazer_difficulty_adjust(
    settings: Option<&Value>,
    difficulty: &mut Difficulty,
) -> Option<()> {
    let settings = checked_mod_settings(
        settings,
        &[
            "extended_limits",
            "circle_size",
            "approach_rate",
            "overall_difficulty",
            "drain_rate",
        ],
    )?;
    let extended = match settings.and_then(|settings| settings.get("extended_limits")) {
        None | Some(Value::Null) => false,
        Some(value) => value.as_bool()?,
    };
    let max = if extended { 11.0 } else { 10.0 };
    let min_ar = if extended { -10.0 } else { 0.0 };
    difficulty.cs = number_setting(settings, "circle_size", difficulty.cs, 0.0..=max)?;
    difficulty.od = number_setting(settings, "overall_difficulty", difficulty.od, 0.0..=max)?;
    difficulty.ar = number_setting(settings, "approach_rate", difficulty.ar, min_ar..=max)?;
    number_setting(settings, "drain_rate", 5.0, 0.0..=max)?;
    Some(())
}

fn fixed_difficulty<'a>(
    mods: impl IntoIterator<Item = &'a ScoreMod>,
    flags: u32,
    beatmap: &Beatmap,
) -> Option<Difficulty> {
    let mut allowed = 0;
    let mut rate = None;
    for score_mod in mods {
        if !score_mod.supported_settings() {
            return None;
        }
        if let Some((clock_rate, flag)) = score_mod.rate() {
            if rate.replace(clock_rate).is_some() {
                return None;
            }
            allowed |= flag;
            continue;
        }
        let flag = match score_mod.acronym.as_str() {
            "NF" => 1,
            "EZ" => 2,
            "HD" => 8,
            "HR" => 16,
            "FL" => 1024,
            "SO" => 4096,
            "CL" => 0,
            _ => return None,
        };
        allowed |= flag;
    }
    (flags & !allowed == 0).then_some(())?;
    Difficulty::with_mods(beatmap, rate.unwrap_or(1.0), allowed)
}

fn legacy_difficulty(flags: u32, beatmap: &Beatmap) -> Option<Difficulty> {
    if flags & !LEGACY_STAGED_MODS != 0 || flags & RATE_FAST != 0 && flags & RATE_SLOW != 0 {
        return None;
    }
    let rate = if flags & RATE_FAST != 0 {
        1.5
    } else if flags & RATE_SLOW != 0 {
        0.75
    } else {
        1.0
    };
    Difficulty::with_mods(beatmap, rate, flags)
}

#[derive(Clone, Copy)]
struct Difficulty {
    rate: f64,
    cs: f64,
    ar: f64,
    od: f64,
    mirrored: bool,
}

impl Difficulty {
    fn unmodified(beatmap: &Beatmap, rate: f64) -> Self {
        Self {
            rate,
            cs: beatmap.cs,
            ar: beatmap.ar,
            od: beatmap.od,
            mirrored: false,
        }
    }

    fn with_mods(beatmap: &Beatmap, rate: f64, flags: u32) -> Option<Self> {
        let mut difficulty = Self::unmodified(beatmap, rate);
        match (flags & 2 != 0, flags & 16 != 0) {
            (true, true) => return None,
            (true, false) => {
                difficulty.cs *= 0.5;
                difficulty.od *= 0.5;
                difficulty.ar *= 0.5;
            }
            (false, true) => {
                difficulty.cs = (difficulty.cs * 1.3).min(10.0);
                difficulty.od = (difficulty.od * 1.4).min(10.0);
                difficulty.ar = (difficulty.ar * 1.4).min(10.0);
                difficulty.mirrored = true;
            }
            (false, false) => {}
        }
        Some(difficulty)
    }

    fn stack_threshold(self, leniency: f64) -> f64 {
        let preempt = if self.ar <= 5.0 {
            1800.0 - 120.0 * self.ar
        } else {
            1950.0 - 150.0 * self.ar
        };
        preempt.floor() * leniency
    }
}

struct Target {
    index: usize,
    time_ms: i64,
    x: f64,
    y: f64,
    kind: ObjectKind,
}

fn replay_targets(beatmap: &Beatmap, difficulty: Difficulty, staged: bool) -> Option<Vec<Target>> {
    let radius = 54.4 - 4.48 * difficulty.cs;
    let stack_distance = 6.4 * radius / 64.0;
    let threshold = difficulty.stack_threshold(beatmap.stack_leniency);
    let heights = if staged && beatmap.format >= 6 {
        circle_stack_heights(beatmap, threshold)?
    } else {
        vec![0; beatmap.objects.len()]
    };
    Some(
        beatmap
            .objects
            .iter()
            .enumerate()
            .filter_map(|(index, object)| {
                if object.kind == ObjectKind::Spinner {
                    return None;
                }
                let displacement = f64::from(heights[index]) * stack_distance;
                Some(Target {
                    index,
                    time_ms: object.time_ms,
                    x: object.x - displacement,
                    y: if difficulty.mirrored {
                        384.0 - object.y
                    } else {
                        object.y
                    } - displacement,
                    kind: object.kind,
                })
            })
            .collect(),
    )
}

/// Apply the backward circle stacking pass. Slider tails require a separate path model.
fn circle_stack_heights(beatmap: &Beatmap, threshold: f64) -> Option<Vec<i32>> {
    let mut heights = vec![0; beatmap.objects.len()];
    let mut budget = MAX_TARGET_CHECKS;
    for index in (1..beatmap.objects.len()).rev() {
        if heights[index] != 0 || beatmap.objects[index].kind != ObjectKind::Circle {
            continue;
        }
        let mut anchor = index;
        for previous in (0..index).rev() {
            budget = budget.checked_sub(1)?;
            let older = &beatmap.objects[previous];
            let newer = &beatmap.objects[anchor];
            if (newer.time_ms - older.time_ms) as f64 > threshold
                || older.kind == ObjectKind::Slider
            {
                break;
            }
            if older.kind == ObjectKind::Circle
                && (newer.x - older.x).hypot(newer.y - older.y) < 3.0
            {
                heights[previous] = heights[anchor] + 1;
                anchor = previous;
            }
        }
    }
    Some(heights)
}

#[derive(Clone, Copy, Serialize)]
struct Event {
    time_ms: i64,
    offset_ms: f64,
    aim_error: f64,
}

#[derive(Clone, Copy)]
struct Match {
    event: Event,
    frame_index: usize,
    buttons: i32,
}

#[derive(Serialize)]
struct TargetEvent {
    target_index: usize,
    time_ms: i64,
    x: f64,
    y: f64,
    kind: ObjectKind,
    status: &'static str,
    result: Option<&'static str>,
    offset_ms: Option<f64>,
    aim_error: Option<f64>,
    frame_index: Option<usize>,
    buttons: Option<i32>,
}

#[derive(Serialize)]
struct Section {
    start_ms: i64,
    end_ms: i64,
    targets: usize,
    unmatched: usize,
    estimated_ur: Option<f64>,
    mean_offset_ms: Option<f64>,
}

#[derive(Serialize)]
struct Timing {
    source: &'static str,
    confidence: &'static str,
    map_time_units: &'static str,
    offset_time_units: &'static str,
    limitations: &'static [&'static str],
    clock_rate: f64,
    great_window_ms: f64,
    ok_window_ms: f64,
    meh_window_ms: f64,
    radius_playfield_units: f64,
    targets: usize,
    matched: usize,
    recorded_hits: usize,
    mean_offset_ms: f64,
    estimated_ur: f64,
    early: usize,
    late: usize,
    mean_aim_error: f64,
    reconstructed: HitCounts,
    recorded: HitCounts,
    events: Vec<Event>,
    target_events: Vec<TargetEvent>,
    sections: Option<Vec<Section>>,
}

fn match_timing(
    targets: &[Target],
    frames: &[Frame],
    recorded: HitCounts,
    difficulty: Difficulty,
    limitations: &'static [&'static str],
) -> Option<Timing> {
    let great = (80.0 - 6.0 * difficulty.od).floor() - 0.5;
    let ok = (140.0 - 8.0 * difficulty.od).floor() - 0.5;
    let meh = (200.0 - 10.0 * difficulty.od).floor() - 0.5;
    let radius = 54.4 - 4.48 * difficulty.cs;
    let rate = difficulty.rate;
    let mut matches = vec![None; targets.len()];
    let mut budget = MAX_TARGET_CHECKS;
    for (index, pair) in frames.windows(2).enumerate() {
        let [prior, frame] = pair else { unreachable!() };
        let left = pressed(prior.buttons, frame.buttons, LEFT_BUTTONS);
        let right = pressed(prior.buttons, frame.buttons, RIGHT_BUTTONS);
        let mut remaining = usize::from(left) + usize::from(right);
        if remaining == 0 {
            continue;
        }
        let start = targets
            .partition_point(|target| frame.time_ms.saturating_sub(target.time_ms) as f64 > meh);
        for (target, hit) in targets[start..].iter().zip(&mut matches[start..]) {
            budget = budget.checked_sub(1)?;
            let offset = frame.time_ms.saturating_sub(target.time_ms) as f64;
            if offset < -meh || remaining == 0 {
                break;
            }
            if hit.is_some() {
                continue;
            }
            let distance = (frame.x - target.x).hypot(frame.y - target.y);
            if distance <= radius {
                *hit = Some(Match {
                    event: Event {
                        time_ms: target.time_ms,
                        offset_ms: offset / rate,
                        aim_error: distance,
                    },
                    frame_index: index + 1,
                    buttons: frame.buttons,
                });
                remaining -= 1;
            }
        }
    }

    let mut summary = OffsetSummary::default();
    let mut counts = HitCounts::default();
    let mut events = Vec::new();
    let mut target_events = Vec::with_capacity(targets.len());
    let mut aim = 0.0;
    let mut early = 0;
    let mut late = 0;
    let staged = limitations == STAGED_LIMITS;
    for (target, hit) in targets.iter().zip(&matches) {
        let result = if let Some(hit) = hit {
            let event = hit.event;
            events.push(event);
            summary.add(event.offset_ms);
            aim += event.aim_error;
            early += usize::from(event.offset_ms < 0.0);
            late += usize::from(event.offset_ms > 0.0);
            if staged && target.kind != ObjectKind::Circle {
                None
            } else if event.offset_ms.abs() <= great / rate {
                counts.great += 1;
                Some("great")
            } else if event.offset_ms.abs() <= ok / rate {
                counts.ok += 1;
                Some("ok")
            } else {
                counts.meh += 1;
                Some("meh")
            }
        } else if staged {
            None
        } else {
            counts.miss += 1;
            None
        };
        target_events.push(TargetEvent {
            target_index: target.index,
            time_ms: target.time_ms,
            x: target.x,
            y: target.y,
            kind: target.kind,
            status: if hit.is_some() {
                if staged && target.kind != ObjectKind::Circle {
                    "press_candidate"
                } else {
                    "estimated_result"
                }
            } else {
                "unmatched"
            },
            result,
            offset_ms: hit.map(|hit| hit.event.offset_ms),
            aim_error: hit.map(|hit| hit.event.aim_error),
            frame_index: hit.map(|hit| hit.frame_index),
            buttons: hit.map(|hit| hit.buttons),
        });
    }
    if summary.count < 2 {
        return None;
    }
    Some(Timing {
        source: "exact_beatmap_and_recorded_replay_presses",
        confidence: "reconstruction_estimate",
        map_time_units: "map_ms",
        offset_time_units: "playback_ms",
        limitations,
        clock_rate: rate,
        great_window_ms: great / rate,
        ok_window_ms: ok / rate,
        meh_window_ms: meh / rate,
        radius_playfield_units: radius,
        targets: targets.len(),
        matched: summary.count,
        recorded_hits: recorded.hits()?,
        mean_offset_ms: summary.mean,
        estimated_ur: summary.ur(),
        early,
        late,
        mean_aim_error: aim / summary.count as f64,
        reconstructed: counts,
        recorded,
        events,
        target_events,
        sections: timing_sections(targets, &matches),
    })
}

#[derive(Default)]
struct OffsetSummary {
    count: usize,
    mean: f64,
    squared: f64,
}

impl OffsetSummary {
    fn add(&mut self, offset: f64) {
        self.count += 1;
        let delta = offset - self.mean;
        self.mean += delta / self.count as f64;
        self.squared += delta * (offset - self.mean);
    }

    fn ur(&self) -> f64 {
        10.0 * (self.squared / self.count as f64).sqrt()
    }
}

fn timing_sections(targets: &[Target], matches: &[Option<Match>]) -> Option<Vec<Section>> {
    let mut sections = Vec::new();
    for size in [16, 32] {
        for (objects, hits) in targets
            .windows(size)
            .zip(matches.windows(size))
            .step_by(size / 2)
        {
            let mut offsets = OffsetSummary::default();
            for hit in hits.iter().flatten() {
                offsets.add(hit.event.offset_ms);
            }
            let enough = offsets.count >= 8;
            sections.push(Section {
                start_ms: objects[0].time_ms,
                end_ms: objects[size - 1].time_ms,
                targets: size,
                unmatched: size - offsets.count,
                estimated_ur: enough.then(|| offsets.ur()),
                mean_offset_ms: enough.then_some(offsets.mean),
            });
        }
    }
    (!sections.is_empty()).then_some(sections)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beatmap::HitObject;

    fn map() -> Beatmap {
        Beatmap {
            title: "Synthetic".to_owned(),
            difficulty: "Fixture".to_owned(),
            cs: 4.0,
            od: 5.0,
            ar: 8.0,
            mode: 0,
            format: 14,
            stack_leniency: 0.7,
            objects: [
                (1000, 100.0, ObjectKind::Circle),
                (2000, 120.0, ObjectKind::Slider),
                (3000, 50.0, ObjectKind::Spinner),
            ]
            .into_iter()
            .map(|(time_ms, x, kind)| HitObject {
                time_ms,
                x,
                y: 100.0,
                kind,
            })
            .collect(),
            timing_points: Vec::new(),
        }
    }

    fn frame(time_ms: i64, x: f64, y: f64, buttons: i32) -> Frame {
        Frame {
            time_ms,
            x,
            y,
            buttons,
        }
    }

    #[test]
    fn go_estimate_keeps_playback_offsets_and_map_positions() {
        let map = map();
        let difficulty = Difficulty::unmodified(&map, 1.5);
        let targets = replay_targets(&map, difficulty, false).unwrap();
        let frames = [
            frame(800, 0.0, 0.0, 0),
            frame(985, 100.0, 100.0, 1),
            frame(1500, 0.0, 0.0, 0),
            frame(2060, 120.0, 100.0, 2),
        ];
        let result = match_timing(
            &targets,
            &frames,
            HitCounts {
                great: 1,
                ok: 1,
                ..HitCounts::default()
            },
            difficulty,
            BASELINE_LIMITS,
        )
        .unwrap();
        assert_eq!(result.estimated_ur, 250.0);
        assert_eq!(result.mean_offset_ms, 15.0);
        assert_eq!(result.events[0].time_ms, 1000);
        assert_eq!(result.events[0].offset_ms, -10.0);
        assert_eq!(result.events[1].offset_ms, 40.0);
        assert_eq!(result.reconstructed.great, 1);
        assert_eq!(result.reconstructed.ok, 1);
        assert_eq!(result.recorded_hits, 2);
    }

    #[test]
    fn staged_applies_hard_rock_and_circle_stacking_but_leaves_slider_uncertain() {
        let mut map = map();
        map.objects.insert(
            1,
            HitObject {
                time_ms: 1100,
                x: 100.0,
                y: 100.0,
                kind: ObjectKind::Circle,
            },
        );
        let difficulty = legacy_difficulty(16 | 64, &map).unwrap();
        let targets = replay_targets(&map, difficulty, true).unwrap();
        assert_eq!(difficulty.od, 7.0);
        assert_eq!(difficulty.rate, 1.5);
        assert!(targets[0].x < 100.0 && targets[0].y < 284.0);
        assert_eq!(targets[1].y, 284.0);
        let frames = [
            frame(800, 0.0, 0.0, 0),
            frame(1000, targets[0].x, targets[0].y, 1),
            frame(1030, 0.0, 0.0, 0),
            frame(1100, targets[1].x, targets[1].y, 2),
            frame(1500, 0.0, 0.0, 0),
            frame(2000, targets[2].x, targets[2].y, 1),
        ];
        let result = match_timing(
            &targets,
            &frames,
            HitCounts::default(),
            difficulty,
            STAGED_LIMITS,
        )
        .unwrap();
        assert_eq!(result.target_events[0].result, Some("great"));
        assert_eq!(result.target_events[2].offset_ms, Some(0.0));
        assert_eq!(result.target_events[2].result, None);
        assert_eq!(result.reconstructed.great, 2);
    }

    // Positive boundary cases reproduced from TestSceneLegacyReplayPlayback on osu!lazer.
    // https://github.com/ppy/osu/blob/master/osu.Game.Rulesets.Osu.Tests/TestSceneLegacyReplayPlayback.cs
    #[test]
    fn staged_uses_legacy_integer_boundary_windows() {
        let mut map = map();
        map.objects = (1..=6)
            .map(|i| HitObject {
                time_ms: i * 1000,
                x: 100.0,
                y: 100.0,
                kind: ObjectKind::Circle,
            })
            .collect();
        let difficulty = legacy_difficulty(0, &map).unwrap();
        let targets = replay_targets(&map, difficulty, true).unwrap();
        let frames: Vec<_> = [49, 50, 99, 100, 149, 150]
            .into_iter()
            .zip(&targets)
            .flat_map(|(offset, target)| {
                [
                    frame(target.time_ms - 200, 0.0, 0.0, 0),
                    frame(target.time_ms + offset, 100.0, 100.0, 1),
                ]
            })
            .collect();
        let result = match_timing(
            &targets,
            &frames,
            HitCounts::default(),
            difficulty,
            STAGED_LIMITS,
        )
        .unwrap();
        let results: Vec<_> = result
            .target_events
            .iter()
            .map(|event| event.result)
            .collect();
        assert_eq!(
            results,
            [
                Some("great"),
                Some("ok"),
                Some("ok"),
                Some("meh"),
                Some("meh"),
                None
            ]
        );
    }

    #[test]
    fn stage_rejects_unknown_gameplay_settings_and_variable_rates() {
        let map = map();
        for mods in [
            json!([{"acronym": "WU"}]),
            json!([{"acronym": "DT", "settings": {"end_speed": 1.8}}]),
            json!([{"acronym": "DT"}, {"acronym": "HT"}]),
            json!([{"acronym": "HR", "settings": {"flip_x": true}}]),
            json!([{"acronym": "DT", "settings": {"speed_change": 0.0}}]),
        ] {
            let score: RecordedScoreInfo = serde_json::from_value(json!({"mods": mods})).unwrap();
            assert!(score.baseline_rate(0).is_none());
            assert!(score.staged_difficulty(0, &map).is_none());
        }
        let score: RecordedScoreInfo = serde_json::from_value(json!({"mods": [
            {"acronym": "DT", "settings": {"speed_change": 1.2, "adjust_pitch": true}}
        ]}))
        .unwrap();
        assert_eq!(score.baseline_rate(64), Some(1.2));
        assert_eq!(score.staged_difficulty(64, &map).unwrap().rate, 1.2);
    }
}
