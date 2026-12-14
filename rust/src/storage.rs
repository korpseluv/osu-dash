use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::{
    analytics::{REPLAY_TREND_MODEL_VERSION, ReplayTrendMetrics},
    ingest::Sources,
    replay::{self, FIRST_LAZER_SCORE_INFO_VERSION, FIRST_LAZER_VERSION, Metadata},
};

pub const MAX_HISTORY_LIMIT: usize = 100;
pub const MAX_HISTORY_OFFSET: usize = 100_000;
pub const MAX_TREND_LIMIT: usize = 1_000;
const MAX_TREND_PAYLOAD_BYTES: usize = 8 << 10;
const MAX_IDENTITY_LOOKUPS: usize = 500;
const MAX_LEGACY_BYTES: u64 = 32 << 20;
const MAX_LEGACY_ITEM_BYTES: usize = 16 << 10;
const MAX_VISIBLE_SCORE_INFO_BYTES: usize = 16 << 10;
const MAX_FILE_CANDIDATES: i64 = 32;
const MAX_TEXT_BYTES: usize = 512;

const HISTORY_COLUMNS: &str = "
    e.digest, e.score_identity, e.played_at, e.beatmap_md5, e.metadata,
    EXISTS (SELECT 1 FROM replay_files AS f WHERE f.replay_digest = e.digest),
    EXISTS (SELECT 1 FROM replay_trend_metrics AS m WHERE m.replay_digest = e.digest
            AND m.model_version = ?1 AND m.beatmap_md5 = lower(e.beatmap_md5))
";

pub struct Store {
    connection: Connection,
}

#[derive(Debug, Serialize)]
pub struct StoredReplayMetrics {
    pub replay_digest: String,
    pub file_digest: String,
    pub metrics: ReplayTrendMetrics,
}

#[derive(Debug)]
pub struct PendingReplay {
    pub replay_digest: String,
    pub rowid: i64,
}

pub struct ReplayLocation {
    pub path: PathBuf,
    pub file_digest: String,
}

pub struct HistoryQuery<'a> {
    pub limit: usize,
    pub offset: usize,
    pub beatmap_md5: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Serialize)]
