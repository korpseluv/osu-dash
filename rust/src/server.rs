use std::{
    collections::BTreeMap,
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Path as RoutePath, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header, uri::Authority},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::get,
};
use futures_util::stream;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::json;
use tokio::{
    fs,
    io::{AsyncReadExt, BufReader},
    net::TcpListener,
    sync::{Semaphore, watch},
};
use tokio_util::sync::CancellationToken;

use crate::{
    ChangedReplay, IndexedReplay, ReplayAnalysis, ReplayReport, analytics,
    ingest::Sources,
    storage::{HistoryQuery, Store},
};

const MAX_REPORT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_HISTORY_LIMIT: usize = 100;
const MAX_PROGRESS_LIMIT: usize = 1_000;
const MAX_HISTORY_OFFSET: usize = 100_000;
const LOOPBACK_FORBIDDEN: &str = "The dashboard is available on this machine only.";

include!(concat!(env!("OUT_DIR"), "/frontend.rs"));

#[derive(Clone)]
struct Assets {
    root: Option<PathBuf>,
    embedded: bool,
}

impl Assets {
    fn new(root: Option<PathBuf>) -> Result<Self> {
        if let Some(path) = root {
            let root = path
                .canonicalize()
                .with_context(|| format!("open the dashboard assets at {}", path.display()))?;
            ensure!(
                root.join("index.html").is_file(),
                "dashboard asset directory must contain index.html"
            );
            return Ok(Self {
                root: Some(root),
                embedded: false,
            });
        }
        if embedded_asset("index.html").is_some() {
            return Ok(Self {
                root: None,
                embedded: true,
            });
        }
        let root = [".output/public", "../.output/public"]
            .into_iter()
            .map(Path::new)
            .find(|path| path.join("index.html").is_file())
            .map(Path::canonicalize)
            .transpose()?;
        Ok(Self {
            root,
            embedded: false,
        })
    }

    async fn get(&self, name: &str) -> Option<Body> {
        if self.embedded {
            return embedded_asset(name).map(Body::from);
        }
        let root = self.root.as_ref()?;
        let path = fs::canonicalize(root.join(name)).await.ok()?;
        if !path.starts_with(root) || !fs::metadata(&path).await.ok()?.is_file() {
            return None;
        }
        fs::read(&path).await.ok().map(Body::from)
    }
}

struct LocalState {
    assets: Assets,
    report: Option<PathBuf>,
    report_slots: Semaphore,
}

struct ReplayState {
    database: PathBuf,
    cache_dir: PathBuf,
    sources: Sources,
    analyzer: ReplayAnalysis,
    history_slots: Arc<Semaphore>,
    analysis_slot: Arc<Semaphore>,
    event_slots: Arc<Semaphore>,
    updates: ReplayUpdates,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum DeferredPhase {
    Disabled,
    Idle,
    WaitingForOsu,
    ProcessCheckUnavailable,
    Analyzing,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
struct DeferredStatus {
    enabled: bool,
    phase: DeferredPhase,
    queued: usize,
    analyzed: u64,
    unavailable: u64,
}

impl DeferredStatus {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            phase: if enabled {
                DeferredPhase::Idle
            } else {
                DeferredPhase::Disabled
            },
            queued: 0,
            analyzed: 0,
            unavailable: 0,
        }
    }
}

#[derive(Clone)]
pub struct ReplayUpdates {
    replays: watch::Sender<u64>,
    metrics: watch::Sender<u64>,
    deferred: watch::Sender<(u64, DeferredStatus)>,
    shutdown: CancellationToken,
}

impl ReplayUpdates {
    pub fn new(shutdown: CancellationToken, deferred_enabled: bool) -> Self {
        Self {
            replays: watch::Sender::new(0),
            metrics: watch::Sender::new(0),
            deferred: watch::Sender::new((0, DeferredStatus::new(deferred_enabled))),
            shutdown,
        }
    }

    pub fn ingestion_notices(&self) -> watch::Sender<u64> {
        self.replays.clone()
    }

