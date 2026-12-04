//! WHEP signalling of the `webrtc` outputs (AD-66, draft-ietf-wish-whep):
//!
//! | Request | Answer |
//! | --- | --- |
//! | `POST {path}/whep` (or `/whep/{stream}`), `Content-Type: application/sdp` | `201 Created`, the SDP answer, `Location: {path}/whep/{token}`, `ETag`, a `Link` per ICE server |
//! | `DELETE {path}/whep/{token}` | `200 OK`: the session ends |
//! | `OPTIONS` with `Access-Control-Request-Method` | `204`, CORS preflight |
//! | `OPTIONS` without it, on the endpoint | `204` with a `Link` per ICE server, for a viewer that may play |
//! | `PATCH` (trickle ICE, ICE restart) | `405`: gammity is ICE-lite and answers with all its candidates |
//!
//! **ICE servers** (`webrtc.ice_servers`): the STUN and TURN servers go out as `Link`
//! headers (RFC 9725 section 4.6), TURN with credentials (short-lived ones when the server
//! shares a secret with gammity). A viewer needs them before it makes its offer, so an
//! `OPTIONS` request on the endpoint that is not a CORS preflight answers with them too
//! (as earlier WHIP drafts had it); it asks the access gate first (as a probe: no slot is
//! taken), and a viewer that may not play gets no `Link` headers.
//!
//! **Access** is decided before the offer is looked at: the access gate with the stream, the
//! output, protocol `webrtc`, the viewer's address, `User-Agent`, `?token=` and user, like
//! every other play route; a refused viewer gets the same status and reason as a refused
//! HLS client. The session that follows is supervised (`max_duration`, re-checks).
//!
//! The session URL carries a random 128-bit token: knowing it is what allows the `DELETE`
//! (the draft's model), so it is never logged.

use std::net::SocketAddr;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::{AccessProtocol, supervise};
use gammity_output::{WhepError, WhepOffer, WhepResource};

use super::PlayState;
use super::hls::{admit, admit_probe, with_cors};

/// The methods of a WHEP endpoint.
const ALLOW: &str = "POST, DELETE, OPTIONS";
/// The response headers a cross-origin player may read.
const EXPOSE: &str = "Location, ETag, Link";

/// Whether a request may be WHEP signalling: the router then reads the body of a `POST`
/// (at most [`gammity_output::webrtc::MAX_OFFER`] bytes) and calls [`serve`].
pub(crate) fn is_whep_path(method: &Method, path: &str) -> bool {
    matches!(
        *method,
        Method::POST | Method::DELETE | Method::OPTIONS | Method::PATCH
    ) && (path.ends_with("/whep")
        || path.contains("/whep/")
        || path.starts_with(gammity_output::webrtc::WHEP_ALIAS_PREFIX))
}

/// Answers WHEP signalling. `None` when no `webrtc` output serves the path.
pub(crate) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    body: &[u8],
) -> Option<Response> {
    let (target, resource) = state.registry.webrtc().lookup(uri.path())?;
    let response = match (method, &resource) {
        (&Method::OPTIONS, WhepResource::Endpoint)
            if !headers.contains_key(header::ACCESS_CONTROL_REQUEST_METHOD) =>
        {
            ice_servers(state, &target, uri, headers, peer).await
        }
        (&Method::OPTIONS, _) => preflight(),
        (&Method::POST, WhepResource::Endpoint) => {
            offer(state, &target, uri, headers, peer, body).await
        }
        (&Method::DELETE, WhepResource::Session(token)) => {
            if state.registry.webrtc().close(&target.base, token) {
                plain(StatusCode::OK, "session ended\n")
            } else {
                plain(StatusCode::NOT_FOUND, "no such session\n")
            }
        }
        (&Method::PATCH, _) => {
            // RFC 9725 (WHIP) and the WHEP draft: a resource without trickle ICE or ICE
            // restarts answers 405.
            not_allowed(
                "trickle ICE is not supported: gammity is ICE-lite and its answer carries \
                 all its candidates\n",
            )
        }
        _ => not_allowed("method not allowed\n"),
    };
    Some(with_cors(state, response))
}

