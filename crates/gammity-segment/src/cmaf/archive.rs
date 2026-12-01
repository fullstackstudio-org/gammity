//! Stateless remux of archived TS segments to CMAF (AD-68): DASH and HLS-fMP4 catch-up and the
//! MP4 export remux one recorded segment at a time, with nothing kept between requests.
//!
//! **Timeline.** Every archived segment is placed on one timeline that needs nothing but the
//! segment's own index record: [`archive_time`] maps a 33-bit PTS to the 90 kHz value that is
//! congruent with it modulo 2^33 and nearest to the segment's wall-clock start (Unix
//! milliseconds times 90). Within a run of the source the PTS is continuous, so consecutive
//! segments land back to back exactly as their timestamps say; the value only depends on the
//! segment, so the same segment gives the same `tfdt` on every node and for every request. A
//! jump of the timestamps (or, very rarely, a wall clock that crosses the half-way point of the
//! 33-bit clock against the PTS) shows as a break of this timeline, and the manifests start a
//! new period there.
//!
//! **One segment.** [`remux_segment`] runs the [`Packager`]'s demux and sample timing over the
//! segment's bytes: one media segment per track (`styp` + `moof` + `mdat`), the init segment
//! of every track, the period description. An audio PES that starts in the segment and runs
//! over its end is finished from the first packets of the next segment when it is given (the
//! cutter cuts before a video PES, so audio PES straddle the cut); those packets are left out
//! of the next segment's own remux, which starts its audio at its first PES start. Video is
//! always complete. Without the next segment (the live edge, or a break after it) the last
//! audio PES is dropped, so the catch-up manifests only list a segment once its successor is
//! recorded.
//!
//! **Probes.** [`probe`] reads the decoder configuration from the first bytes of a segment
//! (PAT, PMT and the parameter sets at its start), for the manifests to start a period where
//! the configuration changes without a flagged discontinuity.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;

use super::boxes::{SampleEntry, init_segment_protected};
use super::encrypt::{Encryptor, KeyMissing, SharedEncryptor};
use super::{
    CmafSegment, MAX_AUDIO_TRACKS, Packager, PackagerConfig, Period, TrackFragment, TrackInfo,
    TrackKind, WRAP, rescale, wrap_delta,
};
use crate::cutter::PTS_HZ;

/// Most tracks of an archived segment: the video track and the audio tracks.
pub const MAX_TRACKS: usize = 1 + MAX_AUDIO_TRACKS;

/// The index of a track name in archive paths: `video` is 0, `audio{n}` is `n + 1`.
#[must_use]
pub fn track_index(name: &str) -> Option<u8> {
    if name == "video" {
        return Some(0);
    }
    let n = name.strip_prefix("audio")?;
    if n.len() != 1 {
        return None;
    }
    let n = n.parse::<u8>().ok()?;
    (usize::from(n) < MAX_AUDIO_TRACKS).then_some(n + 1)
}

/// The track name of an index of [`track_index`].
#[must_use]
pub fn track_name(index: u8) -> String {
    match index {
        0 => "video".to_owned(),
        n => format!("audio{}", n - 1),
    }
}

/// The place of `pts` on the archive timeline (90 kHz) for a segment that started at
/// `start_ms` (Unix milliseconds): the value congruent with `pts` modulo 2^33 that is
/// nearest to `start_ms * 90`. See the module documentation.
#[must_use]
pub fn archive_time(pts: u64, start_ms: i64) -> u64 {
    let wall = u64::try_from(start_ms.max(0))
        .unwrap_or(0)
        .saturating_mul(90);
    let d = wrap_delta(pts % WRAP, wall % WRAP);
    u64::try_from(i64::try_from(wall).unwrap_or(i64::MAX).saturating_add(d)).unwrap_or(0)
}

/// The start of a recorded segment on the archive timeline: [`archive_time`] of its first
/// PTS, or its wall-clock start (times 90) when its index has no PTS (the remux then places
/// its first picture there).
#[must_use]
pub fn segment_time(start_pts: Option<u64>, start_ms: i64) -> u64 {
    match start_pts {
        Some(pts) => archive_time(pts, start_ms),
        None => u64::try_from(start_ms.max(0))
            .unwrap_or(0)
            .saturating_mul(90),
    }
}

