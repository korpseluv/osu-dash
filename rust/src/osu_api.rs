//! Optional osu! profile synchronization. Replay analysis stays local and independent.

use std::{
    collections::{HashMap, HashSet},
    env,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use reqwest::{Client, RequestBuilder, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{fs, sync::Mutex, time::Instant};

use crate::{
    replay::{FIRST_LAZER_VERSION, Metadata},
    storage::{HistoryItem, Store},
};

const API_VERSION: &str = "20220705";
const PROFILE_TTL: Duration = Duration::from_secs(10 * 60);
const RETRY_DELAY: Duration = Duration::from_secs(60);
const REQUEST_SPACING: Duration = Duration::from_millis(600);
const MAX_JSON: usize = 8 * 1024 * 1024;
const MAX_COVER: usize = 4 * 1024 * 1024;
const MAX_AVATAR: usize = 1024 * 1024;
const AVATAR_ROUTE: &str = "/api/avatar";
const MAX_RECENT_HISTORY: usize = 125;
const MAX_SECTION_ITEMS: usize = 100;

pub fn routes(cache_dir: PathBuf, database: Option<PathBuf>) -> Result<Router> {
    let target = configured_target();
    if let Some(target) = &target {
        ensure!(
            target.len() <= 128
                && !matches!(target.as_str(), "." | "..")
                && !target.chars().any(char::is_control),
            "invalid osu! target user"
        );
    }
    let online = env::var("OSUDASH_OSU_SYNC").as_deref() == Ok("1");
    let credentials = setting(&["OSUDASH_OSU_CLIENT_ID", "NUXT_OSU_CLIENT_ID"])
        .zip(setting(&[
            "OSUDASH_OSU_CLIENT_SECRET",
            "NUXT_OSU_CLIENT_SECRET",
        ]))
        .filter(|_| online && target.is_some())
        .map(|(id, secret)| Credentials { id, secret });
    let network = online
        .then(|| {
            Network::new(
                Url::parse("https://osu.ppy.sh/")?,
                Url::parse("https://assets.ppy.sh/")?,
                true,
                REQUEST_SPACING,
            )
        })
        .transpose()?;
    Ok(router(Arc::new(ApiState {
        cache_dir,
        database,
        target,
        credentials,
        network,
        profile: Mutex::default(),
        cover_request: Mutex::new(()),
        avatar_request: Mutex::new(()),
    })))
}

fn configured_target() -> Option<String> {
    setting(&[
        "OSUDASH_OSU_TARGET_USER",
        "NUXT_OSU_TARGET_USER",
        "NUXT_PUBLIC_OSU_TARGET_USER",
    ])
}

fn setting(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        let value = env::var(key).ok()?;
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

struct Credentials {
    id: String,
    secret: String,
}

struct ApiState {
    cache_dir: PathBuf,
    database: Option<PathBuf>,
    target: Option<String>,
    credentials: Option<Credentials>,
    network: Option<Network>,
    profile: Mutex<ProfileState>,
    cover_request: Mutex<()>,
    avatar_request: Mutex<()>,
}

fn router(state: Arc<ApiState>) -> Router {
    Router::new()
        .route("/api/user", get(user))
        .route("/api/cover", get(cover))
        .route(AVATAR_ROUTE, get(avatar))
        .with_state(state)
}

#[derive(Default)]
struct ProfileState {
    loaded: bool,
    cache: Option<Cache>,
    next_refresh: Option<Instant>,
    token: Option<Token>,
    error: Option<String>,
}

struct Token {
    value: String,
    valid_until: Instant,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Clone, Deserialize, Serialize)]
struct Cache {
    target: String,
    payload: Payload,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Payload {
    user: Option<User>,
    recent: Vec<Score>,
    best: Vec<Score>,
    pinned: Vec<Score>,
    firsts: Vec<Score>,
    most_played: Vec<MostPlayed>,
    activity: Vec<Activity>,
    errors: Vec<String>,
    last_updated: Option<u64>,
    source: Source,
}

impl Payload {
    fn with_source(mut self, source: Source) -> Self {
        self.source = source;
        if let Some(user) = &mut self.user {
            user.source = source;
        }
        self
    }

    fn scores(&self) -> impl Iterator<Item = &Score> {
        self.recent
            .iter()
            .chain(&self.best)
            .chain(&self.pinned)
            .chain(&self.firsts)
    }

    fn scores_mut(&mut self) -> impl Iterator<Item = &mut Score> {
        self.recent
            .iter_mut()
            .chain(&mut self.best)
            .chain(&mut self.pinned)
            .chain(&mut self.firsts)
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Live,
    Cached,
    #[default]
    Unavailable,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct User {
    id: u64,
    username: String,
    avatar: String,
    rank: Option<u64>,
    pp: Option<f64>,
    playcount: Option<u64>,
    country: String,
    online: bool,
    accuracy: Option<f64>,
    country_rank: Option<u64>,
    rank_history: Vec<u64>,
    grade_counts: Value,
    source: Source,
}

#[derive(Deserialize)]
struct ProfileResponse {
    id: u64,
    username: String,
    avatar_url: String,
    country_code: String,
    is_online: bool,
    #[serde(default)]
    statistics: Option<Statistics>,
    #[serde(default)]
    rank_history: Option<RankHistory>,
}

#[derive(Default, Deserialize)]
struct Statistics {
    global_rank: Option<u64>,
    pp: Option<f64>,
    play_count: Option<u64>,
    hit_accuracy: Option<f64>,
    country_rank: Option<u64>,
    grade_counts: Option<Value>,
}

#[derive(Deserialize)]
struct RankHistory {
    data: Vec<u64>,
}

impl From<ProfileResponse> for User {
    fn from(response: ProfileResponse) -> Self {
        let stats = response.statistics.unwrap_or_default();
        Self {
            id: response.id,
            username: response.username,
            avatar: response.avatar_url,
            rank: stats.global_rank,
            pp: stats.pp,
            playcount: stats.play_count,
            country: response.country_code,
            online: response.is_online,
            accuracy: stats.hit_accuracy,
            country_rank: stats.country_rank,
            rank_history: response
                .rank_history
                .map(|history| history.data)
                .unwrap_or_default(),
            grade_counts: stats.grade_counts.unwrap_or_else(|| serde_json::json!({})),
            source: Source::Live,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Score {
    id: u64,
    user_id: u64,
    ruleset_id: Option<u8>,
    legacy_score_id: Option<u64>,
    title: String,
    difficulty: String,
    rank: Option<String>,
    pp: Option<f64>,
    accuracy: Option<f64>,
    accuracy_ratio: Option<f64>,
    score: Option<u64>,
    total_score: Option<u64>,
    legacy_total_score: Option<u64>,
    classic_total_score: Option<u64>,
    total_score_without_mods: Option<u64>,
    max_combo: Option<u64>,
    passed: Option<bool>,
    is_perfect_combo: Option<bool>,
    legacy_perfect: Option<bool>,
    ranked: Option<bool>,
    has_replay: Option<bool>,
    started_at: Option<String>,
    ended_at: Option<String>,
    created_at: Option<String>,
    beatmap_md5: Option<String>,
    beatmap: Option<Beatmap>,
    beatmapset: Option<Beatmapset>,
    mods: Value,
    statistics: Value,
    maximum_statistics: Value,
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    replay_id: Option<String>,
}

#[derive(Deserialize)]
struct NativeScore {
    id: Option<u64>,
    user_id: u64,
    ruleset_id: Option<u8>,
    legacy_score_id: Option<u64>,
    rank: Option<String>,
    pp: Option<f64>,
    accuracy: Option<f64>,
    total_score: Option<u64>,
    legacy_total_score: Option<u64>,
    classic_total_score: Option<u64>,
    total_score_without_mods: Option<u64>,
    max_combo: Option<u64>,
    passed: Option<bool>,
    is_perfect_combo: Option<bool>,
    legacy_perfect: Option<bool>,
    ranked: Option<bool>,
    has_replay: Option<bool>,
    started_at: Option<String>,
    ended_at: Option<String>,
    beatmap_id: Option<u64>,
    beatmap: Option<Beatmap>,
    beatmapset: Option<Beatmapset>,
    #[serde(default)]
    mods: Value,
    #[serde(default)]
    statistics: Value,
    #[serde(default)]
    maximum_statistics: Value,
}

impl NativeScore {
    fn into_score(self, user_id: u64) -> Option<Score> {
        let id = self.id.filter(|id| *id != 0 && self.user_id == user_id)?;
        let title = self
            .beatmapset
            .as_ref()
            .and_then(|set| set.title.clone())
            .or_else(|| self.beatmap.as_ref().and_then(|map| map.title.clone()));
        let mut beatmap = self.beatmap.or_else(|| {
            self.beatmap_id.map(|id| Beatmap {
                id: Some(id),
                ..Beatmap::default()
            })
        });
        if let Some(beatmap) = &mut beatmap {
            beatmap.id = beatmap.id.or(self.beatmap_id);
            beatmap.title = beatmap.title.take().or_else(|| title.clone());
        }
        let accuracy_ratio = self.accuracy.filter(|value| (0.0..=1.0).contains(value));
        let accuracy = accuracy_ratio.map(|value| (value * 10_000.0).round() / 100.0);
        Some(Score {
            id,
            user_id: self.user_id,
            ruleset_id: self.ruleset_id,
            legacy_score_id: self.legacy_score_id,
            title: title.unwrap_or_else(|| "Unknown map".into()),
            difficulty: beatmap
                .as_ref()
                .and_then(|map| map.version.clone())
                .unwrap_or_else(|| "—".into()),
            rank: self.rank,
            pp: self.pp,
            accuracy,
            accuracy_ratio,
            score: self.total_score,
            total_score: self.total_score,
            legacy_total_score: self.legacy_total_score,
            classic_total_score: self.classic_total_score,
            total_score_without_mods: self.total_score_without_mods,
            max_combo: self.max_combo,
            passed: self.passed,
            is_perfect_combo: self.is_perfect_combo,
            legacy_perfect: self.legacy_perfect,
            ranked: self.ranked,
            has_replay: self.has_replay,
            started_at: self.started_at,
            created_at: self.ended_at.clone(),
            ended_at: self.ended_at,
            beatmap_md5: beatmap.as_ref().and_then(|map| map.checksum.clone()),
            beatmap,
            beatmapset: self.beatmapset,
            mods: self.mods,
            statistics: self.statistics,
            maximum_statistics: self.maximum_statistics,
            replay_id: None,
        })
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Beatmap {
    id: Option<u64>,
    checksum: Option<String>,
    title: Option<String>,
    version: Option<String>,
    difficulty_rating: Option<f64>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Beatmapset {
    id: Option<u64>,
    title: Option<String>,
    artist: Option<String>,
    creator: Option<String>,
    covers: Option<Value>,
}

#[derive(Clone, Deserialize, Serialize)]
struct MostPlayed {
    id: u64,
    title: String,
    difficulty: String,
    playcount: u64,
}

#[derive(Deserialize)]
struct MostPlayedResponse {
    beatmap_id: u64,
    beatmap: Option<Beatmap>,
    beatmapset: Option<Beatmapset>,
    count: u64,
}

impl From<MostPlayedResponse> for MostPlayed {
    fn from(response: MostPlayedResponse) -> Self {
        Self {
            id: response.beatmap_id,
            title: response
                .beatmapset
                .and_then(|set| set.title)
                .unwrap_or_else(|| "Unknown map".into()),
            difficulty: response
                .beatmap
                .and_then(|map| map.version)
                .unwrap_or_else(|| "—".into()),
            playcount: response.count,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Activity {
    id: u64,
    #[serde(rename = "type")]
    kind: String,
    text: String,
    created_at: String,
}

#[derive(Deserialize)]
struct ActivityResponse {
    id: u64,
    #[serde(rename = "type")]
    kind: String,
    achievement: Option<ActivityLabel>,
    beatmap: Option<ActivityLabel>,
    beatmapset: Option<ActivityLabel>,
    rank: Option<i64>,
    created_at: String,
}

#[derive(Deserialize)]
struct ActivityLabel {
    name: Option<String>,
    title: Option<String>,
}

impl From<ActivityResponse> for Activity {
    fn from(response: ActivityResponse) -> Self {
        let text = response
            .achievement
            .and_then(|achievement| achievement.name)
            .or_else(|| response.beatmap.and_then(|map| map.title))
            .or_else(|| response.beatmapset.and_then(|set| set.title))
            .or_else(|| response.rank.map(|rank| format!("Rank {rank}")))
            .unwrap_or_else(|| response.kind.replace('_', " "));
        Self {
            id: response.id,
            kind: response.kind,
            text,
            created_at: response.created_at,
        }
    }
}

#[derive(Default)]
struct Schedule {
    ready: Option<Instant>,
    rate_limited_until: Option<Instant>,
}

struct Network {
    client: Client,
    origin: Url,
    assets: Url,
    spacing: Duration,
    schedule: Mutex<Schedule>,
}

#[derive(Debug)]
enum FetchError {
    Status(StatusCode),
    Unavailable,
    InvalidResponse,
}

impl Network {
    fn new(origin: Url, assets: Url, https_only: bool, spacing: Duration) -> Result<Self> {
        let client = Client::builder()
            .https_only(https_only)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(6))
            .user_agent(concat!("osu-dash/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("initialize osu! HTTP client")?;
        Ok(Self {
            client,
            origin,
            assets,
            spacing,
            schedule: Mutex::default(),
        })
    }

    async fn request(&self, request: RequestBuilder, limit: usize) -> Result<Vec<u8>, FetchError> {
        let mut schedule = self.schedule.lock().await;
        if schedule
            .rate_limited_until
            .is_some_and(|time| time > Instant::now())
        {
            return Err(FetchError::Status(StatusCode::TOO_MANY_REQUESTS));
        }
        if let Some(ready) = schedule.ready {
            tokio::time::sleep_until(ready).await;
        }
        let response = request.send().await;
        schedule.ready = Some(Instant::now() + self.spacing);
        let mut response = response.map_err(|_| FetchError::Unavailable)?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS
            || (status == StatusCode::SERVICE_UNAVAILABLE
                && response.headers().contains_key(header::RETRY_AFTER))
        {
            let wait = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(retry_after)
                .unwrap_or(Duration::from_secs(5 * 60));
            // Treat a very large hint as a process-lifetime pause on platforms with bounded Instants.
            schedule.rate_limited_until = Some(
                Instant::now()
                    .checked_add(wait)
                    .unwrap_or_else(|| Instant::now() + Duration::from_secs(365 * 24 * 60 * 60)),
            );
        }
        if !status.is_success() {
            return Err(FetchError::Status(status));
        }
        if response
            .content_length()
            .is_some_and(|size| size > limit as u64)
        {
            return Err(FetchError::InvalidResponse);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| FetchError::Unavailable)?
        {
            if chunk.len() > limit - bytes.len() {
                return Err(FetchError::InvalidResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        schedule.ready = Some(Instant::now() + self.spacing);
        Ok(bytes)
    }

    async fn json<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, FetchError> {
        let bytes = self.request(request, MAX_JSON).await?;
        serde_json::from_slice(&bytes).map_err(|_| FetchError::InvalidResponse)
    }

    async fn token(&self, credentials: &Credentials) -> Result<Token, FetchError> {
        let request = self
            .client
            .post(endpoint(&self.origin, &["oauth", "token"]))
            .form(&[
                ("client_id", credentials.id.as_str()),
                ("client_secret", credentials.secret.as_str()),
                ("grant_type", "client_credentials"),
                ("scope", "public"),
            ]);
        let response: TokenResponse = self.json(request).await?;
        if response.access_token.is_empty() || response.expires_in == 0 {
            return Err(FetchError::InvalidResponse);
        }
        let ttl = response.expires_in.min(365 * 24 * 60 * 60);
        let refresh_margin = (ttl / 10).min(30);
        Ok(Token {
            value: response.access_token,
            valid_until: Instant::now() + Duration::from_secs(ttl - refresh_margin),
        })
    }

    fn avatar_request(&self, url: Url) -> RequestBuilder {
        #[cfg(test)]
        let url = if self.assets.scheme() == "http" {
            // Unit tests still validate the official source before using their loopback server.
            let mut local = self.assets.clone();
            local.set_path(url.path());
            local.set_query(url.query());
            local
        } else {
            url
        };
        self.client.get(url)
    }

    fn get(&self, path: &[&str], token: &str) -> RequestBuilder {
        let mut segments = vec!["api", "v2"];
        segments.extend_from_slice(path);
        self.client
            .get(endpoint(&self.origin, &segments))
            .header("x-api-version", API_VERSION)
            .header(header::ACCEPT, "application/json")
            .bearer_auth(token)
    }
}

fn endpoint(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .expect("HTTP base URL")
        .pop_if_empty()
        .extend(segments);
    url
}

fn retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds.max(1)));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(
        at.duration_since(SystemTime::now())
            .unwrap_or_default()
            .max(Duration::from_secs(1)),
    )
}

#[derive(Deserialize)]
struct ProfileQuery {
    #[serde(default)]
    cache_only: bool,
}

async fn user(State(state): State<Arc<ApiState>>, Query(query): Query<ProfileQuery>) -> Response {
    let mut payload = if query.cache_only {
        cached_profile_payload(&state).await
    } else {
        profile_payload(&state).await
    };
    if let Some(database) = &state.database {
        attach_replays(database, &mut payload).await;
    }
    if let Some(user) = &mut payload.user {
        user.avatar = if trusted_avatar_url(user).is_some() {
            AVATAR_ROUTE.into()
        } else {
            String::new()
        };
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(payload)).into_response()
}

async fn cached_profile_payload(state: &ApiState) -> Payload {
    let memory = state.profile.try_lock().ok().and_then(|profile| {
        profile
            .loaded
            .then(|| profile.cache.as_ref().map(|cache| cache.payload.clone()))
    });
    let payload = match memory {
        Some(payload) => payload,
        None => read_cache(
            &state.cache_dir.join("profile-v1.json"),
            state.target.as_deref(),
        )
        .await
        .map(|cache| cache.payload),
    };
    payload
        .map(|payload| payload.with_source(Source::Cached))
        .unwrap_or_else(|| Payload {
            errors: vec!["No cached osu! profile is available.".into()],
            ..Payload::default()
        })
}

async fn profile_payload(state: &ApiState) -> Payload {
    let mut profile = state.profile.lock().await;
    let path = state.cache_dir.join("profile-v1.json");
    if !profile.loaded {
        profile.cache = read_cache(&path, state.target.as_deref()).await;
        profile.loaded = true;
    }
    if let Some(cached) = &profile.cache {
        let now = unix_millis();
        let fresh = cached
            .payload
            .last_updated
            .and_then(|timestamp| now.checked_sub(timestamp))
            .is_some_and(|elapsed| elapsed < PROFILE_TTL.as_millis() as u64);
        if fresh && cached.payload.errors.is_empty() {
            return cached.payload.clone().with_source(Source::Cached);
        }
    }
    let config = state
        .target
        .as_deref()
        .zip(state.credentials.as_ref())
        .zip(state.network.as_ref());
    if let Some(((target, credentials), network)) = config {
        if profile
            .next_refresh
            .is_none_or(|next| Instant::now() >= next)
        {
            profile.next_refresh = Some(Instant::now() + RETRY_DELAY);
            match refresh(network, credentials, target, &mut profile).await {
                Ok(payload) => {
                    profile.error = None;
                    let cache = Cache {
                        target: target.to_owned(),
                        payload: payload.clone(),
                    };
                    if let Err(error) = write_cache(&path, &cache).await {
                        tracing::warn!(%error, "osu! profile cache update failed");
                    }
                    profile.cache = Some(cache);
                    return payload;
                }
                Err(error) => profile.error = Some(error),
            }
        }
    } else {
        let error = if state.network.is_some() {
            "Configure an osu! target user and OAuth credentials to synchronize the profile."
        } else {
            "osu! profile synchronization is disabled."
        };
        profile.error = Some(error.into());
    }
    let mut payload = profile
        .cache
        .as_ref()
        .map(|cached| cached.payload.clone().with_source(Source::Cached))
        .unwrap_or_default();
    if let Some(error) = &profile.error {
        payload.errors.push(error.clone());
    }
    payload
}

async fn refresh(
    network: &Network,
    credentials: &Credentials,
    target: &str,
    profile: &mut ProfileState,
) -> Result<Payload, String> {
    if profile
        .token
        .as_ref()
        .is_none_or(|token| Instant::now() >= token.valid_until)
    {
        profile.token = Some(
            network
                .token(credentials)
                .await
                .map_err(|error| error.message("authorize profile synchronization"))?,
        );
    }
    let token = &profile.token.as_ref().expect("valid token").value;
    let key = if target.parse::<u64>().is_ok_and(|id| id > 0) {
        "id"
    } else {
        "username"
    };
    let user: ProfileResponse = match network
        .json(
            network
                .get(&["users", target, "osu"], token)
                .query(&[("key", key)]),
        )
        .await
    {
        Ok(current) => current,
        Err(error) => {
            if error.is_unauthorized() {
                profile.token = None;
            }
            return Err(error.message("load profile"));
        }
    };
    if user.id == 0 || user.username.is_empty() || (key == "id" && target.parse() != Ok(user.id)) {
        return Err("The osu! server returned an invalid profile identity.".into());
    }
    let user_id = user.id;
    let id = user_id.to_string();
    let old = profile.cache.as_ref().filter(|cached| {
        cached
            .payload
            .user
            .as_ref()
            .is_some_and(|user| user.id == user_id)
    });
    let mut payload = old.map(|cached| cached.payload.clone()).unwrap_or_default();
    payload.user = Some(user.into());
    payload.errors.clear();
    let mut unauthorized = false;

    for (name, limit, destination) in [
        ("recent", "50", &mut payload.recent),
        ("best", "100", &mut payload.best),
        ("pinned", "10", &mut payload.pinned),
        ("firsts", "5", &mut payload.firsts),
    ] {
        let mut request = network.get(&["users", &id, "scores", name], token).query(&[
            ("legacy_only", "0"),
            ("mode", "osu"),
            ("limit", limit),
        ]);
        if name == "recent" {
            request = request.query(&[("include_fails", "1")]);
        }
        match network.json::<Vec<NativeScore>>(request).await {
            Ok(scores) => {
                let mut unique = HashSet::new();
                let incoming = scores
                    .into_iter()
                    .take(MAX_SECTION_ITEMS)
                    .filter_map(|score| score.into_score(user_id))
                    .filter(|score| unique.insert(score.id));
                if name == "recent" {
                    let mut merged: Vec<_> = incoming.chain(std::mem::take(destination)).collect();
                    let mut seen = HashSet::new();
                    merged.retain(|score| seen.insert(score.id));
                    merged.sort_by_cached_key(|score| {
                        let date = score.ended_at.as_ref().and_then(|value| {
                            time::OffsetDateTime::parse(
                                value,
                                &time::format_description::well_known::Rfc3339,
                            )
                            .ok()
                        });
                        std::cmp::Reverse((date, score.id))
                    });
                    merged.truncate(MAX_RECENT_HISTORY);
                    *destination = merged;
                } else {
                    *destination = incoming.collect();
                }
            }
            Err(error) => {
                unauthorized |= error.is_unauthorized();
                payload
                    .errors
                    .push(error.message(&format!("load {name} scores")));
            }
        }
    }
    for (error, label) in [
        update_section::<MostPlayedResponse, _>(
            network,
            network
                .get(&["users", &id, "beatmapsets", "most_played"], token)
                .query(&[("limit", "10")]),
            &mut payload.most_played,
        )
        .await
        .map_err(|error| (error, "load most-played beatmaps")),
        update_section::<ActivityResponse, _>(
            network,
            network
                .get(&["users", &id, "recent_activity"], token)
                .query(&[("limit", "20")]),
            &mut payload.activity,
        )
        .await
        .map_err(|error| (error, "load recent activity")),
    ]
    .into_iter()
    .filter_map(Result::err)
    {
        unauthorized |= error.is_unauthorized();
        payload.errors.push(error.message(label));
    }
    if unauthorized {
        profile.token = None;
    }
    payload.last_updated = Some(unix_millis());
    Ok(payload.with_source(Source::Live))
}

impl FetchError {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Status(StatusCode::UNAUTHORIZED))
    }

    fn message(&self, operation: &str) -> String {
        match self {
            Self::Status(StatusCode::TOO_MANY_REQUESTS) => {
                format!("Could not {operation}. osu! rate limited synchronization.")
            }
            Self::Status(status) => format!(
                "Could not {operation}. osu! returned HTTP {}.",
                status.as_u16()
            ),
            Self::Unavailable => format!("Could not {operation}. osu! is unreachable."),
            Self::InvalidResponse => {
                format!("Could not {operation}. osu! returned an invalid response.")
            }
        }
    }
}

async fn update_section<T: DeserializeOwned + Into<U>, U>(
    network: &Network,
    request: RequestBuilder,
    destination: &mut Vec<U>,
) -> Result<(), FetchError> {
    let items = network.json::<Vec<T>>(request).await?;
    *destination = items
        .into_iter()
        .take(MAX_SECTION_ITEMS)
        .map(Into::into)
        .collect();
    Ok(())
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn read_bounded(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || read_bounded_blocking(&path, limit))
        .await
        .ok()?
}

fn read_bounded_blocking(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let properties = file.metadata().ok()?;
    if !properties.is_file() || properties.len() > limit as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

async fn read_cache(path: &Path, target: Option<&str>) -> Option<Cache> {
    let bytes = read_bounded(path, MAX_JSON).await?;
    parse_cache(&bytes, target)
}

fn parse_cache(bytes: &[u8], target: Option<&str>) -> Option<Cache> {
    let cache: Cache = serde_json::from_slice(bytes).ok()?;
    cache
        .payload
        .user
        .as_ref()
        .filter(|user| user.id != 0 && !user.username.is_empty())?;
    cache.payload.last_updated?;
    target
        .is_none_or(|target| cache.target.eq_ignore_ascii_case(target))
        .then_some(cache)
}

async fn write_cache(path: &Path, cache: &Cache) -> Result<()> {
    let bytes = serde_json::to_vec(cache)?;
    ensure!(
        bytes.len() <= MAX_JSON,
        "profile cache exceeds its size limit"
    );
    save_file(path, bytes).await
}

async fn save_file(path: &Path, bytes: Vec<u8>) -> Result<()> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let parent = path.parent().context("missing cache directory")?;
        std::fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(&path).map_err(|error| error.error)?;
        Ok(())
    })
    .await
    .context("cache write task failed")?
}

fn trusted_avatar_url(user: &User) -> Option<Url> {
    if user.avatar.len() > 512 || user.id == 0 {
        return None;
    }
    let url = Url::parse(&user.avatar).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let allowed = match url.host_str()? {
        "a.ppy.sh" => {
            url.path().strip_prefix('/') == Some(user.id.to_string().as_str())
                && url.query().is_none_or(|query| {
                    let (version, extension) = query.split_once('.').unwrap_or((query, ""));
                    !version.is_empty()
                        && version.bytes().all(|byte| byte.is_ascii_digit())
                        && matches!(extension, "" | "jpeg" | "jpg" | "png" | "gif" | "webp")
                })
        }
        "osu.ppy.sh" => {
            matches!(
                url.path(),
                "/images/layout/avatar-guest.png" | "/images/layout/avatar-guest@2x.png"
            ) && url.query().is_none()
        }
        _ => false,
    };
    allowed.then_some(url)
}

async fn avatar_profile(state: &ApiState) -> Option<User> {
    if let Ok(profile) = state.profile.try_lock()
        && profile.loaded
    {
        return profile.cache.as_ref()?.payload.user.clone();
    }
    read_cache(
        &state.cache_dir.join("profile-v1.json"),
        state.target.as_deref(),
    )
    .await?
    .payload
    .user
}

fn avatar_path(cache_dir: &Path, id: u64, url: &Url) -> PathBuf {
    let version = Sha256::digest(url.as_str().as_bytes());
    cache_dir
        .join("avatars")
        .join(format!("{id}-{version:x}.img"))
}

async fn avatar(State(state): State<Arc<ApiState>>, uri: Uri) -> Response {
    if uri.query().is_some() {
        return (
            StatusCode::BAD_REQUEST,
            "The avatar route accepts no query parameters.",
        )
            .into_response();
    }
    let Some(user) = avatar_profile(&state).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(url) = trusted_avatar_url(&user) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = avatar_path(&state.cache_dir, user.id, &url);
    if let Some(bytes) = read_bounded(&path, MAX_AVATAR).await
        && let Some(content_type) = avatar_content_type(&bytes)
    {
        return avatar_response(bytes, content_type);
    }
    let Some(network) = &state.network else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(_request) = state.avatar_request.try_lock() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // The shared client disables redirects and this request carries no Authorization header.
    let bytes = match network
        .request(network.avatar_request(url.clone()), MAX_AVATAR)
        .await
    {
        Ok(bytes) => bytes,
        Err(FetchError::Status(StatusCode::NOT_FOUND)) => {
            return StatusCode::NOT_FOUND.into_response();
        }
        Err(FetchError::Status(StatusCode::TOO_MANY_REQUESTS)) => {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
    };
    let Some(content_type) = avatar_content_type(&bytes) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if !avatar_profile(&state).await.is_some_and(|profile| {
        profile.id == user.id && trusted_avatar_url(&profile).as_ref() == Some(&url)
    }) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Err(error) = save_file(&path, bytes.clone()).await {
        tracing::warn!(%error, "osu! avatar cache update failed");
    }
    avatar_response(bytes, content_type)
}

fn avatar_content_type(bytes: &[u8]) -> Option<&'static str> {
    if is_jpeg(bytes) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

fn avatar_response(bytes: Vec<u8>, content_type: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
struct CoverQuery {
    id: Option<u64>,
}

async fn cover(State(state): State<Arc<ApiState>>, Query(query): Query<CoverQuery>) -> Response {
    let Some(id) = query.id.filter(|id| *id != 0) else {
        return (
            StatusCode::BAD_REQUEST,
            "A positive beatmapset id is required.",
        )
            .into_response();
    };
    let path = state.cache_dir.join("covers").join(format!("{id}.jpg"));
    if let Some(bytes) = read_bounded(&path, MAX_COVER)
        .await
        .filter(|bytes| is_jpeg(bytes))
    {
        return cover_response(bytes);
    }
    let Some(network) = &state.network else {
        return (
            StatusCode::NOT_FOUND,
            "No cached cover for this beatmapset.",
        )
            .into_response();
    };
    let Ok(_request) = state.cover_request.try_lock() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            "A cover request is in progress.",
        )
            .into_response();
    };
    let url = endpoint(
        &network.assets,
        &["beatmaps", &id.to_string(), "covers", "card.jpg"],
    );
    match network.request(network.client.get(url), MAX_COVER).await {
        Ok(bytes) if is_jpeg(&bytes) => {
            if let Err(error) = save_file(&path, bytes.clone()).await {
                tracing::warn!(%error, "osu! cover cache update failed");
            }
            cover_response(bytes)
        }
        Err(FetchError::Status(StatusCode::NOT_FOUND)) => StatusCode::NOT_FOUND.into_response(),
        Err(FetchError::Status(StatusCode::TOO_MANY_REQUESTS)) => {
            StatusCode::TOO_MANY_REQUESTS.into_response()
        }
        _ => (
            StatusCode::BAD_GATEWAY,
            "Could not load the cover from osu!.",
        )
            .into_response(),
    }
}

fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xd8, 0xff])
}

fn cover_response(bytes: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

fn score_identities(score: &Score) -> Option<(String, Option<String>)> {
    let ruleset = score.ruleset_id.filter(|ruleset| *ruleset <= 3)?;
    let native = format!("lazer:{}", score.id);
    let stable = score
        .legacy_score_id
        .filter(|id| *id != 0)
        .map(|id| format!("stable:{ruleset}:{id}"));
    Some((native, stable))
}

async fn attach_replays(database: &Path, payload: &mut Payload) {
    let Some(user) = payload.user.clone() else {
        return;
    };
    let identities: HashSet<_> = payload
        .scores()
        .filter_map(score_identities)
        .flat_map(|(native, stable)| [Some(native), stable])
        .flatten()
        .collect();
    if identities.is_empty()
        || !fs::metadata(database)
            .await
            .is_ok_and(|metadata| metadata.is_file())
    {
        return;
    }
    let database = database.to_path_buf();
    let identities: Vec<_> = identities.into_iter().collect();
    let lookup = tokio::task::spawn_blocking(move || {
        let store = Store::open_read_only(&database)?;
        let mut replays = Vec::new();
        // A historical native score can have both a solo ID and a legacy ID.
        for identities in identities.chunks(500) {
            replays.extend(store.replays_by_identities(identities)?);
        }
        Ok::<_, anyhow::Error>(replays)
    })
    .await;
    let Ok(Ok(replays)) = lookup else { return };
    let by_id: HashMap<_, _> = replays
        .iter()
        .filter_map(|replay| replay.score_identity.as_deref().map(|id| (id, replay)))
        .collect();
    for score in payload.scores_mut() {
        let Some((native, stable)) = score_identities(score) else {
            continue;
        };
        let matches = |id: &str| {
            by_id
                .get(id)
                .filter(|replay| exact_replay(score, &user, replay))
        };
        // A confirmed solo export takes precedence if the stable export also exists.
        score.replay_id = matches(&native)
            .or_else(|| stable.as_deref().and_then(matches))
            .map(|replay| replay.replay_digest.clone());
    }
}

fn exact_replay(score: &Score, user: &User, replay: &HistoryItem) -> bool {
    replay.has_replay_file && exact_identity(score, user, &replay.metadata)
}

fn exact_identity(score: &Score, user: &User, metadata: &Metadata) -> bool {
    let id = u64::try_from(metadata.score_id).unwrap_or_default();
    if id == 0 || score.user_id != user.id || Some(metadata.ruleset) != score.ruleset_id {
        return false;
    }
    let Some(checksum) = score.beatmap_md5.as_deref().filter(|checksum| {
        checksum.len() == 32 && checksum.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) else {
        return false;
    };
    if !checksum.eq_ignore_ascii_case(&metadata.beatmap_md5) {
        return false;
    }
    if metadata.version >= FIRST_LAZER_VERSION {
        let Some(info) = metadata.score_info.as_ref() else {
            return false;
        };
        let owner_matches = match info.get("user_id") {
            None | Some(Value::Null) => metadata.player.eq_ignore_ascii_case(&user.username),
            Some(user_id) if matches!(user_id.as_i64(), Some(-1..=1)) => {
                metadata.player.eq_ignore_ascii_case(&user.username)
            }
            Some(user_id) => user_id.as_u64() == Some(user.id),
        };
        owner_matches && id == score.id && info["online_id"].as_u64() == Some(id)
    } else {
        metadata.player.eq_ignore_ascii_case(&user.username) && score.legacy_score_id == Some(id)
    }
}

/// Look up official score data for the already decoded and digest-verified replay.
/// The disk snapshot is account-scoped and this path performs no network I/O.
pub(crate) fn cached_official_score(
    cache_dir: &Path,
    store: &Store,
    replay_digest: &str,
    metadata: &Metadata,
) -> Option<Value> {
    score_from_disk(
        cache_dir,
        store,
        replay_digest,
        metadata,
        configured_target().as_deref(),
    )
}

fn score_from_disk(
    cache_dir: &Path,
    store: &Store,
    replay_digest: &str,
    metadata: &Metadata,
    target: Option<&str>,
) -> Option<Value> {
    if metadata.score_id <= 0 {
        return None;
    }
    let bytes = read_bounded_blocking(&cache_dir.join("profile-v1.json"), MAX_JSON)?;
    let cache = parse_cache(&bytes, target)?;
    let user = cache.payload.user.as_ref()?;
    let mut matches = cache
        .payload
        .scores()
        .filter(|score| exact_identity(score, user, metadata));
    let first = matches.next()?;
    let score = if first.pp.is_some() {
        first
    } else {
        matches.find(|score| score.pp.is_some()).unwrap_or(first)
    };
    let (native, stable) = score_identities(score)?;
    let identity = if metadata.version >= FIRST_LAZER_VERSION {
        native
    } else {
        stable?
    };
    let linked = store
        .replays_by_identities(&[identity])
        .ok()?
        .into_iter()
        .any(|replay| replay.replay_digest == replay_digest && exact_replay(score, user, &replay));
    if !linked {
        return None;
    }
    let mut report = serde_json::to_value(score).ok()?;
    report["accuracy"] = score
        .accuracy_ratio
        .or_else(|| score.accuracy.map(|percent| percent / 100.0))
        .into();
    report["stars"] = score
        .beatmap
        .as_ref()
        .and_then(|map| map.difficulty_rating)
        .into();
    let full_combo = if metadata.version < FIRST_LAZER_VERSION {
        score.legacy_perfect.or(score.is_perfect_combo)
    } else {
        score.is_perfect_combo
    };
    report["full_combo"] = full_combo.into();
    report["source"] = "osu_api_cache".into();
    report["last_updated"] = serde_json::to_value(cache.payload.last_updated).ok()?;
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        extract::Request,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    const CHECKSUM: &str = "098f6bcd4621d373cade4e832627b4f6";
    const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xd9];

    fn state(dir: &Path) -> ApiState {
        ApiState {
            cache_dir: dir.to_owned(),
            target: Some("Fixture Player".into()),
            database: None,
            credentials: None,
            network: None,
            profile: Mutex::default(),
            cover_request: Mutex::new(()),
            avatar_request: Mutex::new(()),
        }
    }

    async fn get(app: &Router, path: &str) -> (StatusCode, Vec<u8>) {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        (
            response.status(),
            to_bytes(response.into_body(), MAX_JSON)
                .await
                .unwrap()
                .to_vec(),
        )
    }

    async fn user_json(app: &Router) -> Value {
        let (status, body) = get(app, "/api/user").await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).unwrap()
    }

    fn profile_fixture() -> Value {
        json!({
            "id": 51, "username": "Fixture Player", "avatar_url": "https://a.ppy.sh/51?1711111111.jpeg",
            "country_code": "SI", "is_online": false, "rank_history": { "data": [100, 98] },
            "statistics": {"global_rank": 98, "pp": 190.0, "hit_accuracy": 99.0, "country_rank": 10}
        })
    }

    fn native_fixture(id: u64, date: &str) -> Value {
        json!({
            "id": id, "user_id": 51, "ruleset_id": 0, "legacy_score_id": null,
            "rank": "A", "pp": 59.0, "accuracy": 0.923456, "total_score": 471130,
            "legacy_total_score": 0, "max_combo": 561, "passed": true, "ended_at": date,
            "beatmap": {"checksum": CHECKSUM, "version": "Hard", "id": 31, "difficulty_rating": 5.67},
            "is_perfect_combo": false,
            "beatmapset": {"title": "Fixture Song", "id": 42},
            "mods": [{"acronym": "DT", "settings": {"speed_change": 1.15}}],
            "statistics": {"great": 501}, "maximum_statistics": {"great": 510},
            "deep_stats": {"hit_errors": [0, 0, 0]}
        })
    }

    fn metadata_fixture() -> Result<Metadata> {
        Ok(serde_json::from_value(json!({
            "Digest": "a".repeat(64), "Name": "synthetic.osr", "BeatmapMD5": CHECKSUM,
            "ReplayMD5": "fixture-replay", "Player": "Former Name", "PlayedAt": "2026-12-01T12:00:00Z",
            "ScoreID": 77, "ScoreInfo": {"user_id": 51, "online_id": 77}, "Ruleset": 0,
            "Version": 30000019, "Count300": 10, "Count100": 0, "Count50": 0, "CountGeki": 0,
            "CountKatu": 0, "CountMiss": 1, "Score": 471130, "MaxCombo": 10, "FullCombo": false, "Mods": 0
        }))?)
    }

    #[derive(Default)]
    struct Mock {
        calls: AtomicUsize,
        oauth: AtomicUsize,
        stage: AtomicUsize,
    }

    async fn mock_response(State(mock): State<Arc<Mock>>, request: Request) -> Response {
        mock.calls.fetch_add(1, Ordering::SeqCst);
        let path = request.uri().path();
        let stage = mock.stage.load(Ordering::SeqCst);
        if path == "/oauth/token" {
            assert_eq!(request.method(), axum::http::Method::POST);
            let form = to_bytes(request.into_body(), 4096).await.unwrap();
            let form = std::str::from_utf8(&form).unwrap();
            assert!(form.contains("client_secret=synthetic-secret"));
            assert!(form.contains("grant_type=client_credentials"));
            assert!(form.contains("scope=public"));
            mock.oauth.fetch_add(1, Ordering::SeqCst);
            return Json(json!({"access_token": "fixture-token", "expires_in": 3600}))
                .into_response();
        }
        if path == "/51" {
            assert!(!request.headers().contains_key(header::AUTHORIZATION));
            assert_eq!(request.uri().query(), Some("1711111111.jpeg"));
            return match stage {
                3 => (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(header::LOCATION, "/redirect-destination")],
                )
                    .into_response(),
                4 => (
                    [(header::CONTENT_TYPE, "image/png")],
                    "<svg xmlns='http://www.w3.org/2000/svg'/>",
                )
                    .into_response(),
                5 => {
                    let mut oversized = vec![0; MAX_AVATAR + 1];
                    oversized[..JPEG.len()].copy_from_slice(JPEG);
                    ([(header::CONTENT_TYPE, "image/jpeg")], oversized).into_response()
                }
                _ => ([(header::CONTENT_TYPE, "image/jpeg")], JPEG).into_response(),
            };
        }
        if path == "/beatmaps/42/covers/card.jpg" {
            assert!(!request.headers().contains_key(header::AUTHORIZATION));
            return ([(header::CONTENT_TYPE, "image/jpeg")], JPEG).into_response();
        }
        assert_eq!(
            request.headers()[header::AUTHORIZATION],
            "Bearer fixture-token"
        );
        assert_eq!(request.headers()["x-api-version"], API_VERSION);
        let query = request.uri().query().unwrap_or_default();
        if path == "/api/v2/users/Fixture%20Player/osu" {
            assert_eq!(query, "key=username");
            if stage == 2 {
                return (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "60")])
                    .into_response();
            }
            return Json(profile_fixture()).into_response();
        }
        if path.starts_with("/api/v2/users/51/scores/") {
            assert!(query.contains("legacy_only=0"));
            assert!(query.contains("mode=osu"));
        }
        let score = native_fixture(77, "2026-12-01T12:00:00Z");
        match path {
            "/api/v2/users/51/scores/recent" => {
                assert!(query.contains("include_fails=1"));
                let other = if stage == 0 {
                    native_fixture(78, "2026-12-01T11:00:00Z")
                } else {
                    native_fixture(79, "2026-12-01T14:00:00+01:00")
                };
                Json(json!([score, other])).into_response()
            }
            "/api/v2/users/51/scores/pinned" if stage == 1 => {
                StatusCode::BAD_GATEWAY.into_response()
            }
            "/api/v2/users/51/scores/best" | "/api/v2/users/51/scores/pinned" => {
                Json(json!([score])).into_response()
            }
            "/api/v2/users/51/scores/firsts" => Json(json!([])).into_response(),
            "/api/v2/users/51/beatmapsets/most_played" => Json(json!([{
                "beatmap_id": 31, "beatmap": {"version": "Hard"},
                "beatmapset": {"title": "Fixture Song"}, "count": 14
            }]))
            .into_response(),
            "/api/v2/users/51/recent_activity" => Json(json!([{
                "id": 124, "type": "achievement", "achievement": {"name": "Medal"},
                "created_at": "2026-11-29T19:00:00+00:00"
            }]))
            .into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn age_profile(state: &ApiState) {
        let mut profile = state.profile.lock().await;
        profile.cache.as_mut().unwrap().payload.last_updated =
            Some(unix_millis() - PROFILE_TTL.as_millis() as u64 - 1000);
        profile.next_refresh = None;
    }

    #[tokio::test]
    async fn mock_sync_preserves_native_scores_and_offline_cache() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mock = Arc::new(Mock::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let mock_router = Router::new()
            .fallback(mock_response)
            .with_state(Arc::clone(&mock));
        let upstream =
            tokio::spawn(async move { axum::serve(listener, mock_router).await.unwrap() });
        let metadata = metadata_fixture()?;
        let database = dir.path().join("history.sqlite");
        let mut store = Store::open(&database)?;
        store.remember_file(
            &dir.path().join("synthetic.osr"),
            "fixture-stamp",
            &metadata,
        )?;
        let online_state = Arc::new(ApiState {
            database: Some(database),
            credentials: Some(Credentials {
                id: "1".into(),
                secret: "synthetic-secret".into(),
            }),
            network: Some(Network::new(base.clone(), base, false, Duration::ZERO)?),
            ..state(dir.path())
        });
        let app = router(Arc::clone(&online_state));
        let (_, cache_only) = get(&app, "/api/user?cache_only=true").await;
        assert_eq!(
            serde_json::from_slice::<Value>(&cache_only)?["source"],
            "unavailable"
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), 0);
        let live = user_json(&app).await;
        assert_eq!(live["source"], "live");
        assert_eq!(live["user"]["avatar"], AVATAR_ROUTE);
        assert_eq!(live["user"]["countryRank"], 10);
        assert_eq!(live["user"]["rankHistory"], json!([100, 98]));
        assert_eq!(live["user"]["playcount"], Value::Null);
        assert_eq!(live["recent"].as_array().unwrap().len(), 2);
        let score = &live["recent"][0];
        assert_eq!(score["id"], 77);
        assert_eq!(score["created_at"], "2026-12-01T12:00:00Z");
        assert_eq!(score["accuracy"], 92.35);
        assert_eq!(score["score"], 471130);
        assert_eq!(score["mods"][0]["settings"]["speed_change"], 1.15);
        assert_eq!(score["replay_id"], metadata.digest);
        assert!(live["recent"][1].get("replay_id").is_none());
        let reported = score_from_disk(
            dir.path(),
            &store,
            &metadata.digest,
            &metadata,
            Some("Fixture Player"),
        )
        .unwrap();
        assert_eq!(reported["pp"], 59.0);
        assert_eq!(reported["accuracy"], 0.923456);
        assert_eq!(reported["stars"], 5.67);
        assert_eq!(reported["full_combo"], false);
        assert_eq!(reported["source"], "osu_api_cache");
        assert_eq!(reported["last_updated"], live["last_updated"]);
        assert!(
            score_from_disk(
                dir.path(),
                &store,
                &metadata.digest,
                &metadata,
                Some("Another Player")
            )
            .is_none()
        );
        let conflicting = Metadata {
            digest: "b".repeat(64),
            played_at: "2026-12-01T14:00:00Z".into(),
            ..metadata.clone()
        };
        store.remember_file(
            &dir.path().join("conflicting.osr"),
            "fixture-stamp",
            &conflicting,
        )?;
        assert!(
            score_from_disk(dir.path(), &store, &conflicting.digest, &conflicting, None).is_none()
        );
        assert!(score.get("deep_stats").is_none());
        assert_eq!(live["most_played"][0]["playcount"], 14);
        assert_eq!(live["activity"][0]["text"], "Medal");
        assert_eq!(mock.oauth.load(Ordering::SeqCst), 1);
        assert_eq!(mock.calls.load(Ordering::SeqCst), 8);
        assert_eq!(user_json(&app).await["source"], "cached");
        assert_eq!(mock.calls.load(Ordering::SeqCst), 8);
        assert_eq!(
            get(&app, "/api/cover?id=42").await,
            (StatusCode::OK, JPEG.to_vec())
        );

        assert_eq!(
            get(&app, AVATAR_ROUTE).await,
            (StatusCode::OK, JPEG.to_vec())
        );
        let calls = mock.calls.load(Ordering::SeqCst);
        assert_eq!(
            get(&app, AVATAR_ROUTE).await,
            (StatusCode::OK, JPEG.to_vec())
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), calls);

        let avatar_file = avatar_path(
            dir.path(),
            51,
            &Url::parse("https://a.ppy.sh/51?1711111111.jpeg")?,
        );
        fs::remove_file(&avatar_file).await?;
        for stage in [3, 4, 5] {
            mock.stage.store(stage, Ordering::SeqCst);
            let calls = mock.calls.load(Ordering::SeqCst);
            assert_eq!(get(&app, AVATAR_ROUTE).await.0, StatusCode::BAD_GATEWAY);
            assert!(!avatar_file.exists());
            assert_eq!(mock.calls.load(Ordering::SeqCst), calls + 1);
        }
        assert_eq!(
            get(&app, "/api/avatar?url=https://a.ppy.sh/51").await.0,
            StatusCode::BAD_REQUEST
        );
        mock.stage.store(0, Ordering::SeqCst);
        let response = app
            .clone()
            .oneshot(Request::builder().uri(AVATAR_ROUTE).body(Body::empty())?)
            .await?;
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        assert_eq!(to_bytes(response.into_body(), MAX_AVATAR).await?, JPEG);

        age_profile(&online_state).await;
        let calls = mock.calls.load(Ordering::SeqCst);
        let (_, stale_cache) = get(&app, "/api/user?cache_only=true").await;
        assert_eq!(
            serde_json::from_slice::<Value>(&stale_cache)?["source"],
            "cached"
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), calls);
        mock.stage.store(1, Ordering::SeqCst);
        let partial = user_json(&app).await;
        let recent: Vec<_> = partial["recent"]
            .as_array()
            .unwrap()
            .iter()
            .map(|score| score["id"].as_u64().unwrap())
            .collect();
        assert_eq!(recent, [79, 77, 78]);
        assert_eq!(partial["pinned"][0]["id"], 77);
        assert!(partial["errors"][0].as_str().unwrap().contains("pinned"));
        assert_eq!(mock.oauth.load(Ordering::SeqCst), 1);

        age_profile(&online_state).await;
        mock.stage.store(2, Ordering::SeqCst);
        let calls = mock.calls.load(Ordering::SeqCst);
        let limited = user_json(&app).await;
        assert_eq!(limited["source"], "cached");
        assert!(
            limited["errors"][1]
                .as_str()
                .unwrap()
                .contains("rate limited")
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), calls + 1);
        assert_eq!(
            get(&app, "/api/cover?id=43").await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), calls + 1);
        upstream.abort();

        let offline = router(Arc::new(state(dir.path())));
        let cached = user_json(&offline).await;
        assert_eq!(cached["source"], "cached");
        assert_eq!(cached["user"]["avatar"], AVATAR_ROUTE);
        assert_eq!(
            get(&offline, AVATAR_ROUTE).await,
            (StatusCode::OK, JPEG.to_vec())
        );
        assert_eq!(cached["recent"][0]["id"], 79);
        assert_eq!(
            get(&offline, "/api/cover?id=42").await,
            (StatusCode::OK, JPEG.to_vec())
        );
        let wrong_account = router(Arc::new(ApiState {
            target: Some("Another Player".into()),
            ..state(dir.path())
        }));
        assert_eq!(user_json(&wrong_account).await["source"], "unavailable");
        assert_eq!(
            get(&wrong_account, AVATAR_ROUTE).await.0,
            StatusCode::NOT_FOUND
        );
        let path = dir.path().join("profile-v1.json");
        let mut snapshot = read_cache(&path, Some("Fixture Player")).await.unwrap();
        snapshot.payload.user.as_mut().unwrap().avatar =
            "https://a.ppy.sh/51?1711111112.png".into();
        write_cache(&path, &snapshot).await?;
        let changed = router(Arc::new(state(dir.path())));
        assert_eq!(get(&changed, AVATAR_ROUTE).await.0, StatusCode::NOT_FOUND);
        Ok(())
    }

    #[tokio::test]
    async fn cold_offline_profile_has_no_sample_scores() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = router(Arc::new(state(dir.path())));
        let payload = user_json(&app).await;
        assert_eq!(payload["source"], "unavailable");
        assert!(payload["user"].is_null());
        assert!(payload["last_updated"].is_null());
        for list in [
            "recent",
            "best",
            "pinned",
            "firsts",
            "most_played",
            "activity",
        ] {
            assert_eq!(payload[list], json!([]));
        }
        assert_eq!(get(&app, "/api/cover?id=42").await.0, StatusCode::NOT_FOUND);
        for path in [
            "/api/cover",
            "/api/cover?id=0",
            "/api/cover?id=..%2fprofile-v1.json",
        ] {
            assert_eq!(get(&app, path).await.0, StatusCode::BAD_REQUEST);
        }
        Ok(())
    }

    #[test]
    fn avatar_requires_official_origin_and_profile_identity() -> Result<()> {
        let mut user: User = serde_json::from_value::<ProfileResponse>(profile_fixture())?.into();
        for url in [
            "https://a.ppy.sh/51?1711111111.jpeg",
            "https://a.ppy.sh/51",
            "https://osu.ppy.sh/images/layout/avatar-guest@2x.png",
        ] {
            user.avatar = url.into();
            assert!(trusted_avatar_url(&user).is_some(), "{url}");
        }
        for url in [
            "http://a.ppy.sh/51",
            "https://a.ppy.sh.evil.test/51",
            "https://a.ppy.sh/52?1711111111.jpeg",
            "https://a.ppy.sh:1443/51",
            "https://secret:token@a.ppy.sh/51",
            "https://a.ppy.sh/51?access_token=secret",
            "https://a.ppy.sh/51#different-resource",
            "https://osu.ppy.sh/api/v2/users/51",
            "https://assets.ppy.sh/beatmaps/51/covers/card.jpg",
        ] {
            user.avatar = url.into();
            assert!(trusted_avatar_url(&user).is_none(), "{url}");
        }
        Ok(())
    }

    #[test]
    fn identity_checks_distinguish_same_map_and_stable_ids() -> Result<()> {
        let native: NativeScore =
            serde_json::from_value(native_fixture(77, "2026-12-01T12:00:00Z"))?;
        let mut score = native.into_score(51).unwrap();
        let user: User = serde_json::from_value::<ProfileResponse>(profile_fixture())?.into();
        let mut replay = HistoryItem {
            replay_digest: "fixture-digest".into(),
            score_identity: Some("lazer:77".into()),
            played_at: "2026-12-01T12:00:00Z".into(),
            beatmap_md5: CHECKSUM.into(),
            metadata: metadata_fixture()?,
            has_replay_file: true,
            has_saved_metrics: false,
        };
        assert!(exact_replay(&score, &user, &replay));
        score.id = 78;
        assert!(!exact_replay(&score, &user, &replay));
        replay.metadata.version = 20201226;
        replay.metadata.score_info = None;
        replay.metadata.player = "fixture player".into();
        assert!(!exact_replay(&score, &user, &replay));
        score.legacy_score_id = Some(77);
        assert!(exact_replay(&score, &user, &replay));
        assert_eq!(
            score_identities(&score),
            Some(("lazer:78".into(), Some("stable:0:77".into())))
        );
        replay.metadata.player = "Other Player".into();
        assert!(!exact_replay(&score, &user, &replay));
        replay.metadata.player = "Fixture Player".into();
        replay.metadata.beatmap_md5 = "00000000000000000000000000000000".into();
        assert!(!exact_replay(&score, &user, &replay));
        Ok(())
    }
}
