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

use std::fmt::Write as _;
use std::sync::Arc;

use crate::cutter::PTS_HZ;
use crate::store::StoredSegment;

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

/// Renders the media playlist for `segments` (oldest first, as returned by
/// [`SegmentStore::playlist_segments`](crate::SegmentStore::playlist_segments)). `uri_suffix`
/// is appended to every segment URI as is (for example `?token=abc`; empty for none).
#[must_use]
pub fn render(segments: &[Arc<StoredSegment>], uri_suffix: &str) -> String {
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
    for s in segments {
        if s.segment.discontinuity {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        let ms = millis(s.segment.duration_90k);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", ms / 1000, ms % 1000);
        let _ = writeln!(out, "{}{uri_suffix}", segment_uri(s.sequence));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cutter::Segment;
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
}
