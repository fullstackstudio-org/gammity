//! HLS media playlists for recorded segments (DVR catch-up and timeshift, AD-19).
//!
//! Three kinds, all protocol version 3 with TS segments named by their wall-clock start in
//! Unix milliseconds (`{start_ms}.ts`):
//!
//! - **VOD** (`EXT-X-PLAYLIST-TYPE:VOD`, `EXT-X-ENDLIST`): a closed range.
//! - **EVENT** (`EXT-X-PLAYLIST-TYPE:EVENT`): from a start time to the live edge; it only
//!   grows, so the media sequence never changes.
//! - **Sliding**: a short window that moves with time (timeshift); the media sequence is the
//!   archive sequence of the first listed segment and `EXT-X-DISCONTINUITY-SEQUENCE` counts
//!   the discontinuities before it.
//!
//! ```text
//! #EXTM3U
//! #EXT-X-VERSION:3
//! #EXT-X-TARGETDURATION:6
//! #EXT-X-MEDIA-SEQUENCE:120
//! #EXT-X-DISCONTINUITY-SEQUENCE:0
//! #EXT-X-PLAYLIST-TYPE:VOD
//! #EXT-X-PROGRAM-DATE-TIME:2026-11-30T12:00:00.000Z
//! #EXTINF:6.000,
//! 1795953600000.ts
//! #EXT-X-DISCONTINUITY
//! #EXT-X-PROGRAM-DATE-TIME:2026-11-30T12:05:00.000Z
//! #EXTINF:6.000,
//! 1795953900000.ts
//! #EXT-X-ENDLIST
//! ```
//!
//! `EXT-X-PROGRAM-DATE-TIME` is written on the first segment and after every discontinuity.
//! With encryption (AD-26) every segment gets its own `#EXT-X-KEY` line with the key period's
//! URI (`key/{period}.key` plus the URI suffix) and an explicit `IV`, so the IV does not depend
//! on the playlist a segment is listed in.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cmaf::{CmafSegment, TrackKind};
use crate::cutter::PTS_HZ;
use crate::hls_playlist::key_uri;
use crate::mpd::xs_datetime;

/// The kind of an archive playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchivePlaylistKind {
    /// A closed range: `EXT-X-PLAYLIST-TYPE:VOD` and `EXT-X-ENDLIST`.
    Vod,
    /// From a start time to the live edge: `EXT-X-PLAYLIST-TYPE:EVENT`.
    Event,
    /// A moving window (no playlist type, no end).
    Sliding,
}

/// The key of an encrypted archive segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveKey {
    /// Key period (`floor(start_s / rotate_s)`).
    pub period: u64,
    /// The explicit IV of the segment.
    pub iv: [u8; 16],
}

/// One recorded segment as a playlist lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveSegment {
    /// Wall-clock start, Unix ms (also the file name).
    pub start_ms: i64,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u32,
    /// A discontinuity (new timeline or a gap) comes before this segment.
    pub discontinuity: bool,
    /// The key, when the segment is served encrypted.
    pub key: Option<ArchiveKey>,
}

/// An archive playlist to render.
#[derive(Debug, Clone, Copy)]
pub struct ArchivePlaylist<'a> {
    /// The kind.
    pub kind: ArchivePlaylistKind,
    /// `EXT-X-MEDIA-SEQUENCE`: the archive sequence of the first segment.
    pub media_sequence: u64,
    /// `EXT-X-DISCONTINUITY-SEQUENCE`: discontinuities before the first segment.
    pub discontinuity_sequence: u64,
    /// The segments, oldest first.
    pub segments: &'a [ArchiveSegment],
    /// Appended to every segment and key URI as is (`?token=...`, or empty).
    pub uri_suffix: &'a str,
}

/// The URI of an archived segment, relative to the playlist.
#[must_use]
pub fn archive_segment_uri(start_ms: i64) -> String {
    format!("{start_ms}.ts")
}

/// Duration in whole milliseconds, rounded to nearest.
fn millis(duration_90k: u32) -> u64 {
    (u64::from(duration_90k) * 1000 + PTS_HZ / 2) / PTS_HZ
}

fn wall(start_ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(start_ms).unwrap_or(0))
}

