//! The HTTP routers: REST under `/api/v1`, the WebSocket, play routes and the embedded UI.
//!
//! REST responses use the envelope of the plan: `{ "ok": true, "data": ..., "revision": ... }`
//! and `{ "ok": false, "error": { "code", "message", "details" } }`.
//!
//! Every API request except the public ones (health, login, logout, me) must be
//! authenticated (session cookie or API token, see [`crate::auth`]; there is no anonymous
//! access) and its role must permit the route (the matrix in [`crate::auth::roles`]). A
//! session that must first change its password or set up two-factor authentication may only
//! do that ([`crate::auth::Pending`]). While the config has no users at all (normally only
//! until `gammity run` created the default account, or with a read-only config) the API and
//! the UI are moreover only served to loopback clients, and every API and UI request (any
//! method, including the WebSocket upgrade) must carry a loopback `Host` (or the listener's
//! own address), which stops DNS rebinding. Mutating requests and the WebSocket upgrade check
//! that `Origin`, when present, is the page's own host or a loopback name, and cookie-
//! authenticated mutations need the session's CSRF token in `X-CSRF-Token`. Play routes are
//! not subject to any of this: they have their own access policy (`auth.play`).
//!
//! The `revision` in API responses is the short form (first 16 hex characters, see
//! [`gammity_config::Revision::short`]); `If-Match` accepts the short and the full form
//! ([`gammity_config::Revision::matches`]).

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, Path, Query, Request, State, WebSocketUpgrade},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use gammity_config::ReloadOutcome;
use gammity_core::session::REASON_ADMIN;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::auth::{self, ClientIp, Principal, Via, roles};
use crate::dto::{
    ConfigView, ErrorDetail, LogLevel, LogLine, ReloadResponse, ReloadResult, SelectInputRequest,
    SessionInfo,
};
use crate::logs::LogFilter;
use crate::{ApiState, ControlCommand, convert, play, routes, ui, ws};

/// What one HTTP listener serves (AD-13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roles {
    /// The REST API (`/api/v1/...`).
    pub api: bool,
    /// The embedded dashboard (SPA).
    pub ui: bool,
    /// Stream delivery (HTTP-TS play paths).
    pub play: bool,
}

impl Roles {
    /// Every role.
    pub const ALL: Self = Self {
        api: true,
        ui: true,
        play: true,
    };
}

/// Shared state of the fallback handler.
#[derive(Debug, Clone)]
struct AppState {
    play: Option<play::PlayState>,
    ui: bool,
    api: Option<ApiState>,
    /// The API state whatever the roles are: the playlist and the public `/metrics` of a
    /// play listener read the config and the runtime through it.
    shared: Option<ApiState>,
}

/// How long a restart request waits for the engine.
const RESTART_WAIT: Duration = Duration::from_secs(15);
/// Default and maximum number of lines for `GET /logs`.
const LOG_DEFAULT: usize = 200;
const LOG_MAX: usize = 5000;

/// Builds the complete HTTP router without play routes: API routes first, then the embedded
/// SPA.
pub fn router() -> Router {
    router_with_play(None)
}

/// Builds the complete HTTP router. With a [`play::PlayState`] the registered HTTP-TS outputs
/// (`/play/{id}` by default, or their configured path) are served as well; they take
/// precedence over the SPA but not over `/api`.
pub fn router_with_play(play: Option<play::PlayState>) -> Router {
    router_with_roles(Roles::ALL, play)
}

/// Builds the router of a listener with the given roles, with only the health endpoint of
/// the API (no [`ApiState`]). Paths of a role the listener does not have answer 404 (`/api`
/// paths always as JSON).
pub fn router_with_roles(roles: Roles, play: Option<play::PlayState>) -> Router {
    router_with_api(roles, play, None)
}

