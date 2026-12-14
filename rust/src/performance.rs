use std::{
    collections::VecDeque,
    sync::{Mutex, OnceLock},
};

use anyhow::{Context, Result, ensure};
use rosu_pp::{
    Beatmap, Difficulty, GameMods, Performance,
    any::DifficultyAttributes,
    model::mods::rosu_mods::{
        GameMod, GameMode, GameMods as NativeMods,
        generated_mods::{ClassicOsu, DifficultyAdjustOsu},
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::beatmap::{ExactBeatmap, map_checksum};
use crate::replay::{FIRST_LAZER_VERSION, Metadata};

const ENGINE: &str = "rosu-pp 4.0.1";
const DIFFICULTY_CACHE_SIZE: usize = 8;
const NF: u32 = 1;
const EZ: u32 = 1 << 1;
const HD: u32 = 1 << 3;
const HR: u32 = 1 << 4;
const SD: u32 = 1 << 5;
const DT: u32 = 1 << 6;
const HT: u32 = 1 << 8;
const NC: u32 = 1 << 9;
const FL: u32 = 1 << 10;
const SO: u32 = 1 << 12;
const PF: u32 = 1 << 14;
const LEGACY_MODS: u32 = NF | EZ | HD | HR | SD | DT | HT | NC | FL | SO | PF;

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub(crate) struct StandardCounts {
    pub great: u32,
    pub ok: u32,
    pub meh: u32,
    pub miss: u32,
    pub large_tick_hit: u32,
    pub small_tick_hit: u32,
    pub slider_tail_hit: u32,
}

impl StandardCounts {
    pub fn from_header(metadata: &Metadata) -> Self {
        Self {
            great: metadata.count300.into(),
            ok: metadata.count100.into(),
            meh: metadata.count50.into(),
            miss: metadata.count_miss.into(),
            ..Self::default()
        }
    }

    pub fn objects(self) -> u64 {
        u64::from(self.great) + u64::from(self.ok) + u64::from(self.meh) + u64::from(self.miss)
    }

    pub fn accuracy_points(self) -> f64 {
        300.0 * f64::from(self.great) + 100.0 * f64::from(self.ok) + 50.0 * f64::from(self.meh)
    }

    pub fn slider_points(self, classic: bool) -> f64 {
        let terminal = if classic {
            10.0 * f64::from(self.small_tick_hit)
        } else {
            150.0 * f64::from(self.slider_tail_hit)
        };
        30.0 * f64::from(self.large_tick_hit) + terminal
    }

    fn set<'a>(self, performance: Performance<'a>) -> Performance<'a> {
        performance
            .n300(self.great)
            .n100(self.ok)
            .n50(self.meh)
            .misses(self.miss)
            .large_tick_hits(self.large_tick_hit)
            .small_tick_hits(self.small_tick_hit)
            .slider_end_hits(self.slider_tail_hit)
    }
}

#[derive(Deserialize)]
struct LazerScore {
    rank: String,
    statistics: StandardCounts,
    maximum_statistics: Option<StandardCounts>,
    mods: Vec<LazerMod>,
}

