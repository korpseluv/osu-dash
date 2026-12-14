use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use serde::Serialize;
use tokio::{
    sync::{mpsc, watch::Sender as RevisionSender},
    task, time,
};
use tokio_util::sync::CancellationToken;

use crate::{
    replay,
    storage::{Store, file_stamp},
};

const EVENT_CAPACITY: usize = 256;
const MAX_DEFERRED_JOBS: usize = 64;
const SETTLE_DELAY: Duration = Duration::from_millis(750);
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(750),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub exports: Option<PathBuf>,
    pub stable_replays: Option<PathBuf>,
}

impl Sources {
    pub fn is_empty(&self) -> bool {
        self.exports.is_none() && self.stable_replays.is_none()
    }

    fn directories(&self) -> impl Iterator<Item = &Path> {
        self.exports.as_deref().into_iter().chain(
            self.stable_replays
                .as_deref()
                .filter(|stable| Some(*stable) != self.exports.as_deref()),
        )
    }

    pub(crate) fn authorize_file(&self, path: &Path) -> Option<PathBuf> {
        if !is_replay(path) || !fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
        let canonical = path.canonicalize().ok()?;
        if self.directories().any(|directory| {
            canonical.parent() == Some(directory) && path.parent() == Some(directory)
        }) {
            return Some(canonical);
        }
        None
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ScanSummary {
    pub discovered: usize,
    pub inserted: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// Scan the configured folders and record currently readable replays.
pub fn scan_once(sources: &Sources, database: &Path) -> Result<ScanSummary> {
    let store = &mut Store::open(database)?;
    let mut result = ScanResult::default();
    scan(
        store,
        sources,
        &Work::rescan(),
        &CancellationToken::new(),
        &mut result,
    )?;
    Ok(result.summary)
}

/// Watch non-recursive configured folders. Existing files are committed independently
/// before changes are processed. A process restart reconciles anything left on disk.
pub async fn watch(sources: Sources, database: PathBuf, shutdown: CancellationToken) -> Result<()> {
    watch_with_notices(sources, database, shutdown, None, None).await
}

pub async fn watch_with_notices(
    sources: Sources,
    database: PathBuf,
    shutdown: CancellationToken,
    notices: Option<RevisionSender<u64>>,
    deferred_jobs: Option<mpsc::Sender<String>>,
) -> Result<()> {
    if sources.is_empty() {
        return Ok(());
    }

    let (sender, mut events) = mpsc::channel(EVENT_CAPACITY);
    let overflow = Arc::new(AtomicBool::new(false));
    let callback_sources = sources.clone();
    let callback_overflow = overflow.clone();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        let event = match result {
            Ok(event) if !event.need_rescan() => event,
            Ok(_) => return enqueue(&sender, &callback_overflow, Change::Rescan),
            Err(error) => {
                tracing::warn!(%error, "replay watcher reported an error");
                return enqueue(&sender, &callback_overflow, Change::Rescan);
            }
        };
        if event.kind.is_access() {
            return;
        }
        if event.paths.is_empty() && event.kind == EventKind::Any {
            return enqueue(&sender, &callback_overflow, Change::Rescan);
        }
        for path in event.paths {
            if callback_sources
                .directories()
                .any(|root| root.starts_with(&path))
            {
                enqueue(&sender, &callback_overflow, Change::Rescan);
            } else if is_replay(&path)
                && callback_sources
                    .directories()
                    .any(|root| path.parent() == Some(root))
            {
                enqueue(&sender, &callback_overflow, Change::File(path));
            }
        }
    })
    .context("initialize the replay watcher")?;

    let mut watched = HashMap::new();
    let mut work = Work::rescan();
    let mut retry = Work::default();
    let mut retry_index = 0;
    let mut retry_at = None;
    let mut live = false;
    loop {
        if work.rescan && !refresh_watches(&mut watcher, &sources, &mut watched)? {
            retry = Work::rescan();
        }
        if !work.is_empty() {
            let input = work;
            let source_copy = sources.clone();
            let database_copy = database.clone();
            let shutdown_copy = shutdown.clone();
            let (mut committed, result) = task::spawn_blocking(move || {
                let mut committed = ScanResult::default();
                let result = Store::open(&database_copy).and_then(|mut store| {
                    scan(
                        &mut store,
                        &source_copy,
                        &input,
                        &shutdown_copy,
                        &mut committed,
                    )
                    .context("index replay files")
                });
                (committed, result)
            })
            .await
            .context("replay scanner task failed")?;
            if committed.changes > 0
                && let Some(notices) = &notices
            {
                notices.send_modify(|revision| *revision = revision.saturating_add(1));
            }
            if shutdown.is_cancelled() {
                return Ok(());
            }
            if live && let Some(queue) = &deferred_jobs {
                for digest in committed.new_digests.drain(..) {
                    if queue.try_send(digest).is_err() {
                        break;
                    }
                }
            }
            if committed.summary.inserted > 0 {
                tracing::info!(
                    inserted = committed.summary.inserted,
                    "indexed replay attempts"
                );
            }
            match result {
                Ok(()) => {
                    live = true;
                    retry.merge(committed.failed);
                }
                Err(error) => {
                    if retry_index >= RETRY_DELAYS.len() {
                        return Err(error);
                    }
                    tracing::warn!(%error, "will retry replay indexing");
                    retry = Work::rescan();
                }
            }
        }
        if !retry.is_empty() && retry_at.is_none() {
            if let Some(&delay) = RETRY_DELAYS.get(retry_index) {
                retry_at = Some(time::Instant::now() + delay);
            } else {
                // Leave unreadable sources in place. A later write or restart tries again.
                retry = Work::default();
                retry_index = 0;
            }
        }

        work = tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = wait_until(retry_at) => {
                retry_at = None;
                retry_index += 1;
                std::mem::take(&mut retry)
            }
            change = events.recv() => {
                let Some(change) = change else {
                    return Ok(());
                };
                let mut batch = Work::default();
                batch.add(change);
                tokio::select! {
                    _ = shutdown.cancelled() => return Ok(()),
                    _ = time::sleep(SETTLE_DELAY) => {}
                }
                for _ in 0..EVENT_CAPACITY {
                    let Ok(change) = events.try_recv() else {
                        break;
                    };
                    batch.add(change);
                }
                if overflow.swap(false, Ordering::AcqRel) {
                    batch = Work::rescan();
                }
                if retry_at.is_none_or(|deadline| deadline <= time::Instant::now()) {
                    batch.merge(std::mem::take(&mut retry));
                    retry_at = None;
                }
                retry_index = 0;
                batch
            }
        };
    }
}

