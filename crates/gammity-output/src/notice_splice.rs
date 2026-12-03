//! The notice stream of the per-viewer limit (`on_limit: "notice"`) on HLS and DASH.
//!
//! HLS and DASH clients have no connection to switch: their session is a series of
//! requests (see [`crate::segmented::ClientSessions`]). When the limit picks such a session,
//! the output switches it at once (a client may not ask for anything within the grace the
//! core gives): a session of the notice stream opens for the same client and takes its place,
//! and from then on the same URLs (same token) answer with the notice stream spliced in:
//!
//! - HLS: every media playlist of the session continues its media sequence. It lists the old
//!   segments up to the switch (while the old output still has them), then
//!   `#EXT-X-DISCONTINUITY` and the segments of the notice stream's own HLS output (same
//!   container), numbered on after the old ones, with a correct `EXT-X-DISCONTINUITY-SEQUENCE`
//!   once the old segments are gone. Encrypted old segments are followed by
//!   `#EXT-X-KEY:METHOD=NONE`; fMP4 gets the notice's `#EXT-X-MAP` after the discontinuity.
//!   The notice files are served below the session's own base path (`notice/{sequence}.ts`,
//!   `notice/{track}/init.mp4`, `notice/{track}/{sequence}.m4s`), so the viewer's token
//!   still admits them. Subtitle playlists end (`#EXT-X-ENDLIST`) at the switch: the notice
//!   has no subtitles. The multivariant playlist stays the old output's.
//! - DASH: the manifest keeps the old periods up to the switch and continues with one period
//!   per period of the notice stream's DASH output, starting where the last old segment ends
//!   ([`gammity_segment::mpd::render_spliced`]); the notice files are again below
//!   `notice/`.
//!
//! After `notice_s` the notice session ends, and the next request is refused (403) as for a
//! session that `kill_oldest` ended.
//!
//! What cannot be spliced ends as `kill_oldest` (the output never asks to switch, or its
//! planner declines): an old output that is an ABR ladder (`variants`) or low-latency HLS
//! (blocking playlist reloads and parts would need the notice output's parts in the
//! session's numbering); a notice stream without a running HLS output of the same container
//! (DASH: without a DASH output), or whose output is a ladder, low-latency, encrypted, DRM
//! protected or cannot be remuxed, or has no segments yet (an idle on-demand output).

use std::sync::Arc;
use std::time::SystemTime;

use crate::dash::DashEndpoint;
use crate::hls::HlsEndpoint;

/// The directory below a base path that holds the notice files of a switched session.
pub const NOTICE_DIR: &str = "notice";

/// How an output splices the notice stream into a switched session.
#[derive(Debug)]
pub(crate) enum NoticePlan {
    /// HLS.
    Hls(HlsSplice),
    /// DASH.
    Dash(DashSplice),
}

/// Where the notice stream is spliced into an HLS session.
#[derive(Debug)]
pub(crate) struct HlsSplice {
    /// The notice stream's HLS output.
    pub notice: Arc<HlsEndpoint>,
    /// The splice point.
    pub at: SpliceAt,
}

/// Where the notice stream is spliced into a DASH session.
#[derive(Debug)]
pub(crate) struct DashSplice {
    /// The notice stream's DASH output.
    pub notice: Arc<DashEndpoint>,
    /// The newest segment of the old output at the switch: the last one listed.
    pub last_old: u64,
    /// The first notice segment listed.
    pub first_notice: u64,
    /// The start of `first_notice` on the notice stream's 90 kHz timeline.
    pub from_90k: u64,
    /// Where it starts on the old manifest's timeline (seconds): the end of `last_old`.
    pub at_secs: f64,
    /// The old manifest's `availabilityStartTime`.
    pub availability_start: SystemTime,
}

/// The splice point of an HLS session, taken at the switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SpliceAt {
    /// The newest segment of the old output at the switch (its sequence number): the last
    /// old segment listed.
    pub last_old: u64,
    /// The discontinuity sequence number of `last_old` in the old playlists (its own
    /// discontinuity included).
    pub old_disc: u64,
    /// The first notice segment listed (its sequence number in the notice output).
    pub first_notice: u64,
    /// The discontinuity sequence number of `first_notice` in the notice output.
    pub notice_disc: u64,
}

