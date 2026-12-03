//! The play router: serves the HTTP-TS outputs (`/play/{id}` by default), the HLS outputs
//! (`/hls/{id}/index.m3u8` and `/hls/{id}/{n}.ts` by default, see [`hls`]), the DASH
//! outputs (`/dash/{id}/manifest.mpd` by default, see [`dash`]), the Icecast radio
//! outputs (`/radio/{id}` by default, see [`icecast`]) and DVR catch-up over HLS
//! (`/dvr/{stream}/...`, see [`mod@dvr`]).
//!
//! HTTP-TS outputs register their URL path in a [`PlayRegistry`] while they run; this module
//! looks the request path up there, finds the stream's bus through the [`SupervisorView`] and
//! hands the client to the output ([`gammity_output::PlayEndpoint::open_client`]). Sessions
//! are recorded in the registry's `SessionRegistry`.
//!
//! Before a client is accepted, the [`gammity_core::AccessGate`] of the session registry
//! decides ([`gammity_core::AccessDecider`], with an [`AccessRequest`] of protocol `http_ts`).
//! The user of the request (dashboard session cookie or `Authorization: Bearer`) is resolved
//! with the [`AuthState`] set by [`PlayState::with_auth`] and passed in the request; the user
//! of the decision is recorded in the session.
//!
//! The client address is the TCP peer, unless the peer is inside `http.trusted_proxies`: then
//! `X-Forwarded-For` (or `X-Real-IP`) names the client, see [`forwarded_client`]. Headers from
//! any other peer are ignored, so a client cannot choose the address that is recorded and
//! checked.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use arc_swap::ArcSwap;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::Cidr;
use gammity_core::access::{
    AccessProtocol, AccessRequest, NoticeTarget, OnLimit, REASON_REPLACED, supervise,
};
use gammity_core::session::sanitize_query;
use gammity_core::{SessionError, SupervisorView};
use gammity_output::{ClientRequest, ClientStream, PlayRegistry};
use gammity_ts::SourceSwitch;

use crate::auth::AuthState;

#[path = "play_dash.rs"]
mod dash;
#[path = "play_dvr.rs"]
pub(crate) mod dvr;
#[cfg(test)]
pub(crate) use dvr::{DvrFile, parse_file as dvr_parse_file};
#[path = "play_embed.rs"]
mod embed;
#[path = "play_epg.rs"]
mod epg;
#[path = "play_flussonic.rs"]
mod flussonic;
#[path = "play_hls.rs"]
mod hls;
#[path = "play_icecast.rs"]
mod icecast;
#[path = "play_media_sample.rs"]
pub(crate) mod media_sample;
#[path = "play_preview.rs"]
mod preview;
#[path = "play_stream_media.rs"]
pub(crate) mod stream_media;

/// Path prefix of the default play routes; an unknown path below it is a 404, not the SPA.
const PLAY_PREFIX: &str = "/play/";
/// Longest `User-Agent` kept in the session.
const MAX_USER_AGENT: usize = 256;

/// Everything the play router needs.
#[derive(Debug, Clone)]
pub struct PlayState {
    registry: PlayRegistry,
    view: SupervisorView,
    auth: Option<AuthState>,
    /// The XMLTV exports served at `/epg/{id}.xml`.
    exports: Option<gammity_epg::ExportManager>,
    /// `http.trusted_proxies`; shared by all clones, so a config reload reaches every listener.
    trusted_proxies: Arc<ArcSwap<Vec<Cidr>>>,
    /// `http.embed_origins`: the origins whose pages may frame the embeddable player.
    embed_origins: Arc<ArcSwap<Vec<String>>>,
    /// The guide, for `programme-{unix}.m3u8` of the archive routes, see
    /// [`PlayState::with_epg_store`].
    epg: Option<gammity_epg::EpgStore>,
    /// `Access-Control-Allow-Origin` of HLS and DASH responses (`None`: no CORS header).
    cors_origin: Arc<arc_swap::ArcSwapOption<HeaderValue>>,
    /// The DVR catch-up routes (`/dvr/{stream}/...`), see [`PlayState::with_dvr`].
    dvr: Option<Arc<dvr::DvrPlay>>,
    /// Asked once before a play path answers `404`, see [`PlayState::with_miss`].
    miss: Option<Arc<dyn PlayMiss>>,
    /// The streams a passive node of a hot-standby pair does not serve (task 15.12), see
    /// [`PlayState::set_standby_hold`]. Shared by all clones.
    standby: Arc<std::sync::OnceLock<gammity_core::gate::StandbyHold>>,
}

