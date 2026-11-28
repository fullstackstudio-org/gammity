//! `tests/fixtures/dvbsub_spts.ts`: the subtitles fixture (`subtitles_spts.ts`) with real
//! DVB bitmap subtitles on its DVB subtitle PID `0x103` (composition page 1): the cues of
//! [`CUES`], drawn by gammity's DVB renderer (two lines with accents, a yellow line, a cyan
//! line at the top). The minimal PES packets of the original PID are replaced: every cue is
//! sent at the place of the minimal PES that comes before it, with its own PTS.
//!
//! ```sh
//! GAMMITY_DVBSUB_OUT=tests/fixtures/dvbsub_spts.ts \
//!   cargo test -p gammity-segment --test dvbsub_fixture -- --ignored
//! ```
//!
//! The other test reads the fixture back with the subtitle pipeline and OCR (needs
//! `GAMMITY_OCR_MODELS`) and compares the cues with [`CUES`].

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gammity_segment::cutter::Segment;
use gammity_segment::subtitles::render::Renderer;
use gammity_segment::subtitles::{
    Selection, Source, SubtitlePipeline, SubtitleStore, SubtitleStoreConfig, TrackSpec, Window,
};
use gammity_ts::dvbsub::{DisplayDefinition, encode};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::subtitle::{Colour, Line, Screen, Span};
use gammity_ts::{PesHeader, TsPacket};

/// PTS of the first presented picture of the fixture.
const BASE: u64 = 133_200;
const DVB_PID: u16 = 0x103;

/// The cues: (start, end from [`BASE`] in 90 kHz ticks, top of the screen, lines).
/// A cue: start, end, at the top, lines with their colour.
type Cue = (u64, u64, bool, &'static [(&'static str, Colour)]);

pub const CUES: &[Cue] = &[
    (
        90_000,
        270_000,
        false,
        &[
            ("Goedenavond, één café.", Colour::White),
            ("Wij zijn geëerd en naïef.", Colour::Yellow),
        ],
    ),
    (
        315_000,
        495_000,
        true,
        &[("Ça va très bien, merci.", Colour::Cyan)],
    ),
    (
        540_000,
        720_000,
        false,
        &[("Tot ziens! Schöne Grüße.", Colour::White)],
    ),
];

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn screen(top: bool, lines: &[(&str, Colour)]) -> Screen {
    Screen {
        lines: lines
            .iter()
            .enumerate()
            .map(|(i, (t, c))| Line {
                row: if top {
                    2 + 2 * i as u8
                } else {
                    20 + 2 * i as u8
                },
                spans: vec![Span {
                    text: (*t).to_owned(),
                    colour: *c,
                    italic: false,
                }],
            })
            .collect(),
        rows: 24,
    }
}

/// The display sets to send: (PTS, PES), in time order.
fn display_sets() -> Vec<(u64, Vec<u8>)> {
    let r = Renderer::new();
    let d = DisplayDefinition::default();
    let mut out = Vec::new();
    let mut version = 0u8;
    for &(start, end, top, lines) in CUES {
        let region = r.render(&screen(top, lines), d).unwrap();
        version = (version + 1) & 0x0F;
        let show = encode::display_set(1, version, 10, d, &[region]);
        out.push((BASE + start, encode::pes(BASE + start, &show)));
        version = (version + 1) & 0x0F;
        let clear = encode::display_set(1, version, 10, d, &[]);
        out.push((BASE + end, encode::pes(BASE + end, &clear)));
    }
    out
}

fn packetize(pes: &[u8], cc: &mut u8, out: &mut Vec<u8>) {
    let mut rest = pes;
    let mut first = true;
    while !rest.is_empty() {
        let take = rest.len().min(184);
        let stuffing = 184 - take;
        let pusi = if first { 0x40 } else { 0 };
        first = false;
        let afc = if stuffing > 0 { 0x30 } else { 0x10 };
        out.extend_from_slice(&[0x47, pusi | (DVB_PID >> 8) as u8, DVB_PID as u8, afc | *cc]);
        if stuffing > 0 {
            out.push((stuffing - 1) as u8);
            if stuffing > 1 {
                out.push(0);
                out.extend(std::iter::repeat_n(0xFF, stuffing - 2));
            }
        }
        out.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        *cc = (*cc + 1) & 0x0F;
    }
}

