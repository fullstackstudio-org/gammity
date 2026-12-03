//! Tests of the playlist delta updates.
//!
//! Besides exact renderings, the tests check what Apple's `mediastreamvalidator` checks for
//! a delta update (no external tool is run): a client that splices the segments it already
//! has (from the previous full playlist) in place of `EXT-X-SKIP` must end up with exactly
//! the playlist the server holds: every segment with the same media sequence number,
//! discontinuity sequence number, URI, duration, init segment, key tags and date, and the
//! same set of date ranges. The validator also checks that `EXT-X-SKIP` only replaces
//! segments older than `CAN-SKIP-UNTIL`, that `EXT-X-VERSION` is at least 9 (10 with
//! `RECENTLY-REMOVED-DATERANGES`), and that a playlist with `EXT-X-DATERANGE` has an
//! `EXT-X-PROGRAM-DATE-TIME`; [`check_delta`] asserts all of these.

use std::collections::BTreeSet;

use super::*;

/// What a client knows about one media segment of a playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Effective {
    msn: u64,
    dseq: u64,
    uri: String,
    ms: u64,
    map: Option<String>,
    keys: Vec<String>,
    date: Option<SystemTime>,
}

fn header_value(text: &str, tag: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(tag))
        .unwrap()
        .parse()
        .unwrap()
}

/// Interprets a full media playlist the way a client does.
fn effective(text: &str) -> (Vec<Effective>, BTreeSet<String>) {
    assert!(!text.contains("#EXT-X-SKIP"), "{text}");
    let mut msn = header_value(text, "#EXT-X-MEDIA-SEQUENCE:");
    let mut dseq = header_value(text, "#EXT-X-DISCONTINUITY-SEQUENCE:");
    let mut map = None;
    let mut keys: Vec<(String, String)> = Vec::new();
    let mut date: Option<SystemTime> = None;
    let mut ms = 0;
    let mut out = Vec::new();
    for line in text.lines() {
        if line == "#EXT-X-DISCONTINUITY" {
            dseq += 1;
        } else if line.starts_with("#EXT-X-MAP:") {
            map = Some(line.to_owned());
        } else if let Some(attrs) = line.strip_prefix("#EXT-X-KEY:") {
            if attribute(attrs, "METHOD") == Some("NONE") {
                keys.clear();
            } else {
                let f = attribute(attrs, "KEYFORMAT")
                    .unwrap_or("identity")
                    .to_owned();
                keys.retain(|(k, _)| *k != f);
                keys.push((f, line.to_owned()));
            }
        } else if let Some(t) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            date = Some(parse_datetime(t).unwrap());
        } else if let Some(d) = line.strip_prefix("#EXTINF:") {
            ms = parse_ms(d.trim_end_matches(','));
        } else if !line.starts_with('#') && !line.is_empty() {
            let mut k: Vec<String> = keys.iter().map(|(_, l)| l.clone()).collect();
            k.sort();
            out.push(Effective {
                msn,
                dseq,
                uri: line.to_owned(),
                ms,
                map: map.clone(),
                keys: k,
                date,
            });
            msn += 1;
            date = date.map(|d| d + Duration::from_millis(ms));
        }
    }
    let ranges = daterange_ids(text).map(str::to_owned).collect();
    (out, ranges)
}

