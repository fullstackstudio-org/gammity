//! HLS media playlists for the segments of a [`SegmentStore`](crate::SegmentStore).
//!
//! A live playlist (no `EXT-X-ENDLIST`) in protocol version 3:
//!
//! ```text
//! #EXTM3U
//! #EXT-X-VERSION:3
//! #EXT-X-TARGETDURATION:4
//! #EXT-X-MEDIA-SEQUENCE:1764300000
//! #EXT-X-DISCONTINUITY-SEQUENCE:0
//! #EXTINF:4.000,
//! 1764300000.ts
//! #EXT-X-DISCONTINUITY
//! #EXTINF:3.960,
//! 1764300001.ts
//! ```
//!
//! Segment URIs are relative (`{sequence}.ts`), so the playlist works behind any path
//! prefix; a query string (a token) can be appended to every URI.
//!
//! Segments encrypted with AES-128 (AD-25) get `#EXT-X-KEY:METHOD=AES-128,URI="key/{period}.key"`
//! (plus the URI suffix) before the first listed segment and before every segment whose
//! key period differs from the previous one. There is no `IV` attribute: the IV is the
//! media sequence number (RFC 8216). In an fMP4 media playlist the init segments stay
//! clear: a later `#EXT-X-MAP` is preceded by `#EXT-X-KEY:METHOD=NONE` and followed by the
//! key tag again. Should a listed segment's sequence number differ from the one the
//! playlist implies (a skipped number), its key tag carries the IV explicitly.
//!
//! Low-latency HLS (AD-28, [`render_low_latency`]) uses protocol version 9: the parts of the
//! newest segments (`EXT-X-PART`, `{sequence}.{part}.ts`), a preload hint for the next part,
//! `EXT-X-SERVER-CONTROL` with `CAN-BLOCK-RELOAD=YES` and `PART-HOLD-BACK`, and
//! `EXT-X-PROGRAM-DATE-TIME`:
//!
//! ```text
//! #EXTM3U
//! #EXT-X-VERSION:9
//! #EXT-X-TARGETDURATION:2
//! #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.560
//! #EXT-X-PART-INF:PART-TARGET=0.520
//! #EXT-X-MEDIA-SEQUENCE:1764300000
//! #EXT-X-DISCONTINUITY-SEQUENCE:0
//! #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:00.000Z
//! #EXT-X-PART:DURATION=0.520,URI="1764300000.0.ts",INDEPENDENT=YES
//! #EXT-X-PART:DURATION=0.520,URI="1764300000.1.ts"
//! ...
//! #EXTINF:2.000,
//! 1764300000.ts
//! #EXT-X-PART:DURATION=0.520,URI="1764300001.0.ts",INDEPENDENT=YES
//! #EXT-X-PRELOAD-HINT:TYPE=PART,URI="1764300001.1.ts"
//! ```

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::SystemTime;

use crate::cmaf::{CmafChunk, CmafPartWindow, CmafSegment, TrackKind};
use crate::cutter::PTS_HZ;
use crate::mpd::xs_datetime;
use crate::store::{PartWindow, SegmentParts, StoredSegment};
use crate::subtitles::{SubtitleSegment, SubtitleTrack};

/// Duration in whole milliseconds, rounded to nearest (what `#EXTINF` shows).
fn millis(duration_90k: u64) -> u64 {
    (duration_90k * 1000 + PTS_HZ / 2) / PTS_HZ
}

/// The `EXT-X-TARGETDURATION` for these segments: the longest `#EXTINF`, rounded up to whole
/// seconds (at least 1).
#[must_use]
pub fn target_duration(segments: &[Arc<StoredSegment>]) -> u64 {
    segments
        .iter()
        .map(|s| millis(s.segment.duration_90k).div_ceil(1000))
        .max()
        .unwrap_or(1)
        .max(1)
}

/// The URI of a segment, relative to the playlist.
#[must_use]
pub fn segment_uri(sequence: u64) -> String {
    format!("{sequence}.ts")
}

/// The URI of the key of `period`, relative to the playlist (`key/{period}.key`).
#[must_use]
pub fn key_uri(period: u64) -> String {
    format!("key/{period}.key")
}

/// The `#EXT-X-KEY` line of `period` (with an explicit IV when `iv` is set). `external` is
/// the key URI of an external key server (`encryption.keyserver`): written as it is, without
/// the client's query (the token is gammity's, not the key server's).
fn key_line(
    out: &mut String,
    period: u64,
    iv: Option<u64>,
    uri_suffix: &str,
    external: Option<&str>,
) {
    match external {
        Some(uri) => {
            let _ = write!(out, "#EXT-X-KEY:METHOD=AES-128,URI=\"{uri}\"");
        }
        None => {
            let _ = write!(
                out,
                "#EXT-X-KEY:METHOD=AES-128,URI=\"{}{uri_suffix}\"",
                key_uri(period)
            );
        }
    }
    if let Some(iv) = iv {
        let _ = write!(out, ",IV=0x{iv:032X}");
    }
    out.push('\n');
}

/// Renders the media playlist for `segments` (oldest first, as returned by
/// [`SegmentStore::playlist_segments`](crate::SegmentStore::playlist_segments)). `uri_suffix`
/// is appended to every segment URI as is (for example `?token=abc`; empty for none).
#[must_use]
pub fn render(segments: &[Arc<StoredSegment>], uri_suffix: &str) -> String {
    render_with(segments, uri_suffix, &|_| String::new())
}

