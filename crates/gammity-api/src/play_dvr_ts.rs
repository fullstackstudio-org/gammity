//! The HTTP-TS side of the DVR routes (AD-19, task 10.4): `timeshift_abs-{from}.ts` and
//! `timeshift_rel-{seconds}.ts` (an endless TS paced at real time that follows the archive),
//! `archive-{from}-{duration}.ts` (a clip download, unpaced) and `recording_status.json`.
//!
//! Every stream or export is one session with protocol `http_ts` and output `dvr`, supervised
//! like a live HTTP-TS client (`max_duration`, periodic re-checks). The archive is read by a
//! feed task of the `gammity-dvr` crate that hands chunks to a small bounded channel read by
//! the response body: a client that does not read is closed as a slow consumer, memory per
//! client is one segment plus the channel. `HEAD` answers the status line and headers
//! without a session or an export slot.
//!
//! In peer mode (a link peer, task 15L.8) the session lives in a registry of its own that
//! nothing lists (it is not a viewer session) and is not supervised by the access gate;
//! exports are counted per peer.

use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_config::model::StreamDvr;
use gammity_core::access::supervise;
use gammity_core::session::{REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED};
use gammity_core::stats::OutputStats;
use gammity_core::{NewSession, OutputId, Session, SessionProtocol, StreamId};
use gammity_dvr::{
    ArchiveReader, ArchiveState, End, FeedOptions, Mp4ExportOptions, SegmentMeta, SegmentSource,
    run_export, run_mp4_export, run_timeshift,
};
use gammity_output::SegmentClient;
use tokio::sync::{OwnedSemaphorePermit, mpsc};
use tokio::time::timeout;

use super::{DvrFile, DvrPlay, PlayState, lock, now_ms, plain};
use crate::auth::play_policy::DVR_OUTPUT;

/// Chunks a client may have queued (of at most 256 KiB each): the write buffer of a stream.
const CHANNEL_CHUNKS: usize = 4;
/// Close reason when reading the archive failed during a stream.
const REASON_ARCHIVE_ERROR: &str = "archive_error";

/// One admitted request for a TS form or the status file.
pub(super) struct TsRequest<'a> {
    pub(super) state: &'a PlayState,
    pub(super) dvr: &'a Arc<DvrPlay>,
    pub(super) stream: &'a str,
    pub(super) stream_dvr: &'a StreamDvr,
    pub(super) client: SegmentClient,
    pub(super) permit: OwnedSemaphorePermit,
    pub(super) head: bool,
    /// The link peer, in peer mode.
    pub(super) peer: Option<&'a str>,
    /// The peer's `max_streams` (peer mode).
    pub(super) max_streams: u32,
}

/// What a session streams.
enum Feed {
    Timeshift(SegmentMeta),
    Export(Vec<SegmentMeta>),
    /// The MP4 export (AD-68).
    Mp4(Vec<SegmentMeta>, Box<Mp4ExportOptions>),
}

/// Largest progressive MP4 export (`?faststart=1`): the TS of the range may not be larger,
/// nor the temporary file the `moov` is built through.
pub(super) const MAX_FASTSTART_BYTES: u64 = 4 << 30;

