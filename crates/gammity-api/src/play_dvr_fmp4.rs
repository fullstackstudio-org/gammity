//! The fMP4 forms of the archive routes (AD-68, task 16.2): DASH and HLS-fMP4 catch-up.
//!
//! | File | Answer |
//! | --- | --- |
//! | `index-{from}-{duration}.mpd`, `archive-{from}-{duration}.mpd` | static MPD of `[from, from + duration)` |
//! | `index-{from}-now.mpd`, `timeshift_abs-{from}.mpd` | dynamic MPD from `from` to the live edge |
//! | `timeshift_rel-{seconds}.mpd` | dynamic MPD of a window of 5 segments ending `seconds` before now |
//! | the HLS names with `.fmp4.m3u8` (or `.m3u8?container=fmp4`) | HLS-fMP4 multivariant playlist |
//! | `{track}.hls/{name}.fmp4.m3u8` | HLS-fMP4 media playlist of a track (`video`, `audio0`, ...) |
//! | `{track}/init-{from_ms}.mp4`, `{track}.hls/init-{from_ms}.mp4` | init segment of a track (DASH, HLS-fMP4), as the segment starting at `from_ms` describes it |
//! | `{track}/{start_ms}.m4s`, `{track}.hls/{start_ms}.m4s` | one archived segment of a track as an fMP4 fragment (DASH, HLS-fMP4) |
//!
//! Manifests are made from the index (no remux) plus the decoder configuration probed from
//! the first bytes of each segment (cached) and one remux per period (its first segment: track
//! list, codecs, init segments); see [`gammity_dvr::remux`]. A period starts at a
//! discontinuity, after a gap, where the archive timeline breaks and where the decoder
//! configuration changes. Init segments and fragments are remuxed per request (cached, the
//! same bytes on every node). The growing manifests list a segment once the next one is
//! recorded (or once it is older than the hold-back), so a listed fragment never changes.
//!
//! **Access.** The DASH forms (the manifest, `{track}/...`) are admitted with protocol `dash`
//! and count into a DASH session; the HLS-fMP4 forms (the playlists, `{track}.hls/...`) with
//! `hls` into an HLS session. The two forms have track directories of their own because their
//! fragments can differ (another DRM scheme).
//!
//! **Protection.** The DASH forms are encrypted with the `drm` of the stream's `dash` output,
//! the HLS-fMP4 forms with that of its `hls` output with `container: "fmp4"` (provider,
//! scheme, systems, rotation; key periods from the segment's wall-clock start for key
//! providers, from the archive timeline for static keys), each with an encryptor of its own:
//! a constant IV derived from the stream and the output (`cbcs`), 16-byte IVs derived from the
//! salt of the stream and output and every sample's content (`cenc`), exact keys of past key
//! periods from a source of its own (pending: 503 with `Retry-After`; refused: the key period
//! is left out, never served with another key). A form without a matching DRM output of a
//! stream that has one is refused (403 `drm_protected`) unless `dvr.allow_clear`; with only
//! `streams[].dvr.encryption` (AES-128 for the TS forms) the fMP4 forms are refused: what is
//! protected as TS is never served clear as fMP4. In peer mode nothing is encrypted (the peer
//! protects or refuses itself).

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
use gammity_output::SegmentClient;
use gammity_segment::archive_playlist::{
    ArchivePlaylistKind, Fmp4Manifest, Fmp4Period, Fmp4PeriodInfo, Fmp4Segment, render_fmp4_master,
    render_fmp4_media,
};
use gammity_segment::cmaf::TrackKind;
use gammity_segment::cmaf::archive::{
    Protection, RemuxError, iv_salt, key_period, segment_time, track_name,
};
use gammity_segment::cmaf::encrypt::Encryptor;

use super::{
    DvrFile, DvrPlay, PlayState, SEGMENT_CACHE, SLIDING_WINDOW, Window, lock, now_ms, plain,
};

/// Tries at the start of a period to find a segment that remuxes (the others are left out).
const ANCHOR_TRIES: usize = 3;
/// Most periods in one manifest: a closed range with more is refused (413), a growing one
/// keeps the newest.
pub(super) const MAX_PERIODS: usize = 64;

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

/// The output of `stream` whose `drm` the fMP4 forms of its archive use: the first `dash`
/// output with `drm` for the DASH forms (`hls` false), the first `hls` output with
/// `container: "fmp4"` and `drm` for the HLS-fMP4 forms.
fn drm_output(stream: &Stream, hls: bool) -> Option<(&str, &OutputDrm)> {
    stream.outputs.iter().find_map(|o| match o {
        Output::Dash(d) if !hls => d.drm.as_ref().map(|drm| (d.id.as_str(), drm)),
        Output::Hls(h) if hls && h.container == HlsContainer::Fmp4 => {
            h.drm.as_ref().map(|drm| (h.id.as_str(), drm))
        }
        _ => None,
    })
}