impl PlayState {
    /// A play router state. Access is decided by the gate of the registry's sessions
    /// ([`gammity_core::SessionRegistry::access`]), which admits everybody until a policy is
    /// installed.
    pub fn new(registry: PlayRegistry, view: SupervisorView) -> Self {
        Self {
            registry,
            view,
            auth: None,
            exports: None,
            epg: None,
            embed_origins: Arc::new(ArcSwap::from_pointee(Vec::new())),
            trusted_proxies: Arc::new(ArcSwap::from_pointee(Vec::new())),
            cors_origin: Arc::new(arc_swap::ArcSwapOption::from_pointee(
                HeaderValue::from_static("*"),
            )),
            dvr: None,
            miss: None,
            standby: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// On a node of a hot-standby pair: refuse play requests for the streams `hold` holds
    /// (`503 standby_passive` while passive). Set once; reaches every clone.
    pub fn set_standby_hold(&self, hold: gammity_core::gate::StandbyHold) {
        let _ = self.standby.set(hold);
    }

    /// The answer to a play request for `stream` while the passive node of a pair holds it.
    pub(crate) fn standby_refusal(&self, stream: &str) -> Option<Response> {
        self.standby
            .get()
            .filter(|h| h.holds(stream))
            .map(|_| standby_passive())
    }

    /// Serves DVR catch-up over HLS from the archives of `handle` (AD-19): `/dvr/{stream}/...`
    /// and, with `settings.dvr.flussonic_urls`, `/{stream}/...`, for streams of `config` with a
    /// `dvr` section (see [`mod@dvr`]).
    #[must_use]
    pub fn with_dvr(
        mut self,
        handle: gammity_dvr::DvrHandle,
        config: gammity_config::ConfigStore,
    ) -> Self {
        self.dvr = Some(Arc::new(dvr::DvrPlay::new(handle, config)));
        self
    }

    /// Lets the archive routes resolve `programme-{unix}.m3u8` and `programme-{unix}.ts`
    /// through the guide of `store` (AD-21): a redirect to the programme on air at `unix`.
    /// Without it those names answer `404`.
    #[must_use]
    pub fn with_epg_store(mut self, store: gammity_epg::EpgStore) -> Self {
        self.epg = Some(store);
        self
    }

    /// Sets the `Access-Control-Allow-Origin` value of HLS and DASH responses (default `*`, so
    /// browser players on any site can play); `None` sends no CORS header. A value that is
    /// not a valid header value is ignored. Takes effect at once, on all clones.
    pub fn set_cors_origin(&self, origin: Option<&str>) {
        match origin {
            None => self.cors_origin.store(None),
            Some(o) => {
                if let Ok(v) = HeaderValue::from_str(o) {
                    self.cors_origin.store(Some(Arc::new(v)));
                }
            }
        }
    }

    /// Sets the networks whose `X-Forwarded-For` / `X-Real-IP` headers are believed
    /// (`http.trusted_proxies`). Takes effect for the next client, on all clones of this state.
    pub fn set_trusted_proxies(&self, proxies: Vec<Cidr>) {
        self.trusted_proxies.store(Arc::new(proxies));
    }

    /// Sets the origins whose pages may show the embeddable player in a frame
    /// (`http.embed_origins`). Takes effect for the next page, on all clones of this state.
    pub fn set_embed_origins(&self, origins: Vec<String>) {
        self.embed_origins.store(Arc::new(origins));
    }

    /// Serves the XMLTV exports with `http: true` at `/epg/{id}.xml` and `/epg/{id}.xml.gz`
    /// (see [`mod@epg`]).
    #[must_use]
    pub fn with_exports(mut self, exports: gammity_epg::ExportManager) -> Self {
        self.exports = Some(exports);
        self
    }

    /// Resolves the user of play requests (session cookie or API token) with `auth`, for
    /// policies with `require: "user"` and for the session list.
    #[must_use]
    pub fn with_auth(mut self, auth: AuthState) -> Self {
        self.auth = Some(auth);
        self
    }
}

/// What a play request for a path nobody serves may try before its `404`: the gammity link
/// reads the catalogues of its mirror rules again and derives a stream that just appeared
/// upstream (task 15L.5).
#[async_trait::async_trait]
pub trait PlayMiss: Send + Sync + std::fmt::Debug {
    /// True when the request is worth serving again (something new is applied).
    async fn refresh(&self) -> bool;
}

impl PlayState {
    /// Asks `miss` once before answering `404` to a play path nobody serves.
    #[must_use]
    pub fn with_miss(mut self, miss: Arc<dyn PlayMiss>) -> Self {
        self.miss = Some(miss);
        self
    }
}

/// Serves `uri` if it is a play path. Returns `None` when it is not (the caller goes on with
/// the rest of the router). A `404` of a play path asks the [`PlayMiss`] hook once and is
/// tried again when it found something.
pub(crate) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let answer = serve_once(state, method, uri, headers, peer).await;
    if let (Some(miss), Some(r)) = (&state.miss, &answer)
        && r.status() == StatusCode::NOT_FOUND
        && miss.refresh().await
    {
        return serve_once(state, method, uri, headers, peer).await;
    }
    answer
}

/// Serves the Flussonic-shaped JSON files `/{stream}/media_info.json` and
/// `/{stream}/recording_status.json` of a stream without an archive (see [`mod@flussonic`]).
/// Called after [`serve`] found nothing, so no other play route is shadowed; `api` is the API
/// state of the router, which `media_info.json` needs for the analysis of the stream. `None`
/// when `uri` is none of these files, the stream does not exist or `flussonic_urls` is off.
pub(crate) async fn serve_flussonic(
    state: &PlayState,
    api: Option<&crate::ApiState>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    flussonic::serve(state, api, method, uri, headers, peer).await
}

/// Whether a `POST` to `path` may be a ClearKey licence request (`{base}/clearkey` of an HLS
/// or DASH output with `drm`, AD-67): the router then reads the body (at most
/// [`gammity_output::drm::MAX_LICENCE_REQUEST`] bytes) and calls [`serve_clearkey`].
pub(crate) fn is_clearkey_path(method: &Method, path: &str) -> bool {
    method == Method::POST
        && path
            .rsplit_once('/')
            .is_some_and(|(_, last)| last == gammity_output::drm::CLEARKEY_LICENCE)
}

/// Answers a ClearKey licence request (`POST {base}/clearkey`, AD-67) after the output's
/// access check. `None` when no HLS or DASH output serves the path.
pub(crate) async fn serve_clearkey(
    state: &PlayState,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    body: &[u8],
) -> Option<Response> {
    let path = uri.path();
    if let Some((endpoint, gammity_output::HlsResource::ClearKeyLicence)) =
        state.registry.hls().lookup(path)
    {
        let client = match hls::admit(
            state,
            uri,
            headers,
            peer,
            endpoint.stream(),
            endpoint.output(),
            AccessProtocol::Hls,
        )
        .await
        {
            Ok(client) => client,
            Err(response) => return Some(hls::with_cors(state, *response)),
        };
        let reply = endpoint.clearkey_licence(&client, body);
        return Some(hls::with_cors(state, hls::clearkey_response(reply, false)));
    }
    if let Some((endpoint, gammity_output::DashResource::ClearKeyLicence)) =
        state.registry.dash().lookup(path)
    {
        let client = match hls::admit(
            state,
            uri,
            headers,
            peer,
            endpoint.stream(),
            endpoint.output(),
            AccessProtocol::Dash,
        )
        .await
        {
            Ok(client) => client,
            Err(response) => return Some(hls::with_cors(state, *response)),
        };
        let reply = endpoint.clearkey_licence(&client, body);
        return Some(hls::with_cors(state, hls::clearkey_response(reply, false)));
    }
    None
}

async fn serve_once(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let path = uri.path();
    let endpoint = state.registry.lookup(path).or_else(|| {
        // `/play/{id}.ts` is the same stream as `/play/{id}`.
        path.strip_suffix(".ts")
            .and_then(|p| state.registry.lookup(p))
    });
    let Some(endpoint) = endpoint else {
        if let Some(response) = epg::serve(state, method, uri, headers, peer).await {
            return Some(response);
        }
        if let Some(response) = preview::serve(state, method, uri, headers, peer).await {
            return Some(response);
        }
        if let Some(response) = embed::serve(state, method, uri, headers, peer).await {
            return Some(response);
        }
        if let Some(response) = hls::serve(state, method, uri, headers, peer).await {
            return Some(response);
        }
        if let Some(response) = dash::serve(state, method, uri, headers, peer).await {
            return Some(response);
        }
        if let Some(response) = icecast::serve(state, method, uri, headers, peer).await {
            return Some(response);
        }
        // Last: the Flussonic alias of the archive routes must never shadow another route.
        if let Some(response) = dvr::serve(state, method, uri, headers, peer).await {
            return Some(response);
        }
        return path
            .starts_with(PLAY_PREFIX)
            .then(|| (StatusCode::NOT_FOUND, "no such stream\n").into_response());
    };

    if let Some(r) = state.standby_refusal(endpoint.stream().as_str()) {
        return Some(r);
    }
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Some(r);
    }