    fn metrics_updated(&self) {
        self.metrics
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    fn deferred_updated(&self, status: DeferredStatus) {
        self.deferred.send_if_modified(|(revision, last)| {
            if *last == status {
                return false;
            }
            *revision = revision.wrapping_add(1);
            *last = status;
            true
        });
    }
}

#[derive(Clone)]
pub struct ReplayService {
    state: Arc<ReplayState>,
}

impl ReplayService {
    pub fn new(
        database: PathBuf,
        cache_dir: PathBuf,
        sources: Sources,
        analyzer: ReplayAnalysis,
        updates: ReplayUpdates,
    ) -> Self {
        let state = Arc::new(ReplayState {
            database,
            cache_dir,
            sources,
            analyzer,
            history_slots: Arc::new(Semaphore::new(2)),
            analysis_slot: Arc::new(Semaphore::new(1)),
            event_slots: Arc::new(Semaphore::new(8)),
            updates,
        });
        Self { state }
    }

    pub fn routes(&self) -> Router {
        Router::new()
            .route("/api/replays", get(replay_history))
            .route("/api/replays/progress", get(replay_progress))
            .route("/api/replays/events", get(replay_events))
            .route("/api/replays/deferred", get(deferred_status))
            .route("/api/replays/{digest}/analysis", get(indexed_analysis))
            .route("/api/score-history", get(score_history))
            .with_state(self.state.clone())
    }

    pub async fn run_deferred(&self, osu_process: Option<String>) {
        const PAGE_SIZE: usize = 64;

        let state = &self.state;
        let shutdown = &state.updates.shutdown;
        let mut notices = state.updates.replays.subscribe();
        let process = osu_process.map(Arc::<str>::from);
        let mut status = DeferredStatus::new(true);
        let mut highwater = None;
        loop {
            let mut cursor = None;
            let mut newest_rowid = highwater;
            loop {
                if shutdown.is_cancelled() {
                    return;
                }
                let state = state.clone();
                let result = tokio::task::spawn_blocking(move || {
                    Store::open_read_only(&state.database)?.pending_replay_digests(
                        &state.sources,
                        PAGE_SIZE,
                        cursor,
                        highwater,
                    )
                })
                .await;
                let pending = match result {
                    Ok(Ok(pending)) => pending,
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "Could not read the deferred replay queue");
                        break;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Could not join deferred replay lookup");
                        break;
                    }
                };
                if cursor.is_none()
                    && let Some(first) = pending.first()
                {
                    newest_rowid = Some(first.rowid);
                }
                cursor = pending.last().map(|last| last.rowid);
                for (offset, item) in pending.iter().enumerate() {
                    status.queued = pending.len() - offset;
                    if !self
                        .process_deferred(item.replay_digest.clone(), process.clone(), &mut status)
                        .await
                    {
                        return;
                    }
                }
                if pending.len() < PAGE_SIZE {
                    highwater = newest_rowid;
                    break;
                }
            }

            status.phase = DeferredPhase::Idle;
            status.queued = 0;
            state.updates.deferred_updated(status);
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                result = notices.changed() => if result.is_err() { return; },
            }
        }
    }

    async fn process_deferred(
        &self,
        digest: String,
        osu_process: Option<Arc<str>>,
        status: &mut DeferredStatus,
    ) -> bool {
        let state = &self.state;
        let shutdown = &state.updates.shutdown;
        loop {
            let slot = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return false,
                slot = state.analysis_slot.clone().acquire_owned() => match slot {
                    Ok(slot) => slot,
                    Err(_) => return false,
                }
            };
            let process = osu_process.clone();
            let running = tokio::task::spawn_blocking(move || osu_is_running(process.as_deref()))
                .await
                .ok()
                .flatten();
            if shutdown.is_cancelled() {
                return false;
            }
            status.phase = match running {
                Some(true) => DeferredPhase::WaitingForOsu,
                None => DeferredPhase::ProcessCheckUnavailable,
                Some(false) => DeferredPhase::Analyzing,
            };
            state.updates.deferred_updated(*status);
            if running == Some(false) {
                let state = state.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    analyze_attempt(&state, &digest)
                })
                .await;
                if matches!(outcome, Ok(Ok(report)) if report.data["metrics_persisted"] == true) {
                    status.analyzed = status.analyzed.saturating_add(1);
                } else {
                    status.unavailable = status.unavailable.saturating_add(1);
                }
                return true;
            }
            drop(slot);
            tokio::select! {
                _ = shutdown.cancelled() => return false,
                _ = tokio::time::sleep(Duration::from_secs(8)) => {},
            }
        }
    }
}

