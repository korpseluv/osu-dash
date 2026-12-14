use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, Duration, OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::performance::StandardCounts;
use crate::replay::{FIRST_LAZER_VERSION, Metadata};

const SESSION_GAP_MINUTES: i64 = 30;
const MAX_SAVED_CHOKES: usize = 12;
const CHOKE_ALIGNMENT_MS: i64 = 3000;
pub const REPLAY_TREND_MODEL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendChoke {
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayTrendMetrics {
    pub beatmap_md5: String,
    pub beatmap_title: Option<String>,
    pub beatmap_difficulty: Option<String>,
    pub original_estimated_ur: Option<f64>,
    pub staged_estimated_ur: Option<f64>,
    pub native_pp: Option<f64>,
    pub official_pp: Option<f64>,
    pub chokes: Option<Vec<TrendChoke>>,
}

impl ReplayTrendMetrics {
    pub fn from_report(report: &Value) -> Option<Self> {
        let beatmap_md5 = report.pointer("/metadata/BeatmapMD5")?.as_str()?;
        if beatmap_md5.len() != 32 || !beatmap_md5.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let read_metric = |pointer: &str| {
            report
                .pointer(pointer)
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite() && *value >= 0.0)
        };
        let analytics_ur = read_metric("/analytics/whole/estimated_ur");
        let label = |field: &str| {
            report
                .get("beatmap")?
                .get(field)?
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .map(|value| value.chars().take(200).collect::<String>())
        };
        let mut original_estimated_ur = None;
        let mut staged_estimated_ur = None;
        match report
            .pointer("/analytics/timing_source")
            .and_then(Value::as_str)
        {
            Some("timing") => original_estimated_ur = analytics_ur,
            Some("staged_timing") => staged_estimated_ur = analytics_ur,
            _ => {}
        }
        let native_pp = read_metric("/performance/calculated_pp");
        let official_pp = read_metric("/performance/official_pp")
            .or_else(|| read_metric("/official_score/pp"))
            .or_else(|| read_metric("/metadata/ScoreInfo/pp"));
        let chokes = if report
            .pointer("/analytics/choke_context_windows")
            .and_then(Value::as_u64)
            .unwrap_or_default()
            > 0
        {
            report
                .pointer("/analytics/choke_regions")
                .and_then(Value::as_array)
                .map(|regions| {
                    regions
                        .iter()
                        .take(MAX_SAVED_CHOKES)
                        .filter_map(|region| {
                            let start_ms = region.pointer("/peak_window/start_ms")?.as_i64()?;
                            let end_ms = region.pointer("/peak_window/end_ms")?.as_i64()?;
                            (start_ms <= end_ms).then_some(TrendChoke { start_ms, end_ms })
                        })
                        .collect()
                })
        } else {
            None
        };
        (original_estimated_ur.is_some()
            || staged_estimated_ur.is_some()
            || native_pp.is_some()
            || official_pp.is_some()
            || chokes.is_some())
        .then(|| Self {
            beatmap_md5: beatmap_md5.to_ascii_lowercase(),
            beatmap_title: label("title"),
            beatmap_difficulty: label("difficulty"),
            original_estimated_ur,
            staged_estimated_ur,
            native_pp,
            official_pp,
            chokes,
        })
    }

    fn for_replay<'a>(metrics: &'a BTreeMap<String, Self>, replay: &Metadata) -> Option<&'a Self> {
        metrics.get(&replay.digest).filter(|metrics| {
            metrics
                .beatmap_md5
                .eq_ignore_ascii_case(&replay.beatmap_md5)
        })
    }
}

#[derive(Default, Serialize)]
struct Average {
    samples: usize,
    mean: Option<f64>,
}

impl Average {
    fn add(&mut self, value: Option<f64>) {
        if let Some(value) = value.filter(|value| value.is_finite()) {
            self.samples += 1;
            self.mean = Some(
                self.mean
                    .map_or(value, |mean| mean + (value - mean) / self.samples as f64),
            );
        }
    }
}

#[derive(Default, Serialize)]
struct TrendAverages {
    accuracy_pct: Average,
    estimated_ur: Average,
    staged_estimated_ur: Average,
    native_pp: Average,
    official_pp: Average,
}