impl TsRequest<'_> {
    pub(super) async fn serve(self, reader: ArchiveReader, file: DvrFile) -> io::Result<Response> {
        match file {
            DvrFile::TsAbs { from_s } => self.timeshift(&reader, from_s * 1000, true).await,
            DvrFile::TsRel { delay_s } => {
                let from_ms = now_ms() - delay_s * 1000;
                self.timeshift(&reader, from_ms, false).await
            }
            DvrFile::Export { from_s, duration_s } => {
                self.export(&reader, from_s, duration_s).await
            }
            DvrFile::Mp4 {
                from_s,
                duration_s,
                faststart,
            } => self.mp4(&reader, from_s, duration_s, faststart).await,
            _ => Ok(plain(StatusCode::NOT_FOUND, "no such file\n")),
        }
    }

    async fn timeshift(
        self,
        reader: &ArchiveReader,
        from_ms: i64,
        absolute: bool,
    ) -> io::Result<Response> {
        if absolute && from_ms < now_ms() - i64::from(self.stream_dvr.max_event_h) * 3_600_000 {
            return Ok(plain(
                StatusCode::BAD_REQUEST,
                "the start is older than max_event_h\n",
            ));
        }
        let Some(first) = reader.first(from_ms).await? else {
            return Ok(plain(
                StatusCode::NOT_FOUND,
                "nothing recorded in this range\n",
            ));
        };
        if self.head {
            return Ok(ts_response(Body::empty(), None, None));
        }
        if let Some(r) = self.peer_streams_full() {
            return Ok(r);
        }
        let feed = Feed::Timeshift(first);
        Ok(self.start(reader.clone(), feed, None, None))
    }

    async fn export(
        self,
        reader: &ArchiveReader,
        from_s: i64,
        duration_s: i64,
    ) -> io::Result<Response> {
        if duration_s > i64::from(self.stream_dvr.max_clip_h) * 3600 {
            return Ok(plain(
                StatusCode::BAD_REQUEST,
                "the range is longer than max_clip_h\n",
            ));
        }
        let from_ms = from_s * 1000;
        let to_ms = from_ms + duration_s * 1000;
        let metas = reader.segments_async(from_ms, to_ms).await?;
        let (Some(first), Some(last)) = (metas.first(), metas.last()) else {
            return Ok(plain(
                StatusCode::NOT_FOUND,
                "nothing recorded in this range\n",
            ));
        };
        // The length is known when the clip covers the whole range without a gap: no marker
        // packet is inserted then, so the body is exactly the segments.
        let complete = first.start_ms <= from_ms
            && last.end_ms() >= to_ms
            && metas
                .iter()
                .skip(1)
                .all(|m| !m.gap_before && !m.discontinuity);
        let length = complete.then(|| metas.iter().map(|m| u64::from(m.len)).sum::<u64>());
        let disposition = format!(
            "attachment; filename=\"{}-{from_s}-{duration_s}.ts\"",
            self.stream
        );
        if self.head {
            return Ok(ts_response(Body::empty(), length, Some(&disposition)));
        }
        let max = self.dvr.config.config().settings.dvr.max_exports;
        let slot = match self.peer {
            None => self.dvr.export_slot(max),
            Some(peer) => self.dvr.peer_export_slot(peer, max),
        };
        let Some(slot) = slot else {
            let mut r = plain(StatusCode::TOO_MANY_REQUESTS, "too many exports running\n");
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            return Ok(r);
        };
        Ok(self.start(
            reader.clone(),
            Feed::Export(metas),
            Some((length, disposition)),
            Some(slot),
        ))
    }

    /// `archive-{from}-{duration}.mp4` (AD-68): the range as one MP4 file, fragmented, or
    /// progressive with `faststart`. Admitted, limited and counted like the TS export.
    async fn mp4(
        self,
        reader: &ArchiveReader,
        from_s: i64,
        duration_s: i64,
        faststart: bool,
    ) -> io::Result<Response> {
        if duration_s > i64::from(self.stream_dvr.max_clip_h) * 3600 {
            return Ok(plain(
                StatusCode::BAD_REQUEST,
                "the range is longer than max_clip_h\n",
            ));
        }
        let from_ms = from_s * 1000;
        let metas = reader
            .segments_async(from_ms, from_ms + duration_s * 1000)
            .await?;
        let Some(first) = metas.first() else {
            return Ok(plain(
                StatusCode::NOT_FOUND,
                "nothing recorded in this range\n",
            ));
        };
        // The codecs, from the first segment: an MPEG-2 archive has no MP4 form.
        if let Some(reason) = self
            .dvr
            .remuxer
            .probes(reader, std::slice::from_ref(first))
            .await?
            .first()
            .and_then(|p| p.unsupported.clone())
        {
            return Ok(super::fmp4::unsupported(&reason));
        }
        if faststart && metas.iter().map(|m| u64::from(m.len)).sum::<u64>() > MAX_FASTSTART_BYTES {
            return Ok(plain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "the range is too long for a progressive MP4 file; leave out faststart\n",
            ));
        }
        let disposition = format!(
            "attachment; filename=\"{}-{from_s}-{duration_s}.mp4\"",
            self.stream
        );
        if self.head {
            return Ok(stream_response(
                Body::empty(),
                None,
                Some(&disposition),
                MP4_TYPE,
            ));
        }
        let max = self.dvr.config.config().settings.dvr.max_exports;
        let slot = match self.peer {
            None => self.dvr.export_slot(max),
            Some(peer) => self.dvr.peer_export_slot(peer, max),
        };
        let Some(slot) = slot else {
            let mut r = plain(StatusCode::TOO_MANY_REQUESTS, "too many exports running\n");
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            return Ok(r);
        };
        let mut opts = Mp4ExportOptions {
            faststart,
            max_bytes: MAX_FASTSTART_BYTES,
            ..Mp4ExportOptions::default()
        };
        if faststart {
            // Room for the temporary file: in `settings.dvr.export_tmp_dir`, within the total
            // of all exports, with free space left on its disk.
            let dir = export_tmp_dir(&self.dvr.config);
            let estimate = metas.iter().map(|m| u64::from(m.len)).sum::<u64>();
            let at = dir.clone();
            let reserved = tokio::task::spawn_blocking(move || {
                gammity_dvr::reserve_temp(&at, estimate, &gammity_dvr::StatvfsFreeSpace)
            })
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
            match reserved {
                Ok(r) => {
                    opts.temp_dir = dir;
                    opts.reservation = Some(Arc::new(r));
                }
                Err(gammity_dvr::TempRefusal::Busy) => {
                    let mut r = plain(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "too many progressive MP4 exports are being built\n",
                    );
                    r.headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
                    return Ok(r);
                }
                Err(gammity_dvr::TempRefusal::NoSpace) => {
                    return Ok(plain(
                        StatusCode::INSUFFICIENT_STORAGE,
                        "not enough free space for a progressive MP4 file; leave out faststart\n",
                    ));
                }
                Err(gammity_dvr::TempRefusal::Dir(e)) => {
                    tracing::warn!(dir = %dir.display(), error = %e, "the temporary directory of MP4 exports cannot be used");
                    return Ok(plain(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "the temporary directory of MP4 exports cannot be used\n",
                    ));
                }
            }
        }
        Ok(self.start(
            reader.clone(),
            Feed::Mp4(metas, Box::new(opts)),
            Some((None, disposition)),
            Some(slot),
        ))
    }

    /// For a link peer at its `max_streams` of catch-up TS streams: the `503` to answer.
    fn peer_streams_full(&self) -> Option<Response> {
        let peer = self.peer?;
        if self.dvr.peer_streams(peer) < self.max_streams as usize {
            return None;
        }
        let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "too many streams\n");
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        Some(r)
    }

    /// Opens the session and starts the feed task; returns the streaming response.
    fn start(
        self,
        reader: ArchiveReader,
        feed: Feed,
        export: Option<(Option<u64>, String)>,
        slot: Option<ExportSlot>,
    ) -> Response {
        let content_type = match feed {
            Feed::Mp4(..) => MP4_TYPE,
            _ => TS_TYPE,
        };
        let sessions = match self.peer {
            None => self.state.registry.sessions(),
            Some(_) => &self.dvr.peer_sessions,
        };
        let guard = match sessions.open(
            NewSession {
                stream: StreamId::new(self.stream),
                output: OutputId::new(DVR_OUTPUT),
                remote: self.client.remote,
                user_agent: self.client.user_agent.clone(),
                protocol: SessionProtocol::HttpTs,
                peer_info: None,
                user: self.client.user.clone(),
                query: self.client.query.clone(),
                parent_cancel: self.dvr.cancel.child_token(),
            },
            None,
        ) {
            Ok(guard) => guard,
            Err(_) => {
                let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "too many clients\n");
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                return r;
            }
        };
        let session = Arc::clone(guard.session());
        if let Some(adm) = &self.client.admission {
            supervise(sessions.access(), &adm.request, &adm.decision, &session);
        }
        self.dvr.track(self.stream, self.peer, &session);

        let (tx, rx) = mpsc::channel(CHANNEL_CHUNKS);
        let stats = Arc::clone(match self.peer {
            None => &self.dvr.stats,
            Some(_) => &self.dvr.peer_stats,
        });
        {
            let session = Arc::clone(&session);
            let stats = Arc::clone(&stats);
            let stream = self.stream.to_owned();
            // A link peer's paced streams and exports are bounded by its `max_streams` and
            // its export places, not by the request permit (which they would hold for hours).
            let permit = self.peer.is_none().then_some(self.permit);
            let remuxer = Arc::clone(&self.dvr.remuxer);
            tokio::spawn(async move {
                // The feed task owns what the client occupies (session, request slot, export
                // slot), so it is freed when the feed ends, also for a client that stopped
                // reading and leaves the response stuck in the connection.
                let _held = (guard, permit, slot);
                let cancel = session.cancel_token().clone();
                let opts = FeedOptions::default();
                let end = match &feed {
                    Feed::Timeshift(first) => {
                        run_timeshift(&reader, *first, &tx, &cancel, opts).await
                    }
                    Feed::Export(metas) => run_export(&reader, metas, &tx, &cancel, opts).await,
                    Feed::Mp4(metas, mp4) => {
                        run_mp4_export(&remuxer, &reader, metas, &tx, &cancel, mp4).await
                    }
                };
                match end {
                    End::Finished => {
                        // Let the client take what is queued before the session ends.
                        tokio::select! {
                            () = cancel.cancelled() => {}
                            _ = timeout(opts.stall, tx.reserve_many(CHANNEL_CHUNKS)) => {}
                        }
                    }
                    End::SlowConsumer => {
                        session.lag_events.inc();
                        stats.lag_events.inc();
                        session.close(REASON_SLOW_CONSUMER);
                    }
                    End::ClientGone => session.close(REASON_CLIENT_CLOSED),
                    End::Failed(e) => {
                        tracing::warn!(%stream, error = %e, "reading the DVR archive failed");
                        session.close(REASON_ARCHIVE_ERROR);
                    }
                    End::Cancelled => {}
                }
                // `tx` goes out of scope: the body ends once the queue is drained.
            });
        }
        let (length, disposition) = match export {
            Some((length, disposition)) => (length, Some(disposition)),
            None => (None, None),
        };
        stream_response(
            Body::from_stream(TsBody {
                rx,
                session,
                stats,
                ended: false,
            }),
            length,
            disposition.as_deref(),
            content_type,
        )
    }
}