fn osu_is_running(configured: Option<&str>) -> Option<bool> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let mut system = System::new().ok()?;
    let available = system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
    );
    (available > 0).then(|| {
        system.processes().values().any(|process| {
            std::iter::once(process.name())
                .chain(process.exe().and_then(Path::file_name))
                .filter_map(|name| name.to_str())
                .any(|name| is_osu_process(name, configured))
        })
    })
}

fn is_osu_process(name: &str, configured: Option<&str>) -> bool {
    if configured.is_some_and(|configured| name.eq_ignore_ascii_case(configured)) {
        return true;
    }
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "osu" | "osu!" | "osu.exe" | "osu!.exe" | "osu.appimage"
    ) || name.starts_with("osu-lazer")
}

async fn deferred_status(State(state): State<Arc<ReplayState>>) -> Json<DeferredStatus> {
    Json(state.updates.deferred.borrow().1)
}

async fn replay_events(State(state): State<Arc<ReplayState>>) -> Response {
    let Ok(slot) = state.event_slots.clone().try_acquire_owned() else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Too many replay event connections",
        );
    };
    let replays = state.updates.replays.subscribe();
    let metrics = state.updates.metrics.subscribe();
    let deferred = state.updates.deferred.subscribe();
    let shutdown = state.updates.shutdown.clone();
    let events = stream::unfold(
        (replays, metrics, deferred, shutdown, slot, true),
        |(mut replays, mut metrics, mut deferred, shutdown, slot, initial)| async move {
            if shutdown.is_cancelled() {
                return None;
            }
            if !initial {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return None,
                    result = replays.changed() => if result.is_err() { return None; },
                    result = metrics.changed() => if result.is_err() { return None; },
                    result = deferred.changed() => if result.is_err() { return None; },
                }
            }
            let replays_revision = *replays.borrow_and_update();
            let metrics_revision = *metrics.borrow_and_update();
            let (deferred_revision, deferred_status) = *deferred.borrow_and_update();
            let revision = replays_revision
                .wrapping_add(metrics_revision)
                .wrapping_add(deferred_revision);
            let event = Event::default()
                .event("revision")
                .id(revision.to_string())
                .data(
                    json!({
                            "revision": revision,
                            "replays_revision": replays_revision,
                            "metrics_revision": metrics_revision,
                    "deferred_revision": deferred_revision,
                    "deferred_status": deferred_status,
                        })
                    .to_string(),
                );
            Some((
                Ok::<_, Infallible>(event),
                (replays, metrics, deferred, shutdown, slot, false),
            ))
        },
    );
    Sse::new(events)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(30)))
        .into_response()
}

/// Serve a static dashboard and merge any additional local API routes.
pub async fn serve(
    bind: SocketAddr,
    frontend: Option<PathBuf>,
    report: Option<PathBuf>,
    additional_routes: Router,
    shutdown: CancellationToken,
) -> Result<()> {
    ensure!(bind.ip().is_loopback(), "bind address must be loopback");
    let assets = Assets::new(frontend)?;
    let listener = TcpListener::bind(bind)
        .await
        .context("bind local dashboard")?;
    let address = listener.local_addr()?;
    let router = router(assets, report, additional_routes, address.port());
    tracing::info!(%address, "Dashboard ready");
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.cancelled_owned())
    .await
    .context("serve local dashboard")
}

fn router(assets: Assets, report: Option<PathBuf>, routes: Router, port: u16) -> Router {
    Router::new()
        .route("/api/health", get(|| async { "ok" }))
        .route("/api/replay-analysis", get(replay_report))
        .fallback(get(static_asset))
        .with_state(Arc::new(LocalState {
            assets,
            report,
            report_slots: Semaphore::new(1),
        }))
        .merge(routes)
        .layer(middleware::from_fn(move |peer, request, next| {
            guard(peer, request, next, port)
        }))
}