/// What a client does with a delta update: the lines of the skipped segments of its previous
/// copy (`previous`, a full playlist) in place of `EXT-X-SKIP`.
fn splice(delta: &str, previous: &str) -> String {
    let skip = delta
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-SKIP:SKIPPED-SEGMENTS="))
        .unwrap();
    let n: usize = skip.split(',').next().unwrap().parse().unwrap();
    let old = Playlist::parse(previous).unwrap();
    assert_eq!(
        header_value(delta, "#EXT-X-MEDIA-SEQUENCE:"),
        header_value(previous, "#EXT-X-MEDIA-SEQUENCE:")
    );
    let mut lines = String::new();
    for s in &old.segments[..n] {
        for l in &s.lines {
            lines.push_str(l);
            lines.push('\n');
        }
    }
    let mut out = String::new();
    for line in delta.lines() {
        if line.starts_with("#EXT-X-SKIP:") {
            out.push_str(&lines);
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Asserts the delta update of `full` for `skip` follows the specification (see the module
/// documentation); returns it.
fn check_delta(full: &str, skip: Skip, removed: &[String]) -> String {
    let delta = delta(full, skip, removed).expect("a delta update");
    let version = header_value(&delta, "#EXT-X-VERSION:");
    let v2 = delta.contains("RECENTLY-REMOVED-DATERANGES=");
    assert!(version >= if v2 { 10 } else { 9 }, "{delta}");
    // Only segments older than the skip boundary are skipped.
    let boundary = parse_ms(
        attribute(
            full.lines()
                .find_map(|l| l.strip_prefix("#EXT-X-SERVER-CONTROL:"))
                .unwrap(),
            "CAN-SKIP-UNTIL",
        )
        .unwrap(),
    );
    let (all, ranges) = effective(full);
    let n: usize = delta
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-SKIP:SKIPPED-SEGMENTS="))
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(n > 0 && n < all.len());
    let total: u64 = all.iter().map(|s| s.ms).sum();
    let skipped_end: u64 = all[..n].iter().map(|s| s.ms).sum();
    assert!(total - skipped_end >= boundary, "{delta}");
    if delta.contains("#EXT-X-DATERANGE:") {
        assert!(delta.contains("#EXT-X-PROGRAM-DATE-TIME:"), "{delta}");
    }
    // The client's merged playlist is the server's playlist.
    let merged = splice(&delta, full);
    let (got, got_ranges) = effective(&merged);
    assert_eq!(got, all, "merged:\n{merged}\ndelta:\n{delta}");
    assert_eq!(got_ranges, ranges);
    delta
}

/// A plain live TS playlist of `n` segments of `ms` from `first`.
fn plain(first: u64, n: u64, ms: u64) -> String {
    let mut t = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:{first}\n\
         #EXT-X-DISCONTINUITY-SEQUENCE:0\n",
        ms.div_ceil(1000)
    );
    for s in first..first + n {
        let _ = write!(
            t,
            "#EXTINF:{}.{:03},\n{s}.ts?token=t\n",
            ms / 1000,
            ms % 1000
        );
    }
    t
}

#[test]
fn skip_directive_is_parsed() {
    assert_eq!(Skip::parse(None), Ok(None));
    assert_eq!(Skip::parse(Some("token=a&_HLS_msn=3")), Ok(None));
    assert_eq!(
        Skip::parse(Some("token=a&_HLS_skip=YES")),
        Ok(Some(Skip::Segments))
    );
    assert_eq!(
        Skip::parse(Some("_HLS_skip=v2&_HLS_skip=YES")),
        Ok(Some(Skip::SegmentsAndDateranges))
    );
    assert!(Skip::parse(Some("_HLS_skip=yes")).is_err());
    assert!(Skip::parse(Some("_HLS_skip")).is_err());
}

#[test]
fn plain_playlist_advertises_only_when_longer_than_the_boundary() {
    // 6 segments of 2 s, target 2: 12 s is not longer than the 12 s boundary.
    let short = plain(100, 6, 2000);
    assert_eq!(advertise(short.clone(), false), short);
    let long = plain(100, 7, 2000);
    let text = advertise(long.clone(), false);
    assert!(
        text.starts_with(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n\
             #EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=12.000\n#EXT-X-MEDIA-SEQUENCE:100\n"
        ),
        "{text}"
    );
    assert_eq!(
        text.replace("#EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=12.000\n", ""),
        long
    );
    // Advertising twice changes nothing; a finished playlist and a multivariant playlist
    // are never advertised.
    assert_eq!(advertise(text.clone(), false), text);
    let ended = format!("{long}#EXT-X-ENDLIST\n");
    assert_eq!(advertise(ended.clone(), false), ended);
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nmedia.m3u8\n".to_owned();
    assert_eq!(advertise(master.clone(), true), master);
    assert!(
        advertise(long, true)
            .contains("#EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=12.000,CAN-SKIP-DATERANGES=YES\n")
    );
}

#[test]
fn low_latency_playlist_always_advertises() {
    let text = "#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-TARGETDURATION:1\n\
                #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=0.600\n\
                #EXT-X-PART-INF:PART-TARGET=0.200\n#EXT-X-MEDIA-SEQUENCE:5\n\
                #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXTINF:1.000,\n5.ts\n\
                #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"6.0.ts\"\n";
    let out = advertise(text.to_owned(), false);
    assert_eq!(
        out,
        text.replace(
            "CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK",
            "CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL=6.000,PART-HOLD-BACK"
        )
    );
    // Too short to skip anything: the full playlist is the answer.
    assert_eq!(delta(&out, Skip::Segments, &[]), None);
}

#[test]
fn delta_keeps_numbering_and_replaces_only_old_segments() {
    let full = advertise(plain(100, 10, 2000), false);
    let d = check_delta(&full, Skip::Segments, &[]);
    // 20 s, boundary 12 s: the four segments that end by 8 s are skipped.
    assert_eq!(
        d,
        format!(
            "#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-TARGETDURATION:2\n\
             #EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=12.000\n#EXT-X-MEDIA-SEQUENCE:100\n\
             #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXT-X-SKIP:SKIPPED-SEGMENTS=4\n{}",
            (104..110)
                .map(|s| format!("#EXTINF:2.000,\n{s}.ts?token=t\n"))
                .collect::<String>()
        )
    );
    // A playlist without the advertisement never becomes a delta update.
    assert_eq!(delta(&plain(100, 10, 2000), Skip::Segments, &[]), None);
}

#[test]
fn discontinuities_in_the_skipped_range_keep_the_sequence() {
    let full = advertise(plain(100, 10, 2000), false)
        .replacen(
            "#EXTINF:2.000,\n101.ts",
            "#EXT-X-DISCONTINUITY\n#EXTINF:2.000,\n101.ts",
            1,
        )
        .replacen(
            "#EXTINF:2.000,\n104.ts",
            "#EXT-X-DISCONTINUITY\n#EXTINF:2.000,\n104.ts",
            1,
        )
        .replace("DISCONTINUITY-SEQUENCE:0", "DISCONTINUITY-SEQUENCE:7");
    let d = check_delta(&full, Skip::Segments, &[]);
    assert!(d.contains("#EXT-X-DISCONTINUITY-SEQUENCE:7\n"), "{d}");
    // The discontinuity of the first kept segment stays; the skipped one goes with it.
    assert!(
        d.contains("SKIPPED-SEGMENTS=4\n#EXT-X-DISCONTINUITY\n#EXTINF:2.000,\n104.ts"),
        "{d}"
    );
    assert_eq!(d.matches("#EXT-X-DISCONTINUITY\n").count(), 1);
}

#[test]
fn key_in_effect_is_repeated_after_the_skip() {
    // AES-128 with rotating keys as `render_with` writes it: a key tag at the start and at
    // every rotation; the key of period 11 starts in the skipped range.
    let full = advertise(plain(100, 10, 2000), false)
        .replacen(
            "#EXTINF:2.000,\n100.ts",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"key/10.key?token=t\"\n#EXTINF:2.000,\n100.ts",
            1,
        )
        .replacen(
            "#EXTINF:2.000,\n102.ts",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"key/11.key?token=t\"\n#EXTINF:2.000,\n102.ts",
            1,
        )
        .replacen(
            "#EXTINF:2.000,\n106.ts",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"key/12.key?token=t\"\n#EXTINF:2.000,\n106.ts",
            1,
        );
    let d = check_delta(&full, Skip::Segments, &[]);
    assert!(
        d.contains(
            "SKIPPED-SEGMENTS=4\n#EXT-X-KEY:METHOD=AES-128,URI=\"key/11.key?token=t\"\n\
             #EXTINF:2.000,\n104.ts"
        ),
        "{d}"
    );
    assert!(!d.contains("key/10.key"), "{d}");

    // A key change on the first kept segment itself is not doubled.
    let full = full.replacen(
        "#EXTINF:2.000,\n104.ts",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key/13.key?token=t\"\n#EXTINF:2.000,\n104.ts",
        1,
    );
    let d = check_delta(&full, Skip::Segments, &[]);
    assert!(!d.contains("key/11.key"), "{d}");
}

/// An fMP4 playlist as `render_cmaf_media_with` writes it for AES-128: the init segments stay
/// clear (`METHOD=NONE` before every later `EXT-X-MAP`).
fn fmp4_aes(new_period: u64) -> String {
    let mut t = String::from(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:100\n\
         #EXT-X-DISCONTINUITY-SEQUENCE:3\n#EXT-X-MAP:URI=\"video_100/init.mp4?t=1\"\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"key/1.key?t=1\"\n",
    );
    for s in 100..110 {
        if s == new_period {
            let _ = write!(
                t,
                "#EXT-X-DISCONTINUITY\n#EXT-X-KEY:METHOD=NONE\n\
                 #EXT-X-MAP:URI=\"video_{s}/init.mp4?t=1\"\n\
                 #EXT-X-KEY:METHOD=AES-128,URI=\"key/1.key?t=1\"\n",
            );
        }
        let key = if s >= new_period { new_period } else { 100 };
        let _ = write!(t, "#EXTINF:2.000,\nvideo_{key}/{s}.m4s?t=1\n");
    }
    t
}

#[test]
fn init_segment_and_key_in_effect_are_repeated_map_first() {
    let full = advertise(fmp4_aes(102), false);
    let d = check_delta(&full, Skip::Segments, &[]);
    assert!(
        d.contains(
            "#EXT-X-DISCONTINUITY-SEQUENCE:3\n#EXT-X-SKIP:SKIPPED-SEGMENTS=4\n\
             #EXT-X-MAP:URI=\"video_102/init.mp4?t=1\"\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key/1.key?t=1\"\n#EXTINF:2.000,\nvideo_102/104.m4s?t=1\n"
        ),
        "{d}"
    );
    assert!(d.contains("#EXT-X-VERSION:9\n"), "{d}");
    assert!(!d.contains("METHOD=NONE"), "{d}");

    // A new period on the first kept segment brings its own map and keys: nothing repeated.
    let full = advertise(fmp4_aes(104), false);
    let d = check_delta(&full, Skip::Segments, &[]);
    assert!(
        d.contains(
            "SKIPPED-SEGMENTS=4\n#EXT-X-DISCONTINUITY\n#EXT-X-KEY:METHOD=NONE\n\
             #EXT-X-MAP:URI=\"video_104/init.mp4?t=1\"\n"
        ),
        "{d}"
    );
    assert_eq!(d.matches("#EXT-X-MAP:").count(), 1, "{d}");
}

#[test]
fn common_encryption_keys_are_repeated_per_key_format() {
    let wv = "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA,BB\",\
              KEYID=0x01,KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\",\
              KEYFORMATVERSIONS=\"1\"";
    let ck = |kid: &str| {
        format!(
            "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"drm/{kid}.key\",KEYID=0x{kid},\
             KEYFORMAT=\"identity\",KEYFORMATVERSIONS=\"1\""
        )
    };
    let mut t = String::from(
        "#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.560\n\
         #EXT-X-PART-INF:PART-TARGET=0.520\n#EXT-X-MEDIA-SEQUENCE:100\n\
         #EXT-X-DISCONTINUITY-SEQUENCE:0\n#EXT-X-MAP:URI=\"video_100/init.mp4\"\n\
         #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:00.000Z\n",
    );
    let _ = writeln!(t, "{}\n{wv}", ck("01"));
    for s in 100..110 {
        if s == 103 {
            // A rotation of the identity key only.
            let _ = writeln!(t, "{}", ck("02"));
        }
        let _ = write!(t, "#EXTINF:2.000,\nvideo_100/{s}.m4s\n");
    }
    t.push_str(
        "#EXT-X-PART:DURATION=0.520,URI=\"video_100/110.0.m4s\",INDEPENDENT=YES\n\
         #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"video_100/110.1.m4s\"\n\
         #EXT-X-RENDITION-REPORT:URI=\"audio0.m3u8\",LAST-MSN=110,LAST-PART=0\n",
    );
    let full = advertise(t, false);
    assert!(full.contains("CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL=12.000,PART-HOLD-BACK"));
    let d = check_delta(&full, Skip::Segments, &[]);
    assert!(
        d.contains(&format!(
            "SKIPPED-SEGMENTS=4\n#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:08.000Z\n\
             #EXT-X-MAP:URI=\"video_100/init.mp4\"\n{}\n{wv}\n#EXTINF:2.000,\nvideo_100/104.m4s\n",
            ck("02")
        )),
        "{d}"
    );
    // The open segment's parts, the preload hint and the rendition report are untouched.
    assert!(d.ends_with(
        "video_100/109.m4s\n#EXT-X-PART:DURATION=0.520,URI=\"video_100/110.0.m4s\",INDEPENDENT=YES\n\
         #EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"video_100/110.1.m4s\"\n\
         #EXT-X-RENDITION-REPORT:URI=\"audio0.m3u8\",LAST-MSN=110,LAST-PART=0\n"
    ));
}

/// A plain playlist with SCTE-35 date ranges as the ad markers write them (a date before
/// the tags): a break out at 101 and back in at 103 (`ad-1`), another out at 107 (`ad-2`).
fn with_dateranges(dateranges: bool) -> String {
    let full = advertise(plain(100, 10, 2000), dateranges);
    let at = |full: String, seq: u64, lines: &str| {
        full.replacen(
            &format!("#EXTINF:2.000,\n{seq}.ts"),
            &format!("{lines}#EXTINF:2.000,\n{seq}.ts"),
            1,
        )
    };
    let full = at(
        full,
        101,
        "#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:02.000Z\n\
         #EXT-X-DATERANGE:ID=\"ad-1\",START-DATE=\"2025-11-28T03:20:02.000Z\",PLANNED-DURATION=4.000,SCTE35-OUT=0xFC\n",
    );
    let full = at(
        full,
        103,
        "#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:06.000Z\n\
         #EXT-X-DATERANGE:ID=\"ad-1\",START-DATE=\"2025-11-28T03:20:02.000Z\",DURATION=4.000,SCTE35-IN=0xFC\n",
    );
    at(
        full,
        107,
        "#EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:14.000Z\n\
         #EXT-X-DATERANGE:ID=\"ad-2\",START-DATE=\"2025-11-28T03:20:14.000Z\",PLANNED-DURATION=4.000,SCTE35-OUT=0xFC\n",
    )
}

#[test]
fn yes_keeps_the_date_ranges_of_skipped_segments() {
    let full = with_dateranges(true);
    let d = check_delta(&full, Skip::Segments, &["ad-0".to_owned()]);
    assert!(
        d.contains(
            "#EXT-X-SKIP:SKIPPED-SEGMENTS=4\n\
             #EXT-X-DATERANGE:ID=\"ad-1\",START-DATE=\"2025-11-28T03:20:02.000Z\",PLANNED-DURATION=4.000,SCTE35-OUT=0xFC\n\
             #EXT-X-DATERANGE:ID=\"ad-1\",START-DATE=\"2025-11-28T03:20:02.000Z\",DURATION=4.000,SCTE35-IN=0xFC\n\
             #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:08.000Z\n#EXTINF:2.000,\n104.ts"
        ),
        "{d}"
    );
    assert!(!d.contains("RECENTLY-REMOVED"), "{d}");
    assert!(d.contains("#EXT-X-VERSION:9\n"), "{d}");
}

#[test]
fn v2_skips_date_ranges_and_lists_the_recently_removed() {
    let full = with_dateranges(true);
    let removed = ["ad-0", "ad-1", "ad-0", "bad\"id"].map(str::to_owned);
    let d = check_delta(&full, Skip::SegmentsAndDateranges, &removed);
    // `ad-1` is still in the (skipped part of the) playlist: not removed.
    assert!(
        d.contains(
            "#EXT-X-VERSION:10\n#EXT-X-TARGETDURATION:2\n\
             #EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=12.000,CAN-SKIP-DATERANGES=YES\n\
             #EXT-X-MEDIA-SEQUENCE:100\n#EXT-X-DISCONTINUITY-SEQUENCE:0\n\
             #EXT-X-SKIP:SKIPPED-SEGMENTS=4,RECENTLY-REMOVED-DATERANGES=\"ad-0\"\n\
             #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:08.000Z\n#EXTINF:2.000,\n104.ts"
        ),
        "{d}"
    );
    assert_eq!(d.matches("#EXT-X-DATERANGE:").count(), 1, "{d}");
    // The id list is tab separated, and present even when empty.
    let d = delta(
        &full,
        Skip::SegmentsAndDateranges,
        &["x".to_owned(), "y".to_owned()],
    )
    .unwrap();
    assert!(d.contains("RECENTLY-REMOVED-DATERANGES=\"x\ty\"\n"), "{d}");
    let d = delta(&full, Skip::SegmentsAndDateranges, &[]).unwrap();
    assert!(d.contains("RECENTLY-REMOVED-DATERANGES=\"\"\n"), "{d}");
}

#[test]
fn v2_without_skippable_date_ranges_is_a_yes() {
    let full = with_dateranges(false);
    let d = check_delta(&full, Skip::SegmentsAndDateranges, &["ad-0".to_owned()]);
    assert_eq!(d, check_delta(&full, Skip::Segments, &[]));
    assert!(!d.contains("RECENTLY-REMOVED"), "{d}");
    assert_eq!(d.matches("#EXT-X-DATERANGE:").count(), 3, "{d}");
}

#[test]
fn dates_and_ids_are_read_back() {
    let t = parse_datetime("2025-11-28T03:20:04.120Z").unwrap();
    assert_eq!(xs_datetime(t), "2025-11-28T03:20:04.120Z");
    assert_eq!(
        xs_datetime(parse_datetime("2000-02-29T23:59:59Z").unwrap()),
        "2000-02-29T23:59:59.000Z"
    );
    assert_eq!(parse_datetime("2025-13-01T00:00:00Z"), None);
    assert_eq!(parse_ms("4.12"), 4120);
    assert_eq!(parse_ms("12"), 12_000);
    assert_eq!(media_sequence(&plain(42, 2, 1000)), Some(42));
    assert_eq!(
        daterange_ids(&with_dateranges(true)).collect::<Vec<_>>(),
        ["ad-1", "ad-1", "ad-2"]
    );
}