/// Builds the router of a listener with the given roles. With an [`ApiState`] the full REST
/// API and the WebSocket are served on the `api` role.
pub fn router_with_api(
    roles: Roles,
    play: Option<play::PlayState>,
    api: Option<ApiState>,
) -> Router {
    let state = AppState {
        play: if roles.play { play } else { None },
        ui: roles.ui,
        api: api.clone().filter(|_| roles.ui || roles.api),
        shared: api.clone(),
    };
    let mut router = Router::new();
    let api_for_metrics = api.clone().filter(|_| roles.api);
    if roles.api {
        let routes: Router<AppState> = match api {
            Some(api) => Router::new()
                .route("/health", get(health))
                .route("/auth/login", post(auth::handlers::login))
                .route("/auth/logout", post(auth::handlers::logout))
                .route("/auth/me", get(auth::handlers::me))
                .route("/auth/options", get(auth::handlers::options))
                .route(
                    "/auth/devices",
                    get(auth::handlers::devices).delete(auth::handlers::revoke_devices),
                )
                .route("/auth/devices/{id}", delete(auth::handlers::revoke_device))
                .route("/auth/password", post(routes::users::change_own))
                .route("/auth/2fa/setup", post(auth::two_factor::setup))
                .route("/auth/2fa/confirm", post(auth::two_factor::confirm))
                .route("/auth/2fa/disable", post(auth::two_factor::disable))
                .route("/config", get(get_config).put(routes::config::put))
                .route("/config/schema", get(get_schema))
                .route("/config/reload", post(reload_config))
                .route(
                    "/config/changed-defaults",
                    get(routes::config::changed_defaults),
                )
                .route("/config/validate", post(routes::config::validate))
                .route("/config/plan", post(routes::config::plan))
                .route("/config/rename-id", post(routes::config::rename_id))
                .route("/config/listeners/pending", get(routes::tls::pending))
                .route("/config/listeners/confirm", post(routes::tls::confirm))
                .route("/tls", get(routes::tls::overview))
                .route("/tls/inspect", post(routes::tls::inspect))
                .route("/tls/upload", post(routes::tls::upload))
                .route("/tls/letsencrypt", post(routes::tls::letsencrypt))
                .route(
                    "/tls/acme",
                    get(routes::tls::acme_status).post(routes::tls::acme_setup),
                )
                .route("/tls/acme/renew", post(routes::tls::acme_renew))
                .route("/config/history", get(routes::history::list))
                .route("/config/history/{rev}", get(routes::history::get))
                .route("/config/history/{rev}/diff", get(routes::history::diff))
                .route("/config/history/{rev}/plan", post(routes::history::plan))
                .route(
                    "/config/history/{rev}/restore",
                    post(routes::history::restore),
                )
                .route("/import/{platform}", post(routes::import::import))
                .route(
                    "/custom-tables/preview",
                    post(routes::custom_tables::preview),
                )
                .route(
                    "/custom-tables/import/tsduck",
                    post(routes::custom_tables::import_tsduck),
                )
                .route("/streams", get(list_streams).post(routes::streams::create))
                .route(
                    "/streams/{id}",
                    get(routes::streams::get)
                        .put(routes::streams::replace)
                        .patch(routes::streams::patch)
                        .delete(routes::streams::delete),
                )
                .route(
                    "/streams/{id}/dvr",
                    get(routes::dvr::get_stream).delete(routes::dvr::delete),
                )
                .route("/streams/{id}/dvr/urls", post(routes::dvr_urls::build))
                .route(
                    "/streams/{id}/dvr/programmes",
                    get(routes::dvr_programmes::get),
                )
                .route("/dvr", get(routes::dvr::get))
                .route("/streams/{id}/plan", post(routes::streams::plan))
                .route("/streams/{id}/rename", post(routes::streams::rename))
                .route("/adapters/{id}/rename", post(routes::adapters::rename))
                .route(
                    "/multiplexes/{id}/rename",
                    post(routes::multiplexes::rename),
                )
                .route("/bulk/{entity}", post(routes::bulk::run))
                .route("/bulk/{entity}/plan", post(routes::bulk::plan))
                .route("/streams/{id}/enable", post(routes::streams::enable))
                .route("/streams/{id}/disable", post(routes::streams::disable))
                .route(
                    "/multiplexes",
                    get(routes::multiplexes::list).post(routes::multiplexes::create),
                )
                .route(
                    "/multiplexes/{id}",
                    get(routes::multiplexes::get)
                        .put(routes::multiplexes::replace)
                        .patch(routes::multiplexes::patch)
                        .delete(routes::multiplexes::delete),
                )
                .route("/multiplexes/{id}/plan", post(routes::multiplexes::plan))
                .route("/multiplexes/{id}/status", get(routes::multiplexes::status))
                .route("/multiplexes/{id}/psi", get(routes::multiplexes::psi))
                .route("/multiplexes/{id}/pids", get(routes::multiplexes::pids))
                .route(
                    "/multiplexes/{id}/sessions",
                    get(routes::multiplexes::sessions),
                )
                .route(
                    "/multiplexes/{id}/restart",
                    post(routes::multiplexes::restart),
                )
                .route(
                    "/multiplexes/{id}/enable",
                    post(routes::multiplexes::enable),
                )
                .route(
                    "/multiplexes/{id}/disable",
                    post(routes::multiplexes::disable),
                )
                .route(
                    "/access/signed",
                    get(routes::access::list).post(routes::access::create),
                )
                .route("/access/signed/{id}/keys", post(routes::access::rotate))
                .route(
                    "/access/signed/{id}/keys/{kid}",
                    delete(routes::access::remove_key),
                )
                .route(
                    "/access/signed/{id}/keys/{kid}/secret",
                    post(routes::access::reveal),
                )
                .route("/access/signed/{id}/jwks", get(routes::access::jwks))
                .route("/access/signed/{id}/sign", post(routes::access::sign))
                .route("/access/signed/{id}/revoke", post(routes::access::revoke))
                .route(
                    "/users",
                    get(routes::users::list).post(routes::users::create),
                )
                .route(
                    "/users/{name}",
                    put(routes::users::update).delete(routes::users::delete),
                )
                .route("/users/{name}/password", post(routes::users::set_password))
                .route("/users/{name}/2fa/reset", post(auth::two_factor::reset))
                .route(
                    "/users/{name}/devices",
                    delete(auth::handlers::revoke_user_devices),
                )
                .route("/streams/{id}/status", get(stream_status))
                .route("/streams/{id}/quality", get(stream_quality))
                .route("/streams/{id}/psi", get(stream_psi))
                .route("/streams/{id}/pids", get(stream_pids))
                .route("/streams/{id}/tr101290", get(routes::tr101290::get))
                .route("/streams/{id}/pids/select", get(routes::pid_select::get))
                .route("/streams/{id}/media", get(stream_media))
                .route("/streams/{id}/preview.jpg", get(routes::preview::get))
                .route(
                    "/streams/{id}/image",
                    get(routes::image::get)
                        .post(routes::image::upload)
                        .delete(routes::image::delete),
                )
                .route("/cluster", get(routes::cluster::overview))
                .route("/cluster/controller", get(routes::cluster::controller))
                .route("/cluster/shared", get(routes::cluster::shared))
                .route("/cluster/nodes", get(routes::cluster::nodes))
                .route("/cluster/nodes/{id}", get(routes::cluster::node))
                .route("/cluster/nodes/{id}/drain", post(routes::cluster::drain))
                .route(
                    "/cluster/nodes/{id}/undrain",
                    post(routes::cluster::undrain),
                )
                .route("/cluster/dvr", get(routes::cluster::dvr))
                .route("/cluster/balancer", get(routes::cluster::balancer))
                .route("/cluster/jobs", get(routes::cluster::jobs))
                .route("/cluster/align", get(routes::cluster::align))
                .route(
                    "/cluster/align/retarget",
                    post(routes::align::retarget_cluster),
                )
                .route("/streams/{id}/align", get(routes::align::stream))
                .route(
                    "/streams/{id}/align/retarget",
                    post(routes::align::retarget_stream),
                )
                .route("/cluster/streams", get(routes::cluster::streams))
                .route("/cluster/streams/{id}", get(routes::cluster::stream))
                .route(
                    "/cluster/nodes/{id}/streams/{stream}/{action}",
                    post(routes::cluster::stream_action),
                )
                .route("/cluster/jobs/{id}/move", post(routes::cluster::move_job))
                .route("/cluster/rebalance", post(routes::cluster::rebalance))
                .route("/cluster/standby", get(routes::cluster::standby))
                .route(
                    "/cluster/join-codes",
                    post(crate::pairing::cluster::create_code),
                )
                .route("/cluster/join", post(crate::pairing::cluster::join))
                .route(
                    "/cluster/secret/rotate",
                    post(routes::secrets::rotate_cluster),
                )
                .route("/cluster/secret/rotation", get(routes::secrets::rotation))
                .route("/link/join-codes", post(crate::pairing::link::create_code))
                .route("/link/join", post(crate::pairing::link::join))
                .route(
                    "/link/peers/{id}/rotate",
                    post(routes::secrets::rotate_peer),
                )
                .route(
                    "/link/upstreams/{id}/rotate",
                    post(routes::secrets::rotate_upstream),
                )
                .route("/pairing/codes", get(routes::secrets::codes))
                .route("/pairing/codes/{id}", delete(routes::secrets::revoke_code))
                .route("/secrets/generate", post(routes::secrets::generate))
                .route("/tokens", post(routes::secrets::create_token))
                .route(
                    "/cluster/standby/switch",
                    post(routes::cluster::standby_switch),
                )
                .route("/nodes", get(routes::nodes::list))
                .route("/nodes/convert", post(routes::nodes::convert_route))
                .route("/nodes/codes", post(routes::nodes::codes))
                .route("/nodes/join", post(routes::nodes::join))
                .route("/nodes/cluster", post(routes::nodes::start_cluster))
                .route("/nodes/test", post(routes::nodes::test))
                .route("/nodes/{id}", get(routes::nodes::get))
                .route("/nodes/{id}/rotate", post(routes::nodes::rotate))
                .route("/servers", get(routes::servers::list))
                .route("/servers/overview", get(routes::servers::overview))
                .route("/streams/{id}/restart", post(restart_stream))
                .route(
                    "/streams/{id}/tr101290/reset",
                    post(routes::tr101290::reset),
                )
                .route("/streams/{id}/input", post(select_input))
                .route(
                    "/streams/{id}/scte35",
                    get(crate::scte35::get).post(crate::scte35::insert),
                )
                .route(
                    "/adapters",
                    get(routes::adapters::list).post(routes::adapters::create),
                )
                .route("/adapters/devices", get(routes::adapters::devices))
                .route(
                    "/adapters/{id}",
                    get(routes::adapters::get)
                        .put(routes::adapters::replace)
                        .delete(routes::adapters::delete),
                )
                .route("/adapters/{id}/plan", post(routes::adapters::plan))
                .route("/adapters/{id}/services", get(routes::adapters::services))
                .route("/adapters/{id}/restart", post(routes::adapters::restart))
                .route("/softcams", get(routes::cas::list))
                .route("/softcams/{id}/reconnect", post(routes::cas::reconnect))
                .route("/softcams/test", post(routes::testing::softcam))
                .route("/epg/sources/test", post(routes::testing::epg_source))
                .route("/auth/backends/test", post(routes::testing::auth_backend))
                .route("/link/peers/test", post(routes::testing::link_peer))
                .route("/link/upstreams/test", post(routes::testing::link_upstream))
                .route("/monitoring/test", post(routes::testing::exporter))
                .route("/hooks", get(routes::hooks::get))
                .route("/hooks/test", post(routes::testing::hook))
                .route("/provisioning", get(routes::provisioning::list))
                .route("/provisioning/{id}", get(routes::provisioning::get))
                .route("/provisioning/{id}/run", post(routes::provisioning::run))
                .route(
                    "/provisioning/{id}/apply",
                    post(routes::provisioning::apply),
                )
                .route("/inputs/probe", post(routes::probe::input))
                .route("/outputs/test", post(routes::probe::output))
                .route("/streams/{id}/capture", get(routes::capture::get))
                .route("/capture/devices", get(routes::capture_devices::devices))
                .route("/streams/{id}/ecm", get(routes::helpers::ecm))
                .route(
                    "/suggest/multicast",
                    get(routes::helpers::suggest_multicast),
                )
                .route("/system/interfaces", get(routes::helpers::interfaces))
                .route("/cas", get(routes::cas::systems))
                .route("/cas/{id}", get(routes::cas::system))
                .route("/monitoring", get(routes::monitoring::get))
                .route("/drm/providers", get(routes::drm::list))
                .route("/drm/providers/{id}/test", post(routes::drm::test))
                .route(
                    "/monitoring/exporters/{id}/test",
                    post(routes::monitoring::test),
                )
                .route(
                    "/transcoding/capabilities",
                    get(routes::transcoders::capabilities),
                )
                .route(
                    "/transcoding/capabilities/refresh",
                    post(routes::transcoders::refresh),
                )
                .route("/transcoders", get(routes::transcoders::list))
                .route("/transcoders/{id}", get(routes::transcoders::get))
                .route("/transcoding/profiles", get(routes::transcoders::profiles))
                .route(
                    "/transcoders/{id}/effective",
                    get(routes::transcoders::effective),
                )
                .route(
                    "/streams/{id}/transcode/effective",
                    get(routes::transcoders::stream_effective),
                )
                .route(
                    "/transcoders/{id}/convert/inline",
                    post(routes::transcoders::convert_inline),
                )
                .route(
                    "/streams/{id}/transcode/convert/standalone",
                    post(routes::streams::convert_standalone),
                )
                .route(
                    "/streams/{id}/transcode",
                    get(routes::transcoders::stream_get),
                )
                .route(
                    "/streams/{id}/transcode/restart",
                    post(routes::transcoders::stream_restart),
                )
                .route(
                    "/streams/{id}/transcode/burn",
                    get(routes::transcoders::stream_burns),
                )
                .route(
                    "/streams/{id}/transcode/burn/{name}",
                    put(routes::transcoders::stream_set_burn),
                )
                .route(
                    "/transcoders/{id}/restart",
                    post(routes::transcoders::restart),
                )
                .route("/transcoders/{id}/burn", get(routes::transcoders::burns))
                .route(
                    "/transcoders/{id}/burn/{name}",
                    put(routes::transcoders::set_burn),
                )
                .route("/transcoding/overlays", get(routes::transcoders::overlays))
                .route(
                    "/transcoding/overlays/{name}",
                    put(routes::transcoders::put_overlay)
                        .delete(routes::transcoders::delete_overlay),
                )
                .route("/link", get(routes::link::get))
                .route("/link/renames", get(routes::link::renames))
                .route("/sources", get(routes::sources::list))
                .route("/link/sessions/{id}", delete(routes::link::close))
                .route(
                    "/link/upstreams/{id}/catalogue",
                    get(routes::link::upstream_catalogue),
                )
                .route(
                    "/media",
                    get(routes::media_library::list)
                        .post(routes::media_library::upload)
                        // Uploads are streamed to disk and capped by `settings.media`.
                        .layer(axum::extract::DefaultBodyLimit::disable()),
                )
                .route(
                    "/media/{id}",
                    get(routes::media_library::get)
                        .patch(routes::media_library::rename)
                        .delete(routes::media_library::delete),
                )
                .route(
                    "/media/{id}/thumbnail",
                    get(routes::media_library::thumbnail),
                )
                .route(
                    "/media/{id}/file",
                    get(routes::media_library::file)
                        .put(routes::media_library::replace)
                        // Like an upload: streamed to disk and capped by `settings.media`.
                        .layer(axum::extract::DefaultBodyLimit::disable()),
                )
                .route("/media/{id}/play", get(routes::media_library::play))
                .route(
                    "/media/{id}/variants",
                    axum::routing::post(routes::media_library::create_variant),
                )
                .route("/rtmp", get(routes::rtmp::get))
                .route("/rtmp/publishers/{id}", delete(routes::rtmp::disconnect))
                .route("/srt", get(routes::srt::get))
                .route(
                    "/adapters/{id}/scan",
                    get(routes::adapters::scan_get)
                        .post(routes::adapters::scan_start)
                        .delete(routes::adapters::scan_cancel),
                )
                .route(
                    "/adapters/{id}/scan/streams",
                    post(routes::adapters::scan_streams),
                )
                .route(
                    "/captures",
                    get(routes::packet_captures::list).post(routes::packet_captures::start),
                )
                .route(
                    "/captures/{id}",
                    get(routes::packet_captures::get).delete(routes::packet_captures::delete),
                )
                .route("/captures/{id}/stop", post(routes::packet_captures::stop))
                .route(
                    "/captures/{id}/download",
                    get(routes::packet_captures::download),
                )
                .route("/scans", get(routes::scans::list))
                .route(
                    "/scans/{id}",
                    get(routes::scans::get).delete(routes::scans::delete),
                )
                .route("/audit", get(routes::audit::get))
                .route("/stats/sessions", get(routes::stats::sessions))
                .route("/stats/summary", get(routes::stats::summary))
                .route("/stats/export.csv", get(routes::stats::export_csv))
                .route("/geoip", get(routes::geoip::get))
                .route("/sessions", get(list_sessions))
                .route("/sessions/{id}", delete(close_session))
                .route("/epg/sources", get(routes::epg::list_sources))
                .route(
                    "/epg/sources/{id}/refresh",
                    post(routes::epg::refresh_source),
                )
                .route("/epg/exports", get(routes::epg::list_exports))
                .route("/epg/exports/{file}", get(routes::epg::export_document))
                .route("/epg/channels", get(routes::epg::list_channels))
                .route("/epg/channels/{id}/now", get(routes::epg::channel_now))
                .route("/system", get(system))
                .route("/system/optimize", get(routes::optimize::get))
                .route("/system/optimize/refresh", post(routes::optimize::refresh))
                .route(
                    "/system/update",
                    get(routes::update::get).post(routes::update::post),
                )
                .route("/history", get(history))
                .route("/logs", get(logs))
                .route("/ws", get(ws_upgrade))
                .layer(middleware::from_fn_with_state(api.clone(), guard))
                // Outside the guard: preflights carry no credentials.
                .layer(middleware::from_fn_with_state(
                    api.clone(),
                    crate::cors::layer,
                ))
                .with_state(api),
            None => Router::new().route("/health", get(health)),
        };
        router = router.nest("/api/v1", routes.fallback(api_not_found));
        if let Some(api) = api_for_metrics {
            // Prometheus scrapes `/metrics` at the root, with the same login rules as the API
            // (any dashboard role or API token; localhost while no users exist).
            let metrics: Router<AppState> = Router::new()
                .route("/metrics", get(metrics_get))
                .layer(middleware::from_fn_with_state(api.clone(), guard))
                .with_state(api);
            router = router.merge(metrics);
        }
    }
    router.fallback(fallback).with_state(state)
}