async fn guard(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
    port: u16,
) -> Response {
    if !peer.ip().is_loopback()
        || !allows_request(request.headers(), port)
        || request.uri().authority().is_some_and(|authority| {
            request.uri().scheme_str() != Some("http")
                || !request
                    .headers()
                    .get(header::HOST)
                    .and_then(|host| host.to_str().ok())
                    .is_some_and(|host| host.eq_ignore_ascii_case(authority.as_str()))
        })
    {
        return (StatusCode::FORBIDDEN, LOOPBACK_FORBIDDEN).into_response();
    }
    let api_request = request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    if api_request {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn allows_request(headers: &HeaderMap, port: u16) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host) = hosts
        .next()
        .and_then(|host| host.to_str().ok())
        .and_then(|host| host.parse::<Authority>().ok())
    else {
        return false;
    };
    let host_name = host.host();
    let valid_port = match host.as_str().strip_prefix(host_name) {
        Some("") => true,
        Some(suffix) => {
            suffix
                .strip_prefix(':')
                .and_then(|value| value.parse::<u16>().ok())
                == Some(port)
        }
        None => false,
    };
    let address = host_name
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host_name);
    if hosts.next().is_some()
        || !(host_name.eq_ignore_ascii_case("localhost")
            || address
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback()))
        || !valid_port
        || [
            "forwarded",
            "x-forwarded-for",
            "x-forwarded-host",
            "x-forwarded-proto",
            "x-real-ip",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return false;
    }
    let mut fetch_sites = headers.get_all("sec-fetch-site").iter();
    if fetch_sites
        .next()
        .is_some_and(|value| value != "same-origin" && value != "none")
        || fetch_sites.next().is_some()
    {
        return false;
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    origins.next().is_none_or(|origin| {
        origins.next().is_none()
            && origin
                .to_str()
                .ok()
                .is_some_and(|origin| origin.eq_ignore_ascii_case(&format!("http://{host}")))
    })
}

async fn replay_report(State(state): State<Arc<LocalState>>) -> Response {
    let Some(path) = state.report.as_deref() else {
        return (StatusCode::NOT_FOUND, "No local replay report configured").into_response();
    };
    let Ok(metadata) = fs::metadata(path).await else {
        return (StatusCode::NOT_FOUND, "Local replay report unavailable").into_response();
    };
    if !metadata.is_file() || metadata.len() > MAX_REPORT_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Invalid or oversized replay report",
        )
            .into_response();
    }
    let Ok(_slot) = state.report_slots.try_acquire() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "Replay report is busy");
    };
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let Ok(file) = options.open(path).await else {
        return (StatusCode::NOT_FOUND, "Local replay report unavailable").into_response();
    };
    let Ok(before) = file.metadata().await else {
        return (StatusCode::NOT_FOUND, "Local replay report unavailable").into_response();
    };
    if !before.is_file() || before.len() > MAX_REPORT_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Invalid or oversized replay report",
        )
            .into_response();
    }
    let mut bytes = Vec::new();
    let mut reader = BufReader::new(file).take(MAX_REPORT_BYTES + 1);
    if reader.read_to_end(&mut bytes).await.is_err() {
        return (StatusCode::NOT_FOUND, "Local replay report unavailable").into_response();
    }
    let after = reader.into_inner().into_inner().metadata().await;
    if bytes.len() as u64 != before.len()
        || after
            .ok()
            .is_none_or(|after| after.modified().ok() != before.modified().ok())
    {
        return (
            StatusCode::CONFLICT,
            "Local replay report changed while reading",
        )
            .into_response();
    }
    if serde_json::from_slice::<&serde_json::value::RawValue>(&bytes).is_err() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid local replay report JSON",
        )
            .into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
struct HistoryParams {
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
    beatmap_md5: Option<String>,
}

impl HistoryParams {
    fn validate(self, default_limit: usize) -> Option<(usize, usize, Option<String>)> {
        let limit = self.limit.unwrap_or(default_limit);
        if !(1..=MAX_HISTORY_LIMIT).contains(&limit)
            || self.offset > MAX_HISTORY_OFFSET
            || self
                .beatmap_md5
                .as_deref()
                .is_some_and(|digest| !valid_digest(digest, 32))
        {
            return None;
        }
        Some((
            limit,
            self.offset,
            self.beatmap_md5.map(|digest| digest.to_ascii_lowercase()),
        ))
    }
}

async fn replay_history(
    State(state): State<Arc<ReplayState>>,
    Query(params): Query<HistoryParams>,
) -> Response {
    let Some((limit, offset, beatmap_md5)) = params.validate(50) else {
        return api_error(StatusCode::BAD_REQUEST, "Invalid replay history filters");
    };
    read_history(state, move |store| {
        store.history(HistoryQuery {
            limit,
            offset,
            beatmap_md5: beatmap_md5.as_deref(),
        })
    })
    .await
}