impl TrendAverages {
    fn add(&mut self, replay: &Metadata, metrics: Option<&ReplayTrendMetrics>) {
        self.accuracy_pct.add(score_accuracy(replay));
        if let Some(metrics) = metrics {
            self.estimated_ur.add(metrics.original_estimated_ur);
            self.staged_estimated_ur.add(metrics.staged_estimated_ur);
            self.native_pp.add(metrics.native_pp);
            self.official_pp.add(metrics.official_pp);
        }
    }
}

#[derive(Serialize)]
struct Attempt<'a> {
    replay_digest: &'a str,
    score_id: i64,
    played_at: &'a str,
    score: u32,
    max_combo: u16,
    accuracy_pct: Option<f64>,
    estimated_ur: Option<f64>,
    staged_estimated_ur: Option<f64>,
    native_pp: Option<f64>,
    official_pp: Option<f64>,
}

impl<'a> Attempt<'a> {
    fn new(metadata: &'a Metadata, metrics: Option<&ReplayTrendMetrics>) -> Self {
        Self {
            replay_digest: &metadata.digest,
            score_id: metadata.score_id,
            played_at: &metadata.played_at,
            score: metadata.score,
            max_combo: metadata.max_combo,
            accuracy_pct: score_accuracy(metadata),
            estimated_ur: metrics.and_then(|metrics| metrics.original_estimated_ur),
            staged_estimated_ur: metrics.and_then(|metrics| metrics.staged_estimated_ur),
            native_pp: metrics.and_then(|metrics| metrics.native_pp),
            official_pp: metrics.and_then(|metrics| metrics.official_pp),
        }
    }
}

pub(crate) fn score_accuracy(metadata: &Metadata) -> Option<f64> {
    if metadata.ruleset != 0 {
        return None;
    }
    if metadata.version < FIRST_LAZER_VERSION {
        let counts = StandardCounts::from_header(metadata);
        let denominator = 300.0 * counts.objects() as f64;
        return (denominator > 0.0).then(|| 100.0 * counts.accuracy_points() / denominator);
    }
    let score = metadata.score_info.as_ref()?;
    if let Some(accuracy) = score["accuracy"]
        .as_f64()
        .filter(|a| (0.0..=1.0).contains(a))
    {
        return Some(accuracy * 100.0);
    }
    let mods = score["mods"].as_array()?;
    if mods.iter().any(|modification| {
        !matches!(
            modification["acronym"].as_str(),
            Some(
                "NF" | "EZ"
                    | "HD"
                    | "HR"
                    | "SD"
                    | "PF"
                    | "FL"
                    | "DT"
                    | "NC"
                    | "HT"
                    | "DC"
                    | "SO"
                    | "CL"
                    | "DA"
            )
        )
    }) {
        return None;
    }
    if score["rank"]
        .as_str()
        .is_none_or(|rank| rank.is_empty() || rank.eq_ignore_ascii_case("F"))
    {
        return None;
    }
    let counts = serde_json::from_value::<StandardCounts>(score["statistics"].clone()).ok()?;
    let maximum =
        serde_json::from_value::<StandardCounts>(score["maximum_statistics"].clone()).ok()?;
    let classic = mods
        .iter()
        .find(|modification| modification["acronym"] == "CL")
        .is_some_and(|modification| {
            modification
                .pointer("/settings/no_slider_head_accuracy")
                .and_then(Value::as_bool)
                .unwrap_or(true)
        });
    if counts.objects() != u64::from(maximum.great)
        || counts.large_tick_hit > maximum.large_tick_hit
        || counts.small_tick_hit > maximum.small_tick_hit
        || counts.slider_tail_hit > maximum.slider_tail_hit
        || (classic && maximum.slider_tail_hit > 0)
        || (!classic && maximum.small_tick_hit > 0)
    {
        return None;
    }
    let denominator = maximum.accuracy_points() + maximum.slider_points(classic);
    (denominator > 0.0)
        .then(|| 100.0 * (counts.accuracy_points() + counts.slider_points(classic)) / denominator)
}

fn comparison_mods(metadata: &Metadata) -> Option<String> {
    if metadata.version < FIRST_LAZER_VERSION {
        return Some(metadata.mods.to_string());
    }
    let mut mods = metadata
        .score_info
        .as_ref()?
        .get("mods")?
        .as_array()?
        .clone();
    if mods
        .iter()
        .any(|value| value["acronym"].as_str().is_none_or(str::is_empty))
    {
        return None;
    }
    mods.sort_by(|first, second| first["acronym"].as_str().cmp(&second["acronym"].as_str()));
    serde_json::to_string(&mods).ok()
}