    let remote = forwarded_client(peer, headers, &state.trusted_proxies.load());
    let ip = remote.map(|a| a.ip().to_canonical());
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(MAX_USER_AGENT).collect::<String>());
    let mut access = AccessRequest::new(
        endpoint.stream().clone(),
        endpoint.output().clone(),
        AccessProtocol::HttpTs,
    );
    access.ip = ip;
    access.user_agent.clone_from(&user_agent);
    access.query = raw_query(uri.query());
    access.path = Some(uri.path().to_owned());
    access.host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| h.chars().take(MAX_USER_AGENT).collect());
    access.token = access.query_param("token").map(str::to_owned);
    // A `HEAD` request opens no session (no connection slot is taken).
    access.probe = head;
    access.user = state
        .auth
        .as_ref()
        .and_then(|auth| auth.identify_for_play(headers, ip))
        .and_then(|p| p.user);
    let decision = state.registry.sessions().access().decide(&access).await;
    if !decision.allow {
        let reason = decision.reason.as_deref().unwrap_or("access denied");
        tracing::debug!(stream = %endpoint.stream(), client = ?ip, %reason, "play client refused");
        return Some(hls::refusal(&decision));
    }

    // The tracks the client asked for (`?tracks=a2v1`, `?alang=nld`); a malformed value is a
    // 400 (after the access check, so a refused client learns nothing from it).
    let selection = match gammity_output::tracks::parse_query(uri.query()) {
        Ok(selection) => selection,
        Err(e) => return Some(bad_tracks(&e)),
    };
    // A stream or a multiplex: they share the id space (MUX-AD-2).
    let Some(info) = state.view.publisher(endpoint.stream()) else {
        return Some(unavailable("stream not available"));
    };
    if head {
        return Some(ts_response(Body::empty()));
    }
    let query = uri.query().map(sanitize_query).unwrap_or_default();
    match endpoint.open_client(
        state.registry.sessions(),
        &info.bus,
        &info.psi,
        ClientRequest {
            remote,
            user_agent,
            user: decision.user.clone(),
            query,
            filter: selection.filter(),
        },
    ) {
        Ok(client) => {
            // A session the per-viewer limit may switch to a notice stream says so before the
            // limit is enforced, so a later session of the same viewer can switch it.
            let notice = decision
                .grant
                .as_ref()
                .and_then(|g| g.limit.as_ref())
                .is_some_and(|l| l.on_limit == OnLimit::Notice && l.notice.is_some())
                .then(|| NoticeSwitch {
                    requests: client.session().notice_requests(),
                    view: state.view.clone(),
                    sessions: state.registry.sessions().clone(),
                    splice: SourceSwitch::new(),
                });
            // `max_duration`, the backend's periodic re-checks and the per-viewer limit.
            supervise(
                state.registry.sessions().access(),
                &access,
                &decision,
                client.session(),
            );
            Some(ts_response(Body::from_stream(ClientBody {
                inner: Source::Client(client),
                ended: false,
                notice,
            })))
        }
        Err(SessionError::Full(_)) => Some(unavailable("too many clients")),
    }
}