async fn wait_until(deadline: Option<time::Instant>) {
    if let Some(deadline) = deadline {
        time::sleep_until(deadline).await;
    } else {
        std::future::pending::<()>().await;
    }
}

fn enqueue(sender: &mpsc::Sender<Change>, overflow: &AtomicBool, change: Change) {
    if matches!(
        sender.try_send(change),
        Err(mpsc::error::TrySendError::Full(_))
    ) {
        overflow.store(true, Ordering::Release);
        // Keep the worker awake if it drained the channel while the flag was set.
        let _ = sender.try_send(Change::Rescan);
    }
}

fn refresh_watches(
    watcher: &mut impl Watcher,
    sources: &Sources,
    watched: &mut HashMap<PathBuf, DirectoryIdentity>,
) -> Result<bool> {
    let mut requested = HashMap::new();
    for directory in sources.directories() {
        if let Some(identity) = directory_identity(directory) {
            requested.insert(directory.to_owned(), identity);
        }
        // When an osu! install or its exports folder is still missing, advance
        // down from the nearest existing ancestor as directories appear.
        if let Some((parent, identity)) = directory
            .ancestors()
            .skip(1)
            .find_map(|parent| directory_identity(parent).map(|id| (parent, id)))
        {
            requested.insert(parent.to_owned(), identity);
        }
    }

    watched.retain(|path, identity| {
        if requested.get(path) == Some(identity) {
            return true;
        }
        let _ = watcher.unwatch(path);
        false
    });
    let mut complete = true;
    for (path, identity) in requested {
        if watched.contains_key(&path) {
            continue;
        }
        match watcher.watch(&path, RecursiveMode::NonRecursive) {
            Ok(()) => {
                watched.insert(path, identity);
            }
            // A watched ancestor can be replaced between inspection and watch.
            Err(error) if directory_identity(&path).is_none() => {
                complete = false;
                tracing::debug!(%error, "replay watch directory moved before registration");
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("watch replay directory {}", path.display()));
            }
        }
    }
    Ok(complete)
}