pub struct HistoryItem {
    pub replay_digest: String,
    pub score_identity: Option<String>,
    pub played_at: String,
    pub beatmap_md5: String,
    pub metadata: Metadata,
    /// The index has a candidate file. The actual file is verified on request.
    pub has_replay_file: bool,
    /// The exact attempt has a derived summary for the current model version.
    pub has_saved_metrics: bool,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).context("create the database directory")?;
        }
        let connection = Connection::open(path)
            .with_context(|| format!("open the replay database {}", path.display()))?;
        connection.busy_timeout(Duration::from_secs(3))?;
        let journal_mode: String =
            connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if journal_mode != "wal" {
            connection.pragma_update(None, "journal_mode", "WAL")?;
        }
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS replay_exports (
                digest TEXT PRIMARY KEY NOT NULL,
                score_identity TEXT UNIQUE,
                filename TEXT NOT NULL,
                beatmap_md5 TEXT NOT NULL,
                played_at TEXT NOT NULL,
                metadata TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS replay_files (
                path BLOB PRIMARY KEY NOT NULL,
                directory BLOB NOT NULL,
                replay_digest TEXT NOT NULL,
                file_digest TEXT NOT NULL,
                stamp TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS replay_files_digest ON replay_files (replay_digest);
            CREATE INDEX IF NOT EXISTS replay_files_directory ON replay_files (directory, path);
            CREATE INDEX IF NOT EXISTS replay_exports_played_at
                ON replay_exports (rtrim(played_at, 'Z') DESC, digest DESC);
            CREATE INDEX IF NOT EXISTS replay_exports_map_played_at
                ON replay_exports (lower(beatmap_md5), rtrim(played_at, 'Z') DESC, digest DESC);
            CREATE TABLE IF NOT EXISTS legacy_scores (
                identity TEXT PRIMARY KEY NOT NULL,
                played_at_ticks INTEGER,
                metadata TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS legacy_scores_played_at
                ON legacy_scores (played_at_ticks DESC, identity DESC);
            CREATE TABLE IF NOT EXISTS replay_trend_metrics (
                replay_digest TEXT NOT NULL,
                file_digest TEXT NOT NULL,
                beatmap_md5 TEXT NOT NULL,
                model_version INTEGER NOT NULL,
                computed_at_ns INTEGER NOT NULL,
                metrics TEXT NOT NULL,
                PRIMARY KEY (replay_digest, model_version, beatmap_md5, file_digest)
            ) WITHOUT ROWID;",
        )?;
        Ok(Self { connection })
    }

    pub fn open_for_write(path: &Path) -> Result<Self> {
        Self::connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
    }

    pub fn open_read_only(path: &Path) -> Result<Self> {
        Self::connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    fn connect(path: &Path, access: OpenFlags) -> Result<Self> {
        let connection =
            Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .context("open the local replay database")?;
        connection.busy_timeout(Duration::from_secs(3))?;
        Ok(Self { connection })
    }

    pub fn history(&self, query: HistoryQuery<'_>) -> Result<HistoryPage> {
        let HistoryQuery {
            limit,
            offset,
            beatmap_md5,
        } = query;
        query_bounds(limit, offset)?;
        let filter = if let Some(md5) = beatmap_md5 {
            ensure!(is_hex(md5, 32), "invalid beatmap checksum");
            "WHERE lower(e.beatmap_md5) = lower(?4)"
        } else {
            ""
        };
        // Go and Rust both write UTC RFC3339 with variable fractional precision.
        // Removing the final Z places whole seconds before their fractional successors.
        let mut statement = self.connection.prepare(&format!(
            "SELECT {HISTORY_COLUMNS} FROM replay_exports AS e {filter}
            ORDER BY rtrim(e.played_at, 'Z') DESC, e.digest DESC LIMIT ?2 OFFSET ?3"
        ))?;
        let mut rows = if let Some(md5) = beatmap_md5 {
            statement.query(params![
                REPLAY_TREND_MODEL_VERSION,
                limit as i64,
                offset as i64,
                md5
            ])?
        } else {
            statement.query(params![
                REPLAY_TREND_MODEL_VERSION,
                limit as i64,
                offset as i64
            ])?
        };
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            items.push(history_item(row)?);
        }
        Ok(HistoryPage {
            items,
            limit,
            offset,
        })
    }

    pub fn trend_history(&self, limit: usize, beatmap_md5: Option<&str>) -> Result<Vec<Metadata>> {
        self.trend_history_between(limit, 0, beatmap_md5, None, None)
    }

    /// Newest first by the original UTC timestamp. The range is inclusive at the
    /// start and exclusive at the end, permitting adjacent non-overlapping pages.
    pub fn trend_history_between(
        &self,
        limit: usize,
        offset: usize,
        beatmap_md5: Option<&str>,
        from: Option<&str>,
        until: Option<&str>,
    ) -> Result<Vec<Metadata>> {
        ensure!(
            (1..=MAX_TREND_LIMIT).contains(&limit) && offset <= MAX_HISTORY_OFFSET,
            "invalid trend window size or offset"
        );
        let from = from.map(utc_sort_key).transpose()?;
        let until = until.map(utc_sort_key).transpose()?;
        if let (Some(from), Some(until)) = (&from, &until) {
            ensure!(from < until, "trend start must precede its end");
        }
        let limit = limit as i64;
        let offset = offset as i64;
        let mut filters = Vec::new();
        let mut parameters: Vec<&dyn rusqlite::ToSql> = vec![&limit, &offset];
        if let Some(ref md5) = beatmap_md5 {
            ensure!(is_hex(md5, 32), "invalid beatmap checksum");
            filters.push("lower(beatmap_md5) = lower(?)");
            parameters.push(md5);
        }
        if let Some(ref from) = from {
            filters.push("rtrim(played_at, 'Z') >= ?");
            parameters.push(from);
        }
        if let Some(ref until) = until {
            filters.push("rtrim(played_at, 'Z') < ?");
            parameters.push(until);
        }
        let filter = if filters.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", filters.join(" AND "))
        };
        // SQLite assigns unnamed arguments after the initial numbered slots.
        let mut statement = self.connection.prepare(&format!(
            "WITH bounds AS (SELECT ?1 AS page_limit, ?2 AS page_offset)
             SELECT digest, metadata FROM replay_exports {filter}
             ORDER BY rtrim(played_at, 'Z') DESC, digest DESC
             LIMIT (SELECT page_limit FROM bounds) OFFSET (SELECT page_offset FROM bounds)"
        ))?;
        let mut rows = statement.query(parameters.as_slice())?;
        let mut replays = Vec::new();
        while let Some(row) = rows.next()? {
            let mut metadata = visible_metadata(row.get_ref(1)?.as_str()?)?;
            metadata.digest = row.get(0)?;
            replays.push(metadata);
        }
        Ok(replays)
    }

    /// Persist compact derived metrics after exact replay and map verification.
    pub fn write_replay_metrics(
        &self,
        replay_digest: &str,
        file_digest: &str,
        metrics: &ReplayTrendMetrics,
    ) -> Result<bool> {
        ensure!(
            is_hex(replay_digest, 64)
                && is_hex(file_digest, 64)
                && is_hex(&metrics.beatmap_md5, 32),
            "invalid replay metrics provenance"
        );
        ensure!(
            [
                metrics.original_estimated_ur,
                metrics.staged_estimated_ur,
                metrics.native_pp,
                metrics.official_pp,
            ]
            .into_iter()
            .flatten()
            .all(|metric| metric.is_finite() && metric >= 0.0),
            "invalid replay metrics value"
        );
        ensure!(
            metrics
                .chokes
                .as_ref()
                .is_none_or(|chokes| chokes.iter().all(|span| span.start_ms <= span.end_ms)),
            "invalid replay choke interval"
        );

        let data = serde_json::to_string(metrics)?;
        ensure!(
            data.len() <= MAX_TREND_PAYLOAD_BYTES,
            "replay metrics exceed the size limit"
        );
        let timestamp = OffsetDateTime::now_utc().unix_timestamp_nanos();
        let timestamp = i64::try_from(timestamp).context("convert replay metrics timestamp")?;
        // A known digest is already verified for a canonical attempt. An alias
        // must point to it via our transactional ingestion catalog when written.
        let changed = self.connection.execute(
            "INSERT INTO replay_trend_metrics
                (replay_digest, file_digest, beatmap_md5, model_version, computed_at_ns, metrics)
             SELECT e.digest, lower(?2), lower(e.beatmap_md5), ?4, ?5, ?6
             FROM replay_exports AS e
             WHERE e.digest = lower(?1) AND lower(e.beatmap_md5) = lower(?3)
               AND (e.digest = lower(?2) OR EXISTS (
                        SELECT 1 FROM replay_files AS f
                        WHERE f.replay_digest = e.digest AND f.file_digest = lower(?2)
                    ))
             ON CONFLICT DO UPDATE SET
                computed_at_ns = excluded.computed_at_ns, metrics = excluded.metrics
             WHERE replay_trend_metrics.metrics <> excluded.metrics",
            params![
                replay_digest,
                file_digest,
                metrics.beatmap_md5,
                REPLAY_TREND_MODEL_VERSION,
                timestamp,
                data
            ],
        )?;
        if changed != 0 {
            return Ok(true);
        }
        let unchanged: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM replay_trend_metrics
             WHERE replay_digest = lower(?1) AND file_digest = lower(?2)
               AND beatmap_md5 = lower(?3) AND model_version = ?4 AND metrics = ?5)",
            params![
                replay_digest,
                file_digest,
                metrics.beatmap_md5,
                REPLAY_TREND_MODEL_VERSION,
                data
            ],
            |row| row.get(0),
        )?;
        ensure!(
            unchanged,
            "replay metrics source or map is absent from the replay index"
        );
        Ok(false)
    }

    pub fn read_replay_metrics(
        &self,
        replay_digests: &[String],
    ) -> Result<Vec<StoredReplayMetrics>> {
        ensure!(
            replay_digests.len() <= MAX_TREND_LIMIT,
            "too many replay metrics requested"
        );
        let mut statement = self.connection.prepare(
            "SELECT m.replay_digest, m.file_digest, m.metrics
             FROM replay_trend_metrics AS m JOIN replay_exports AS e
               ON e.digest = m.replay_digest AND lower(e.beatmap_md5) = m.beatmap_md5
             WHERE m.replay_digest = ?1 AND m.model_version = ?2
             ORDER BY m.file_digest = m.replay_digest DESC, m.computed_at_ns DESC, m.file_digest DESC
             LIMIT 1",
        )?;
        let mut seen = std::collections::HashSet::new();
        let mut results = Vec::new();
        for digest in replay_digests {
            ensure!(is_hex(digest, 64), "invalid replay metrics digest");
            let digest = digest.to_ascii_lowercase();
            if !seen.insert(digest.clone()) {
                continue;
            }
            let mut rows = statement.query(params![digest, REPLAY_TREND_MODEL_VERSION])?;
            if let Some(row) = rows.next()? {
                let metrics = deserialize_trend_metrics(row.get_ref(2)?.as_str()?)?;
                results.push(StoredReplayMetrics {
                    replay_digest: row.get(0)?,
                    file_digest: row.get(1)?,
                    metrics,
                });
            }
        }
        Ok(results)
    }

    pub fn replays_by_identities(&self, identities: &[String]) -> Result<Vec<HistoryItem>> {
        ensure!(
            identities.len() <= MAX_IDENTITY_LOOKUPS,
            "too many score identities requested"
        );
        let mut statement = self.connection.prepare(&format!(
            "SELECT {HISTORY_COLUMNS} FROM replay_exports AS e WHERE e.score_identity = ?2"
        ))?;
        let mut seen = std::collections::HashSet::new();
        let mut items = Vec::new();
        for identity in identities.iter().filter(|id| seen.insert(id.as_str())) {
            let mut rows = statement.query(params![REPLAY_TREND_MODEL_VERSION, identity])?;
            if let Some(row) = rows.next()? {
                let item = history_item(row)?;
                // Legacy Go versions may include version 30,000,000 under a stable identity.
                if score_identity(&item.metadata).as_ref() == Some(identity) {
                    items.push(item);
                }
            }
        }
        Ok(items)
    }

    /// Find a bounded page of newly indexed attempts lacking saved metrics.
    /// The caller can resume before the last rowid without examining replay files.
    pub fn pending_replay_digests(
        &self,
        sources: &Sources,
        limit: usize,
        before_rowid: Option<i64>,
        after_rowid: Option<i64>,
    ) -> Result<Vec<PendingReplay>> {
        ensure!(
            (1..=64).contains(&limit),
            "invalid deferred analysis page size"
        );
        let mut statement = self.connection.prepare(
            "SELECT e.digest, e.rowid FROM replay_exports AS e
             WHERE e.rowid < ?3 AND e.rowid > ?6
               AND EXISTS (SELECT 1 FROM replay_files AS f
                           WHERE f.replay_digest = e.digest AND f.directory IN (?1, ?2))
               AND NOT EXISTS (SELECT 1 FROM replay_trend_metrics AS m
                               WHERE m.replay_digest = e.digest AND m.model_version = ?4
                                 AND m.beatmap_md5 = lower(e.beatmap_md5))
             ORDER BY e.rowid DESC LIMIT ?5",
        )?;
        let rows = statement.query_map(
            params![
                sources.exports.as_deref().map(path_bytes),
                sources.stable_replays.as_deref().map(path_bytes),
                before_rowid.unwrap_or(i64::MAX),
                REPLAY_TREND_MODEL_VERSION,
                limit as i64,
                after_rowid.unwrap_or(i64::MIN),
            ],
            |row| {
                Ok(PendingReplay {
                    replay_digest: row.get(0)?,
                    rowid: row.get(1)?,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn contains_replay(&self, digest: &str) -> Result<bool> {
        ensure!(is_hex(digest, 64), "invalid replay digest");
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM replay_exports WHERE digest = lower(?1))",
            [digest],
            |row| row.get(0),
        )?)
    }

    pub fn replay_path(&self, digest: &str, sources: &Sources) -> Result<Option<ReplayLocation>> {
        if !self.contains_replay(digest)? {
            return Ok(None);
        }
        let mut statement = self.connection.prepare(
            "SELECT path, file_digest, stamp FROM replay_files
             WHERE replay_digest = lower(?1) AND directory IN (?2, ?3) ORDER BY path LIMIT ?4",
        )?;
        let mut rows = statement.query(params![
            digest,
            sources.exports.as_deref().map(path_bytes),
            sources.stable_replays.as_deref().map(path_bytes),
            MAX_FILE_CANDIDATES,
        ])?;
        while let Some(row) = rows.next()? {
            let bytes: Vec<u8> = row.get(0)?;
            let Some(path) = path_from_bytes(bytes) else {
                continue;
            };
            let Some(path) = sources.authorize_file(&path) else {
                continue;
            };
            let file_digest: String = row.get(1)?;
            let stamp: String = row.get(2)?;
            if fs::symlink_metadata(&path)
                .ok()
                .and_then(|metadata| file_stamp(&metadata).ok())
                .as_ref()
                != Some(&stamp)
            {
                continue;
            }
            if replay::read_metadata(&path).is_ok_and(|metadata| metadata.digest == file_digest) {
                return Ok(Some(ReplayLocation { path, file_digest }));
            }
        }
        Ok(None)
    }

    pub(crate) fn file_is_current(&self, path: &Path, stamp: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM replay_files WHERE path = ?1 AND stamp = ?2)",
            params![path_bytes(path), stamp],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn forget_file(&self, path: &Path) -> Result<bool> {
        Ok(self.connection.execute(
            "DELETE FROM replay_files WHERE path = ?1",
            [path_bytes(path)],
        )? != 0)
    }

    pub(crate) fn remember_file(
        &mut self,
        path: &Path,
        stamp: &str,
        metadata: &Metadata,
    ) -> Result<bool> {
        let directory = path
            .parent()
            .context("replay has no containing directory")?;
        let payload = serde_json::to_string(metadata)?;
        let transaction = self.connection.transaction()?;
        let mut identity = score_identity(metadata);
        let mut replay_digest = metadata.digest.clone();

        if let Some(score_identity) = &identity {
            // Go wrote the pre-extension lazer header ID into the stable namespace.
            // Free that unique slot without removing its digest or recorded metadata.
            transaction.execute(
                "UPDATE replay_exports SET score_identity = NULL WHERE score_identity = ?1
                 AND CASE WHEN json_valid(metadata) THEN json_extract(metadata, '$.Version') = ?2 ELSE 0 END",
                params![score_identity, FIRST_LAZER_VERSION],
            )?;
            let prior: Option<String> = transaction
                .query_row(
                    "SELECT metadata FROM replay_exports WHERE score_identity = ?1",
                    [score_identity],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(prior) = prior {
                let prior: Metadata = serde_json::from_str(&prior)?;
                if prior.ruleset == metadata.ruleset
                    && prior
                        .beatmap_md5
                        .eq_ignore_ascii_case(&metadata.beatmap_md5)
                    && prior.player.eq_ignore_ascii_case(&metadata.player)
                    && prior.played_at == metadata.played_at
                {
                    replay_digest = prior.digest;
                } else {
                    // Preserve conflicting metadata under digest without attaching its claimed ID.
                    identity = None;
                }
            }
        }
        let inserted = if replay_digest == metadata.digest {
            transaction.execute(
                "INSERT INTO replay_exports (digest, score_identity, filename, beatmap_md5, played_at, metadata)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
                params![
                    metadata.digest,
                    identity,
                    metadata.name,
                    metadata.beatmap_md5,
                    metadata.played_at,
                    payload,
                ],
            )?
        } else {
            // Once a raw digest has its own row, keep existing dashboard links valid.
            let has_own_row: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM replay_exports WHERE digest = ?1)",
                [&metadata.digest],
                |row| row.get(0),
            )?;
            if has_own_row {
                replay_digest.clone_from(&metadata.digest);
            }
            0
        };
        transaction.execute(
            "INSERT INTO replay_files (path, directory, replay_digest, file_digest, stamp) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET replay_digest = excluded.replay_digest,
             file_digest = excluded.file_digest, stamp = excluded.stamp",
            params![path_bytes(path), path_bytes(directory), replay_digest, metadata.digest, stamp],
        )?;
        transaction.commit()?;
        Ok(inserted > 0)
    }

    pub(crate) fn prune_files(
        &self,
        directory: &Path,
        is_missing: impl Fn(&Path) -> bool,
    ) -> Result<usize> {
        let mut statement = self.connection.prepare(
            "SELECT path FROM replay_files WHERE directory = ?1 AND path > ?2 ORDER BY path LIMIT 128",
        )?;
        let directory = path_bytes(directory);
        let mut after = Vec::new();
        let mut deleted = 0;
        loop {
            let paths = statement
                .query_map(params![directory, after], |row| row.get::<_, Vec<u8>>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let Some(last) = paths.last() else {
                break;
            };
            after.clone_from(last);
            for bytes in paths {
                if let Some(path) = path_from_bytes(bytes)
                    && is_missing(&path)
                    && self.forget_file(&path)?
                {
                    deleted += 1;
                }
            }
        }
        Ok(deleted)
    }

    pub fn migrate_legacy_scores(&mut self, path: &Path) -> Result<usize> {
        let file = File::open(path).context("open legacy score history")?;
        ensure!(
            file.metadata()?.is_file(),
            "legacy score history must be a regular file"
        );
        let mut bytes = Vec::new();
        file.take(MAX_LEGACY_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_LEGACY_BYTES,
            "legacy score history exceeds the size limit"
        );
        let scores: Vec<Value> =
            serde_json::from_slice(&bytes).context("decode legacy score history")?;
        let transaction = self.connection.transaction()?;
        let mut inserted = 0;
        for score in scores {
            let Value::Object(mut score) = score else {
                continue;
            };
            // Previous Nitro records mixed API and synthetic/recovered replay IDs.
            // Keep the published score shape as an explicitly labelled legacy snapshot.
            score.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "id" | "title"
                        | "difficulty"
                        | "rank"
                        | "pp"
                        | "accuracy"
                        | "score"
                        | "created_at"
                        | "beatmap_md5"
                        | "beatmap"
                        | "beatmapset"
                        | "mods"
                        | "mods_list"
                        | "replay_timestamp"
                )
            });
            if score.is_empty() {
                continue;
            }
            score.insert("history_source".to_owned(), "legacy_nitro".into());
            let payload = serde_json::to_vec(&score)?;
            if payload.len() > MAX_LEGACY_ITEM_BYTES {
                continue;
            }
            let identity = format!("{:x}", Sha256::digest(&payload));
            let played_at_ticks = score
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
                .and_then(|value| i64::try_from(value.unix_timestamp_nanos() / 100).ok());
            let payload = str::from_utf8(&payload)?;
            inserted += transaction.execute(
                "INSERT INTO legacy_scores (identity, played_at_ticks, metadata) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO NOTHING",
                params![identity, played_at_ticks, payload],
            )?;
        }
        transaction.commit()?;
        Ok(inserted)
    }

    pub fn score_history(&self, limit: usize, offset: usize) -> Result<Vec<Value>> {
        query_bounds(limit, offset)?;
        let mut statement = self.connection.prepare(
            "SELECT metadata FROM legacy_scores ORDER BY played_at_ticks DESC, identity DESC LIMIT ?1 OFFSET ?2",
        )?;
        let mut rows = statement.query(params![limit as i64, offset as i64])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let payload = row.get_ref(0)?.as_str()?;
            items.push(serde_json::from_str(payload)?);
        }
        Ok(items)
    }
}