/// Renders `p`.
#[must_use]
pub fn render_archive(p: &ArchivePlaylist<'_>) -> String {
    let mut out = String::with_capacity(200 + p.segments.len() * (70 + 2 * p.uri_suffix.len()));
    out.push_str("#EXTM3U\n#EXT-X-VERSION:3\n");
    let target = p
        .segments
        .iter()
        .map(|s| millis(s.duration_90k).div_ceil(1000))
        .max()
        .unwrap_or(1)
        .max(1);
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{target}");
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{}", p.media_sequence);
    let _ = writeln!(
        out,
        "#EXT-X-DISCONTINUITY-SEQUENCE:{}",
        p.discontinuity_sequence
    );
    match p.kind {
        ArchivePlaylistKind::Vod => out.push_str("#EXT-X-PLAYLIST-TYPE:VOD\n"),
        ArchivePlaylistKind::Event => out.push_str("#EXT-X-PLAYLIST-TYPE:EVENT\n"),
        ArchivePlaylistKind::Sliding => {}
    }
    for (i, s) in p.segments.iter().enumerate() {
        // A sliding window keeps the tag of its first segment: the discontinuity sequence
        // counts only the ones before it. A playlist that starts here has nothing to break.
        let disc = s.discontinuity && (i > 0 || p.kind == ArchivePlaylistKind::Sliding);
        if disc {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        if i == 0 || disc {
            let _ = writeln!(
                out,
                "#EXT-X-PROGRAM-DATE-TIME:{}",
                xs_datetime(wall(s.start_ms))
            );
        }
        if let Some(key) = &s.key {
            let _ = write!(
                out,
                "#EXT-X-KEY:METHOD=AES-128,URI=\"{}{}\",IV=0x",
                key_uri(key.period),
                p.uri_suffix
            );
            for b in key.iv {
                let _ = write!(out, "{b:02X}");
            }
            out.push('\n');
        }
        let ms = millis(s.duration_90k);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", ms / 1000, ms % 1000);
        let _ = writeln!(out, "{}{}", archive_segment_uri(s.start_ms), p.uri_suffix);
    }
    if p.kind == ArchivePlaylistKind::Vod {
        out.push_str("#EXT-X-ENDLIST\n");
    }
    out
}

// ---- fMP4 catch-up (AD-68) --------------------------------------------------------------

/// One recorded segment of an fMP4 catch-up manifest (DASH, HLS-fMP4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fmp4Segment {
    /// Wall-clock start, Unix ms (also the fragment name, `{track}/{start_ms}.m4s`).
    pub start_ms: i64,
    /// Start on the archive timeline (90 kHz, [`crate::cmaf::archive::segment_time`]).
    pub time_90k: u64,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u32,
    /// The key period of its common encryption (AD-67), when the catch-up encrypts.
    pub drm_period: Option<u64>,
}

/// What a manifest needs of the segment a period is named after: its tracks (names, codecs,
/// init segments), protection, start on the archive timeline and bit rates. Small; kept per
/// period, so a manifest needs no remux of a period it has seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fmp4PeriodInfo {
    /// The period of the segment's remux.
    pub period: Arc<crate::cmaf::Period>,
    /// Its start on the archive timeline (`presentationTimeOffset`).
    pub start_90k: u64,
    /// Its key period, when encrypted.
    pub drm_period: Option<u64>,
    /// The bit rate of each track (from the segment's fragments), at least 1000.
    pub bandwidths: Vec<u64>,
}

impl Fmp4PeriodInfo {
    /// The description of a remuxed segment.
    #[must_use]
    pub fn of(seg: &CmafSegment) -> Self {
        let bandwidths = seg
            .period
            .tracks
            .iter()
            .zip(&seg.fragments)
            .map(|(t, f)| {
                (f.data.len() as u64 * 8 * u64::from(t.timescale))
                    .checked_div(f.duration)
                    .unwrap_or(0)
                    .max(1000)
            })
            .collect();
        Self {
            period: Arc::clone(&seg.period),
            start_90k: seg.start_90k,
            drm_period: seg.drm_period,
            bandwidths,
        }
    }

    /// Approximate memory held (the init segments).
    #[must_use]
    pub fn memory(&self) -> usize {
        256 + self
            .period
            .tracks
            .iter()
            .map(|t| t.init.len() + 256)
            .sum::<usize>()
    }
}