/// `503 standby_passive` with `Retry-After`: this node is the passive node of a hot-standby
/// pair and the stream is Simulcrypt-scrambled (its ECMs come from the active node only).
#[must_use]
pub fn standby_passive() -> Response {
    let mut r = (
        StatusCode::SERVICE_UNAVAILABLE,
        "standby_passive: this node is the passive node of a hot-standby pair; ask the active node\n",
    )
        .into_response();
    r.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(gammity_core::gate::STANDBY_RETRY_AFTER_S),
    );
    r.headers_mut().insert(
        "x-gammity-error",
        HeaderValue::from_static("standby_passive"),
    );
    r
}

/// Longest query string looked at, and most parameters kept, for the access decision.
const MAX_QUERY: usize = 4096;
const MAX_QUERY_PARAMS: usize = 64;

/// The raw query parameters (no percent-decoding), capped.
fn raw_query(query: Option<&str>) -> Vec<(String, String)> {
    let Some(query) = query.filter(|q| q.len() <= MAX_QUERY) else {
        return Vec::new();
    };
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .take(MAX_QUERY_PARAMS)
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

/// The client address behind trusted proxies.
///
/// When `peer` is inside `trusted`, the address is taken from `X-Forwarded-For`: the entries
/// are read from the right (the proxy nearest to us appended last) and trusted proxies are
/// skipped, so the first address that is not a trusted proxy is the client. When every entry
/// is a trusted proxy, the leftmost is used. Without `X-Forwarded-For`, `X-Real-IP` is used.
/// Unparsable entries end the search (the chain is not believable beyond them). The port of
/// a forwarded client is unknown and reported as 0.
///
/// A peer outside `trusted`, or none, is returned unchanged and the headers are ignored.
#[must_use]
pub fn forwarded_client(
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
    trusted: &[Cidr],
) -> Option<SocketAddr> {
    let peer_addr = peer?;
    let is_trusted = |ip: IpAddr| trusted.iter().any(|c| c.contains(ip.to_canonical()));
    if !is_trusted(peer_addr.ip()) {
        return peer;
    }
    let chain: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect();
    let mut client = None;
    for entry in chain.iter().rev() {
        let Ok(ip) = entry.parse::<IpAddr>() else {
            break;
        };
        client = Some(ip);
        if !is_trusted(ip) {
            break;
        }
    }
    if client.is_none() {
        client = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<IpAddr>().ok());
    }
    match client {
        Some(ip) => Some(SocketAddr::new(ip.to_canonical(), 0)),
        None => peer,
    }
}