async fn replay_progress(
    State(state): State<Arc<ReplayState>>,
    Query(params): Query<ProgressParams>,
) -> Response {
    let limit = params.limit.unwrap_or(MAX_PROGRESS_LIMIT);
    if !(1..=MAX_PROGRESS_LIMIT).contains(&limit)
        || params
            .beatmap_md5
            .as_deref()
            .is_some_and(|digest| !valid_digest(digest, 32))
        || !valid_progress_range(params.from.as_deref(), params.until.as_deref())
    {
        return api_error(StatusCode::BAD_REQUEST, "Invalid replay progress filters");
    }
    read_history(state, move |store| {
        let replays = store.trend_history_between(
            limit,
            0,
            params.beatmap_md5.as_deref(),
            params.from.as_deref(),
            params.until.as_deref(),
        )?;
        let digests: Vec<_> = replays.iter().map(|replay| replay.digest.clone()).collect();
        let metrics = store.read_replay_metrics(&digests)?;
        let metrics: BTreeMap<_, _> = metrics
            .into_iter()
            .map(|row| (row.replay_digest, row.metrics))
            .collect();
        let mut summary = analytics::longitudinal_with_metrics(&replays, &metrics);
        summary["sample_limit"] = json!(limit);
        summary["sample_at_limit"] = json!(replays.len() == limit);
        Ok(summary)
    })
    .await
}

#[derive(Deserialize)]
struct ProgressParams {
    limit: Option<usize>,
    beatmap_md5: Option<String>,
    from: Option<String>,
    until: Option<String>,
}

fn valid_progress_range(from: Option<&str>, until: Option<&str>) -> bool {
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    let parse = |value: &str| OffsetDateTime::parse(value, &Rfc3339);
    match (from.map(parse).transpose(), until.map(parse).transpose()) {
        (Ok(Some(from)), Ok(Some(until))) => from < until,
        (Ok(_), Ok(_)) => true,
        _ => false,
    }
}

async fn score_history(
    State(state): State<Arc<ReplayState>>,
    Query(params): Query<HistoryParams>,
) -> Response {
    let Some((limit, offset, None)) = params.validate(50) else {
        return api_error(StatusCode::BAD_REQUEST, "Invalid score history filters");
    };
    read_history(state, move |store| {
        let items = store.score_history(limit, offset)?;
        Ok(json!({ "items": items, "limit": limit, "offset": offset }))
    })
    .await
}

async fn read_history<T>(
    state: Arc<ReplayState>,
    read: impl FnOnce(Store) -> Result<T> + Send + 'static,
) -> Response
where
    T: serde::Serialize + Send + 'static,
{
    let Ok(slot) = state.history_slots.clone().try_acquire_owned() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "Replay history is busy");
    };
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let data = read(Store::open_read_only(&state.database)?)?;
        json_response(&data)
    })
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => backend_error(error),
        Err(error) => backend_error(error.into()),
    }
}

async fn indexed_analysis(
    State(state): State<Arc<ReplayState>>,
    RoutePath(digest): RoutePath<String>,
) -> Response {
    if !valid_digest(&digest, 64) {
        return api_error(StatusCode::BAD_REQUEST, "Invalid replay digest");
    }
    let Ok(slot) = state.analysis_slot.clone().try_acquire_owned() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "Replay analysis is busy");
    };
    let digest = digest.to_ascii_lowercase();
    match tokio::task::spawn_blocking(move || -> Result<Response> {
        let _slot = slot;
        match analyze_attempt(&state, &digest) {
            Ok(report) => json_response(&report),
            Err(error) => Ok(error.into_response()),
        }
    })
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => backend_error(error),
        Err(error) => backend_error(error.into()),
    }
}

enum AnalysisError {
    Missing,
    Unavailable,
    Unreadable,
    Backend(anyhow::Error),
}

impl IntoResponse for AnalysisError {
    fn into_response(self) -> Response {
        match self {
            Self::Missing => api_error(StatusCode::NOT_FOUND, "Replay attempt was not found"),
            Self::Unavailable => api_error(
                StatusCode::CONFLICT,
                "The indexed replay file is unavailable or changed",
            ),
            Self::Unreadable => api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The replay could not be analyzed",
            ),
            Self::Backend(error) => backend_error(error),
        }
    }
}