/// One period of an fMP4 catch-up manifest: a run of segments with one timeline and one
/// decoder configuration.
#[derive(Debug, Clone, Copy)]
pub struct Fmp4Period<'a> {
    /// The remux of the period's first segment: its tracks (names, codecs, init segments),
    /// its protection and its start on the archive timeline (`presentationTimeOffset`).
    pub first: &'a Fmp4PeriodInfo,
    /// The segments, oldest first (the first one is the segment `first` was made from).
    pub segments: &'a [Fmp4Segment],
    /// `Period@start` in seconds.
    pub start_s: f64,
}

impl Fmp4Period<'_> {
    /// The wall-clock start of the segment [`Self::first`] was made from, Unix ms: the
    /// period's id and the name of its init segments (`{track}/init-{from}.mp4`). Usually
    /// the first listed segment; a sliding window names its first period after the start of
    /// the run, which may lie before the window.
    #[must_use]
    pub fn from_ms(&self) -> i64 {
        i64::try_from(self.first.period.id).unwrap_or(0)
    }

    /// The duration of its segments in seconds.
    #[must_use]
    pub fn duration_s(&self) -> f64 {
        self.segments
            .iter()
            .map(|s| f64::from(s.duration_90k))
            .sum::<f64>()
            / PTS_HZ as f64
    }
}

/// An fMP4 catch-up manifest to render.
#[derive(Debug, Clone, Copy)]
pub struct Fmp4Manifest<'a> {
    /// VOD (a closed range), EVENT (from a start to the live edge) or a sliding window.
    pub kind: ArchivePlaylistKind,
    /// The periods, oldest first.
    pub periods: &'a [Fmp4Period<'a>],
    /// Appended to every URI as is (`?token=...`, or empty).
    pub uri_suffix: &'a str,
    /// HLS: `EXT-X-MEDIA-SEQUENCE` (the archive sequence of the first segment).
    pub media_sequence: u64,
    /// HLS: `EXT-X-DISCONTINUITY-SEQUENCE`.
    pub discontinuity_sequence: u64,
    /// DASH, dynamic kinds: the current time (`publishTime`, `UTCTiming`).
    pub now: SystemTime,
    /// DASH, dynamic kinds: how far the presentation lags behind the wall clock, seconds
    /// (`availabilityStartTime` is the Unix epoch plus this).
    pub delay_s: u64,
    /// DASH, dynamic kinds: `timeShiftBufferDepth` in seconds.
    pub depth_s: f64,
}

impl Fmp4Manifest<'_> {
    /// The longest segment, rounded up to whole seconds (at least 1).
    #[must_use]
    pub fn target_s(&self) -> u64 {
        self.periods
            .iter()
            .flat_map(|p| p.segments)
            .map(|s| millis(s.duration_90k).div_ceil(1000))
            .max()
            .unwrap_or(1)
            .max(1)
    }
}

/// The URI of a fragment relative to its track directory.
#[must_use]
pub fn fragment_uri(start_ms: i64) -> String {
    format!("{start_ms}.m4s")
}

/// The URI of an init segment relative to its track directory: the init segment of the
/// segment that starts at `from_ms`.
#[must_use]
pub fn fragment_init_uri(from_ms: i64) -> String {
    format!("init-{from_ms}.mp4")
}

/// Peak bit rate of track `index` of a period, from the fragments of its first segment.
#[must_use]
pub fn fmp4_bandwidth(period: &Fmp4Period<'_>, index: usize) -> u64 {
    period.first.bandwidths.get(index).copied().unwrap_or(1000)
}

