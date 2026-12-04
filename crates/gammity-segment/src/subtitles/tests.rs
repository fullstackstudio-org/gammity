use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_ts::cea608::encode::pop_on;
use gammity_ts::teletext::encode::{HeaderFlags, boxed_row, header, pes};

use super::*;
use crate::cutter::{Cutter, CutterConfig};
use crate::testing::{Synth, chunks};

const FRAME: u64 = 3600; // 25 fps
const START: u64 = 900_000; // first PTS of Synth

fn synth() -> Synth {
    let mut s = Synth::video(25, 50); // 2 s GOP
    s.subtitles = true;
    s
}

fn page(pts: u64, lines: &[&[u8]]) -> Vec<u8> {
    let flags = HeaderFlags {
        erase: true,
        subtitle: true,
        ..HeaderFlags::default()
    };
    let mut packets = vec![header(8, 0x88, flags)];
    for (i, l) in lines.iter().enumerate() {
        packets.push(boxed_row(8, 22 + i as u8, 7, l));
    }
    pes(pts, &packets)
}

/// Cuts `frames` frames of `s` into 2 s segments and feeds them to a pipeline.
fn run(s: &mut Synth, frames: usize, selection: Selection) -> Arc<SubtitleStore> {
    let store = Arc::new(SubtitleStore::new(SubtitleStoreConfig::new(10)));
    let mut pipeline = SubtitlePipeline::new(selection, Arc::clone(&store));
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(2)));
    let mut finished = Vec::new();
    let data = s.frames(frames);
    let now = Instant::now();
    let mut seq = 100;
    for c in chunks(&data) {
        cutter.push(&c, now, &mut finished);
        for seg in finished.drain(..) {
            let w = seg.start_pts.map(|p| Window {
                raw_start: p,
                duration_90k: seg.duration_90k,
                local_start: p,
                discontinuity: seg.discontinuity,
            });
            pipeline.push(&seg, seq, w);
            seq += 1;
        }
    }
    store
}

#[test]
fn teletext_cues_follow_the_segments_with_exact_timing() {
    let mut s = synth();
    // Shown at frame 30 (1.2 s), erased at frame 80 (3.2 s); the teletext PES travels
    // ten frames late (it is muxed behind the video, as in broadcast).
    s.teletext = vec![
        (
            40,
            page(START + 30 * FRAME, &[b"Hallo daar,", b"hoe gaat het?"]),
        ),
        (90, page(START + 80 * FRAME, &[])),
    ];
    let store = run(&mut s, 260, Selection::Auto);
    let tracks = store.tracks();
    assert_eq!(tracks.len(), 1, "{tracks:?}");
    assert_eq!(tracks[0].label, "Nederlands");
    assert_eq!(tracks[0].language_tag().as_deref(), Some("nl"));
    assert_eq!(tracks[0].source, Source::Teletext { page: 888 });

    let segs = store.segments();
    assert!(segs.len() >= 3, "{}", segs.len());
    assert_eq!(segs[0].sequence, 100);
    assert_eq!(segs[0].duration_90k, 50 * FRAME);
    // Segment 0: 0..2 s, cue from 1.2 s to its end; segment 1: from its start to 1.2 s.
    let c0 = segs[0].track_cues(0);
    assert_eq!(c0.len(), 1);
    assert_eq!((c0[0].start, c0[0].end), (30 * FRAME, 50 * FRAME));
    assert_eq!(c0[0].screen.text(), "Hallo daar,\nhoe gaat het?");
    let c1 = segs[1].track_cues(0);
    assert_eq!((c1[0].start, c1[0].end), (0, 30 * FRAME));
    assert!(segs[2].track_cues(0).is_empty());

    let vtt = webvtt::segment(&segs[0], 0);
    assert_eq!(
        vtt,
        format!(
            "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:{START},LOCAL:00:00:00.000\n\n\
             00:00:01.200 --> 00:00:02.000\nHallo daar,\nhoe gaat het?\n"
        )
    );
    assert_eq!(
        webvtt::segment(&segs[2], 0),
        format!(
            "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:{},LOCAL:00:00:00.000\n",
            START + 100 * FRAME
        )
    );
}

#[test]
fn captions_pop_on_at_end_of_caption() {
    let mut s = synth();
    s.subtitles = false;
    // Two pairs per frame: the caption needs a few frames to load; EOC in frame k.
    for p in pop_on(&["Closed", "captions"]) {
        s.captions.push_back(p);
    }
    let eoc_frame = (pop_on(&["Closed", "captions"]).len() as u64 - 2) / 2;
    let store = run(&mut s, 160, Selection::Auto);
    let tracks = store.tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].source, Source::Cea608 { channel: 1 });
    assert_eq!(tracks[0].label, "CC1");
    let segs = store.segments();
    let c = segs[0].track_cues(0);
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0].start, eoc_frame * FRAME);
    assert_eq!(c[0].screen.text(), "Closed\ncaptions");
}