/// `GET /metrics`: the Prometheus exposition.
async fn metrics_get(State(api): State<ApiState>) -> Response {
    metrics_response(&api).await
}

async fn metrics_response(api: &ApiState) -> Response {
    let mut r = Response::new(axum::body::Body::from(crate::metrics::render(api).await));
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(crate::metrics::CONTENT_TYPE),
    );
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    r
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

// ---- envelope --------------------------------------------------------------------------

pub(crate) fn ok<T: Serialize>(api: &ApiState, data: &T) -> Response {
    Json(json!({
        "ok": true,
        "data": data,
        "revision": api.config().revision().short(),
    }))
    .into_response()
}

pub(crate) fn fail(
    status: StatusCode,
    code: &str,
    message: &str,
    details: &[ErrorDetail],
) -> Response {
    (
        status,
        Json(json!({
            "ok": false,
            "error": { "code": code, "message": message, "details": details },
        })),
    )
        .into_response()
}

async fn api_not_found() -> Response {
    fail(StatusCode::NOT_FOUND, "not_found", "unknown path", &[])
}

// ---- access guard ----------------------------------------------------------------------

fn peer_of(request: &Request) -> Option<IpAddr> {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_canonical())
}

/// Whether login (task 3.4: sessions, tokens, roles) is implemented. Kept for callers that
/// word their warnings on it.
pub const AUTH_IMPLEMENTED: bool = true;

