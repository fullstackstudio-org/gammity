//! The subscriber's side of catch-up over the link (AD-72 point 7 "DVR", task 15L.8): a stream
//! whose `dvr.sync.mode` is `proxy` relays the catch-up requests its own archive cannot answer
//! to `GET /link/v1/streams/{id}/dvr/<file>` of an upstream.
//!
//! This module only talks to the upstreams; the play routes ([`crate::play::dvr`]) parse the
//! viewer's request, authorise it with the local policy, open or continue the local session,
//! and only then ask here. What reaches the upstream is fixed by construction:
//!
//! - the **file name**, re-rendered from the values the strict local parser accepted (never
//!   the text of the viewer's path, never its query string);
//! - of the viewer's headers only `Range` (a single plain byte range) and `If-None-Match`
//!   (short printable text), checked here ([`DvrAsk::from_viewer`]);
//! - the hop counter `X-Gammity-Link-Hops` ([`HOPS_HEADER`]): a relay of a relay counts up,
//!   and more than [`MAX_HOPS`] are refused on both sides, so a misconfigured chain cannot
//!   loop.
//!
//! Of the answer only the status and the headers of [`DVR_PASSED_HEADERS`] travel on; the
//! viewer never sees the upstream's address, the link key or a link path. Bodies are pulled
//! from the upstream only as fast as the viewer takes them, in pieces of at most [`CHUNK`]
//! bytes ([`Pieces`]): a viewer that stops reading holds one piece, and the upstream
//! connection backs up instead of this server buffering. Playlists and thumbnail tracks are rewritten
//! line by line on the way through ([`Rewriter`]) so that the viewer's own query string (its
//! token) travels along to the segment requests, exactly as on a local archive.
//!
//! **Which upstream.** `sync.from: "input"` takes the upstreams of the stream's `gammity`
//! inputs: the one each input pulls from now first, then the others in the configured order;
//! a list names upstreams directly. Only upstreams whose descriptor of the stream has a `dvr`
//! block (catch-up shared with this server) are asked, the ones whose ranges cover the
//! request first; when one cannot be reached the next one is tried.

use std::collections::HashSet;
use std::io;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use gammity_config::ConfigStore;
use gammity_config::model::{Config, DvrSyncFrom, Input};

use super::client::{DvrAnswer, DvrAsk, TsFeed};
use super::state::{LinkState, classify};
use crate::peer::client::FetchError;

pub use super::client::{DVR_PASSED_HEADERS, HOPS_HEADER};

/// Most link hops a catch-up request may take (`X-Gammity-Link-Hops`, AD-72 point 7).
pub const MAX_HOPS: u32 = 4;
/// Largest piece of a relayed body handed to a viewer at once.
pub const CHUNK: usize = 64 * 1024;
/// Longest line of a rewritten playlist or thumbnail track.
const MAX_LINE: usize = 8 * 1024;
/// Longest `If-None-Match` passed on.
const MAX_TAG: usize = 256;

/// What the upstreams of a stream have recorded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteArchive {
    /// Recorded ranges in Unix milliseconds, merged over the upstreams, oldest first.
    pub ranges: Vec<(i64, i64)>,
    /// The archive state the first upstream reports (`recording`, ...).
    pub state: Option<String>,
    /// The upstream catch-up would come from now.
    pub provider: Option<String>,
}

/// Why a catch-up request could not be relayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayError {
    /// No upstream of the stream offers catch-up to this server (yet).
    NoProvider(String),
    /// Every upstream that offers it failed; the text is for people and the log.
    Unavailable(String),
    /// The upstreams that offer it are busy (`429`, `503`): try again shortly.
    Busy(String),
    /// The request already took [`MAX_HOPS`] link hops.
    TooManyHops,
}

