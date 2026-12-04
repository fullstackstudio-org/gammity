//! Thumbnails from the archive (task 16.9): `/dvr/{stream}/<file>` and the Flussonic alias
//! `/{stream}/<file>` answer, next to the playlists of [`super`]:
//!
//! | File | Answer |
//! | --- | --- |
//! | `{unix}-preview.jpg` | JPEG of the nearest keyframe at or before `unix` |
//! | `{unix}-preview.mp4` | the same keyframe as a one-frame MP4 (no `ffmpeg`); a time that is not the keyframe's own second is redirected (302) to the keyframe's |
//! | `YYYY/MM/DD/HH/MM/SS-preview.jpg`, `...-preview.mp4` | Flussonic's dated form of the two above (UTC); the redirect of the MP4 keeps the dated form |
//! | `preview.mp4` | redirect (302) to the `{unix}-preview.mp4` of the newest keyframe |
//! | `thumbnails-{from}-{duration}.vtt` | WebVTT thumbnail track of the range: one cue per step, each pointing at a `{unix}-preview.jpg` |
//!
//! The keyframe is found in the archive index ([`pick_keyframe`]: the segment at the time, or
//! the closest one before it that starts with a keyframe, never across a gap). Its first
//! 4 MiB are read, cut down to the first keyframe fragment ([`gammity_segment::first_fragment`])
//! and then either decoded with the preview decoder of the process (JPEG, the same decoder and
//! the same concurrency limit as the live previews) or wrapped without decoding
//! ([`gammity_segment::keyframe_mp4`]).
//!
//! Limits: a client runs at most `MAX_PER_CLIENT` archive requests at a time (shared with the
//! playlists), at most [`MAX_PENDING`] pictures are being made at once in the whole process
//! (more get a 503 with `Retry-After`), concurrent requests for the same picture share one
//! generation (single flight), and finished pictures are kept in a bounded cache
//! ([`CACHE_ENTRIES`] pictures, [`CACHE_BYTES`] bytes). Thumbnails open no client session.
//!
//! Paths are parsed by the same strict digit-only rules as the playlists; nothing of the
//! request is ever turned into a file name.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_dvr::SegmentMeta;
use gammity_output::{PreviewError, PreviewParams, PreviewRuntime, SegmentClient};
use gammity_segment::{ThumbError as WrapError, first_fragment, keyframe_mp4};
use tokio::sync::{Semaphore, watch};

use super::{DvrPlay, MAX_UNIX_S, MIN_UNIX_S, Request, digits, now_ms, plain, seconds, unix_s};

/// Longest keyframe fragment handed to the decoder or the MP4 writer (and the most read from
/// a segment).
const MAX_FRAGMENT: usize = 4 * 1024 * 1024;
/// Width of the JPEG thumbnails, and their quality (ffmpeg `-q:v`).
const THUMB: PreviewParams = PreviewParams {
    width: 320,
    quality: 5,
};
/// Pictures being made at once in the whole process, queued for the decoder included.
pub(super) const MAX_PENDING: usize = 16;
/// Pictures kept, and their total size.
pub(super) const CACHE_ENTRIES: usize = 256;
pub(super) const CACHE_BYTES: usize = 24 * 1024 * 1024;
/// Longest a picture may take (reading, decoding and waiting for a decoder slot).
const MAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// How far before the asked time a keyframe is looked for, at least (milliseconds), and how
/// many segments are looked through.
const MIN_LOOKBACK_MS: i64 = 60_000;
const MAX_WALK: usize = 8;
/// Cues of one thumbnail track at most, and the shortest step between two.
const MAX_CUES: i64 = 200;
const MIN_STEP_S: i64 = 5;

/// A thumbnail file of the archive routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbFile {
    /// `{unix}-preview.jpg`.
    Jpg {
        /// The time, Unix seconds.
        at_s: i64,
    },
    /// `{unix}-preview.mp4` (`at_s`), `preview.mp4` (`None`: the newest keyframe).
    Mp4 {
        /// The time, Unix seconds.
        at_s: Option<i64>,
    },
    /// `thumbnails-{from}-{duration}.vtt`.
    Vtt {
        /// Start, Unix seconds.
        from_s: i64,
        /// Length, seconds.
        duration_s: i64,
    },
}

/// The time of a picture name: Unix seconds (`1796040012`) or Flussonic's dated form
/// (`2026/12/04/10/20/12`, UTC).
fn at(name: &str) -> Option<i64> {
    unix_s(name).or_else(|| dated_s(name))
}