/// Whether the api/ui roles only serve loopback clients: as long as the config has no users
/// (Security Considerations).
#[must_use]
pub fn loopback_only(users: usize) -> bool {
    !AUTH_IMPLEMENTED || users == 0
}

/// The address the listener is bound to, attached to every request by
/// [`crate::serve_router`]; a `Host` naming it is accepted in loopback-only mode.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListenerAddr(pub(crate) SocketAddr);

/// In loopback-only mode only loopback clients may use the API and the UI. The client is the
/// peer, or the forwarded client when the peer is a trusted proxy (so a local reverse proxy
/// does not open the API to the network). A request without a known peer (no `ConnectInfo`)
/// is denied as well.
fn loopback_only_violation(api: &ApiState, client: Option<IpAddr>) -> Option<Response> {
    let users = api.config().config().users.len();
    if !loopback_only(users) || client.is_some_and(|p| p.is_loopback()) {
        return None;
    }
    Some(fail(
        StatusCode::FORBIDDEN,
        "forbidden",
        "no users are configured yet: the API is only reachable via localhost",
        &[],
    ))
}

/// The host name of a `Host` value or URL authority: without port and IPv6 brackets,
/// lowercase, without a trailing dot.
fn host_name(authority: &str) -> String {
    let name = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// Whether a host name is `localhost` or a loopback IP (127.0.0.0/8, `::1`, IPv4-mapped).
fn is_loopback_name(name: &str) -> bool {
    name == "localhost"
        || name
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Whether the `Host` of a request is acceptable in loopback-only mode: a loopback name or
/// IP, or the listener's own (specific) bind address. A browser always sends `Host` (or the
/// HTTP/2 authority), so a request without one cannot come from a DNS-rebound page and is
/// allowed; a `Host` that is not valid text is not.
fn host_allowed(request: &Request) -> bool {
    let authority = match request.headers().get(header::HOST) {
        Some(value) => match value.to_str() {
            Ok(text) => text.to_owned(),
            Err(_) => return false,
        },
        None => match request.uri().authority() {
            Some(authority) => authority.as_str().to_owned(),
            None => return true,
        },
    };
    let name = host_name(&authority);
    if is_loopback_name(&name) {
        return true;
    }
    request
        .extensions()
        .get::<ListenerAddr>()
        .is_some_and(|ListenerAddr(addr)| {
            let ip = addr.ip().to_canonical();
            !ip.is_unspecified() && name.parse::<IpAddr>().is_ok_and(|n| n.to_canonical() == ip)
        })
}

/// The `Host` check of loopback-only mode, as a ready response when it fails.
fn host_violation(api: &ApiState, request: &Request) -> Option<Response> {
    if !loopback_only(api.config().config().users.len()) || host_allowed(request) {
        return None;
    }
    Some(fail(
        StatusCode::FORBIDDEN,
        "forbidden_host",
        "the Host address is not allowed: use localhost or 127.0.0.1",
        &[],
    ))
}

/// Whether the `Origin` of a browser request is acceptable: absent (not a browser), the same
/// host as the page, or a loopback host.
fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(origin) = origin.to_str().ok() else {
        return false;
    };
    let authority = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    let authority = authority.trim_end_matches('/').to_ascii_lowercase();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_ascii_lowercase);
    if host.as_deref() == Some(authority.as_str()) {
        return true;
    }
    is_loopback_name(&host_name(&authority))
}

/// Whether a request may exchange a remember cookie: it comes from the dashboard itself. The
/// remember cookie is `SameSite=Lax`, so a browser also sends it on a top-level navigation from
/// another site; the session cookie is `Strict` on purpose, and an exchange must not undo that.
/// Refused: `Sec-Fetch-Site` other than `same-origin` or `none` (a browser that does not send
/// the header passes), an `Origin` that fails the same-host check, and a navigation
/// (`Sec-Fetch-Mode: navigate`) to anything but `GET /auth/me`.
fn same_site_request(headers: &HeaderMap, path: &str) -> bool {
    let value = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase())
    };
    let site_ok =
        value("sec-fetch-site").is_none_or(|site| site == "same-origin" || site == "none");
    let origin_ok = !headers.contains_key(header::ORIGIN) || origin_allowed(headers);
    let navigation_ok =
        value("sec-fetch-mode").is_none_or(|mode| mode != "navigate") || path == "/auth/me";
    site_ok && origin_ok && navigation_ok
}

/// Paths of the guarded API router; it is nested under `/api/v1`, which axum strips.
const HEALTH_PATH: &str = "/health";
const WS_PATH: &str = "/ws";