#[derive(Serialize)]
struct Session<'a> {
    player: &'a str,
    ruleset: u8,
    start_at: &'a str,
    end_at: &'a str,
    attempts: usize,
    duration_minutes: f64,
    metrics: TrendAverages,
}

type PlayerObservations<'a> = BTreeMap<(&'a str, u8), Vec<(OffsetDateTime, &'a Metadata)>>;

fn sessions<'a>(
    groups: &PlayerObservations<'a>,
    metrics: &BTreeMap<String, ReplayTrendMetrics>,
) -> Vec<Session<'a>> {
    let mut sessions = Vec::new();
    for (&(player, ruleset), attempts) in groups {
        let mut start = 0;
        for end in 1..=attempts.len() {
            if end < attempts.len()
                && attempts[end].0 - attempts[end - 1].0
                    <= time::Duration::minutes(SESSION_GAP_MINUTES)
            {
                continue;
            }
            let mut averages = TrendAverages::default();
            for (_, replay) in &attempts[start..end] {
                averages.add(replay, ReplayTrendMetrics::for_replay(metrics, replay));
            }
            sessions.push((
                attempts[end - 1].0,
                Session {
                    player,
                    ruleset,
                    start_at: &attempts[start].1.played_at,
                    end_at: &attempts[end - 1].1.played_at,
                    attempts: end - start,
                    duration_minutes: (attempts[end - 1].0 - attempts[start].0).as_seconds_f64()
                        / 60.0,
                    metrics: averages,
                },
            ));
            start = end;
        }
    }
    sessions.sort_by_key(|(end, _)| std::cmp::Reverse(*end));
    sessions.into_iter().map(|(_, session)| session).collect()
}

#[derive(Default)]
struct PeriodAggregate {
    attempts: usize,
    metrics: TrendAverages,
}

fn period_start_dates(date: Date) -> [Date; 3] {
    let days_from_monday = i64::from(date.weekday().number_days_from_monday());
    [
        date,
        date.checked_sub(Duration::days(days_from_monday))
            .unwrap_or(date),
        Date::from_calendar_date(date.year(), date.month(), 1).expect("day 1 exists"),
    ]
}

fn client(lazer: bool) -> &'static str {
    if lazer { "lazer" } else { "stable" }
}

fn period_trends(
    groups: &PlayerObservations<'_>,
    metrics: &BTreeMap<String, ReplayTrendMetrics>,
) -> Value {
    let mut periods = std::array::from_fn::<_, 3, _>(|_| BTreeMap::<_, PeriodAggregate>::new());
    for (&(player, ruleset), attempts) in groups {
        for (time, replay) in attempts {
            let dates = period_start_dates(time.to_offset(UtcOffset::UTC).date());
            let measurement = ReplayTrendMetrics::for_replay(metrics, replay);
            for (bucket, date) in periods.iter_mut().zip(dates) {
                let lazer = replay.version >= FIRST_LAZER_VERSION;
                let period = bucket.entry((date, player, ruleset, lazer)).or_default();
                period.attempts += 1;
                period.metrics.add(replay, measurement);
            }
        }
    }

    let [daily, weekly, monthly] = periods.map(|period| {
        period
            .into_iter()
            .rev()
            .map(|((date, player, ruleset, lazer), summary)| {
                json!({
                    "period_start": date.to_string(),
                    "player": player,
                    "ruleset": ruleset,
                    "client": client(lazer),
                    "attempts": summary.attempts,
                    "metrics": summary.metrics,
                })
            })
            .collect::<Vec<_>>()
    });
    json!({ "daily": daily, "weekly": weekly, "monthly": monthly })
}

