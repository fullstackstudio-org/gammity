//! `GET /streams/{id}/capture?side=input|output&input=<id>&seconds=N`: a transport stream
//! file of what a stream receives (`side=input`, one input by id) or sends (`side=output`,
//! the default), for the support case "send me a piece of the stream".
//!
//! Limits (this endpoint hands out stream content, so they are tight):
//! - The route needs an operator (the access matrix in [`crate::auth::roles`]).
//! - `seconds` is 1 to 60 (default 10); more is a `400`, never silently cut.
//! - At most 128 MiB ([`MAX_BYTES`]): the file ends at that size, whatever the time.
//! - One capture per stream at a time (`409 capture_running`) and three in all
//!   (`429 rate_limited`); the place is freed when the body ends or the client goes away.
//! - It is a plain subscriber: a slow client can never slow the stream down. When it falls so
//!   far behind that the bus overwrites chunks it has not read, the download is aborted (an
//!   incomplete file that says so beats one with silent gaps).
//! - An input is only tapped while it runs (`409 input_not_running`): a capture never opens a
//!   source, so it cannot open a socket, tune a DVB frontend or widen the PID filters of an
//!   adapter (it subscribes with an empty demand, which adds nothing to what the others want).
//! - Nothing is sent before the first data is there (`409 no_data` after at most 10 s).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_core::bus::{BusRx, RecvError};
use gammity_core::{Demand, SourceSubscription, StreamId};
use serde::Deserialize;
use tokio::time::Instant;

use crate::ApiState;
use crate::router::{fail, stream_not_found};

/// Longest capture, in seconds.
pub(crate) const MAX_SECONDS: u64 = 60;
/// Default capture length, in seconds.
const DEFAULT_SECONDS: u64 = 10;
/// Largest file, in bytes.
pub(crate) const MAX_BYTES: u64 = 128 * 1024 * 1024;
/// Captures running at the same time, over all streams.
const MAX_TOTAL: usize = 3;
/// How long to wait for the first data before answering `409 no_data`.
const FIRST_DATA: Duration = Duration::from_secs(10);

/// The captures running right now. Shared by the clones of an [`ApiState`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Captures {
    active: Arc<Mutex<HashSet<String>>>,
    /// The packet captures (`/captures`).
    jobs: Arc<crate::packet_capture::PacketCaptures>,
}

/// A place in [`Captures`]; frees it when dropped.
#[derive(Debug)]
struct Slot {
    captures: Captures,
    stream: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.captures
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.stream);
    }
}

impl Captures {
    /// The packet captures of this server.
    pub(crate) fn jobs(&self) -> &Arc<crate::packet_capture::PacketCaptures> {
        &self.jobs
    }

    fn start(&self, stream: &str) -> Result<Slot, Response> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if active.contains(stream) {
            return Err(fail(
                StatusCode::CONFLICT,
                "capture_running",
                &format!("stream '{stream}' is being captured already"),
                &[],
            ));
        }
        if active.len() >= MAX_TOTAL {
            return Err(fail(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                &format!("{MAX_TOTAL} captures are running already; try again in a moment"),
                &[],
            ));
        }
        active.insert(stream.to_owned());
        Ok(Slot {
            captures: self.clone(),
            stream: stream.to_owned(),
        })
    }

    /// Number of captures running (tests).
    #[cfg(test)]
    pub(crate) fn running(&self) -> usize {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Query of the capture route.
#[derive(Debug, Deserialize)]
pub(crate) struct CaptureQuery {
    /// `input` or `output` (default).
    side: Option<String>,
    /// The input id; required for `side=input`.
    input: Option<String>,
    /// Length in seconds, 1 to 60 (default 10).
    seconds: Option<u64>,
    /// A part of a stream that is transcoded inline (`source` or a rendition id); default:
    /// the source part for `side=input`, the primary rendition for `side=output`.
    part: Option<String>,
}

/// Where the data comes from.
enum Feed {
    Bus(BusRx),
    Source(Box<SourceSubscription>),
}

impl Feed {
    async fn recv(&mut self) -> Result<Bytes, RecvError> {
        let chunk = match self {
            Self::Bus(rx) => rx.recv().await?,
            Self::Source(sub) => sub.rx().recv().await?,
        };
        Ok(chunk.data().clone())
    }
}

fn bad(message: &str) -> Response {
    fail(StatusCode::BAD_REQUEST, "bad_request", message, &[])
}

/// A name for the download: only letters, digits, `-`, `_` and `.`.
fn file_name(stream: &str, side: &str, input: Option<&str>) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match input {
        Some(input) => format!("{}-{side}-{}-{at}.ts", clean(stream), clean(input)),
        None => format!("{}-{side}-{at}.ts", clean(stream)),
    }
}