async fn guard(State(api): State<ApiState>, mut request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    if path == HEALTH_PATH {
        return next.run(request).await;
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let client = api.auth().client_ip(peer, request.headers());
    api.auth().note_forwarding(peer, request.headers());
    let loopback = loopback_only(api.config().config().users.len());
    if loopback {
        if let Some(denied) = loopback_only_violation(&api, client) {
            return denied;
        }
        if let Some(denied) = host_violation(&api, &request) {
            return denied;
        }
    }
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let is_ws = path == WS_PATH;
    // An origin of `http.cors_origins` (see `crate::cors`): allowed, but only with a token.
    let cross_origin = request
        .extensions()
        .get::<crate::cors::CorsOrigin>()
        .is_some();
    if (!safe || is_ws) && !cross_origin && !origin_allowed(request.headers()) {
        return fail(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "the Origin address is not allowed",
            &[],
        );
    }

    // Browsers cannot set headers on a WebSocket: the token may come as a subprotocol.
    if is_ws
        && !request.headers().contains_key(header::AUTHORIZATION)
        && let Some(token) = crate::cors::ws_protocol_token(request.headers())
        && let Ok(value) = header::HeaderValue::from_str(&format!("Bearer {token}"))
    {
        request.headers_mut().insert(header::AUTHORIZATION, value);
    }
    let principal = match api.auth().identify(request.headers(), client) {
        Ok(p) => p,
        Err(auth::AuthError::InvalidToken) => {
            return fail(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "the API token is not valid",
                &[],
            );
        }
    };
    let mut principal = if cross_origin {
        // Never a cookie session from another origin: only an API token proves who is
        // calling.
        principal.filter(|p| matches!(p.via, Via::ApiToken))
    } else {
        principal
    };
    // "Keep me signed in": a browser without a valid session but with a remember cookie gets a
    // fresh session here (on reads only, so the client can pick up the new CSRF token from the
    // answer of `GET /auth/me` before it writes anything).
    let mut cookies: Vec<String> = Vec::new();
    if principal.is_none()
        && !cross_origin
        && !is_ws
        && matches!(*request.method(), Method::GET | Method::HEAD)
        && !request.headers().contains_key(header::AUTHORIZATION)
        && !loopback
        && same_site_request(request.headers(), &path)
        && let Some(outcome) = api.auth().exchange_remember(request.headers(), client)
    {
        let secure = request
            .extensions()
            .get::<crate::tls::ListenerTls>()
            .is_some()
            || api.auth().forwarded_https(peer, request.headers());
        if let Some(session) = &outcome.session {
            cookies.push(auth::handlers::session_cookie_value(
                session,
                api.auth().session_ttl(),
                secure,
            ));
        }
        if let Some(token) = &outcome.remember {
            api.auth().note_remember_cookie(secure);
            cookies.push(auth::handlers::remember_cookie_value(
                token,
                api.auth().remember_lifetime_ms(),
                secure,
            ));
        } else if outcome.clear_remember {
            cookies.extend(auth::handlers::clear_remember_cookies());
        }
        if let Some(event) = &outcome.event {
            record_remember_event(&api, event, outcome.principal.as_ref(), client);
        }
        principal = outcome.principal;
    }
    let mut response = authorize(api, request, next, principal, client, &path, safe).await;
    for cookie in cookies {
        if let Ok(value) = header::HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// Records what an exchange of a remember cookie did in the audit log.
fn record_remember_event(
    api: &ApiState,
    event: &auth::RememberEvent,
    principal: Option<&Principal>,
    client: Option<IpAddr>,
) {
    match event {
        auth::RememberEvent::Used { user, id, label } => {
            tracing::info!(user = %user, client = ?client, "login with a remembered login");
            api.audit().remember(
                &crate::audit::Who::of(principal, client),
                "auth.remember_used",
                user,
                json!({ "id": id, "label": label }),
            );
        }
        auth::RememberEvent::Revoked {
            user,
            id,
            label,
            reason,
        } => {
            tracing::info!(user = %user, client = ?client, reason, "remembered login refused and deleted");
            api.audit().remember(
                &crate::audit::Who::of(None, client),
                "auth.remember_revoked",
                user,
                json!({ "id": id, "label": label, "reason": reason }),
            );
        }
        auth::RememberEvent::Reuse { user, count } => {
            api.audit().remember(
                &crate::audit::Who::of(None, client),
                "auth.remember_reuse",
                user,
                json!({ "revoked": count }),
            );
        }
    }
}

/// The part of the guard after the caller is known: roles, CSRF, pending sessions, audit.
async fn authorize(
    api: ApiState,
    mut request: Request,
    next: Next,
    principal: Option<Principal>,
    client: Option<IpAddr>,
    path: &str,
    safe: bool,
) -> Response {
    let level = roles::required(request.method(), path);
    if level != roles::Level::Public {
        let Some(p) = &principal else {
            return fail(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "login required",
                &[],
            );
        };
        if !roles::permits(p.role, level) {
            return fail(
                StatusCode::FORBIDDEN,
                "forbidden_role",
                "your role does not allow this",
                &[],
            );
        }
        if !safe
            && let Via::Session { csrf, .. } = &p.via
            && !request
                .headers()
                .get(auth::CSRF_HEADER)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| auth::crypto::ct_eq(v.as_bytes(), csrf.as_bytes()))
        {
            return fail(
                StatusCode::FORBIDDEN,
                "csrf_failed",
                "missing or wrong X-CSRF-Token header",
                &[],
            );
        }
        // A session that must change its password or set up two-factor authentication
        // first may only do that step (and the public routes: me, logout).
        if let Some(pending) = p.pending
            && !pending.allows(request.method(), path)
        {
            return fail(
                StatusCode::FORBIDDEN,
                pending.code(),
                pending.message(),
                &[],
            );
        }
    }
    request.extensions_mut().insert(ClientIp(client));
    let audited = audit_request(&request, principal.as_ref(), client);
    if let Some(p) = principal {
        request.extensions_mut().insert(p);
    }
    let Some(audited) = audited else {
        return next.run(request).await;
    };
    let response = crate::audit::context::scope(audited.clone(), next.run(request)).await;
    // What the request did not record itself (a restart, a closed session) is recorded here,
    // so no mutating route can be left out of the audit log.
    if response.status().is_success()
        && !audited.handled()
        && audited.who.actor != crate::audit::AuditActor::System
    {
        api.audit().action(&audited, None);
    }
    response
}

/// The audit context of a mutating request that the audit log covers.
fn audit_request(
    request: &Request,
    principal: Option<&Principal>,
    client: Option<IpAddr>,
) -> Option<std::sync::Arc<crate::audit::RequestAudit>> {
    use axum::extract::MatchedPath;
    let matched = request.extensions().get::<MatchedPath>()?.as_str();
    let template = matched.strip_prefix("/api/v1").unwrap_or(matched);
    if !crate::audit::context::is_audited(request.method(), template) {
        return None;
    }
    Some(std::sync::Arc::new(crate::audit::RequestAudit::new(
        crate::audit::Who::of(principal, client),
        request.method().clone(),
        template,
        request.uri().path(),
    )))
}

// ---- handlers --------------------------------------------------------------------------

async fn get_config(State(api): State<ApiState>) -> Response {
    let snapshot = api.config().snapshot();
    // The file as written (pinned defaults stay visible), not the canonical form.
    let config = routes::mutate::document_view(api.config());
    let view = ConfigView {
        config,
        status: api.config_status(),
        writable: api.config().is_writable(),
        restart_required: api.config().restart_required(),
        warnings: snapshot
            .warnings
            .iter()
            .map(|w| crate::dto::ConfigProblem {
                path: w.path.clone(),
                message: w.message.clone(),
                line: None,
                column: None,
            })
            .collect(),
    };
    ok(&api, &view)
}

async fn get_schema(State(api): State<ApiState>) -> Response {
    ok(&api, &gammity_config::json_schema())
}

async fn reload_config(State(api): State<ApiState>) -> Response {
    let store = api.config().clone();
    // The audit log watches the config for edits of the file; this one is the caller's doing.
    // The watcher records it (with the diff), so the guard must not add a second record.
    if let Some(request) = crate::audit::context::current() {
        request.mark_handled();
        api.audit().expect_reload(request.who.clone());
    }
    let actor = routes::mutate::actor_label();
    let outcome = tokio::task::spawn_blocking(move || store.reload_as(actor.as_deref())).await;
    if !matches!(outcome, Ok(ReloadOutcome::Changed { .. })) {
        api.audit().cancel_reload();
    }
    let revision = api.config().revision().short().to_owned();
    match outcome {
        Ok(ReloadOutcome::Changed { diff, .. }) => ok(
            &api,
            &ReloadResponse {
                result: ReloadResult::Changed,
                revision,
                streams: diff.changed_streams().map(|s| s.id.clone()).collect(),
            },
        ),
        Ok(ReloadOutcome::Unchanged | ReloadOutcome::OwnWrite) => ok(
            &api,
            &ReloadResponse {
                result: ReloadResult::Unchanged,
                revision,
                streams: Vec::new(),
            },
        ),
        Ok(ReloadOutcome::Invalid(problems)) => {
            let details: Vec<ErrorDetail> = problems
                .iter()
                .map(|p| ErrorDetail {
                    path: p.path.clone(),
                    message: p.message.clone(),
                })
                .collect();
            fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "config_invalid",
                "the configuration file is invalid; the previous configuration stays active",
                &details,
            )
        }
        Err(_) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the reload failed",
            &[],
        ),
    }
}

/// `?parts=true` of `GET /streams`.
#[derive(Debug, Deserialize)]
struct ListStreamsQuery {
    #[serde(default)]
    parts: bool,
}

/// `GET /streams[?parts=true]`: the streams as the operator sees them; with `parts=true` also
/// the hidden parts of streams that are transcoded inline (with `part_of` and `role`).
async fn list_streams(State(api): State<ApiState>, Query(q): Query<ListStreamsQuery>) -> Response {
    if q.parts {
        ok(&api, &api.hub().rows_with_parts())
    } else {
        ok(&api, &api.hub().rows())
    }
}