impl RelayError {
    /// The answer for the viewer: `502 upstream_unavailable` (the reason only goes to the
    /// log: it may name an upstream), `503` with `Retry-After` for a busy upstream, or `508`
    /// for a chain that is too long.
    #[must_use]
    pub fn response(&self) -> Response {
        let (status, text) = match self {
            Self::Busy(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_busy: the archive of this stream is busy, try again shortly\n",
            ),
            Self::TooManyHops => (
                StatusCode::LOOP_DETECTED,
                "too_many_hops: the catch-up request passed too many servers\n",
            ),
            Self::NoProvider(_) | Self::Unavailable(_) => (
                StatusCode::BAD_GATEWAY,
                "upstream_unavailable: the archive of this stream cannot be reached\n",
            ),
        };
        let mut r = (status, text).into_response();
        r.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if matches!(self, Self::Busy(_)) {
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        }
        r
    }
}

/// A relayed answer: the upstream's status and passable headers, and its body.
pub struct Relayed {
    /// The status the upstream signed (`2xx`, `302`, `304`, `404` or `416`).
    pub status: StatusCode,
    /// The headers of [`DVR_PASSED_HEADERS`] the upstream sent.
    pub headers: Vec<(&'static str, String)>,
    /// The body.
    pub body: Box<dyn TsFeed>,
    /// The upstream that answered.
    pub provider: String,
}

impl std::fmt::Debug for Relayed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Relayed")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

impl Relayed {
    /// The value of the passed header `name` (lower case).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }
}

impl DvrAsk {
    /// The ask for a viewer's request with `headers`, `hops` link hops so far: only a single
    /// plain byte range and a short printable entity tag are taken over.
    #[must_use]
    pub fn from_viewer(headers: &HeaderMap, hops: u32) -> Self {
        let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
        Self {
            range: text(header::RANGE)
                .filter(|v| plain_range(v))
                .map(str::to_owned),
            if_none_match: text(header::IF_NONE_MATCH)
                .filter(|v| {
                    !v.is_empty()
                        && v.len() <= MAX_TAG
                        && v.bytes().all(|b| (0x20..0x7f).contains(&b))
                })
                .map(str::to_owned),
            hops,
        }
    }
}

/// `bytes=<a>-<b>`, `bytes=<a>-` or `bytes=-<n>` with at most 19 digits each: one range, no
/// list, nothing else.
fn plain_range(v: &str) -> bool {
    let Some(spec) = v.strip_prefix("bytes=") else {
        return false;
    };
    let Some((a, b)) = spec.split_once('-') else {
        return false;
    };
    let num = |s: &str| s.len() <= 19 && s.bytes().all(|c| c.is_ascii_digit());
    (!a.is_empty() || !b.is_empty()) && num(a) && num(b)
}

/// Whether two ranges overlap.
fn overlaps(a: (i64, i64), b: (i64, i64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Merges ranges (any order) into sorted, disjoint ones; touching ranges are joined.
#[must_use]
pub fn merge(mut ranges: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    ranges.retain(|r| r.1 > r.0);
    ranges.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match out.last_mut() {
            Some(last) if r.0 <= last.1 => last.1 = last.1.max(r.1),
            _ => out.push(r),
        }
    }
    out
}

/// An upstream that offers catch-up of a stream.
#[derive(Debug)]
struct Offer {
    upstream: String,
    /// The id of the stream there.
    at: String,
    /// Its recorded ranges, Unix milliseconds.
    ranges: Vec<(i64, i64)>,
    /// Its archive state.
    state: String,
}

/// The catch-up relay of a server: see the module documentation.
#[derive(Debug, Clone)]
pub struct DvrProxy {
    state: LinkState,
    store: ConfigStore,
}

impl DvrProxy {
    /// A relay over the upstreams of `state`; `store` gives the effective config.
    #[must_use]
    pub fn new(state: LinkState, store: ConfigStore) -> Self {
        Self { state, store }
    }

    /// The upstreams that may provide catch-up of `stream` and its id there, best first.
    pub(crate) fn candidates(&self, config: &Config, stream: &str) -> Vec<(String, String)> {
        let Some(s) = config.stream(stream) else {
            return Vec::new();
        };
        let Some(sync) = s.dvr.as_ref().and_then(|d| d.sync.as_ref()) else {
            return Vec::new();
        };
        let inputs: Vec<_> = s
            .inputs
            .iter()
            .filter_map(|i| match i {
                Input::Gammity(g) if g.enabled => Some(g),
                _ => None,
            })
            .collect();
        let mut out: Vec<(String, String)> = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |upstream: String, at: &str| {
            if seen.insert(upstream.clone()) {
                out.push((upstream, at.to_owned()));
            }
        };
        match &sync.from {
            DvrSyncFrom::Keyword(_) => {
                // The provider each input pulls from now, then every provider in order.
                for g in &inputs {
                    if let Some(active) = self.state.active_provider(stream, &g.id) {
                        push(active, g.upstream_stream(stream));
                    }
                }
                for g in &inputs {
                    for p in g.providers_in(stream, config) {
                        push(p, g.upstream_stream(stream));
                    }
                }
            }
            DvrSyncFrom::Upstreams(ids) => {
                // Groups of the cluster stand for their member nodes (without this node,
                // task 15.10); a node holds the stream under its own id.
                let ids = crate::cluster::derive::ClusterContext::of(config)
                    .map_or_else(|| ids.clone(), |c| c.expand(ids));
                for id in &ids {
                    // The id at that upstream: what an input pulling from it names.
                    let at = inputs
                        .iter()
                        .find(|g| g.providers_in(stream, config).contains(id))
                        .map_or(stream, |g| g.upstream_stream(stream));
                    push(id.clone(), at);
                }
            }
        }
        out
    }

    /// The candidates whose descriptor has a `dvr` block.
    fn offering(&self, stream: &str) -> Vec<Offer> {
        let config = self.store.effective();
        self.candidates(&config, stream)
            .into_iter()
            .filter_map(|(upstream, at)| {
                let d = self.state.upstream(&upstream)?.descriptor(&at)?;
                let block = d.dvr.as_ref()?;
                let ranges = block
                    .ranges
                    .iter()
                    .map(|(a, b)| {
                        (
                            i64::try_from(*a).unwrap_or(i64::MAX).saturating_mul(1000),
                            i64::try_from(*b).unwrap_or(i64::MAX).saturating_mul(1000),
                        )
                    })
                    .collect();
                Some(Offer {
                    upstream,
                    at,
                    ranges,
                    state: block.state.clone(),
                })
            })
            .collect()
    }

    /// What the upstreams of `stream` have recorded, as their descriptors say.
    #[must_use]
    pub fn remote(&self, stream: &str) -> RemoteArchive {
        let offering = self.offering(stream);
        let Some(first) = offering.first() else {
            return RemoteArchive::default();
        };
        RemoteArchive {
            provider: Some(first.upstream.clone()),
            state: Some(first.state.clone()),
            ranges: merge(offering.iter().flat_map(|o| o.ranges.clone()).collect()),
        }
    }

    /// Relays `file` (a name the strict parser accepted, re-rendered) of `stream`; `window`
    /// is the time the request is about, in Unix milliseconds, when it names one.
    ///
    /// # Errors
    ///
    /// [`RelayError`] when the chain is too long or no upstream answered.
    pub async fn open(
        &self,
        stream: &str,
        file: &str,
        window: Option<(i64, i64)>,
        ask: &DvrAsk,
    ) -> Result<Relayed, RelayError> {
        if ask.hops > MAX_HOPS {
            return Err(RelayError::TooManyHops);
        }
        let mut offering = self.offering(stream);
        if offering.is_empty() {
            return Err(RelayError::NoProvider(
                "no upstream offers catch-up of this stream to this server".to_owned(),
            ));
        }
        // The ones that have the range first (a stable sort keeps the order otherwise).
        if let Some(w) = window {
            offering.sort_by_key(|o| !o.ranges.iter().any(|r| overlaps(*r, w)));
        }
        Self::try_in_order(&self.state, offering, file, ask, false).await
    }

    /// Relays `file` of `stream` from the cluster `nodes`, in the order given, the first that
    /// answers winning (task 15.11, the catch-up fallback of a cluster): the nodes are the
    /// implicit upstreams of the cluster and hold the stream under its own id. The caller
    /// chose them from the DVR range tables, so nothing is read from a descriptor and the
    /// stream needs no `dvr.sync` of its own. A node that answers `404` (its archive moved on
    /// since its table was read) is not the end: the next one is asked, and the `404` is
    /// returned only when every node answered it.
    ///
    /// # Errors
    ///
    /// [`RelayError`] when the chain is too long or no node answered.
    pub async fn open_via(
        &self,
        nodes: &[String],
        stream: &str,
        file: &str,
        ask: &DvrAsk,
    ) -> Result<Relayed, RelayError> {
        if ask.hops > MAX_HOPS {
            return Err(RelayError::TooManyHops);
        }
        if nodes.is_empty() {
            return Err(RelayError::NoProvider(
                "no node holds this range".to_owned(),
            ));
        }
        let offering = nodes
            .iter()
            .map(|n| Offer {
                upstream: n.clone(),
                at: stream.to_owned(),
                ranges: Vec::new(),
                state: String::new(),
            })
            .collect();
        Self::try_in_order(&self.state, offering, file, ask, true).await
    }

    /// The cluster this node belongs to, when it does.
    #[must_use]
    pub fn cluster(&self) -> Option<&crate::cluster::ClusterService> {
        self.state.cluster()
    }

    /// The ranges of `stream` the other nodes of the cluster hold, for a programme lookup
    /// (task 15.11): only the ranges the fallback of this node can serve
    /// (`nodes::policy::dvr_fallback`): none outside a cluster or with `off`, only nodes with a `play_url` for `redirect`, and nothing for
    /// an encrypted archive with `proxy`.
    #[must_use]
    pub fn cluster_ranges(&self, stream: &str) -> Vec<(i64, i64)> {
        use gammity_config::model::DvrFallback;
        let Some(cluster) = self.cluster() else {
            return Vec::new();
        };
        let config = self.store.effective();
        let Some(own) = config.cluster.as_ref().map(|c| c.id.as_str()) else {
            return Vec::new();
        };
        match gammity_config::nodes::policy::dvr_fallback(&config, own, stream) {
            DvrFallback::Off => Vec::new(),
            // Only nodes a viewer can be sent to.
            DvrFallback::Redirect => cluster.dvr_remote_ranges(stream, true),
            // The relay is clear: an encrypted archive is never answered from another node.
            DvrFallback::Proxy => {
                let encrypted = config
                    .stream(stream)
                    .and_then(|s| s.dvr.as_ref())
                    .is_some_and(|d| d.encryption.is_some());
                if encrypted {
                    Vec::new()
                } else {
                    cluster.dvr_remote_ranges(stream, false)
                }
            }
        }
    }

    /// Asks `offering` one after the other until one answers; the last failure when none does.
    /// With `skip_404` a `404` goes on to the next one, and is the answer only when every one
    /// asked answered it.
    async fn try_in_order(
        state: &LinkState,
        offering: Vec<Offer>,
        file: &str,
        ask: &DvrAsk,
        skip_404: bool,
    ) -> Result<Relayed, RelayError> {
        let mut last = RelayError::Unavailable(String::new());
        let mut not_found: Option<Relayed> = None;
        let mut other_failure = false;
        for Offer { upstream, at, .. } in offering {
            let Some(api) = state.upstream(&upstream).and_then(|u| u.api()) else {
                last = RelayError::Unavailable(format!(
                    "the upstream \"{upstream}\" is not connected"
                ));
                other_failure = true;
                continue;
            };
            let why = |e: &FetchError| format!("the upstream \"{upstream}\": {}", describe(e));
            match api.open_dvr(&at, file, ask).await {
                Ok(answer) => match accept(answer, &upstream) {
                    Err(e @ RelayError::Busy(_)) => {
                        last = e;
                        other_failure = true;
                    }
                    Ok(r) if skip_404 && r.status == StatusCode::NOT_FOUND => not_found = Some(r),
                    other => return other,
                },
                Err(e @ FetchError::Busy) => {
                    last = RelayError::Busy(why(&e));
                    other_failure = true;
                }
                Err(e) => {
                    last = RelayError::Unavailable(why(&e));
                    other_failure = true;
                }
            }
        }
        match not_found {
            Some(r) if !other_failure => Ok(r),
            _ => Err(last),
        }
    }
}

/// The relayed answer of `upstream`, or the error for a status that does not travel on.
fn accept(answer: DvrAnswer, upstream: &str) -> Result<Relayed, RelayError> {
    if matches!(answer.status, 429 | 503) {
        return Err(RelayError::Busy(format!(
            "the upstream \"{upstream}\" answered HTTP {}",
            answer.status
        )));
    }
    let status = StatusCode::from_u16(answer.status)
        .ok()
        .filter(|s| {
            s.is_success()
                || matches!(
                    *s,
                    StatusCode::FOUND
                        | StatusCode::NOT_MODIFIED
                        | StatusCode::NOT_FOUND
                        | StatusCode::RANGE_NOT_SATISFIABLE
                )
        })
        .ok_or_else(|| {
            RelayError::Unavailable(format!(
                "the upstream \"{upstream}\" answered HTTP {}",
                answer.status
            ))
        })?;
    Ok(Relayed {
        status,
        headers: answer
            .headers
            .into_iter()
            .filter(|(n, _)| DVR_PASSED_HEADERS.contains(n))
            .collect(),
        body: answer.body,
        provider: upstream.to_owned(),
    })
}

/// A message for the log; never holds a key.
fn describe(e: &FetchError) -> String {
    match e.signed_status() {
        Some(code) => format!("answered HTTP {code}"),
        None => classify(e).1,
    }
}

// ---- bodies ----------------------------------------------------------------------------

/// What a relayed text body is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    /// An HLS playlist (TS or fMP4, multivariant or media).
    Playlist,
    /// A WebVTT thumbnail track.
    Vtt,
    /// A DASH manifest of the archive (AD-68).
    Mpd,
}

/// Checks and rewrites a relayed playlist, manifest or thumbnail track line by line. A
/// gammity archive writes only file names of its own catch-up routes as URIs, so that is all
/// that may pass:
///
/// - a line that is exactly a catch-up file name (or, in an HLS-fMP4 media playlist, a file
///   of its track directory) gets the viewer's query string appended (so its token travels
///   along to the segments, as on a local archive);
/// - `#EXT-X-MAP` and `#EXT-X-MEDIA` whose `URI` is such a name get it appended inside the
///   quotes; any other playlist tag with a `URI=` (`EXT-X-KEY`, ...) is refused;
/// - a playlist tag without a `URI=` attribute and, in a track, `WEBVTT`, a cue timing line
///   and an empty line pass unchanged;
/// - a manifest passes line by line through an allowlist of the elements and attributes a
///   gammity archive manifest has (case-insensitive): `media`, `sourceURL` and
///   `initialization` must be catch-up names and get the query appended (XML-escaped);
///   `xmlns`, `schemeIdUri` and `profiles` must be URNs; every other attribute value and
///   element text may neither start with `//` nor with a URI scheme;
/// - anything else (another URI, an address of another host) ends the body with an error:
///   nothing of a foreign address reaches the viewer, and a player sees an incomplete file
///   instead of a wrong one.
///
/// Works on a stream of chunks, holding at most one line.
#[derive(Debug)]
pub struct Rewriter {
    kind: TextKind,
    suffix: String,
    carry: Vec<u8>,
}

/// The elements of a gammity archive manifest (case-insensitive).
const MPD_ELEMENTS: [&str; 13] = [
    "mpd",
    "period",
    "adaptationset",
    "role",
    "label",
    "representation",
    "audiochannelconfiguration",
    "segmentlist",
    "initialization",
    "segmenttimeline",
    "s",
    "segmenturl",
    "utctiming",
];

/// The attributes of a gammity archive manifest (lower case; `xmlns:*` besides).
const MPD_ATTRIBUTES: [&str; 37] = [
    "version",
    "encoding",
    "xmlns",
    "profiles",
    "type",
    "availabilitystarttime",
    "publishtime",
    "minimumupdateperiod",
    "minbuffertime",
    "timeshiftbufferdepth",
    "suggestedpresentationdelay",
    "mediapresentationduration",
    "id",
    "start",
    "duration",
    "contenttype",
    "mimetype",
    "segmentalignment",
    "lang",
    "schemeiduri",
    "value",
    "codecs",
    "bandwidth",
    "width",
    "height",
    "sar",
    "framerate",
    "audiosamplingrate",
    "timescale",
    "presentationtimeoffset",
    "startnumber",
    "t",
    "d",
    "r",
    "media",
    "sourceurl",
    "initialization",
];

fn mpd_element_ok(name: &str) -> bool {
    MPD_ELEMENTS.iter().any(|e| e.eq_ignore_ascii_case(name))
}

/// A value that names no address: it neither starts with `//` nor with a URI scheme
/// (`letters:`), and holds no `://`.
fn mpd_value_ok(value: &str) -> bool {
    let v = value.trim();
    if v.starts_with("//") || v.contains("://") || v.contains('\\') {
        return false;
    }
    let scheme_len = v
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
        .count();
    let has_scheme = scheme_len > 0
        && v.as_bytes()[0].is_ascii_alphabetic()
        && v.as_bytes().get(scheme_len) == Some(&b':');
    !has_scheme
}

/// A URN of the kinds a manifest names (`urn:mpeg:...`): no slash, no other scheme.
fn urn_ok(value: &str) -> bool {
    let v = value.trim();
    v.len() > 4 && v[..4].eq_ignore_ascii_case("urn:") && !v.contains('/') && !v.contains('\\')
}

/// Whether `name` is a catch-up file name: one of the stream directory, or a file of a track
/// directory as an HLS-fMP4 media playlist names it (relative to its own directory).
fn catchup_name(name: &str) -> bool {
    crate::play::dvr::parse_file(name).is_some()
        || crate::play::dvr::parse_track_file(name).is_some()
}

/// Whether `line` is a cue timing line of a WebVTT track (`00:00:00.000 --> 00:00:10.000`).
fn cue_timing(line: &str) -> bool {
    line.contains("-->")
        && line
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.' | b' ' | b'-' | b'>'))
}

impl Rewriter {
    /// A rewriter of a text of `kind` that appends `suffix` (`?...`, or empty) to its file
    /// names.
    #[must_use]
    pub fn new(kind: TextKind, suffix: String) -> Self {
        Self {
            kind,
            suffix,
            carry: Vec::new(),
        }
    }

