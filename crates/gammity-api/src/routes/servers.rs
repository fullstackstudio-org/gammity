//! Other gammity instances in one dashboard (`ui.servers`).
//!
//! - `GET /servers`: the configured servers. The API token of a server is included only for
//!   admins (the dashboard then calls that server's API directly with `Authorization:
//!   Bearer`); operators and observers get `has_token` only and paste a token of their own.
//!   (Validation keeps user info and queries out of these URLs, so they hold no secret.)
//! - `GET /servers/overview`: this server and every configured one with stream counts and
//!   health, for the "All servers" page. The local server fetches `GET /api/v1/system` of each
//!   remote server itself (with its token, 4 s timeout, all in parallel), so observers see
//!   the overview without ever seeing a token. Results are cached for a few seconds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Extension;
use axum::extract::State;
use axum::response::Response;
use gammity_config::model::UiServer;

use crate::ApiState;
use crate::auth::{Principal, roles};
use crate::dto::{ServerOverview, SystemInfo, UiServerInfo};
use crate::router::ok;

/// Longest a remote server may take to answer.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(4);
/// How long an overview is reused.
const CACHE_FOR: Duration = Duration::from_secs(5);
/// Largest answer accepted from a remote server.
const MAX_REMOTE_BYTES: usize = 1024 * 1024;

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The base URL without a trailing slash.
fn base(url: &str) -> &str {
    url.trim_end_matches('/')
}

/// `GET /servers`.
pub(crate) async fn list(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let config = api.config().config();
    // A token handed out here is usable by whoever receives it, with the role it has on the
    // remote server: only admins (who can read and change the config anyway) get it.
    let may_see_tokens = principal
        .as_ref()
        .is_some_and(|Extension(p)| roles::permits(p.role, roles::Level::Admin));
    let servers: Vec<UiServerInfo> = config
        .ui
        .servers
        .iter()
        .map(|s| UiServerInfo {
            name: s.name.clone(),
            url: base(&s.url).to_owned(),
            has_token: s.token.is_some(),
            token: if may_see_tokens {
                s.token
                    .as_ref()
                    .and_then(|t| t.resolve().ok())
                    .map(|t| t.into_owned())
            } else {
                None
            },
        })
        .collect();
    ok(&api, &servers)
}

type Cached = Option<(Instant, Arc<Vec<ServerOverview>>)>;

fn cache() -> &'static Mutex<Cached> {
    static CACHE: OnceLock<Mutex<Cached>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            crate::auth::backend::install_crypto_provider();
            reqwest::Client::builder()
                .user_agent(gammity_core::USER_AGENT)
                .timeout(REMOTE_TIMEOUT)
                // A redirect could carry the token to another host.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()
        })
        .as_ref()
}

fn summary(name: Option<&str>, url: &str, local: bool, info: &SystemInfo) -> ServerOverview {
    ServerOverview {
        name: name.map(str::to_owned),
        url: url.to_owned(),
        local,
        reachable: true,
        error: None,
        version: Some(info.version.clone()),
        hostname: info.hostname.clone(),
        uptime_s: Some(info.stats.uptime_s),
        streams_total: Some(info.stats.streams_total),
        streams_onair: Some(info.stats.streams_onair),
        streams_error: Some(info.stats.streams_error),
        sessions: Some(info.stats.sessions),
        checked_at_ms: unix_ms(),
    }
}

fn unreachable(server: &UiServer, error: String) -> ServerOverview {
    ServerOverview {
        name: Some(server.name.clone()),
        url: base(&server.url).to_owned(),
        local: false,
        reachable: false,
        error: Some(error),
        version: None,
        hostname: None,
        uptime_s: None,
        streams_total: None,
        streams_onair: None,
        streams_error: None,
        sessions: None,
        checked_at_ms: unix_ms(),
    }
}