/// Parses `YYYY/MM/DD/HH/MM/SS` (UTC) as Unix seconds. Strict like the other names: a
/// four-digit year and two digits for each of the others, digits only, and the date must
/// exist (no month 13, no 30 February, no second 60); the result lies in the same range as a
/// plain Unix time.
fn dated_s(name: &str) -> Option<i64> {
    let mut parts = name.split('/');
    let mut field = |len: usize| -> Option<i64> {
        let part = parts.next()?;
        if part.len() != len {
            return None;
        }
        i64::try_from(digits(part, len)?).ok()
    };
    let (year, month, day) = (field(4)?, field(2)?, field(2)?);
    let (hour, minute, second) = (field(2)?, field(2)?, field(2)?);
    if parts.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let s = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    u64::try_from(s)
        .ok()
        .filter(|v| (MIN_UNIX_S..MAX_UNIX_S).contains(v))?;
    Some(s)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The dated name (`2026/12/04/10/20/12`) of Unix second `s`: the inverse of [`dated_s`].
pub(crate) fn dated_name(s: i64) -> String {
    let days = s.div_euclid(86_400);
    let rem = s.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}/{month:02}/{day:02}/{:02}/{:02}/{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// For a request path that ends in a dated picture name (`.../YYYY/MM/DD/HH/MM/SS-<ext>`),
/// the part of the path before that name (the stream directory). `None` for the plain form.
fn dated_dir<'a>(path: &'a str, suffix: &str) -> Option<&'a str> {
    let dir = path.rsplitn(7, '/').nth(6)?;
    let tail = path[dir.len() + 1..].strip_suffix(suffix)?;
    dated_s(tail).map(|_| dir)
}

/// Parses a file name below the stream directory as a thumbnail file.
pub(super) fn parse(file: &str) -> Option<ThumbFile> {
    if file == "preview.mp4" {
        return Some(ThumbFile::Mp4 { at_s: None });
    }
    if let Some(name) = file.strip_suffix("-preview.jpg") {
        return Some(ThumbFile::Jpg { at_s: at(name)? });
    }
    if let Some(name) = file.strip_suffix("-preview.mp4") {
        return Some(ThumbFile::Mp4 {
            at_s: Some(at(name)?),
        });
    }
    let rest = file.strip_prefix("thumbnails-")?.strip_suffix(".vtt")?;
    let (from, duration) = rest.split_once('-')?;
    Some(ThumbFile::Vtt {
        from_s: unix_s(from)?,
        duration_s: seconds(duration, 1)?,
    })
}

// ---- keyframe lookup ----------------------------------------------------------------------

/// The segment whose first keyframe is the nearest one at or before `t_ms`.
///
/// `metas` are the segments of the archive around `t_ms`, oldest first. The segment at `t_ms`
/// must exist (a time after the newest one, within `slack_ms` of its end, counts as being in it:
/// the segment being recorded is not in the index yet). From there the search goes back to the
/// first segment that starts with a keyframe, at most [`MAX_WALK`] segments, and never over a
/// gap or discontinuity (a picture from before a gap would not be what was on air at `t_ms`).
#[must_use]
pub(super) fn pick_keyframe(
    metas: &[SegmentMeta],
    t_ms: i64,
    slack_ms: i64,
) -> Option<SegmentMeta> {
    let at = metas.iter().rposition(|m| m.start_ms <= t_ms)?;
    if t_ms >= metas[at].end_ms().saturating_add(slack_ms) {
        return None;
    }
    for m in metas[..=at].iter().rev().take(MAX_WALK) {
        if m.keyframe {
            return Some(*m);
        }
        if m.gap_before || m.discontinuity {
            return None;
        }
    }
    None
}

/// The first Unix second at or after the start of `meta`: the name a keyframe thumbnail is
/// redirected to (a time inside the segment that starts the keyframe).
fn canonical_s(meta: &SegmentMeta) -> i64 {
    (meta.start_ms + 999).div_euclid(1000)
}

// ---- generation, single flight and cache -----------------------------------------------

/// Why a picture could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ThumbError {
    /// [`MAX_PENDING`] pictures are being made already.
    Busy,
    /// No `ffmpeg`.
    Unavailable,
    /// It took longer than [`MAKE_TIMEOUT`].
    Timeout,
    /// The segment holds no keyframe that can be used.
    NoKeyframe,
    /// The segment is gone (retention).
    Gone,
    /// The decoder or the archive failed.
    Failed(String),
}