    fn line(&self, line: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
        let (text, cr) = match line.strip_suffix(b"\r") {
            Some(t) => (t, true),
            None => (line, false),
        };
        let refuse = || {
            io::Error::other("the upstream's text holds something that is not a catch-up file name")
        };
        let text_str = std::str::from_utf8(text).map_err(|_| refuse())?;
        if self.kind == TextKind::Mpd {
            out.extend_from_slice(self.mpd_line(text_str).ok_or_else(refuse)?.as_bytes());
        } else if let Some(tagged) = self.uri_tag(text_str) {
            out.extend_from_slice(tagged.ok_or_else(refuse)?.as_bytes());
        } else {
            let file = catchup_name(text_str);
            let plain = match self.kind {
                TextKind::Playlist => {
                    text_str.is_empty() || (text_str.starts_with('#') && !text_str.contains("URI="))
                }
                TextKind::Vtt => {
                    text_str.is_empty() || text_str == "WEBVTT" || cue_timing(text_str)
                }
                TextKind::Mpd => false,
            };
            if !file && !plain {
                return Err(refuse());
            }
            out.extend_from_slice(text);
            if file {
                out.extend_from_slice(self.suffix.as_bytes());
            }
        }
        if cr {
            out.push(b'\r');
        }
        Ok(())
    }