/// One segment of a parsed media playlist.
#[derive(Debug)]
struct Entry<'a> {
    /// Its tags, in order (`#EXTINF`, `#EXT-X-DISCONTINUITY`, `#EXT-X-MAP`, ...).
    tags: Vec<&'a str>,
    uri: &'a str,
    /// Its sequence number as the file name tells (`{n}.ts`, `{track}/{n}.m4s`).
    sequence: Option<u64>,
    /// Its own tags include `#EXT-X-DISCONTINUITY`.
    discontinuity: bool,
    /// Its discontinuity sequence number.
    disc_number: u64,
    /// The `#EXT-X-MAP` line in effect.
    map: Option<&'a str>,
    /// An encryption key is in effect (an `#EXT-X-KEY` other than `METHOD=NONE`).
    keyed: bool,
}

/// A parsed media playlist.
#[derive(Debug, Default)]
struct Parsed<'a> {
    version: u32,
    target: u64,
    media_sequence: u64,
    disc_sequence: u64,
    /// Other playlist tags worth keeping (`#EXT-X-INDEPENDENT-SEGMENTS`).
    extra: Vec<&'a str>,
    entries: Vec<Entry<'a>>,
}

fn tag_name(line: &str) -> &str {
    line.split_once(':').map_or(line, |(name, _)| name)
}

fn tag_value<T: std::str::FromStr>(line: &str) -> Option<T> {
    line.split_once(':')?.1.trim().parse().ok()
}

/// The sequence number in a segment URI: the file name up to its first `.`.
fn uri_sequence(uri: &str) -> Option<u64> {
    let path = uri.split_once('?').map_or(uri, |(p, _)| p);
    let name = path.rsplit('/').next()?;
    let stem = name.split_once('.').map_or(name, |(s, _)| s);
    (!stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit()))
        .then(|| stem.parse().ok())
        .flatten()
}

/// Parses a media playlist as gammity renders it; `None` for anything else (a multivariant
/// playlist).
fn parse(text: &str) -> Option<Parsed<'_>> {
    let mut p = Parsed::default();
    let mut seen_target = false;
    let mut pending: Vec<&str> = Vec::new();
    let mut disc = None;
    let mut map = None;
    let mut keyed = false;
    for line in text.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
        if !line.starts_with('#') {
            let number = disc.get_or_insert(p.disc_sequence);
            let discontinuity = pending.iter().any(|t| *t == "#EXT-X-DISCONTINUITY");
            if discontinuity {
                *number += 1;
            }
            p.entries.push(Entry {
                tags: std::mem::take(&mut pending),
                uri: line,
                sequence: uri_sequence(line),
                discontinuity,
                disc_number: *number,
                map,
                keyed,
            });
            continue;
        }
        match tag_name(line) {
            "#EXTM3U"
            | "#EXT-X-ENDLIST"
            | "#EXT-X-SERVER-CONTROL"
            | "#EXT-X-PART-INF"
            | "#EXT-X-PART"
            | "#EXT-X-PRELOAD-HINT"
            | "#EXT-X-RENDITION-REPORT"
            | "#EXT-X-SKIP"
            | "#EXT-X-PLAYLIST-TYPE" => {}
            "#EXT-X-STREAM-INF" | "#EXT-X-MEDIA" => return None,
            "#EXT-X-VERSION" => p.version = tag_value(line).unwrap_or(3),
            "#EXT-X-TARGETDURATION" => {
                p.target = tag_value(line).unwrap_or(1);
                seen_target = true;
            }
            "#EXT-X-MEDIA-SEQUENCE" => p.media_sequence = tag_value(line).unwrap_or(0),
            "#EXT-X-DISCONTINUITY-SEQUENCE" => p.disc_sequence = tag_value(line).unwrap_or(0),
            "#EXT-X-INDEPENDENT-SEGMENTS" | "#EXT-X-START" => p.extra.push(line),
            "#EXT-X-MAP" => {
                map = Some(line);
                pending.push(line);
            }
            "#EXT-X-KEY" => {
                keyed = !line.contains("METHOD=NONE");
                pending.push(line);
            }
            _ => pending.push(line),
        }
    }
    seen_target.then_some(p)
}

/// Whether `text` is a media playlist (not a multivariant one).
pub(crate) fn is_media_playlist(text: &str) -> bool {
    text.lines().any(|l| tag_name(l) == "#EXT-X-TARGETDURATION")
}

/// A URI of the notice output as seen from the session's playlist: below [`NOTICE_DIR`]
/// when it is relative.
fn notice_uri(uri: &str) -> String {
    let scheme = uri
        .find([':', '/', '?'])
        .is_some_and(|i| uri.as_bytes()[i] == b':');
    if scheme || uri.starts_with('/') {
        uri.to_owned()
    } else {
        format!("{NOTICE_DIR}/{uri}")
    }
}