/// The multivariant playlist of an HLS-fMP4 catch-up: one variant (the video track, else the
/// first audio track) with the audio tracks as renditions of the group `aud`, from the tracks
/// of the newest period. `media` is the file name of the media playlists below each track's
/// HLS directory (`{track}.hls/{media}`).
#[must_use]
pub fn render_fmp4_master(m: &Fmp4Manifest<'_>, media: &str) -> String {
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    let Some(period) = m.periods.last() else {
        return out;
    };
    let first = period.first;
    if let (Some(enc), Some(p)) = (&first.period.drm, first.drm_period) {
        out.push_str(&crate::hls_playlist::drm_key_tags(
            enc,
            p,
            "EXT-X-SESSION-KEY",
            m.uri_suffix,
        ));
    }
    let tracks = &first.period.tracks;
    let video = tracks.iter().position(|t| t.kind == TrackKind::Video);
    let audio: Vec<usize> = (0..tracks.len())
        .filter(|&i| tracks[i].kind == TrackKind::Audio)
        .collect();
    let Some(main) = video.or_else(|| audio.first().copied()) else {
        return out;
    };
    let suffix = m.uri_suffix;
    let with_audio_group = video.is_some() && !audio.is_empty();
    if with_audio_group {
        for (n, &i) in audio.iter().enumerate() {
            let t = &tracks[i];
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
            let _ = writeln!(out, ",URI=\"{}.hls/{media}{suffix}\"", t.name);
        }
    }
    let main_track = &tracks[main];
    let mut codecs = vec![main_track.codecs.clone()];
    let mut total = fmp4_bandwidth(period, main);
    if with_audio_group {
        codecs.push(tracks[audio[0]].codecs.clone());
        total += audio
            .iter()
            .map(|&i| fmp4_bandwidth(period, i))
            .max()
            .unwrap_or(0);
    }
    let _ = write!(
        out,
        "#EXT-X-STREAM-INF:BANDWIDTH={total},CODECS=\"{}\"",
        codecs.join(",")
    );
    if let Some((w, h)) = main_track.entry.dimensions() {
        let _ = write!(out, ",RESOLUTION={w}x{h}");
    }
    if with_audio_group {
        out.push_str(",AUDIO=\"aud\"");
    }
    let _ = writeln!(out, "\n{}.hls/{media}{suffix}", main_track.name);
    out
}