#[derive(Deserialize)]
struct LazerMod {
    acronym: String,
    settings: Option<serde_json::Map<String, Value>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ClassicSettings {
    no_slider_head_accuracy: Option<bool>,
    classic_note_lock: Option<bool>,
    always_play_tail_sample: Option<bool>,
    fade_hit_circle_early: Option<bool>,
    classic_health: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DifficultySettings {
    circle_size: Option<f64>,
    approach_rate: Option<f64>,
    drain_rate: Option<f64>,
    overall_difficulty: Option<f64>,
    extended_limits: Option<bool>,
}

fn settings<T: DeserializeOwned + Default>(
    value: Option<serde_json::Map<String, Value>>,
) -> Result<T> {
    value.map(Value::Object).map_or_else(
        || Ok(T::default()),
        |value| serde_json::from_value(value).context("Unsupported lazer PP mod settings."),
    )
}

struct Model {
    lazer: bool,
    mods: GameMods,
    clock_rate: f64,
    classic_slider: bool,
}

impl Model {
    fn stable(bits: u32) -> Result<Self> {
        ensure!(bits & !LEGACY_MODS == 0, "Unsupported stable PP mods.");
        ensure!(
            bits & (DT | NC) == 0 || bits & HT == 0,
            "Conflicting rate mods."
        );
        ensure!(
            bits & EZ == 0 || bits & HR == 0,
            "Conflicting difficulty mods."
        );
        let clock_rate = if bits & (DT | NC) != 0 {
            1.5
        } else if bits & HT != 0 {
            0.75
        } else {
            1.0
        };

        Ok(Self {
            lazer: false,
            mods: bits.into(),
            clock_rate,
            classic_slider: false,
        })
    }

    fn lazer(mods: Vec<LazerMod>, legacy_bits: u32) -> Result<Self> {
        let mut bits = 0;
        let expected_mod_count = mods.len();
        let mut native = NativeMods::new();
        let mut clock_rate = None;
        let mut classic_slider = false;

        for modification in mods {
            let (flags, default_rate) = match modification.acronym.as_str() {
                "NF" => (NF, None),
                "EZ" => (EZ, None),
                "HD" => (HD, None),
                "HR" => (HR, None),
                "SD" => (SD, None),
                "PF" => (SD | PF, None),
                "FL" => (FL, None),
                "SO" => (SO, None),
                "DA" | "CL" => (0, None),
                "DT" => (DT, Some(1.5)),
                "NC" => (DT | NC, Some(1.5)),
                "HT" | "DC" => (HT, Some(0.75)),
                _ => anyhow::bail!("Unsupported lazer PP mod."),
            };
            ensure!(bits & flags == 0, "Duplicate or conflicting mods.");
            bits |= flags;
            if let Some(rate) = default_rate {
                ensure!(clock_rate.is_none(), "Conflicting rate mods.");
                clock_rate = Some(rate);
            }

            let gamemod = match modification.acronym.as_str() {
                "CL" => {
                    let options: ClassicSettings = settings(modification.settings)?;
                    classic_slider = options.no_slider_head_accuracy.unwrap_or(true);
                    GameMod::ClassicOsu(ClassicOsu {
                        no_slider_head_accuracy: options.no_slider_head_accuracy,
                        classic_note_lock: options.classic_note_lock,
                        always_play_tail_sample: options.always_play_tail_sample,
                        fade_hit_circle_early: options.fade_hit_circle_early,
                        classic_health: options.classic_health,
                    })
                }
                "DA" => {
                    let options: DifficultySettings = settings(modification.settings)?;
                    ensure!(
                        [
                            options.circle_size,
                            options.approach_rate,
                            options.drain_rate,
                            options.overall_difficulty
                        ]
                        .into_iter()
                        .flatten()
                        .all(|value| (-20.0..=20.0).contains(&value)),
                        "Difficulty Adjust setting outside the PP model's range."
                    );
                    GameMod::DifficultyAdjustOsu(DifficultyAdjustOsu {
                        circle_size: options.circle_size,
                        approach_rate: options.approach_rate,
                        drain_rate: options.drain_rate,
                        overall_difficulty: options.overall_difficulty,
                        extended_limits: options.extended_limits,
                    })
                }
                acronym => {
                    for (key, value) in modification.settings.into_iter().flatten() {
                        match key.as_str() {
                            "speed_change" if default_rate.is_some() => {
                                let rate = value.as_f64().context("Invalid speed change.")?;
                                ensure!(
                                    (0.01..=100.0).contains(&rate),
                                    "Unsupported speed change."
                                );
                                clock_rate = Some(rate);
                            }
                            "adjust_pitch" if default_rate.is_some() && value.is_boolean() => {}
                            _ => anyhow::bail!("Unsupported lazer PP mod settings."),
                        }
                    }
                    GameMod::new(acronym, GameMode::Osu)
                }
            };
            native.insert(gamemod);
        }
        ensure!(
            legacy_bits & !bits == 0,
            "Legacy and native mod records disagree."
        );
        ensure!(
            native.len() == expected_mod_count && native.is_valid(),
            "Duplicate or conflicting mods."
        );

        Ok(Self {
            lazer: true,
            mods: native.into(),
            clock_rate: clock_rate.unwrap_or(1.0),
            classic_slider,
        })
    }

    fn difficulty(&self) -> Difficulty {
        Difficulty::new()
            .mods(self.mods.clone())
            .clock_rate(self.clock_rate)
            .lazer(self.lazer)
    }

    fn performance(&self, attributes: &DifficultyAttributes) -> Performance<'static> {
        Performance::new(attributes.clone()).difficulty(self.difficulty())
    }
}

/// Calculate local scenarios from recorded result totals and the checksum-verified map.
pub fn augment(report: &mut Value, metadata: &Metadata, exact: &ExactBeatmap) {
    match calculate(report, metadata, exact) {
        Ok(performance) => report["performance"] = performance,
        Err(error) => report["performance_status"] = json!(error.to_string()),
    }
}

#[derive(PartialEq)]
struct DifficultyKey {
    checksum: String,
    lazer: bool,
    mods: GameMods,
    clock_rate_bits: u64,
}

fn difficulty_for(
    exact: &ExactBeatmap,
    checksum: String,
    model: &Model,
) -> Result<DifficultyAttributes> {
    type DifficultyCache = VecDeque<(DifficultyKey, DifficultyAttributes)>;
    static CACHE: OnceLock<Mutex<DifficultyCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    let key = DifficultyKey {
        checksum,
        lazer: model.lazer,
        mods: model.mods.clone(),
        clock_rate_bits: model.clock_rate.to_bits(),
    };
    if let Ok(mut entries) = cache.lock()
        && let Some(index) = entries.iter().position(|(existing, _)| *existing == key)
        && let Some(entry) = entries.remove(index)
    {
        let attributes = entry.1.clone();
        entries.push_front(entry);
        return Ok(attributes);
    }

    let map =
        Beatmap::from_bytes(&exact.bytes).context("Unable to decode the exact beatmap for PP.")?;
    let attributes = model
        .difficulty()
        .checked_calculate(&map)
        .context("Beatmap exceeds the PP engine's complexity limits.")?;
    if let Ok(mut entries) = cache.lock() {
        entries.retain(|(existing, _)| *existing != key);
        entries.push_front((key, attributes.clone()));
        entries.truncate(DIFFICULTY_CACHE_SIZE);
    }
    Ok(attributes)
}

fn choke_scenarios(
    report: &Value,
    model: &Model,
    difficulty: &DifficultyAttributes,
    recorded: StandardCounts,
    combo: u32,
) -> Vec<Value> {
    let Some(regions) = report
        .pointer("/analytics/choke_regions")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    if recorded.miss == 0 {
        return Vec::new();
    }
    let base = model.performance(difficulty).combo(combo);
    // Applying the original ScoreV1 total after changing its counts can distort
    // the comparison. Omit it consistently on both sides of this scenario.
    let baseline_pp = recorded.set(base.clone()).calculate().pp();
    let mut ranked = regions
        .iter()
        .filter_map(|region| {
            let unmatched =
                u32::try_from(region.pointer("/peak_window/unmatched")?.as_u64()?).ok()?;
            let corrected = recorded.miss.min(unmatched);
            if corrected == 0 {
                return None;
            }
            let scenario = StandardCounts {
                great: recorded.great + corrected,
                miss: recorded.miss - corrected,
                ..recorded
            };
            let pp = scenario.set(base.clone()).calculate().pp();
            let delta = pp - baseline_pp;
            (delta > 0.0 && pp.is_finite()).then(|| {
                (
                    delta,
                    json!({
                        "start_ms": region["start_ms"],
                        "end_ms": region["end_ms"],
                        "assumed_corrected_misses": corrected,
                        "baseline_pp": baseline_pp,
                        "pp": pp,
                        "delta_pp": delta,
                    }),
                )
            })
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|first, second| second.0.total_cmp(&first.0));
    ranked
        .into_iter()
        .take(5)
        .map(|(_, scenario)| scenario)
        .collect()
}

fn calculate(report: &Value, metadata: &Metadata, exact: &ExactBeatmap) -> Result<Value> {
    ensure!(metadata.ruleset == 0, "PP currently supports osu!standard.");
    let (model, counts, recorded_maximum) = if metadata.version >= FIRST_LAZER_VERSION {
        let score = serde_json::from_value::<LazerScore>(
            metadata
                .score_info
                .clone()
                .context("Missing lazer score info.")?,
        )
        .context("Incomplete lazer score info.")?;
        ensure!(
            !score.rank.is_empty() && !score.rank.eq_ignore_ascii_case("F"),
            "PP requires a completed replay."
        );
        (
            Model::lazer(score.mods, metadata.mods)?,
            score.statistics,
            score.maximum_statistics,
        )
    } else {
        (
            Model::stable(metadata.mods)?,
            StandardCounts::from_header(metadata),
            None,
        )
    };

    let checksum = map_checksum(&exact.bytes);
    ensure!(
        checksum.eq_ignore_ascii_case(&metadata.beatmap_md5),
        "Beatmap checksum does not match the replay."
    );
    ensure!(counts.objects() > 0, "Recorded judgements are missing.");
    let difficulty = difficulty_for(exact, checksum, &model)?;
    let DifficultyAttributes::Osu(attributes) = &difficulty else {
        anyhow::bail!("PP currently supports osu!standard beatmaps.");
    };
    ensure!(
        counts.objects() == u64::from(attributes.n_objects()),
        "Recorded judgements do not cover the full beatmap."
    );
    let max_combo = attributes.max_combo;
    let (max_large_ticks, max_small_ticks, max_slider_ends) = if model.classic_slider {
        (
            attributes.n_large_ticks + attributes.n_sliders,
            attributes.n_sliders,
            0,
        )
    } else {
        (attributes.n_large_ticks, 0, attributes.n_sliders)
    };
    ensure!(
        u32::from(metadata.max_combo) <= max_combo
            && (!model.lazer
                || (counts.large_tick_hit <= max_large_ticks
                    && counts.small_tick_hit <= max_small_ticks
                    && counts.slider_tail_hit <= max_slider_ends)),
        "Recorded combo or slider judgements exceed the PP model's available results."
    );

    let mut recorded = counts.set(
        model
            .performance(&difficulty)
            .combo(metadata.max_combo.into()),
    );
    if !model.lazer {
        recorded = recorded.legacy_total_score(metadata.score);
    }
    let calculated_pp = recorded.calculate().pp();
    let fc_counts = StandardCounts {
        great: counts.great + counts.miss,
        miss: 0,
        large_tick_hit: max_large_ticks,
        small_tick_hit: max_small_ticks,
        slider_tail_hit: max_slider_ends,
        ..counts
    };
    let fc_pp = fc_counts
        .set(model.performance(&difficulty).combo(max_combo))
        .calculate()
        .pp();
    let perfect_pp = model.performance(&difficulty).calculate().pp();
    let accuracy_target = 99.0;
    let accuracy_target_pp = model
        .performance(&difficulty)
        .combo(max_combo)
        .misses(0)
        .large_tick_hits(max_large_ticks)
        .small_tick_hits(max_small_ticks)
        .slider_end_hits(max_slider_ends)
        .accuracy(accuracy_target)
        .calculate()
        .pp();

    let valid_pp = |value: &f64| *value >= 0.0 && value.is_finite();
    let official = report
        .pointer("/official_score/pp")
        .and_then(Value::as_f64)
        .filter(valid_pp)
        .map(|pp| (pp, "osu_api_cache"))
        .or_else(|| {
            metadata
                .score_info
                .as_ref()?
                .get("pp")?
                .as_f64()
                .filter(valid_pp)
                .map(|pp| (pp, "replay_metadata"))
        });
    ensure!(
        [calculated_pp, fc_pp, perfect_pp, accuracy_target_pp]
            .into_iter()
            .all(f64::is_finite),
        "The PP engine returned non-finite results."
    );
    Ok(json!({
        "engine": ENGINE,
        "clock_rate": model.clock_rate,
        "rules": if model.classic_slider { "lazer_classic_slider_scoring" } else if model.lazer { "lazer" } else { "stable" },
        "star_rating": attributes.stars,
        "calculated_pp": calculated_pp,
        "fc_pp": fc_pp,
        "perfect_pp": perfect_pp,
        "accuracy_target": { "accuracy_pct": accuracy_target, "pp": accuracy_target_pp },
        "choke_scenarios": choke_scenarios(report, &model, &difficulty, counts, metadata.max_combo.into()),
        "official_pp": official.map(|(pp, _)| pp),
        "official_pp_source": official.map(|(_, source)| source),
        "calculated_minus_official_pp": official.map(|(pp, _)| calculated_pp - pp),
        "slider_maximum_source": if model.lazer && recorded_maximum.is_some_and(|max| max.large_tick_hit == max_large_ticks && max.small_tick_hit == max_small_ticks && max.slider_tail_hit == max_slider_ends) {
            "Recorded maximum statistics agree with the PP model."
        } else {
            "Full slider judgements use the PP model's beatmap maxima."
        },
        "assumptions": {
            "calculated": "Local model using the exact beatmap, recorded aggregate judgements and recorded maximum combo.",
            "fc": "Turn all recorded misses into 300s, keep recorded 100s and 50s, restore maximum combo and model slider judgements.",
            "perfect": "All objects and slider judgements achieved at maximum combo.",
            "accuracy_target": "Hypothetical full combo at the nearest attainable 99% accuracy generated by the PP engine, with full slider judgements.",
            "choke_scenarios": "Alternatives that turn up to the peak window's estimated unmatched heads into 300s, capped at the recorded miss total. Each keeps recorded combo and slider judgements. These sensitivity estimates do not identify the locations of recorded misses. The stable comparison excludes ScoreV1 total on both sides."
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_pp_uses_exact_beatmap_and_separates_recorded_official_and_scenarios() {
        let map = ExactBeatmap {
            path: "synthetic.osu".into(),
            bytes: format!(
                "osu file format v14\n[General]\nMode:0\n[Difficulty]\nHPDrainRate:5\nCircleSize:4\nOverallDifficulty:7\nApproachRate:8\n[TimingPoints]\n0,400,4,0,0,100,1,0\n[HitObjects]\n{}",
                (0..32)
                    .map(|i| format!("{},192,{},1,0", 176 + (i % 3) * 80, 1000 + i * 100))
                    .collect::<Vec<_>>()
                    .join("\n")
            ).into_bytes(),
        };
        let mut metadata = Metadata {
            digest: String::new(),
            name: String::new(),
            beatmap_md5: map_checksum(&map.bytes),
            player: String::new(),
            replay_md5: String::new(),
            played_at: String::new(),
            score_id: 100,
            score_info: Some(json!({
                "rank": "A",
                "mods": [{ "acronym": "DT", "settings": { "speed_change": 1.2 } }],
                "statistics": { "great": 29, "ok": 2, "miss": 1 },
                "maximum_statistics": { "great": 32 },
            })),
            ruleset: 0,
            version: FIRST_LAZER_VERSION + 1,
            count300: 0,
            count100: 0,
            count50: 0,
            count_geki: 0,
            count_katu: 0,
            count_miss: 0,
            score: 50000,
            max_combo: 21,
            full_combo: false,
            mods: DT,
        };
        let mut report = json!({
            "official_score": { "pp": 27.01 },
            "analytics": { "choke_regions": [{ "start_ms": 1600, "end_ms": 2300, "peak_window": { "unmatched": 3 } }] },
        });
        augment(&mut report, &metadata, &map);
        assert!(report["performance_status"].is_null(), "{report}");
        let performance = &report["performance"];
        assert_eq!(performance["engine"], ENGINE);
        assert_eq!(performance["clock_rate"], 1.2);
        assert_eq!(performance["official_pp"], 27.01);
        let recorded = performance["calculated_pp"].as_f64().unwrap();
        let fc = performance["fc_pp"].as_f64().unwrap();
        let perfect = performance["perfect_pp"].as_f64().unwrap();
        assert!(recorded > 0.0 && fc > recorded && perfect > fc);
        assert_eq!(
            performance["choke_scenarios"][0]["assumed_corrected_misses"],
            1
        );

        metadata.beatmap_md5 = "0".repeat(32);
        let mut mismatched = json!({});
        augment(&mut mismatched, &metadata, &map);
        assert!(mismatched["performance"].is_null());
        assert_eq!(
            mismatched["performance_status"],
            "Beatmap checksum does not match the replay."
        );

        let mut classic_map = map;
        classic_map
            .bytes
            .extend_from_slice(b"\n256,192,4200,2,0,L|320:192,1,64\n");
        metadata.beatmap_md5 = map_checksum(&classic_map.bytes);
        metadata.mods = 0;
        metadata.score_info = Some(json!({
            "rank": "S",
            "mods": [
                { "acronym": "CL", "settings": { "no_slider_head_accuracy": true } },
                { "acronym": "DA", "settings": { "overall_difficulty": 9.0, "approach_rate": 9.5 } },
            ],
            "statistics": { "great": 33, "large_tick_hit": 1, "small_tick_hit": 1 },
            "maximum_statistics": { "great": 33, "large_tick_hit": 1, "small_tick_hit": 1 },
        }));
        let mut classic = json!({});
        augment(&mut classic, &metadata, &classic_map);
        assert!(classic["performance_status"].is_null(), "{classic}");
        assert_eq!(
            classic["performance"]["rules"],
            "lazer_classic_slider_scoring"
        );
        assert_eq!(
            classic["performance"]["slider_maximum_source"],
            "Recorded maximum statistics agree with the PP model."
        );
    }
}