#[test]
fn explicit_tracks_and_off() {
    let mut s = synth();
    s.teletext = vec![(10, page(START + 10 * FRAME, &[b"x"]))];
    let store = run(
        &mut s,
        160,
        Selection::Tracks(vec![
            TrackSpec {
                source: Source::Cea608 { channel: 1 },
                language: Some("eng".into()),
            },
            TrackSpec {
                source: Source::Teletext { page: 777 },
                language: None,
            },
        ]),
    );
    let tracks = store.tracks();
    let labels: Vec<&str> = tracks.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, ["English", "teletext 777"]);
    assert!(
        store
            .segments()
            .iter()
            .all(|s| s.cues.iter().all(Vec::is_empty))
    );

    let mut s = synth();
    let store = run(&mut s, 160, Selection::Off);
    assert!(store.tracks().is_empty());
}

#[test]
fn duplicate_labels_are_made_unique() {
    let store = SubtitleStore::new(SubtitleStoreConfig::new(3));
    store.add_tracks(&[
        (Source::Teletext { page: 888 }, Some("nld".into()), false),
        (Source::Teletext { page: 889 }, Some("nld".into()), true),
        (Source::Teletext { page: 887 }, Some("nld".into()), false),
        (Source::Teletext { page: 888 }, Some("nld".into()), false),
    ]);
    let labels: Vec<String> = store.tracks().into_iter().map(|t| t.label).collect();
    assert_eq!(
        labels,
        [
            "Nederlands",
            "Nederlands (hard of hearing)",
            "Nederlands (887)"
        ]
    );
}

fn boxes(data: &[u8]) -> Vec<(String, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= data.len() {
        let len = u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
        let kind = String::from_utf8_lossy(&data[i + 4..i + 8]).into_owned();
        out.push((kind, &data[i + 8..i + len]));
        i += len;
    }
    out
}

#[test]
fn wvtt_fragment_tiles_the_segment() {
    let seg = SubtitleSegment {
        sequence: 5,
        duration_90k: 180_000,
        local_start: 900_000,
        discontinuity: false,
        discontinuities: 0,
        cues: vec![vec![WindowCue {
            start: 45_000,
            end: 90_000,
            screen: Screen {
                lines: vec![gammity_ts::subtitle::Line {
                    row: 22,
                    spans: vec![gammity_ts::subtitle::Span {
                        text: "a < b".into(),
                        colour: gammity_ts::subtitle::Colour::Yellow,
                        italic: false,
                    }],
                }],
                rows: 24,
            },
        }]],
    };
    let frag = wvtt::fragment(&seg, 0);
    let top = boxes(&frag);
    let kinds: Vec<&str> = top.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, ["styp", "moof", "mdat"]);
    let mdat = boxes(top[2].1);
    let kinds: Vec<&str> = mdat.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, ["vtte", "vttc", "vtte"]);
    let payl = boxes(mdat[1].1);
    assert_eq!(payl[0].0, "payl");
    assert_eq!(payl[0].1, b"<c.yellow>a &lt; b</c>");
    // trun durations: 0.5 s, 0.5 s, 1 s.
    let trun = frag.windows(4).position(|w| w == b"trun").unwrap();
    let d = |n: usize| {
        let at = trun + 16 + n * 12;
        u32::from_be_bytes(frag[at..at + 4].try_into().unwrap())
    };
    assert_eq!((d(0), d(1), d(2)), (45_000, 45_000, 90_000));
    let tfdt = frag.windows(4).position(|w| w == b"tfdt").unwrap();
    assert_eq!(
        u64::from_be_bytes(frag[tfdt + 8..tfdt + 16].try_into().unwrap()),
        900_000
    );

    let track = SubtitleTrack {
        name: "sub0".into(),
        source: Source::Teletext { page: 888 },
        language: Some("nld".into()),
        label: "Nederlands".into(),
        hearing_impaired: false,
    };
    let init = wvtt::init(&track);
    for needle in [&b"wvtt"[..], b"vttC", b"WEBVTT", b"text", b"nmhd", b"vlab"] {
        assert!(
            init.windows(needle.len()).any(|w| w == needle),
            "{needle:?}"
        );
    }
}

#[test]
fn hls_playlists_and_dash_text_sets() {
    use crate::hls_playlist::{render_subtitle_media, subtitle_renditions};
    let mut s = synth();
    s.teletext = vec![(5, page(START + 5 * FRAME, &[b"x"]))];
    let store = run(&mut s, 260, Selection::Auto);
    let tracks = store.tracks();
    let renditions = subtitle_renditions(&tracks, "?token=t");
    assert_eq!(
        renditions,
        "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",LANGUAGE=\"nl\",NAME=\"Nederlands\",\
         DEFAULT=NO,AUTOSELECT=YES,URI=\"sub0.m3u8?token=t\"\n"
    );
    let media = render_subtitle_media(&store.playlist_segments(), "sub0", "");
    assert!(media.starts_with("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n"));
    assert!(media.contains("#EXT-X-MEDIA-SEQUENCE:100\n"), "{media}");
    assert!(media.contains("#EXTINF:2.000,\nsub0/100.vtt\n"), "{media}");

    // The MPD text adaptation set (with a fake period covering the segments).
    let key = crate::mpd::subtitle_key("sub0", 100);
    assert_eq!(crate::mpd::parse_subtitle_key(&key), Some(("sub0", 100)));
    assert_eq!(crate::mpd::parse_subtitle_key("video_100"), None);
}