/// Whether an output of `stream` encrypts with `drm` (AD-67).
pub(super) fn has_drm_output(stream: &Stream) -> bool {
    stream.outputs.iter().any(|o| match o {
        Output::Dash(d) => d.drm.is_some(),
        Output::Hls(h) => h.drm.is_some(),
        _ => false,
    })
}

/// The answer for a clear form of the archive of a stream with a DRM output.
pub(super) fn drm_protected() -> Response {
    plain(
        StatusCode::FORBIDDEN,
        "drm_protected: an output of this stream is encrypted with DRM, so its archive is not served in the clear (see streams[].dvr.allow_clear)\n",
    )
}

impl DvrPlay {
    /// The encryptor of the fMP4 forms of `stream` for the `drm` of its output `output`, made
    /// once per setting (and key generation of the provider).
    fn fmp4_encryptor(
        &self,
        state: &PlayState,
        stream: &str,
        hls: bool,
        output: &str,
        cfg: &OutputDrm,
    ) -> Result<Arc<Encryptor>, String> {
        let slot = format!("{stream}|{}", if hls { "hls" } else { "dash" });
        let registry = state.registry.drm();
        let mut h = DefaultHasher::new();
        output.hash(&mut h);
        format!("{cfg:?}").hash(&mut h);
        registry.generation(&cfg.provider).hash(&mut h);
        let fingerprint = h.finish();
        if let Some((f, enc)) = lock(&self.drm).get(&slot)
            && *f == fingerprint
        {
            return Ok(Arc::clone(enc));
        }
        let enc = registry.archive_encryptor(cfg, stream, output)?;
        lock(&self.drm).insert(slot, (fingerprint, Arc::clone(&enc)));
        Ok(enc)
    }
}

/// Whether the local config makes the fMP4 forms of `stream` encrypted or refused: a relayed
/// (clear) answer must never stand in for them.
pub(super) fn protected(stream: &Stream, stream_dvr: &StreamDvr) -> bool {
    has_drm_output(stream) || stream_dvr.encryption.is_some()
}

/// The encryption of the fMP4 forms of one kind.
#[derive(Clone)]
struct Drm {
    encryptor: Arc<Encryptor>,
    salt: [u8; 32],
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
    first: Arc<Fmp4PeriodInfo>,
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
        RemuxFailure::Remux(RemuxError::KeyUnavailable(k)) => key_missing(k),
        RemuxFailure::Io(_) => plain(StatusCode::INTERNAL_SERVER_ERROR, "archive read failed\n"),
    }
}

/// A missing DRM key: pending (503, retry) or refused by the provider (404: never another key).
fn key_missing(k: &gammity_segment::cmaf::encrypt::KeyMissing) -> Response {
    if k.pending {
        let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "DRM keys unavailable\n");
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
        r
    } else {
        plain(
            StatusCode::NOT_FOUND,
            "the DRM key of this period is not available\n",
        )
    }
}