/// `GET /streams/{id}/capture`.
pub(crate) async fn get(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<CaptureQuery>,
) -> Response {
    let seconds = query.seconds.unwrap_or(DEFAULT_SECONDS);
    if seconds == 0 || seconds > MAX_SECONDS {
        return bad(&format!("`seconds` is 1 to {MAX_SECONDS}"));
    }
    let side = query.side.as_deref().unwrap_or("output");
    if !matches!(side, "input" | "output") {
        return bad("`side` is `input` or `output`");
    }
    let facade = crate::inline_facade::Facade::of(&api);
    if facade.config().stream(&id).is_none() {
        return stream_not_found(&id);
    }
    let facet = if side == "input" {
        crate::inline_facade::Facet::Capture
    } else {
        crate::inline_facade::Facet::Output
    };
    let target = match facade.resolve(&id, query.part.as_deref(), facet) {
        Ok(t) => t,
        Err(r) => return *r,
    };
    let slot = match api.captures().start(&id) {
        Ok(slot) => slot,
        Err(r) => return r,
    };
    let stream_id = StreamId::new(&target);
    let (mut feed, name) = if side == "output" {
        let Some(publisher) = api.runtime().view().publisher(&stream_id) else {
            return fail(
                StatusCode::CONFLICT,
                "stream_not_running",
                &format!("stream '{id}' is not running"),
                &[],
            );
        };
        (
            Feed::Bus(publisher.bus.subscribe()),
            file_name(&id, "output", None),
        )
    } else {
        let Some(input_id) = query.input.as_deref().filter(|s| !s.is_empty()) else {
            return bad("`side=input` needs `input=<input id>`");
        };
        let Some(runtime) = api.runtime().get(&stream_id) else {
            return fail(
                StatusCode::CONFLICT,
                "stream_not_running",
                &format!("stream '{id}' is not running"),
                &[],
            );
        };
        let Some(input) = runtime.inputs.iter().find(|i| i.id == input_id) else {
            return fail(
                StatusCode::NOT_FOUND,
                "input_not_found",
                &format!("stream '{id}' has no input '{input_id}'"),
                &[],
            );
        };
        let (Some(factory), Some(key)) = (&input.factory, &input.source) else {
            return fail(
                StatusCode::CONFLICT,
                "input_not_running",
                &format!("input '{input_id}' cannot be used (see the stream status)"),
                &[],
            );
        };
        let Some(sources) = api.sources() else {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "this server cannot tap an input",
                &[],
            );
        };
        // Only a source that runs: a capture opens nothing.
        if !sources.contains(key) {
            return fail(
                StatusCode::CONFLICT,
                "input_not_running",
                &format!(
                    "input '{input_id}' is not receiving right now (it is a standby input, or the stream is stopped)"
                ),
                &[],
            );
        }
        // An empty demand: the union with what the running streams want stays what it was.
        let demand = Demand {
            programs: Some(BTreeSet::new()),
            pids: Some(BTreeSet::new()),
            emm_caids: BTreeSet::new(),
        };
        match sources.subscribe(factory, demand) {
            Ok(sub) => (
                Feed::Source(Box::new(sub)),
                file_name(&id, "input", Some(input_id)),
            ),
            Err(e) => {
                return fail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    &e.to_string(),
                    &[],
                );
            }
        }
    };

    // Nothing is promised before the first data is in: a capture of a stream without data is an
    // error, not an empty file.
    let first = match tokio::time::timeout(FIRST_DATA.min(Duration::from_secs(seconds)), async {
        loop {
            match feed.recv().await {
                Ok(bytes) => return Some(bytes),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    })
    .await
    {
        Ok(Some(bytes)) => bytes,
        _ => {
            return fail(
                StatusCode::CONFLICT,
                "no_data",
                &format!("no data arrived on the {side} of stream '{id}'"),
                &[],
            );
        }
    };
    tracing::info!(stream = %id, side, seconds, "capture started");

    struct State2 {
        feed: Feed,
        first: Option<Bytes>,
        sent: u64,
        deadline: Instant,
        done: bool,
        // Held until the body ends or is dropped.
        _slot: Slot,
    }
    let state = State2 {
        feed,
        first: Some(first),
        sent: 0,
        deadline: Instant::now() + Duration::from_secs(seconds),
        done: false,
        _slot: slot,
    };
    let stream = futures_util::stream::unfold(state, |mut st| async move {
        if st.done {
            return None;
        }
        let bytes = match st.first.take() {
            Some(bytes) => bytes,
            None => {
                tokio::select! {
                    () = tokio::time::sleep_until(st.deadline) => return None,
                    r = st.feed.recv() => match r {
                        Ok(bytes) => bytes,
                        Err(RecvError::Closed) => return None,
                        Err(RecvError::Lagged(n)) => {
                            tracing::warn!(missed = n, "capture aborted: the client reads too slowly");
                            st.done = true;
                            let e = io::Error::other(
                                "the client reads too slowly; the capture was aborted",
                            );
                            return Some((Err(e), st));
                        }
                    },
                }
            }
        };
        let room = usize::try_from(MAX_BYTES - st.sent).unwrap_or(usize::MAX);
        let bytes = if bytes.len() >= room {
            // The size cap: end the file at a whole packet.
            st.done = true;
            bytes.slice(..room - room % 188)
        } else {
            bytes
        };
        st.sent += bytes.len() as u64;
        Some((Ok::<Bytes, io::Error>(bytes), st))
    });
    let mut response = Response::new(Body::from_stream(stream));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = HeaderValue::from_str(&MAX_BYTES.to_string()) {
        headers.insert("x-capture-limit-bytes", value);
    }
    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn one_capture_per_stream_and_three_in_all() {
        let captures = Captures::default();
        let a = captures.start("a").unwrap();
        let again = captures.start("a").unwrap_err();
        assert_eq!(again.status(), StatusCode::CONFLICT);
        let _b = captures.start("b").unwrap();
        let _c = captures.start("c").unwrap();
        let full = captures.start("d").unwrap_err();
        assert_eq!(full.status(), StatusCode::TOO_MANY_REQUESTS);
        drop(a);
        assert_eq!(captures.running(), 2);
        let _d = captures.start("d").unwrap();
    }

    #[test]
    fn the_file_name_is_plain() {
        let name = file_name("news 24/hd", "input", Some("a\"b"));
        assert!(name.starts_with("news_24_hd-input-a_b-"), "{name}");
        assert!(name.ends_with(".ts"));
        assert!(!name.contains('"') && !name.contains('/'));
    }
}