/// `?part=source|<rendition id>` of the read routes of a stream that is transcoded inline.
#[derive(Debug, Deserialize)]
struct PartQuery {
    part: Option<String>,
}

pub(crate) fn stream_not_found(id: &str) -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "stream_not_found",
        &format!("stream '{id}' does not exist"),
        &[],
    )
}

/// `GET /streams/{id}/status[?part=]`: composed for a stream that is transcoded inline; with
/// `part` the status of that part as a stream of its own.
async fn stream_status(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<PartQuery>,
) -> Response {
    let status = match q.part.as_deref().filter(|p| !p.is_empty()) {
        None => api.hub().stream_status(&id),
        Some(name) => match crate::inline_facade::Facade::of(&api).part(&id, name) {
            Ok(part) => api.hub().part_status(&part),
            Err(e) => return crate::inline_facade::part_error(&id, name, &e),
        },
    };
    match status {
        Some(status) => ok(&api, &status),
        None => stream_not_found(&id),
    }
}

/// `GET /streams/{id}/quality`: 404 `not_monitored` when the stream has no quality monitor.
async fn stream_quality(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<PartQuery>,
) -> Response {
    let facade = crate::inline_facade::Facade::of(&api);
    if facade.config().stream(&id).is_none() {
        return stream_not_found(&id);
    }
    let target = match facade.resolve(&id, q.part.as_deref(), crate::inline_facade::Facet::Output) {
        Ok(t) => t,
        Err(r) => return *r,
    };
    match api
        .hub()
        .quality()
        .and_then(|q| q.snapshot(&gammity_core::StreamId::new(&target)))
    {
        Some(s) => ok(&api, &crate::quality::report(&id, &s)),
        None => fail(
            StatusCode::NOT_FOUND,
            "not_monitored",
            &format!(
                "stream '{id}' has no quality monitoring (streams[].quality or settings.quality)"
            ),
            &[],
        ),
    }
}

/// `?input=<id>` of the analyzer endpoints; without it the outgoing stream is analyzed.
/// `?part=` picks a part of a stream that is transcoded inline.
#[derive(Debug, Deserialize)]
struct AnalyzerQuery {
    input: Option<String>,
    part: Option<String>,
}

/// The analyzer of `GET /streams/{id}/psi` and `/pids`, or the error response. On a stream
/// that is transcoded inline the inputs are those of its source part and the outgoing stream
/// is the primary rendition (or `part`).
pub(crate) fn lookup_analyzer(
    api: &ApiState,
    id: &str,
    input: Option<&str>,
    part: Option<&str>,
) -> Result<Option<gammity_core::AnalyzerHandle>, Box<Response>> {
    let facet = if input.is_some() {
        crate::inline_facade::Facet::Inputs
    } else {
        crate::inline_facade::Facet::Output
    };
    let target = crate::inline_facade::Facade::of(api).resolve(id, part, facet)?;
    api.hub().analyzer(&target, input).map_err(|e| {
        Box::new(match e {
            crate::stats_hub::AnalyzerLookup::UnknownStream => stream_not_found(id),
            crate::stats_hub::AnalyzerLookup::UnknownInput => fail(
                StatusCode::NOT_FOUND,
                "input_not_found",
                &format!("stream '{id}' has no input '{}'", input.unwrap_or_default()),
                &[],
            ),
        })
    })
}

/// `GET /streams/{id}/psi[?input=<id>]`: the PSI/SI tree of the outgoing stream or an input.
async fn stream_psi(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<AnalyzerQuery>,
) -> Response {
    let handle = match lookup_analyzer(&api, &id, query.input.as_deref(), query.part.as_deref()) {
        Ok(h) => h,
        Err(response) => return *response,
    };
    let tree = handle.as_ref().and_then(|h| {
        h.psi_tree()
            .map(|t| crate::psi_detail::psi_detail(&t, h.stream_time_unix()))
    });
    ok(
        &api,
        &crate::dto::PsiResponse {
            stream: id,
            input: query.input,
            tree,
        },
    )
}

/// `GET /streams/{id}/pids[?input=<id>]`: numbers and per-PID table.
async fn stream_pids(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<AnalyzerQuery>,
) -> Response {
    let handle = match lookup_analyzer(&api, &id, query.input.as_deref(), query.part.as_deref()) {
        Ok(h) => h.unwrap_or_default(),
        Err(response) => return *response,
    };
    ok(
        &api,
        &crate::dto::PidsResponse {
            stream: id,
            input: query.input,
            analyzer: convert::analyzer_info(&handle.snapshot(), false),
        },
    )
}

/// `GET /streams/{id}/media`: the tracks the active input delivers and the tracks the stream
/// sends (see [`play::stream_media`]).
async fn stream_media(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    match play::stream_media::stream_media(&api, &id).await {
        Some(media) => ok(&api, &media),
        None => stream_not_found(&id),
    }
}

/// `POST /streams/{id}/restart`: a stream that is transcoded inline restarts as a whole (its
/// source part, every rendition and the transcoder worker); a part answers `409
/// managed_by_stream`.
pub(crate) async fn restart_stream(
    State(api): State<ApiState>,
    Path(id): Path<String>,
) -> Response {
    let facade = crate::inline_facade::Facade::of(&api);
    if let Some(r) = facade.managed_conflict(&id) {
        return r;
    }
    let config = facade.config();
    let Some(stream) = config.stream(&id) else {
        return stream_not_found(&id);
    };
    if !stream.enabled {
        return fail(
            StatusCode::CONFLICT,
            "stream_disabled",
            "the stream is disabled; there is nothing to restart",
            &[],
        );
    }
    let Some(inline) = facade.inline(&id) else {
        if let Err(response) = restart_one(&api, id.clone()).await {
            return response;
        }
        return ok(&api, &json!({ "restarted": true }));
    };
    // A node of a cluster may run only some parts of an inline stream (ingest here, the
    // renditions elsewhere): the parts that run here restart, the others are not asked for.
    let runtime = api.runtime();
    let parts = local_parts(inline, |part| {
        runtime.get(&gammity_core::StreamId::new(part)).is_some()
    });
    let mut restarted: Vec<String> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    // One part that cannot restart does not keep the others from restarting.
    for (part, label) in parts {
        match restart_one(&api, part).await {
            Ok(()) => restarted.push(label),
            Err(response) => failed.push(json!({
                "part": label,
                "status": response.status().as_u16(),
            })),
        }
    }
    // The worker last, onto the restarted source (when it runs here).
    let transcoder = api
        .hub()
        .transcoders()
        .is_some_and(|m| m.restart(&inline.transcoder));
    if restarted.is_empty() && failed.is_empty() && !transcoder {
        return fail(
            StatusCode::CONFLICT,
            "not_running_here",
            "no part of the stream runs on this node",
            &[],
        );
    }
    if restarted.is_empty() && !transcoder {
        return fail(
            StatusCode::CONFLICT,
            "restart_failed",
            "no part of the stream could be restarted",
            &[],
        );
    }
    if transcoder {
        restarted.push(gammity_config::inline::TRANSCODE.to_owned());
    }
    ok(
        &api,
        &json!({ "restarted": failed.is_empty(), "parts": restarted, "failed": failed }),
    )
}

/// The parts of inline stream `s` that run on this node (`local`), source first so the
/// renditions restart onto a fresh source: `(internal id, part label)` with the label
/// `source` or the rendition id.
fn local_parts(
    s: &gammity_config::inline::InlineStream,
    local: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    std::iter::once((s.source.clone(), gammity_config::inline::SOURCE.to_owned()))
        .chain(
            s.renditions
                .iter()
                .map(|r| (r.stream.clone(), r.id.clone())),
        )
        .filter(|(part, _)| local(part))
        .collect()
}

