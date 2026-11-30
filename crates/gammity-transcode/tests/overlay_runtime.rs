//! The overlay runtime end to end without ffmpeg (task 13.7): a transcoder's plan, the drawing
//! thread, the feed in front of ffmpeg's stdin and the pages that come out of it.
//!
//! The "worker" is a synthetic transport stream fed packet by packet: a video PID whose PTS
//! advances, a teletext subtitle PID, and the plane PIDs the feed adds.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::path::Path;
use std::time::Duration;

use gammity_config::{model::Config, parse_value};
use gammity_segment::demux::PesDemux;
use gammity_transcode::overlay::inject::LEAD_90K;
use gammity_transcode::overlay::{OverlayState, Runtime, plan};
use gammity_transcode::resolve;
use gammity_ts::descriptor::{Descriptor, tag};
use gammity_ts::dvbsub::{DisplaySet, DvbSubDecoder};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::pat::Pat;
use gammity_ts::psi::pmt::{Pmt, PmtStream};
use gammity_ts::subtitle::{Colour, Line, Screen, Span};
use gammity_ts::{PatEntry, SectionPacketizer, teletext_encode};
use serde_json::json;

const VIDEO: u16 = 0x100;
const TELETEXT: u16 = 0x12C;
const PMT_PID: u16 = 0x1000;

fn transcoder(burn: serde_json::Value) -> gammity_transcode::ResolvedTranscoder {
    let config: Config = parse_value(&json!({
        "version": 1,
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": [{
            "id": "tc", "source": "src", "hw": "none",
            "burn": burn,
            "renditions": [{ "id": "a", "video": {
                "codec": "h264", "bitrate_kbps": 800, "width": 640, "height": 360 } }]
        }]
    }))
    .unwrap();
    resolve(&config, &config.transcoders[0]).unwrap()
}

fn ts_packet(pid: u16, cc: u8, pusi: bool, payload: &[u8]) -> Vec<u8> {
    let mut p = vec![
        0x47,
        (u8::from(pusi) << 6) | (pid >> 8) as u8,
        pid as u8,
        0x10 | cc,
    ];
    p.extend_from_slice(payload);
    p.resize(TS_PACKET_SIZE, 0xFF);
    p
}

fn packetize(pid: u16, cc: &mut u8, pes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, chunk) in pes.chunks(TS_PACKET_SIZE - 4).enumerate() {
        let mut p = vec![0x47, (u8::from(i == 0) << 6) | (pid >> 8) as u8, pid as u8];
        let stuffing = TS_PACKET_SIZE - 4 - chunk.len();
        if stuffing > 0 {
            p.push(0x30 | *cc);
            p.push((stuffing - 1) as u8);
            if stuffing > 1 {
                p.push(0);
                p.extend(std::iter::repeat_n(0xFF, stuffing - 2));
            }
        } else {
            p.push(0x10 | *cc);
        }
        p.extend_from_slice(chunk);
        *cc = (*cc + 1) & 0xF;
        out.extend(p);
    }
    out
}

fn psi(with_teletext: bool) -> Vec<u8> {
    let pat = Pat {
        transport_stream_id: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        entries: vec![PatEntry {
            program_number: 1,
            pid: PMT_PID,
        }],
    }
    .to_section()
    .unwrap();
    let mut streams = vec![PmtStream {
        stream_type: 0x1B,
        pid: VIDEO,
        descriptors: Vec::new(),
    }];
    if with_teletext {
        streams.push(PmtStream {
            stream_type: 0x06,
            pid: TELETEXT,
            // Page 888 (magazine 0 in the descriptor), subtitle page, language nld.
            descriptors: vec![
                Descriptor::new(tag::TELETEXT, vec![b'n', b'l', b'd', 2 << 3, 0x88]).unwrap(),
            ],
        });
    }
    let pmt = Pmt {
        program_number: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: VIDEO,
        program_descriptors: Vec::new(),
        streams,
    }
    .to_section()
    .unwrap();
    let mut out = Vec::new();
    SectionPacketizer::new(0)
        .unwrap()
        .packetize(&pat, 0, &mut out);
    SectionPacketizer::new(PMT_PID)
        .unwrap()
        .packetize(&pmt, 0, &mut out);
    out
}

fn video_packet(pts: u64, cc: u8) -> Vec<u8> {
    let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
    pes.extend_from_slice(&gammity_ts::pes::encode_timestamp(0x2, pts));
    ts_packet(VIDEO, cc, true, &pes)
}

