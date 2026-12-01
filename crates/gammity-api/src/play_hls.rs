//! HLS routes of the play router: `{base}/index.m3u8` and `{base}/{sequence}.ts` of the
//! running HLS outputs (base `/hls/{id}` by default); with `container: "fmp4"` also the
//! media playlists `{base}/{name}.m3u8` and the CMAF files `{base}/{track}/init.mp4` and
//! `{base}/{track}/{sequence}.m4s`. With the subtitle format `srt`, `{base}/sub0.srt` is the
//! SRT download of a subtitle track (`text/plain`, never cached). An output with
//! `encryption` also answers `{base}/key/{period}.key`: the 16 key bytes
//! (`application/octet-stream`, `no-store`), after the same access check as a segment, so a
//! refused client gets the same status for the key as for a segment.
//!
//! Every request (playlist and segments) goes through the same access gate as HTTP-TS
//! (`SessionRegistry::access`, protocol `hls`); a play token signs the stream id, so the
//! token of the playlist URL, which is appended to every segment URI, works for all of them.
//! Responses carry the cache headers a CDN or player needs: the playlist must be re-read
//! (`no-cache`), a segment never changes (its name is a sequence number that is never
//! reused, so it gets a long `max-age` and `immutable`; so do the fMP4 init segments, whose
//! track names are unique too). Browsers (hls.js) need CORS: every
//! HLS response carries `Access-Control-Allow-Origin` (`*` unless configured otherwise with
//! [`PlayState::set_cors_origin`]) and `OPTIONS` preflights are answered.
//!
//! Low-latency outputs (AD-28) answer blocking requests: a playlist request with
//! `_HLS_msn`/`_HLS_part` and a request for the hinted part wait (see
//! [`gammity_output::HlsEndpoint::serve_async`]). Malformed directives are a 400, a wait
//! that times out a 503 and a client with too many waiting requests a 429, all `no-store`;
//! the playlist of a blocking request is `no-cache` like any playlist, parts are immutable
//! like segments (with fMP4 also the CMAF chunks `{base}/{track}/{sequence}.{part}.m4s`). A
//! client that goes away while waiting frees its waiter at once (the request future is
//! dropped).

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_core::access::{AccessProtocol, AccessRequest};
use gammity_core::session::sanitize_query;
use gammity_core::{OutputId, StreamId};
use gammity_output::{HlsReply, SegmentAdmission, SegmentClient};

use super::{MAX_USER_AGENT, PlayState, forwarded_client, raw_query};

/// Path prefix of the default HLS routes; an unknown path below it is a 404, not the SPA.
const HLS_PREFIX: &str = "/hls/";
/// `Cache-Control` of the playlist.
const PLAYLIST_CACHE: &str = "no-cache";
/// `Cache-Control` of a segment.
pub(super) const SEGMENT_CACHE: &str = "max-age=86400, immutable";

