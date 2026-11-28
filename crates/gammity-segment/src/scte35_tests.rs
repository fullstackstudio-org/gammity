//! Tests of the SCTE-35 markers on `tests/fixtures/scte35_spts.ts` and on synthetic segments.

use std::path::Path;
use std::time::{Duration, Instant, UNIX_EPOCH};

use bytes::Bytes;
use gammity_ts::scte35::{
    SegmentationDescriptor, SpliceCommand, SpliceDescriptor, SpliceInfoSection, SpliceInsert,
    segmentation_type,
};

use super::*;
use crate::cmaf::{Packaged, Packager, PackagerConfig};
use crate::cutter::{Cutter, CutterConfig};

/// Splice points of the fixture: keyframes 1, 3, 4 and 5 (first video PTS 127920).
const K: [u64; 6] = [127_920, 307_920, 487_920, 667_920, 847_920, 1_027_920];

fn fixture() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/scte35_spts.ts");
    std::fs::read(path).unwrap()
}

/// Cuts the fixture (with the cues as split points when `split`), placing cues on the
/// segments. Returns the segments, their marks and the timeline.
fn cut(target_s: u64, split: bool) -> (Vec<Segment>, CueTimeline) {
    let data = fixture();
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(target_s)));
    let mut tracker = CueTracker::new();
    let mut timeline = CueTimeline::new(32);
    let mut segments = Vec::new();
    let mut finished = Vec::new();
    let start = UNIX_EPOCH + Duration::from_secs(1_764_331_200);
    for chunk in data.chunks(7 * TS_PACKET_SIZE) {
        let mut cues = Vec::new();
        tracker.push(chunk, &mut cues);
        for c in cues {
            if split {
                cutter.add_split_point(c.pts);
            }
            timeline.add_cue(c);
        }
        cutter.push(
            &Bytes::copy_from_slice(chunk),
            Instant::now(),
            &mut finished,
        );
        for s in finished.drain(..) {
            let seq = segments.len() as u64;
            let now = start + Duration::from_secs(2 * (seq + 1));
            timeline.on_segment(seq, &s, now);
            segments.push(s);
        }
    }
    (segments, timeline)
}

#[test]
fn tracker_finds_the_fixture_cues_once() {
    let mut t = CueTracker::new();
    let mut cues = Vec::new();
    t.push(&fixture(), &mut cues);
    let got: Vec<(u64, Option<Cue>, Option<u32>)> =
        cues.iter().map(|c| (c.pts, c.kind, c.event_id)).collect();
    assert_eq!(
        got,
        vec![
            (
                K[1],
                Some(Cue::Out {
                    duration: Some(360_000)
                }),
                Some(100)
            ),
            (K[3], Some(Cue::In), Some(100)),
            (
                K[4],
                Some(Cue::Out {
                    duration: Some(180_000)
                }),
                Some(200)
            ),
            (K[5], Some(Cue::In), Some(200)),
        ]
    );
    assert!(cues.iter().all(|c| !c.immediate));
}

#[test]
fn cutter_splits_at_cues_on_keyframes_only() {
    let starts = |segs: &[Segment]| segs.iter().map(|s| s.start_pts).collect::<Vec<_>>();
    let (plain, _) = cut(6, false);
    assert_eq!(starts(&plain), vec![Some(K[0])], "one 6 s segment finished");
    let (split, _) = cut(6, true);
    assert_eq!(
        starts(&split),
        vec![Some(K[0]), Some(K[1]), Some(K[3]), Some(K[4])],
        "cut at every splice point that is a keyframe"
    );
    assert!(split.iter().all(|s| s.keyframe));
    let durations: Vec<u64> = split.iter().map(|s| s.duration_90k).collect();
    assert_eq!(durations, vec![180_000, 360_000, 180_000, 180_000]);

    // A splice point between keyframes, or too early in a segment, cuts nothing.
    let mut c = Cutter::new(CutterConfig::new(Duration::from_secs(6)));
    c.add_split_point(K[1] + 45_000);
    c.add_split_point(K[0] + 9_000);
    let mut out = Vec::new();
    for chunk in fixture().chunks(7 * TS_PACKET_SIZE) {
        c.push(&Bytes::copy_from_slice(chunk), Instant::now(), &mut out);
    }
    assert_eq!(starts(&out), vec![Some(K[0])]);
}

