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
    /// The request already took [`MAX_HOPS`] link hops.
    TooManyHops,
}

impl RelayError {
    /// The answer for the viewer: `502 upstream_unavailable` (the reason only goes to the
    /// log: it may name an upstream), or `508` for a chain that is too long.
    #[must_use]
    pub fn response(&self) -> Response {
        let (status, text) = match self {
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
    fn candidates(&self, config: &Config, stream: &str) -> Vec<(String, String)> {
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
                    for p in g.providers(stream) {
                        push(p, g.upstream_stream(stream));
                    }
                }
            }
            DvrSyncFrom::Upstreams(ids) => {
                for id in ids {
                    // The id at that upstream: what an input pulling from it names.
                    let at = inputs
                        .iter()
                        .find(|g| g.providers(stream).contains(id))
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
        let mut why = String::new();
        for Offer { upstream, at, .. } in offering {
            let Some(api) = self.state.upstream(&upstream).and_then(|u| u.api()) else {
                why = format!("the upstream \"{upstream}\" is not connected");
                continue;
            };
            match api.open_dvr(&at, file, ask).await {
                Ok(answer) => return accept(answer, upstream),
                Err(e) => {
                    why = format!("the upstream \"{upstream}\": {}", describe(&e));
                }
            }
        }
        Err(RelayError::Unavailable(why))
    }
}

/// The relayed answer of `upstream`, or the error for a status that does not travel on.
fn accept(answer: DvrAnswer, upstream: String) -> Result<Relayed, RelayError> {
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
        provider: upstream,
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

/// Rewrites the URI lines of a relayed playlist or thumbnail track: a line that is exactly a
/// catch-up file name gets the viewer's query string appended (so its token travels along),
/// every other line is left alone. Works on a stream of chunks, holding at most one line.
#[derive(Debug)]
pub struct Rewriter {
    suffix: String,
    carry: Vec<u8>,
}

impl Rewriter {
    /// A rewriter that appends `suffix` (`?...`, not empty).
    #[must_use]
    pub fn new(suffix: String) -> Self {
        Self {
            suffix,
            carry: Vec::new(),
        }
    }

    fn line(&self, line: &[u8], out: &mut Vec<u8>) {
        let (text, cr) = match line.strip_suffix(b"\r") {
            Some(t) => (t, true),
            None => (line, false),
        };
        out.extend_from_slice(text);
        if std::str::from_utf8(text)
            .ok()
            .and_then(crate::play::dvr::parse_file)
            .is_some()
        {
            out.extend_from_slice(self.suffix.as_bytes());
        }
        if cr {
            out.push(b'\r');
        }
    }

    /// The rewritten complete lines of `chunk` (the rest waits for the next chunk).
    ///
    /// # Errors
    ///
    /// A line longer than 8 KiB: not a playlist.
    pub fn feed(&mut self, chunk: &[u8]) -> io::Result<Bytes> {
        let mut out = Vec::with_capacity(chunk.len() + 64);
        let mut rest = chunk;
        while let Some(i) = rest.iter().position(|b| *b == b'\n') {
            let (line, tail) = rest.split_at(i);
            if self.carry.is_empty() {
                self.line(line, &mut out);
            } else {
                let mut joined = std::mem::take(&mut self.carry);
                joined.extend_from_slice(line);
                self.line(&joined, &mut out);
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
    pub fn finish(&mut self) -> Bytes {
        if self.carry.is_empty() {
            return Bytes::new();
        }
        let carry = std::mem::take(&mut self.carry);
        let mut out = Vec::with_capacity(carry.len() + self.suffix.len());
        self.line(&carry, &mut out);
        Bytes::from(out)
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
                        self.pending = r.finish();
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