/// `400` for a malformed `tracks` or `alang` parameter.
pub(crate) fn bad_tracks(error: &gammity_output::tracks::TrackError) -> Response {
    let mut r = (StatusCode::BAD_REQUEST, format!("{error}\n")).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn unavailable(message: &'static str) -> Response {
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, format!("{message}\n")).into_response();
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    r
}

fn ts_response(body: Body) -> Response {
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Tell reverse proxies not to buffer a live stream.
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}

/// The response body of one client: the output's queue, as a stream of byte chunks.
struct ClientBody {
    inner: Source,
    ended: bool,
    /// Set for a session the per-viewer limit may switch to a notice stream.
    notice: Option<NoticeSwitch>,
}

/// Where the body's data comes from.
enum Source {
    /// The client's own session on the stream it asked for.
    Client(ClientStream),
    /// After a switch: a session of the notice stream on the same connection.
    Notice {
        queue: tokio::sync::mpsc::Receiver<Bytes>,
        session: Arc<gammity_core::Session>,
    },
}

/// What a body needs to switch its connection to a notice stream (`on_limit: "notice"`).
struct NoticeSwitch {
    requests: tokio::sync::watch::Receiver<Option<NoticeTarget>>,
    view: SupervisorView,
    sessions: gammity_core::SessionRegistry,
    /// Keeps the connection one continuous stream across the switch.
    splice: SourceSwitch,
}