#[test]
fn cue_style_progresses_through_the_break() {
    let (segs, timeline) = cut(2, true);
    let lines = |i: u64| timeline.marks(i).unwrap().hls_lines(HlsMarkers::Cue);
    assert_eq!(segs.len(), 5);
    assert_eq!(lines(0), "");
    assert_eq!(lines(1), "#EXT-X-CUE-OUT:4.000\n");
    assert_eq!(lines(2), "#EXT-X-CUE-OUT-CONT:2.000/4.000\n");
    assert_eq!(lines(3), "#EXT-X-CUE-IN\n");
    assert_eq!(lines(4), "#EXT-X-CUE-OUT:2.000\n");
    assert_eq!(timeline.marks(1).unwrap().cues[0].offset_90k, 0);
}

#[test]
fn daterange_style_has_dates_ids_and_the_sections() {
    let (_, timeline) = cut(2, true);
    let m1 = timeline.marks(1).unwrap();
    let text = m1.hls_lines(HlsMarkers::Daterange);
    let mut lines = text.lines();
    // Segment 0 is 2 s long and finished at +2 s, so it started at the epoch.
    assert_eq!(
        lines.next(),
        Some("#EXT-X-PROGRAM-DATE-TIME:2025-11-28T12:00:02.000Z")
    );
    let dr = lines.next().unwrap();
    assert!(
        dr.starts_with(
            "#EXT-X-DATERANGE:ID=\"100-307920\",START-DATE=\"2025-11-28T12:00:02.000Z\",PLANNED-DURATION=4.000,SCTE35-OUT=0xFC30"
        ),
        "{dr}"
    );
    let hex = dr.rsplit_once('=').unwrap().1;
    let raw: Vec<u8> = (2..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    assert_eq!(
        SpliceInfoSection::parse(&raw).unwrap().splice_pts(),
        Some(K[1])
    );

    let m3 = timeline.marks(3).unwrap().hls_lines(HlsMarkers::Both);
    assert!(
        m3.contains(
            "#EXT-X-DATERANGE:ID=\"100-307920\",START-DATE=\"2025-11-28T12:00:02.000Z\",DURATION=4.000,SCTE35-IN=0xFC30"
        ),
        "{m3}"
    );
    assert!(m3.ends_with("#EXT-X-CUE-IN\n"), "{m3}");
    assert!(m3.starts_with("#EXT-X-PROGRAM-DATE-TIME:2025-11-28T12:00:06.000Z\n"));
}

fn seg(start: u64, duration: u64) -> Segment {
    Segment {
        parts: vec![Bytes::from_static(&[0x47; 188])],
        len: 188,
        duration_90k: duration,
        start_pts: Some(start),
        discontinuity: false,
        keyframe: true,
    }
}

fn cue(pts: u64, kind: Option<Cue>, id: u32) -> SegmentCue {
    let command = match kind {
        Some(Cue::Out { duration }) => {
            let mut i = SpliceInsert::program(id, true, Some(pts));
            i.break_duration = duration.map(|d| gammity_ts::scte35::BreakDuration {
                auto_return: true,
                duration: d,
            });
            SpliceCommand::Insert(i)
        }
        Some(Cue::In) => SpliceCommand::Insert(SpliceInsert::program(id, false, Some(pts))),
        None => SpliceCommand::TimeSignal(Some(pts)),
    };
    let mut s = SpliceInfoSection::new(command);
    if kind.is_none()
        && let gammity_ts::scte35::Payload::Clear { descriptors, .. } = &mut s.payload
    {
        descriptors.push(SpliceDescriptor::Segmentation(SegmentationDescriptor::new(
            id,
            segmentation_type::PROGRAM_START,
            None,
        )));
    }
    SegmentCue {
        pts,
        immediate: false,
        kind,
        event_id: Some(id),
        raw: s.to_bytes().unwrap(),
    }
}

#[test]
fn a_break_without_an_in_cue_ends_after_its_planned_duration() {
    let mut t = CueTimeline::new(16);
    let now = UNIX_EPOCH + Duration::from_secs(1000);
    t.add_cue(cue(
        1_000_000 + 90_000,
        Some(Cue::Out {
            duration: Some(5 * 90_000),
        }),
        7,
    ));
    for i in 0..5u64 {
        t.on_segment(i, &seg(1_000_000 + i * 180_000, 180_000), now);
    }
    let l = |i| t.marks(i).unwrap().hls_lines(HlsMarkers::Cue);
    assert_eq!(
        l(0),
        "#EXT-X-CUE-OUT:5.000\n",
        "out point 1 s into segment 0"
    );
    assert_eq!(l(1), "#EXT-X-CUE-OUT-CONT:1.000/5.000\n");
    assert_eq!(l(2), "#EXT-X-CUE-OUT-CONT:3.000/5.000\n");
    assert_eq!(l(3), "#EXT-X-CUE-IN\n", "5 s reached");
    assert_eq!(l(4), "");
}

#[test]
fn other_cues_become_scte35_cmd_and_late_cues_find_no_older_segment() {
    let mut t = CueTimeline::new(16);
    let now = UNIX_EPOCH + Duration::from_secs(1000);
    t.on_segment(0, &seg(0, 180_000), now);
    t.on_segment(1, &seg(180_000, 180_000), now);
    // Arrives while segment 2 is in progress: segment 0 holds its PTS but is too old.
    t.add_cue(cue(90_000, None, 3));
    t.add_cue(cue(400_000, None, 4));
    t.on_segment(2, &seg(360_000, 180_000), now);
    let m = t.marks(2).unwrap().hls_lines(HlsMarkers::Daterange);
    assert!(m.contains("ID=\"cmd-4-400000\""), "{m}");
    assert!(m.contains(",SCTE35-CMD=0xFC30"), "{m}");
    assert!(!m.contains("cmd-3"), "{m}");
    assert_eq!(t.marks(2).unwrap().hls_lines(HlsMarkers::Cue), "");
}

#[test]
fn base64_encoding() {
    assert_eq!(base64(b""), "");
    assert_eq!(base64(b"f"), "Zg==");
    assert_eq!(base64(b"fo"), "Zm8=");
    assert_eq!(base64(b"foo"), "Zm9v");
    assert_eq!(base64(&[0xFC, 0x30, 0xFF]), "/DD/");
}

fn unbase64(s: &str) -> Vec<u8> {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.bytes().filter(|c| *c != b'=') {
        bits = bits << 6 | T.iter().position(|t| *t == c).unwrap() as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    out
}

#[test]
fn mpd_event_stream_uses_the_cmaf_timeline_and_corrects_the_splice_time() {
    let data = fixture();
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(2)));
    let mut packager = Packager::new(PackagerConfig {
        target: Duration::from_secs(2),
    });
    let mut tracker = CueTracker::new();
    let mut timeline = CueTimeline::new(32);
    let mut cmaf = Vec::new();
    let mut finished = Vec::new();
    let mut seq = 100;
    let now = UNIX_EPOCH + Duration::from_secs(1_764_331_200);
    for chunk in data.chunks(7 * TS_PACKET_SIZE) {
        let mut cues = Vec::new();
        tracker.push(chunk, &mut cues);
        for c in cues {
            cutter.add_split_point(c.pts);
            timeline.add_cue(c);
        }
        cutter.push(
            &Bytes::copy_from_slice(chunk),
            Instant::now(),
            &mut finished,
        );
        for s in finished.drain(..) {
            timeline.on_segment(seq, &s, now);
            if let Packaged::Segment(c) = packager.push(&s, seq, now) {
                cmaf.push(Arc::new(c));
            }
            seq += 1;
        }
    }
    assert_eq!(cmaf.len(), 5, "every segment remuxed");
    assert_eq!(cmaf[1].sequence, 101);
    let period = Arc::clone(&cmaf[0].period);
    let group: Vec<&Arc<CmafSegment>> = cmaf.iter().collect();
    let xml = event_stream(&period, &group, &|s| timeline.marks(s));
    assert!(
        xml.starts_with(&format!(
            "    <EventStream schemeIdUri=\"urn:scte:scte35:2014:xml+bin\" timescale=\"90000\" presentationTimeOffset=\"{}\">\n",
            period.start_90k
        )),
        "{xml}"
    );
    let events: Vec<&str> = xml.lines().filter(|l| l.contains("<Event ")).collect();
    // The last cue (in at keyframe 5) is in the segment that never finished.
    assert_eq!(events.len(), 3, "{xml}");
    // The out cue starts segment 101 (a split point): its time is that segment's start.
    let attr = |l: &str, name: &str| -> String {
        let k = format!("{name}=\"");
        let i = l.find(&k).unwrap() + k.len();
        l[i..i + l[i..].find('"').unwrap()].to_owned()
    };
    let t: u64 = attr(events[0], "presentationTime").parse().unwrap();
    assert_eq!(t, cmaf[1].start_90k);
    assert_eq!(attr(events[0], "duration"), "360000");
    let b64 =
        &events[0][events[0].find("<Binary>").unwrap() + 8..events[0].find("</Binary>").unwrap()];
    let section = SpliceInfoSection::parse(&unbase64(b64)).unwrap();
    assert_eq!(
        section.splice_pts(),
        Some(t),
        "pts_adjustment moved the splice time"
    );
    let ids: std::collections::BTreeSet<String> = events.iter().map(|l| attr(l, "id")).collect();
    assert_eq!(ids.len(), 3, "unique event ids");
    // A period without cues gets no EventStream.
    assert_eq!(
        event_stream(&period, &group[..1], &|s| timeline.marks(s)),
        ""
    );
}