fn personal_records(attempts: &[(OffsetDateTime, Attempt<'_>)]) -> Value {
    let extreme = |field: fn(&Attempt<'_>) -> Option<f64>, maximum: bool| {
        attempts.iter().filter_map(|(_, attempt)| field(attempt).map(|value| (value, attempt)))
            .max_by(|a, b| {
                let ordering = a.0.total_cmp(&b.0);
                if maximum { ordering } else { ordering.reverse() }
            })
            .map(|(value, attempt)| json!({ "value": value, "replay_digest": attempt.replay_digest, "played_at": attempt.played_at }))
    };
    json!({
        "score": extreme(|attempt| Some(f64::from(attempt.score)), true),
        "combo": extreme(|attempt| Some(f64::from(attempt.max_combo)), true),
        "accuracy_pct": extreme(|attempt| attempt.accuracy_pct, true),
        "estimated_ur": extreme(|attempt| attempt.estimated_ur, false),
        "staged_estimated_ur": extreme(|attempt| attempt.staged_estimated_ur, false),
        "native_pp": extreme(|attempt| attempt.native_pp, true),
        "official_pp": extreme(|attempt| attempt.official_pp, true),
    })
}

#[derive(Serialize)]
struct Recurrence {
    start_ms: i64,
    end_ms: i64,
    replays_affected: usize,
    analyzed_replays: usize,
}

fn recurring_chokes(
    attempts: &[(OffsetDateTime, Attempt<'_>)],
    beatmap_md5: &str,
    metrics: &BTreeMap<String, ReplayTrendMetrics>,
) -> Vec<Recurrence> {
    let scored = attempts
        .iter()
        .filter_map(|(_, attempt)| {
            let measurement = metrics.get(attempt.replay_digest)?;
            if measurement.beatmap_md5.eq_ignore_ascii_case(beatmap_md5) {
                measurement
                    .chokes
                    .as_ref()
                    .map(|chokes| (attempt.replay_digest, chokes))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    if scored.len() < 2 {
        return Vec::new();
    }
    let mut peaks = scored
        .iter()
        .flat_map(|(digest, chokes)| {
            chokes
                .iter()
                .map(move |choke| (choke.start_ms.midpoint(choke.end_ms), digest, choke))
        })
        .collect::<Vec<_>>();
    peaks.sort_by_key(|peak| peak.0);
    let mut recurrence = Vec::new();
    let mut remaining = peaks.as_slice();
    while let Some((first_center, _, _)) = remaining.first() {
        let end = remaining.partition_point(|(center, _, _)| {
            center.abs_diff(*first_center) <= CHOKE_ALIGNMENT_MS as u64
        });
        let (group, tail) = remaining.split_at(end);
        let mut replays = std::collections::BTreeSet::new();
        let mut start_ms = i64::MAX;
        let mut end_ms = i64::MIN;
        for (_, digest, choke) in group {
            replays.insert(*digest);
            start_ms = start_ms.min(choke.start_ms);
            end_ms = end_ms.max(choke.end_ms);
        }
        if replays.len() >= 2 {
            recurrence.push(Recurrence {
                start_ms,
                end_ms,
                replays_affected: replays.len(),
                analyzed_replays: scored.len(),
            });
        }
        remaining = tail;
    }
    recurrence.sort_by_key(|region| (std::cmp::Reverse(region.replays_affected), region.start_ms));
    recurrence.truncate(MAX_SAVED_CHOKES);
    recurrence
}

/// Compare indexed local replay metadata. All grouped attempts stay within the supplied sample.
pub fn longitudinal(replays: &[Metadata]) -> Value {
    longitudinal_with_metrics(replays, &BTreeMap::new())
}

/// Include cached, version-matched analysis measurements where the replay identity agrees.
pub fn longitudinal_with_metrics(
    replays: &[Metadata],
    metrics: &BTreeMap<String, ReplayTrendMetrics>,
) -> Value {
    let mut observations = replays
        .iter()
        .filter(|metadata| !metadata.player.trim().is_empty())
        .filter_map(|metadata| {
            OffsetDateTime::parse(&metadata.played_at, &Rfc3339)
                .ok()
                .map(|time| (time, metadata))
        })
        .collect::<Vec<_>>();
    observations.sort_by(|(time_a, a), (time_b, b)| {
        time_a.cmp(time_b).then_with(|| a.digest.cmp(&b.digest))
    });

    let mut groups = BTreeMap::<_, Vec<_>>::new();
    let mut player_attempts = BTreeMap::<_, Vec<_>>::new();
    for (time, metadata) in observations {
        player_attempts
            .entry((metadata.player.as_str(), metadata.ruleset))
            .or_default()
            .push((time, metadata));
        if metadata.beatmap_md5.is_empty() {
            continue;
        }
        if let Some(mods) = comparison_mods(metadata) {
            let lazer = metadata.version >= FIRST_LAZER_VERSION;
            groups
                .entry((
                    metadata.player.as_str(),
                    metadata.ruleset,
                    metadata.beatmap_md5.to_ascii_lowercase(),
                    lazer,
                    mods,
                ))
                .or_default()
                .push((time, metadata));
        }
    }

    let mut comparisons = groups.into_iter().filter_map(|((player, ruleset, beatmap_md5, lazer, mods), plays)| {
        if plays.len() < 2 {
            return None;
        }
        let analysis = plays.iter().rev().filter_map(|(_, replay)| ReplayTrendMetrics::for_replay(metrics, replay)).collect::<Vec<_>>();
        let attempts = plays.iter().map(|(time, replay)| {
            (*time, Attempt::new(replay, ReplayTrendMetrics::for_replay(metrics, replay)))
        }).collect::<Vec<_>>();
        let (_, first) = attempts.first()?;
        let (last_time, last) = attempts.last()?;
        Some((*last_time, json!({
            "player": player,
            "ruleset": ruleset,
            "beatmap_md5": beatmap_md5,
            "beatmap_title": analysis.iter().find_map(|metrics| metrics.beatmap_title.as_ref()),
            "beatmap_difficulty": analysis.iter().find_map(|metrics| metrics.beatmap_difficulty.as_ref()),
            "client": client(lazer),
            "mods": serde_json::from_str::<Value>(&mods).ok()?,
            "score_delta": i64::from(last.score) - i64::from(first.score),
            "max_combo_delta": i64::from(last.max_combo) - i64::from(first.max_combo),
            "accuracy_delta_pp": last.accuracy_pct.zip(first.accuracy_pct).map(|(last, first)| last - first),
            "attempts": attempts.iter().map(|(_, attempt)| attempt).collect::<Vec<_>>(),
            "recurring_chokes": recurring_chokes(&attempts, &beatmap_md5, metrics),
            "trends": period_trends(&BTreeMap::from([((player, ruleset), plays)]), metrics),
            "records": personal_records(&attempts),
        })))
    }).collect::<Vec<_>>();
    comparisons.sort_by_key(|(time, _)| std::cmp::Reverse(*time));

    json!({
        "sample_size": replays.len(),
        "session_gap_minutes": SESSION_GAP_MINUTES,
        "coverage": {
            "sample_attempts": replays.len(),
            "analyzed_attempts": replays.iter().filter(|replay| ReplayTrendMetrics::for_replay(metrics, replay).is_some()).count(),
            "choke_analyzed_attempts": replays.iter().filter(|replay| ReplayTrendMetrics::for_replay(metrics, replay).is_some_and(|metrics| metrics.chokes.is_some())).count(),
        },
        "provenance": {
            "source": "Indexed local replay headers and native score info within the requested sample.",
            "sessions": "Estimated from consecutive observed score timestamps within 30 minutes for the same player and ruleset. Durations span first to last observed score, and the sample may omit attempts.",
            "comparisons": "Same player, ruleset, client scoring format, exact beatmap checksum and recorded mod configuration. Deltas compare the first and last observed attempts in each group.",
            "accuracy": "Uses recorded lazer accuracy when present, otherwise derives it from supported native lazer judgements or stable standard header counts. Null indicates unavailable.",
            "trends": "UTC calendar periods; weeks start Monday. Each mean uses its own available attempts. Estimated UR is separated by reconstruction and local PP by its model; official PP uses an exact score linkage or the recorded score field.",
            "recurring_chokes": "Peak-center times within three seconds on the same recorded map and mods. Coverage counts attempts with enough similar windows for the choke estimator."
        },
        "sessions": sessions(&player_attempts, metrics),
        "trends": period_trends(&player_attempts, metrics),
        "comparisons": comparisons.into_iter().map(|(_, comparison)| comparison).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(played_at: &str, digest: &str, player: &str, mods: u32) -> Metadata {
        Metadata {
            digest: digest.to_owned(),
            name: String::new(),
            beatmap_md5: "0".repeat(32),
            player: player.to_owned(),
            replay_md5: String::new(),
            played_at: played_at.to_owned(),
            score_id: 0,
            score_info: None,
            ruleset: 0,
            version: 20250101,
            count300: 5,
            count100: 2,
            count50: 0,
            count_geki: 0,
            count_katu: 0,
            count_miss: 1,
            score: 1000,
            max_combo: 7,
            full_combo: false,
            mods,
        }
    }

    #[test]
    fn progress_groups_distinct_attempts_by_client_and_exact_mods() {
        let first = metadata("2026-01-05T12:00:00Z", "1", "player", 0);
        let mut second = metadata("2026-01-05T13:15:00+01:00", "2", "player", 0);
        second.score += 1000;
        second.count300 += 1;
        second.count_miss -= 1;
        let different_mod = metadata("2026-01-05T12:50:00Z", "other_mod", "player", 64);
        let different_player = metadata("2026-01-05T12:15:00Z", "another", "player two", 0);
        let mut lazer = second.clone();
        lazer.digest = "lazer".to_owned();
        lazer.version = FIRST_LAZER_VERSION + 1;
        lazer.score_info = Some(json!({
            "rank": "S",
            "mods": [],
            "statistics": { "great": 8, "slider_tail_hit": 2 },
            "maximum_statistics": { "great": 8, "slider_tail_hit": 3 },
        }));
        let summary = longitudinal(&[lazer, second, first, different_mod, different_player]);
        let comparison = &summary["comparisons"][0];
        assert_eq!(summary["comparisons"].as_array().unwrap().len(), 1);
        assert_eq!(comparison["attempts"][0]["replay_digest"], "1");
        assert_eq!(comparison["attempts"][1]["replay_digest"], "2");
        assert_eq!(comparison["score_delta"], 1000);
        assert_eq!(comparison["accuracy_delta_pp"], 12.5);
        let sessions = summary["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 3);
        assert_eq!(
            sessions
                .iter()
                .map(|session| session["attempts"].as_u64().unwrap())
                .sum::<u64>(),
            5
        );
    }

    #[test]
    fn trends_keep_model_and_official_coverage_independent() {
        let first = metadata("2026-01-31T23:55:00Z", "one", "player", 0);
        let second = metadata("2026-02-01T04:05:00+04:00", "two", "player", 0);
        let third = metadata("2026-02-01T00:10:00Z", "three", "player", 0);
        let fourth = metadata("2026-02-01T00:15:00Z", "four", "player", 0);
        let measurement = |start, pp, official_pp| {
            ReplayTrendMetrics::from_report(&json!({
            "metadata": { "BeatmapMD5": first.beatmap_md5 },
            "beatmap": { "title": "Synthetic", "difficulty": "Test" },
            "performance": { "calculated_pp": pp, "official_pp": official_pp },
            "analytics": {
                "whole": { "estimated_ur": 100.0 },
                "timing_source": "timing",
                "choke_context_windows": 4,
                "choke_regions": [{ "peak_window": { "start_ms": start, "end_ms": start + 500 } }],
            },
        })).unwrap()
        };
        let official_only = ReplayTrendMetrics::from_report(&json!({
            "metadata": { "BeatmapMD5": first.beatmap_md5 },
            "official_score": { "pp": 80.0 },
        }))
        .unwrap();
        let mut wrong_map = measurement(1000, 1000.0, Some(99.0));
        wrong_map.beatmap_md5 = "1".repeat(32);
        let metrics = BTreeMap::from([
            (first.digest.clone(), measurement(10_000, 30.0, None)),
            (second.digest.clone(), measurement(11_000, 50.0, Some(60.0))),
            (third.digest.clone(), official_only),
            (fourth.digest.clone(), wrong_map),
        ]);
        let progress = longitudinal_with_metrics(&[first, second, third, fourth], &metrics);
        assert_eq!(progress["coverage"]["analyzed_attempts"], 3);
        assert_eq!(progress["coverage"]["choke_analyzed_attempts"], 2);
        assert_eq!(
            progress["sessions"][0]["metrics"]["native_pp"],
            json!({ "samples": 2, "mean": 40.0 })
        );
        assert_eq!(
            progress["sessions"][0]["metrics"]["official_pp"],
            json!({ "samples": 2, "mean": 70.0 })
        );
        assert_eq!(
            progress["sessions"][0]["metrics"]["staged_estimated_ur"],
            json!({ "samples": 0, "mean": null })
        );
        let group = &progress["comparisons"][0];
        assert_eq!(group["beatmap_title"], "Synthetic");
        assert_eq!(group["trends"]["monthly"][0]["period_start"], "2026-02-01");
        assert_eq!(group["trends"]["weekly"][0]["period_start"], "2026-01-26");
        assert_eq!(group["trends"]["daily"][0]["attempts"], 3);
        assert_eq!(group["records"]["native_pp"]["replay_digest"], "two");
        assert_eq!(
            group["recurring_chokes"][0],
            json!({
                "start_ms": 10000, "end_ms": 11500, "replays_affected": 2, "analyzed_replays": 2,
            })
        );
    }
}