/// Serves `uri` if it is an HLS path. Returns `None` when it is not.
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let path = uri.path();
    let Some((endpoint, resource)) = state.registry.hls().lookup(path) else {
        return path.starts_with(HLS_PREFIX).then(|| {
            with_cors(
                state,
                (StatusCode::NOT_FOUND, "no such stream\n").into_response(),
            )
        });
    };
    let licence = matches!(resource, gammity_output::HlsResource::ClearKeyLicence);
    if method == Method::OPTIONS {
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static(if licence {
                "POST, OPTIONS"
            } else {
                "GET, HEAD, OPTIONS"
            }),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(if licence { "content-type" } else { "range" }),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("86400"),
        );
        return Some(with_cors(state, r));
    }
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        return Some(with_cors(state, r));
    }

    let client = match admit(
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
        Err(response) => return Some(with_cors(state, *response)),
    };
    // `?tracks=` / `?alang=`: the TS segments of this request carry only the chosen streams
    // (the playlists keep the query on every segment URI, so the choice travels along).
    let selection = match gammity_output::tracks::parse_query(uri.query()) {
        Ok(selection) => selection,
        Err(e) => return Some(with_cors(state, super::bad_tracks(&e))),
    };
    let tracks = selection.filter();
    if tracks.is_some() && endpoint.cipher().is_some() {
        return Some(with_cors(
            state,
            no_store(
                StatusCode::BAD_REQUEST,
                "tracks cannot be combined with the encryption of this output\n".to_owned(),
            ),
        ));
    }
    // An fMP4 output has no TS packets to filter: refuse at the first request (the playlist),
    // not only at the first segment.
    if tracks.is_some() && endpoint.cmaf_store().is_some() {
        return Some(with_cors(
            state,
            no_store(
                StatusCode::BAD_REQUEST,
                "tracks selection works on TS segments only (not on fMP4 outputs)\n".to_owned(),
            ),
        ));
    }
    // The segment a low-latency part (not the first) belongs to, and the output that holds it:
    // this one, or the variant of an ABR ladder that `v/{stream}/...` names.
    let part_of = match &resource {
        gammity_output::HlsResource::Part(sequence, index) if *index > 0 => {
            Some((Arc::clone(&endpoint), *sequence))
        }
        gammity_output::HlsResource::Variant(variant, inner) => match &**inner {
            gammity_output::HlsResource::Part(sequence, index) if *index > 0 => state
                .registry
                .hls()
                .member(variant, gammity_config::model::HlsContainer::Ts)
                .map(|member| (member, *sequence)),
            _ => None,
        },
        _ => None,
    };
    // An on-demand output starts its segmenter now and a playlist request waits for the
    // first segments (after the access check: a refused request starts nothing).
    endpoint.demand(&resource).await;
    let response = match endpoint.serve_async(resource, client, head).await {
        HlsReply::Playlist(text) => {
            let len = text.len();
            let body = if head {
                Body::empty()
            } else {
                Body::from(text)
            };
            let mut r = Response::new(body);
            let h = r.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.apple.mpegurl"),
            );
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(PLAYLIST_CACHE),
            );
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            r
        }
        HlsReply::Segment { parts, len } => {
            let (parts, len) = match &tracks {
                Some(filter) => {
                    // A low-latency part after the first has no PAT or PMT of its own: the
                    // programme is the one this output sends, read from the header of its
                    // segment (the output's own `filter` has been applied to it).
                    let seed = part_of
                        .and_then(|(holder, seq)| holder.store().part(seq, 0))
                        .map(|first| gammity_output::tracks::leading_psi(first.parts()))
                        .unwrap_or_default();
                    let parts = gammity_output::tracks::filter_segment(&parts, filter, &seed);
                    let len = gammity_output::tracks::total_len(&parts);
                    (parts, len)
                }
                None => (parts, len),
            };
            let body = if head {
                Body::empty()
            } else {
                Body::from_stream(Parts { parts, next: 0 })
            };
            let mut r = Response::new(body);
            let h = r.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(SEGMENT_CACHE),
            );
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            r
        }
        HlsReply::Mp4(_) if tracks.is_some() => no_store(
            StatusCode::BAD_REQUEST,
            "tracks selection works on TS segments only (not on fMP4 outputs)\n".to_owned(),
        ),
        HlsReply::Mp4(data) => mp4_response(data, "video/mp4", head),
        HlsReply::WebVtt(text) => mp4_response(Bytes::from(text), "text/vtt; charset=utf-8", head),
        HlsReply::Srt(text) => srt_response(text, head),
        HlsReply::Key(key) => key_response(key.as_bytes(), head),
        HlsReply::ClearKey(reply) => clearkey_response(reply, head),
        HlsReply::Unsupported(reason) => unsupported(&reason),
        HlsReply::NotReady { retry_after_s } => {
            let mut r = (StatusCode::SERVICE_UNAVAILABLE, "stream is starting\n").into_response();
            let h = r.headers_mut();
            h.insert(header::RETRY_AFTER, HeaderValue::from(retry_after_s));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        HlsReply::NotFound => {
            let mut r = (StatusCode::NOT_FOUND, "no such segment\n").into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        HlsReply::SessionClosed => (StatusCode::FORBIDDEN, "session closed\n").into_response(),
        HlsReply::BadRequest(reason) => no_store(StatusCode::BAD_REQUEST, format!("{reason}\n")),
        HlsReply::BlockTimeout => no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            "the requested segment or part did not arrive in time\n".to_owned(),
        ),
        HlsReply::TooManyWaiters => no_store(
            StatusCode::TOO_MANY_REQUESTS,
            "too many blocking requests\n".to_owned(),
        ),
    };
    Some(with_cors(state, response))
}

/// An error answer that no cache may keep.
fn no_store(status: StatusCode, text: String) -> Response {
    let mut r = (status, text).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// Runs the access gate for a segmented-output request (HLS or DASH) and describes the
/// admitted client. The refusal is the response to send.
pub(super) async fn admit(
    state: &PlayState,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    stream: &StreamId,
    output: &OutputId,
    protocol: AccessProtocol,
) -> Result<SegmentClient, Box<Response>> {
    admit_probe(state, uri, headers, peer, stream, output, protocol, false).await
}

/// [`admit`] for a request that may only be asking whether the client could play (an HTTP
/// `HEAD`): `probe` keeps a connection-counting decider from reserving a slot.
#[allow(clippy::too_many_arguments)]
pub(super) async fn admit_probe(
    state: &PlayState,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    stream: &StreamId,
    output: &OutputId,
    protocol: AccessProtocol,
    probe: bool,
) -> Result<SegmentClient, Box<Response>> {
    // A passive node of a hot-standby pair does not serve Simulcrypt-scrambled streams.
    if let Some(r) = state.standby_refusal(stream.as_str()) {
        return Err(Box::new(r));
    }
    let remote = forwarded_client(peer, headers, &state.trusted_proxies.load());
    let ip = remote.map(|a| a.ip().to_canonical());
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(MAX_USER_AGENT).collect::<String>());
    let token = uri.query().and_then(token_of);
    let mut access = AccessRequest::new(stream.clone(), output.clone(), protocol);
    access.ip = ip;
    access.user_agent.clone_from(&user_agent);
    access.query = raw_query(uri.query());
    access.path = Some(uri.path().to_owned());
    access.host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| h.chars().take(MAX_USER_AGENT).collect());
    access.token.clone_from(&token);
    access.probe = probe;
    access.user = state
        .auth
        .as_ref()
        .and_then(|auth| auth.identify_for_play(headers, ip))
        .and_then(|p| p.user);
    let decision = state.registry.sessions().access().decide(&access).await;
    if !decision.allow {
        let reason = decision.reason.as_deref().unwrap_or("access denied");
        tracing::debug!(%stream, client = ?ip, protocol = protocol.as_str(), %reason, "segmented client refused");
        return Err(Box::new(refusal(&decision)));
    }
    Ok(SegmentClient {
        remote,
        user_agent,
        user: decision.user.clone(),
        admission: Some(SegmentAdmission {
            request: access,
            decision,
        }),
        token,
        query: uri.query().map(sanitize_query).unwrap_or_default(),
        raw_query: uri.query().map(str::to_owned),
    })
}