/// Restarts one stream of the engine and waits for the answer.
#[allow(
    clippy::result_large_err,
    reason = "the error is a ready HTTP response handed straight back to axum, once per request"
)]
async fn restart_one(api: &ApiState, id: String) -> Result<(), Response> {
    let (reply, answer) = oneshot::channel();
    if !api
        .command(ControlCommand::RestartStream { id, reply })
        .await
    {
        return Err(fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "the engine is not reachable",
            &[],
        ));
    }
    match tokio::time::timeout(RESTART_WAIT, answer).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(message))) => Err(fail(StatusCode::CONFLICT, "restart_failed", &message, &[])),
        Ok(Err(_)) | Err(_) => Err(fail(
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
            "the engine did not answer in time",
            &[],
        )),
    }
}

/// `POST /streams/{id}/input`: manual input selection or back to automatic. Runtime state
/// only; nothing is written to the config.
async fn select_input(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Json<SelectInputRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected { \"input\": \"<input id>\" }, { \"input\": null } or { \"auto\": true }",
            &[],
        );
    };
    let auto = body.auto == Some(true);
    if auto && body.input.is_some() {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "give either an input or \"auto\": true, not both",
            &[],
        );
    }
    let input = if auto { None } else { body.input };
    let facade = crate::inline_facade::Facade::of(&api);
    if let Some(r) = facade.managed_conflict(&id) {
        return r;
    }
    let config = facade.config();
    let Some(stream) = config.stream(&id) else {
        return stream_not_found(&id);
    };
    // A stream that is transcoded inline switches the inputs of its source part.
    let target = facade.facet(&id, crate::inline_facade::Facet::Inputs);
    if !stream.enabled {
        return fail(
            StatusCode::CONFLICT,
            "stream_disabled",
            "the stream is disabled",
            &[],
        );
    }
    let sid = gammity_core::StreamId::new(&target);
    match api.runtime().select_input(&sid, input.as_deref()) {
        Ok(()) => {
            match &input {
                Some(i) => {
                    tracing::info!(stream = %id, input = %i, "manual input selection requested")
                }
                None => tracing::info!(stream = %id, "automatic input selection requested"),
            }
            ok(
                &api,
                &json!({ "automatic": input.is_none(), "input": input }),
            )
        }
        Err(gammity_core::SelectInputError::UnknownInput(input)) => fail(
            StatusCode::NOT_FOUND,
            "input_not_found",
            &format!("stream '{id}' has no usable input '{input}'"),
            &[],
        ),
        Err(gammity_core::SelectInputError::UnknownStream(_)) => fail(
            StatusCode::CONFLICT,
            "stream_not_running",
            "the stream is not running",
            &[],
        ),
    }
}

#[derive(Debug, Deserialize)]
struct SessionsQuery {
    /// Client names (comma separated; a known client or a claimed name): only their sessions
    /// are listed.
    client: Option<String>,
}

async fn list_sessions(
    State(api): State<ApiState>,
    Query(query): Query<SessionsQuery>,
) -> Response {
    let mut snapshots = api.runtime().session_registry().snapshots();
    let wanted: Vec<&str> = query
        .client
        .as_deref()
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !wanted.is_empty() {
        snapshots.retain(|s| {
            [s.client.as_deref(), s.client_claimed.as_deref()]
                .into_iter()
                .flatten()
                .any(|c| wanted.contains(&c))
        });
    }
    let mut sessions: Vec<SessionInfo> = api.hub().session_infos(&snapshots);
    // Sessions on a part of a stream that is transcoded inline are listed under the stream.
    crate::stats_hub::attribute_sessions(&mut sessions, &crate::inline_facade::Facade::of(&api));
    ok(&api, &sessions)
}

async fn close_session(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let registry = api.runtime().session_registry();
    let found = id
        .parse::<u64>()
        .ok()
        .and_then(|n| registry.snapshots().into_iter().find(|s| s.id.get() == n));
    match found {
        Some(session) => {
            registry.close(session.id, REASON_ADMIN);
            ok(&api, &json!({ "closed": true }))
        }
        None => fail(
            StatusCode::NOT_FOUND,
            "session_not_found",
            &format!("session '{id}' does not exist (any more)"),
            &[],
        ),
    }
}

async fn system(State(api): State<ApiState>) -> Response {
    ok(&api, &api.hub().system_info())
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    minutes: Option<usize>,
}

async fn history(State(api): State<ApiState>, Query(query): Query<HistoryQuery>) -> Response {
    let minutes = query.minutes.unwrap_or(60).clamp(1, 60);
    ok(&api, &api.hub().history(minutes))
}

#[derive(Debug, Deserialize)]
struct LogQuery {
    stream: Option<String>,
    level: Option<LogLevel>,
    limit: Option<usize>,
}

async fn logs(State(api): State<ApiState>, Query(query): Query<LogQuery>) -> Response {
    let filter = LogFilter {
        stream: query.stream.filter(|s| !s.is_empty()),
        level: query.level,
    };
    let limit = query.limit.unwrap_or(LOG_DEFAULT).clamp(1, LOG_MAX);
    let lines: Vec<LogLine> = api
        .logs()
        .tail(&filter, limit)
        .iter()
        .map(|l| (**l).clone())
        .collect();
    ok(&api, &lines)
}

/// How often an open WebSocket re-checks that its credentials are still valid.
const WS_RECHECK: Duration = Duration::from_secs(5);

async fn ws_upgrade(
    State(api): State<ApiState>,
    Extension(principal): Extension<Principal>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade
        .protocols([crate::cors::WS_PROTOCOL])
        .max_message_size(ws::MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| async move {
            let limits = api.ws_limits();
            let cancel = api.cancel().child_token();
            // A logout, an expired session or a removed/disabled user ends the connection.
            let watch = {
                let auth = api.auth().clone();
                let cancel = cancel.clone();
                let principal = principal.clone();
                tokio::spawn(async move {
                    let mut tick = tokio::time::interval(WS_RECHECK);
                    loop {
                        tokio::select! {
                            () = cancel.cancelled() => break,
                            _ = tick.tick() => if !auth.still_valid(&principal) {
                                cancel.cancel();
                                break;
                            },
                        }
                    }
                })
            };
            let role = auth::user_role(principal.role);
            let reason = ws::run_connection_as(socket, &api, limits, cancel.clone(), role).await;
            cancel.cancel();
            watch.abort();
            tracing::debug!(?reason, "websocket connection ended");
        })
}

// ---- fallback --------------------------------------------------------------------------

