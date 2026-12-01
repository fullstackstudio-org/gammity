//! The fMP4 forms of the archive routes (AD-68, task 16.2): DASH and HLS-fMP4 catch-up.
//!
//! | File | Answer |
//! | --- | --- |
//! | `index-{from}-{duration}.mpd`, `archive-{from}-{duration}.mpd` | static MPD of `[from, from + duration)` |
//! | `index-{from}-now.mpd`, `timeshift_abs-{from}.mpd` | dynamic MPD from `from` to the live edge |
//! | `timeshift_rel-{seconds}.mpd` | dynamic MPD of a window of 5 segments ending `seconds` before now |
//! | the HLS names with `.fmp4.m3u8` (or `.m3u8?container=fmp4`) | HLS-fMP4 multivariant playlist |
//! | `{track}/{name}.fmp4.m3u8` | HLS-fMP4 media playlist of a track (`video`, `audio0`, ...) |
//! | `{track}/init-{from_ms}.mp4` | init segment of a track, as the segment starting at `from_ms` describes it |
//! | `{track}/{start_ms}.m4s` | one archived segment of a track as an fMP4 fragment |
//!
//! Manifests are made from the index (no remux) plus the decoder configuration probed from
//! the first bytes of each segment (cached) and one remux per period (its first segment: track
//! list, codecs, init segments); see [`gammity_dvr::remux`]. A period starts at a
//! discontinuity, after a gap, where the archive timeline breaks and where the decoder
//! configuration changes. Init segments and fragments are remuxed per request (cached, the
//! same bytes on every node). The growing manifests list a segment once the next one is
//! recorded (or once it is older than the hold-back), so a listed fragment never changes.
//!
//! **Access.** Manifests are admitted with protocol `dash`, playlists with `hls`; init
//! segments and fragments, shared by both, with `dash`. A track file counts into the viewer's
//! HLS session when it has one, else into its DASH session.
//!
//! **Protection.** When an `hls` (fMP4) or `dash` output of the stream has `drm`, the fMP4
//! forms are encrypted with the same `drm` block (provider, scheme, systems, rotation; key
//! periods from the segment's wall-clock start for key providers, from the archive timeline
//! for static keys) and an encryptor of their own with a derived constant IV, so every node
//! makes the same bytes. Without such an output but with `streams[].dvr.encryption` (AES-128
//! for the TS forms) the fMP4 forms are refused: what is protected as TS is never served
//! clear as fMP4. In peer mode nothing is encrypted (the peer protects or refuses itself).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::sync::Arc;
use std::time::SystemTime;

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use gammity_config::model::{HlsContainer, Output, OutputDrm, Stream, StreamDvr};
use gammity_core::SessionProtocol;
use gammity_dvr::{ArchiveReader, RemuxFailure, SegmentMeta, plan_periods};
use gammity_output::{KnownClient, SegmentClient};
use gammity_segment::archive_playlist::{
    ArchivePlaylistKind, Fmp4Manifest, Fmp4Period, Fmp4Segment, render_fmp4_master,
    render_fmp4_media,
};
use gammity_segment::cmaf::archive::{
    Protection, RemuxError, key_period, segment_time, track_name,
};
use gammity_segment::cmaf::encrypt::Encryptor;
use gammity_segment::cmaf::{CmafSegment, TrackKind};

use super::{
    DvrFile, DvrPlay, PlayState, SEGMENT_CACHE, SLIDING_WINDOW, Window, lock, now_ms, plain,
};

/// Tries at the start of a period to find a segment that remuxes (the others are left out).
const ANCHOR_TRIES: usize = 3;

/// `Content-Type` of a DASH manifest.
const MPD_TYPE: &str = "application/dash+xml";
/// `Content-Type` of an HLS playlist.
const M3U8_TYPE: &str = "application/vnd.apple.mpegurl";

/// The stream's codecs cannot be remuxed (MPEG-2 video and the like): the `unsupported_codec`
/// answer of the live HLS-fMP4 and DASH outputs.
pub(super) fn unsupported(reason: &str) -> Response {
    super::super::hls::unsupported(reason)
}

/// What a manifest request makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Dash,
    Master,
    Media(u8),
}