/// The key period of the common encryption of a recorded segment (AD-67): keys of a key
/// provider follow the wall clock (the segment's start in UTC seconds, as the live output
/// that recorded it used), static keys the archive timeline.
#[must_use]
pub fn key_period(enc: &Encryptor, start_pts: Option<u64>, start_ms: i64) -> u64 {
    if enc.has_source() {
        enc.wall_key_period(u64::try_from(start_ms.div_euclid(1000)).unwrap_or(0))
    } else {
        enc.key_period(segment_time(start_pts, start_ms))
    }
}

/// One recorded segment to remux.
#[derive(Debug, Clone, Copy)]
pub struct SegmentInput<'a> {
    /// The segment's TS (PAT and PMT first).
    pub data: &'a [u8],
    /// The first bytes of the next segment when it directly follows (no discontinuity, no
    /// gap): the end of the audio PES that straddle the cut.
    pub next: Option<&'a [u8]>,
    /// Archive sequence number (the `mfhd` sequence number, low 32 bits).
    pub sequence: u64,
    /// Wall-clock start, Unix ms.
    pub start_ms: i64,
    /// PTS of the first frame, from the index.
    pub start_pts: Option<u64>,
    /// Duration on the 90 kHz clock, from the index.
    pub duration_90k: u64,
    /// The segment starts with a keyframe.
    pub keyframe: bool,
}

/// Common encryption of a remux (AD-67).
#[derive(Debug, Clone)]
pub struct Protection {
    /// The encryptor (one per stream and DRM setting, so init segments and fragments agree;
    /// `cenc` needs one [`Encryptor::with_derived_ivs`]).
    pub encryptor: Arc<Encryptor>,
    /// The key period of the segment.
    pub period: u64,
    /// What the `cenc` IVs of the archive of this stream and output are derived from
    /// ([`iv_salt`]).
    pub salt: [u8; 32],
}

/// The salt of the `cenc` IVs of the archive of stream `stream` encrypted with the `drm` of
/// its output `output`: two streams (or outputs) that share a key never share an IV.
#[must_use]
pub fn iv_salt(stream: &str, output: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"gammity archive cenc iv salt\0");
    h.update(stream.as_bytes());
    h.update([0]);
    h.update(output.as_bytes());
    h.finalize().into()
}

/// The 16-byte `cenc` IV of sample `index` of track `track` of the segment that started at
/// `start_ms`: SHA-256 over the salt, these, and the sample's clear bytes, its last four bytes
/// zero (the block counter). Two samples with different content never share an IV, whatever
/// node remuxed them (packet loss, a tail or not); the same sample always gets the same one.
#[must_use]
pub fn sample_iv(
    salt: &[u8; 32],
    start_ms: i64,
    track: &str,
    index: usize,
    clear: &[u8],
) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(salt);
    h.update(start_ms.to_be_bytes());
    h.update(track.as_bytes());
    h.update([0]);
    h.update((index as u64).to_be_bytes());
    h.update(clear);
    let d = h.finalize();
    let mut iv = [0u8; 16];
    iv[..12].copy_from_slice(&d[..12]);
    iv
}

/// Why a segment could not be remuxed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemuxError {
    /// The program cannot be remuxed to CMAF (MPEG-2 video and the like).
    #[error("unsupported codec: {0}")]
    Unsupported(String),
    /// The segment holds no sample that could be remuxed.
    #[error("the segment holds no media that can be remuxed")]
    NoMedia,
    /// The DRM key of the segment's key period is not available (fail closed).
    #[error("{}", .0.reason)]
    KeyUnavailable(KeyMissing),
}