impl From<PreviewError> for ThumbError {
    fn from(e: PreviewError) -> Self {
        match e {
            PreviewError::Unavailable => Self::Unavailable,
            PreviewError::NoKeyframe => Self::NoKeyframe,
            PreviewError::Timeout => Self::Timeout,
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<WrapError> for ThumbError {
    fn from(e: WrapError) -> Self {
        match e {
            WrapError::NoProgram | WrapError::NoPicture | WrapError::NoParameterSets => {
                Self::NoKeyframe
            }
            WrapError::UnsupportedCodec(c) => Self::Failed(format!("{c} cannot be wrapped")),
        }
    }
}

impl From<io::Error> for ThumbError {
    fn from(e: io::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

type Outcome = Result<Bytes, ThumbError>;

/// What a cached picture is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Jpg,
    Mp4,
}

/// A picture: the archive, the start of the keyframe segment and the format.
type Key = (String, i64, Kind);

#[derive(Debug, Default)]
struct Lru {
    map: HashMap<Key, (Bytes, u64)>,
    bytes: usize,
    tick: u64,
}

impl Lru {
    fn get(&mut self, key: &Key) -> Option<Bytes> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(key).map(|(b, t)| {
            *t = tick;
            b.clone()
        })
    }

    fn put(&mut self, key: Key, value: Bytes) {
        if value.len() > CACHE_BYTES / 4 {
            return;
        }
        self.tick += 1;
        self.bytes += value.len();
        if let Some((old, _)) = self.map.insert(key, (value, self.tick)) {
            self.bytes -= old.len();
        }
        while self.map.len() > CACHE_ENTRIES || self.bytes > CACHE_BYTES {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((old, _)) = self.map.remove(&oldest) {
                self.bytes -= old.len();
            }
        }
    }
}

/// The pictures of all archives: cache, single flight and the process-wide bound.
#[derive(Debug)]
pub(super) struct Thumbs {
    cache: Mutex<Lru>,
    flights: Mutex<HashMap<Key, watch::Receiver<Option<Outcome>>>>,
    pending: Arc<Semaphore>,
}

impl Default for Thumbs {
    fn default() -> Self {
        Self::new(MAX_PENDING)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Thumbs {
    pub(super) fn new(max_pending: usize) -> Self {
        Self {
            cache: Mutex::default(),
            flights: Mutex::default(),
            pending: Arc::new(Semaphore::new(max_pending.max(1))),
        }
    }

    /// Pictures in the cache and their bytes (tests).
    #[cfg(test)]
    fn cached(&self) -> (usize, usize) {
        let c = lock(&self.cache);
        (c.map.len(), c.bytes)
    }

    /// The picture for `key`: from the cache, from the generation in progress, or made by
    /// `make` (which runs in its own task, so it finishes even when the client goes away).
    pub(super) async fn get_or_make<F, Fut>(self: &Arc<Self>, key: Key, make: F) -> Outcome
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Outcome> + Send + 'static,
    {
        if let Some(hit) = lock(&self.cache).get(&key) {
            return Ok(hit);
        }
        let mut rx = {
            let mut flights = lock(&self.flights);
            if let Some(rx) = flights.get(&key) {
                rx.clone()
            } else {
                let Ok(permit) = Arc::clone(&self.pending).try_acquire_owned() else {
                    return Err(ThumbError::Busy);
                };
                let (tx, rx) = watch::channel(None);
                flights.insert(key.clone(), rx.clone());
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    let result = tokio::time::timeout(MAKE_TIMEOUT, make())
                        .await
                        .unwrap_or(Err(ThumbError::Timeout));
                    if let Ok(bytes) = &result {
                        lock(&this.cache).put(key.clone(), bytes.clone());
                    }
                    lock(&this.flights).remove(&key);
                    drop(permit);
                    tx.send_replace(Some(result));
                });
                rx
            }
        };
        loop {
            if let Some(result) = rx.borrow().clone() {
                return result;
            }
            if rx.changed().await.is_err() {
                return Err(ThumbError::Failed("the picture was not made".into()));
            }
        }
    }
}

/// The first keyframe fragment of the segment `meta`.
async fn fragment_of(
    reader: &gammity_dvr::ArchiveReader,
    meta: SegmentMeta,
) -> Result<Vec<Bytes>, ThumbError> {
    let data = reader
        .read_prefix_async(meta, MAX_FRAGMENT)
        .await?
        .ok_or(ThumbError::Gone)?;
    tokio::task::spawn_blocking(move || first_fragment(&data, MAX_FRAGMENT))
        .await
        .map_err(|e| ThumbError::Failed(e.to_string()))?
        .ok_or(ThumbError::NoKeyframe)
}

async fn make_jpeg(
    reader: gammity_dvr::ArchiveReader,
    runtime: PreviewRuntime,
    meta: SegmentMeta,
) -> Outcome {
    let fragment = fragment_of(&reader, meta).await?;
    Ok(runtime.decode(&fragment, THUMB).await?)
}

async fn make_mp4(reader: gammity_dvr::ArchiveReader, meta: SegmentMeta) -> Outcome {
    let fragment = fragment_of(&reader, meta).await?;
    tokio::task::spawn_blocking(move || keyframe_mp4(&fragment))
        .await
        .map_err(|e| ThumbError::Failed(e.to_string()))?
        .map_err(ThumbError::from)
}

// ---- requests -------------------------------------------------------------------------------

fn failure(error: &ThumbError) -> Response {
    let (status, text, retry): (StatusCode, &'static str, Option<&'static str>) = match error {
        ThumbError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            "too many pictures are being made\n",
            Some("1"),
        ),
        ThumbError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_unavailable: pictures need ffmpeg, which was not found on this machine\n",
            None,
        ),
        ThumbError::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "preview_timeout: no picture could be made in time\n",
            Some("5"),
        ),
        ThumbError::NoKeyframe => (
            StatusCode::NOT_FOUND,
            "no usable keyframe at this time\n",
            None,
        ),
        ThumbError::Gone => (StatusCode::NOT_FOUND, "no such segment\n", None),
        ThumbError::Failed(why) => {
            tracing::debug!(error = %why, "making an archive thumbnail failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "preview_failed: the picture could not be made\n",
                Some("5"),
            )
        }
    };
    let mut r = plain(status, text);
    if let Some(s) = retry {
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static(s));
    }
    r
}