#[derive(Eq, PartialEq)]
struct DirectoryIdentity {
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

fn directory_identity(path: &Path) -> Option<DirectoryIdentity> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_dir() || path.canonicalize().ok()? != path {
        return None;
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(DirectoryIdentity {
        created: metadata.created().ok(),
        #[cfg(unix)]
        device: metadata.dev(),
        #[cfg(unix)]
        inode: metadata.ino(),
    })
}

enum Change {
    Rescan,
    File(PathBuf),
}

#[derive(Default)]
struct Work {
    rescan: bool,
    paths: HashSet<PathBuf>,
}

impl Work {
    fn rescan() -> Self {
        Self {
            rescan: true,
            paths: HashSet::new(),
        }
    }

    fn is_empty(&self) -> bool {
        !self.rescan && self.paths.is_empty()
    }

    fn add(&mut self, change: Change) {
        if self.rescan {
            return;
        }
        match change {
            Change::Rescan => *self = Self::rescan(),
            Change::File(path) if self.paths.len() < EVENT_CAPACITY => {
                self.paths.insert(path);
            }
            Change::File(_) => *self = Self::rescan(),
        }
    }

    fn merge(&mut self, other: Self) {
        if other.rescan {
            *self = Self::rescan();
        }
        for path in other.paths {
            self.add(Change::File(path));
        }
    }
}

#[derive(Default)]
struct ScanResult {
    summary: ScanSummary,
    changes: usize,
    new_digests: Vec<String>,
    failed: Work,
}

fn scan(
    store: &mut Store,
    sources: &Sources,
    work: &Work,
    cancellation: &CancellationToken,
    result: &mut ScanResult,
) -> Result<()> {
    if work.rescan {
        for directory in sources.directories() {
            if cancellation.is_cancelled() {
                break;
            }
            let entries = match fs::symlink_metadata(directory) {
                Ok(metadata) if metadata.is_dir() && directory_identity(directory).is_some() => {
                    fs::read_dir(directory)
                }
                Ok(_) => Err(io::Error::from(io::ErrorKind::NotFound)),
                Err(error) => Err(error),
            };
            match entries {
                Ok(entries) => {
                    for entry in entries {
                        if cancellation.is_cancelled() {
                            break;
                        }
                        let entry = entry.with_context(|| {
                            format!("list replay files in {}", directory.display())
                        })?;
                        let path = entry.path();
                        if is_replay(&path) {
                            index_file(store, sources, &path, result)?;
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("read replay directory {}", directory.display()));
                }
            }
            result.changes += store.prune_files(directory, |path| {
                if cancellation.is_cancelled() {
                    return false;
                }
                match fs::symlink_metadata(path) {
                    Ok(metadata) => !metadata.is_file(),
                    Err(error) => error.kind() == io::ErrorKind::NotFound,
                }
            })?;
        }
    } else {
        for path in &work.paths {
            if cancellation.is_cancelled() {
                break;
            }
            index_file(store, sources, path, result)?;
        }
    }
    Ok(())
}

fn index_file(
    store: &mut Store,
    sources: &Sources,
    path: &Path,
    result: &mut ScanResult,
) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return forget_file(store, path, result),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return forget_file(store, path, result);
        }
        Err(error) => {
            record_failure(path, &error.into(), result);
            return Ok(());
        }
    };
    result.summary.discovered += 1;
    let Some(authorized) = sources.authorize_file(path) else {
        return forget_file(store, path, result);
    };
    let stamp = match file_stamp(&metadata) {
        Ok(stamp) => stamp,
        Err(error) => {
            record_failure(path, &error, result);
            return Ok(());
        }
    };
    if store.file_is_current(path, &stamp)? {
        result.summary.skipped += 1;
        return Ok(());
    }
    let loaded = replay::read_metadata(&authorized).and_then(|replay| {
        let after = fs::symlink_metadata(&authorized)?;
        anyhow::ensure!(
            after.is_file() && file_stamp(&after)? == stamp,
            "replay changed while reading"
        );
        Ok(replay)
    });
    match loaded {
        Ok(metadata) => {
            let inserted = store.remember_file(path, &stamp, &metadata)?;
            result.changes += 1;
            if inserted {
                result.summary.inserted += 1;
                if result.new_digests.len() < MAX_DEFERRED_JOBS {
                    result.new_digests.push(metadata.digest);
                }
            } else {
                result.summary.skipped += 1;
            }
        }
        Err(error) => {
            forget_file(store, path, result)?;
            record_failure(path, &error, result);
        }
    }
    Ok(())
}