/// [`render`] with extra lines before each segment's tags (ad markers): `before` gets the
/// sequence number and returns whole lines (or nothing).
#[must_use]
pub fn render_with(
    segments: &[Arc<StoredSegment>],
    uri_suffix: &str,
    before: &dyn Fn(u64) -> String,
) -> String {
    let mut out = String::with_capacity(160 + segments.len() * (48 + uri_suffix.len()));
    out.push_str("#EXTM3U\n#EXT-X-VERSION:3\n");
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{}", target_duration(segments));
    let (media_sequence, discontinuity_sequence) = segments.first().map_or((0, 0), |first| {
        // The first listed segment's own discontinuity tag is still in the playlist.
        let before = first.discontinuities - u64::from(first.segment.discontinuity);
        (first.sequence, before)
    });
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{media_sequence}");
    let _ = writeln!(
        out,
        "#EXT-X-DISCONTINUITY-SEQUENCE:{discontinuity_sequence}"
    );
    let mut key = None;
    for s in segments {
        if s.segment.discontinuity {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        if let Some(period) = s.key_period
            && key != Some(period)
        {
            // TS sequence numbers are consecutive: the implied IV is always right.
            key_line(&mut out, period, None, uri_suffix, s.key_uri.as_deref());
            key = Some(period);
        }
        out.push_str(&before(s.sequence));
        let ms = millis(s.segment.duration_90k);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", ms / 1000, ms % 1000);
        let _ = writeln!(out, "{}{uri_suffix}", segment_uri(s.sequence));
    }
    out
}

/// The URI of part `index` of segment `sequence`, relative to the playlist.
#[must_use]
pub fn part_uri(sequence: u64, index: u32) -> String {
    format!("{sequence}.{index}.ts")
}

/// Whole milliseconds, rounded up.
fn millis_up(duration_90k: u64) -> u64 {
    (duration_90k * 1000).div_ceil(PTS_HZ)
}

/// Seconds with three decimals.
fn secs(out: &mut String, ms: u64) {
    let _ = write!(out, "{}.{:03}", ms / 1000, ms % 1000);
}

/// The `PART-TARGET` of a low-latency playlist in milliseconds: the configured part target,
/// or the longest listed part when that is longer (a part ends at the first frame at or
/// after the target, so it can be a frame longer), rounded up.
#[must_use]
pub fn part_target_ms(window: &PartWindow, part_target_90k: u64) -> u64 {
    window
        .complete
        .iter()
        .chain(std::iter::once(&window.open))
        .flat_map(|p| &p.parts)
        .map(|p| millis_up(p.part.duration_90k))
        .fold(millis_up(part_target_90k), u64::max)
        .max(1)
}

/// Whether two dates are the same to the millisecond (what `EXT-X-PROGRAM-DATE-TIME` shows).
fn same_time(a: SystemTime, b: SystemTime) -> bool {
    let d = a.duration_since(b).unwrap_or_else(|e| e.duration());
    d < std::time::Duration::from_millis(1)
}

fn program_date_time(out: &mut String, t: SystemTime) {
    let _ = writeln!(out, "#EXT-X-PROGRAM-DATE-TIME:{}", xs_datetime(t));
}

fn part_lines(out: &mut String, parts: &SegmentParts, uri_suffix: &str) {
    for p in &parts.parts {
        out.push_str("#EXT-X-PART:DURATION=");
        secs(out, millis(p.part.duration_90k));
        let _ = write!(
            out,
            ",URI=\"{}{uri_suffix}\"",
            part_uri(parts.sequence, p.index())
        );
        if p.part.independent {
            out.push_str(",INDEPENDENT=YES");
        }
        out.push('\n');
    }
}

/// Renders the low-latency media playlist (version 9, TS segments) of `window` with parts
/// of about `part_target_90k`; `before` adds lines before each segment's tags, as in
/// [`render_with`]. The parts of the newest complete segments are listed before their
/// `#EXTINF`, those of the open segment after the last segment, followed by the preload
/// hint of its next part. `EXT-X-PROGRAM-DATE-TIME` is written before the first segment,
/// after every discontinuity, and before every segment whose date does not follow on from
/// the previous one (the store re-anchored it on the wall clock).
#[must_use]
pub fn render_low_latency(
    window: &PartWindow,
    part_target_90k: u64,
    uri_suffix: &str,
    before: &dyn Fn(u64) -> String,
) -> String {
    let segments = &window.segments;
    let parts =
        window.complete.iter().map(|p| p.parts.len()).sum::<usize>() + window.open.parts.len();
    let mut out = String::with_capacity(
        300 + segments.len() * (90 + uri_suffix.len()) + parts * (64 + uri_suffix.len()),
    );
    out.push_str("#EXTM3U\n#EXT-X-VERSION:9\n");
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{}", target_duration(segments));
    let part_target = part_target_ms(window, part_target_90k);
    out.push_str("#EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=");
    secs(&mut out, 3 * part_target);
    out.push_str("\n#EXT-X-PART-INF:PART-TARGET=");
    secs(&mut out, part_target);
    out.push('\n');
    let (media_sequence, discontinuity_sequence) = segments.first().map_or((0, 0), |first| {
        let before = first.discontinuities - u64::from(first.segment.discontinuity);
        (first.sequence, before)
    });
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{media_sequence}");
    let _ = writeln!(
        out,
        "#EXT-X-DISCONTINUITY-SEQUENCE:{discontinuity_sequence}"
    );
    for (i, s) in segments.iter().enumerate() {
        if s.segment.discontinuity {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        let follows = i
            .checked_sub(1)
            .is_some_and(|p| same_time(segments[p].program_end(), s.program_time));
        if i == 0 || s.segment.discontinuity || !follows {
            program_date_time(&mut out, s.program_time);
        }
        out.push_str(&before(s.sequence));
        if let Some(parts) = window.parts_of(s.sequence) {
            part_lines(&mut out, parts, uri_suffix);
        }
        let ms = millis(s.segment.duration_90k);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", ms / 1000, ms % 1000);
        let _ = writeln!(out, "{}{uri_suffix}", segment_uri(s.sequence));
    }
    let open = &window.open;
    if !open.parts.is_empty() {
        if open.discontinuity {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        let follows = |t: SystemTime| {
            segments
                .last()
                .is_some_and(|last| same_time(last.program_end(), t))
        };
        if let Some(t) = open
            .program_time
            .filter(|t| open.discontinuity || !follows(*t))
        {
            program_date_time(&mut out, t);
        }
        part_lines(&mut out, open, uri_suffix);
    }
    let next = u32::try_from(open.parts.len()).unwrap_or(u32::MAX);
    let _ = writeln!(
        out,
        "#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"{}{uri_suffix}\"",
        part_uri(open.sequence, next)
    );
    out
}

/// Where another rendition of a multivariant playlist stands, for its
/// `EXT-X-RENDITION-REPORT` in a low-latency media playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenditionReport {
    /// URI of the other media playlist, relative to this one (no query string).
    pub uri: String,
    /// Media sequence number of its last segment or partial segment.
    pub last_msn: u64,
    /// Index of its last partial segment (of the segment `last_msn`), if it lists parts.
    pub last_part: Option<u32>,
}

/// The `EXT-X-RENDITION-REPORT` lines for `reports` (appended to a low-latency media
/// playlist); `uri_suffix` is appended to every URI.
#[must_use]
pub fn rendition_reports(reports: &[RenditionReport], uri_suffix: &str) -> String {
    let mut out = String::new();
    for r in reports {
        let _ = write!(
            out,
            "#EXT-X-RENDITION-REPORT:URI=\"{}{uri_suffix}\",LAST-MSN={}",
            r.uri, r.last_msn
        );
        if let Some(part) = r.last_part {
            let _ = write!(out, ",LAST-PART={part}");
        }
        out.push('\n');
    }
    out
}

/// Name of the HLS media playlist of a CMAF track (`{name}.m3u8`).
#[must_use]
pub fn cmaf_playlist_name(track_name: &str) -> String {
    format!("{track_name}.m3u8")
}

/// The `GROUP-ID` of the subtitle renditions.
pub const SUBTITLE_GROUP: &str = "subs";

/// Name of the HLS playlist of a subtitle track (`sub0.m3u8`).
#[must_use]
pub fn subtitle_playlist_name(track_name: &str) -> String {
    format!("{track_name}.m3u8")
}

/// URI of a WebVTT segment, relative to the playlists (`sub0/1764300000.vtt`).
#[must_use]
pub fn subtitle_segment_uri(track_name: &str, sequence: u64) -> String {
    format!("{track_name}/{sequence}.vtt")
}

/// The `#EXT-X-MEDIA` lines of the subtitle renditions (group [`SUBTITLE_GROUP`]).
#[must_use]
pub fn subtitle_renditions(tracks: &[SubtitleTrack], uri_suffix: &str) -> String {
    let mut out = String::new();
    for t in tracks {
        let _ = write!(
            out,
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"{SUBTITLE_GROUP}\""
        );
        if let Some(lang) = t.language_tag() {
            let _ = write!(out, ",LANGUAGE=\"{lang}\"");
        }
        let _ = write!(
            out,
            ",NAME=\"{}\",DEFAULT=NO,AUTOSELECT=YES",
            t.label.replace('"', "'")
        );
        if t.hearing_impaired {
            out.push_str(
                ",CHARACTERISTICS=\"public.accessibility.transcribes-spoken-dialog,\
                 public.accessibility.describes-music-and-sound\"",
            );
        }
        let _ = writeln!(
            out,
            ",URI=\"{}{uri_suffix}\"",
            subtitle_playlist_name(&t.name)
        );
    }
    out
}

/// The media playlist of a subtitle track: WebVTT segments with the durations and
/// sequence numbers of the media segments.
#[must_use]
pub fn render_subtitle_media(
    segments: &[Arc<SubtitleSegment>],
    track_name: &str,
    uri_suffix: &str,
) -> String {
    let mut out = String::with_capacity(160 + segments.len() * 48);
    out.push_str("#EXTM3U\n#EXT-X-VERSION:3\n");
    let target = segments
        .iter()
        .map(|s| millis(s.duration_90k).div_ceil(1000))
        .max()
        .unwrap_or(1)
        .max(1);
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{target}");
    let (media_sequence, discontinuity_sequence) = segments.first().map_or((0, 0), |f| {
        (f.sequence, f.discontinuities - u64::from(f.discontinuity))
    });
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{media_sequence}");
    let _ = writeln!(
        out,
        "#EXT-X-DISCONTINUITY-SEQUENCE:{discontinuity_sequence}"
    );
    for s in segments {
        if s.discontinuity {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        let ms = millis(s.duration_90k);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", ms / 1000, ms % 1000);
        let _ = writeln!(
            out,
            "{}{uri_suffix}",
            subtitle_segment_uri(track_name, s.sequence)
        );
    }
    out
}

/// Name of the TS media playlist when `index.m3u8` is a multivariant playlist (an HLS
/// output with TS segments and subtitles).
pub const TS_MEDIA_PLAYLIST: &str = "media.m3u8";

/// The multivariant playlist of an HLS output with TS segments and subtitle tracks: one
/// variant ([`TS_MEDIA_PLAYLIST`]) with the subtitle renditions.
#[must_use]
pub fn render_ts_master(
    segments: &[Arc<StoredSegment>],
    subs: &[SubtitleTrack],
    uri_suffix: &str,
) -> String {
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:3\n");
    out.push_str(&subtitle_renditions(subs, uri_suffix));
    let bandwidth = segments
        .iter()
        .filter(|s| s.segment.duration_90k > 0)
        .map(|s| s.len() as u64 * 8 * PTS_HZ / s.segment.duration_90k)
        .max()
        .unwrap_or(0)
        .max(1000);
    let _ = write!(out, "#EXT-X-STREAM-INF:BANDWIDTH={bandwidth}");
    if !subs.is_empty() {
        let _ = write!(out, ",SUBTITLES=\"{SUBTITLE_GROUP}\"");
    }
    let _ = writeln!(out, "\n{TS_MEDIA_PLAYLIST}{uri_suffix}");
    out
}

/// Renders the multivariant playlist of an HLS-fMP4 output from the tracks of `latest`
/// (the newest segment). One variant: the video track (or, for radio, the first audio
/// track); every audio track is an `#EXT-X-MEDIA` rendition of the group `aud`, the first
/// one the default; every subtitle track one of the group [`SUBTITLE_GROUP`].
/// `uri_suffix` is appended to every URI.
#[must_use]
pub fn render_cmaf_master(
    latest: &CmafSegment,
    subs: &[SubtitleTrack],
    uri_suffix: &str,
) -> String {
    let period = &latest.period;
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    out.push_str(&session_keys(latest, uri_suffix));
    out.push_str(&subtitle_renditions(subs, uri_suffix));
    let bandwidth = |i: usize| -> u64 {
        let t = &period.tracks[i];
        latest
            .fragments
            .get(i)
            .filter(|f| f.duration > 0)
            .map_or(0, |f| {
                f.data.len() as u64 * 8 * u64::from(t.timescale) / f.duration
            })
            .max(1000)
    };
    let video = period.track_named("video").map(|(i, _)| i);
    let audio: Vec<usize> = period
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.kind == TrackKind::Audio)
        .map(|(i, _)| i)
        .collect();
    let Some(main) = video.or_else(|| audio.first().copied()) else {
        return out;
    };
    let with_audio_group = video.is_some() && !audio.is_empty();
    if with_audio_group {
        for (n, &i) in audio.iter().enumerate() {
            let t = &period.tracks[i];
            let name = t.language.clone().unwrap_or_else(|| t.name.clone());
            let _ = write!(
                out,
                "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"{name}\""
            );
            if let Some(lang) = &t.language {
                let _ = write!(out, ",LANGUAGE=\"{lang}\"");
            }
            let default = if n == 0 { "YES" } else { "NO" };
            let _ = write!(out, ",DEFAULT={default},AUTOSELECT=YES");
            if let Some(ch) = t.channels() {
                let _ = write!(out, ",CHANNELS=\"{ch}\"");
            }
            let _ = writeln!(out, ",URI=\"{}{uri_suffix}\"", cmaf_playlist_name(&t.name));
        }
    }
    let m = &period.tracks[main];
    let mut codecs = vec![m.codecs.clone()];
    let mut total = bandwidth(main);
    if with_audio_group {
        codecs.push(period.tracks[audio[0]].codecs.clone());
        total += audio.iter().map(|&i| bandwidth(i)).max().unwrap_or(0);
    }
    let _ = write!(
        out,
        "#EXT-X-STREAM-INF:BANDWIDTH={total},CODECS=\"{}\"",
        codecs.join(",")
    );
    if let Some((w, h)) = m.entry.dimensions() {
        let _ = write!(out, ",RESOLUTION={w}x{h}");
    }
    if with_audio_group {
        out.push_str(",AUDIO=\"aud\"");
    }
    if !subs.is_empty() {
        let _ = write!(out, ",SUBTITLES=\"{SUBTITLE_GROUP}\"");
    }
    let _ = writeln!(out, "\n{}{uri_suffix}", cmaf_playlist_name(&m.name));
    out
}

/// Renders the media playlist (version 7, fMP4) of the track with logical name
/// `track_name` (`video`, `audio0`, ...) for `segments` (oldest first). A new period
/// starts with `#EXT-X-DISCONTINUITY` and its own `#EXT-X-MAP`; segments of periods
/// without the track are left out. `None` when no listed segment has the track.
#[must_use]
pub fn render_cmaf_media(
    segments: &[Arc<CmafSegment>],
    track_name: &str,
    uri_suffix: &str,
) -> Option<String> {
    render_cmaf_media_with(segments, track_name, uri_suffix, &|_| String::new())
}

/// [`render_cmaf_media`] with extra lines before each segment (ad markers), as in
/// [`render_with`].
#[must_use]
pub fn render_cmaf_media_with(
    segments: &[Arc<CmafSegment>],
    track_name: &str,
    uri_suffix: &str,
    before: &dyn Fn(u64) -> String,
) -> Option<String> {
    let listed: Vec<(
        &Arc<CmafSegment>,
        &crate::cmaf::TrackInfo,
        &crate::cmaf::TrackFragment,
    )> = segments
        .iter()
        .filter_map(|s| {
            let (i, t) = s.period.track_named(track_name)?;
            Some((s, t, s.fragments.get(i)?))
        })
        .collect();
    let (first, _, _) = listed.first()?;
    let ms = |t: &crate::cmaf::TrackInfo, f: &crate::cmaf::TrackFragment| {
        (f.duration * 1000 + u64::from(t.timescale) / 2) / u64::from(t.timescale.max(1))
    };
    let target = listed
        .iter()
        .map(|(_, t, f)| ms(t, f).div_ceil(1000))
        .max()
        .unwrap_or(1)
        .max(1);
    let mut out = String::with_capacity(200 + listed.len() * 80);
    out.push_str("#EXTM3U\n#EXT-X-VERSION:7\n");
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{target}");
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{}", first.sequence);
    let _ = writeln!(
        out,
        "#EXT-X-DISCONTINUITY-SEQUENCE:{}",
        first.period.ordinal
    );
    let mut current: Option<u64> = None;
    // The key tag in effect: (period, explicit IV).
    let mut key: Option<(u64, Option<u64>)> = None;
    // The key period of the common encryption tags in effect (AD-67). They apply to the
    // media only (init segments are never encrypted with SAMPLE-AES), so they carry on over
    // an `EXT-X-MAP`.
    let mut drm_key: Option<u64> = None;
    // The key period of the init segment in effect (rotating keys).
    let mut map_key: Option<u64> = None;
    for (implied, (s, t, f)) in (first.sequence..).zip(listed.iter()) {
        if current != Some(s.period.id) {
            if current.is_some() {
                out.push_str("#EXT-X-DISCONTINUITY\n");
            }
            if key.take().is_some() {
                // The init segment is clear: no key may apply to the `EXT-X-MAP`.
                out.push_str("#EXT-X-KEY:METHOD=NONE\n");
            }
            map_line(&mut out, t, &s.period, s.drm_period, uri_suffix);
            map_key = s.drm_period;
            current = Some(s.period.id);
        } else if rotating(&s.period) && s.drm_period != map_key {
            // A new key: the init segment that names it (players read the key id there).
            map_line(&mut out, t, &s.period, s.drm_period, uri_suffix);
            map_key = s.drm_period;
        }
        if let Some(period) = s.key_period {
            let wanted = (period, (s.sequence != implied).then_some(s.sequence));
            if key != Some(wanted) {
                key_line(
                    &mut out,
                    wanted.0,
                    wanted.1,
                    uri_suffix,
                    s.key_uri.as_deref(),
                );
                key = Some(wanted);
            }
        }
        drm_key_change(&mut out, &s.period, s.drm_period, &mut drm_key, uri_suffix);
        out.push_str(&before(s.sequence));
        let d = ms(t, f);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", d / 1000, d % 1000);
        let _ = writeln!(out, "{}/{}.m4s{uri_suffix}", t.key, s.sequence);
    }
    Some(out)
}

/// The URI of the ClearKey key of `kid`, relative to the playlist (`drm/{kid hex}.key`).
#[must_use]
pub fn clearkey_uri(kid: &[u8; 16]) -> String {
    format!("drm/{}.key", crate::cmaf::encrypt::hex(kid))
}

/// The key tags (`tag`: `EXT-X-KEY` or `EXT-X-SESSION-KEY`) of the common encryption of key
/// period `period` (AD-67): one per signalled system, with `METHOD=SAMPLE-AES-CTR` (`cenc`)
/// or `METHOD=SAMPLE-AES` (`cbcs`), the key id and the system's `KEYFORMAT`:
///
/// - ClearKey: `KEYFORMAT="identity"` with the URI of the key (`drm/{kid}.key`, answered by
///   the ClearKey test endpoint when it is on),
/// - Widevine: the key URI the key provider gave, else the `pssh` box as a `data:` URI,
/// - PlayReady: the key URI the key provider gave, else the PlayReady object as a `data:`
///   URI,
/// - FairPlay: the `skd://` URI of the key provider,
///   `KEYFORMAT="com.apple.streamingkeydelivery"`, and `IV` when the provider fixed one for
///   the key.
///
/// A system without data or URI from the key provider is left out; nothing at all when the
/// key of the period is not known.
#[must_use]
pub fn drm_key_tags(
    enc: &crate::cmaf::encrypt::Encryptor,
    period: u64,
    tag: &str,
    uri_suffix: &str,
) -> String {
    use crate::cmaf::encrypt::{DrmSystem, base64, hex};
    let mut out = String::new();
    let Some(kid) = enc.kid(period) else {
        return out;
    };
    let method = enc.scheme().hls_method();
    for system in enc.systems() {
        let given = enc.key_uri(*system, period);
        let uri = match (system, given) {
            (DrmSystem::ClearKey, _) => format!("{}{uri_suffix}", clearkey_uri(&kid)),
            // A provider URI that could break the line is never written (checked when the
            // answer is read as well).
            (_, Some(uri)) if crate::cmaf::encrypt::is_safe_key_uri(&uri, *system) => uri,
            (_, Some(_)) => continue,
            (DrmSystem::Widevine, None) => match enc.pssh(*system, period) {
                Some(pssh) => format!("data:text/plain;base64,{}", base64(&pssh)),
                None => continue,
            },
            (DrmSystem::PlayReady, None) => match enc.system_data(*system, period) {
                Some(pro) => format!("data:text/plain;charset=UTF-16;base64,{}", base64(&pro)),
                None => continue,
            },
            (DrmSystem::FairPlay, None) => continue,
        };
        let iv = match (system, enc.explicit_iv(period)) {
            (DrmSystem::FairPlay, Some(iv)) => format!(",IV=0x{}", hex(&iv)),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "#{tag}:METHOD={method},URI=\"{}\"{iv},KEYID=0x{},KEYFORMAT=\"{}\",KEYFORMATVERSIONS=\"1\"",
            uri,
            hex(&kid),
            system.hls_keyformat()
        );
    }
    out
}

/// Whether `period` encrypts with rotating keys.
fn rotating(period: &crate::cmaf::Period) -> bool {
    period.drm.as_ref().is_some_and(|e| e.rotates())
}

/// The URI of the init segment of track `key` for a segment in key period `drm_period`,
/// relative to the playlist: `{key}/init-{p}.mp4` with rotating keys (its `tenc` names the
/// key of that period, AD-67), else `{key}/init.mp4`.
#[must_use]
pub fn init_uri(key: &str, period: &crate::cmaf::Period, drm_period: Option<u64>) -> String {
    match drm_period.filter(|_| rotating(period)) {
        Some(p) => format!("{key}/init-{p}.mp4"),
        None => format!("{key}/init.mp4"),
    }
}

fn map_line(
    out: &mut String,
    t: &crate::cmaf::TrackInfo,
    period: &crate::cmaf::Period,
    drm_period: Option<u64>,
    uri_suffix: &str,
) {
    let _ = writeln!(
        out,
        "#EXT-X-MAP:URI=\"{}{uri_suffix}\"",
        init_uri(&t.key, period, drm_period)
    );
}

/// The `EXT-X-SESSION-KEY` tags of a multivariant playlist whose newest segment is `latest`
/// (empty without common encryption), so a player can start the licence request early.
#[must_use]
pub fn session_keys(latest: &CmafSegment, uri_suffix: &str) -> String {
    match (&latest.period.drm, latest.drm_period) {
        (Some(enc), Some(p)) => drm_key_tags(enc, p, "EXT-X-SESSION-KEY", uri_suffix),
        _ => String::new(),
    }
}

/// Writes the key tags of a segment's key period when it differs from `current` (the key
/// period of the tags in effect), and notes it.
fn drm_key_change(
    out: &mut String,
    period: &crate::cmaf::Period,
    drm_period: Option<u64>,
    current: &mut Option<u64>,
    uri_suffix: &str,
) {
    if let (Some(enc), Some(p)) = (&period.drm, drm_period)
        && *current != Some(p)
    {
        out.push_str(&drm_key_tags(enc, p, "EXT-X-KEY", uri_suffix));
        *current = Some(p);
    }
}

/// The URI of part `index` of segment `sequence` of the CMAF track `key`, relative to the
/// playlist (`{key}/{sequence}.{index}.m4s`).
#[must_use]
pub fn cmaf_part_uri(key: &str, sequence: u64, index: u32) -> String {
    format!("{key}/{sequence}.{index}.m4s")
}

/// Milliseconds of `duration` timescale units, rounded to nearest.
fn millis_in(duration: u64, timescale: u32) -> u64 {
    (duration * 1000 + u64::from(timescale) / 2) / u64::from(timescale.max(1))
}

/// Milliseconds of `duration` timescale units, rounded up.
fn millis_up_in(duration: u64, timescale: u32) -> u64 {
    (duration * 1000).div_ceil(u64::from(timescale.max(1)))
}

/// `t` moved by the signed number of microseconds `us`.
fn shifted(t: SystemTime, us: i128) -> SystemTime {
    let d = std::time::Duration::from_micros(u64::try_from(us.unsigned_abs()).unwrap_or(u64::MAX));
    if us >= 0 {
        t + d
    } else {
        t.checked_sub(d).unwrap_or(t)
    }
}

/// The program time of the start of a track: the program time of its segment (the anchor
/// track's start) moved by how much earlier or later the track starts on the timeline.
fn track_time(
    segment_time: SystemTime,
    segment_start_90k: u64,
    base_time: u64,
    timescale: u32,
) -> SystemTime {
    let track_us = i128::from(base_time) * 1_000_000 / i128::from(timescale.max(1));
    let anchor_us = i128::from(segment_start_90k) * 1_000_000 / i128::from(PTS_HZ);
    shifted(segment_time, track_us - anchor_us)
}

fn cmaf_part_lines(
    out: &mut String,
    track: &crate::cmaf::TrackInfo,
    sequence: u64,
    chunks: &[Arc<CmafChunk>],
    uri_suffix: &str,
) {
    for c in chunks {
        out.push_str("#EXT-X-PART:DURATION=");
        secs(out, millis_in(c.duration, track.timescale));
        let _ = write!(
            out,
            ",URI=\"{}{uri_suffix}\"",
            cmaf_part_uri(&track.key, sequence, c.index)
        );
        if c.independent {
            out.push_str(",INDEPENDENT=YES");
        }
        out.push('\n');
    }
}

/// The `PART-TARGET` (milliseconds) of the low-latency playlist of a CMAF track: the
/// configured part target, or the longest listed part of the track when that is longer.
#[must_use]
pub fn cmaf_part_target_ms(window: &CmafPartWindow, track_name: &str, part_target_90k: u64) -> u64 {
    window
        .complete
        .iter()
        .chain(window.open.iter())
        .filter_map(|p| {
            let (_, t) = p.period.track_named(track_name)?;
            Some(
                p.track(track_name)?
                    .iter()
                    .map(|c| millis_up_in(c.duration, t.timescale))
                    .max()
                    .unwrap_or(0),
            )
        })
        .fold(millis_up(part_target_90k), u64::max)
        .max(1)
}

/// Renders the low-latency media playlist (version 9, fMP4) of the track with logical name
/// `track_name` for `window`, with parts of about `part_target_90k`: as
/// [`render_cmaf_media_with`], plus the parts (`{key}/{sequence}.{part}.m4s`, one CMAF chunk
/// each) of the newest complete segments before their `#EXTINF`, those of the open segment
/// after the last segment and the preload hint of its next part, `EXT-X-SERVER-CONTROL`,
/// `EXT-X-PART-INF` and `EXT-X-PROGRAM-DATE-TIME` (before the first segment, with every new
/// period, and wherever a segment's date does not follow on from the previous one: the
/// program time of the segment moved to where this track starts). The track's parts are
/// numbered per track. `None` when no listed segment has the track.
#[must_use]
pub fn render_cmaf_low_latency(
    window: &CmafPartWindow,
    track_name: &str,
    part_target_90k: u64,
    uri_suffix: &str,
    before: &dyn Fn(u64) -> String,
) -> Option<String> {
    let listed: Vec<(usize, &crate::cmaf::TrackInfo, &crate::cmaf::TrackFragment)> = window
        .segments
        .iter()
        .enumerate()
        .filter_map(|(n, s)| {
            let (i, t) = s.period.track_named(track_name)?;
            Some((n, t, s.fragments.get(i)?))
        })
        .collect();
    let (first_n, _, _) = listed.first()?;
    let first = &window.segments[*first_n];
    let target = listed
        .iter()
        .map(|(_, t, f)| millis_in(f.duration, t.timescale).div_ceil(1000))
        .max()
        .unwrap_or(1)
        .max(1);
    let part_target = cmaf_part_target_ms(window, track_name, part_target_90k);
    let mut out = String::with_capacity(400 + listed.len() * (100 + 4 * 70));
    out.push_str("#EXTM3U\n#EXT-X-VERSION:9\n");
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{target}");
    out.push_str("#EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=");
    secs(&mut out, 3 * part_target);
    out.push_str("\n#EXT-X-PART-INF:PART-TARGET=");
    secs(&mut out, part_target);
    out.push('\n');
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{}", first.sequence);
    let _ = writeln!(
        out,
        "#EXT-X-DISCONTINUITY-SEQUENCE:{}",
        first.period.ordinal
    );
    let mut current: Option<u64> = None;
    let mut last_key = None;
    let mut drm_key: Option<u64> = None;
    let mut map_key: Option<u64> = None;
    // The end of the previous listed segment on the wall clock.
    let mut end: Option<SystemTime> = None;
    for (n, t, f) in &listed {
        let s = &window.segments[*n];
        let time = window.program_times.get(*n).copied();
        let new_period = current != Some(s.period.id);
        if new_period {
            if current.is_some() {
                out.push_str("#EXT-X-DISCONTINUITY\n");
            }
            map_line(&mut out, t, &s.period, s.drm_period, uri_suffix);
            map_key = s.drm_period;
            current = Some(s.period.id);
        } else if rotating(&s.period) && s.drm_period != map_key {
            map_line(&mut out, t, &s.period, s.drm_period, uri_suffix);
            map_key = s.drm_period;
        }
        if let Some(time) = time
            && (new_period || !end.is_some_and(|e| same_time(e, time)))
        {
            program_date_time(
                &mut out,
                track_time(time, s.start_90k, f.base_time, t.timescale),
            );
        }
        end =
            time.map(|t| t + std::time::Duration::from_micros(s.duration_90k * 1_000_000 / PTS_HZ));
        drm_key_change(&mut out, &s.period, s.drm_period, &mut drm_key, uri_suffix);
        out.push_str(&before(s.sequence));
        if let Some(chunks) = window
            .parts_of(s.sequence)
            .and_then(|p| p.track(track_name))
        {
            cmaf_part_lines(&mut out, t, s.sequence, chunks, uri_suffix);
        }
        let d = millis_in(f.duration, t.timescale);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", d / 1000, d % 1000);
        let _ = writeln!(out, "{}/{}.m4s{uri_suffix}", t.key, s.sequence);
        last_key = Some(t.key.as_str());
    }
    let mut next = 0;
    if let Some(open) = &window.open
        && let Some((i, t)) = open.period.track_named(track_name)
        && let Some(chunks) = open.tracks.get(i).filter(|c| !c.is_empty())
    {
        let new_period = current != Some(open.period.id);
        if new_period {
            out.push_str("#EXT-X-DISCONTINUITY\n");
            map_line(&mut out, t, &open.period, open.drm_period, uri_suffix);
        } else if rotating(&open.period) && open.drm_period != map_key {
            map_line(&mut out, t, &open.period, open.drm_period, uri_suffix);
        }
        if new_period || !end.is_some_and(|e| same_time(e, open.program_time)) {
            program_date_time(
                &mut out,
                track_time(
                    open.program_time,
                    open.start_90k,
                    chunks[0].base_time,
                    t.timescale,
                ),
            );
        }
        drm_key_change(
            &mut out,
            &open.period,
            open.drm_period,
            &mut drm_key,
            uri_suffix,
        );
        cmaf_part_lines(&mut out, t, open.sequence, chunks, uri_suffix);
        next = u32::try_from(chunks.len()).unwrap_or(u32::MAX);
        last_key = Some(t.key.as_str());
    }
    let key = window
        .open
        .as_ref()
        .and_then(|o| o.period.track_named(track_name))
        .map(|(_, t)| t.key.as_str())
        .or(last_key)?;
    let _ = writeln!(
        out,
        "#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"{}{uri_suffix}\"",
        cmaf_part_uri(key, window.open_sequence, next)
    );
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cutter::{Part, Segment};
    use crate::store::{SegmentStore, StoreConfig};
    use bytes::Bytes;

    fn seg(duration_90k: u64, discontinuity: bool) -> Segment {
        Segment {
            parts: vec![Bytes::from_static(&[0x47; 188])],
            len: 188,
            duration_90k,
            start_pts: Some(0),
            discontinuity,
            keyframe: true,
        }
    }

    #[test]
    fn renders_a_live_playlist() {
        let store = SegmentStore::new(StoreConfig::new(3, 10));
        store.push(seg(360_000, false));
        store.push(seg(356_400, false));
        store.push(seg(372_600, true));
        let text = render(&store.playlist_segments(), "");
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:5\n#EXT-X-MEDIA-SEQUENCE:10\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXTINF:4.000,\n10.ts\n#EXTINF:3.960,\n11.ts\n\
             #EXT-X-DISCONTINUITY\n#EXTINF:4.140,\n12.ts\n"
        );
        assert!(!text.contains("ENDLIST"));
    }

    #[test]
    fn discontinuity_sequence_counts_tags_that_left_the_playlist() {
        let store = SegmentStore::new(StoreConfig::new(2, 0));
        store.push(seg(90_000, true)); // 0
        store.push(seg(90_000, false)); // 1
        store.push(seg(90_000, true)); // 2
        store.push(seg(90_000, false)); // 3
        // Listed: 2 (with its tag) and 3.
        let text = render(&store.playlist_segments(), "?token=a");
        assert!(text.contains("#EXT-X-MEDIA-SEQUENCE:2\n"), "{text}");
        assert!(text.contains("#EXT-X-DISCONTINUITY-SEQUENCE:1\n"), "{text}");
        assert!(text.contains("#EXT-X-DISCONTINUITY\n#EXTINF:1.000,\n2.ts?token=a\n"));
        store.push(seg(90_000, false)); // 4: now 3 and 4 are listed, both tags are gone
        let text = render(&store.playlist_segments(), "");
        assert!(text.contains("#EXT-X-DISCONTINUITY-SEQUENCE:2\n"), "{text}");
        assert!(!text.contains("#EXT-X-DISCONTINUITY\n"));
    }

    #[test]
    fn target_duration_is_the_rounded_up_maximum() {
        let store = SegmentStore::new(StoreConfig::new(5, 0));
        store.push(seg(360_000, false));
        assert_eq!(target_duration(&store.playlist_segments()), 4);
        store.push(seg(360_090, false)); // 4.001 s
        assert_eq!(target_duration(&store.playlist_segments()), 5);
        store.push(seg(360_040, false)); // 4.0004 s shows as 4.000
        let s = store.playlist_segments();
        assert_eq!(target_duration(&s[2..]), 4);
    }

    fn encrypted_store(rotate_s: u32) -> SegmentStore {
        use crate::crypto::{KeyDeriver, SegmentCipher};
        let cipher = SegmentCipher::new(
            Arc::new(KeyDeriver::from_secret([1; 32])),
            "s1",
            "hls",
            rotate_s,
        );
        SegmentStore::encrypted(StoreConfig::new(3, 10), Arc::new(cipher))
    }

    fn at(secs: u64) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    }

    #[test]
    fn encrypted_ts_playlist_has_key_tags_at_the_start_and_at_rotations() {
        let store = encrypted_store(10);
        // 4 s segments ending at 104, 108, 112, 116: they start at 100, 104, 108, 112.
        for end in [104, 108, 112, 116] {
            store.push_at(seg(360_000, false), at(end));
        }
        let text = render(&store.playlist_segments(), "?token=t");
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:11\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:0\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key/10.key?token=t\"\n\
             #EXTINF:4.000,\n11.ts?token=t\n#EXTINF:4.000,\n12.ts?token=t\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key/11.key?token=t\"\n\
             #EXTINF:4.000,\n13.ts?token=t\n"
        );
        assert!(!text.contains("IV="), "the IV is the media sequence number");
    }

    #[test]
    fn key_tag_follows_a_discontinuity_tag() {
        let store = encrypted_store(0);
        store.push_at(seg(360_000, true), at(104));
        store.push_at(seg(360_000, false), at(108));
        let text = render(&store.playlist_segments(), "");
        assert!(
            text.contains(
                "#EXT-X-DISCONTINUITY\n#EXT-X-KEY:METHOD=AES-128,URI=\"key/0.key\"\n\
                 #EXTINF:4.000,\n10.ts\n#EXTINF"
            ),
            "{text}"
        );
        assert_eq!(text.matches("#EXT-X-KEY").count(), 1, "one key: {text}");
    }

    fn cmaf_segment(sequence: u64, period: &Arc<crate::cmaf::Period>) -> CmafSegment {
        CmafSegment {
            sequence,
            period: Arc::clone(period),
            fragments: vec![crate::cmaf::TrackFragment {
                data: Bytes::from_static(&[0u8; 100]),
                base_time: 0,
                duration: 192_000,
                samples: 1,
                source_dts: 0,
            }],
            start_90k: (sequence - 100) * 360_000,
            duration_90k: 360_000,
            availability_start: at(1_000),
            key_period: None,
            key_uri: None,
            drm_period: None,
        }
    }

    fn cmaf_period(id: u64, ordinal: u64) -> Arc<crate::cmaf::Period> {
        use crate::cmaf::audio::AudioConfig;
        use crate::cmaf::boxes::SampleEntry;
        Arc::new(crate::cmaf::Period {
            id,
            ordinal,
            start_90k: 0,
            tracks: vec![crate::cmaf::TrackInfo {
                name: "audio0".into(),
                key: format!("audio0_{id}"),
                kind: TrackKind::Audio,
                pid: 0x101,
                codecs: "mp4a.40.2".into(),
                timescale: 48_000,
                language: None,
                entry: SampleEntry::Audio {
                    config: AudioConfig::Aac {
                        asc: [0x11, 0x90],
                        object_type: 2,
                    },
                    sample_rate: 48_000,
                    channels: 2,
                },
                frame_duration: 0,
                init: Bytes::from_static(b"init"),
            }],
            drm: None,
        })
    }

    fn encrypted_cmaf_store(rotate_s: u32) -> crate::CmafStore {
        use crate::crypto::{KeyDeriver, SegmentCipher};
        let cipher = SegmentCipher::new(
            Arc::new(KeyDeriver::from_secret([1; 32])),
            "s1",
            "hls",
            rotate_s,
        );
        crate::CmafStore::encrypted(crate::CmafStoreConfig::new(5), Arc::new(cipher))
    }

    #[test]
    fn encrypted_fmp4_playlist_keeps_init_segments_clear() {
        let store = encrypted_cmaf_store(10);
        let p1 = cmaf_period(100, 0);
        let p2 = cmaf_period(102, 1);
        // Starts (availability 1000 + 4 s per segment): 1000, 1004, 1008, 1012.
        store.push(cmaf_segment(100, &p1));
        store.push(cmaf_segment(101, &p1));
        store.push(cmaf_segment(102, &p2));
        store.push(cmaf_segment(103, &p2));
        let latest = store.latest().unwrap();
        assert_eq!(latest.key_period, Some(101));
        assert_eq!(latest.fragments[0].data.len(), 112, "ciphertext");
        assert_eq!(
            store.init("audio0_102").unwrap(),
            Bytes::from_static(b"init")
        );
        let text = render_cmaf_media(&store.playlist_segments(), "audio0", "?token=t").unwrap();
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:100\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:0\n\
             #EXT-X-MAP:URI=\"audio0_100/init.mp4?token=t\"\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key/100.key?token=t\"\n\
             #EXTINF:4.000,\naudio0_100/100.m4s?token=t\n\
             #EXTINF:4.000,\naudio0_100/101.m4s?token=t\n\
             #EXT-X-DISCONTINUITY\n#EXT-X-KEY:METHOD=NONE\n\
             #EXT-X-MAP:URI=\"audio0_102/init.mp4?token=t\"\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key/100.key?token=t\"\n\
             #EXTINF:4.000,\naudio0_102/102.m4s?token=t\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key/101.key?token=t\"\n\
             #EXTINF:4.000,\naudio0_102/103.m4s?token=t\n"
        );
    }

    #[test]
    fn a_skipped_sequence_number_gets_an_explicit_iv() {
        let store = encrypted_cmaf_store(0);
        let p = cmaf_period(100, 0);
        store.push(cmaf_segment(100, &p));
        store.push(cmaf_segment(102, &p)); // 101 was never packaged
        store.push(cmaf_segment(103, &p));
        let text = render_cmaf_media(&store.playlist_segments(), "audio0", "").unwrap();
        assert!(
            text.contains(
                "#EXT-X-KEY:METHOD=AES-128,URI=\"key/0.key\"\n#EXTINF:4.000,\naudio0_100/100.m4s\n\
                 #EXT-X-KEY:METHOD=AES-128,URI=\"key/0.key\",IV=0x00000000000000000000000000000066\n\
                 #EXTINF:4.000,\naudio0_100/102.m4s\n\
                 #EXT-X-KEY:METHOD=AES-128,URI=\"key/0.key\",IV=0x00000000000000000000000000000067\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn unencrypted_fmp4_playlist_is_unchanged() {
        let store = crate::CmafStore::new(crate::CmafStoreConfig::new(5));
        let p = cmaf_period(100, 0);
        store.push(cmaf_segment(100, &p));
        store.push(cmaf_segment(101, &p));
        let text = render_cmaf_media(&store.playlist_segments(), "audio0", "").unwrap();
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:100\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXT-X-MAP:URI=\"audio0_100/init.mp4\"\n\
             #EXTINF:4.000,\naudio0_100/100.m4s\n#EXTINF:4.000,\naudio0_100/101.m4s\n"
        );
    }

    // --- Low-latency playlists (AD-28) ---

    fn ll_part(index: u32, duration_90k: u64, independent: bool, discontinuity: bool) -> Part {
        Part {
            index,
            parts: vec![Bytes::from_static(&[0x47; 188])],
            len: 188,
            duration_90k,
            independent,
            discontinuity,
            segment_start_pts: None,
        }
    }

    /// Pushes a 1 s segment as two parts (0.52 s from a keyframe, 0.48 s) that ends at
    /// `end` (Unix seconds plus milliseconds).
    fn push_ll_segment(store: &SegmentStore, end_ms: u64, discontinuity: bool) -> u64 {
        let t = |ms: u64| std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
        store.push_part_at(ll_part(0, 46_800, true, discontinuity), t(end_ms - 480));
        store.push_part_at(ll_part(1, 43_200, false, discontinuity), t(end_ms));
        let mut s = seg(90_000, discontinuity);
        s.parts = vec![Bytes::from_static(&[0x47; 376])];
        s.len = 376;
        store.push_at(s, t(end_ms))
    }

    #[test]
    fn renders_a_low_latency_playlist() {
        let store = SegmentStore::new(StoreConfig::new(2, 10));
        push_ll_segment(&store, 1_764_300_001_000, false); // 10
        push_ll_segment(&store, 1_764_300_002_000, false); // 11
        push_ll_segment(&store, 1_764_300_003_000, false); // 12
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_764_300_003_520);
        store.push_part_at(ll_part(0, 46_800, true, false), t); // 13.0
        let text = render_low_latency(&store.part_window(), 45_000, "?t=1", &|_| String::new());
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-TARGETDURATION:1\n\
             #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.560\n\
             #EXT-X-PART-INF:PART-TARGET=0.520\n\
             #EXT-X-MEDIA-SEQUENCE:11\n#EXT-X-DISCONTINUITY-SEQUENCE:0\n\
             #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:01.000Z\n\
             #EXT-X-PART:DURATION=0.520,URI=\"11.0.ts?t=1\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.480,URI=\"11.1.ts?t=1\"\n\
             #EXTINF:1.000,\n11.ts?t=1\n\
             #EXT-X-PART:DURATION=0.520,URI=\"12.0.ts?t=1\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.480,URI=\"12.1.ts?t=1\"\n\
             #EXTINF:1.000,\n12.ts?t=1\n\
             #EXT-X-PART:DURATION=0.520,URI=\"13.0.ts?t=1\",INDEPENDENT=YES\n\
             #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"13.1.ts?t=1\"\n"
        );
    }

    #[test]
    fn low_latency_playlist_lists_parts_of_the_last_three_segments_only() {
        let store = SegmentStore::new(StoreConfig::new(5, 0));
        for i in 0..5 {
            push_ll_segment(&store, 1_764_300_001_000 + i * 1000, false);
        }
        let text = render_low_latency(&store.part_window(), 45_000, "", &|_| String::new());
        assert!(text.contains("#EXT-X-MEDIA-SEQUENCE:0\n"), "{text}");
        for s in 0..2 {
            assert!(!text.contains(&format!("URI=\"{s}.0.ts\"")), "{text}");
            assert!(text.contains(&format!("\n{s}.ts\n")), "{text}");
        }
        for s in 2..5 {
            assert!(text.contains(&format!("URI=\"{s}.1.ts\"")), "{text}");
        }
        // Nothing of the open segment yet: the hint names its first part.
        assert!(text.ends_with("4.ts\n#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"5.0.ts\"\n"));
        assert_eq!(text.matches("PROGRAM-DATE-TIME").count(), 1);
    }

    #[test]
    fn low_latency_playlist_dates_every_discontinuity_and_the_parts_after_one() {
        let store = SegmentStore::new(StoreConfig::new(3, 0));
        push_ll_segment(&store, 1_764_300_001_000, false);
        push_ll_segment(&store, 1_764_300_005_000, true);
        // The open segment starts a new timeline too.
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_764_300_009_520);
        store.push_part_at(ll_part(0, 46_800, true, true), t);
        let ads = |seq: u64| {
            if seq == 1 {
                "#EXT-X-CUE-OUT:30.000\n".to_owned()
            } else {
                String::new()
            }
        };
        let text = render_low_latency(&store.part_window(), 45_000, "", &ads);
        assert!(
            text.contains(
                "0.ts\n#EXT-X-DISCONTINUITY\n#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:04.000Z\n\
                 #EXT-X-CUE-OUT:30.000\n#EXT-X-PART:DURATION=0.520,URI=\"1.0.ts\",INDEPENDENT=YES\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "1.ts\n#EXT-X-DISCONTINUITY\n#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:09.000Z\n\
                 #EXT-X-PART:DURATION=0.520,URI=\"2.0.ts\",INDEPENDENT=YES\n\
                 #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"2.1.ts\"\n"
            ),
            "{text}"
        );
        assert!(text.contains("#EXT-X-DISCONTINUITY-SEQUENCE:0\n"));
    }

    #[test]
    fn low_latency_playlist_dates_a_segment_that_was_re_anchored() {
        // The third segment arrives 50 ms before the chain of durations says (a source
        // clock that runs fast): it is dated from its arrival, and the playlist says so.
        let store = SegmentStore::new(StoreConfig::new(3, 0));
        push_ll_segment(&store, 1_764_300_001_000, false);
        push_ll_segment(&store, 1_764_300_002_000, false);
        push_ll_segment(&store, 1_764_300_002_950, false);
        let text = render_low_latency(&store.part_window(), 45_000, "", &|_| String::new());
        assert_eq!(text.matches("PROGRAM-DATE-TIME").count(), 2, "{text}");
        assert!(
            text.contains(
                "1.ts\n#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:01.950Z\n\
                 #EXT-X-PART:DURATION=0.520,URI=\"2.0.ts\""
            ),
            "{text}"
        );
        // The open segment's first part arriving early is dated the same way.
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_764_300_003_400);
        store.push_part_at(ll_part(0, 46_800, true, false), t);
        let text = render_low_latency(&store.part_window(), 45_000, "", &|_| String::new());
        assert!(
            text.contains(
                "2.ts\n#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:02.880Z\n\
                 #EXT-X-PART:DURATION=0.520,URI=\"3.0.ts\""
            ),
            "{text}"
        );
    }

    #[test]
    fn part_target_covers_the_longest_listed_part() {
        let store = SegmentStore::new(StoreConfig::new(3, 0));
        push_ll_segment(&store, 1_764_300_001_000, false);
        // Configured 400 ms: the 520 ms parts set the target.
        let window = store.part_window();
        assert_eq!(part_target_ms(&window, 36_000), 520);
        // Configured 600 ms: the configuration wins.
        assert_eq!(part_target_ms(&window, 54_000), 600);
        // A part of 0.5201 s rounds up.
        store.push_part(ll_part(0, 46_809, true, false));
        assert_eq!(part_target_ms(&store.part_window(), 36_000), 521);
        let text = render_low_latency(&store.part_window(), 36_000, "", &|_| String::new());
        assert!(text.contains("PART-HOLD-BACK=1.563\n#EXT-X-PART-INF:PART-TARGET=0.521\n"));
    }

    #[test]
    fn plain_playlist_is_unchanged_by_parts_in_the_store() {
        // A store with parts renders the same non-LL playlist as one without.
        let with = SegmentStore::new(StoreConfig::new(3, 10));
        let without = SegmentStore::new(StoreConfig::new(3, 10));
        for i in 0..4 {
            let end = 1_764_300_001_000 + i * 1000;
            push_ll_segment(&with, end, false);
            let mut s = seg(90_000, false);
            s.parts = vec![Bytes::from_static(&[0x47; 376])];
            s.len = 376;
            without.push_at(
                s,
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(end),
            );
        }
        let a = render(&with.playlist_segments(), "?t=1");
        assert_eq!(a, render(&without.playlist_segments(), "?t=1"));
        assert_eq!(
            a,
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:11\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXTINF:1.000,\n11.ts?t=1\n#EXTINF:1.000,\n\
             12.ts?t=1\n#EXTINF:1.000,\n13.ts?t=1\n"
        );
    }

    #[test]
    fn rendition_reports_name_the_last_segment_and_part() {
        let reports = [
            RenditionReport {
                uri: "audio1.m3u8".into(),
                last_msn: 41,
                last_part: Some(3),
            },
            RenditionReport {
                uri: "video.m3u8".into(),
                last_msn: 40,
                last_part: None,
            },
        ];
        assert_eq!(
            rendition_reports(&reports, "?t=1"),
            "#EXT-X-RENDITION-REPORT:URI=\"audio1.m3u8?t=1\",LAST-MSN=41,LAST-PART=3\n\
             #EXT-X-RENDITION-REPORT:URI=\"video.m3u8?t=1\",LAST-MSN=40\n"
        );
        assert_eq!(rendition_reports(&[], ""), "");
    }

    // --- Low-latency playlists of fMP4 tracks (AD-28) ---

    fn av_period(id: u64, ordinal: u64) -> Arc<crate::cmaf::Period> {
        use crate::cmaf::audio::AudioConfig;
        use crate::cmaf::boxes::SampleEntry;
        let entry = SampleEntry::Audio {
            config: AudioConfig::Aac {
                asc: [0x11, 0x90],
                object_type: 2,
            },
            sample_rate: 48_000,
            channels: 2,
        };
        let track = |name: &str, kind, timescale| crate::cmaf::TrackInfo {
            name: name.into(),
            key: format!("{name}_{id}"),
            kind,
            pid: 0x100,
            codecs: "mp4a.40.2".into(),
            timescale,
            language: None,
            entry: entry.clone(),
            frame_duration: 0,
            init: Bytes::from_static(b"init"),
        };
        Arc::new(crate::cmaf::Period {
            id,
            ordinal,
            start_90k: 0,
            tracks: vec![
                track("video", TrackKind::Video, 90_000),
                track("audio0", TrackKind::Audio, 48_000),
            ],
            drm: None,
        })
    }

    fn chunk(index: u32, base_time: u64, duration: u64, tag: u8) -> crate::cmaf::TrackChunk {
        crate::cmaf::TrackChunk {
            index,
            data: Bytes::from(vec![tag; 10 + index as usize]),
            base_time,
            duration,
            samples: 1,
            independent: index == 0,
            source_dts: 0,
        }
    }

    /// Pushes the two parts (video 0.52 s + 0.48 s, audio 25 + 22 AAC frames starting 20 ms
    /// earlier) of 1 s segment `sequence` of `period`, the first part closing at
    /// `first_ms` (Unix milliseconds); `whole` pushes the segment as well.
    fn push_av(
        store: &crate::CmafStore,
        period: &Arc<crate::cmaf::Period>,
        sequence: u64,
        first_ms: u64,
        whole: bool,
    ) {
        let t = |ms: u64| std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms);
        let n = sequence - 100;
        let v0 = 900_000 + n * 90_000;
        let a0 = (480_000 + n * 48_000) - 960;
        let parts = [
            (chunk(0, v0, 46_800, 1), chunk(0, a0, 25_600, 2)),
            (
                chunk(1, v0 + 46_800, 43_200, 3),
                chunk(1, a0 + 25_600, 22_400, 4),
            ),
        ];
        for (index, (v, a)) in parts.iter().enumerate() {
            let part = crate::CmafPart {
                sequence,
                index: index as u32,
                period: Arc::clone(period),
                chunks: vec![Some(v.clone()), Some(a.clone())],
                segment_start_90k: v0,
                duration_90k: v.duration,
                drm_period: period.drm.as_ref().map(|_| 0),
            };
            assert!(store.push_part_at(part, t(first_ms + 480 * index as u64)));
        }
        if !whole {
            return;
        }
        let joined = |a: &crate::cmaf::TrackChunk, b: &crate::cmaf::TrackChunk| {
            let mut v = a.data.to_vec();
            v.extend_from_slice(&b.data);
            crate::cmaf::TrackFragment {
                data: Bytes::from(v),
                base_time: a.base_time,
                duration: a.duration + b.duration,
                samples: 2,
                source_dts: 0,
            }
        };
        let segment = CmafSegment {
            sequence,
            period: Arc::clone(period),
            fragments: vec![
                joined(&parts[0].0, &parts[1].0),
                joined(&parts[0].1, &parts[1].1),
            ],
            start_90k: v0,
            duration_90k: 90_000,
            availability_start: at(1_000),
            key_period: None,
            key_uri: None,
            drm_period: period.drm.as_ref().map(|_| 0),
        };
        store.push_at(segment, t(first_ms + 480));
    }

    #[test]
    fn renders_low_latency_fmp4_playlists_per_track() {
        let store = crate::CmafStore::new(crate::CmafStoreConfig::new(4));
        let p = av_period(100, 0);
        for seq in 100..105 {
            push_av(
                &store,
                &p,
                seq,
                1_764_300_001_520 + (seq - 100) * 1000,
                true,
            );
        }
        // The open segment: its first part.
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_764_300_006_520);
        let part = crate::CmafPart {
            sequence: 105,
            index: 0,
            period: Arc::clone(&p),
            chunks: vec![Some(chunk(0, 1_350_000, 46_800, 5)), None],
            segment_start_90k: 1_350_000,
            duration_90k: 46_800,
            drm_period: None,
        };
        assert!(store.push_part_at(part, t));
        let window = store.part_window();
        let video =
            render_cmaf_low_latency(&window, "video", 45_000, "?t=1", &|_| String::new()).unwrap();
        assert_eq!(
            video,
            "#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-TARGETDURATION:1\n\
             #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.560\n\
             #EXT-X-PART-INF:PART-TARGET=0.520\n\
             #EXT-X-MEDIA-SEQUENCE:101\n#EXT-X-DISCONTINUITY-SEQUENCE:0\n\
             #EXT-X-MAP:URI=\"video_100/init.mp4?t=1\"\n\
             #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:02.000Z\n\
             #EXTINF:1.000,\nvideo_100/101.m4s?t=1\n\
             #EXT-X-PART:DURATION=0.520,URI=\"video_100/102.0.m4s?t=1\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.480,URI=\"video_100/102.1.m4s?t=1\"\n\
             #EXTINF:1.000,\nvideo_100/102.m4s?t=1\n\
             #EXT-X-PART:DURATION=0.520,URI=\"video_100/103.0.m4s?t=1\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.480,URI=\"video_100/103.1.m4s?t=1\"\n\
             #EXTINF:1.000,\nvideo_100/103.m4s?t=1\n\
             #EXT-X-PART:DURATION=0.520,URI=\"video_100/104.0.m4s?t=1\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.480,URI=\"video_100/104.1.m4s?t=1\"\n\
             #EXTINF:1.000,\nvideo_100/104.m4s?t=1\n\
             #EXT-X-PART:DURATION=0.520,URI=\"video_100/105.0.m4s?t=1\",INDEPENDENT=YES\n\
             #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"video_100/105.1.m4s?t=1\"\n"
        );
        // The audio track: its own part durations and target, a program date-time 20 ms
        // earlier (where its first frame is), and no part of the open segment yet.
        let audio =
            render_cmaf_low_latency(&window, "audio0", 45_000, "", &|_| String::new()).unwrap();
        assert_eq!(
            audio,
            "#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-TARGETDURATION:1\n\
             #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.602\n\
             #EXT-X-PART-INF:PART-TARGET=0.534\n\
             #EXT-X-MEDIA-SEQUENCE:101\n#EXT-X-DISCONTINUITY-SEQUENCE:0\n\
             #EXT-X-MAP:URI=\"audio0_100/init.mp4\"\n\
             #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:01.980Z\n\
             #EXTINF:1.000,\naudio0_100/101.m4s\n\
             #EXT-X-PART:DURATION=0.533,URI=\"audio0_100/102.0.m4s\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.467,URI=\"audio0_100/102.1.m4s\"\n\
             #EXTINF:1.000,\naudio0_100/102.m4s\n\
             #EXT-X-PART:DURATION=0.533,URI=\"audio0_100/103.0.m4s\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.467,URI=\"audio0_100/103.1.m4s\"\n\
             #EXTINF:1.000,\naudio0_100/103.m4s\n\
             #EXT-X-PART:DURATION=0.533,URI=\"audio0_100/104.0.m4s\",INDEPENDENT=YES\n\
             #EXT-X-PART:DURATION=0.467,URI=\"audio0_100/104.1.m4s\"\n\
             #EXTINF:1.000,\naudio0_100/104.m4s\n\
             #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"audio0_100/105.0.m4s\"\n"
        );
        // A track the period does not have.
        assert!(
            render_cmaf_low_latency(&window, "audio1", 45_000, "", &|_| String::new()).is_none()
        );
        // The parts are served from the store under their URIs.
        assert_eq!(store.part("audio0_100", 103, 1).unwrap().data.len(), 11);
        assert_eq!(store.part("video_100", 105, 0).unwrap().data[0], 5);
        assert!(
            store.part("video_100", 101, 0).is_none(),
            "parts of the newest three only"
        );
    }

    #[test]
    fn low_latency_fmp4_playlist_starts_a_new_period_in_the_open_segment() {
        let store = crate::CmafStore::new(crate::CmafStoreConfig::new(3));
        let p = av_period(100, 0);
        for seq in 100..103 {
            push_av(
                &store,
                &p,
                seq,
                1_764_300_001_520 + (seq - 100) * 1000,
                true,
            );
        }
        // Another encoder: segment 103 starts period 103 (its parts only so far).
        let q = av_period(103, 1);
        push_av(&store, &q, 103, 1_764_300_005_020, false);
        let window = store.part_window();
        let ads = |seq: u64| {
            if seq == 101 {
                "#EXT-X-CUE-OUT:30.000\n".to_owned()
            } else {
                String::new()
            }
        };
        let text = render_cmaf_low_latency(&window, "video", 45_000, "", &ads).unwrap();
        assert!(
            text.contains(
                "#EXT-X-CUE-OUT:30.000\n#EXT-X-PART:DURATION=0.520,URI=\"video_100/101.0.m4s\""
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "video_100/102.m4s\n#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"video_103/init.mp4\"\n\
                 #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:04.500Z\n\
                 #EXT-X-PART:DURATION=0.520,URI=\"video_103/103.0.m4s\",INDEPENDENT=YES\n\
                 #EXT-X-PART:DURATION=0.480,URI=\"video_103/103.1.m4s\"\n\
                 #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"video_103/103.2.m4s\"\n"
            ),
            "{text}"
        );
        // The init segment of the new period is served while its first segment is open.
        assert!(store.init("video_103").is_some());
    }

    #[test]
    fn low_latency_fmp4_playlist_dates_a_segment_that_was_re_anchored() {
        let store = crate::CmafStore::new(crate::CmafStoreConfig::new(3));
        let p = av_period(100, 0);
        push_av(&store, &p, 100, 1_764_300_001_520, true);
        push_av(&store, &p, 101, 1_764_300_002_520, true);
        // Arrived 50 ms before the chain says: dated from its arrival.
        push_av(&store, &p, 102, 1_764_300_003_470, true);
        let window = store.part_window();
        let text =
            render_cmaf_low_latency(&window, "video", 45_000, "", &|_| String::new()).unwrap();
        assert_eq!(text.matches("PROGRAM-DATE-TIME").count(), 2, "{text}");
        assert!(
            text.contains(
                "video_100/101.m4s\n#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:02.950Z\n\
                 #EXT-X-PART:DURATION=0.520,URI=\"video_100/102.0.m4s\""
            ),
            "{text}"
        );
    }

    #[test]
    fn low_latency_fmp4_program_time_never_runs_ahead_of_arrival() {
        // Parts arrive 1 % faster than their durations say: the open segment's program time
        // is never later than its first part's arrival minus its duration.
        let store = crate::CmafStore::new(crate::CmafStoreConfig::new(10));
        let p = av_period(100, 0);
        for seq in 100..140 {
            let first = 1_764_300_001_520 + (seq - 100) * 990;
            push_av(&store, &p, seq, first, false);
            let open = store.part_window().open.unwrap();
            let arrived = std::time::UNIX_EPOCH + std::time::Duration::from_millis(first);
            assert!(
                open.program_time + std::time::Duration::from_millis(520) <= arrived,
                "{seq}"
            );
            push_av(&store, &p, seq, first, true);
        }
    }

    /// A period of [`cmaf_period`] with common encryption.
    fn drm_period(scheme: crate::cmaf::encrypt::Scheme, keys: usize) -> Arc<crate::cmaf::Period> {
        let mut p = (*cmaf_period(100, 0)).clone();
        p.drm = Some(crate::cmaf::encrypt::SharedEncryptor(Arc::new(
            crate::cmaf::encrypt::test_encryptor(scheme, keys, 8),
        )));
        Arc::new(p)
    }

    #[test]
    fn cenc_fmp4_playlist_has_key_tags_per_system_and_at_rotations() {
        use crate::cmaf::encrypt::Scheme;
        let p = drm_period(Scheme::Cenc, 2);
        // Four 4 s segments, key periods 0, 0, 1, 1.
        let segs: Vec<Arc<CmafSegment>> = (100..104)
            .map(|n| {
                let mut s = cmaf_segment(n, &p);
                s.drm_period = Some((n - 100) / 2);
                Arc::new(s)
            })
            .collect();
        let text = render_cmaf_media(&segs, "audio0", "?t=1").unwrap();
        let keys = |kid: &str, b64_pssh: &str| {
            format!(
                "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"drm/{kid}.key?t=1\",KEYID=0x{kid},\
                 KEYFORMAT=\"identity\",KEYFORMATVERSIONS=\"1\"\n\
                 #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,{b64_pssh}\",\
                 KEYID=0x{kid},KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\",\
                 KEYFORMATVERSIONS=\"1\"\n\
                 #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;charset=UTF-16;base64,qrs=\",\
                 KEYID=0x{kid},KEYFORMAT=\"com.microsoft.playready\",KEYFORMATVERSIONS=\"1\"\n"
            )
        };
        // The Widevine pssh: version 0, the system id, data `08 01`.
        let wv = "AAAAInBzc2gAAAAA7e+LqXnWSs6jyCfc1R0h7QAAAAIIAQ==";
        let k1 = keys("01010101010101010101010101010101", wv);
        let k2 = keys("02020202020202020202020202020202", wv);
        assert_eq!(
            text,
            format!(
                "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:100\n\
                 #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXT-X-MAP:URI=\"audio0_100/init-0.mp4?t=1\"\n\
                 {k1}#EXTINF:4.000,\naudio0_100/100.m4s?t=1\n#EXTINF:4.000,\naudio0_100/101.m4s?t=1\n\
                 #EXT-X-MAP:URI=\"audio0_100/init-1.mp4?t=1\"\n{k2}#EXTINF:4.000,\naudio0_100/102.m4s?t=1\n#EXTINF:4.000,\naudio0_100/103.m4s?t=1\n"
            )
        );
        // The multivariant playlist names the newest key period as session keys.
        let master = render_cmaf_master(&segs[3], &[], "?t=1");
        assert_eq!(master.matches("#EXT-X-SESSION-KEY:").count(), 3, "{master}");
        assert!(master.contains("URI=\"drm/02020202020202020202020202020202.key?t=1\""));
        // cbcs is SAMPLE-AES.
        let p = drm_period(Scheme::Cbcs, 1);
        let mut s = cmaf_segment(100, &p);
        s.drm_period = Some(0);
        let text = render_cmaf_media(&[Arc::new(s)], "audio0", "").unwrap();
        assert_eq!(text.matches("METHOD=SAMPLE-AES,").count(), 3, "{text}");
        // A clear output has none of it.
        let clear = render_cmaf_media(
            &[Arc::new(cmaf_segment(100, &cmaf_period(100, 0)))],
            "audio0",
            "",
        )
        .unwrap();
        assert!(!clear.contains("KEY"), "{clear}");
    }

    #[test]
    fn low_latency_parts_of_an_encrypted_segment_follow_its_key_tags() {
        use crate::cmaf::encrypt::Scheme;
        let store = crate::CmafStore::new(crate::CmafStoreConfig::new(10));
        let mut p = (*av_period(100, 0)).clone();
        p.drm = Some(crate::cmaf::encrypt::SharedEncryptor(Arc::new(
            crate::cmaf::encrypt::test_encryptor(Scheme::Cbcs, 1, 0),
        )));
        let p = Arc::new(p);
        // One complete segment and the first part of the next.
        push_av(&store, &p, 100, 1_764_300_001_520, true);
        push_av(&store, &p, 101, 1_764_300_002_520, false);
        let window = store.part_window();
        let text =
            render_cmaf_low_latency(&window, "video", 45_000, "", &|_| String::new()).unwrap();
        let key = text
            .find("#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"drm/")
            .unwrap();
        let part = text.find("#EXT-X-PART:").unwrap();
        assert!(key < part, "{text}");
        // One key period: the tags once.
        assert_eq!(text.matches("#EXT-X-KEY:").count(), 3, "{text}");
    }

    /// A period whose keys come from a key provider (CPIX): Widevine and PlayReady `pssh`
    /// boxes per key, FairPlay `skd://` URIs, a fixed IV for the second key.
    fn provider_period(systems: Vec<crate::cmaf::encrypt::DrmSystem>) -> Arc<crate::cmaf::Period> {
        use crate::cmaf::boxes::pssh_box;
        use crate::cmaf::encrypt::{
            ContentKey, DrmSystem, MapSource, PLAYREADY_SYSTEM_ID, PeriodKey, Scheme,
            WIDEVINE_SYSTEM_ID, source_encryptor,
        };
        let key = |n: u8| {
            PeriodKey::new(
                ContentKey::new([n; 16], [0x40 + n; 16]),
                vec![
                    (
                        DrmSystem::Widevine,
                        pssh_box(&WIDEVINE_SYSTEM_ID, &[], &[0x12, n]),
                    ),
                    (
                        DrmSystem::PlayReady,
                        pssh_box(&PLAYREADY_SYSTEM_ID, &[[n; 16]], &[0xaa, n]),
                    ),
                ],
                vec![(DrmSystem::FairPlay, format!("skd://fps.example/key/{n}"))],
                (n == 2).then_some([0x5a; 16]),
            )
        };
        let enc = source_encryptor(
            Scheme::Cbcs,
            8,
            systems,
            MapSource::new(vec![(0, key(1)), (1, key(2))]),
            [0; 16],
        );
        enc.prepare(0).unwrap();
        enc.prepare(1).unwrap();
        let mut p = (*cmaf_period(100, 0)).clone();
        p.drm = Some(crate::cmaf::encrypt::SharedEncryptor(Arc::new(enc)));
        Arc::new(p)
    }

    /// FairPlay (AD-67): the `skd://` key URI of the provider, `SAMPLE-AES` (cbcs), the
    /// FairPlay key format and the provider's IV when it fixed one; Widevine and PlayReady
    /// from the provider's boxes next to it; the multivariant playlist repeats them as
    /// session keys.
    #[test]
    fn fairplay_playlist_golden() {
        use crate::cmaf::encrypt::DrmSystem;
        let p = provider_period(vec![
            DrmSystem::FairPlay,
            DrmSystem::Widevine,
            DrmSystem::PlayReady,
        ]);
        let segs: Vec<Arc<CmafSegment>> = (100..102)
            .map(|n| {
                let mut s = cmaf_segment(n, &p);
                s.drm_period = Some(n - 100);
                Arc::new(s)
            })
            .collect();
        let text = render_cmaf_media(&segs, "audio0", "?t=1").unwrap();
        let expected = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:100\n\
#EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXT-X-MAP:URI=\"audio0_100/init-0.mp4?t=1\"\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://fps.example/key/1\",KEYID=0x01010101010101010101010101010101,KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"data:text/plain;base64,AAAAInBzc2gAAAAA7e+LqXnWSs6jyCfc1R0h7QAAAAISAQ==\",KEYID=0x01010101010101010101010101010101,KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\",KEYFORMATVERSIONS=\"1\"\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"data:text/plain;charset=UTF-16;base64,qgE=\",KEYID=0x01010101010101010101010101010101,KEYFORMAT=\"com.microsoft.playready\",KEYFORMATVERSIONS=\"1\"\n\
#EXTINF:4.000,\naudio0_100/100.m4s?t=1\n\
#EXT-X-MAP:URI=\"audio0_100/init-1.mp4?t=1\"\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://fps.example/key/2\",IV=0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a,KEYID=0x02020202020202020202020202020202,KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"data:text/plain;base64,AAAAInBzc2gAAAAA7e+LqXnWSs6jyCfc1R0h7QAAAAISAg==\",KEYID=0x02020202020202020202020202020202,KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\",KEYFORMATVERSIONS=\"1\"\n\
#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"data:text/plain;charset=UTF-16;base64,qgI=\",KEYID=0x02020202020202020202020202020202,KEYFORMAT=\"com.microsoft.playready\",KEYFORMATVERSIONS=\"1\"\n\
#EXTINF:4.000,\naudio0_100/101.m4s?t=1\n";
        assert_eq!(text, expected);
        let master = render_cmaf_master(&segs[1], &[], "?t=1");
        assert!(
            master.contains(
                "#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://fps.example/key/2\",IV=0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a,KEYID=0x02020202020202020202020202020202,KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n"
            ),
            "{master}"
        );
        // A key period whose key is unknown has no key tags at all (never a wrong key).
        let enc = p.drm.as_ref().unwrap();
        assert_eq!(drm_key_tags(enc, 7, "EXT-X-KEY", ""), "");
    }

    /// A provider key URI that could break the line is never written, even if it got this far.
    #[test]
    fn unsafe_provider_key_uris_are_not_written() {
        use crate::cmaf::encrypt::{
            ContentKey, DrmSystem, MapSource, PeriodKey, Scheme, is_safe_key_uri, source_encryptor,
        };
        assert!(is_safe_key_uri("skd://a/b", DrmSystem::FairPlay));
        assert!(!is_safe_key_uri("https://a/b", DrmSystem::FairPlay));
        assert!(!is_safe_key_uri(
            "skd://a\r\n#EXT-X-ENDLIST",
            DrmSystem::FairPlay
        ));
        assert!(!is_safe_key_uri("a\"b", DrmSystem::Widevine));
        assert!(!is_safe_key_uri("", DrmSystem::Widevine));
        assert!(!is_safe_key_uri(&"a".repeat(1025), DrmSystem::Widevine));
        let key = PeriodKey::new(
            ContentKey::new([1; 16], [2; 16]),
            Vec::new(),
            vec![(DrmSystem::FairPlay, "skd://k\n#EXT-X-ENDLIST".into())],
            None,
        );
        let enc = source_encryptor(
            Scheme::Cbcs,
            0,
            vec![DrmSystem::FairPlay],
            MapSource::new(vec![(0, key)]),
            [0; 16],
        );
        enc.prepare(0).unwrap();
        assert_eq!(drm_key_tags(&enc, 0, "EXT-X-KEY", ""), "");
    }
}