impl Fmp4Request<'_> {
    pub(super) async fn serve(self, file: DvrFile) -> io::Result<Response> {
        let hls = matches!(
            file,
            DvrFile::Fmp4Master(_)
                | DvrFile::Fmp4Media { .. }
                | DvrFile::Init { hls: true, .. }
                | DvrFile::Fragment { hls: true, .. }
        );
        let drm = match self.drm(hls) {
            Ok(d) => d,
            Err(r) => return Ok(*r),
        };
        match file {
            DvrFile::Dash(window) => self.manifest(window, Form::Dash, drm).await,
            DvrFile::Fmp4Master(window) => self.manifest(window, Form::Master, drm).await,
            DvrFile::Fmp4Media { track, window } => {
                self.manifest(window, Form::Media(track), drm).await
            }
            DvrFile::Init {
                track,
                hls,
                from_ms,
            } => self.track_file(track, hls, from_ms, true, drm).await,
            DvrFile::Fragment {
                track,
                hls,
                start_ms,
            } => self.track_file(track, hls, start_ms, false, drm).await,
            _ => Ok(plain(StatusCode::NOT_FOUND, "no such file\n")),
        }
    }

    /// The protection of the DASH (`hls` false) or HLS-fMP4 forms (see the module
    /// documentation); `Err` is the answer for a request that may not be served.
    fn drm(&self, hls: bool) -> Result<Option<Drm>, Box<Response>> {
        if self.peer {
            return Ok(None);
        }
        match drm_output(self.stream, hls) {
            Some((output, cfg)) => self
                .dvr
                .fmp4_encryptor(self.state, &self.stream.id, hls, output, cfg)
                .map(|encryptor| {
                    Some(Drm {
                        encryptor,
                        salt: iv_salt(&self.stream.id, output),
                    })
                })
                .map_err(|e| {
                    tracing::warn!(stream = %self.stream.id, error = %e, "the DRM of the fMP4 catch-up is unavailable");
                    let mut r = plain(StatusCode::SERVICE_UNAVAILABLE, "DRM keys unavailable\n");
                    r.headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                    Box::new(r)
                }),
            None if has_drm_output(self.stream) && !self.stream_dvr.allow_clear => {
                Err(Box::new(drm_protected()))
            }
            None if self.stream_dvr.encryption.is_some() => Err(Box::new(plain(
                StatusCode::FORBIDDEN,
                "the archive is encrypted with AES-128: its DASH and HLS-fMP4 forms need drm on a dash or hls (fmp4) output of the stream\n",
            ))),
            None => Ok(None),
        }
    }

    fn protection(drm: Option<&Drm>, meta: &SegmentMeta) -> Option<Protection> {
        drm.map(|d| Protection {
            encryptor: Arc::clone(&d.encryptor),
            period: key_period(&d.encryptor, meta.start_pts, meta.start_ms),
            salt: d.salt,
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

    async fn manifest(&self, window: Window, form: Form, drm: Option<Drm>) -> io::Result<Response> {
        let (kind, mut metas, delay_s) = match self.segments(window).await? {
            Ok(v) => v,
            Err(r) => return Ok(r),
        };
        let remuxer = &self.dvr.remuxer;
        let mut probes = remuxer.probes(self.reader, &metas).await?;
        let mut ranges = plan_periods(&metas, &probes);
        if ranges.len() > MAX_PERIODS {
            if kind == ArchivePlaylistKind::Vod {
                return Ok(plain(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "the range has more than 64 periods (breaks in the recording); ask for shorter ranges\n",
                ));
            }
            // A growing manifest keeps the newest periods.
            let cut = ranges[ranges.len() - MAX_PERIODS].start;
            metas.drain(..cut);
            probes.drain(..cut);
            ranges = plan_periods(&metas, &probes);
        }
        let mut unsupported_reason: Option<String> = None;
        let mut built: Vec<Built> = Vec::new();
        for (n, range) in ranges.into_iter().enumerate() {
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
                match remuxer.period_info(self.reader, anchor, prot).await {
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
                    Err(RemuxFailure::Remux(RemuxError::KeyUnavailable(k))) => {
                        if k.pending {
                            return Ok(key_missing(&k));
                        }
                        // The provider has no key for this period's start: left out.
                        break;
                    }
                    Err(RemuxFailure::Io(e)) => return Err(io::Error::other(e)),
                }
            }
            let Some(first) = first else { continue };
            let mut segments: Vec<Fmp4Segment> = segs
                .iter()
                .map(|m| Fmp4Segment {
                    start_ms: m.start_ms,
                    time_90k: segment_time(m.start_pts, m.start_ms),
                    duration_90k: m.duration_90k,
                    drm_period: drm
                        .as_ref()
                        .map(|d| key_period(&d.encryptor, m.start_pts, m.start_ms)),
                })
                .collect();
            if let Some(d) = &drm {
                // The keys of every listed key period (with a key provider: fetched now). A
                // period the provider has no key for is left out, never served with another.
                let mut periods: Vec<u64> = segments.iter().filter_map(|s| s.drm_period).collect();
                periods.dedup();
                let mut refused = Vec::new();
                for p in periods {
                    match d.encryptor.prepare(p) {
                        Ok(()) => {}
                        Err(k) if k.pending => return Ok(key_missing(&k)),
                        Err(_) => refused.push(p),
                    }
                }
                segments.retain(|s| s.drm_period.is_none_or(|p| !refused.contains(&p)));
                if segments.is_empty() {
                    continue;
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
        hls: bool,
        start_ms: i64,
        init: bool,
        drm: Option<Drm>,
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
            // The session of the form: HLS for the `.hls` directories, else DASH.
            let sessions = self.dvr.sessions_for(
                self.state.registry.sessions(),
                &self.stream.id,
                self.stream_dvr,
                if hls {
                    SessionProtocol::Hls
                } else {
                    SessionProtocol::Dash
                },
            );
            let Some(session) = sessions.touch(self.client.clone()) else {
                return Ok(plain(StatusCode::FORBIDDEN, "session closed\n"));
            };
            if !self.head {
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