fn score_identity(metadata: &Metadata) -> Option<String> {
    match metadata.version {
        version if version < FIRST_LAZER_VERSION && metadata.score_id > 0 => {
            Some(format!("stable:{}:{}", metadata.ruleset, metadata.score_id))
        }
        version if version >= FIRST_LAZER_SCORE_INFO_VERSION => metadata
            .score_info
            .as_ref()
            .and_then(|info| info.get("online_id"))
            .and_then(Value::as_i64)
            .filter(|&id| id > 0 && id == metadata.score_id)
            .map(|id| format!("lazer:{id}")),
        _ => None,
    }
}

fn query_bounds(limit: usize, offset: usize) -> Result<()> {
    ensure!(
        (1..=MAX_HISTORY_LIMIT).contains(&limit) && offset <= MAX_HISTORY_OFFSET,
        "history limit must be 1–{MAX_HISTORY_LIMIT} and offset must be at most {MAX_HISTORY_OFFSET}"
    );
    Ok(())
}

pub(crate) fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn utc_sort_key(value: &str) -> Result<String> {
    let moment = OffsetDateTime::parse(value, &Rfc3339).context("parse trend UTC range")?;
    let mut formatted = moment.to_offset(UtcOffset::UTC).format(&Rfc3339)?;
    formatted.pop();
    Ok(formatted)
}