/// `W/"..."`-free entity tag of a picture: its keyframe segment and format identify it.
fn etag(stream: &str, start_ms: i64, kind: Kind) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (stream, start_ms, kind).hash(&mut h);
    format!("\"t{:016x}\"", h.finish())
}

fn not_modified(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .map(str::trim)
                .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == etag)
        })
}

fn picture(
    body: &Bytes,
    content_type: &'static str,
    etag: &str,
    head: bool,
    unchanged: bool,
) -> Response {
    let mut r = Response::new(if head || unchanged {
        Body::empty()
    } else {
        Body::from(body.clone())
    });
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, v);
    }
    // The picture of a keyframe segment never changes.
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    if unchanged {
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        return r;
    }
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    r
}

/// The keyframe segment for `t_ms`, or the 404 to send.
async fn keyframe_at(req: &Request<'_>, t_ms: i64) -> Result<SegmentMeta, Box<Response>> {
    let lookback =
        (i64::from(req.dvr.segment_s.max(1)) * 1000 * (MAX_WALK as i64)).max(MIN_LOOKBACK_MS);
    let metas = req
        .reader
        .segments_async(t_ms.saturating_sub(lookback), t_ms.saturating_add(1))
        .await
        .map_err(|e| {
            tracing::warn!(stream = %req.stream, error = %e, "reading the DVR index failed");
            Box::new(plain(
                StatusCode::INTERNAL_SERVER_ERROR,
                "archive read failed\n",
            ))
        })?;
    // The newest segment may end a little before "now": the segment being recorded is not
    // indexed yet.
    let slack_ms = (i64::from(req.dvr.segment_s) + 2) * 2000;
    pick_keyframe(&metas, t_ms, slack_ms).ok_or_else(|| {
        Box::new(plain(
            StatusCode::NOT_FOUND,
            "nothing recorded at this time\n",
        ))
    })
}

/// Serves one thumbnail file of an admitted request.
pub(super) async fn serve(
    req: &Request<'_>,
    dvr: &Arc<DvrPlay>,
    client: &SegmentClient,
    file: ThumbFile,
    uri: &Uri,
    headers: &HeaderMap,
) -> io::Result<Response> {
    Ok(match file {
        ThumbFile::Jpg { at_s } => jpg(req, dvr, at_s, headers).await,
        ThumbFile::Mp4 { at_s } => mp4(req, dvr, client, at_s, uri, headers).await,
        ThumbFile::Vtt { from_s, duration_s } => vtt(req, client, from_s, duration_s).await?,
    })
}

async fn jpg(req: &Request<'_>, dvr: &Arc<DvrPlay>, at_s: i64, headers: &HeaderMap) -> Response {
    let meta = match keyframe_at(req, at_s * 1000).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let tag = etag(req.stream, meta.start_ms, Kind::Jpg);
    // A client that has the picture does not need the decoder, not even for the cache.
    if not_modified(headers, &tag) {
        return picture(&Bytes::new(), "image/jpeg", &tag, req.head, true);
    }
    let reader = req.reader.clone();
    let runtime = req.state.registry.previews().runtime().clone();
    let key = (req.stream.to_owned(), meta.start_ms, Kind::Jpg);
    match dvr
        .thumbs
        .get_or_make(key, move || make_jpeg(reader, runtime, meta))
        .await
    {
        Ok(bytes) => picture(&bytes, "image/jpeg", &tag, req.head, false),
        Err(e) => failure(&e),
    }
}

async fn mp4(
    req: &Request<'_>,
    dvr: &Arc<DvrPlay>,
    client: &SegmentClient,
    at_s: Option<i64>,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    let asked = at_s.unwrap_or_else(|| now_ms().div_euclid(1000));
    let meta = match keyframe_at(req, asked * 1000).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    // One address per keyframe, so caches and CDNs see one object: a time that is not the
    // second of its keyframe is redirected there (as long as that second still lies inside
    // the keyframe's segment, else the address could not be reached again).
    let canonical = canonical_s(&meta);
    let reachable = canonical * 1000 < meta.end_ms();
    if reachable && at_s != Some(canonical) {
        // The same address form the client used: plain, or Flussonic's dated one. A link peer
        // gets a name relative to the request: it re-renders the address in its own layout
        // and never shows a link path to a viewer.
        let dated = dated_dir(uri.path(), "-preview.mp4");
        let name = match dated {
            Some(_) => format!("{}-preview.mp4", dated_name(canonical)),
            None => format!("{canonical}-preview.mp4"),
        };
        let location = if req.peer {
            // Up from the dated directories of the request (five levels) to its stream directory.
            let up = if dated.is_some() {
                "../../../../../"
            } else {
                ""
            };
            format!("{up}{name}")
        } else {
            let dir = dated
                .or_else(|| uri.path().rsplit_once('/').map(|(d, _)| d))
                .unwrap_or("");
            format!("{dir}/{name}{}", client.uri_suffix())
        };
        let mut r = plain(StatusCode::FOUND, "see the keyframe\n");
        if let Ok(v) = HeaderValue::from_str(&location) {
            r.headers_mut().insert(header::LOCATION, v);
        }
        return r;
    }
    let tag = etag(req.stream, meta.start_ms, Kind::Mp4);
    if not_modified(headers, &tag) {
        return picture(&Bytes::new(), "video/mp4", &tag, req.head, true);
    }
    let reader = req.reader.clone();
    let key = (req.stream.to_owned(), meta.start_ms, Kind::Mp4);
    match dvr
        .thumbs
        .get_or_make(key, move || make_mp4(reader, meta))
        .await
    {
        Ok(bytes) => picture(&bytes, "video/mp4", &tag, req.head, false),
        Err(e) => failure(&e),
    }
}