/// A tag line of the notice output with its `URI` attribute below [`NOTICE_DIR`].
fn notice_tag(line: &str) -> String {
    const ATTR: &str = "URI=\"";
    let Some(at) = line.find(ATTR) else {
        return line.to_owned();
    };
    let start = at + ATTR.len();
    let Some(len) = line[start..].find('"') else {
        return line.to_owned();
    };
    format!(
        "{}{}{}",
        &line[..start],
        notice_uri(&line[start..start + len]),
        &line[start + len..]
    )
}

/// Composes the media playlist of a switched HLS session from the old output's playlist
/// (`old`) and the notice output's (`notice`), as described in the module documentation:
/// the old segments up to `at.last_old`, then `#EXT-X-DISCONTINUITY` and the notice segments
/// from `at.first_notice` on (up to the first gap in their numbers), numbered on after the old
/// ones. `ended` closes the playlist (`#EXT-X-ENDLIST`; subtitle playlists, which the notice
/// has none of). `None` when `old` is not a media playlist.
pub(crate) fn compose_hls(
    old: &str,
    notice: Option<&str>,
    at: &SpliceAt,
    ended: bool,
) -> Option<String> {
    use std::fmt::Write as _;
    let o = parse(old)?;
    let n = notice.and_then(parse);
    let olds: Vec<&Entry<'_>> = o
        .entries
        .iter()
        .take_while(|e| e.sequence.is_some_and(|s| s <= at.last_old))
        .collect();
    let mut next = None;
    let notices: Vec<&Entry<'_>> = n
        .as_ref()
        .map(|n| n.entries.as_slice())
        .unwrap_or_default()
        .iter()
        .skip_while(|e| e.sequence.is_none_or(|s| s < at.first_notice))
        .take_while(|e| {
            let ok = e.sequence.is_some() && next.is_none_or(|x| e.sequence == Some(x));
            next = e.sequence.map(|s| s + 1);
            ok
        })
        .collect();
    // The number a notice segment gets in the session: on after the last old one.
    let number = |e: &Entry<'_>| at.last_old + 1 + e.sequence.unwrap_or(0) - at.first_notice;
    // The old segments stay listed while they are there and the notice part starts at the
    // splice point (so the numbering by position stays the same as before).
    let keep_old = !olds.is_empty()
        && notices
            .first()
            .is_none_or(|e| e.sequence == Some(at.first_notice));
    let (media_sequence, disc_sequence) = if keep_old {
        (o.media_sequence, o.disc_sequence)
    } else if let Some(first) = notices.first() {
        let switched = first.sequence == Some(at.first_notice);
        let own = u64::from(switched || first.discontinuity);
        // The discontinuity sequence number of `first` in the session.
        let disc = at.old_disc + 1 + first.disc_number.saturating_sub(at.notice_disc);
        (number(first), disc - own)
    } else {
        (at.last_old + 1, at.old_disc)
    };
    let version = o.version.max(n.as_ref().map_or(0, |n| n.version)).max(3);
    let target = o.target.max(n.as_ref().map_or(0, |n| n.target)).max(1);
    let mut out = String::with_capacity(old.len() + notice.map_or(0, str::len) + 64);
    out.push_str("#EXTM3U\n");
    let _ = writeln!(out, "#EXT-X-VERSION:{version}");
    for line in &o.extra {
        out.push_str(line);
        out.push('\n');
    }
    let _ = writeln!(out, "#EXT-X-TARGETDURATION:{target}");
    let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{media_sequence}");
    let _ = writeln!(out, "#EXT-X-DISCONTINUITY-SEQUENCE:{disc_sequence}");
    if keep_old {
        for e in &olds {
            for tag in &e.tags {
                out.push_str(tag);
                out.push('\n');
            }
            out.push_str(e.uri);
            out.push('\n');
        }
    }
    for (i, e) in notices.iter().enumerate() {
        let switched = i == 0 && e.sequence == Some(at.first_notice);
        if switched {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        if i == 0 {
            if keep_old && olds.last().is_some_and(|l| l.keyed) {
                out.push_str("#EXT-X-KEY:METHOD=NONE\n");
            }
            if let Some(map) = e.map
                && !e.tags.iter().any(|t| tag_name(t) == "#EXT-X-MAP")
            {
                out.push_str(&notice_tag(map));
                out.push('\n');
            }
        }
        for tag in &e.tags {
            if (switched && *tag == "#EXT-X-DISCONTINUITY") || tag_name(tag) == "#EXT-X-KEY" {
                continue;
            }
            out.push_str(&notice_tag(tag));
            out.push('\n');
        }
        out.push_str(&notice_uri(e.uri));
        out.push('\n');
    }
    if ended {
        out.push_str("#EXT-X-ENDLIST\n");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts_playlist(first: u64, n: u64, disc_seq: u64, disc_at: &[u64], suffix: &str) -> String {
        let mut out = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{first}\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:{disc_seq}\n"
        );
        for s in first..first + n {
            if disc_at.contains(&s) {
                out.push_str("#EXT-X-DISCONTINUITY\n");
            }
            out.push_str(&format!("#EXTINF:2.000,\n{s}.ts{suffix}\n"));
        }
        out
    }

    /// The media sequence, discontinuity sequence and (number, uri, discontinuity) of every
    /// segment of a playlist, by position.
    fn listing(text: &str) -> (u64, u64, Vec<(u64, String, bool)>) {
        let p = parse(text).unwrap();
        let items = p
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                (
                    p.media_sequence + i as u64,
                    e.uri.to_owned(),
                    e.discontinuity,
                )
            })
            .collect();
        (p.media_sequence, p.disc_sequence, items)
    }

    const AT: SpliceAt = SpliceAt {
        last_old: 104,
        old_disc: 1,
        first_notice: 501,
        notice_disc: 0,
    };

    #[test]
    fn the_session_playlist_continues_with_the_notice_after_a_discontinuity() {
        let q = "?token=t";
        // At the switch: old 101..=104, notice 500..=502.
        let old = ts_playlist(101, 4, 0, &[103], q);
        let notice = ts_playlist(500, 3, 0, &[], q);
        let text = compose_hls(&old, Some(&notice), &AT, false).unwrap();
        let (ms, ds, items) = listing(&text);
        assert_eq!((ms, ds), (101, 0));
        let uris: Vec<&str> = items.iter().map(|(_, u, _)| u.as_str()).collect();
        assert_eq!(
            uris,
            [
                "101.ts?token=t",
                "102.ts?token=t",
                "103.ts?token=t",
                "104.ts?token=t",
                "notice/501.ts?token=t",
                "notice/502.ts?token=t"
            ]
        );
        assert_eq!(items[4].0, 105, "numbered on after the old segments");
        assert!(items[4].2, "a discontinuity at the switch");
        assert!(text.ends_with("notice/502.ts?token=t\n"));
        assert!(!text.contains("ENDLIST"));

        // Later: the old output moved on (its newer segments are not listed), the notice too.
        let old = ts_playlist(103, 5, 0, &[103], q);
        let notice = ts_playlist(501, 4, 0, &[], q);
        let (ms, ds, items) = listing(&compose_hls(&old, Some(&notice), &AT, false).unwrap());
        assert_eq!((ms, ds), (103, 0));
        assert_eq!(items[1].1, "104.ts?token=t");
        assert_eq!(items[2], (105, "notice/501.ts?token=t".into(), true));
        assert_eq!(items.len(), 6, "{items:?}");
        // 501 is gone from the notice window: the old segments go too, so the numbering by
        // position stays right.
        let notice = ts_playlist(502, 4, 0, &[], q);
        let (ms, ds, items) = listing(&compose_hls(&old, Some(&notice), &AT, false).unwrap());
        assert_eq!((ms, ds), (106, 2), "the switch (2) lies before 106");
        assert_eq!(items[0], (106, "notice/502.ts?token=t".into(), false));
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn without_old_segments_the_numbers_and_discontinuities_carry_on() {
        let q = "";
        let old = ts_playlist(110, 4, 1, &[], q);
        // The notice from the splice point: 501 is still there.
        let notice = ts_playlist(501, 3, 0, &[], q);
        let (ms, ds, items) = listing(&compose_hls(&old, Some(&notice), &AT, false).unwrap());
        assert_eq!((ms, ds), (105, 1), "the switch is discontinuity 2, listed");
        assert!(items[0].2);
        assert_eq!(items[0].1, "notice/501.ts");
        // Past the splice point, after a discontinuity of the notice output itself (its
        // segment 504).
        let notice = ts_playlist(503, 3, 0, &[504], q);
        let (ms, ds, items) = listing(&compose_hls(&old, Some(&notice), &AT, false).unwrap());
        assert_eq!(ms, 107);
        assert_eq!(ds, 2, "discontinuity 2 (the switch) is before 107");
        assert!(!items[0].2 && items[1].2);
        // A gap in the notice numbers (its output restarted) ends the listing there.
        let mut gap = ts_playlist(503, 2, 0, &[], q);
        gap.push_str("#EXT-X-DISCONTINUITY\n#EXTINF:2.000,\n9000.ts\n");
        let (_, _, items) = listing(&compose_hls(&old, Some(&gap), &AT, false).unwrap());
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn keys_maps_and_subtitles() {
        let old = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-TARGETDURATION:2\n\
                   #EXT-X-MEDIA-SEQUENCE:103\n#EXT-X-DISCONTINUITY-SEQUENCE:1\n\
                   #EXT-X-MAP:URI=\"video_9/init.mp4?token=t\"\n\
                   #EXT-X-KEY:METHOD=AES-128,URI=\"key/1.key?token=t\"\n\
                   #EXTINF:2.000,\nvideo_9/103.m4s?token=t\n#EXTINF:2.000,\nvideo_9/104.m4s?token=t\n\
                   #EXTINF:2.000,\nvideo_9/105.m4s?token=t\n";
        let notice = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:3\n\
                      #EXT-X-MEDIA-SEQUENCE:500\n#EXT-X-DISCONTINUITY-SEQUENCE:0\n\
                      #EXT-X-MAP:URI=\"video_5/init.mp4?token=t\"\n\
                      #EXTINF:2.000,\nvideo_5/500.m4s?token=t\n#EXTINF:2.000,\nvideo_5/501.m4s?token=t\n";
        let text = compose_hls(old, Some(notice), &AT, false).unwrap();
        let expected = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n\
             #EXT-X-TARGETDURATION:3\n#EXT-X-MEDIA-SEQUENCE:103\n#EXT-X-DISCONTINUITY-SEQUENCE:1\n\
             #EXT-X-MAP:URI=\"video_9/init.mp4?token=t\"\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key/1.key?token=t\"\n\
             #EXTINF:2.000,\nvideo_9/103.m4s?token=t\n#EXTINF:2.000,\nvideo_9/104.m4s?token=t\n\
             #EXT-X-DISCONTINUITY\n#EXT-X-KEY:METHOD=NONE\n\
             #EXT-X-MAP:URI=\"notice/video_5/init.mp4?token=t\"\n\
             #EXTINF:2.000,\nnotice/video_5/501.m4s?token=t\n";
        assert_eq!(text, expected);
        // Without the old segments the notice's map still comes first.
        let later = old
            .replace("103.m4s", "200.m4s")
            .replace("104.m4s", "201.m4s");
        let later = later.replace("105.m4s", "202.m4s");
        let text = compose_hls(&later, Some(notice), &AT, false).unwrap();
        assert!(
            text.contains(
                "#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"notice/video_5/init.mp4?token=t\"\n"
            ),
            "{text}"
        );
        assert!(!text.contains("METHOD=NONE"), "no key was in effect");
        // A subtitle playlist ends at the switch.
        let subs = ts_playlist(101, 6, 0, &[], "");
        let text = compose_hls(&subs, None, &AT, true).unwrap();
        let (_, _, items) = listing(&text);
        assert_eq!(items.last().unwrap().1, "104.ts");
        assert!(text.ends_with("#EXT-X-ENDLIST\n"));
        // A multivariant playlist is not composed.
        assert!(
            compose_hls(
                "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nmedia.m3u8\n",
                None,
                &AT,
                false
            )
            .is_none()
        );
        assert!(!is_media_playlist(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nmedia.m3u8\n"
        ));
    }

    #[test]
    fn uris() {
        assert_eq!(uri_sequence("17.ts?token=a.b"), Some(17));
        assert_eq!(uri_sequence("video_1/18.m4s"), Some(18));
        assert_eq!(uri_sequence("video_1/init.mp4"), None);
        assert_eq!(notice_uri("1.ts?t=1"), "notice/1.ts?t=1");
        assert_eq!(notice_uri("https://k.example/1"), "https://k.example/1");
        assert_eq!(notice_uri("data:text/plain,x"), "data:text/plain,x");
        assert_eq!(notice_uri("/abs/1.ts"), "/abs/1.ts");
        assert_eq!(
            notice_tag("#EXT-X-MAP:URI=\"v/init.mp4\",BYTERANGE=\"1@0\""),
            "#EXT-X-MAP:URI=\"notice/v/init.mp4\",BYTERANGE=\"1@0\""
        );
    }
}
