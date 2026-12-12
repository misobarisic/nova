#[path = "trakt.rs"]
mod trakt;
use crate::*;
use serde_json::{Value, json};
use std::{
    io::Read,
    sync::{Arc, Mutex},
    time::Duration,
};

const MAX_BODY: u64 = 16 * 1024 * 1024;
const MAX_TITLES: usize = 50_000;
const MAX_PAGES: usize = 100;

/// Deliberately has no Debug implementation: MDBList authenticates via query key.
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub bearer: Option<Secret>,
    /// Public registered Trakt application ID, sent only to official Trakt hosts.
    pub trakt_client_id: Option<String>,
    pub body: Option<Value>,
}
impl Drop for Request {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.url.zeroize();
        if let Some(body) = self.body.as_mut() {
            wipe_json(body);
        }
    }
}
fn wipe_json(value: &mut Value) {
    use zeroize::Zeroize;
    match value {
        Value::String(s) => s.zeroize(),
        Value::Array(a) => a.iter_mut().for_each(wipe_json),
        Value::Object(m) => m.values_mut().for_each(wipe_json),
        _ => {}
    }
}
pub struct Response {
    pub status: u16,
    pub retry_after: Option<u64>,
    pub has_more: bool,
    /// Applied page and page count, when the server sends pagination headers.
    pub pagination: Option<(u64, u64)>,
    pub body: Value,
}
pub trait Transport: Send + Sync {
    fn send(&self, request: Request) -> Result<Response, ApiError>;
}
#[derive(Clone)]
pub struct HttpsTransport {
    client: reqwest::blocking::Client,
}
impl HttpsTransport {
    const DEFAULT_USER_AGENT: &'static str = concat!(
        env!("CARGO_PKG_NAME"),
        "/",
        env!("CARGO_PKG_VERSION"),
        " list-services"
    );

    /// Standalone consumers identify this leaf crate, rather than the Nova app.
    pub fn new() -> Result<Self, ApiError> {
        Self::with_user_agent(Self::DEFAULT_USER_AGENT)
    }

    /// Nova's app layer supplies its own package version and service suffix.
    pub fn with_user_agent(user_agent: &str) -> Result<Self, ApiError> {
        let user_agent = reqwest::header::HeaderValue::from_str(user_agent)
            .map_err(|_| ApiError::InvalidInput)?;
        let builder = reqwest::blocking::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(user_agent);
        // Android's platform verifier needs JNI/Kotlin components cargo-apk2
        // does not package. Match Nova's other transports with bundled roots.
        #[cfg(target_os = "android")]
        let builder = {
            builder.tls_backend_preconfigured(
                nova_net::tls::client_config().map_err(|_| ApiError::Offline)?,
            )
        };
        Ok(Self {
            client: builder.build().map_err(|_| ApiError::Offline)?,
        })
    }
}
/// Simkl and Trakt allow one write per second and Simkl suspends API keys that
/// keep exceeding it; MDBList allows 300 writes per five minutes. A sync pass
/// can queue many episode writes, so POSTs to one host leave a second between
/// them, shared by every transport in the process.
fn pace_post(host: &str) {
    static LAST: std::sync::Mutex<Vec<(String, std::time::Instant)>> =
        std::sync::Mutex::new(Vec::new());
    const SPACING: Duration = Duration::from_millis(1050);
    let wait = {
        let mut last = LAST.lock().unwrap();
        let now = std::time::Instant::now();
        let slot = match last.iter().position(|(h, _)| h == host) {
            Some(i) => i,
            None => {
                last.push((host.to_owned(), now - SPACING));
                last.len() - 1
            }
        };
        let next = (last[slot].1 + SPACING).max(now);
        last[slot].1 = next;
        next - now
    };
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
}
/// Hosts whose request quota is used up, with when it resets. MDBList's
/// free tier is a daily quota: once `X-RateLimit-Remaining` hits 0 every
/// further call fails until the reset, so none are sent until then.
static QUOTA: std::sync::Mutex<Vec<(String, std::time::SystemTime)>> =
    std::sync::Mutex::new(Vec::new());

/// Seconds until a quota reset given as Unix seconds or as seconds from now.
fn reset_in(value: u64, now_secs: u64) -> u64 {
    if value > 1_000_000_000 {
        value.saturating_sub(now_secs)
    } else {
        value
    }
    .clamp(1, 86_400)
}

fn quota_wait(host: &str) -> Option<u64> {
    let now = std::time::SystemTime::now();
    let mut quota = QUOTA.lock().unwrap();
    quota.retain(|(_, until)| *until > now);
    quota
        .iter()
        .find(|(h, _)| h == host)
        .and_then(|(_, until)| until.duration_since(now).ok())
        .map(|left| left.as_secs().max(1))
}