/// Every page that came out on `pid`: PES PTS and the decoded display set.
fn pages(out: &[u8], pid: u16) -> Vec<(u64, DisplaySet)> {
    let mut demux = PesDemux::new();
    demux.set_pids(&[(pid, 1 << 20)]);
    let mut pes = Vec::new();
    for raw in out.as_chunks::<TS_PACKET_SIZE>().0 {
        demux.push(raw, &mut pes);
    }
    let mut dec = DvbSubDecoder::new(1, None);
    let mut result = Vec::new();
    for p in &pes {
        let mut sets = Vec::new();
        dec.push_pes(p.pts, &p.data, &mut sets);
        result.extend(sets.into_iter().map(|s| (p.pts.unwrap(), s)));
    }
    result
}

fn fingerprint(set: &DisplaySet) -> Vec<(u16, u16, Vec<u8>)> {
    set.regions
        .iter()
        .map(|r| (r.x, r.y, r.pixels.clone()))
        .collect()
}

/// Feeds `frames` video packets 20 ms apart in real time (the stream clock runs 40 ms per
/// frame), returning what came out.
fn run(
    feed: &mut gammity_transcode::overlay::Feed,
    input: &mut Vec<u8>,
    pts: &mut u64,
    cc: &mut u8,
    frames: usize,
) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..frames {
        *pts += 3600;
        input.extend(video_packet(*pts, *cc));
        *cc = (*cc + 1) & 0xF;
        feed.push(input, &mut out);
        input.clear();
        std::thread::sleep(Duration::from_millis(20));
    }
    out
}

#[test]
fn the_clock_ticks_and_the_pages_are_stamped_on_the_video_timeline() {
    let t =
        transcoder(json!([{ "type": "time", "format": "%S", "timezone": "utc", "name": "clock" }]));
    let p = plan(&t, Path::new("/data/overlays"), &[VIDEO]).unwrap();
    let state = OverlayState::new();
    let runtime = Runtime::start(&p, "/nonexistent", &state).unwrap();
    let mut feed = runtime.feed();
    let plane = p.planes().next().unwrap().1.pid;
    let mut input = psi(false);
    let mut pts = 900_000u64;
    let mut cc = 0;
    let out = run(&mut feed, &mut input, &mut pts, &mut cc, 120);
    let got = pages(&out, plane);
    assert!(got.len() >= 5, "pages: {}", got.len());
    // Every page is in the future of the video it follows and the plane keeps its canvas.
    for (stamp, set) in &got {
        assert!(*stamp > 900_000);
        assert_eq!((set.display.width, set.display.height), (640, 360));
    }
    // PES times never go back.
    assert!(got.windows(2).all(|w| w[1].0 >= w[0].0));
    // The clock text changed during the 2.4 s.
    let distinct: std::collections::HashSet<_> = got
        .iter()
        .filter(|(_, s)| !s.regions.is_empty())
        .map(|(_, s)| fingerprint(s))
        .collect();
    assert!(distinct.len() >= 2, "{}", distinct.len());
    // The page is in the top-right corner (the default clock position is the bottom, so look
    // for the bottom half).
    let first = got.iter().find(|(_, s)| !s.regions.is_empty()).unwrap();
    assert!(first.1.regions[0].y >= 180, "{}", first.1.regions[0].y);
    assert!(runtime.failure().is_none());
}

#[test]
fn a_text_changed_through_the_state_shows_within_a_few_tenths_of_a_second() {
    let t = transcoder(
        json!([{ "type": "text", "name": "bug", "text": "LIVE", "position": "top_left" }]),
    );
    let p = plan(&t, Path::new("/data/overlays"), &[VIDEO]).unwrap();
    let state = OverlayState::new();
    state.configure(gammity_transcode::overlay::plan::text_defaults(&t));
    let runtime = Runtime::start(&p, "/nonexistent", &state).unwrap();
    let mut feed = runtime.feed();
    let plane = p.planes().next().unwrap().1.pid;
    let mut input = psi(false);
    let mut pts = 900_000u64;
    let mut cc = 0;
    let before = run(&mut feed, &mut input, &mut pts, &mut cc, 25);
    assert_eq!(state.text("bug").as_deref(), Some("LIVE"));
    let changed_at = pts;
    state.set_text("bug", "NOS Journaal").unwrap();
    assert_eq!(state.text("bug").as_deref(), Some("NOS Journaal"));
    // 400 ms later the new text is on the plane.
    let after = run(&mut feed, &mut input, &mut pts, &mut cc, 20);
    let first = pages(&before, plane)
        .into_iter()
        .rfind(|(_, s)| !s.regions.is_empty())
        .expect("LIVE drawn");
    let later = pages(&after, plane);
    let new = later
        .iter()
        .find(|(_, s)| !s.regions.is_empty() && fingerprint(s) != fingerprint(&first.1))
        .expect("the new text is drawn");
    assert!(
        new.1.regions[0].width > first.1.regions[0].width,
        "longer text"
    );
    // It takes effect within about half a second of stream time after the change.
    assert!(
        new.0 - changed_at <= 45_000 + LEAD_90K,
        "{}",
        new.0 - changed_at
    );
    // Unknown names and bad texts are refused.
    assert!(state.set_text("nope", "x").is_err());
    assert!(state.set_text("bug", &"x".repeat(201)).is_err());
    assert!(state.set_text("bug", "a\nb").is_err());
}