/// The response for a refused client: its status (401, 403, 404 or 429) with the reason.
pub(super) fn refusal(decision: &gammity_core::access::Decision) -> Response {
    let status = StatusCode::from_u16(decision.deny.http_status()).unwrap_or(StatusCode::FORBIDDEN);
    let reason = decision.reason.as_deref().unwrap_or("access denied");
    (status, format!("{reason}\n")).into_response()
}

/// An fMP4 file (init or media segment): never changes, so it is cached for long.
pub(super) fn mp4_response(data: Bytes, content_type: &'static str, head: bool) -> Response {
    let len = data.len();
    let body = if head {
        Body::empty()
    } else {
        Body::from(data)
    };
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(SEGMENT_CACHE),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    r
}

/// An AES-128 key: 16 bytes that no cache may keep.
fn key_response(key: &[u8; 16], head: bool) -> Response {
    let body = if head {
        Body::empty()
    } else {
        Body::from(Bytes::copy_from_slice(key))
    };
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(key.len()));
    r
}

/// The answer of the ClearKey test endpoint (AD-67): a key (`application/octet-stream`) or a
/// licence (`application/json`), never cached; a refused client gets `403`.
pub(super) fn clearkey_response(reply: gammity_output::drm::ClearKeyReply, head: bool) -> Response {
    use gammity_output::drm::ClearKeyReply;
    match reply {
        ClearKeyReply::Key(key) => key_response(&key, head),
        ClearKeyReply::Licence(json) => {
            let len = json.len();
            let mut r = Response::new(if head {
                Body::empty()
            } else {
                Body::from(json)
            });
            let h = r.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            r
        }
        ClearKeyReply::Refused => no_store(
            StatusCode::FORBIDDEN,
            "the ClearKey licence endpoint is off or not open to this address\n".to_owned(),
        ),
        ClearKeyReply::NotFound => no_store(StatusCode::NOT_FOUND, "no such key\n".to_owned()),
        ClearKeyReply::BadRequest(reason) => {
            no_store(StatusCode::BAD_REQUEST, format!("{reason}\n"))
        }
    }
}

/// An SRT download: plain text that is always re-read (it is a window on the live
/// subtitles).
pub(super) fn srt_response(text: String, head: bool) -> Response {
    let len = text.len();
    let body = if head {
        Body::empty()
    } else {
        Body::from(text)
    };
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PLAYLIST_CACHE),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    r
}

/// The stream's codecs cannot be remuxed (the output status is `unsupported_codec`).
pub(super) fn unsupported(reason: &str) -> Response {
    let mut r = (
        StatusCode::SERVICE_UNAVAILABLE,
        format!("unsupported codec: {reason}\n"),
    )
        .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The raw value of the first `token` query parameter.
fn token_of(query: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == "token")
        .map(|(_, v)| v.to_owned())
        .filter(|v| !v.is_empty())
}

pub(super) fn with_cors(state: &PlayState, mut response: Response) -> Response {
    if let Some(origin) = state.cors_origin.load_full() {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, (*origin).clone());
    }
    response
}

/// The response body of a segment: its parts, zero-copy.
struct Parts {
    parts: Vec<Bytes>,
    next: usize,
}

impl futures_core::Stream for Parts {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let i = self.next;
        self.next += 1;
        Poll::Ready(self.parts.get(i).cloned().map(Ok))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.parts.len().saturating_sub(self.next);
        (left, Some(left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_taken_raw_from_the_query() {
        assert_eq!(token_of("a=1&token=abc%2F&b=2"), Some("abc%2F".into()));
        assert_eq!(token_of("tokens=x"), None);
        assert_eq!(token_of("token="), None);
        assert_eq!(token_of(""), None);
    }
}