/// The cue times of a thumbnail track: `(offset in the track, Unix second)`, every `step`
/// seconds, only where something was recorded.
fn cue_times(
    from_s: i64,
    duration_s: i64,
    ranges: &[gammity_dvr::TimeRange],
) -> (i64, Vec<(i64, i64)>) {
    let step = ((duration_s + MAX_CUES - 1) / MAX_CUES).max(MIN_STEP_S);
    let mut cues = Vec::new();
    let mut offset = 0;
    while offset < duration_s {
        let at_ms = (from_s + offset) * 1000;
        if ranges
            .iter()
            .any(|r| r.start_ms <= at_ms && at_ms < r.end_ms)
        {
            cues.push((offset, from_s + offset));
        }
        offset += step;
    }
    (step, cues)
}

fn timestamp(s: i64) -> String {
    format!("{:02}:{:02}:{:02}.000", s / 3600, s / 60 % 60, s % 60)
}

async fn vtt(
    req: &Request<'_>,
    client: &SegmentClient,
    from_s: i64,
    duration_s: i64,
) -> io::Result<Response> {
    if duration_s > i64::from(req.dvr.max_clip_h) * 3600 {
        return Ok(plain(
            StatusCode::BAD_REQUEST,
            "the range is longer than max_clip_h\n",
        ));
    }
    let ranges = req.reader.ranges_async().await?;
    let (step, cues) = cue_times(from_s, duration_s, &ranges);
    if cues.is_empty() {
        return Ok(plain(
            StatusCode::NOT_FOUND,
            "nothing recorded in this range\n",
        ));
    }
    let suffix = client.uri_suffix();
    let mut text = String::from("WEBVTT\n\n");
    for (offset, at) in cues {
        let end = (offset + step).min(duration_s);
        text.push_str(&format!(
            "{} --> {}\n{at}-preview.jpg{suffix}\n\n",
            timestamp(offset),
            timestamp(end)
        ));
    }
    let len = text.len();
    let mut r = Response::new(if req.head {
        Body::empty()
    } else {
        Body::from(text)
    });
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/vtt; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    Ok(r.into_response())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::atomic::{AtomicUsize, Ordering};

    use gammity_dvr::TimeRange;

    use super::*;

    fn seg(start_ms: i64, seq: u64, keyframe: bool) -> SegmentMeta {
        SegmentMeta {
            extent: 0,
            sequence: seq,
            start_ms,
            duration_90k: 6000 * 90,
            start_pts: None,
            offset: 0,
            len: 1,
            discontinuity: false,
            keyframe,
            gap_before: false,
        }
    }

    const T0: i64 = 1_796_040_000_000;

    #[test]
    fn file_names_parse_strictly() {
        assert_eq!(
            parse("1796040012-preview.jpg"),
            Some(ThumbFile::Jpg {
                at_s: 1_796_040_012
            })
        );
        assert_eq!(
            parse("1796040012-preview.mp4"),
            Some(ThumbFile::Mp4 {
                at_s: Some(1_796_040_012)
            })
        );
        assert_eq!(parse("preview.mp4"), Some(ThumbFile::Mp4 { at_s: None }));
        assert_eq!(
            parse("thumbnails-1796040000-3600.vtt"),
            Some(ThumbFile::Vtt {
                from_s: 1_796_040_000,
                duration_s: 3600
            })
        );
        for bad in [
            "preview.jpg",
            "-preview.jpg",
            "x-preview.jpg",
            "1796040012-preview.jpeg",
            "1796040012-preview.mp4x",
            "1796040012-Preview.jpg",
            "17960400120-preview.jpg",
            "1796040012_preview.jpg",
            "+1796040012-preview.jpg",
            "1796040012-1-preview.jpg",
            "0000000001-preview.jpg",
            "thumbnails-1796040000.vtt",
            "thumbnails-1796040000-0.vtt",
            "thumbnails-1796040000-1234567.vtt",
            "thumbnails-1796040000-60.vtt/",
            "thumbnails-1796040000-60.VTT",
            "thumbnails-1796040000-60-1.vtt",
            "thumbnails--60.vtt",
            "../1796040012-preview.jpg",
            "a/1796040012-preview.jpg",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_dated_form_is_flussonics_layout_in_utc() {
        // 1796040012 = 2026-11-30T12:00:12Z.
        assert_eq!(dated_s("2026/11/30/12/00/12"), Some(1_796_040_012));
        assert_eq!(dated_name(1_796_040_012), "2026/11/30/12/00/12");
        assert_eq!(
            parse("2026/11/30/12/00/12-preview.jpg"),
            Some(ThumbFile::Jpg {
                at_s: 1_796_040_012
            })
        );
        assert_eq!(
            parse("2026/11/30/12/00/12-preview.mp4"),
            Some(ThumbFile::Mp4 {
                at_s: Some(1_796_040_012)
            })
        );
        // Leap day, end of the day, the year bounds of a plain time.
        assert_eq!(dated_s("2028/02/29/23/59/59"), Some(1_835_481_599));
        assert_eq!(dated_s("2000/01/01/00/00/00"), Some(946_684_800));
        // Name and time agree for a spread of seconds (also across leap years and months).
        for s in (946_684_800..4_102_444_800_i64).step_by(7_654_321) {
            assert_eq!(dated_s(&dated_name(s)), Some(s), "{s}");
        }
        for bad in [
            // Impossible dates and times.
            "2026/13/01/00/00/00",
            "2026/00/10/00/00/00",
            "2026/02/29/00/00/00",
            "2100/02/29/00/00/00",
            "2026/04/31/00/00/00",
            "2026/11/00/00/00/00",
            "2026/11/32/00/00/00",
            "2026/11/30/24/00/00",
            "2026/11/30/12/60/00",
            "2026/11/30/12/00/60",
            // Outside the range of a plain time.
            "1999/12/31/23/59/59",
            "2100/01/01/00/00/00",
            "0000/01/01/00/00/00",
            // Not exactly four, then two digits each.
            "26/11/30/12/00/12",
            "02026/11/30/12/00/12",
            "2026/1/30/12/00/12",
            "2026/11/3/12/00/12",
            "2026/11/30/12/0/12",
            "2026/11/30/12/00/012",
            "2026/11/30/12/00/1",
            // Not digits only.
            "2026/11/30/12/00/+1",
            "2026/11/30/12/00/1a",
            "2026/11/30/12/00/-1",
            "2026/11/30/12/ 0/12",
            "2026-11-30/12/00/12",
            "20261130120012",
            // Wrong number of parts.
            "2026/11/30/12/00",
            "2026/11/30/12/00/12/00",
            "/2026/11/30/12/00/12",
            "2026/11/30/12/00/12/",
            "2026//30/12/00/12",
            "",
        ] {
            assert_eq!(dated_s(bad), None, "{bad:?}");
            assert_eq!(parse(&format!("{bad}-preview.jpg")), None, "{bad:?}");
            assert_eq!(parse(&format!("{bad}-preview.mp4")), None, "{bad:?}");
        }
        // The dated form is only for the two picture files, and not for the track.
        for bad in [
            "2026/11/30/12/00/12.jpg",
            "2026/11/30/12/00/12-preview.jpeg",
            "2026/11/30/12/00/12-Preview.jpg",
            "2026/11/30/12/00/12-preview.mp4/",
            "../2026/11/30/12/00/12-preview.jpg",
            "x/2026/11/30/12/00/12-preview.jpg",
            "thumbnails-2026/11/30/12/00/12-60.vtt",
            "2026/11/30/12/00/12-1-preview.jpg",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_dated_request_path_names_its_stream_directory() {
        assert_eq!(
            dated_dir("/news/2026/11/30/12/00/12-preview.mp4", "-preview.mp4"),
            Some("/news")
        );
        assert_eq!(
            dated_dir("/dvr/news/2026/11/30/12/00/12-preview.mp4", "-preview.mp4"),
            Some("/dvr/news")
        );
        assert_eq!(
            dated_dir("/dvr/news/1796040012-preview.mp4", "-preview.mp4"),
            None
        );
        assert_eq!(
            dated_dir("/news/2026/13/30/12/00/12-preview.mp4", "-preview.mp4"),
            None
        );
    }

    #[test]
    fn the_keyframe_is_the_segment_at_the_time() {
        let metas: Vec<_> = (0..5).map(|i| seg(T0 + i * 6000, i as u64, true)).collect();
        for (t, want) in [
            (T0, 0),
            (T0 + 5999, 0),
            (T0 + 6000, 1),
            (T0 + 17_000, 2),
            (T0 + 29_999, 4),
        ] {
            assert_eq!(pick_keyframe(&metas, t, 0).unwrap().sequence, want, "{t}");
        }
        // Before the first segment: nothing.
        assert!(pick_keyframe(&metas, T0 - 1, 0).is_none());
        assert!(pick_keyframe(&[], T0, 0).is_none());
    }

    #[test]
    fn a_time_after_the_newest_segment_needs_the_slack() {
        let metas = [seg(T0, 0, true), seg(T0 + 6000, 1, true)];
        let end = T0 + 12_000;
        assert!(pick_keyframe(&metas, end, 0).is_none());
        assert!(pick_keyframe(&metas, end + 3000, 0).is_none());
        assert_eq!(pick_keyframe(&metas, end + 3000, 4000).unwrap().sequence, 1);
        assert!(pick_keyframe(&metas, end + 4000, 4000).is_none());
    }

    #[test]
    fn segments_without_a_keyframe_walk_back_to_one() {
        let metas = [
            seg(T0, 0, true),
            seg(T0 + 6000, 1, false),
            seg(T0 + 12_000, 2, false),
            seg(T0 + 18_000, 3, false),
        ];
        assert_eq!(pick_keyframe(&metas, T0 + 20_000, 0).unwrap().sequence, 0);
        // The flagged segment itself is used when it starts with the keyframe.
        let mut flagged = metas;
        flagged[1].keyframe = true;
        flagged[1].gap_before = true;
        assert_eq!(pick_keyframe(&flagged, T0 + 20_000, 0).unwrap().sequence, 1);
    }

    #[test]
    fn the_walk_back_stops_at_a_gap_or_a_discontinuity() {
        let mut metas = [
            seg(T0, 0, true),
            seg(T0 + 6000, 1, false),
            seg(T0 + 12_000, 2, false),
        ];
        metas[1].gap_before = true;
        assert!(pick_keyframe(&metas, T0 + 13_000, 0).is_none());
        metas[1].gap_before = false;
        metas[2].discontinuity = true;
        assert!(pick_keyframe(&metas, T0 + 13_000, 0).is_none());
        // A time in the segment before the flagged one is fine.
        assert_eq!(pick_keyframe(&metas, T0 + 7000, 0).unwrap().sequence, 0);
    }

    #[test]
    fn the_walk_back_is_bounded() {
        let mut metas: Vec<_> = (0..20)
            .map(|i| seg(T0 + i * 6000, i as u64, false))
            .collect();
        metas[0].keyframe = true;
        assert!(pick_keyframe(&metas, T0 + 19 * 6000 + 1, 0).is_none());
        metas[19 - (MAX_WALK as i64 - 1) as usize].keyframe = true;
        assert!(pick_keyframe(&metas, T0 + 19 * 6000 + 1, 0).is_some());
    }

    #[test]
    fn the_canonical_second_lies_inside_the_segment() {
        let m = seg(T0 + 640, 1, true);
        assert_eq!(canonical_s(&m), T0 / 1000 + 1);
        assert_eq!(canonical_s(&seg(T0, 1, true)), T0 / 1000);
        assert!(canonical_s(&m) * 1000 < m.end_ms());
        // A segment shorter than the wait for the next second cannot be named.
        let mut short = seg(T0 + 10, 1, true);
        short.duration_90k = 90 * 100;
        assert!(canonical_s(&short) * 1000 >= short.end_ms());
    }

    #[test]
    fn cues_follow_the_recording_and_keep_a_bounded_count() {
        let ranges = [
            TimeRange {
                start_ms: 1_000_000 * 1000,
                end_ms: 1_000_060 * 1000,
            },
            TimeRange {
                start_ms: 1_000_120 * 1000,
                end_ms: 1_000_200 * 1000,
            },
        ];
        let (step, cues) = cue_times(1_000_000, 200, &ranges);
        assert_eq!(step, MIN_STEP_S);
        // 0..60 and 120..200 in steps of 5; the hole has none.
        assert_eq!(cues.first(), Some(&(0, 1_000_000)));
        assert!(cues.iter().all(|(o, _)| *o < 60 || *o >= 120));
        assert_eq!(cues.len(), 12 + 16);
        // A day: the step grows so there are at most MAX_CUES cues.
        let all = [TimeRange {
            start_ms: 0,
            end_ms: i64::MAX,
        }];
        let (step, cues) = cue_times(1_000_000, 86_400, &all);
        assert_eq!(step, 432);
        assert!(cues.len() as i64 <= MAX_CUES);
        assert_eq!(timestamp(3661), "01:01:01.000");
    }

    #[test]
    fn the_cache_is_bounded_by_entries_and_by_bytes() {
        let mut lru = Lru::default();
        for i in 0..(CACHE_ENTRIES as i64 + 50) {
            lru.put(("s".into(), i, Kind::Jpg), Bytes::from(vec![0u8; 10]));
        }
        assert_eq!(lru.map.len(), CACHE_ENTRIES);
        assert_eq!(lru.bytes, CACHE_ENTRIES * 10);
        // The oldest went.
        assert!(lru.get(&("s".into(), 0, Kind::Jpg)).is_none());
        assert!(lru.get(&("s".into(), 300, Kind::Jpg)).is_some());
        // Bytes: entries of a fifth of the cache leave room for four.
        let mut lru = Lru::default();
        for i in 0..10 {
            lru.put(
                ("s".into(), i, Kind::Mp4),
                Bytes::from(vec![0u8; CACHE_BYTES / 5]),
            );
        }
        assert!(lru.bytes <= CACHE_BYTES);
        assert_eq!(lru.map.len(), 5);
        // A picture bigger than a quarter of the cache is not kept at all.
        lru.put(
            ("s".into(), 99, Kind::Mp4),
            Bytes::from(vec![0u8; CACHE_BYTES / 4 + 1]),
        );
        assert!(lru.get(&("s".into(), 99, Kind::Mp4)).is_none());
        // Reading refreshes: the touched entry outlives its younger neighbours.
        let mut lru = Lru::default();
        for i in 0..CACHE_ENTRIES as i64 {
            lru.put(("s".into(), i, Kind::Jpg), Bytes::from_static(b"x"));
        }
        assert!(lru.get(&("s".into(), 0, Kind::Jpg)).is_some());
        lru.put(("s".into(), 1000, Kind::Jpg), Bytes::from_static(b"x"));
        assert!(lru.get(&("s".into(), 0, Kind::Jpg)).is_some());
        assert!(lru.get(&("s".into(), 1, Kind::Jpg)).is_none());
    }

    fn key(i: i64) -> Key {
        ("s".into(), i, Kind::Jpg)
    }

    #[tokio::test]
    async fn concurrent_requests_for_one_picture_share_one_generation() {
        let thumbs = Arc::new(Thumbs::new(4));
        let made = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..6 {
            let (thumbs, made) = (Arc::clone(&thumbs), Arc::clone(&made));
            tasks.push(tokio::spawn(async move {
                thumbs
                    .get_or_make(key(1), move || async move {
                        made.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        Ok(Bytes::from_static(b"picture"))
                    })
                    .await
            }));
        }
        for t in tasks {
            assert_eq!(t.await.unwrap().unwrap(), Bytes::from_static(b"picture"));
        }
        assert_eq!(made.load(Ordering::SeqCst), 1);
        // A later request is a cache hit: `make` is not even built.
        let again = thumbs
            .get_or_make(key(1), || async { panic!("must come from the cache") })
            .await
            .unwrap();
        assert_eq!(again, Bytes::from_static(b"picture"));
        assert_eq!(thumbs.cached(), (1, 7));
    }

    #[tokio::test]
    async fn only_so_many_pictures_are_made_at_once() {
        let thumbs = Arc::new(Thumbs::new(2));
        let gate = Arc::new(tokio::sync::Notify::new());
        let slow = |i: i64| {
            let (thumbs, gate) = (Arc::clone(&thumbs), Arc::clone(&gate));
            tokio::spawn(async move {
                thumbs
                    .get_or_make(key(i), move || async move {
                        gate.notified().await;
                        Ok(Bytes::from_static(b"x"))
                    })
                    .await
            })
        };
        let a = slow(1);
        let b = slow(2);
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The third, other picture is refused; the same picture as a running one is not.
        let refused = thumbs
            .get_or_make(key(3), || async { Ok(Bytes::new()) })
            .await;
        assert_eq!(refused, Err(ThumbError::Busy));
        let joined = slow(2);
        tokio::time::sleep(Duration::from_millis(20)).await;
        gate.notify_waiters();
        assert!(a.await.unwrap().is_ok());
        assert!(b.await.unwrap().is_ok());
        assert!(joined.await.unwrap().is_ok());
        // The slots are free again.
        assert!(
            thumbs
                .get_or_make(key(3), || async { Ok(Bytes::from_static(b"y")) })
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn failures_are_reported_but_not_kept() {
        let thumbs = Arc::new(Thumbs::new(2));
        let r = thumbs
            .get_or_make(key(1), || async { Err(ThumbError::NoKeyframe) })
            .await;
        assert_eq!(r, Err(ThumbError::NoKeyframe));
        assert_eq!(thumbs.cached(), (0, 0));
        // The next request tries again.
        let r = thumbs
            .get_or_make(key(1), || async { Ok(Bytes::from_static(b"ok")) })
            .await;
        assert!(r.is_ok());
    }

    #[test]
    fn entity_tags_follow_the_keyframe_and_the_format() {
        let a = etag("news", T0, Kind::Jpg);
        assert_eq!(a, etag("news", T0, Kind::Jpg));
        assert_ne!(a, etag("news", T0 + 6000, Kind::Jpg));
        assert_ne!(a, etag("news", T0, Kind::Mp4));
        assert_ne!(a, etag("other", T0, Kind::Jpg));
        let mut h = HeaderMap::new();
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&a).unwrap());
        assert!(not_modified(&h, &a));
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&format!("\"x\", W/{a}")).unwrap(),
        );
        assert!(not_modified(&h, &a));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"x\""));
        assert!(!not_modified(&h, &a));
    }
}