fn analyze_attempt(state: &ReplayState, digest: &str) -> Result<ReplayReport, AnalysisError> {
    let store = Store::open_for_write(&state.database).map_err(AnalysisError::Backend)?;
    let Some(location) = store
        .replay_path(digest, &state.sources)
        .map_err(AnalysisError::Backend)?
    else {
        return Err(
            if store
                .contains_replay(digest)
                .map_err(AnalysisError::Backend)?
            {
                AnalysisError::Unavailable
            } else {
                AnalysisError::Missing
            },
        );
    };
    let indexed = IndexedReplay {
        replay_digest: digest,
        file_digest: &location.file_digest,
        cache_dir: &state.cache_dir,
        store: &store,
    };
    let mut report = state
        .analyzer
        .analyze_indexed(&location.path, indexed)
        .map_err(|error| {
            if error.is::<ChangedReplay>() {
                AnalysisError::Unavailable
            } else {
                tracing::debug!(%error, "Replay analysis could not decode the indexed file");
                AnalysisError::Unreadable
            }
        })?;
    let persisted =
        analytics::ReplayTrendMetrics::from_report(&report.data).is_some_and(|metrics| match store
            .write_replay_metrics(digest, &location.file_digest, &metrics)
        {
            Ok(changed) => {
                if changed {
                    state.updates.metrics_updated();
                }
                true
            }
            Err(error) => {
                tracing::warn!(%error, "Could not cache progress metrics");
                false
            }
        });
    report.data["metrics_persisted"] = json!(persisted);
    Ok(report)
}

fn valid_digest(digest: &str, length: usize) -> bool {
    digest.len() == length && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn json_response(data: &impl serde::Serialize) -> Result<Response> {
    let bytes = serde_json::to_vec(data)?;
    Ok((
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        bytes,
    )
        .into_response())
}

fn api_error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn backend_error(error: anyhow::Error) -> Response {
    tracing::warn!(%error, "Local replay data unavailable");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Local replay data is unavailable",
    )
}

async fn static_asset(State(state): State<Arc<LocalState>>, uri: Uri) -> Response {
    let Ok(path) = percent_decode_str(uri.path()).decode_utf8() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let name = path.trim_start_matches('/');
    if name == "api"
        || name.starts_with("api/")
        || name.split('/').any(|part| {
            part.starts_with('.')
                || part.contains(['\\', ':'])
                || part.chars().any(char::is_control)
        })
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let file = if name.is_empty() { "index.html" } else { name };
    if let Some(body) = state.assets.get(file).await {
        return asset_response(file, body);
    }
    if !name
        .rsplit('/')
        .next()
        .is_some_and(|part| part.contains('.'))
        && let Some(body) = state.assets.get("index.html").await
    {
        return asset_response("index.html", body);
    }
    if name.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Dashboard assets unavailable. Build the Nuxt frontend or pass --frontend-dir.",
        )
            .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