/// Remuxes one recorded segment; see the module documentation. The result's period has the
/// id `start_ms`, starts at [`segment_time`] and names its tracks by their logical names
/// (`video`, `audio0`, ...), which are also their keys; its fragments have `tfdt` on the
/// archive timeline.
///
/// # Errors
///
/// See [`RemuxError`].
pub fn remux_segment(
    input: &SegmentInput<'_>,
    protection: Option<&Protection>,
) -> Result<CmafSegment, RemuxError> {
    let mut p = Packager::new(PackagerConfig {
        target: Duration::from_millis(input.duration_90k / 90),
    });
    if let Some(prot) = protection {
        if prot.encryptor.scheme() == super::encrypt::Scheme::Cenc
            && !prot.encryptor.has_derived_ivs()
        {
            // Counter IVs could repeat between remuxes: never encrypt the archive with them.
            return Err(RemuxError::KeyUnavailable(KeyMissing::failed(
                "the archive needs an encryptor with derived IVs",
            )));
        }
        p.drm = Some(Arc::clone(&prot.encryptor));
    }
    p.feed(&[input.data], false);
    if let Some(reason) = &p.unsupported {
        return Err(RemuxError::Unsupported(reason.clone()));
    }
    finish_audio(&mut p, input.next);
    let Some((ready, anchor)) = p.ready_tracks() else {
        return Err(RemuxError::NoMedia);
    };
    let at = segment_time(input.start_pts, input.start_ms);
    let origin = input
        .start_pts
        .unwrap_or_else(|| p.tracks[anchor].samples[0].pts);
    p.clock
        .rebase(origin, i64::try_from(at).unwrap_or(i64::MAX));
    p.rebase = false;
    p.segment_90k = i64::try_from(input.duration_90k).unwrap_or(0);
    let (entries, _) = p.period_entries(&ready, true);
    let drm_period = protection.map(|prot| prot.period);
    if let Some(prot) = protection {
        prot.encryptor
            .prepare(prot.period)
            .map_err(RemuxError::KeyUnavailable)?;
    }
    let mut runs = Vec::with_capacity(entries.len());
    for &(i, _) in &entries {
        let samples = std::mem::take(&mut p.tracks[i].samples);
        let run = if p.tracks[i].kind() == TrackKind::Video {
            p.video_run(i, samples, p.segment_90k, input.keyframe)
        } else {
            p.audio_run(i, samples)
        };
        runs.push((i, run));
    }
    let sequence = input.sequence as u32;
    let fragments: Vec<TrackFragment> = runs
        .into_iter()
        .map(|(i, mut run)| {
            let video = p.tracks[i].kind() == TrackKind::Video;
            let protection =
                protection.and_then(|prot| protect(&mut p, i, &mut run, prot, input.start_ms));
            run.fragment(sequence, video, protection.as_ref())
        })
        .collect();
    let tracks = entries
        .iter()
        .map(|(i, entry)| {
            let t = &p.tracks[*i];
            let timescale = t.timescale();
            let protection = drm_period.and_then(|period| {
                p.drm
                    .as_ref()
                    .and_then(|e| e.init_protection(t.codec(), period))
            });
            TrackInfo {
                name: t.name.clone(),
                key: t.name.clone(),
                kind: t.kind(),
                pid: t.pid,
                codecs: entry.codecs(),
                timescale,
                language: t.language.clone(),
                entry: entry.clone(),
                frame_duration: u32::try_from(t.frame_90k).unwrap_or(0),
                init: Bytes::from(init_segment_protected(
                    entry,
                    timescale,
                    t.language.as_deref(),
                    protection.as_ref(),
                )),
            }
        })
        .collect();
    let period = Arc::new(Period {
        id: u64::try_from(input.start_ms.max(0)).unwrap_or(0),
        ordinal: 0,
        start_90k: at,
        tracks,
        drm: p.drm.clone().map(SharedEncryptor),
    });
    Ok(CmafSegment {
        sequence: input.sequence,
        period,
        fragments,
        start_90k: at,
        duration_90k: input.duration_90k,
        availability_start: UNIX_EPOCH,
        key_period: None,
        key_uri: None,
        drm_period,
    })
}

/// Encrypts the samples of `run` (track `i`) with 16-byte IVs from [`sample_iv`]; the clear
/// samples are zeroed and nothing is protected when the key is unknown (it was prepared).
fn protect(
    p: &mut Packager,
    i: usize,
    run: &mut super::Run,
    prot: &Protection,
    start_ms: i64,
) -> Option<super::boxes::FragmentProtection> {
    let t = &mut p.tracks[i];
    let codec = t.codec();
    let params = t.slice_params();
    let name = t.name.clone();
    let mut data: Vec<Vec<u8>> = run
        .samples
        .iter_mut()
        .map(|s| std::mem::take(&mut s.data))
        .collect();
    let mut iv_of =
        |index: usize, clear: &[u8]| sample_iv(&prot.salt, start_ms, &name, index, clear);
    let protection = prot.encryptor.protect_derived(
        prot.period,
        codec,
        &mut data,
        &mut iv_of,
        params.as_deref(),
    );
    if protection.is_none() {
        for d in &mut data {
            d.fill(0);
        }
    }
    for (s, d) in run.samples.iter_mut().zip(data) {
        s.data = d;
    }
    protection
}