    /// A playlist tag that names a file in `URI="..."` (`EXT-X-MAP`, `EXT-X-MEDIA`): the line
    /// with the suffix in the quotes, or `Some(None)` when the URI may not pass. `None` for
    /// any other line.
    fn uri_tag(&self, line: &str) -> Option<Option<String>> {
        if self.kind != TextKind::Playlist
            || !(line.starts_with("#EXT-X-MAP:") || line.starts_with("#EXT-X-MEDIA:"))
        {
            return None;
        }
        let at = line.find("URI=\"")? + 5;
        let end = at + line[at..].find('"')?;
        let ok = catchup_name(&line[at..end]) && !line[end + 1..].contains("URI=");
        Some(ok.then(|| format!("{}{}{}", &line[..end], self.suffix, &line[end..])))
    }

    /// A manifest line, checked and rewritten (see the type); `None` when it may not pass.
    fn mpd_line(&self, line: &str) -> Option<String> {
        let t = line.trim();
        if t.is_empty() {
            return Some(line.to_owned());
        }
        let indent = &line[..line.len() - line.trim_start().len()];
        let body = t.strip_prefix('<')?;
        if let Some(name) = body.strip_prefix('/') {
            let name = name.strip_suffix('>')?;
            return mpd_element_ok(name).then(|| line.to_owned());
        }
        let decl = body.starts_with("?xml ");
        let name_end = body
            .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .unwrap_or(body.len());
        let name = &body[..name_end];
        if !decl && !mpd_element_ok(name) {
            return None;
        }
        let mut rest = &body[name_end..];
        let mut out = format!("{indent}<{name}");
        loop {
            let trimmed = rest.trim_start();
            out.push_str(&rest[..rest.len() - trimmed.len()]);
            rest = trimmed;
            if rest.is_empty() {
                return None;
            }
            if rest == "/>" || rest == "?>" || rest == ">" {
                out.push_str(rest);
                return Some(out);
            }
            if let Some(after) = rest.strip_prefix('>') {
                // Element text (a `Label`): `>text</Name>` on the same line.
                let (text, close) = after.split_once("</")?;
                let close = close.strip_suffix('>')?;
                if !name.eq_ignore_ascii_case("Label")
                    || close != name
                    || text.contains('<')
                    || !mpd_value_ok(text)
                {
                    return None;
                }
                out.push_str(rest);
                return Some(out);
            }
            let eq = rest.find("=\"")?;
            let attr = &rest[..eq];
            let value_at = eq + 2;
            let end = value_at + rest[value_at..].find('"')?;
            let value = &rest[value_at..end];
            let lower = attr.to_ascii_lowercase();
            if !MPD_ATTRIBUTES.contains(&lower.as_str()) && !lower.starts_with("xmlns:") {
                return None;
            }
            out.push_str(attr);
            out.push_str("=\"");
            match lower.as_str() {
                "media" | "sourceurl" | "initialization" => {
                    if !catchup_name(value) {
                        return None;
                    }
                    out.push_str(value);
                    out.push_str(
                        &self
                            .suffix
                            .replace('&', "&amp;")
                            .replace('"', "&quot;")
                            .replace('<', "&lt;"),
                    );
                }
                "xmlns" | "schemeiduri" | "profiles" => {
                    if !value.split(',').all(urn_ok) {
                        return None;
                    }
                    out.push_str(value);
                }
                _ if lower.starts_with("xmlns:") => {
                    if !urn_ok(value) {
                        return None;
                    }
                    out.push_str(value);
                }
                _ => {
                    if !mpd_value_ok(value) {
                        return None;
                    }
                    out.push_str(value);
                }
            }
            out.push('"');
            rest = &rest[end + 1..];
        }
    }