fn deserialize_trend_metrics(payload: &str) -> Result<ReplayTrendMetrics> {
    ensure!(
        payload.len() <= MAX_TREND_PAYLOAD_BYTES,
        "stored replay metrics exceed the size limit"
    );
    serde_json::from_str(payload).context("decode stored replay metrics")
}

fn visible_metadata(payload: &str) -> Result<Metadata> {
    let mut metadata: Metadata =
        serde_json::from_str(payload).context("decode stored replay metadata")?;
    for text in [
        &mut metadata.name,
        &mut metadata.beatmap_md5,
        &mut metadata.replay_md5,
        &mut metadata.player,
    ] {
        text.truncate(text.floor_char_boundary(MAX_TEXT_BYTES));
        text.shrink_to_fit();
    }
    if let Some(Value::Object(info)) = metadata.score_info.as_mut()
        && serde_json::to_vec(info)?.len() > MAX_VISIBLE_SCORE_INFO_BYTES
    {
        info.retain(|key, value| {
            matches!(
                key.as_str(),
                "online_id"
                    | "user_id"
                    | "beatmap_id"
                    | "ruleset_id"
                    | "accuracy"
                    | "total_score"
                    | "max_combo"
                    | "rank"
                    | "passed"
            ) && (value.is_number()
                || value.is_boolean()
                || value
                    .as_str()
                    .is_some_and(|text| text.len() <= MAX_TEXT_BYTES))
        });
    }
    Ok(metadata)
}