/// Completes the audio PES in progress at the end of a segment from the continuation packets
/// at the start of `next` (up to each audio PID's next PES start), then flushes them.
fn finish_audio(p: &mut Packager, next: Option<&[u8]>) {
    let audio: Vec<u16> = p
        .tracks
        .iter()
        .filter(|t| t.kind() == TrackKind::Audio)
        .map(|t| t.pid)
        .collect();
    if let Some(next) = next {
        let mut open = audio.clone();
        for raw in next.as_chunks::<TS_PACKET_SIZE>().0 {
            if open.is_empty() {
                break;
            }
            if raw[0] != 0x47 {
                continue;
            }
            let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
            if !open.contains(&pid) {
                continue;
            }
            if raw[1] & 0x40 != 0 {
                // The next PES starts: it belongs to the next segment.
                open.retain(|x| *x != pid);
                continue;
            }
            p.demux.push(raw, &mut p.pes);
            p.route();
        }
    }
    for pid in audio {
        p.demux.flush(pid, &mut p.pes);
        p.route();
    }
}

/// One track as [`probe`] saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeTrack {
    /// Logical name (`video`, `audio0`, ...).
    pub name: String,
    /// The PID.
    pub pid: u16,
    /// The decoder configuration, when the probed bytes held it.
    pub entry: Option<SampleEntry>,
}

/// The decoder configuration of a segment, read from its first bytes ([`probe`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Probe {
    /// Why the program cannot be remuxed, if it cannot.
    pub unsupported: Option<String>,
    /// The tracks the remux would make, in order.
    pub tracks: Vec<ProbeTrack>,
}

impl Probe {
    /// Whether a segment with `next` can continue a period of a segment with this
    /// configuration: the same tracks (names, PIDs, codecs) and the same decoder
    /// configuration where both probes saw one.
    #[must_use]
    pub fn continues_with(&self, next: &Probe) -> bool {
        self.unsupported == next.unsupported
            && self.tracks.len() == next.tracks.len()
            && self.tracks.iter().zip(&next.tracks).all(|(a, b)| {
                a.name == b.name
                    && a.pid == b.pid
                    // A configuration the probed bytes did not hold (an audio frame further
                    // in) continues: the PMT already says the codec is the same.
                    && match (&a.entry, &b.entry) {
                        (Some(x), Some(y)) => x == y,
                        _ => true,
                    }
            })
    }

    /// Approximate memory held.
    #[must_use]
    pub fn memory(&self) -> usize {
        64 + self.tracks.len() * 192
    }
}

/// Reads the decoder configuration from `prefix`, the first bytes of a segment (whole TS
/// packets; 64 KiB hold the PSI and the parameter sets at the segment's start, and the first
/// audio frames in any usual multiplex).
#[must_use]
pub fn probe(prefix: &[u8]) -> Probe {
    let mut p = Packager::new(PackagerConfig {
        target: Duration::from_secs(1),
    });
    p.feed(&[prefix], false);
    finish_audio(&mut p, None);
    Probe {
        unsupported: p.unsupported.clone(),
        tracks: p
            .tracks
            .iter()
            .map(|t| ProbeTrack {
                name: t.name.clone(),
                pid: t.pid,
                entry: t.entry(),
            })
            .collect(),
    }
}

/// The duration of a track fragment in milliseconds.
#[must_use]
pub fn fragment_ms(t: &TrackInfo, f: &TrackFragment) -> u64 {
    rescale(f.duration, t.timescale.max(1), 1000)
}

/// [`segment_time`] in the timescale of a track.
#[must_use]
pub fn time_in(t_90k: u64, timescale: u32) -> u64 {
    rescale(t_90k, PTS_HZ as u32, timescale)
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