/// Queue of the notice feed, in chunks.
const NOTICE_QUEUE_CHUNKS: usize = 256;

/// The session of a notice feed: counts and closes it like any HTTP-TS session.
struct NoticeFeed {
    guard: gammity_core::SessionGuard,
}

impl gammity_output::http_ts::FeedObserver for NoticeFeed {
    fn cancel_token(&self) -> &tokio_util::sync::CancellationToken {
        self.guard.session().cancel_token()
    }

    fn dropped(&self, n: u64) {
        self.guard.session().dropped_chunks.add(n);
    }

    fn lag_event(&self) {
        self.guard.session().lag_events.inc();
    }

    fn closed(&self, reason: &'static str) {
        self.guard.session().close(reason);
    }
}

impl ClientBody {
    /// Switches the connection to the notice stream: a session of that stream (the same
    /// client and viewer, not counted for the limit) takes over, the old session ends with
    /// `replaced_by_newer_session`. Without the notice stream on air the old session just ends.
    fn switch_to_notice(&mut self, target: &NoticeTarget) {
        let Source::Client(client) = &self.inner else {
            return;
        };
        let old = Arc::clone(client.session());
        let Some(n) = self.notice.as_mut() else {
            return;
        };
        let Some(info) = n.view.publisher(&target.stream) else {
            tracing::warn!(session = %old.id(), notice = %target.stream, "the notice stream is not on air; ending the session");
            old.close(REASON_REPLACED);
            return;
        };
        let opened = n.sessions.open(
            gammity_core::NewSession {
                stream: target.stream.clone(),
                output: old.output().clone(),
                remote: old.remote(),
                user_agent: old.user_agent().map(str::to_owned),
                protocol: old.protocol(),
                peer_info: None,
                user: old.user().map(str::to_owned),
                query: old.query().to_vec(),
                parent_cancel: tokio_util::sync::CancellationToken::new(),
            },
            None,
        );
        let guard = match opened {
            Ok(g) => g,
            Err(_) => {
                old.close(REASON_REPLACED);
                return;
            }
        };
        let session = Arc::clone(guard.session());
        gammity_core::access::enforce_max_duration(&session, target.duration);
        let queue = gammity_output::http_ts::feed(
            &info.bus,
            &info.psi,
            NOTICE_QUEUE_CHUNKS,
            None,
            NoticeFeed { guard },
        );
        tracing::info!(
            session = %old.id(),
            notice_session = %session.id(),
            notice = %target.stream,
            "switched a session over the viewer limit to the notice stream"
        );
        n.splice.switch();
        old.close(REASON_REPLACED);
        self.inner = Source::Notice { queue, session };
    }

    fn poll_source(&mut self, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        match &mut self.inner {
            Source::Client(c) => c.poll_next_chunk(cx),
            Source::Notice { queue, session } => {
                if session.is_closed() {
                    return Poll::Ready(None);
                }
                queue.poll_recv(cx).map(|b| {
                    b.inspect(|bytes| {
                        session.bytes_sent.add(bytes.len() as u64);
                        session.chunks_sent.inc();
                    })
                })
            }
        }
    }

    fn abort_reason(&self) -> Option<String> {
        match &self.inner {
            Source::Client(c) => c.abort_reason().map(str::to_owned),
            Source::Notice { session, .. } => match session.close_reason() {
                Some(
                    gammity_core::session::REASON_STREAM_STOPPED
                    | gammity_core::session::REASON_CLIENT_CLOSED,
                )
                | None => None,
                Some(other) => Some(other.to_owned()),
            },
        }
    }
}