/// Asks one remote server for its system summary.
pub(crate) async fn fetch(server: &UiServer) -> ServerOverview {
    let Some(client) = client() else {
        return unreachable(server, "the HTTP client could not be built".into());
    };
    let mut request = client.get(format!("{}/api/v1/system", base(&server.url)));
    if let Some(token) = &server.token {
        match token.resolve() {
            Ok(t) => request = request.bearer_auth(t),
            Err(_) => return unreachable(server, "the token cannot be resolved".into()),
        }
    }
    let response = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            let what = if e.is_timeout() {
                "no answer within 4 s"
            } else if e.is_connect() {
                "cannot connect"
            } else {
                "request failed"
            };
            return unreachable(server, what.into());
        }
    };
    let status = response.status();
    if !status.is_success() {
        let what = match status.as_u16() {
            401 => "the token was refused (401)".to_owned(),
            403 => {
                "access denied (403): check the token's role and the server's allow list".to_owned()
            }
            code => format!("HTTP {code}"),
        };
        return unreachable(server, what);
    }
    let body = match response.bytes().await {
        Ok(b) if b.len() <= MAX_REMOTE_BYTES => b,
        Ok(_) => return unreachable(server, "the answer is too large".into()),
        Err(_) => return unreachable(server, "the answer could not be read".into()),
    };
    #[derive(serde::Deserialize)]
    struct Envelope {
        data: SystemInfo,
    }
    match serde_json::from_slice::<Envelope>(&body) {
        Ok(e) => summary(Some(&server.name), base(&server.url), false, &e.data),
        Err(_) => unreachable(server, "the answer is not a gammity API response".into()),
    }
}

/// The other servers' summaries, from the cache while it is fresh, else fetched (all in
/// parallel, 4 s timeout each) and cached. Shared by `GET /servers/overview` and the Nodes
/// answers.
pub(crate) async fn remote_overviews(servers: &[UiServer]) -> Arc<Vec<ServerOverview>> {
    let fresh = cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(at, _)| at.elapsed() < CACHE_FOR)
        .map(|(_, v)| Arc::clone(v));
    match fresh {
        Some(v) => v,
        None => {
            let results = futures_util::future::join_all(servers.iter().map(fetch)).await;
            let results = Arc::new(results);
            *cache().lock().unwrap_or_else(PoisonError::into_inner) =
                Some((Instant::now(), Arc::clone(&results)));
            results
        }
    }
}

/// The last fetched summaries, however old, without any I/O (`None` before the first fetch).
pub(crate) fn cached_overviews() -> Option<Arc<Vec<ServerOverview>>> {
    cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|(_, v)| Arc::clone(v))
}

/// Whether the cached summaries are older than their lifetime (or there are none).
pub(crate) fn overviews_stale() -> bool {
    cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() >= CACHE_FOR)
}

/// Starts a fetch of the summaries in the background when they are stale and none runs, so a
/// topic that only reads [`cached_overviews`] still gets fresh numbers.
pub(crate) fn refresh_in_background(servers: Vec<UiServer>) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if servers.is_empty() || !overviews_stale() || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let _ = remote_overviews(&servers).await;
        BUSY.store(false, Ordering::Release);
    });
}

/// The summary of the server `name` at `url` among `overviews` (a config change may have
/// removed or changed servers since the cached round).
pub(crate) fn overview_of<'a>(
    overviews: &'a [ServerOverview],
    name: &str,
    url: &str,
) -> Option<&'a ServerOverview> {
    overviews
        .iter()
        .find(|o| o.name.as_deref() == Some(name) && o.url == base(url))
}

/// `GET /servers/overview`.
pub(crate) async fn overview(State(api): State<ApiState>) -> Response {
    let config = api.config().config();
    let remote = remote_overviews(&config.ui.servers).await;
    let mut all = Vec::with_capacity(remote.len() + 1);
    all.push(summary(None, "", true, &api.hub().system_info()));
    // A config change may have removed servers since the cached round.
    all.extend(
        remote
            .iter()
            .filter(|o| {
                config
                    .ui
                    .servers
                    .iter()
                    .any(|s| Some(&s.name) == o.name.as_ref() && base(&s.url) == o.url)
            })
            .cloned(),
    );
    ok(&api, &all)
}
