pub mod analytics;
pub mod beatmap;
pub mod config;
pub mod ingest;
pub mod osu_api;
pub mod performance;
pub mod replay;
pub mod server;
pub mod startup;
pub mod storage;
pub mod timing;

use std::{
    fmt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    beatmap::{BeatmapResolver, ExactBeatmap},
    config::MapArgs,
    replay::Frame,
    storage::Store,
};

pub struct ReplayAnalysis {
    manual_beatmap: Option<PathBuf>,
    resolver: Option<BeatmapResolver>,
}

#[derive(Serialize)]
pub struct ReplayReport {
    #[serde(flatten)]
    pub(crate) data: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    frames: Vec<Frame>,
}

pub(crate) struct IndexedReplay<'a> {
    pub replay_digest: &'a str,
    pub file_digest: &'a str,
    pub cache_dir: &'a Path,
    pub store: &'a Store,
}

#[derive(Debug)]
pub(crate) struct ChangedReplay;

impl fmt::Display for ChangedReplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the replay no longer matches the indexed attempt")
    }
}

impl std::error::Error for ChangedReplay {}

impl ReplayAnalysis {
    pub fn new(args: MapArgs) -> Result<Self> {
        let MapArgs {
            beatmap,
            songs,
            lazer_files,
            ..
        } = args.validated()?;
        let resolver = (songs.is_some() || lazer_files.is_some())
            .then(|| BeatmapResolver::new(songs, lazer_files));
        Ok(Self {
            manual_beatmap: beatmap,
            resolver,
        })
    }

    pub fn analyze_file(&self, path: &Path, include_frames: bool) -> Result<ReplayReport> {
        self.analyze(path, include_frames, None)
    }

    pub(crate) fn analyze_indexed(
        &self,
        path: &Path,
        indexed: IndexedReplay<'_>,
    ) -> Result<ReplayReport> {
        self.analyze(path, false, Some(indexed))
    }

    fn analyze(
        &self,
        path: &Path,
        include_frames: bool,
        indexed: Option<IndexedReplay<'_>>,
    ) -> Result<ReplayReport> {
        let resolve_beatmap = self.manual_beatmap.is_some() || self.resolver.is_some();
        let mut replay = replay::analyze(path, include_frames || resolve_beatmap)?;
        if indexed
            .as_ref()
            .is_some_and(|indexed| indexed.file_digest != replay.metadata.digest)
        {
            return Err(ChangedReplay.into());
        }
        let frames = std::mem::take(&mut replay.frames);
        let mut report = serde_json::to_value(&replay)?;
        if let Some(accuracy) = analytics::score_accuracy(&replay.metadata) {
            report["recorded_accuracy_pct"] = json!(accuracy);
        }
        let strict_manual = indexed.is_none() && self.manual_beatmap.is_some();
        if let Some(indexed) = indexed {
            report["replay_digest"] = json!(indexed.replay_digest);
            if let Some(score) = osu_api::cached_official_score(
                indexed.cache_dir,
                indexed.store,
                indexed.replay_digest,
                &replay.metadata,
            ) {
                report["official_score"] = score;
            }
        }
        if resolve_beatmap {
            let enrich = (|| -> Result<bool> {
                let Some(exact) = self.resolve(&replay.metadata.beatmap_md5, strict_manual)? else {
                    return Ok(false);
                };
                let map = exact.parse().context("parse the exact beatmap")?;
                timing::augment_parsed(&mut report, &replay.metadata, &frames, &map)?;
                timing::augment_lazer(&mut report, &replay.metadata, &frames, &map, &exact);
                analytics::augment(&mut report, &frames, &map);
                performance::augment(&mut report, &replay.metadata, &exact);
                Ok(true)
            })();
            match enrich {
                Ok(true) => {}
                Ok(false) => {
                    report["hit_timing_unavailable_reason"] = json!(
                        "No exact beatmap matching the replay checksum was found in the configured sources."
                    );
                }
                Err(error) if strict_manual => return Err(error),
                Err(error) => {
                    tracing::warn!(%error, "Beatmap analysis unavailable");
                    report["hit_timing_unavailable_reason"] = json!(
                        "The configured beatmap sources could not be used for timing analysis."
                    );
                }
            }
        }
        Ok(ReplayReport {
            data: report,
            frames: if include_frames { frames } else { Vec::new() },
        })
    }

    fn resolve(&self, checksum: &str, strict_manual: bool) -> Result<Option<ExactBeatmap>> {
        if let Some(path) = self.manual_beatmap.as_deref() {
            match beatmap::resolve_exact(path, checksum) {
                Ok(exact) => return Ok(Some(exact)),
                Err(error) if strict_manual => return Err(error),
                Err(_) => {}
            }
        }
        match &self.resolver {
            Some(resolver) => resolver.resolve(checksum),
            None => Ok(None),
        }
    }
}