fn asset_response(name: &str, body: Body) -> Response {
    let content_type = mime_guess::from_path(name).first_or_octet_stream();
    let cache = if name.starts_with("_nuxt/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, content_type.essence_str()),
            (header::CACHE_CONTROL, cache),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, extract::connect_info::MockConnectInfo};
    use futures_util::StreamExt;
    use tower::ServiceExt;

    fn headers(host: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(host));
        headers
    }

    #[test]
    fn rejects_dns_rebinding_proxy_headers_and_cross_origin() {
        for host in ["localhost", "127.0.0.1:3000", "[::1]:3000"] {
            assert!(allows_request(&headers(host), 3000), "{host}");
        }
        for host in [
            "malicious.example:3000",
            "user@localhost:3000",
            "localhost:1000",
            "localhost:",
            "localhost:abc",
        ] {
            assert!(!allows_request(&headers(host), 3000), "{host}");
        }
        let mut good = headers("localhost:3000");
        good.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:3000"),
        );
        assert!(allows_request(&good, 3000));
        good.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://malicious.example"),
        );
        assert!(!allows_request(&good, 3000));
        good.remove(header::ORIGIN);
        good.insert("sec-fetch-site", HeaderValue::from_static("same-site"));
        assert!(!allows_request(&good, 3000));
        good.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(allows_request(&good, 3000));
        good.insert("x-forwarded-for", HeaderValue::from_static("127.0.0.1"));
        assert!(!allows_request(&good, 3000));
    }

    #[tokio::test]
    async fn serves_dashboard_and_only_the_configured_report() {
        let files = tempfile::tempdir().unwrap();
        std::fs::write(files.path().join("index.html"), "osu!dash").unwrap();
        let report = files.path().join("report.json");
        std::fs::write(&report, r#"{"example":1}"#).unwrap();
        let app = router(
            Assets::new(Some(files.path().into())).unwrap(),
            Some(report),
            Router::new(),
            3000,
        )
        .layer(MockConnectInfo(
            "127.0.0.1:12300".parse::<SocketAddr>().unwrap(),
        ));
        for (path, status, expected) in [
            ("/", StatusCode::OK, "osu!dash"),
            ("/api/replay-analysis", StatusCode::OK, r#"{"example":1}"#),
            ("/api/missing", StatusCode::NOT_FOUND, ""),
            ("/%2e%2e/Cargo.toml", StatusCode::NOT_FOUND, ""),
        ] {
            let request = Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1:3000")
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status, "{path}");
            let body = to_bytes(response.into_body(), 100).await.unwrap();
            assert_eq!(body.as_ref(), expected.as_bytes(), "{path}");
        }
    }

    #[tokio::test]
    async fn local_history_routes_use_store_and_share_loopback_guard() {
        let files = tempfile::tempdir().unwrap();
        let database = files.path().join("replays.sqlite");
        Store::open(&database).unwrap();
        let shutdown = CancellationToken::new();
        let updates = ReplayUpdates::new(shutdown.clone(), false);
        let app = router(
            Assets::new(None).unwrap(),
            None,
            ReplayService::new(
                database,
                files.path().join("osu-api"),
                Sources::default(),
                ReplayAnalysis::new(crate::config::MapArgs {
                    beatmap: None,
                    songs: None,
                    lazer_files: None,
                    no_lazer_files: true,
                })
                .unwrap(),
                updates.clone(),
            )
            .routes(),
            3000,
        )
        .layer(MockConnectInfo(
            "127.0.0.1:12300".parse::<SocketAddr>().unwrap(),
        ));
        for (path, status) in [
            ("/api/replays?limit=1&offset=2", StatusCode::OK),
            ("/api/replays/progress", StatusCode::OK),
            ("/api/replays/deferred", StatusCode::OK),
            ("/api/score-history", StatusCode::OK),
            (
                "/api/replays/progress?from=2025-12-01",
                StatusCode::BAD_REQUEST,
            ),
            ("/api/replays?limit=101", StatusCode::BAD_REQUEST),
            ("/api/replays?beatmap_md5=bad", StatusCode::BAD_REQUEST),
            ("/api/replays/bad/analysis", StatusCode::BAD_REQUEST),
            (
                "/api/replays/0000000000000000000000000000000000000000000000000000000000000000/analysis",
                StatusCode::NOT_FOUND,
            ),
        ] {
            let request = Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1:3000")
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status, "{path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            if path == "/api/replays?limit=1&offset=2" {
                assert_eq!(value, json!({ "items": [], "limit": 1, "offset": 2 }));
            } else if path == "/api/replays/progress" {
                assert_eq!(value["sample_size"], 0);
                assert_eq!(value["sample_limit"], 1000);
            } else if !status.is_success() {
                assert!(value["error"].is_string());
            }
        }
        let request = Request::builder()
            .uri("http://evil.example:3000/api/replays")
            .header(header::HOST, "127.0.0.1:3000")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let request = Request::builder()
            .uri("/api/replays/events")
            .header(header::HOST, "127.0.0.1:3000")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let mut events = response.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(2), events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&first).contains("\"revision\":0"));
        updates.ingestion_notices().send_replace(3);
        updates.metrics_updated();
        let next = tokio::time::timeout(Duration::from_secs(2), events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let next = String::from_utf8_lossy(&next);
        assert!(next.contains("\"replays_revision\":3"));
        assert!(next.contains("\"metrics_revision\":1"));
        shutdown.cancel();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), events.next())
                .await
                .unwrap()
                .is_none()
        );
    }
}