/// The `hls` (fMP4) or `dash` output of `stream` whose `drm` the fMP4 forms of its archive
/// use: the first one in the config.
fn drm_output(stream: &Stream) -> Option<(&str, &OutputDrm)> {
    stream.outputs.iter().find_map(|o| match o {
        Output::Dash(d) => d.drm.as_ref().map(|drm| (d.id.as_str(), drm)),
        Output::Hls(h) if h.container == HlsContainer::Fmp4 => {
            h.drm.as_ref().map(|drm| (h.id.as_str(), drm))
        }
        _ => None,
    })
}

impl DvrPlay {
    /// The encryptor of the fMP4 forms of `stream` for the `drm` of its output `output`, made
    /// once per setting (and key generation of the provider).
    fn fmp4_encryptor(
        &self,
        state: &PlayState,
        stream: &str,
        output: &str,
        cfg: &OutputDrm,
    ) -> Result<Arc<Encryptor>, String> {
        let registry = state.registry.drm();
        let mut h = DefaultHasher::new();
        output.hash(&mut h);
        format!("{cfg:?}").hash(&mut h);
        registry.generation(&cfg.provider).hash(&mut h);
        let fingerprint = h.finish();
        if let Some((f, enc)) = lock(&self.drm).get(stream)
            && *f == fingerprint
        {
            return Ok(Arc::clone(enc));
        }
        let enc = registry.archive_encryptor(cfg, stream, output)?;
        lock(&self.drm).insert(stream.to_owned(), (fingerprint, Arc::clone(&enc)));
        Ok(enc)
    }
}

/// Whether the local config makes the fMP4 forms of `stream` encrypted or refused: a relayed
/// (clear) answer must never stand in for them.
pub(super) fn protected(stream: &Stream, stream_dvr: &StreamDvr) -> bool {
    drm_output(stream).is_some() || stream_dvr.encryption.is_some()
}

/// One admitted request for an fMP4 form.
pub(super) struct Fmp4Request<'a> {
    pub(super) state: &'a PlayState,
    pub(super) dvr: &'a Arc<DvrPlay>,
    pub(super) stream: &'a Stream,
    pub(super) stream_dvr: &'a StreamDvr,
    pub(super) reader: &'a ArchiveReader,
    pub(super) client: SegmentClient,
    pub(super) head: bool,
    /// Peer mode: no viewer session, never encrypted.
    pub(super) peer: bool,
}

/// A period being put together.
struct Built {
    first: Arc<CmafSegment>,
    segments: Vec<Fmp4Segment>,
    /// Wall-clock start of the segment `first` was made from, Unix ms.
    anchor_ms: i64,
}

fn failure(e: &RemuxFailure) -> Response {
    match e {
        RemuxFailure::NotFound | RemuxFailure::Remux(RemuxError::NoMedia) => {
            plain(StatusCode::NOT_FOUND, "no such segment\n")
        }
        RemuxFailure::Remux(RemuxError::Unsupported(reason)) => unsupported(reason),
        RemuxFailure::Remux(RemuxError::KeyUnavailable(_)) => {
            let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "DRM keys unavailable\n");
            r.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            r
        }
        RemuxFailure::Io(_) => plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n"),
    }
}