    /// The rewritten complete lines of `chunk` (the rest waits for the next chunk).
    ///
    /// # Errors
    ///
    /// A line longer than 8 KiB, or a line that may not pass (see the type).
    pub fn feed(&mut self, chunk: &[u8]) -> io::Result<Bytes> {
        let mut out = Vec::with_capacity(chunk.len() + 64);
        let mut rest = chunk;
        while let Some(i) = rest.iter().position(|b| *b == b'\n') {
            let (line, tail) = rest.split_at(i);
            if self.carry.is_empty() {
                self.line(line, &mut out)?;
            } else {
                let mut joined = std::mem::take(&mut self.carry);
                joined.extend_from_slice(line);
                self.line(&joined, &mut out)?;
            }
            out.push(b'\n');
            rest = &tail[1..];
        }
        if self.carry.len() + rest.len() > MAX_LINE {
            return Err(io::Error::other("a line of the playlist is too long"));
        }
        self.carry.extend_from_slice(rest);
        Ok(Bytes::from(out))
    }

    /// The last line, when the body did not end with a line break.
    ///
    /// # Errors
    ///
    /// The line may not pass.
    pub fn finish(&mut self) -> io::Result<Bytes> {
        if self.carry.is_empty() {
            return Ok(Bytes::new());
        }
        let carry = std::mem::take(&mut self.carry);
        let mut out = Vec::with_capacity(carry.len() + self.suffix.len());
        self.line(&carry, &mut out)?;
        Ok(Bytes::from(out))
    }
}

/// The body of a relayed answer, read for a viewer: pulled from the upstream only when asked
/// ([`Pieces::next_piece`]), in pieces of at most [`CHUNK`] bytes, rewritten by a
/// [`Rewriter`] when given. Holds at most what one read of the upstream returned.
pub struct Pieces {
    feed: Box<dyn TsFeed>,
    pending: Bytes,
    rewrite: Option<Rewriter>,
    done: bool,
}

impl std::fmt::Debug for Pieces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pieces")
            .field("pending", &self.pending.len())
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

impl Pieces {
    /// The pieces of `feed`.
    #[must_use]
    pub fn new(feed: Box<dyn TsFeed>, rewrite: Option<Rewriter>) -> Self {
        Self {
            feed,
            pending: Bytes::new(),
            rewrite,
            done: false,
        }
    }

    /// The next piece; `Ok(None)` at the end.
    ///
    /// # Errors
    ///
    /// The upstream failed (the body is incomplete), or a rewritten line is too long.
    pub async fn next_piece(&mut self) -> io::Result<Option<Bytes>> {
        loop {
            if !self.pending.is_empty() {
                let n = self.pending.len().min(CHUNK);
                return Ok(Some(self.pending.split_to(n)));
            }
            if self.done {
                return Ok(None);
            }
            match self.feed.next_chunk().await {
                Ok(Some(chunk)) => {
                    self.pending = match self.rewrite.as_mut() {
                        Some(r) => r.feed(&chunk).inspect_err(|_| self.done = true)?,
                        None => chunk,
                    };
                }
                Ok(None) => {
                    self.done = true;
                    if let Some(r) = self.rewrite.as_mut() {
                        self.pending = r.finish()?;
                    }
                }
                Err(e) => {
                    self.done = true;
                    return Err(io::Error::other(describe(&e)));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "dvr_proxy_tests.rs"]
mod tests;