/// The media playlist (version 7) of track `track` (`video`, `audio0`, ...) of an HLS-fMP4
/// catch-up, relative to the track's directory: `#EXT-X-MAP` with the init segment of each
/// period's first segment (and, with rotating DRM keys, of the first segment of each key
/// period), `#EXT-X-DISCONTINUITY` between periods, `EXT-X-PROGRAM-DATE-TIME` on the first
/// segment of every period, the common encryption key tags where the key period changes.
/// Periods without the track are left out. `None` when no period has it.
#[must_use]
pub fn render_fmp4_media(m: &Fmp4Manifest<'_>, track: &str) -> Option<String> {
    let with: Vec<&Fmp4Period<'_>> = m
        .periods
        .iter()
        .filter(|p| p.first.period.track_named(track).is_some())
        .collect();
    with.first()?;
    let suffix = m.uri_suffix;
    let mut out = String::with_capacity(
        200 + with.iter().map(|p| p.segments.len()).sum::<usize>() * (60 + suffix.len()),
    );
    out.push_str("#EXTM3U\n#EXT-X-VERSION:7\n");
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{}", m.target_s());
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{}", m.media_sequence);
    let _ = writeln!(
        out,
        "#EXT-X-DISCONTINUITY-SEQUENCE:{}",
        m.discontinuity_sequence
    );
    match m.kind {
        ArchivePlaylistKind::Vod => out.push_str("#EXT-X-PLAYLIST-TYPE:VOD\n"),
        ArchivePlaylistKind::Event => out.push_str("#EXT-X-PLAYLIST-TYPE:EVENT\n"),
        ArchivePlaylistKind::Sliding => {}
    }
    for (n, p) in with.iter().enumerate() {
        let drm = p.first.period.drm.as_ref();
        let rotating = drm.is_some_and(|e| e.rotates());
        let mut key: Option<u64> = None;
        let mut map_key: Option<u64> = None;
        for (i, s) in p.segments.iter().enumerate() {
            if i == 0 {
                if n > 0 {
                    out.push_str("#EXT-X-DISCONTINUITY\n");
                }
                // The period's init segment, unless a rotating key moved on since it was made.
                let from = if rotating && p.first.drm_period != s.drm_period {
                    s.start_ms
                } else {
                    p.from_ms()
                };
                let _ = writeln!(
                    out,
                    "#EXT-X-MAP:URI=\"{}{suffix}\"",
                    fragment_init_uri(from)
                );
                map_key = s.drm_period;
                let _ = writeln!(
                    out,
                    "#EXT-X-PROGRAM-DATE-TIME:{}",
                    xs_datetime(wall(s.start_ms))
                );
            } else if rotating && s.drm_period != map_key {
                // A new key: the init segment that names it.
                let _ = writeln!(
                    out,
                    "#EXT-X-MAP:URI=\"{}{suffix}\"",
                    fragment_init_uri(s.start_ms)
                );
                map_key = s.drm_period;
            }
            if let (Some(enc), Some(period)) = (drm, s.drm_period)
                && key != Some(period)
            {
                out.push_str(&crate::hls_playlist::drm_key_tags(
                    enc,
                    period,
                    "EXT-X-KEY",
                    suffix,
                ));
                key = Some(period);
            }
            let ms = millis(s.duration_90k);
            let _ = writeln!(out, "#EXTINF:{}.{:03},", ms / 1000, ms % 1000);
            let _ = writeln!(out, "{}{suffix}", fragment_uri(s.start_ms));
        }
    }
    if m.kind == ArchivePlaylistKind::Vod {
        out.push_str("#EXT-X-ENDLIST\n");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_796_040_000_000; // 2026-11-30T12:00:00Z

    fn seg(start_ms: i64, disc: bool) -> ArchiveSegment {
        ArchiveSegment {
            start_ms,
            duration_90k: 540_000,
            discontinuity: disc,
            key: None,
        }
    }

    #[test]
    fn vod_playlist_has_type_end_and_dates_at_discontinuities() {
        let segs = [seg(T, true), seg(T + 6000, false), seg(T + 60_000, true)];
        let text = render_archive(&ArchivePlaylist {
            kind: ArchivePlaylistKind::Vod,
            media_sequence: 42,
            discontinuity_sequence: 0,
            segments: &segs,
            uri_suffix: "?token=a",
        });
        assert_eq!(
            text,
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:42\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n\
             #EXT-X-PROGRAM-DATE-TIME:2026-11-30T12:00:00.000Z\n#EXTINF:6.000,\n\
             1796040000000.ts?token=a\n#EXTINF:6.000,\n1796040006000.ts?token=a\n\
             #EXT-X-DISCONTINUITY\n#EXT-X-PROGRAM-DATE-TIME:2026-11-30T12:01:00.000Z\n\
             #EXTINF:6.000,\n1796040060000.ts?token=a\n#EXT-X-ENDLIST\n"
        );
    }

    #[test]
    fn sliding_playlist_keeps_the_first_discontinuity_and_has_no_type() {
        let segs = [seg(T, true), seg(T + 6000, false)];
        let text = render_archive(&ArchivePlaylist {
            kind: ArchivePlaylistKind::Sliding,
            media_sequence: 7,
            discontinuity_sequence: 3,
            segments: &segs,
            uri_suffix: "",
        });
        assert!(text.contains("#EXT-X-DISCONTINUITY-SEQUENCE:3\n#EXT-X-DISCONTINUITY\n"));
        assert!(!text.contains("PLAYLIST-TYPE"));
        assert!(!text.contains("ENDLIST"));
    }

    #[test]
    fn event_playlist_has_its_type_and_no_end() {
        let segs = [seg(T, false)];
        let text = render_archive(&ArchivePlaylist {
            kind: ArchivePlaylistKind::Event,
            media_sequence: 1,
            discontinuity_sequence: 0,
            segments: &segs,
            uri_suffix: "",
        });
        assert!(text.contains("#EXT-X-PLAYLIST-TYPE:EVENT\n"));
        assert!(!text.contains("ENDLIST"));
    }

    #[test]
    fn encrypted_segments_carry_their_own_iv() {
        let mut a = seg(T, false);
        a.key = Some(ArchiveKey {
            period: 498_900,
            iv: [0xab; 16],
        });
        let text = render_archive(&ArchivePlaylist {
            kind: ArchivePlaylistKind::Vod,
            media_sequence: 1,
            discontinuity_sequence: 0,
            segments: &[a],
            uri_suffix: "?token=x",
        });
        assert!(text.contains(
            "#EXT-X-KEY:METHOD=AES-128,URI=\"key/498900.key?token=x\",IV=0xABABABABABABABABABABABABABABABAB\n#EXTINF:6.000,\n"
        ));
    }
}