/// Unknown `/api` paths are a JSON 404 (never the SPA); play paths go to the play router;
/// everything else is the SPA.
async fn fallback(State(state): State<AppState>, request: Request) -> Response {
    let client = match &state.api {
        Some(api) => {
            let connect = request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0);
            api.auth().client_ip(connect, request.headers())
        }
        None => peer_of(&request),
    };
    // Only applied to the UI below, never to play paths.
    let host_denied = state
        .api
        .as_ref()
        .and_then(|api| host_violation(api, &request));
    let is_tls = request
        .extensions()
        .get::<crate::tls::ListenerTls>()
        .is_some();
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return api_not_found().await;
    }
    if state.play.is_some()
        && let Some(api) = &state.shared
    {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        // Prometheus on a play listener, only when the config makes it public.
        if path == "/metrics" && api.config().config().http.metrics_public {
            return metrics_response(api).await;
        }
        if matches!(path, "/playlist.m3u8" | "/playlist.m3u") {
            return if api.config().config().http.playlist.enabled {
                crate::playlist::serve(api, &parts.method, &parts.uri, &parts.headers, peer, is_tls)
                    .await
            } else {
                (StatusCode::NOT_FOUND, "playlists are not enabled\n").into_response()
            };
        }
    }
    // The balancer (task 15.9, AD-52): `/lb/<play path>` on a node with the `balancer` role
    // redirects to a delivery node, or serves the play path here.
    let mut lb_uri = None;
    let mut lb_fallback = false;
    if state.play.is_some()
        && let Some(api) = &state.shared
        && (path == crate::cluster::balancer::PREFIX || path.starts_with("/lb/"))
        && crate::cluster::balancer::is_balancer(api)
    {
        match crate::cluster::balancer::answer(
            api,
            &parts.method,
            &parts.uri,
            &parts.headers,
            client,
        )
        .await
        {
            crate::cluster::balancer::Answer::Respond(response) => return response,
            crate::cluster::balancer::Answer::Local { uri, fallback } => {
                lb_uri = Some(uri);
                lb_fallback = fallback;
            }
        }
    }
    // WHEP signalling (AD-66) carries an SDP offer in the body of a `POST`.
    let whep_path = lb_uri.as_ref().map_or(path, |u| u.path());
    if let Some(play) = &state.play
        && play::is_whep_path(&parts.method, whep_path)
    {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        let bytes = if parts.method == Method::POST {
            match axum::body::to_bytes(body, gammity_output::webrtc::MAX_OFFER).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return (StatusCode::PAYLOAD_TOO_LARGE, "the offer is too large\n")
                        .into_response();
                }
            }
        } else {
            axum::body::Bytes::new()
        };
        let uri = lb_uri.as_ref().unwrap_or(&parts.uri);
        if let Some(response) =
            play::serve_whep(play, &parts.method, uri, &parts.headers, peer, &bytes).await
        {
            return response;
        }
        if lb_fallback {
            return crate::cluster::balancer::unavailable();
        }
        return (StatusCode::NOT_FOUND, "no such WHEP endpoint\n").into_response();
    }
    if let (Some(play), Some(uri)) = (&state.play, &lb_uri) {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        return match play::serve(play, &parts.method, uri, &parts.headers, peer).await {
            Some(response) if !(lb_fallback && response.status() == StatusCode::NOT_FOUND) => {
                response
            }
            _ if lb_fallback => crate::cluster::balancer::unavailable(),
            _ => (StatusCode::NOT_FOUND, "no such play path\n").into_response(),
        };
    }
    if let Some(play) = &state.play {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        if play::is_clearkey_path(&parts.method, path) {
            // The ClearKey licence endpoint of an output with `drm` (AD-67) needs the body.
            let Ok(bytes) =
                axum::body::to_bytes(body, gammity_output::drm::MAX_LICENCE_REQUEST).await
            else {
                return (StatusCode::PAYLOAD_TOO_LARGE, "licence request too large\n")
                    .into_response();
            };
            if let Some(response) =
                play::serve_clearkey(play, &parts.uri, &parts.headers, peer, &bytes).await
            {
                return response;
            }
        }
        if let Some(response) =
            play::serve(play, &parts.method, &parts.uri, &parts.headers, peer).await
        {
            return response;
        }
        // Last of the play routes: the Flussonic JSON of a stream (`media_info.json`, and
        // `recording_status.json` of a stream without an archive).
        if let Some(response) = play::serve_flussonic(
            play,
            state.shared.as_ref(),
            &parts.method,
            &parts.uri,
            &parts.headers,
            peer,
        )
        .await
        {
            return response;
        }
    }
    if !state.ui {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    }
    if let Some(api) = &state.api
        && let Some(denied) = loopback_only_violation(api, client)
    {
        return denied;
    }
    if let Some(denied) = host_denied {
        return denied;
    }
    let csp = state.api.as_ref().map(|api| {
        let host = parts
            .headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok());
        ui::csp_for(&api.config().config(), host)
    });
    ui::serve(&parts.method, path, &parts.headers, csp.as_deref())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn a_group_restart_names_only_the_parts_that_run_here() {
        let file: gammity_config::Config = gammity_config::parse_str(
            r#"{ "version": 1, "streams": [ { "id": "tv",
                "inputs": [ { "type": "udp", "id": "in", "address": "239.255.1.1", "port": 5000 } ],
                "transcode": { "renditions": [
                  { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
                  { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800 } } ] } } ] }"#,
        )
        .unwrap();
        let lowered = gammity_config::inline::lower(&std::sync::Arc::new(file));
        let s = lowered.map.stream("tv").unwrap();
        let all = super::local_parts(s, |_| true);
        assert_eq!(
            all,
            [
                ("tv~source".to_owned(), "source".to_owned()),
                ("tv".to_owned(), "hd".to_owned()),
                ("tv~sd".to_owned(), "sd".to_owned())
            ]
        );
        // An ingest node runs the source only; a deliver node the renditions only.
        let ingest = super::local_parts(s, |p| p == "tv~source");
        assert_eq!(ingest, [("tv~source".to_owned(), "source".to_owned())]);
        let deliver = super::local_parts(s, |p| p != "tv~source");
        assert_eq!(deliver.len(), 2);
        assert!(super::local_parts(s, |_| false).is_empty());
    }

    use super::*;
    use axum::http::HeaderValue;

    fn headers(origin: Option<&str>, host: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        h
    }

    fn request(host: Option<&str>, listener: Option<&str>) -> Request {
        let mut builder = Request::builder().uri("/config");
        if let Some(host) = host {
            builder = builder.header(header::HOST, host);
        }
        let mut request = builder.body(axum::body::Body::empty()).unwrap();
        if let Some(addr) = listener {
            request
                .extensions_mut()
                .insert(ListenerAddr(addr.parse().unwrap()));
        }
        request
    }

    #[test]
    fn host_rules() {
        assert!(host_allowed(&request(Some("localhost:8000"), None)));
        assert!(host_allowed(&request(Some("127.0.0.2"), None)));
        assert!(host_allowed(&request(Some("[::1]:8000"), None)));
        assert!(host_allowed(&request(Some("[::ffff:127.0.0.1]:80"), None)));
        assert!(!host_allowed(&request(Some("evil.example"), None)));
        assert!(!host_allowed(&request(
            Some("localhost.evil.example"),
            None
        )));
        assert!(!host_allowed(&request(
            Some("127.0.0.1.evil.example"),
            None
        )));
        // The listener's own specific address is accepted; a wildcard bind is not a name.
        assert!(host_allowed(&request(
            Some("10.0.0.5:8000"),
            Some("10.0.0.5:8000")
        )));
        assert!(!host_allowed(&request(
            Some("10.0.0.6:8000"),
            Some("10.0.0.5:8000")
        )));
        assert!(!host_allowed(&request(
            Some("0.0.0.0:8000"),
            Some("0.0.0.0:8000")
        )));
        // No Host at all is not a browser.
        assert!(host_allowed(&request(None, None)));
    }

    #[test]
    fn loopback_only_without_users() {
        assert!(loopback_only(0));
        assert!(!loopback_only(3));
    }

    #[test]
    fn origin_rules() {
        assert!(origin_allowed(&headers(None, "10.0.0.5:8000")));
        assert!(origin_allowed(&headers(
            Some("http://10.0.0.5:8000"),
            "10.0.0.5:8000"
        )));
        assert!(origin_allowed(&headers(
            Some("http://localhost:5173"),
            "127.0.0.1:8000"
        )));
        assert!(origin_allowed(&headers(
            Some("http://[::1]:5173"),
            "127.0.0.1:8000"
        )));
        assert!(!origin_allowed(&headers(
            Some("https://evil.example"),
            "127.0.0.1:8000"
        )));
        assert!(!origin_allowed(&headers(
            Some("http://10.0.0.9:8000"),
            "10.0.0.5:8000"
        )));
    }
}