/// `OPTIONS` outside a CORS preflight: the ICE servers for a viewer that may play.
async fn ice_servers(
    state: &PlayState,
    target: &gammity_output::WhepTarget,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Response {
    let mut r = preflight();
    if state.registry.webrtc().ice_links(None).is_empty() {
        return r;
    }
    let Ok(client) = admit_probe(
        state,
        uri,
        headers,
        peer,
        &target.stream,
        &target.output,
        AccessProtocol::WebRtc,
        true,
    )
    .await
    else {
        return r;
    };
    add_links(
        r.headers_mut(),
        &state.registry.webrtc().ice_links(client.user.as_deref()),
    );
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// One `Link` header per ICE server URL.
fn add_links(h: &mut HeaderMap, links: &[gammity_output::IceLink]) {
    for link in links {
        if let Ok(v) = HeaderValue::from_str(&link.header()) {
            h.append(header::LINK, v);
        }
    }
}

async fn offer(
    state: &PlayState,
    target: &gammity_output::WhepTarget,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    body: &[u8],
) -> Response {
    let sdp_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/sdp"));
    if !sdp_type {
        return plain(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "the offer must be sent as Content-Type: application/sdp\n",
        );
    }
    let client = match admit(
        state,
        uri,
        headers,
        peer,
        &target.stream,
        &target.output,
        AccessProtocol::WebRtc,
    )
    .await
    {
        Ok(client) => client,
        Err(response) => return *response,
    };
    let Ok(sdp) = std::str::from_utf8(body) else {
        return plain(StatusCode::BAD_REQUEST, "the offer is not UTF-8 text\n");
    };
    let remote = client
        .remote
        .or(peer)
        .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));
    let answer = match state
        .registry
        .webrtc()
        .offer(
            target,
            WhepOffer {
                sdp: sdp.to_owned(),
                remote,
                user_agent: client.user_agent.clone(),
                user: client.user.clone(),
                query: client.query.clone(),
            },
        )
        .await
    {
        Ok(answer) => answer,
        Err(e) => return refusal(&e),
    };
    if let Some(admission) = &client.admission {
        supervise(
            state.registry.sessions().access(),
            &admission.request,
            &admission.decision,
            &answer.session,
        );
    }
    let token = answer.location.rsplit('/').next().unwrap_or_default();
    let mut r = (StatusCode::CREATED, answer.sdp).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/sdp"),
    );
    if let Ok(v) = HeaderValue::from_str(&answer.location) {
        h.insert(header::LOCATION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("\"{token}\"")) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(EXPOSE),
    );
    add_links(
        h,
        &state.registry.webrtc().ice_links(client.user.as_deref()),
    );
    r
}

/// The status of an offer that was not answered.
fn refusal(e: &WhepError) -> Response {
    let status = match e {
        WhepError::BadOffer(_) => StatusCode::BAD_REQUEST,
        // Understood, but not in a codec gammity can send to this viewer.
        WhepError::CodecNotOffered(_) => StatusCode::UNPROCESSABLE_ENTITY,
        WhepError::Full("webrtc.max_sessions_per_ip") => StatusCode::TOO_MANY_REQUESTS,
        WhepError::NotRunning | WhepError::Unavailable(_) | WhepError::Full(_) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    let mut r = plain(status, &format!("{e}\n"));
    if status == StatusCode::SERVICE_UNAVAILABLE {
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    }
    r
}

fn preflight() -> Response {
    let mut r = StatusCode::NO_CONTENT.into_response();
    let h = r.headers_mut();
    h.insert(header::ALLOW, HeaderValue::from_static(ALLOW));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(ALLOW),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type, authorization, if-match"),
    );
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(EXPOSE),
    );
    h.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    r
}

fn not_allowed(message: &'static str) -> Response {
    let mut r = plain(StatusCode::METHOD_NOT_ALLOWED, message);
    r.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(ALLOW));
    r
}

fn plain(status: StatusCode, message: &str) -> Response {
    let mut r = (status, message.to_owned()).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whep_paths() {
        assert!(is_whep_path(&Method::POST, "/webrtc/tv/whep"));
        assert!(is_whep_path(&Method::DELETE, "/webrtc/tv/whep/abc"));
        assert!(is_whep_path(&Method::OPTIONS, "/whep/tv"));
        assert!(is_whep_path(&Method::PATCH, "/webrtc/tv/whep/abc"));
        assert!(!is_whep_path(&Method::GET, "/webrtc/tv/whep"));
        assert!(!is_whep_path(&Method::POST, "/hls/tv/clearkey"));
    }

    #[test]
    fn refusals_have_the_status_of_their_cause() {
        assert_eq!(
            refusal(&WhepError::BadOffer("x".into())).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            refusal(&WhepError::CodecNotOffered("x".into())).status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            refusal(&WhepError::Full("webrtc.max_sessions_per_ip")).status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        let full = refusal(&WhepError::Full("max_clients"));
        assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(full.headers().contains_key(header::RETRY_AFTER));
        assert_eq!(
            refusal(&WhepError::NotRunning).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn the_preflight_names_the_methods_and_headers() {
        let r = preflight();
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        assert_eq!(r.headers()[header::ACCESS_CONTROL_ALLOW_METHODS], ALLOW);
        assert!(
            r.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS]
                .to_str()
                .unwrap_or_default()
                .contains("content-type")
        );
    }
}