/// The fixture's subtitles (see `tests/subtitle_fixture.rs`): every cue lands on the media
/// timeline exactly, captions included (the video has B-frames, so the caption data must
/// be reordered into presentation order).
#[test]
fn fixture_cues_match_the_schedule() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/subtitles_spts.ts");
    let data = std::fs::read(path).unwrap();
    let store = Arc::new(SubtitleStore::new(SubtitleStoreConfig::new(20)));
    let mut pipeline = SubtitlePipeline::new(Selection::Auto, Arc::clone(&store));
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(2)));
    let mut finished = Vec::new();
    let now = Instant::now();
    let mut seq = 0;
    // Twice: the second copy flushes the last segment of the first.
    for c in chunks(&data).into_iter().chain(chunks(&data)) {
        cutter.push(&c, now, &mut finished);
        for seg in finished.drain(..) {
            let w = seg.start_pts.map(|p| Window {
                raw_start: p,
                duration_90k: seg.duration_90k,
                local_start: p,
                discontinuity: seg.discontinuity,
            });
            pipeline.push(&seg, seq, w);
            seq += 1;
        }
    }
    let tracks = store.tracks();
    let names: Vec<(Source, &str)> = tracks
        .iter()
        .map(|t| (t.source, t.label.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            (Source::Teletext { page: 888 }, "Nederlands"),
            (Source::Cea608 { channel: 1 }, "CC1"),
        ]
    );
    // Absolute cues (start, end, text) per track, merged over segment boundaries.
    let base = 133_200u64; // first presented picture of the fixture
    let mut cues: Vec<Vec<(u64, u64, String)>> = vec![Vec::new(); 2];
    for s in store.segments() {
        if s.discontinuity {
            break; // the second copy
        }
        for (t, list) in cues.iter_mut().enumerate() {
            for c in s.track_cues(t) {
                let (a, b) = (s.local_start + c.start - base, s.local_start + c.end - base);
                match list.last_mut() {
                    Some(last) if last.1 == a && last.2 == c.screen.text() => last.1 = b,
                    _ => list.push((a, b, c.screen.text())),
                }
            }
        }
    }
    assert_eq!(
        cues[0],
        [
            (
                90_000,
                270_000,
                "Goedenavond, dit is een test.\nÉén ijsje in het café.".to_owned()
            ),
            (450_000, 675_000, "Tweede ondertitel".to_owned()),
        ]
    );
    assert_eq!(
        cues[1],
        [
            (270_000, 540_000, "Closed captions\nfrom gammity".to_owned()),
            (720_000, 237 * 3600, "Second caption".to_owned()),
        ]
    );
}

/// Cost of the subtitle pass of an HLS/DASH output (auto selection) per TS packet. Uses the
/// file in `GAMMITY_SUB_BENCH_TS` when set (for example a real 8 Mbit/s H.264 stream), else
/// the subtitle fixture. See docs/perf.md.
/// `cargo test --release -p gammity-segment pipeline_throughput -- --ignored --nocapture`.
#[test]
#[ignore = "timing, run in release by hand"]
fn pipeline_throughput() {
    let path = std::env::var("GAMMITY_SUB_BENCH_TS").map_or_else(
        |_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/subtitles_spts.ts")
        },
        std::path::PathBuf::from,
    );
    let data = std::fs::read(path).unwrap();
    let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(4)));
    let mut segments = Vec::new();
    let now = Instant::now();
    for c in chunks(&data) {
        cutter.push(&c, now, &mut segments);
    }
    let packets: usize = segments.iter().map(Segment::packet_count).sum();
    let rounds = std::env::var("GAMMITY_SUB_BENCH_ROUNDS").map_or(5, |r| r.parse().unwrap());
    for round in 0..rounds {
        let store = Arc::new(SubtitleStore::new(SubtitleStoreConfig::new(10)));
        let mut pipeline = SubtitlePipeline::new(Selection::Auto, Arc::clone(&store));
        let start = Instant::now();
        for (seq, seg) in segments.iter().enumerate() {
            let w = seg.start_pts.map(|p| Window {
                raw_start: p,
                duration_90k: seg.duration_90k,
                local_start: p,
                discontinuity: seg.discontinuity,
            });
            pipeline.push(seg, seq as u64, w);
        }
        let ns = start.elapsed().as_secs_f64() * 1e9 / packets as f64;
        let start = Instant::now();
        let mut x = 0u64;
        for seg in &segments {
            for part in &seg.parts {
                for raw in part.as_chunks::<TS_PACKET_SIZE>().0 {
                    x = x.wrapping_add(u64::from(raw[1] & 0x1f) << 8 | u64::from(raw[2]));
                }
            }
        }
        let floor = start.elapsed().as_secs_f64() * 1e9 / packets as f64;
        println!(
            "round {round}: {ns:.1} ns/packet over {packets} packets (header read floor {floor:.1}, {x})"
        );
    }
}