fn forget_file(store: &Store, path: &Path, result: &mut ScanResult) -> Result<()> {
    if store.forget_file(path)? {
        result.changes += 1;
    }
    Ok(())
}

fn record_failure(path: &Path, error: &anyhow::Error, result: &mut ScanResult) {
    tracing::debug!(file = ?path.file_name(), %error, "replay file could not yet be indexed");
    result.summary.failed += 1;
    result.failed.add(Change::File(path.to_owned()));
}

fn is_replay(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("osr"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::{replay::FIRST_LAZER_VERSION, storage::HistoryQuery};

    const CHECKSUM: &str = "e5d8870e5bdd26602cab8dbe07a942c1";
    const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

    fn export(version: i32, id: i64, elapsed_ticks: i64, frame_byte: u8) -> Vec<u8> {
        let mut bytes = vec![0];
        bytes.extend(version.to_le_bytes());
        for string in [CHECKSUM, "test-player", "replay"] {
            bytes.extend([11, string.len() as u8]);
            bytes.extend(string.as_bytes());
        }
        for count in [40_u16, 4, 1, 0, 0, 1] {
            bytes.extend(count.to_le_bytes());
        }
        bytes.extend(160_000_u32.to_le_bytes());
        bytes.extend(30_u16.to_le_bytes());
        bytes.extend([0; 6]); // Full combo, mod bitset, and empty life graph.
        bytes.extend((UNIX_EPOCH_TICKS + elapsed_ticks).to_le_bytes());
        bytes.extend(1_i32.to_le_bytes());
        bytes.push(frame_byte); // Metadata reads skip the compressed frame block.
        bytes.extend(id.to_le_bytes());
        bytes
    }

    fn sources(temp: &TempDir) -> Result<Sources> {
        let exports = temp.path().join("exports");
        let stable = temp.path().join("Data/r");
        fs::create_dir_all(&exports)?;
        fs::create_dir_all(&stable)?;
        Ok(Sources {
            exports: Some(exports.canonicalize()?),
            stable_replays: Some(stable.canonicalize()?),
        })
    }

    #[test]
    fn preserves_legacy_rows_distinct_attempts_and_aliases_on_restart() -> Result<()> {
        let temp = TempDir::new()?;
        let sources = sources(&temp)?;
        let exports = sources.exports.as_deref().unwrap();
        let stable = sources.stable_replays.as_deref().unwrap();
        let database = temp.path().join("legacy.sqlite");

        // Match the exact Go schema and its old namespace for early lazer exports.
        let legacy_path = exports.join("go-lazer.osr");
        fs::write(&legacy_path, export(FIRST_LAZER_VERSION, 42, 0, 1))?;
        let legacy = replay::read_metadata(&legacy_path)?;
        {
            let go = rusqlite::Connection::open(&database)?;
            go.execute_batch(
                "CREATE TABLE replay_exports (
                    digest TEXT PRIMARY KEY NOT NULL, score_identity TEXT UNIQUE,
                    filename TEXT NOT NULL, beatmap_md5 TEXT NOT NULL,
                    played_at TEXT NOT NULL, metadata TEXT NOT NULL
                )",
            )?;
            go.execute(
                "INSERT INTO replay_exports VALUES (?1, 'stable:0:42', ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    legacy.digest,
                    legacy.name,
                    legacy.beatmap_md5,
                    legacy.played_at,
                    serde_json::to_string(&legacy)?
                ],
            )?;
        }
        let first = stable.join("first.osr");
        let raw = export(20_200_101, 42, 1, 2);
        fs::write(&first, &raw)?;
        fs::write(stable.join("second.OSR"), export(20_200_101, 43, 2, 1))?;
        fs::write(stable.join("incomplete.osr"), &raw[..raw.len() - 3])?;
        assert_eq!(scan_once(&sources, &database)?.inserted, 2);

        let metadata = replay::read_metadata(&first)?;
        let alias = exports.join("also-first.osr");
        let alias_bytes = export(20_200_101, 42, 1, 7);
        fs::write(&alias, &alias_bytes)?;
        fs::write(stable.join("first-copy.OSR"), &raw)?;
        let scan = scan_once(&sources, &database)?;
        assert_eq!(scan.inserted, 0);
        assert_eq!(scan.failed, 1);
        assert_eq!(fs::read(&alias)?, alias_bytes);
        assert_eq!(fs::read(&first)?, raw);

        fs::remove_file(first)?;
        fs::remove_file(stable.join("first-copy.OSR"))?;
        let store = Store::open_read_only(&database)?;
        let selection = store.replay_path(&metadata.digest, &sources)?.unwrap();
        assert_eq!(selection.path, alias);
        assert_ne!(selection.file_digest, metadata.digest);
        assert_eq!(selection.file_digest, replay::read_metadata(&alias)?.digest);
        assert!(
            store
                .replay_path(&metadata.digest, &Sources::default())?
                .is_none()
        );

        let checksum = CHECKSUM.to_uppercase();
        let page = store.history(HistoryQuery {
            limit: 3,
            offset: 0,
            beatmap_md5: Some(&checksum),
        })?;
        assert_eq!(
            page.items
                .iter()
                .map(|item| item.score_identity.as_deref())
                .collect::<Vec<_>>(),
            [Some("stable:0:43"), Some("stable:0:42"), None]
        );
        assert_eq!(page.items[2].replay_digest, legacy.digest);
        assert!(page.items.iter().all(|item| item.has_replay_file));
        assert_eq!(
            store.replays_by_identities(&["stable:0:42".into()])?.len(),
            1
        );
        let payload = serde_json::to_string(&page)?;
        assert!(!payload.contains(exports.to_str().unwrap()));

        // Replacing an indexed path does not authorize reading the replacement as that replay.
        fs::write(&alias, export(20_200_101, 77, 3, 5))?;
        assert!(store.replay_path(&metadata.digest, &sources)?.is_none());
        assert_eq!(scan_once(&sources, &database)?.inserted, 1);
        assert!(store.contains_replay(&metadata.digest)?);

        Ok(())
    }

    #[test]
    fn migrates_legacy_score_metadata_idempotently_without_deep_stats() -> Result<()> {
        let temp = TempDir::new()?;
        let history = temp.path().join("score-history.json");
        let database = temp.path().join("replays.sqlite");
        let raw = json!([
            {
                "id": 77,
                "beatmap_md5": CHECKSUM,
                "created_at": "2026-01-01T10:00:00+02:00",
                "rank": "S",
                "cache_key": "/private/osu/exports/file.osr",
                "deep_stats": {"ur": 99.3}
            },
            {
                "id": 78,
                "beatmap_md5": CHECKSUM,
                "created_at": "2026-01-01T09:00:00Z",
                "rank": "A"
            }
        ]);
        fs::write(&history, serde_json::to_vec(&raw)?)?;
        let mut store = Store::open(&database)?;
        assert_eq!(store.migrate_legacy_scores(&history)?, 2);
        assert_eq!(Store::open(&database)?.migrate_legacy_scores(&history)?, 0);
        let items = store.score_history(2, 0)?;
        assert_eq!(items[0]["id"], 78);
        assert_eq!(items[1]["id"], 77);
        assert!(items[1].get("deep_stats").is_none());
        assert!(items[1].get("cache_key").is_none());
        assert_eq!(items[1]["history_source"], "legacy_nitro");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(history)?)?,
            raw
        );
        Ok(())
    }

    #[tokio::test]
    async fn watches_and_recovers_files_after_startup_and_restart() -> Result<()> {
        let temp = TempDir::new()?;
        let sources = sources(&temp)?;
        let exports = sources.exports.as_deref().unwrap();
        let database = temp.path().join("watched.sqlite");
        let first = exports.join("existing.osr");
        fs::write(&first, export(20_200_101, 42, 1, 1))?;

        let cancellation = CancellationToken::new();
        let watcher = tokio::spawn(watch(
            sources.clone(),
            database.clone(),
            cancellation.clone(),
        ));
        let _cancel_on_error = cancellation.clone().drop_guard();
        wait_for_rows(&database, 1).await?;

        let partial = exports.join("another.OSR");
        let data = export(20_200_101, 43, 2, 1);
        fs::write(&partial, &data[..data.len() - 4])?;
        time::sleep(SETTLE_DELAY + Duration::from_millis(100)).await;
        fs::write(&partial, &data)?;
        wait_for_rows(&database, 2).await?;

        // Test a directory move and replacement, and an export atomically renamed into it.
        fs::rename(exports, temp.path().join("renamed"))?;
        fs::create_dir(exports)?;
        let incoming = exports.join("incoming");
        fs::write(&incoming, export(20_200_101, 44, 3, 1))?;
        fs::rename(&incoming, exports.join("new.osr"))?;
        wait_for_rows(&database, 3).await?;

        cancellation.cancel();
        time::timeout(Duration::from_secs(8), watcher).await???;
        fs::write(exports.join("offline.osr"), export(20_200_101, 45, 4, 1))?;
        let cancellation = CancellationToken::new();
        let watcher = tokio::spawn(watch(sources, database.clone(), cancellation.clone()));
        let _cancel_on_error = cancellation.clone().drop_guard();
        wait_for_rows(&database, 4).await?;
        cancellation.cancel();
        time::timeout(Duration::from_secs(8), watcher).await???;
        Ok(())
    }

    #[test]
    fn stores_versioned_metrics_by_exact_map_and_verified_export() -> Result<()> {
        let temp = TempDir::new()?;
        let sources = sources(&temp)?;
        let exports = sources.exports.as_deref().unwrap();
        let db = temp.path().join("metrics.sqlite");
        let first = exports.join("first.osr");
        fs::write(&first, export(20_200_101, 42, 0, 1))?;
        let original = replay::read_metadata(&first)?;
        scan_once(&sources, &db)?;

        let alias = exports.join("alias.osr");
        fs::write(&alias, export(20_200_101, 42, 0, 2))?;
        let second = exports.join("second.osr");
        fs::write(&second, export(20_200_101, 43, 10_000_000, 1))?;
        scan_once(&sources, &db)?;
        let alternative = replay::read_metadata(&alias)?;
        let later = replay::read_metadata(&second)?;
        let store = Store::open_for_write(&db)?;
        let pending = store.pending_replay_digests(&sources, 1, None, None)?;
        assert_eq!(pending[0].replay_digest, later.digest);
        let older = store.pending_replay_digests(&sources, 1, Some(pending[0].rowid), None)?;
        assert_eq!(older[0].replay_digest, original.digest);
        let newer = store.pending_replay_digests(&sources, 2, None, Some(older[0].rowid))?;
        assert_eq!(newer.len(), 1);
        assert_eq!(newer[0].replay_digest, later.digest);
        assert!(
            store
                .pending_replay_digests(&Sources::default(), 1, None, None)?
                .is_empty()
        );
        let ids = [original.digest.clone(), original.digest.clone()];
        let metrics = serde_json::from_value::<crate::analytics::ReplayTrendMetrics>(json!({
            "beatmap_md5": CHECKSUM,
            "staged_estimated_ur": 94.0,
            "native_pp": 215.0,
            "chokes": [{"start_ms": 1500, "end_ms": 2345}]
        }))?;
        assert!(store.read_replay_metrics(&ids)?.is_empty());
        assert!(
            store
                .write_replay_metrics(&original.digest, &"1".repeat(64), &metrics)
                .is_err()
        );
        let mut wrong_map = metrics.clone();
        wrong_map.beatmap_md5 = "1".repeat(32);
        assert!(
            store
                .write_replay_metrics(&original.digest, &alternative.digest, &wrong_map)
                .is_err()
        );
        assert!(store.write_replay_metrics(&original.digest, &alternative.digest, &metrics)?);
        assert!(!store.write_replay_metrics(&original.digest, &alternative.digest, &metrics)?);

        fs::remove_file(first)?;
        fs::remove_file(alias)?;
        scan_once(&sources, &db)?;
        assert!(store.replay_path(&original.digest, &sources)?.is_none());
        let cached = store.read_replay_metrics(&ids)?;
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].file_digest, alternative.digest);
        assert_eq!(cached[0].metrics.staged_estimated_ur, Some(94.0));
        let page = store.history(HistoryQuery {
            limit: 2,
            offset: 0,
            beatmap_md5: None,
        })?;
        let completed = page
            .items
            .iter()
            .find(|row| row.replay_digest == original.digest)
            .unwrap();
        assert!(completed.has_saved_metrics);
        assert!(!completed.has_replay_file);

        let utc_page = store.trend_history_between(
            20,
            0,
            Some(CHECKSUM),
            Some("1970-01-01T01:00:00+01:00"),
            Some("1970-01-01T00:00:01Z"),
        )?;
        assert_eq!(utc_page.len(), 1);
        assert_eq!(utc_page[0].digest, original.digest);
        assert_eq!(store.trend_history(20, None)?.len(), 2);

        rusqlite::Connection::open(&db)?.execute(
            "UPDATE replay_trend_metrics SET model_version = model_version + 1",
            [],
        )?;
        assert!(store.read_replay_metrics(&ids)?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn discovers_late_exports_and_notifies_only_after_writing() -> Result<()> {
        let temp = TempDir::new()?;
        let root = temp.path().canonicalize()?;
        let exports = root.join("osu/exports");
        let database = root.join("watched.sqlite");
        let sources = Sources {
            exports: Some(exports.clone()),
            stable_replays: None,
        };
        let cancellation = CancellationToken::new();
        let _cancel_on_error = cancellation.clone().drop_guard();
        let (notice, mut revision) = tokio::sync::watch::channel(0_u64);
        let (jobs, mut queued) = mpsc::channel(2);
        let live = tokio::spawn(watch_with_notices(
            sources.clone(),
            database.clone(),
            cancellation.clone(),
            Some(notice),
            Some(jobs),
        ));
        wait_for_rows(&database, 0).await?;
        assert!(!exports.exists());

        fs::create_dir_all(&exports)?;
        let replay = exports.join("new.osr");
        let bytes = export(20_200_101, 42, 0, 1);
        fs::write(&replay, &bytes)?;
        time::timeout(Duration::from_secs(10), revision.changed()).await??;
        let digest = time::timeout(Duration::from_secs(5), queued.recv())
            .await?
            .context("no deferred job was queued")?;
        let store = Store::open_read_only(&database)?;
        assert!(store.contains_replay(&digest)?);
        assert_eq!(fs::read(&replay)?, bytes);
        fs::remove_file(replay)?;
        time::timeout(Duration::from_secs(5), revision.changed()).await??;
        assert!(store.contains_replay(&digest)?);
        assert!(store.replay_path(&digest, &sources)?.is_none());
        assert!(queued.try_recv().is_err());

        cancellation.cancel();
        time::timeout(Duration::from_secs(8), live).await???;
        Ok(())
    }

    async fn wait_for_rows(database: &Path, expected: usize) -> Result<()> {
        time::timeout(Duration::from_secs(15), async {
            loop {
                if let Ok(store) = Store::open_read_only(database)
                    && let Ok(page) = store.history(HistoryQuery {
                        limit: 20,
                        offset: 0,
                        beatmap_md5: None,
                    })
                    && page.items.len() == expected
                {
                    return;
                }
                time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .with_context(|| format!("wait for {expected} replay records"))
    }
}
