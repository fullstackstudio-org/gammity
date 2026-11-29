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

use std::fmt::Write as _;
use std::sync::Arc;

use crate::cmaf::{CmafSegment, TrackKind};
use crate::cutter::PTS_HZ;
use crate::store::StoredSegment;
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

/// The `#EXT-X-KEY` line of `period` (with an explicit IV when `iv` is set).
fn key_line(out: &mut String, period: u64, iv: Option<u64>, uri_suffix: &str) {
    let _ = write!(
        out,
        "#EXT-X-KEY:METHOD=AES-128,URI=\"{}{uri_suffix}\"",
        key_uri(period)
    );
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
            key_line(&mut out, period, None, uri_suffix);
            key = Some(period);
        }
        out.push_str(&before(s.sequence));
        let ms = millis(s.segment.duration_90k);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", ms / 1000, ms % 1000);
        let _ = writeln!(out, "{}{uri_suffix}", segment_uri(s.sequence));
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
    for (implied, (s, t, f)) in (first.sequence..).zip(listed.iter()) {
        if current != Some(s.period.id) {
            if current.is_some() {
                out.push_str("#EXT-X-DISCONTINUITY\n");
            }
            if key.take().is_some() {
                // The init segment is clear: no key may apply to the `EXT-X-MAP`.
                out.push_str("#EXT-X-KEY:METHOD=NONE\n");
            }
            let _ = writeln!(out, "#EXT-X-MAP:URI=\"{}/init.mp4{uri_suffix}\"", t.key);
            current = Some(s.period.id);
        }
        if let Some(period) = s.key_period {
            let wanted = (period, (s.sequence != implied).then_some(s.sequence));
            if key != Some(wanted) {
                key_line(&mut out, wanted.0, wanted.1, uri_suffix);
                key = Some(wanted);
            }
        }
        out.push_str(&before(s.sequence));
        let d = ms(t, f);
        let _ = writeln!(out, "#EXTINF:{}.{:03},", d / 1000, d % 1000);
        let _ = writeln!(out, "{}/{}.m4s{uri_suffix}", t.key, s.sequence);
    }
    Some(out)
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
}