impl futures_core::Stream for ClientBody {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        // The per-viewer limit picked this session for the notice stream. Checked whenever
        // the body is polled, which the stream's data does many times a second.
        let target = self.notice.as_mut().and_then(|n| {
            n.requests
                .has_changed()
                .unwrap_or(false)
                .then(|| n.requests.borrow_and_update().clone())
                .flatten()
        });
        if let Some(target) = target {
            self.switch_to_notice(&target);
        }
        match self.poll_source(cx) {
            Poll::Ready(Some(bytes)) => match self.notice.as_mut() {
                Some(n) => {
                    let mut data = bytes.to_vec();
                    n.splice.process(&mut data);
                    Poll::Ready(Some(Ok(Bytes::from(data))))
                }
                None => Poll::Ready(Some(Ok(bytes))),
            },
            Poll::Ready(None) => {
                self.ended = true;
                // A client that was thrown out gets an error, so the connection is dropped
                // instead of finished politely (it is not reading anyway).
                match self.abort_reason() {
                    Some(reason) => Poll::Ready(Some(Err(io::Error::other(reason)))),
                    None => Poll::Ready(None),
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn cidrs(list: &[&str]) -> Vec<Cidr> {
        list.iter().map(|c| c.parse().unwrap()).collect()
    }

    fn peer(addr: &str) -> Option<SocketAddr> {
        Some(addr.parse().unwrap())
    }

    #[test]
    fn untrusted_peer_cannot_choose_its_address() {
        let h = headers(&[("x-forwarded-for", "1.2.3.4"), ("x-real-ip", "5.6.7.8")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("203.0.113.9:4000"), &h, &trusted),
            peer("203.0.113.9:4000")
        );
        // No trusted proxies at all: the headers never count.
        assert_eq!(
            forwarded_client(peer("10.0.0.1:4000"), &h, &[]),
            peer("10.0.0.1:4000")
        );
    }

    #[test]
    fn trusted_peer_uses_forwarded_for() {
        let h = headers(&[("x-forwarded-for", "198.51.100.7")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.1.2.3:4000"), &h, &trusted),
            peer("198.51.100.7:0")
        );
    }

    #[test]
    fn spoofed_left_entries_are_skipped() {
        // The client sent "9.9.9.9"; our proxy appended the real peer and a second proxy its own.
        let h = headers(&[("x-forwarded-for", "9.9.9.9, 198.51.100.7, 10.0.0.5")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("198.51.100.7:0")
        );
    }

    #[test]
    fn several_header_lines_form_one_chain() {
        let h = headers(&[
            ("x-forwarded-for", "198.51.100.7"),
            ("x-forwarded-for", "10.0.0.5"),
        ]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("198.51.100.7:0")
        );
    }

    #[test]
    fn all_trusted_chain_gives_the_leftmost() {
        let h = headers(&[("x-forwarded-for", "10.9.9.9, 10.0.0.5")]);
        let trusted = cidrs(&["10.0.0.0/8"]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("10.9.9.9:0")
        );
    }

    #[test]
    fn real_ip_is_the_fallback_and_garbage_is_ignored() {
        let trusted = cidrs(&["10.0.0.0/8", "fd00::/8"]);
        let h = headers(&[("x-real-ip", "198.51.100.8")]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("198.51.100.8:0")
        );
        let h = headers(&[("x-forwarded-for", "not-an-ip"), ("x-real-ip", "also bad")]);
        assert_eq!(
            forwarded_client(peer("10.0.0.1:1"), &h, &trusted),
            peer("10.0.0.1:1")
        );
        // IPv6 and an IPv4-mapped peer address.
        let h = headers(&[("x-forwarded-for", "2001:db8::1")]);
        assert_eq!(
            forwarded_client(peer("[::ffff:10.0.0.1]:1"), &h, &trusted),
            peer("[2001:db8::1]:0")
        );
    }
}
