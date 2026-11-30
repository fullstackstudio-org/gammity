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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