/// `settings.dvr.export_tmp_dir`, resolved: relative to the directory of the config file;
/// `tmp` inside the data directory by default.
pub(super) fn export_tmp_dir(store: &gammity_config::ConfigStore) -> std::path::PathBuf {
    let config = store.config();
    match config.settings.dvr.export_tmp_dir.as_deref() {
        Some(dir) if std::path::Path::new(dir).is_absolute() => std::path::PathBuf::from(dir),
        Some(dir) => store
            .path()
            .parent()
            .map_or_else(
                || std::path::PathBuf::from("."),
                std::path::Path::to_path_buf,
            )
            .join(dir),
        None => gammity_config::history::data_dir(&config, store.path()).join("tmp"),
    }
}

/// `Content-Type` of the TS forms.
const TS_TYPE: &str = "video/mp2t";
/// `Content-Type` of the MP4 export.
pub(super) const MP4_TYPE: &str = "video/mp4";

pub(super) fn ts_response(body: Body, length: Option<u64>, disposition: Option<&str>) -> Response {
    stream_response(body, length, disposition, TS_TYPE)
}

/// The response of a stream or download: `content_type`, never cached, not buffered by
/// reverse proxies, with its length and `Content-Disposition` when given.
pub(super) fn stream_response(
    body: Body,
    length: Option<u64>,
    disposition: Option<&str>,
    content_type: &'static str,
) -> Response {
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Tell reverse proxies not to buffer a stream.
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    if let Some(len) = length {
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    if let Some(d) = disposition.and_then(|d| HeaderValue::from_str(d).ok()) {
        h.insert(header::CONTENT_DISPOSITION, d);
    }
    r
}

/// The response body of one stream or export: the feed's channel, counted into the session.
struct TsBody {
    rx: mpsc::Receiver<Bytes>,
    session: Arc<Session>,
    stats: Arc<OutputStats>,
    ended: bool,
}

impl TsBody {
    /// The end of the body: an error (the connection is dropped, not finished politely) when
    /// the session was thrown out, a normal end otherwise.
    fn end(&mut self) -> Poll<Option<io::Result<Bytes>>> {
        self.ended = true;
        match self.session.close_reason() {
            Some(REASON_STREAM_STOPPED | REASON_CLIENT_CLOSED) | None => Poll::Ready(None),
            Some(reason) => Poll::Ready(Some(Err(io::Error::other(reason.to_owned())))),
        }
    }
}

impl futures_core::Stream for TsBody {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        if self.session.is_closed() {
            // Stop at once, also when data is still queued.
            return self.end();
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(bytes)) => {
                self.session.bytes_sent.add(bytes.len() as u64);
                self.session.chunks_sent.inc();
                self.stats.bytes.add(bytes.len() as u64);
                self.stats.chunks.inc();
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(None) => self.end(),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for TsBody {
    fn drop(&mut self) {
        // The client left (or the export is done): the first close reason wins.
        self.session.close(REASON_CLIENT_CLOSED);
    }
}

/// One of the `settings.dvr.max_exports` places of running exports.
#[derive(Debug)]
pub(super) struct ExportSlot(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for ExportSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl DvrPlay {
    /// A place for one more export, or `None` when `max` are running.
    pub(super) fn export_slot(&self, max: u32) -> Option<ExportSlot> {
        let before = self.exports.fetch_add(1, Ordering::AcqRel);
        let slot = ExportSlot(Arc::clone(&self.exports));
        (before < max as usize).then_some(slot)
    }

    /// A place for one more export of link peer `peer` (each peer has `max`), or `None`.
    pub(super) fn peer_export_slot(&self, peer: &str, max: u32) -> Option<ExportSlot> {
        let counter = Arc::clone(lock(&self.peer_exports).entry(peer.to_owned()).or_default());
        let before = counter.fetch_add(1, Ordering::AcqRel);
        let slot = ExportSlot(counter);
        (before < max as usize).then_some(slot)
    }

    /// Remembers a running TS session of `stream` (of link peer `peer`, in peer mode), so the
    /// sweeper can end it when the stream loses its `dvr` section.
    pub(super) fn track(
        self: &Arc<Self>,
        stream: &str,
        peer: Option<&str>,
        session: &Arc<Session>,
    ) {
        self.start_sweeper();
        let mut live = lock(&self.live);
        live.retain(|(_, _, s)| s.upgrade().is_some_and(|s| !s.is_closed()));
        live.push((
            stream.to_owned(),
            peer.map(str::to_owned),
            Arc::downgrade(session),
        ));
    }

    /// Running catch-up TS streams of link peer `peer`.
    pub(super) fn peer_streams(&self, peer: &str) -> usize {
        lock(&self.live)
            .iter()
            .filter(|(_, p, s)| {
                p.as_deref() == Some(peer) && s.upgrade().is_some_and(|s| !s.is_closed())
            })
            .count()
    }

    /// Ends the TS sessions of streams without a `dvr` section.
    pub(super) fn close_orphans(&self, has_dvr: impl Fn(&str) -> bool) {
        self.close_live(|stream, _| !has_dvr(stream), REASON_STREAM_STOPPED);
    }

    /// Ends the TS sessions of link peers for which `revoked(peer, stream)` holds.
    pub(super) fn close_peer_streams(&self, revoked: impl Fn(&str, &str) -> bool) -> usize {
        self.close_live(
            |stream, peer| peer.is_some_and(|p| revoked(p, stream)),
            REASON_GRANT_REVOKED,
        )
    }

    fn close_live(&self, end: impl Fn(&str, Option<&str>) -> bool, reason: &str) -> usize {
        let mut closed = 0;
        let mut live = lock(&self.live);
        live.retain(|(stream, peer, session)| {
            let Some(s) = Weak::upgrade(session) else {
                return false;
            };
            if s.is_closed() {
                return false;
            }
            if !end(stream, peer.as_deref()) {
                return true;
            }
            s.close(reason);
            closed += 1;
            false
        });
        closed
    }
}

/// Why the catch-up stream of a link peer ended: the peer lost its grant.
const REASON_GRANT_REVOKED: &str = "grant_revoked";

/// How `recording_status.json` is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusShape {
    /// gammity's own: `{"stream", "state", "ranges": [{"from", "duration"}]}`.
    Gammity,
    /// Flussonic's: `{"<stream>": {"from", "to"}}`, or `{"<stream>": {}}` without data.
    Flussonic,
}

/// `recording_status.json` in Flussonic's shape: `{"<stream>": {"from": <unix>, "to": <unix>}}`
/// with the start of the oldest and the end of the newest recorded range in Unix seconds (the
/// span of the archive, holes inside it are not told), or `{"<stream>": {}}` for an archive
/// without data. `ranges` are `(start_ms, end_ms)` pairs in any order.
pub(crate) fn flussonic_status_body(stream: &str, ranges: &[(i64, i64)]) -> String {
    let span = ranges
        .iter()
        .map(|r| r.0)
        .min()
        .zip(ranges.iter().map(|r| r.1).max());
    let inner = match span {
        Some((start_ms, end_ms)) => serde_json::json!({
            "from": start_ms.div_euclid(1000),
            "to": (end_ms + 999).div_euclid(1000),
        }),
        None => serde_json::json!({}),
    };
    serde_json::json!({ stream: inner }).to_string()
}

/// A JSON answer that no cache may keep.
pub(crate) fn json_response(body: String, head: bool) -> Response {
    let len = body.len();
    let mut r = Response::new(if head {
        Body::empty()
    } else {
        Body::from(body)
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

/// `recording_status.json`: the state of the archive and its recorded ranges (merged),
/// as `{"stream", "state", "ranges": [{"from", "duration"}]}` with Unix seconds.
///
/// For a stream that relays catch-up from link upstreams (`remote`, task 15L.8) the ranges are
/// the local ones merged with the upstreams', and without a local archive the state is the
/// upstream's.
pub(super) async fn status(
    stream: &str,
    reader: Option<&ArchiveReader>,
    state: Option<ArchiveState>,
    remote: Option<crate::link::dvr_proxy::RemoteArchive>,
    head: bool,
    shape: StatusShape,
) -> io::Result<Response> {
    let local: Vec<(i64, i64)> = match reader {
        Some(r) => r
            .ranges_async()
            .await?
            .iter()
            .map(|r| (r.start_ms, r.end_ms))
            .collect(),
        None => Vec::new(),
    };
    let (ranges, state) = match remote {
        None => (local, state.map_or("none", ArchiveState::as_str).to_owned()),
        Some(remote) => {
            let state = match (state, remote.state) {
                (Some(s), _) if reader.is_some() => s.as_str().to_owned(),
                (_, Some(s)) => s,
                (s, None) => s.map_or("none", ArchiveState::as_str).to_owned(),
            };
            let mut all = local;
            all.extend(remote.ranges);
            (crate::link::dvr_proxy::merge(all), state)
        }
    };
    if shape == StatusShape::Flussonic {
        return Ok(json_response(flussonic_status_body(stream, &ranges), head));
    }
    let ranges: Vec<serde_json::Value> = ranges
        .iter()
        .map(|(start_ms, end_ms)| {
            let from = start_ms.div_euclid(1000);
            let to = (end_ms + 999).div_euclid(1000);
            serde_json::json!({ "from": from, "duration": to - from })
        })
        .collect();
    let body = serde_json::json!({
        "stream": stream,
        "state": state,
        "ranges": ranges,
    })
    .to_string();
    Ok(json_response(body, head))
}