#[test]
fn a_teletext_cue_is_drawn_and_shows_from_its_own_pts() {
    let t = transcoder(json!([{ "type": "subtitles", "track": "nld", "size": 48 }]));
    let source_pids = [VIDEO, TELETEXT];
    let p = plan(&t, Path::new("/data/overlays"), &source_pids).unwrap();
    let state = OverlayState::new();
    let runtime = Runtime::start(&p, "/nonexistent", &state).unwrap();
    let mut feed = runtime.feed();
    let plane = p.planes().next().unwrap().1.pid;
    assert_ne!(plane, TELETEXT);
    let mut input = psi(true);
    let mut pts = 900_000u64;
    let mut cc = 0;
    // The stream has run for a while when the cue arrives, with the PTS one second ahead.
    let mut out = run(&mut feed, &mut input, &mut pts, &mut cc, 10);
    let cue_pts = pts + 90_000;
    let screen = Screen {
        lines: vec![Line {
            row: 20,
            spans: vec![Span {
                text: "Één café, naïef".into(),
                colour: Colour::White,
                italic: false,
            }],
        }],
        rows: 24,
    };
    let mut ttx_cc = 0;
    input.extend(packetize(
        TELETEXT,
        &mut ttx_cc,
        &teletext_encode::pes_for_screen(cue_pts, 888, &screen, Some("nld")),
    ));
    out.extend(run(&mut feed, &mut input, &mut pts, &mut cc, 20));
    let got = pages(&out, plane);
    let shown: Vec<_> = got.iter().filter(|(_, s)| !s.regions.is_empty()).collect();
    assert!(!shown.is_empty(), "the cue was drawn: {} pages", got.len());
    // The first page with text is stamped with the cue's own PTS (it is in the future).
    assert_eq!(shown[0].0, cue_pts);
    let r = &shown[0].1.regions[0];
    assert!(
        r.width > 100 && r.y > 180,
        "region {}x{} at {},{}",
        r.width,
        r.height,
        r.x,
        r.y
    );
    assert!(r.pixels.iter().any(|&p| p != 0));
    // Before the cue the plane was empty.
    assert!(
        got.iter()
            .take_while(|(stamp, _)| *stamp < cue_pts)
            .all(|(_, s)| s.regions.is_empty())
    );
}

#[test]
fn nothing_is_drawn_without_a_burn_in() {
    let t = transcoder(json!([]));
    let p = plan(&t, Path::new("/data/overlays"), &[VIDEO]).unwrap();
    assert!(Runtime::start(&p, "/nonexistent", &OverlayState::new()).is_none());
}

#[test]
fn api_texts_survive_a_restart_until_the_config_changes() {
    let state = OverlayState::new();
    state.configure([("bug".to_owned(), "LIVE".to_owned())].into());
    state.set_text("bug", "Special").unwrap();
    // The same configuration again: the change stays.
    state.configure([("bug".to_owned(), "LIVE".to_owned())].into());
    assert_eq!(state.text("bug").as_deref(), Some("Special"));
    assert_eq!(state.texts(), vec![("bug".into(), "Special".into(), true)]);
    // A different configured text replaces it.
    state.configure([("bug".to_owned(), "NEW".to_owned())].into());
    assert_eq!(state.text("bug").as_deref(), Some("NEW"));
    // A burn-in that is gone is gone.
    state.configure(Default::default());
    assert!(state.text("bug").is_none());
    assert!(state.set_text("bug", "x").is_err());
}