fn history_item(row: &rusqlite::Row<'_>) -> Result<HistoryItem> {
    let metadata = visible_metadata(row.get_ref(4)?.as_str()?)?;
    let score_identity = row
        .get::<_, Option<String>>(1)?
        .filter(|stored| Some(stored) == score_identity(&metadata).as_ref());
    Ok(HistoryItem {
        replay_digest: row.get(0)?,
        score_identity,
        played_at: row.get(2)?,
        beatmap_md5: row.get(3)?,
        metadata,
        has_replay_file: row.get(5)?,
        has_saved_metrics: row.get(6)?,
    })
}

pub(crate) fn file_stamp(metadata: &fs::Metadata) -> Result<String> {
    let modified = metadata.modified()?;
    let mut stamp = format!("{}|{}", metadata.len(), timestamp(modified));
    #[cfg(unix)]
    {
        use std::{fmt::Write, os::unix::fs::MetadataExt};
        write!(
            stamp,
            "|{}|{}|{}|{}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        )?;
    }
    #[cfg(windows)]
    {
        use std::{fmt::Write, os::windows::fs::MetadataExt};
        write!(stamp, "|{}", metadata.creation_time())?;
    }
    Ok(stamp)
}

fn timestamp(value: SystemTime) -> String {
    match value.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => format!("{}.{:09}", duration.as_secs(), duration.subsec_nanos()),
        Err(error) => format!(
            "-{}.{:09}",
            error.duration().as_secs(),
            error.duration().subsec_nanos()
        ),
    }
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    Some(OsString::from_vec(bytes).into())
}

#[cfg(windows)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    if bytes.len() % 2 != 0 {
        return None;
    }
    let wide: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    Some(OsString::from_wide(&wide).into())
}