impl Fmp4Request<'_> {
    pub(super) async fn serve(self, file: DvrFile) -> io::Result<Response> {
        let drm = match self.drm() {
            Ok(d) => d,
            Err(r) => return Ok(*r),
        };
        match file {
            DvrFile::Dash(window) => self.manifest(window, Form::Dash, drm).await,
            DvrFile::Fmp4Master(window) => self.manifest(window, Form::Master, drm).await,
            DvrFile::Fmp4Media { track, window } => {
                self.manifest(window, Form::Media(track), drm).await
            }
            DvrFile::Init { track, from_ms } => self.track_file(track, from_ms, true, drm).await,
            DvrFile::Fragment { track, start_ms } => {
                self.track_file(track, start_ms, false, drm).await
            }
            _ => Ok(plain(StatusCode::NOT_FOUND, "no such file\n")),
        }
    }

    /// The protection of the fMP4 forms (see the module documentation); `Err` is the answer
    /// for a request that may not be served.
    fn drm(&self) -> Result<Option<Arc<Encryptor>>, Box<Response>> {
        if self.peer {
            return Ok(None);
        }
        match drm_output(self.stream) {
            Some((output, cfg)) => self
                .dvr
                .fmp4_encryptor(self.state, &self.stream.id, output, cfg)
                .map(Some)
                .map_err(|e| {
                    tracing::warn!(stream = %self.stream.id, error = %e, "the DRM of the fMP4 catch-up is unavailable");
                    let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "DRM keys unavailable\n");
                    r.headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                    Box::new(r)
                }),
            None if self.stream_dvr.encryption.is_some() => Err(Box::new(plain(
                StatusCode::FORBIDDEN,
                "the archive is encrypted with AES-128: its DASH and HLS-fMP4 forms need drm on a dash or hls (fmp4) output of the stream\n",
            ))),
            None => Ok(None),
        }
    }

    fn protection(drm: Option<&Arc<Encryptor>>, meta: &SegmentMeta) -> Option<Protection> {
        drm.map(|enc| Protection {
            encryptor: Arc::clone(enc),
            period: key_period(enc, meta.start_pts, meta.start_ms),
        })
    }

    /// How long the newest segment is held back from the growing manifests while the next
    /// one is not recorded: three segment durations plus ten seconds.
    fn hold_back_ms(&self) -> i64 {
        i64::from(self.stream_dvr.segment_s.max(1)) * 3000 + 10_000
    }

    /// The segments of `window` and the kind of manifest; `Err` is the answer.
    async fn segments(
        &self,
        window: Window,
    ) -> io::Result<Result<(ArchivePlaylistKind, Vec<SegmentMeta>, u64), Response>> {
        let now = now_ms();
        let (kind, mut metas, delay_s) = match window {
            Window::Vod { from_s, duration_s } => {
                if duration_s > i64::from(self.stream_dvr.max_clip_h) * 3600 {
                    return Ok(Err(plain(
                        StatusCode::BAD_REQUEST,
                        "the range is longer than max_clip_h\n",
                    )));
                }
                let from_ms = from_s * 1000;
                let metas = self
                    .reader
                    .segments_async(from_ms, from_ms + duration_s * 1000)
                    .await?;
                (ArchivePlaylistKind::Vod, metas, 0)
            }
            Window::Event { from_s } => {
                let from_ms = from_s * 1000;
                if from_ms < now - i64::from(self.stream_dvr.max_event_h) * 3_600_000 {
                    return Ok(Err(plain(
                        StatusCode::BAD_REQUEST,
                        "the start is older than max_event_h\n",
                    )));
                }
                let metas = self.reader.segments_async(from_ms, i64::MAX).await?;
                (ArchivePlaylistKind::Event, metas, 0)
            }
            Window::Sliding { delay_s } => {
                let end = now - delay_s * 1000;
                let lookback = i64::from(self.stream_dvr.segment_s.max(1))
                    * 3000
                    * (SLIDING_WINDOW as i64 + 1);
                let mut metas = self
                    .reader
                    .segments_async(end - lookback.max(60_000), end)
                    .await?;
                metas.retain(|m| m.start_ms <= end);
                let skip = metas.len().saturating_sub(SLIDING_WINDOW + 1);
                metas.drain(..skip);
                (
                    ArchivePlaylistKind::Sliding,
                    metas,
                    u64::try_from(delay_s).unwrap_or(0),
                )
            }
        };
        if kind != ArchivePlaylistKind::Vod
            && let Some(last) = metas.last().copied()
            && now - last.end_ms() < self.hold_back_ms()
            && self.reader.successor_async(last).await?.is_none()
        {
            // Its last audio frames come with the next segment: listed once that is here.
            metas.pop();
        }
        if kind == ArchivePlaylistKind::Sliding {
            let skip = metas.len().saturating_sub(SLIDING_WINDOW);
            metas.drain(..skip);
        }
        if metas.is_empty() {
            return Ok(Err(plain(
                StatusCode::NOT_FOUND,
                "nothing recorded in this range\n",
            )));
        }
        Ok(Ok((kind, metas, delay_s)))
    }

    async fn manifest(
        &self,
        window: Window,
        form: Form,
        drm: Option<Arc<Encryptor>>,
    ) -> io::Result<Response> {
        let (kind, metas, delay_s) = match self.segments(window).await? {
            Ok(v) => v,
            Err(r) => return Ok(r),
        };
        let remuxer = &self.dvr.remuxer;
        let probes = remuxer.probes(self.reader, &metas).await?;
        let mut unsupported_reason: Option<String> = None;
        let mut built: Vec<Built> = Vec::new();
        for (n, range) in plan_periods(&metas, &probes).into_iter().enumerate() {
            if let Some(reason) = &probes[range.start].unsupported {
                unsupported_reason = Some(reason.clone());
                continue;
            }
            let mut segs: Vec<SegmentMeta> = metas[range.clone()].to_vec();
            // A sliding window names the first period by the start of its run, so the period
            // (its id, start and init segment) stays the same while the window moves.
            let mut anchor = segs[0];
            if kind == ArchivePlaylistKind::Sliding && n == 0 {
                let run = self.reader.run_start_async(segs[0]).await?;
                if run.start_ms != segs[0].start_ms {
                    let theirs = remuxer.probes(self.reader, &[run]).await?;
                    if theirs
                        .first()
                        .is_some_and(|p| p.continues_with(&probes[range.start]))
                    {
                        anchor = run;
                    }
                }
            }
            let mut first = None;
            for _ in 0..ANCHOR_TRIES {
                let prot = Self::protection(drm.as_ref(), &anchor);
                match remuxer.segment(self.reader, anchor, prot).await {
                    Ok(s) => {
                        first = Some(s);
                        break;
                    }
                    Err(RemuxFailure::NotFound | RemuxFailure::Remux(RemuxError::NoMedia)) => {
                        // Left out; the next segment of the period starts it.
                        if anchor.start_ms == segs[0].start_ms {
                            segs.remove(0);
                        }
                        let Some(next) = segs.first() else { break };
                        anchor = *next;
                    }
                    Err(RemuxFailure::Remux(RemuxError::Unsupported(reason))) => {
                        unsupported_reason = Some(reason);
                        break;
                    }
                    Err(e @ RemuxFailure::Remux(RemuxError::KeyUnavailable(_))) => {
                        return Ok(failure(&e));
                    }
                    Err(RemuxFailure::Io(e)) => return Err(io::Error::other(e)),
                }
            }
            let Some(first) = first else { continue };
            let segments: Vec<Fmp4Segment> = segs
                .iter()
                .map(|m| Fmp4Segment {
                    start_ms: m.start_ms,
                    time_90k: segment_time(m.start_pts, m.start_ms),
                    duration_90k: m.duration_90k,
                    drm_period: drm.as_ref().map(|e| key_period(e, m.start_pts, m.start_ms)),
                })
                .collect();
            if let Some(enc) = &drm {
                // The keys of every listed key period (with a key provider: pinned now).
                let mut periods: Vec<u64> = segments.iter().filter_map(|s| s.drm_period).collect();
                periods.dedup();
                for p in periods {
                    if let Err(e) = enc.prepare(p) {
                        return Ok(failure(&RemuxFailure::Remux(RemuxError::KeyUnavailable(e))));
                    }
                }
            }
            built.push(Built {
                first,
                segments,
                anchor_ms: anchor.start_ms,
            });
        }
        if built.is_empty() {
            return Ok(match unsupported_reason {
                Some(reason) => unsupported(&reason),
                None => plain(StatusCode::NOT_FOUND, "nothing recorded in this range\n"),
            });
        }
        // `Period@start`: a closed range plays its periods back to back from 0 (gaps take no
        // time, as in the VOD playlist); a growing manifest places them at their wall-clock
        // time (the epoch is its availability start), never overlapping the one before.
        let mut starts = Vec::with_capacity(built.len());
        let mut end = 0.0f64;
        for b in &built {
            let duration: f64 = b
                .segments
                .iter()
                .map(|s| f64::from(s.duration_90k))
                .sum::<f64>()
                / 90_000.0;
            // The anchor of a sliding window's first period may lie before its first listed
            // segment: the period started there, this long before that segment.
            let lead = b.segments.first().map_or(0.0, |s| {
                s.time_90k.saturating_sub(b.first.start_90k) as f64 / 90_000.0
            });
            let start = if kind == ArchivePlaylistKind::Vod {
                end
            } else {
                (b.anchor_ms as f64 / 1000.0).max(end - lead)
            };
            starts.push(start);
            end = start + lead + duration;
        }
        let periods: Vec<Fmp4Period<'_>> = built
            .iter()
            .zip(&starts)
            .map(|(b, start)| Fmp4Period {
                first: &b.first,
                segments: &b.segments,
                start_s: *start,
            })
            .collect();
        let discontinuity_sequence = if kind == ArchivePlaylistKind::Sliding {
            self.reader
                .discontinuities_before_async(metas[0].start_ms)
                .await?
        } else {
            0
        };
        let depth_s = match window {
            Window::Event { from_s } => ((now_ms() - from_s * 1000) as f64 / 1000.0).max(1.0),
            _ => periods.iter().map(Fmp4Period::duration_s).sum(),
        };
        let suffix = self.client.uri_suffix();
        let m = Fmp4Manifest {
            kind,
            periods: &periods,
            uri_suffix: &suffix,
            media_sequence: metas[0].sequence,
            discontinuity_sequence,
            now: SystemTime::now(),
            delay_s,
            depth_s,
        };
        let (text, content_type, protocol) = match form {
            Form::Dash => (
                gammity_segment::mpd::render_archive(&m),
                MPD_TYPE,
                SessionProtocol::Dash,
            ),
            Form::Master => (
                render_fmp4_master(&m, &format!("{}.fmp4.m3u8", window.stem())),
                M3U8_TYPE,
                SessionProtocol::Hls,
            ),
            Form::Media(track) => match render_fmp4_media(&m, &track_name(track)) {
                Some(text) => (text, M3U8_TYPE, SessionProtocol::Hls),
                None => return Ok(plain(StatusCode::NOT_FOUND, "no such track\n")),
            },
        };
        let len = text.len();
        if !self.peer {
            let sessions = self.dvr.sessions_for(
                self.state.registry.sessions(),
                &self.stream.id,
                self.stream_dvr,
                protocol,
            );
            let Some(session) = sessions.touch(self.client.clone()) else {
                return Ok(plain(StatusCode::FORBIDDEN, "session closed\n"));
            };
            if !self.head {
                sessions.sent(&session, len);
            }
        }
        let mut r = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(text)
        });
        let h = r.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        Ok(r)
    }

    async fn track_file(
        &self,
        track: u8,
        start_ms: i64,
        init: bool,
        drm: Option<Arc<Encryptor>>,
    ) -> io::Result<Response> {
        let Some(meta) = self.reader.segment_at_async(start_ms).await? else {
            return Ok(plain(StatusCode::NOT_FOUND, "no such segment\n"));
        };
        let prot = Self::protection(drm.as_ref(), &meta);
        let (seg, tail) = match self
            .dvr
            .remuxer
            .segment_with_tail(self.reader, meta, prot)
            .await
        {
            Ok(v) => v,
            Err(RemuxFailure::Io(e)) => return Err(io::Error::other(e)),
            Err(e) => return Ok(failure(&e)),
        };
        let name = track_name(track);
        let Some((i, t)) = seg.period.track_named(&name) else {
            return Ok(plain(StatusCode::NOT_FOUND, "no such track\n"));
        };
        let body = if init {
            t.init.clone()
        } else {
            match seg.fragments.get(i) {
                Some(f) => f.data.clone(),
                None => return Ok(plain(StatusCode::NOT_FOUND, "no such track\n")),
            }
        };
        if !self.peer {
            // The viewer's HLS session when it plays HLS-fMP4, else its DASH session.
            let hls = self.dvr.sessions_of(
                self.state.registry.sessions(),
                &self.stream.id,
                self.stream_dvr,
            );
            let counted = match hls.touch_existing(&self.client) {
                KnownClient::Live(session) => Some((hls, session)),
                KnownClient::Closed => {
                    return Ok(plain(StatusCode::FORBIDDEN, "session closed\n"));
                }
                KnownClient::Unknown => {
                    let dash = self.dvr.sessions_for(
                        self.state.registry.sessions(),
                        &self.stream.id,
                        self.stream_dvr,
                        SessionProtocol::Dash,
                    );
                    match dash.touch(self.client.clone()) {
                        Some(session) => Some((dash, session)),
                        None => return Ok(plain(StatusCode::FORBIDDEN, "session closed\n")),
                    }
                }
            };
            if !self.head
                && let Some((sessions, session)) = counted
            {
                sessions.sent(&session, body.len());
            }
        }
        // Never changes once the next segment finished it (or nothing follows it any more).
        let stable = tail || now_ms() - meta.end_ms() >= self.hold_back_ms();
        let len = body.len();
        let mut r = Response::new(if self.head {
            Body::empty()
        } else {
            Body::from(body)
        });
        let h = r.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(if t.kind == TrackKind::Video {
                "video/mp4"
            } else {
                "audio/mp4"
            }),
        );
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(if stable { SEGMENT_CACHE } else { "no-cache" }),
        );
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        Ok(r)
    }
}