#[test]
#[ignore = "writes the fixture; see the module documentation"]
fn write_fixture() {
    let target = std::env::var("GAMMITY_DVBSUB_OUT").expect("GAMMITY_DVBSUB_OUT");
    let src = std::fs::read(fixture("subtitles_spts.ts")).unwrap();
    let mut sets = display_sets().into_iter().peekable();
    let mut out = Vec::with_capacity(src.len() + 64 * 1024);
    let mut cc = 0u8;
    for raw in src.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() != DVB_PID {
            out.extend_from_slice(raw);
            continue;
        }
        if !p.pusi() {
            continue;
        }
        // The start of a minimal PES: send the cues due before the next one (2 s later).
        let pts = p
            .payload()
            .and_then(|pl| PesHeader::parse(pl).ok())
            .and_then(|h| h.pts)
            .unwrap();
        while let Some((at, _)) = sets.peek() {
            if *at >= pts + 2 * 90_000 {
                break;
            }
            let (_, pes) = sets.next().unwrap();
            packetize(&pes, &mut cc, &mut out);
        }
    }
    assert!(sets.next().is_none(), "every cue was placed");
    std::fs::write(&target, &out).unwrap();
    eprintln!("wrote {target}: {} bytes", out.len());
}

fn segment(data: Vec<u8>, start: u64) -> Segment {
    Segment {
        len: data.len(),
        parts: vec![bytes::Bytes::from(data)],
        duration_90k: 90_000,
        start_pts: Some(start),
        discontinuity: false,
        keyframe: true,
    }
}

#[test]
fn fixture_cues_read_back_with_ocr() {
    let Some(models) = std::env::var_os("GAMMITY_OCR_MODELS") else {
        eprintln!("skipped: GAMMITY_OCR_MODELS is not set");
        return;
    };
    gammity_ocr::service::configure_models(&PathBuf::from(models), 1);
    let data = std::fs::read(fixture("dvbsub_spts.ts")).unwrap();
    let store = Arc::new(SubtitleStore::new(SubtitleStoreConfig::new(64)));
    let mut p = SubtitlePipeline::new(
        Selection::Tracks(vec![TrackSpec {
            source: Source::DvbSubtitle {
                pid: 0,
                composition_page: 0,
            },
            language: None,
        }]),
        store.clone(),
    )
    .with_stream("fixture");
    // One "segment" per second of stream, timed by the fixture's own clock.
    let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
    let per = packets.len() / 10 + 1;
    for (i, part) in packets.chunks(per).enumerate() {
        let bytes: Vec<u8> = part.iter().flatten().copied().collect();
        let start = BASE + i as u64 * 90_000;
        let seg = segment(bytes, start);
        p.push(
            &seg,
            i as u64,
            Some(Window {
                raw_start: start,
                duration_90k: 90_000,
                local_start: start,
                discontinuity: false,
            }),
        );
        // Give OCR the time a real segment gives it (about a second per subtitle on a
        // CPU without AVX).
        std::thread::sleep(Duration::from_millis(1500));
    }
    let empty = segment(Vec::new(), BASE + 10 * 90_000);
    p.push(&empty, 10, None);
    let tracks = store.tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].language.as_deref(), Some("nld"));
    let mut cues: Vec<(u64, u64, String, bool)> = Vec::new();
    for s in store.segments() {
        for c in s.track_cues(0) {
            let start = s.local_start + c.start - BASE;
            let end = s.local_start + c.end - BASE;
            let text = c.screen.text();
            match cues.last_mut() {
                Some(last) if last.2 == text && last.1 == start => last.1 = end,
                _ => cues.push((start, end, text, c.screen.at_top())),
            }
        }
    }
    assert_eq!(cues.len(), CUES.len(), "{cues:?}");
    for (got, want) in cues.iter().zip(CUES) {
        assert_eq!(got.0, want.0, "start of {:?}", got.2);
        assert_eq!(got.1, want.1, "end of {:?}", got.2);
        assert_eq!(got.3, want.2, "position of {:?}", got.2);
        let text: Vec<&str> = want.3.iter().map(|l| l.0).collect();
        assert_eq!(got.2, text.join("\n"));
    }
}