impl Transport for HttpsTransport {
    fn send(&self, request: Request) -> Result<Response, ApiError> {
        let url = url::Url::parse(&request.url).map_err(|_| ApiError::InvalidInput)?;
        if url.scheme() != "https"
            || !matches!(
                url.host_str(),
                Some("api.simkl.com" | "api.mdblist.com" | "api.trakt.tv" | "auth.trakt.tv")
            )
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.fragment().is_some()
        {
            return Err(ApiError::InvalidInput);
        }
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|_| ApiError::InvalidInput)?;
        let host = url.host_str().unwrap_or_default().to_owned();
        if let Some(retry_after) = quota_wait(&host) {
            return Err(ApiError::RateLimited { retry_after });
        }
        if method == reqwest::Method::POST {
            pace_post(url.host_str().unwrap_or_default());
        }
        let trakt_host = matches!(url.host_str(), Some("api.trakt.tv" | "auth.trakt.tv"));
        if trakt_host != request.trakt_client_id.is_some() {
            return Err(ApiError::InvalidInput);
        }
        let mut builder = self.client.request(method, url);
        if let Some(client_id) = &request.trakt_client_id {
            validate_client_id(client_id)?;
            builder = builder
                .header("trakt-api-key", client_id)
                .header("trakt-api-version", "2")
                .header("content-type", "application/json");
        }
        if let Some(token) = &request.bearer {
            builder = builder.bearer_auth(token.expose());
        }
        if let Some(body) = &request.body {
            builder = builder.json(body);
        }
        let mut response = builder.send().map_err(|_| ApiError::Offline)?;
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
        };
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let quota_reset = header("x-ratelimit-reset").map(|value| reset_in(value, now_secs));
        let exhausted = header("x-ratelimit-remaining") == Some(0) || status == 429;
        if exhausted && let Some(wait) = quota_reset {
            let until = std::time::SystemTime::now() + Duration::from_secs(wait);
            let mut quota = QUOTA.lock().unwrap();
            quota.retain(|(h, _)| *h != host);
            quota.push((host.clone(), until));
        }
        let retry_after = header("retry-after").or(if status == 429 { quota_reset } else { None });
        let has_more = response
            .headers()
            .get("x-has-more")
            .is_some_and(|h| h == "true");
        let pagination_header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
        };
        let pagination = pagination_header("x-pagination-page")
            .zip(pagination_header("x-pagination-page-count"));
        let mut bytes = zeroize::Zeroizing::new(Vec::new());
        response
            .by_ref()
            .take(MAX_BODY + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ApiError::Offline)?;
        if bytes.len() as u64 > MAX_BODY {
            return Err(ApiError::InvalidResponse);
        }
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(_) if !(200..300).contains(&status) => Value::Null,
                Err(_) => return Err(ApiError::InvalidResponse),
            }
        };
        Ok(Response {
            status,
            retry_after,
            has_more,
            pagination,
            body,
        })
    }
}
fn checked(response: Response) -> Result<Response, ApiError> {
    match response.body.get("error").and_then(Value::as_str) {
        Some("authorization_pending") => return Err(ApiError::Pending),
        Some("slow_down") => return Err(ApiError::SlowDown),
        Some("expired_token" | "access_denied") => return Err(ApiError::Expired),
        _ => {}
    }
    match response.status {
        200..=299 if response.body.get("error").is_some_and(contains_failure) => {
            Err(ApiError::Rejected)
        }
        200..=299 => Ok(response),
        401 | 403 | 412 => Err(ApiError::Authentication),
        429 => Err(ApiError::RateLimited {
            retry_after: response.retry_after.unwrap_or(60).clamp(1, 86400),
        }),
        500..=599 => Err(ApiError::Offline),
        _ => Err(ApiError::Rejected),
    }
}
struct SimklCache {
    credentials: Credentials,
    activities: Value,
    titles: Vec<RemoteTitle>,
}
pub struct Client {
    transport: Arc<dyn Transport>,
    simkl: Mutex<Option<SimklCache>>,
    trakt_movies: Mutex<Vec<trakt::MovieSummary>>,
}
impl Client {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            simkl: Mutex::new(None),
            trakt_movies: Mutex::new(Vec::new()),
        }
    }
    fn request(
        &self,
        credentials: &Credentials,
        method: &'static str,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Response, ApiError> {
        validate_credentials(credentials)?;
        let base = match credentials.service {
            Service::Simkl => "https://api.simkl.com",
            Service::MdbList => "https://api.mdblist.com",
            Service::Trakt => "https://api.trakt.tv",
        };
        let mut url =
            url::Url::parse(&format!("{base}{path}")).map_err(|_| ApiError::InvalidInput)?;
        let bearer = match credentials.service {
            Service::Trakt => Some(credentials.token.clone()),
            Service::Simkl => {
                url.query_pairs_mut()
                    .append_pair("client_id", &credentials.client_id)
                    .append_pair("app-name", "nova")
                    .append_pair("app-version", env!("CARGO_PKG_VERSION"));
                Some(credentials.token.clone())
            }
            Service::MdbList => {
                url.query_pairs_mut()
                    .append_pair("apikey", credentials.token.expose());
                None
            }
        };
        for (k, v) in query {
            url.query_pairs_mut().append_pair(k, v);
        }
        let response = self.transport.send(Request {
            method,
            url: url.into(),
            bearer,
            trakt_client_id: (credentials.service == Service::Trakt)
                .then(|| credentials.client_id.clone()),
            body,
        })?;
        // Trakt explicitly rejects a just-recorded duplicate scrobble with
        // 409. It is already delivered, so retries must not create more plays.
        if credentials.service == Service::Trakt
            && path == "/scrobble/stop"
            && response.status == 409
            && response.body["watched_at"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        {
            return Ok(response);
        }
        checked(response)
    }
    pub fn verify(&self, credentials: &Credentials) -> Result<Account, ApiError> {
        let value = self
            .request(
                credentials,
                "GET",
                match credentials.service {
                    Service::Simkl | Service::Trakt => "/users/settings",
                    Service::MdbList => "/user",
                },
                &[],
                None,
            )?
            .body;
        let (id, name) = match credentials.service {
            Service::Simkl => (&value["account"]["id"], &value["user"]["name"]),
            Service::Trakt => (
                &value["user"]["ids"]["uuid"],
                value["user"]
                    .get("name")
                    .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                    .unwrap_or(&value["user"]["username"]),
            ),
            Service::MdbList => (
                &value["user_id"],
                value
                    .get("username")
                    .or_else(|| value.get("name"))
                    .unwrap_or(&Value::Null),
            ),
        };
        let id = if let Some(id) = id.as_u64().filter(|n| *n > 0) {
            id.to_string()
        } else {
            string(id)?
        };
        Ok(Account {
            id,
            name: string(name)?,
        })
    }
    /// Only restore after verify confirms the same account that owns this baseline.
    /// Keep this snapshot device-local, separate from cross-device preferences.
    pub fn restore_simkl_checkpoint(
        &self,
        credentials: &Credentials,
        checkpoint: SimklCheckpoint,
    ) -> Result<(), ApiError> {
        if credentials.service != Service::Simkl {
            return Err(ApiError::Unsupported);
        }
        validate_credentials(credentials)?;
        string(&checkpoint.activities["all"])?;
        if checkpoint.titles.len() > MAX_TITLES
            || checkpoint.titles.iter().any(|t| {
                !t.ids.valid()
                    || t.episodes.len() > MAX_TITLES
                    || t.progress
                        .is_some_and(|p| !p.is_finite() || !(0.0..=100.0).contains(&p))
            })
        {
            return Err(ApiError::InvalidInput);
        }
        *self.simkl.lock().map_err(|_| ApiError::Offline)? = Some(SimklCache {
            credentials: credentials.clone(),
            activities: checkpoint.activities,
            titles: checkpoint.titles,
        });
        Ok(())
    }
    pub fn simkl_checkpoint(&self, credentials: &Credentials) -> Option<SimklCheckpoint> {
        let cache = self.simkl.lock().ok()?;
        let c = cache.as_ref()?;
        if credentials.service != Service::Simkl
            || c.credentials.client_id != credentials.client_id
            || c.credentials.token != credentials.token
        {
            return None;
        }
        Some(SimklCheckpoint {
            activities: c.activities.clone(),
            titles: c.titles.clone(),
        })
    }
    /// Simkl checks activities before deltas and reconciles removal timestamps.
    /// Retain the Client for the signed-in session so repeated calls are incremental.
    pub fn library(&self, credentials: &Credentials) -> Result<Vec<RemoteTitle>, ApiError> {
        match credentials.service {
            Service::Simkl => self.simkl_library(credentials),
            Service::Trakt => self.trakt_library(credentials),
            Service::MdbList => {
                let mut titles = Vec::new();
                for (path, status) in [
                    ("/watchlist/items", ListStatus::Planning),
                    ("/sync/collection", ListStatus::Planning),
                    ("/sync/watched", ListStatus::Completed),
                ] {
                    let rows = self.mdb_pages(credentials, path, status)?;
                    merge_titles(&mut titles, rows);
                }
                let playback = self
                    .request(credentials, "GET", "/sync/playback", &[], None)?
                    .body;
                apply_playback(&mut titles, &playback)?;
                if titles.len() > MAX_TITLES {
                    return Err(ApiError::InvalidResponse);
                }
                Ok(titles)
            }
        }
    }
    fn simkl_library(&self, credentials: &Credentials) -> Result<Vec<RemoteTitle>, ApiError> {
        let mut cache = self.simkl.lock().map_err(|_| ApiError::Offline)?;
        if cache.as_ref().is_some_and(|c| {
            c.credentials.client_id != credentials.client_id
                || c.credentials.token != credentials.token
        }) {
            *cache = None;
        }
        let activities = self
            .request(credentials, "GET", "/sync/activities", &[], None)?
            .body;
        string(&activities["all"])?;
        if let Some(c) = cache.as_ref()
            && c.activities["all"] == activities["all"]
        {
            return Ok(c.titles.clone());
        }
        let mut titles = cache.as_ref().map(|c| c.titles.clone()).unwrap_or_default();
        let mut query = vec![
            ("extended", "full".to_owned()),
            ("include_all_episodes", "original".to_owned()),
        ];
        if let Some(c) = cache.as_ref() {
            query.push(("date_from", string(&c.activities["all"])?));
            let value = self
                .request(credentials, "GET", "/sync/all-items", &query, None)?
                .body;
            let changed = parse_titles(&value, ListStatus::Planning, true)?;
            // Each Simkl delta row is the authoritative complete title state,
            // including unwatching episodes. Do not union stale episode rows.
            titles.retain(|old| !changed.iter().any(|row| same_title(old, row)));
            merge_titles(&mut titles, changed);
            let removed = ["tv_shows", "movies", "anime"].iter().any(|kind| {
                c.activities[kind]["removed_from_list"] != activities[kind]["removed_from_list"]
            });
            if removed {
                let value = self
                    .request(
                        credentials,
                        "GET",
                        "/sync/all-items",
                        &[("extended", "ids_only".to_owned())],
                        None,
                    )?
                    .body;
                let current = parse_titles(&value, ListStatus::Planning, true)?;
                titles.retain(|t| current.iter().any(|r| same_title(t, r)));
            }
        } else {
            // Simkl explicitly requests sequential initial per-type pulls.
            for kind in ["shows", "movies", "anime"] {
                let value = self
                    .request(
                        credentials,
                        "GET",
                        &format!("/sync/all-items/{kind}"),
                        &query,
                        None,
                    )?
                    .body;
                merge_titles(
                    &mut titles,
                    parse_titles(&value, ListStatus::Planning, true)?,
                );
            }
        }
        let playback = self
            .request(credentials, "GET", "/sync/playback", &[], None)?
            .body;
        for title in &mut titles {
            title.progress = None;
            title.playback_episode = None;
        }
        apply_playback(&mut titles, &playback)?;
        if titles.len() > MAX_TITLES {
            return Err(ApiError::InvalidResponse);
        }
        *cache = Some(SimklCache {
            credentials: credentials.clone(),
            activities,
            titles: titles.clone(),
        });
        Ok(titles)
    }
    fn mdb_pages(
        &self,
        credentials: &Credentials,
        path: &str,
        status: ListStatus,
    ) -> Result<Vec<RemoteTitle>, ApiError> {
        let mut result = Vec::new();
        let mut cursor: Option<String> = None;
        let mut offset = 0usize;
        for _ in 0..MAX_PAGES {
            let mut query = vec![("limit", "1000".to_owned())];
            if let Some(c) = cursor.as_ref() {
                query.push(("cursor", c.clone()));
            } else {
                query.push(("offset", offset.to_string()));
            }
            let response = self.request(credentials, "GET", path, &query, None)?;
            let count = ["movies", "shows", "episodes", "seasons"]
                .iter()
                .filter_map(|k| response.body[k].as_array())
                .map(Vec::len)
                .sum::<usize>();
            merge_titles(&mut result, parse_titles(&response.body, status, false)?);
            if result.len() > MAX_TITLES {
                return Err(ApiError::InvalidResponse);
            }
            let next = response
                .body
                .pointer("/pagination/next_cursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let total = response
                .body
                .pointer("/pagination/total")
                .and_then(Value::as_u64);
            let body_has_more = response
                .body
                .pointer("/pagination/has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if next.is_none()
                && !response.has_more
                && !body_has_more
                && total.is_none_or(|t| (offset + count) as u64 >= t)
            {
                return Ok(result);
            }
            if count == 0 || next.as_ref().is_some_and(|n| Some(n) == cursor.as_ref()) {
                return Err(ApiError::InvalidResponse);
            }
            offset = offset.saturating_add(count);
            cursor = next;
        }
        Err(ApiError::InvalidResponse)
    }
    pub fn set_list_status(
        &self,
        credentials: &Credentials,
        ids: &MediaIds,
        kind: MediaType,
        status: ListStatus,
    ) -> Result<(), ApiError> {
        let mut item = json!({"ids":request_ids(ids,credentials.service)?});
        let path = match credentials.service {
            Service::Simkl => {
                if status == ListStatus::Removed {
                    return Err(ApiError::Unsupported);
                }
                item["to"] = json!(match status {
                    ListStatus::Planning => "plantowatch",
                    ListStatus::Watching => "watching",
                    ListStatus::Completed => "completed",
                    ListStatus::OnHold => "hold",
                    ListStatus::Dropped => "dropped",
                    ListStatus::Removed => unreachable!(),
                });
                "/sync/add-to-list"
            }
            Service::Trakt => match status {
                ListStatus::Planning => "/sync/watchlist",
                ListStatus::Removed => "/sync/watchlist/remove",
                _ => return Err(ApiError::Unsupported),
            },
            Service::MdbList => match status {
                ListStatus::Planning => "/watchlist/items/add",
                ListStatus::Removed => "/watchlist/items/remove",
                _ => return Err(ApiError::Unsupported),
            },
        };
        let body = grouped(kind, item);
        mutation_receipt(
            self.request(credentials, "POST", path, &[], Some(body))?
                .body,
        )
    }
    pub fn set_watched(
        &self,
        credentials: &Credentials,
        ids: &MediaIds,
        kind: MediaType,
        episode: Option<Episode>,
        watched: bool,
        watched_at_secs: Option<u64>,
    ) -> Result<(), ApiError> {
        match episode {
            Some(episode) => self.set_watched_episodes(
                credentials,
                ids,
                kind,
                &[(episode, watched_at_secs)],
                watched,
            ),
            None => {
                if credentials.service == Service::Trakt && kind != MediaType::Movie {
                    return Err(ApiError::InvalidInput);
                }
                let mut item = json!({"ids":request_ids(ids,credentials.service)?});
                // All three services date a play at request time unless told
                // when it happened, which turns imported history into
                // "watched just now".
                if let Some(at) = watched_at_secs.filter(|_| watched).and_then(rfc3339_utc) {
                    item["watched_at"] = Value::from(at);
                }
                self.post_watched(credentials, kind, item, watched)
            }
        }
    }
    /// Many episodes of one show in a single request: one history write per
    /// title instead of one per episode, each episode keeping its own date.
    pub fn set_watched_episodes(
        &self,
        credentials: &Credentials,
        ids: &MediaIds,
        kind: MediaType,
        episodes: &[(Episode, Option<u64>)],
        watched: bool,
    ) -> Result<(), ApiError> {
        if episodes.is_empty() {
            return Ok(());
        }
        for (episode, _) in episodes {
            validate_episode(kind, Some(*episode))?;
        }
        let mut seasons: Vec<(u32, Vec<Value>)> = Vec::new();
        for (episode, at) in episodes {
            let mut entry = json!({"number":episode.number});
            if let Some(at) = at.filter(|_| watched).and_then(rfc3339_utc) {
                entry["watched_at"] = Value::from(at);
            }
            match seasons
                .iter_mut()
                .find(|(number, _)| *number == episode.season)
            {
                Some((_, list)) => list.push(entry),
                None => seasons.push((episode.season, vec![entry])),
            }
        }
        let mut item = json!({"ids":request_ids(ids,credentials.service)?});
        item["seasons"] = Value::Array(
            seasons
                .into_iter()
                .map(|(number, episodes)| json!({"number":number,"episodes":episodes}))
                .collect(),
        );
        self.post_watched(credentials, kind, item, watched)
    }
    fn post_watched(
        &self,
        credentials: &Credentials,
        kind: MediaType,
        item: Value,
        watched: bool,
    ) -> Result<(), ApiError> {
        let path = match (credentials.service, watched) {
            (Service::Simkl | Service::Trakt, true) => "/sync/history",
            (Service::Simkl | Service::Trakt, false) => "/sync/history/remove",
            (Service::MdbList, true) => "/sync/watched",
            (Service::MdbList, false) => "/sync/watched/remove",
        };
        mutation_receipt(
            self.request(credentials, "POST", path, &[], Some(grouped(kind, item)))?
                .body,
        )
    }
    pub fn scrobble(
        &self,
        credentials: &Credentials,
        ids: &MediaIds,
        kind: MediaType,
        episode: Option<Episode>,
        progress: f64,
        action: ScrobbleAction,
    ) -> Result<(), ApiError> {
        if credentials.service == Service::Trakt {
            return self.trakt_scrobble(credentials, ids, kind, episode, progress, action);
        }
        validate_episode(kind, episode)?;
        if !progress.is_finite()
            || !(0.0..=100.0).contains(&progress)
            || (kind != MediaType::Movie && episode.is_none())
        {
            return Err(ApiError::InvalidInput);
        }
        let mut body =
            json!({"progress":progress,"app_name":"Nova","app_version":env!("CARGO_PKG_VERSION")});
        if kind == MediaType::Movie {
            body["movie"] = json!({"ids":request_ids(ids,credentials.service)?});
        } else {
            let ep = episode.ok_or(ApiError::InvalidInput)?;
            body["show"] = json!({"ids":request_ids(ids,credentials.service)?});
            if credentials.service == Service::MdbList {
                body["show"]["season"] = json!(ep.season);
                body["show"]["episode"] = json!(ep.number);
            } else {
                body["episode"] = json!({"season":ep.season,"number":ep.number});
            }
        }
        let action = match action {
            ScrobbleAction::Start => "start",
            ScrobbleAction::Pause => "pause",
            ScrobbleAction::Stop => "stop",
        };
        // MDBList turns a pause at 80% into a play dated now; Nova calls a
        // title watched at 90% and records that itself.
        let query: &[(&str, String)] =
            if credentials.service == Service::MdbList && action == "pause" {
                &[("min_progress", "100".to_owned())]
            } else {
                &[]
            };
        mutation_receipt(
            self.request(
                credentials,
                "POST",
                &format!("/scrobble/{action}"),
                query,
                Some(body),
            )?
            .body,
        )
    }
    pub fn lists(&self, credentials: &Credentials) -> Result<Vec<RemoteList>, ApiError> {
        if credentials.service != Service::MdbList {
            return Err(ApiError::Unsupported);
        }
        let body = self
            .request(credentials, "GET", "/lists/user", &[], None)?
            .body;
        serde_json::from_value(body).map_err(|_| ApiError::InvalidResponse)
    }
    pub fn list_items(
        &self,
        credentials: &Credentials,
        list_id: u64,
    ) -> Result<Vec<RemoteTitle>, ApiError> {
        if credentials.service != Service::MdbList {
            return Err(ApiError::Unsupported);
        }
        if list_id == 0 {
            return Err(ApiError::InvalidInput);
        }
        self.mdb_pages(
            credentials,
            &format!("/lists/{list_id}/items"),
            ListStatus::Planning,
        )
    }
    /// MDBList permits mutations of owned static lists, rejecting dynamic/foreign lists.
    pub fn set_list_item(
        &self,
        credentials: &Credentials,
        list_id: u64,
        ids: &MediaIds,
        kind: MediaType,
        present: bool,
    ) -> Result<(), ApiError> {
        if credentials.service != Service::MdbList {
            return Err(ApiError::Unsupported);
        }
        if list_id == 0 {
            return Err(ApiError::InvalidInput);
        }
        let action = if present { "add" } else { "remove" };
        let body = grouped(kind, request_ids(ids, credentials.service)?);
        mutation_receipt(
            self.request(
                credentials,
                "POST",
                &format!("/lists/{list_id}/items/{action}"),
                &[],
                Some(body),
            )?
            .body,
        )
    }
    /// MDBList's collected library is distinct from its plan-to-watch watchlist.
    pub fn set_collection(
        &self,
        credentials: &Credentials,
        ids: &MediaIds,
        kind: MediaType,
        present: bool,
    ) -> Result<(), ApiError> {
        if credentials.service != Service::MdbList {
            return Err(ApiError::Unsupported);
        }
        let path = if present {
            "/sync/collection"
        } else {
            "/sync/collection/remove"
        };
        let body = grouped(kind, json!({"ids":request_ids(ids, credentials.service)?}));
        mutation_receipt(
            self.request(credentials, "POST", path, &[], Some(body))?
                .body,
        )
    }
    pub fn begin_device(&self, client_id: &str) -> Result<DeviceCode, ApiError> {
        validate_client_id(client_id)?;
        let body = self.device_request(
            "/oauth2/device",
            json!({"client_id":client_id,"scope":"media:read media:write"}),
        )?;
        let code: DeviceCode =
            serde_json::from_value(body).map_err(|_| ApiError::InvalidResponse)?;
        let uri = url::Url::parse(&code.verification_uri).map_err(|_| ApiError::InvalidResponse)?;
        if let Some(complete) = &code.verification_uri_complete {
            validate_verification_uri(complete)?;
        }
        validate_verification_uri(&code.verification_uri)?;
        if uri.scheme() != "https"
            || uri.host_str() != Some("simkl.com")
            || code.expires_in == 0
            || code.expires_in > 3600
            || code.interval == 0
            || code.interval > 60
            || code.user_code.is_empty()
            || code.user_code.len() > 32
        {
            return Err(ApiError::InvalidResponse);
        }
        Ok(code)
    }
    /// Caller enforces expires_in and interval; SlowDown adds five seconds.
    pub fn poll_device(&self, client_id: &str, device_code: &Secret) -> Result<Tokens, ApiError> {
        validate_client_id(client_id)?;
        parse_tokens(self.device_request("/oauth2/token",json!({"grant_type":"urn:ietf:params:oauth:grant-type:device_code","client_id":client_id,"device_code":device_code.expose()}))?)
    }
    /// Persist the returned token pair atomically; refresh invalidates old access tokens.
    pub fn refresh(&self, client_id: &str, refresh_token: &Secret) -> Result<Tokens, ApiError> {
        validate_client_id(client_id)?;
        parse_tokens(self.device_request("/oauth2/token",json!({"grant_type":"refresh_token","client_id":client_id,"refresh_token":refresh_token.expose()}))?)
    }
    fn device_request(&self, path: &str, body: Value) -> Result<Value, ApiError> {
        Ok(checked(self.transport.send(Request {
            method: "POST",
            url: format!("https://api.simkl.com{path}"),
            bearer: None,
            trakt_client_id: None,
            body: Some(body),
        })?)?
        .body)
    }
}
fn validate_verification_uri(value: &str) -> Result<(), ApiError> {
    let uri = url::Url::parse(value).map_err(|_| ApiError::InvalidResponse)?;
    if uri.scheme() != "https"
        || uri.host_str() != Some("simkl.com")
        || !uri.username().is_empty()
        || uri.password().is_some()
        || uri.port().is_some()
    {
        return Err(ApiError::InvalidResponse);
    }
    Ok(())
}
fn validate_credentials(c: &Credentials) -> Result<(), ApiError> {
    Secret::new(c.token.expose().to_owned())?;
    if matches!(c.service, Service::Simkl | Service::Trakt) {
        validate_client_id(&c.client_id)?;
    }
    Ok(())
}
fn validate_client_id(client_id: &str) -> Result<(), ApiError> {
    if client_id.is_empty()
        || client_id.len() > 256
        || !client_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(ApiError::InvalidInput);
    }
    Ok(())
}
fn validate_episode(kind: MediaType, episode: Option<Episode>) -> Result<(), ApiError> {
    if episode.is_some_and(|ep| {
        kind == MediaType::Movie || ep.number == 0 || ep.season > 10000 || ep.number > 100000
    }) {
        return Err(ApiError::InvalidInput);
    }
    Ok(())
}
fn string(v: &Value) -> Result<String, ApiError> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .map(str::to_owned)
        .ok_or(ApiError::InvalidResponse)
}
fn parse_tokens(body: Value) -> Result<Tokens, ApiError> {
    let mut body = body;
    let result = (|| {
        let scope = body["scope"].as_str().ok_or(ApiError::InvalidResponse)?;
        if !scope.split_whitespace().any(|s| s == "media:read")
            || !scope.split_whitespace().any(|s| s == "media:write")
        {
            return Err(ApiError::Authentication);
        }
        let token = Tokens {
            access_token: Secret::new(string(&body["access_token"])?)
                .map_err(|_| ApiError::InvalidResponse)?,
            refresh_token: Secret::new(string(&body["refresh_token"])?)
                .map_err(|_| ApiError::InvalidResponse)?,
            expires_in: body["expires_in"]
                .as_u64()
                .filter(|t| *t > 0)
                .ok_or(ApiError::InvalidResponse)?,
        };
        Ok(token)
    })();
    wipe_json(&mut body);
    result
}
fn request_ids(ids: &MediaIds, service: Service) -> Result<Value, ApiError> {
    if !ids.valid() {
        return Err(ApiError::InvalidInput);
    }
    let mut value = json!({});
    if let Some(v) = &ids.imdb {
        value["imdb"] = json!(v);
    }
    if let Some(v) = ids.tmdb {
        value["tmdb"] = json!(v);
    }
    if let Some(v) = ids.tvdb {
        value["tvdb"] = json!(v);
    }
    if service == Service::Simkl
        && let Some(v) = ids.simkl
    {
        value["simkl"] = json!(v);
    }
    if value.as_object().is_none_or(|o| o.is_empty()) {
        return Err(ApiError::Unsupported);
    }
    Ok(value)
}
fn grouped(kind: MediaType, item: Value) -> Value {
    let key = if kind == MediaType::Movie {
        "movies"
    } else {
        "shows"
    };
    json!({key:[item]})
}
fn contains_failure(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_u64() != Some(0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => o.values().any(contains_failure),
    }
}
fn mutation_receipt(value: Value) -> Result<(), ApiError> {
    // Both APIs report unresolved media inside a successful HTTP response.
    if ["not_found", "errors", "error"]
        .iter()
        .any(|k| value.get(k).is_some_and(contains_failure))
    {
        return Err(ApiError::ItemRejected);
    }
    if value.is_null() || !value.is_object() {
        return Err(ApiError::InvalidResponse);
    }
    Ok(())
}
fn parse_ids(value: &Value, flat: bool) -> Result<MediaIds, ApiError> {
    let ids = value.get("ids").unwrap_or(&Value::Null);
    let number = |v: &Value| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            .filter(|n| *n > 0)
    };
    let result = MediaIds {
        imdb: ids
            .get("imdb")
            .or_else(|| ids.get("imdbid"))
            .or_else(|| value.get("imdb_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        tmdb: number(&ids["tmdb"])
            .or_else(|| number(&ids["tmdbid"]))
            .or_else(|| if flat { number(&value["id"]) } else { None }),
        simkl: number(&ids["simkl"]),
        tvdb: number(&ids["tvdb"])
            .or_else(|| number(&ids["tvdbid"]))
            .or_else(|| number(&value["tvdb_id"])),
    };
    if !result.valid() {
        return Err(ApiError::InvalidResponse);
    }
    Ok(result)
}
fn parse_status(value: &Value, default: ListStatus) -> Result<ListStatus, ApiError> {
    Ok(match value.as_str() {
        None => default,
        Some("plantowatch") => ListStatus::Planning,
        Some("watching") => ListStatus::Watching,
        Some("completed") => ListStatus::Completed,
        Some("hold") => ListStatus::OnHold,
        Some("dropped" | "notinteresting") => ListStatus::Dropped,
        Some("removed") => ListStatus::Removed,
        _ => return Err(ApiError::InvalidResponse),
    })
}
fn episode(value: &Value, season: Option<u32>) -> Result<Episode, ApiError> {
    let s = season
        .or_else(|| value["season"].as_u64().and_then(|n| u32::try_from(n).ok()))
        .ok_or(ApiError::InvalidResponse)?;
    let n = value
        .get("number")
        .or_else(|| value.get("episode"))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or(ApiError::InvalidResponse)?;
    Ok(Episode {
        season: s,
        number: n,
    })
}
/// A service timestamp (`watched_at` / `last_watched_at`) in Unix seconds.
fn watch_date(value: &Value) -> Option<u64> {
    ["watched_at", "last_watched_at"].iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .and_then(parse_rfc3339)
    })
}
fn parse_title(
    row: &Value,
    kind: MediaType,
    default: ListStatus,
    simkl: bool,
) -> Result<RemoteTitle, ApiError> {
    let key = if kind == MediaType::Movie {
        "movie"
    } else {
        "show"
    };
    // MDBList watched episodes nest the parent under episode.show; the
    // episode's own TMDb/TVDB identifiers must never become a show identity.
    let media = row
        .get(key)
        .filter(|value| value.is_object())
        .or_else(|| row.get("anime").filter(|value| value.is_object()))
        .or_else(|| {
            (kind != MediaType::Movie)
                .then(|| row.pointer("/episode/show"))
                .flatten()
                .filter(|value| value.is_object())
        })
        .unwrap_or(row);
    let ids = parse_ids(media, !simkl && media.get("ids").is_none())?;
    let status = parse_status(&row["status"], default)?;
    let mut episodes = Vec::new();
    let mut dates = Vec::new();
    if let Some(seasons) = row
        .get("seasons")
        .filter(|_| simkl || default == ListStatus::Completed)
        .and_then(Value::as_array)
    {
        for season in seasons {
            let number = season["number"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or(ApiError::InvalidResponse)?;
            if let Some(eps) = season["episodes"].as_array() {
                for ep in eps {
                    // Simkl rows in all-items are watched episode rows, while
                    // optional false flags from other sources remain unwatched.
                    if ep.get("watched").and_then(Value::as_bool) != Some(false) {
                        let parsed = episode(ep, Some(number))?;
                        if let Some(at) = watch_date(ep) {
                            dates.push((parsed, at));
                        }
                        episodes.push(parsed);
                    }
                }
            }
        }
    }
    if let Some(eps) = row
        .get("episodes")
        .filter(|_| simkl || default == ListStatus::Completed)
        .and_then(Value::as_array)
    {
        for ep in eps {
            if ep.get("watched").and_then(Value::as_bool) != Some(false) {
                let parsed = episode(ep, Some(1))?;
                if let Some(at) = watch_date(ep) {
                    dates.push((parsed, at));
                }
                episodes.push(parsed);
            }
        }
    }
    if let Some(ep) = row.get("episode").filter(|e| e.is_object())
        && default == ListStatus::Completed
    {
        let parsed = episode(ep, None)?;
        // MDBList episode rows carry the date on the row or the episode.
        if let Some(at) = watch_date(ep).or_else(|| watch_date(row)) {
            dates.push((parsed, at));
        }
        episodes.push(parsed);
    }
    let watched = kind == MediaType::Movie && status == ListStatus::Completed;
    let title = media
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if title.len() > 4096 || episodes.len() > MAX_TITLES {
        return Err(ApiError::InvalidResponse);
    }
    Ok(RemoteTitle {
        ids,
        media_type: kind,
        title,
        year: media
            .get("year")
            .or_else(|| media.get("release_year"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        status,
        episodes,
        watched,
        progress: None,
        playback_episode: None,
        episode_watched_at: dates,
        watched_at_secs: watched
            .then(|| watch_date(row).or_else(|| watch_date(media)))
            .flatten(),
    })
}
fn parse_titles(
    value: &Value,
    status: ListStatus,
    simkl: bool,
) -> Result<Vec<RemoteTitle>, ApiError> {
    // Simkl answers an empty category or an unchanged delta with `null`.
    if simkl && value.is_null() {
        return Ok(Vec::new());
    }
    if !value.is_object() {
        return Err(ApiError::InvalidResponse);
    }
    if !simkl
        && !["movies", "shows", "episodes", "seasons"]
            .iter()
            .any(|k| value.get(k).is_some())
    {
        return Err(ApiError::InvalidResponse);
    }
    let mut result = Vec::new();
    for (key, kind) in [
        ("movies", MediaType::Movie),
        ("shows", MediaType::Show),
        ("anime", MediaType::Anime),
        ("episodes", MediaType::Show),
    ] {
        if let Some(rows) = value.get(key).filter(|v| !v.is_null()) {
            for row in rows.as_array().ok_or(ApiError::InvalidResponse)? {
                let mut title = parse_title(row, kind, status, simkl)?;
                if key == "episodes" && status == ListStatus::Completed && title.episodes.is_empty()
                {
                    title.episodes.push(episode(row, None)?);
                }
                merge_titles(&mut result, vec![title]);
                if result.len() > MAX_TITLES {
                    return Err(ApiError::InvalidResponse);
                }
            }
        }
    }
    Ok(result)
}
fn same_title(left: &RemoteTitle, right: &RemoteTitle) -> bool {
    // IMDb/TMDb movie and show namespaces cannot be interchanged.
    (left.media_type == MediaType::Movie) == (right.media_type == MediaType::Movie)
        && left.ids.matches(&right.ids)
}
fn merge_titles(target: &mut Vec<RemoteTitle>, rows: Vec<RemoteTitle>) {
    for mut row in rows {
        if let Some(old) = target.iter_mut().find(|old| same_title(old, &row)) {
            if row.title.is_empty() {
                row.title = old.title.clone();
            }
            row.ids.imdb = row.ids.imdb.or_else(|| old.ids.imdb.clone());
            row.ids.tmdb = row.ids.tmdb.or(old.ids.tmdb);
            row.ids.simkl = row.ids.simkl.or(old.ids.simkl);
            row.ids.tvdb = row.ids.tvdb.or(old.ids.tvdb);
            // Episode rows from MDBList arrive separately from collection rows;
            // Simkl's complete per-title replacement is handled before this call.
            for ep in &old.episodes {
                if !row.episodes.contains(ep) {
                    row.episodes.push(*ep);
                }
            }
            for (ep, at) in &old.episode_watched_at {
                match row.episode_watched_at.iter_mut().find(|(e, _)| e == ep) {
                    Some((_, newer)) => *newer = (*newer).max(*at),
                    None => row.episode_watched_at.push((*ep, *at)),
                }
            }
            row.watched_at_secs = row.watched_at_secs.max(old.watched_at_secs);
            *old = row;
        } else {
            target.push(row);
        }
    }
}
fn apply_playback(target: &mut Vec<RemoteTitle>, value: &Value) -> Result<(), ApiError> {
    let owned;
    let rows = if let Some(rows) = value.as_array() {
        rows
    } else if value.is_object() {
        owned = ["movies", "shows", "anime"]
            .iter()
            .filter_map(|k| value[k].as_array())
            .flat_map(|a| a.iter().cloned())
            .collect::<Vec<_>>();
        &owned
    } else {
        return Err(ApiError::InvalidResponse);
    };
    for row in rows {
        let progress = row["progress"]
            .as_f64()
            .filter(|p| p.is_finite() && (0.0..=100.0).contains(p))
            .ok_or(ApiError::InvalidResponse)?;
        let kind = if row.get("movie").is_some_and(|m| m.is_object()) {
            MediaType::Movie
        } else if row.get("anime").is_some_and(|a| a.is_object()) {
            MediaType::Anime
        } else {
            MediaType::Show
        };
        let mut title = parse_title(row, kind, ListStatus::Watching, false)?;
        title.progress = Some(progress);
        title.playback_episode = row
            .get("episode")
            .filter(|e| e.is_object())
            .map(|e| episode(e, None))
            .transpose()?;
        if let Some(old) = target.iter_mut().find(|old| same_title(old, &title)) {
            old.progress = title.progress;
            old.playback_episode = title.playback_episode;
        } else {
            target.push(title);
        }
    }
    Ok(())
}

/// `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)` as Unix seconds; `None` when it is
/// not such a timestamp or lies before 1970.
fn parse_rfc3339(text: &str) -> Option<u64> {
    let text = text.trim();
    let b = text.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        zone if zone.len() == 6
            && matches!(zone.as_bytes()[0], b'+' | b'-')
            && zone.as_bytes()[3] == b':' =>
        {
            let hours = zone[1..3].parse::<i64>().ok()?;
            let minutes = zone[4..6].parse::<i64>().ok()?;
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            sign * (hours * 3_600 + minutes * 60)
        }
        _ => return None,
    };
    // Days since 1970-01-01 from a civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    u64::try_from(secs).ok().filter(|s| *s > 0)
}

/// Seconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ`; `None` for 0 or
/// dates past year 9999.
fn rfc3339_utc(secs: u64) -> Option<String> {
    if secs == 0 || secs > 253_402_300_799 {
        return None;
    }
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn service_timestamps_parse_to_unix_seconds() {
        assert_eq!(parse_rfc3339("2025-10-20T10:00:00Z"), Some(1_760_954_400));
        assert_eq!(
            parse_rfc3339("2025-10-20T10:00:00.000Z"),
            Some(1_760_954_400)
        );
        assert_eq!(
            parse_rfc3339("2025-10-20T12:00:00+02:00"),
            Some(1_760_954_400)
        );
        assert_eq!(parse_rfc3339("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_rfc3339("2025-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("yesterday"), None);
        for secs in [1_u64, 951_782_400, 1_760_954_400, 4_102_444_799] {
            assert_eq!(parse_rfc3339(&rfc3339_utc(secs).unwrap()), Some(secs));
        }
    }

    #[test]
    fn imported_titles_keep_their_watch_dates() {
        let show = parse_title(
            &json!({
                "show": {"title": "S", "ids": {"tmdb": 1}},
                "seasons": [{"number": 1, "episodes": [
                    {"number": 1, "last_watched_at": "2025-10-20T10:00:00.000Z", "plays": 1},
                    {"number": 2, "plays": 1}
                ]}]
            }),
            MediaType::Show,
            ListStatus::Completed,
            false,
        )
        .unwrap();
        let first = Episode {
            season: 1,
            number: 1,
        };
        let second = Episode {
            season: 1,
            number: 2,
        };
        assert_eq!(show.watched_at(Some(first)), Some(1_760_954_400));
        assert_eq!(show.watched_at(Some(second)), None);
        let movie = parse_title(
            &json!({"movie": {"title": "M", "ids": {"tmdb": 2}}, "last_watched_at": "2025-10-20T10:00:00Z"}),
            MediaType::Movie,
            ListStatus::Completed,
            false,
        )
        .unwrap();
        assert_eq!(movie.watched_at(None), Some(1_760_954_400));
    }

    #[test]
    fn watch_dates_are_rfc3339_utc() {
        assert_eq!(rfc3339_utc(0), None);
        assert_eq!(
            rfc3339_utc(1_760_954_400).as_deref(),
            Some("2025-10-20T10:00:00Z")
        );
        assert_eq!(
            rfc3339_utc(951_782_400).as_deref(),
            Some("2000-02-29T00:00:00Z")
        );
        assert_eq!(rfc3339_utc(1).as_deref(), Some("1970-01-01T00:00:01Z"));
    }

    use super::*;
    use std::collections::VecDeque;
    #[derive(Default)]
    struct Fake {
        requests: Mutex<Vec<Request>>,
        responses: Mutex<VecDeque<Response>>,
    }
    impl Fake {
        fn push(&self, value: Value) {
            self.responses.lock().unwrap().push_back(Response {
                status: 200,
                retry_after: None,
                has_more: false,
                pagination: None,
                body: value,
            });
        }
    }
    impl Transport for Fake {
        fn send(&self, r: Request) -> Result<Response, ApiError> {
            self.requests.lock().unwrap().push(r);
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(ApiError::Offline)
        }
    }
    fn credentials(service: Service) -> Credentials {
        Credentials {
            service,
            client_id: "nova-client".into(),
            token: Secret::new("private-token".into()).unwrap(),
        }
    }
    fn ids() -> MediaIds {
        MediaIds {
            imdb: Some("tt0903747".into()),
            ..Default::default()
        }
    }
    #[test]
    fn simkl_null_is_an_empty_result_but_mdblist_null_is_invalid() {
        assert!(
            parse_titles(&Value::Null, ListStatus::Planning, true)
                .unwrap()
                .is_empty()
        );
        assert!(parse_titles(&Value::Null, ListStatus::Planning, false).is_err());
    }

    #[test]
    fn trakt_verifies_immutable_uuid_and_sends_registered_client_headers() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"user":{"name":null,"username":"viewer","ids":{"uuid":"stable-owner","slug":"changeable-name"}}}));
        let client = Client::new(fake.clone());
        let account = client.verify(&credentials(Service::Trakt)).unwrap();
        assert_eq!(account.id, "stable-owner");
        assert_eq!(account.name, "viewer");
        let requests = fake.requests.lock().unwrap();
        assert_eq!(requests[0].url, "https://api.trakt.tv/users/settings");
        assert_eq!(requests[0].trakt_client_id.as_deref(), Some("nova-client"));
        assert_eq!(
            requests[0].bearer.as_ref().unwrap().expose(),
            "private-token"
        );
        assert!(!requests[0].url.contains("private-token"));
    }
    #[test]
    fn trakt_device_flow_uses_current_auth_host_public_client_and_code_field() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"device_code":"private-device","user_code":"ABCD1234","verification_url":"https://auth.trakt.tv/activate","expires_in":600,"interval":5}));
        fake.push(json!({"access_token":"private-access","refresh_token":"private-refresh","token_type":"Bearer","scope":"public","expires_in":604800}));
        fake.push(json!({"access_token":"new-access","refresh_token":"new-refresh","token_type":"Bearer","expires_in":604800}));
        let client = Client::new(fake.clone());
        let code = client.begin_trakt_device("nova-client").unwrap();
        let tokens = client
            .poll_trakt_device("nova-client", &code.device_code)
            .unwrap();
        client
            .refresh_trakt("nova-client", &tokens.refresh_token)
            .unwrap();
        let requests = fake.requests.lock().unwrap();
        assert_eq!(requests[0].url, "https://auth.trakt.tv/oauth/device/code");
        assert_eq!(requests[1].body.as_ref().unwrap()["code"], "private-device");
        assert!(
            requests
                .iter()
                .all(|r| r.body.as_ref().unwrap().get("client_secret").is_none())
        );
        assert_eq!(
            requests[2].body.as_ref().unwrap()["refresh_token"],
            "private-refresh"
        );
        assert_eq!(
            requests[2].body.as_ref().unwrap()["redirect_uri"],
            "urn:ietf:wg:oauth:2.0:oob"
        );
        drop(requests);
        for (status, error) in [
            (400, ApiError::Pending),
            (429, ApiError::SlowDown),
            (418, ApiError::Expired),
            (410, ApiError::Expired),
        ] {
            fake.responses.lock().unwrap().push_back(Response {
                status,
                retry_after: None,
                has_more: false,
                pagination: None,
                body: Value::Null,
            });
            assert!(
                matches!(client.poll_trakt_device("nova-client",&code.device_code),Err(e) if e == error)
            );
        }
    }
    #[test]
    fn trakt_library_paginates_actual_limits_and_never_expands_unwatched_episodes() {
        let fake = Arc::new(Fake::default());
        fake.responses.lock().unwrap().push_back(Response {
            status: 200,
            retry_after: None,
            has_more: false,
            pagination: Some((1, 2)),
            body: json!([{"movie":{"title":"First","ids":{"imdb":"tt1111111"}}}]),
        });
        fake.responses.lock().unwrap().push_back(Response {
            status: 200,
            retry_after: None,
            has_more: false,
            pagination: Some((2, 2)),
            body: json!([{"movie":{"title":"Second","ids":{"imdb":"tt2222222"}}}]),
        });
        fake.push(json!([])); // watched movies
        fake.push(json!([])); // watchlist shows
        fake.push(json!([{"show":{"title":"Show","ids":{"imdb":"tt0903747"}},"seasons":[{"number":0,"episodes":[{"number":1,"plays":1}]},{"number":1,"episodes":[{"number":1,"plays":1},{"number":2,"plays":0}]}]}]));
        fake.push(json!([])); // next watched-show page
        fake.push(json!([{"progress":40.0,"show":{"ids":{"imdb":"tt0903747"}},"episode":{"season":1,"number":2}},{"progress":20.0,"show":{"ids":{"imdb":"tt0903747"}},"episode":{"season":1,"number":1}}]));
        fake.push(json!([])); // next playback page
        let titles = Client::new(fake.clone())
            .library(&credentials(Service::Trakt))
            .unwrap();
        assert_eq!(titles.len(), 3);
        let show = titles
            .iter()
            .find(|t| t.media_type == MediaType::Show)
            .unwrap();
        assert_eq!(
            show.episodes,
            vec![
                Episode {
                    season: 0,
                    number: 1
                },
                Episode {
                    season: 1,
                    number: 1
                }
            ]
        );
        assert_eq!(show.progress, Some(40.0));
        assert_eq!(
            show.playback_episode,
            Some(Episode {
                season: 1,
                number: 2
            })
        );
        let requests = fake.requests.lock().unwrap();
        assert!(requests[1].url.contains("page=2"));
        assert!(requests[4].url.contains("extended=progress"));
    }
    #[test]
    fn trakt_scrobble_resolves_exact_episode_and_rejects_wrong_numbering() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"season":2,"number":3,"ids":{"trakt":1234}}));
        fake.push(json!({"action":"start"}));
        let client = Client::new(fake.clone());
        let c = credentials(Service::Trakt);
        client
            .scrobble(
                &c,
                &ids(),
                MediaType::Show,
                Some(Episode {
                    season: 2,
                    number: 3,
                }),
                23.0,
                ScrobbleAction::Start,
            )
            .unwrap();
        {
            let r = fake.requests.lock().unwrap();
            assert_eq!(
                r[0].url,
                "https://api.trakt.tv/shows/tt0903747/seasons/2/episodes/3"
            );
            assert_eq!(r[1].body.as_ref().unwrap()["episode"]["ids"]["trakt"], 1234);
            assert!(r[1].body.as_ref().unwrap().get("show").is_none());
        }
        fake.push(json!({"season":1,"number":3,"ids":{"trakt":1234}}));
        assert_eq!(
            client.scrobble(
                &c,
                &ids(),
                MediaType::Show,
                Some(Episode {
                    season: 2,
                    number: 3
                }),
                23.0,
                ScrobbleAction::Pause
            ),
            Err(ApiError::InvalidResponse)
        );
        assert_eq!(fake.requests.lock().unwrap().len(), 3);
        assert_eq!(
            client.set_watched(&c, &ids(), MediaType::Show, None, true, None),
            Err(ApiError::InvalidInput)
        );
    }
    #[test]
    fn trakt_duplicate_stop_is_acknowledged_and_history_writes_are_targeted() {
        let fake = Arc::new(Fake::default());
        fake.push(
            json!({"title":"Verified movie","year":2024,"ids":{"trakt":123,"imdb":"tt0903747"}}),
        );
        fake.responses.lock().unwrap().push_back(Response {
            status: 409,
            retry_after: None,
            has_more: false,
            pagination: None,
            body: json!({"watched_at":"2026-10-20T10:00:00Z","expires_at":"2026-10-20T11:00:00Z"}),
        });
        fake.push(json!({"added":{"episodes":1},"not_found":{"episodes":[]}}));
        let client = Client::new(fake.clone());
        let c = credentials(Service::Trakt);
        client
            .scrobble(
                &c,
                &ids(),
                MediaType::Movie,
                None,
                99.0,
                ScrobbleAction::Stop,
            )
            .unwrap();
        client
            .set_watched(
                &c,
                &ids(),
                MediaType::Show,
                Some(Episode {
                    season: 2,
                    number: 3,
                }),
                true,
                Some(1_760_954_400),
            )
            .unwrap();
        let r = fake.requests.lock().unwrap();
        assert!(r[2].url.ends_with("/sync/history"));
        assert_eq!(
            r[2].body.as_ref().unwrap()["shows"][0]["seasons"][0]["episodes"],
            json!([{"number":3,"watched_at":"2025-10-20T10:00:00Z"}])
        );
    }
    #[test]
    fn quota_resets_accept_epoch_or_relative_seconds() {
        assert_eq!(reset_in(1_760_958_000, 1_760_954_400), 3_600);
        assert_eq!(reset_in(90, 1_760_954_400), 90);
        assert_eq!(reset_in(1_760_954_000, 1_760_954_400), 1);
        assert_eq!(reset_in(500_000, 0), 86_400);
    }
    #[test]
    fn episode_history_is_written_per_title_grouped_by_season() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"added":{"episodes":3},"not_found":{"episodes":[]}}));
        let client = Client::new(fake.clone());
        let ep = |season, number| Episode { season, number };
        client
            .set_watched_episodes(
                &credentials(Service::Simkl),
                &ids(),
                MediaType::Show,
                &[
                    (ep(1, 1), Some(1_760_954_400)),
                    (ep(1, 2), None),
                    (ep(2, 1), Some(1_760_954_400)),
                ],
                true,
            )
            .unwrap();
        let r = fake.requests.lock().unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].url.contains("/sync/history"), "{}", r[0].url);
        assert_eq!(
            r[0].body.as_ref().unwrap()["shows"][0]["seasons"],
            json!([
                {"number":1,"episodes":[{"number":1,"watched_at":"2025-10-20T10:00:00Z"},{"number":2}]},
                {"number":2,"episodes":[{"number":1,"watched_at":"2025-10-20T10:00:00Z"}]}
            ])
        );
    }
    #[test]
    fn trakt_movie_scrobbles_validate_and_cache_required_canonical_metadata() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"title":"Canonical title","year":2024,"ids":{"trakt":321,"imdb":"tt0903747","tmdb":555}}));
        for _ in 0..3 {
            fake.push(json!({"action":"accepted"}));
        }
        let client = Client::new(fake.clone());
        for action in [
            ScrobbleAction::Start,
            ScrobbleAction::Pause,
            ScrobbleAction::Stop,
        ] {
            client
                .scrobble(
                    &credentials(Service::Trakt),
                    &ids(),
                    MediaType::Movie,
                    None,
                    50.0,
                    action,
                )
                .unwrap();
        }
        let requests = fake.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            4,
            "only the first event hydrates canonical metadata"
        );
        assert_eq!(requests[0].url, "https://api.trakt.tv/movies/tt0903747");
        for request in &requests[1..] {
            let movie = &request.body.as_ref().unwrap()["movie"];
            assert_eq!(movie["title"], "Canonical title");
            assert_eq!(movie["year"], 2024);
            assert_eq!(movie["ids"]["trakt"], 321);
            assert_eq!(movie["ids"]["imdb"], "tt0903747");
        }
    }
    #[test]
    fn trakt_movie_scrobble_rejects_conflicting_ids_and_invalid_title_or_year() {
        for summary in [
            json!({"title":"Wrong movie","year":2024,"ids":{"trakt":1,"imdb":"tt9999999"}}),
            json!({"title":"","year":2024,"ids":{"trakt":1,"imdb":"tt0903747"}}),
            json!({"title":"Movie","year":null,"ids":{"trakt":1,"imdb":"tt0903747"}}),
            json!({"title":"Movie","year":0,"ids":{"trakt":1,"imdb":"tt0903747"}}),
        ] {
            let fake = Arc::new(Fake::default());
            fake.push(summary);
            assert_eq!(
                Client::new(fake.clone()).scrobble(
                    &credentials(Service::Trakt),
                    &ids(),
                    MediaType::Movie,
                    None,
                    50.0,
                    ScrobbleAction::Start
                ),
                Err(ApiError::InvalidResponse)
            );
            assert_eq!(
                fake.requests.lock().unwrap().len(),
                1,
                "unverified metadata must never authorize a scrobble POST"
            );
        }
        let fake = Arc::new(Fake::default());
        fake.push(json!([{"type":"movie","movie":{"ids":{"trakt":42,"tmdb":99}}}]));
        fake.push(json!({"title":"Typed TMDB movie","year":2025,"ids":{"trakt":42,"tmdb":99}}));
        fake.push(json!({"action":"start"}));
        let ids = MediaIds {
            tmdb: Some(99),
            ..Default::default()
        };
        Client::new(fake.clone())
            .scrobble(
                &credentials(Service::Trakt),
                &ids,
                MediaType::Movie,
                None,
                50.0,
                ScrobbleAction::Start,
            )
            .unwrap();
        let requests = fake.requests.lock().unwrap();
        assert!(requests[0].url.contains("/search/tmdb/99?type=movie"));
        assert_eq!(requests[1].url, "https://api.trakt.tv/movies/42");
    }
    #[test]
    fn trakt_repeated_pages_and_untrusted_device_urls_fail_closed() {
        let fake = Arc::new(Fake::default());
        for _ in 0..2 {
            fake.push(json!([{"movie":{"ids":{"imdb":"tt1111111"}}}]));
        }
        assert_eq!(
            Client::new(fake.clone()).library(&credentials(Service::Trakt)),
            Err(ApiError::InvalidResponse)
        );
        fake.push(json!({"device_code":"private-device","user_code":"ABCD1234","verification_url":"https://example.org/activate","expires_in":600,"interval":5}));
        assert!(matches!(
            Client::new(fake).begin_trakt_device("nova-client"),
            Err(ApiError::InvalidResponse)
        ));
    }
    #[test]
    fn secrets_are_redacted_and_ids_reject_episode_strings() {
        let c = credentials(Service::Simkl);
        assert!(!format!("{c:?}").contains("private-token"));
        assert!(
            !MediaIds {
                imdb: Some("tt0903747:1:2".into()),
                ..Default::default()
            }
            .valid()
        );
        assert!(!MediaIds::default().valid());
    }
    #[test]
    fn history_targets_one_exact_episode_and_rejects_partial_success() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"not_found":{"shows":[{"ids":{"imdb":"tt0903747"}}]}}));
        let client = Client::new(fake.clone());
        assert_eq!(
            client.set_watched(
                &credentials(Service::MdbList),
                &ids(),
                MediaType::Show,
                Some(Episode {
                    season: 2,
                    number: 3
                }),
                true,
                None
            ),
            Err(ApiError::ItemRejected)
        );
        let requests = fake.requests.lock().unwrap();
        assert_eq!(
            requests[0].body.as_ref().unwrap()["shows"][0]["seasons"],
            json!([{"number":2,"episodes":[{"number":3}]}])
        );
        assert!(
            requests[0]
                .url
                .starts_with("https://api.mdblist.com/sync/watched?apikey=")
        );
        assert!(requests[0].bearer.is_none());
    }
    #[test]
    fn unsupported_status_never_sends_network_request() {
        let fake = Arc::new(Fake::default());
        let client = Client::new(fake.clone());
        assert_eq!(
            client.set_list_status(
                &credentials(Service::MdbList),
                &ids(),
                MediaType::Show,
                ListStatus::OnHold
            ),
            Err(ApiError::Unsupported)
        );
        assert!(fake.requests.lock().unwrap().is_empty());
    }
    #[test]
    fn simkl_status_is_per_item_and_auth_has_required_query() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"added":{"shows":1}}));
        Client::new(fake.clone())
            .set_list_status(
                &credentials(Service::Simkl),
                &ids(),
                MediaType::Show,
                ListStatus::Planning,
            )
            .unwrap();
        let requests = fake.requests.lock().unwrap();
        let r = &requests[0];
        assert_eq!(r.body.as_ref().unwrap()["shows"][0]["to"], "plantowatch");
        assert!(r.url.contains("app-name=nova"));
        assert!(r.url.contains("client_id=nova-client"));
        assert_eq!(r.bearer.as_ref().unwrap().expose(), "private-token");
    }
    #[test]
    fn pagination_collects_all_pages_and_detects_repeated_cursor() {
        let fake = Arc::new(Fake::default());
        let page = json!({"movies":[{"id":1,"title":"A","imdb_id":"tt000001"}],"pagination":{"next_cursor":"same","total":2}});
        fake.push(page.clone());
        fake.push(page);
        assert_eq!(
            Client::new(fake).mdb_pages(
                &credentials(Service::MdbList),
                "/watchlist/items",
                ListStatus::Planning
            ),
            Err(ApiError::InvalidResponse)
        );
    }
    #[test]
    fn simkl_unchanged_activities_skip_the_full_library() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"all":"2026-01-01T00:00:00Z"}));
        fake.push(json!({"shows":[]}));
        fake.push(json!({"movies":[]}));
        fake.push(json!({"anime":[]}));
        fake.push(json!([]));
        fake.push(json!({"all":"2026-01-01T00:00:00Z"}));
        let client = Client::new(fake.clone());
        let c = credentials(Service::Simkl);
        assert!(client.library(&c).unwrap().is_empty());
        assert!(client.library(&c).unwrap().is_empty());
        assert_eq!(fake.requests.lock().unwrap().len(), 6);
    }
    #[test]
    fn scrobble_payloads_differ_between_official_apis() {
        for service in [Service::Simkl, Service::MdbList] {
            let fake = Arc::new(Fake::default());
            fake.push(json!({"action":"pause"}));
            Client::new(fake.clone())
                .scrobble(
                    &credentials(service),
                    &ids(),
                    MediaType::Show,
                    Some(Episode {
                        season: 1,
                        number: 2,
                    }),
                    42.0,
                    ScrobbleAction::Pause,
                )
                .unwrap();
            let requests = fake.requests.lock().unwrap();
            let b = requests[0].body.as_ref().unwrap();
            if service == Service::Simkl {
                assert_eq!(b["episode"], json!({"season":1,"number":2}));
            } else {
                assert_eq!(b["show"]["episode"], 2);
                assert!(b.get("episode").is_none());
            }
        }
    }
    #[test]
    fn device_pending_and_rate_limits_are_explicit() {
        let r = Response {
            status: 400,
            retry_after: None,
            has_more: false,
            pagination: None,
            body: json!({"error":"authorization_pending"}),
        };
        assert!(matches!(checked(r), Err(ApiError::Pending)));
        let r = Response {
            status: 429,
            retry_after: Some(120),
            has_more: false,
            pagination: None,
            body: json!({}),
        };
        assert!(matches!(
            checked(r),
            Err(ApiError::RateLimited { retry_after: 120 })
        ));
    }
    #[test]
    fn exact_episode_history_survives_flat_mdblist_rows() {
        let rows=parse_titles(&json!({"episodes":[{"show":{"title":"A","ids":{"tmdb":20}},"episode":{"season":1,"number":3}}]}),ListStatus::Completed,false).unwrap();
        assert_eq!(
            rows[0].episodes,
            vec![Episode {
                season: 1,
                number: 3
            }]
        );
        assert!(!rows[0].watched);
    }
    #[test]
    fn mdblist_library_accepts_documented_watched_and_playback_shapes() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"movies": [], "shows": []}));
        fake.push(json!({"movies": [], "shows": []}));
        fake.push(json!({"episodes": [{
            "last_watched_at": "2025-10-15T20:00:00Z",
            "episode": {
                "season": 1, "number": 1, "ids": {"tmdb": 62085},
                "show": {"title": "Breaking Bad", "year": 2008,
                    "ids": {"tmdb": 1396, "imdb": "tt0903747"}}
            }
        }]}));
        fake.push(json!([
            {"type": "movie", "progress": 45.25,
                "movie": {"title": "The Shawshank Redemption", "year": 1994,
                    "ids": {"imdbid": "tt0111161", "tmdbid": 278}},
                "episode": null, "show": null},
            {"type": "episode", "progress": 68.5, "movie": null,
                "episode": {"season": 1, "number": 3,
                    "ids": {"tmdbid": 63174, "tvdbid": 349232}},
                "show": {"title": "Friends", "year": 1994,
                    "ids": {"imdbid": "tt0108778", "tmdbid": 1668, "tvdbid": 79168}}}
        ]));
        let rows = Client::new(fake.clone())
            .library(&credentials(Service::MdbList))
            .unwrap();
        assert_eq!(rows.len(), 3);
        let watched = rows.iter().find(|row| row.ids.tmdb == Some(1396)).unwrap();
        assert_eq!(watched.title, "Breaking Bad");
        assert_eq!(
            watched.episodes,
            vec![Episode {
                season: 1,
                number: 1
            }]
        );
        assert!(!watched.watched);
        let movie = rows.iter().find(|row| row.ids.tmdb == Some(278)).unwrap();
        assert_eq!(movie.media_type, MediaType::Movie);
        assert_eq!(movie.progress, Some(45.25));
        assert_eq!(movie.playback_episode, None);
        let show = rows.iter().find(|row| row.ids.tmdb == Some(1668)).unwrap();
        assert_eq!(show.ids.tvdb, Some(79168));
        assert_eq!(show.progress, Some(68.5));
        assert_eq!(
            show.playback_episode,
            Some(Episode {
                season: 1,
                number: 3
            })
        );
        assert!(
            show.episodes.is_empty(),
            "a resume point is not watched history"
        );
        assert!(
            rows.iter()
                .all(|row| row.ids.tmdb != Some(62085) && row.ids.tmdb != Some(63174))
        );
        assert_eq!(fake.requests.lock().unwrap().len(), 4);
    }
    #[test]
    fn mdblist_pagination_honors_body_has_more_without_cursor_or_header() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"movies": [{"id": 1, "title": "A"}],
            "pagination": {"has_more": true, "total_movies": 2}}));
        fake.push(json!({"movies": [{"id": 2, "title": "B"}],
            "pagination": {"has_more": false, "total_movies": 2}}));
        let rows = Client::new(fake.clone())
            .mdb_pages(
                &credentials(Service::MdbList),
                "/watchlist/items",
                ListStatus::Planning,
            )
            .unwrap();
        assert_eq!(rows.len(), 2);
        let requests = fake.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].url.contains("offset=1"));
    }
    #[test]
    fn collected_episodes_never_invent_watch_history() {
        let rows = parse_titles(&json!({"episodes":[{"show":{"title":"A","ids":{"tmdb":20}},"episode":{"season":1,"number":3}}]}), ListStatus::Planning, false).unwrap();
        assert!(rows[0].episodes.is_empty());
        assert!(!rows[0].watched);
    }
    #[test]
    fn simkl_unwatched_delta_replaces_previous_episode_snapshot() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"all":"2026-01-01T00:00:00Z"}));
        fake.push(json!({"shows":[{"show":{"title":"A","ids":{"simkl":20}},"status":"watching","seasons":[{"number":1,"episodes":[{"number":3}]}]}]}));
        fake.push(json!({"movies":[]}));
        fake.push(json!({"anime":[]}));
        fake.push(json!([]));
        fake.push(json!({"all":"2026-01-02T00:00:00Z"}));
        fake.push(json!({"shows":[{"show":{"title":"A","ids":{"simkl":20}},"status":"watching","seasons":[]}]}));
        fake.push(json!([]));
        let client = Client::new(fake.clone());
        let c = credentials(Service::Simkl);
        assert_eq!(client.library(&c).unwrap()[0].episodes.len(), 1);
        assert!(client.library(&c).unwrap()[0].episodes.is_empty());
        assert!(
            fake.requests.lock().unwrap()[6]
                .url
                .contains("date_from=2026-01-01")
        );
    }
    #[test]
    fn static_list_uses_flat_ids_while_collection_uses_nested_ids() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"added":1}));
        fake.push(json!({"updated":{"shows":1}}));
        let client = Client::new(fake.clone());
        let c = credentials(Service::MdbList);
        client
            .set_list_item(&c, 10, &ids(), MediaType::Show, true)
            .unwrap();
        client
            .set_collection(&c, &ids(), MediaType::Show, true)
            .unwrap();
        let r = fake.requests.lock().unwrap();
        assert_eq!(r[0].body.as_ref().unwrap()["shows"][0]["imdb"], "tt0903747");
        assert_eq!(
            r[1].body.as_ref().unwrap()["shows"][0]["ids"]["imdb"],
            "tt0903747"
        );
    }
    #[test]
    fn readonly_device_grant_and_untrusted_browser_url_are_rejected() {
        assert!(matches!(
            parse_tokens(
                json!({"access_token":"access","refresh_token":"refresh","expires_in":600,"scope":"media:read"})
            ),
            Err(ApiError::Authentication)
        ));
        assert!(validate_verification_uri("https://user:pass@simkl.com/pin").is_err());
        assert!(validate_verification_uri("https://simkl.com.attacker.example/pin").is_err());
    }
    #[test]
    fn conflicting_shared_identifiers_do_not_merge_titles() {
        let left = MediaIds {
            imdb: Some("tt0903747".into()),
            tmdb: Some(1),
            ..Default::default()
        };
        let right = MediaIds {
            imdb: Some("tt0903747".into()),
            tmdb: Some(2),
            ..Default::default()
        };
        assert!(!left.matches(&right));
    }
    #[test]
    fn restored_checkpoint_checks_only_activities_when_unchanged() {
        let fake = Arc::new(Fake::default());
        fake.push(json!({"all":"2026-01-01T00:00:00Z"}));
        let client = Client::new(fake.clone());
        let c = credentials(Service::Simkl);
        client
            .restore_simkl_checkpoint(
                &c,
                SimklCheckpoint {
                    activities: json!({"all":"2026-01-01T00:00:00Z"}),
                    titles: vec![],
                },
            )
            .unwrap();
        assert!(client.library(&c).unwrap().is_empty());
        assert_eq!(fake.requests.lock().unwrap().len(), 1);
        assert!(client.simkl_checkpoint(&c).is_some());
    }
    #[test]
    fn collected_nested_show_episodes_are_membership_only() {
        let rows = parse_titles(&json!({"shows":[{"show":{"title":"A","ids":{"tmdb":20}},"seasons":[{"number":1,"episodes":[{"number":3}]}]}]}), ListStatus::Planning, false).unwrap();
        assert!(rows[0].episodes.is_empty());
    }
}

#[cfg(test)]
mod transport_identity_tests {
    use super::*;

    #[test]
    fn leaf_and_explicit_app_identity_construct_without_network() {
        assert_eq!(
            HttpsTransport::DEFAULT_USER_AGENT,
            concat!(
                env!("CARGO_PKG_NAME"),
                "/",
                env!("CARGO_PKG_VERSION"),
                " list-services"
            )
        );
        assert!(!HttpsTransport::DEFAULT_USER_AGENT.starts_with("Nova/"));
        assert!(HttpsTransport::new().is_ok());
        assert!(HttpsTransport::with_user_agent("Nova/9.8.7 list-services").is_ok());
    }

    #[test]
    fn invalid_user_agent_is_a_typed_error() {
        for value in ["Nova/1\r\nAuthorization: secret", "Nova/1\n", "Nova/1\0"] {
            assert!(matches!(
                HttpsTransport::with_user_agent(value),
                Err(ApiError::InvalidInput)
            ));
        }
    }
}
