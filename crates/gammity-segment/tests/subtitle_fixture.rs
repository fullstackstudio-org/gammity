//! Writes `tests/fixtures/subtitles_spts.ts`: a short H.264 + AAC stream (made by ffmpeg,
//! see `tests/fixtures/README.md`) remuxed with subtitles added:
//!
//! - CEA-608 CC1 in the H.264 SEI (A/53), two byte pairs per frame in presentation order;
//! - a teletext PID (page 888, `nld`) with two subtitle pages;
//! - a DVB subtitle PID (`nld`) with a minimal PES every two seconds (for passthrough).
//!
//! The schedule ([`TELETEXT`], [`CAPTIONS`]) is relative to the first presented picture; the
//! end-to-end tests check the WebVTT output against the same numbers.
//!
//! ```sh
//! GAMMITY_SUBS_SOURCE=/tmp/source.ts GAMMITY_SUBS_OUT=tests/fixtures/subtitles_spts.ts \
//!   cargo test -p gammity-segment --test subtitle_fixture -- --ignored
//! ```

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]

use gammity_segment::demux::{Pes, PesDemux};
use gammity_segment::psi::PsiTracker;
use gammity_ts::cea608::encode::{h264_sei, pop_on};
use gammity_ts::descriptor::{Descriptor, tag};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::pes::encode_timestamp;
use gammity_ts::psi::pmt::stream_type;
use gammity_ts::teletext::encode::{HeaderFlags, boxed_row, enhancement, header, pes};
use gammity_ts::{Pat, PatEntry, Pcr, Pmt, PmtStream, SectionPacketizer};

const FRAME: u64 = 3600;
const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x100;
const AUDIO_PID: u16 = 0x101;
const TELETEXT_PID: u16 = 0x102;
const DVBSUB_PID: u16 = 0x103;

/// Teletext pages: (time from the first picture in 90 kHz ticks, rows (colour, text)).
/// An empty page erases.
const TELETEXT: &[(u64, &[(u8, &str)])] = &[
    (
        90_000,
        &[
            (7, "Goedenavond, dit is een test."),
            (7, "Een ijsje in het cafe."),
        ],
    ),
    (270_000, &[]),
    (450_000, &[(3, "Tweede ondertitel")]),
    (675_000, &[]),
];

/// Captions: (presentation frame of the end of caption, lines, frame of the erase).
const CAPTIONS: &[(u64, &[&str], u64)] = &[
    (75, &["Closed captions", "from gammity"], 150),
    (200, &["Second caption"], 237),
];

struct Muxer {
    cc: [u8; 0x2000],
    out: Vec<u8>,
}

impl Muxer {
    fn next(&mut self, pid: u16) -> u8 {
        let c = &mut self.cc[usize::from(pid)];
        let v = *c;
        *c = (*c + 1) & 0x0F;
        v
    }

    fn section(&mut self, pid: u16, section: &[u8]) {
        let cc = self.next(pid);
        let mut out = Vec::new();
        SectionPacketizer::new(pid)
            .unwrap()
            .packetize(section, cc, &mut out);
        self.out.extend_from_slice(&out);
    }

    /// A PES on `pid`; the first packet carries a PCR when given.
    fn pes(&mut self, pid: u16, pes: &[u8], pcr: Option<u64>) {
        let mut rest = pes;
        let mut first = true;
        while !rest.is_empty() {
            let with_pcr = first && pcr.is_some();
            let room = TS_PACKET_SIZE - 4 - if with_pcr { 8 } else { 0 };
            let take = rest.len().min(room);
            let cc = self.next(pid);
            let pusi = if first { 0x40 } else { 0 };
            let mut p = vec![0x47, pusi | (pid >> 8) as u8, pid as u8];
            if !with_pcr && take == TS_PACKET_SIZE - 4 {
                p.push(0x10 | cc);
            } else {
                p.push(0x30 | cc);
                let af_len = TS_PACKET_SIZE - 5 - take;
                p.push(af_len as u8);
                if with_pcr {
                    p.push(0x10);
                    p.extend_from_slice(&Pcr::from_27mhz(pcr.unwrap_or(0) * 300).to_bytes());
                    p.extend(std::iter::repeat_n(0xFF, af_len - 7));
                } else if af_len > 0 {
                    p.push(0);
                    p.extend(std::iter::repeat_n(0xFF, af_len - 1));
                }
            }
            p.extend_from_slice(&rest[..take]);
            assert_eq!(p.len(), TS_PACKET_SIZE, "packet size");
            self.out.extend_from_slice(&p);
            rest = &rest[take..];
            first = false;
        }
    }
}

fn pes_packet(stream_id: u8, pts: u64, dts: Option<u64>, es: &[u8], bounded: bool) -> Vec<u8> {
    let mut v = vec![0, 0, 1, stream_id, 0, 0, 0x80];
    match dts {
        Some(d) if d != pts => {
            v.extend_from_slice(&[0xC0, 10]);
            v.extend_from_slice(&encode_timestamp(0x3, pts));
            v.extend_from_slice(&encode_timestamp(0x1, d));
        }
        _ => {
            v.extend_from_slice(&[0x80, 5]);
            v.extend_from_slice(&encode_timestamp(0x2, pts));
        }
    }
    v.extend_from_slice(es);
    if bounded {
        let len = u16::try_from(v.len() - 6).unwrap();
        v[4..6].copy_from_slice(&len.to_be_bytes());
    }
    v
}

#[derive(Debug)]
enum Event {
    Video(Pes),
    Audio(Pes),
    Raw(u16, Vec<u8>),
}

#[test]
#[ignore = "writes the fixture; run by hand (see the module documentation)"]
fn write_subtitle_fixture() {
    let source = std::env::var("GAMMITY_SUBS_SOURCE").expect("GAMMITY_SUBS_SOURCE");
    let target = std::env::var("GAMMITY_SUBS_OUT").expect("GAMMITY_SUBS_OUT");
    let data = std::fs::read(source).unwrap();
    let packets = data.as_chunks::<TS_PACKET_SIZE>().0;

    // 1. Demux.
    let mut psi = PsiTracker::new();
    for p in packets {
        if psi.is_psi_pid(u16::from(p[1] & 0x1F) << 8 | u16::from(p[2])) {
            psi.push(p);
        }
        if psi.pmt().is_some() {
            break;
        }
    }
    let program = *psi.program().expect("PMT");
    let (src_video, src_audio) = (program.video_pid.unwrap(), program.audio_pid.unwrap());
    let mut demux = PesDemux::new();
    demux.set_pids(&[(src_video, 1 << 22), (src_audio, 1 << 20)]);
    let mut all = Vec::new();
    for p in packets {
        demux.push(p, &mut all);
    }
    demux.flush(src_video, &mut all);
    demux.flush(src_audio, &mut all);
    let mut video: Vec<Pes> = all.iter().filter(|p| p.pid == src_video).cloned().collect();
    let audio: Vec<Pes> = all.into_iter().filter(|p| p.pid == src_audio).collect();
    let base = video.iter().filter_map(|p| p.pts).min().unwrap();

    // 2. Captions, in presentation order.
    let frames = video.len() as u64;
    let mut pairs: Vec<Vec<[u8; 2]>> = vec![Vec::new(); video.len()];
    for &(eoc, lines, erase) in CAPTIONS {
        let mut load = pop_on(lines);
        load.truncate(load.len() - 2); // the end of caption goes into its own frame
        pairs[eoc as usize] = vec![[0x14, 0x2F], [0x14, 0x2F]];
        let start = eoc as usize - load.len().div_ceil(2);
        for (i, chunk) in load.chunks(2).enumerate() {
            pairs[start + i] = chunk.to_vec();
        }
        pairs[erase as usize] = vec![[0x14, 0x2C], [0x14, 0x2C]];
    }
    assert!(frames > 240, "source too short: {frames} frames");
    for v in &mut video {
        let n = ((v.pts.unwrap() - base) / FRAME) as usize;
        let sei = h264_sei(pairs.get(n).map_or(&[][..], Vec::as_slice));
        let at = if v.data.starts_with(&[0, 0, 0, 1, 0x09]) {
            6
        } else {
            0
        };
        v.data.splice(at..at, sei);
    }

    // 3. Events in transmission order: video 0.7 s ahead of its decode time, audio 0.5 s,
    //    teletext 0.1 s (it travels behind the pictures, as in broadcast).
    let mut events: Vec<(u64, Event)> = Vec::new();
    for v in video {
        let t = v.dts.or(v.pts).unwrap() - 63_000;
        events.push((t, Event::Video(v)));
    }
    for a in audio {
        let t = a.pts.unwrap() - 45_000;
        events.push((t, Event::Audio(a)));
    }
    for &(at, rows) in TELETEXT {
        let flags = HeaderFlags {
            erase: true,
            subtitle: true,
            ..HeaderFlags::default()
        };
        let mut packets = vec![header(8, 0x88, flags)];
        for (i, &(colour, text)) in rows.iter().enumerate() {
            packets.push(boxed_row(
                8,
                24 - rows.len() as u8 + i as u8,
                colour,
                text.as_bytes(),
            ));
        }
        if rows.len() == 2 && rows[1].1.starts_with("Een") {
            // Een -> Één, cafe -> café (X/26 diacritical marks; text starts at column 3).
            let row = 40 + 23;
            packets.push(enhancement(
                8,
                0,
                &[
                    (row, 0x04, 0),
                    (3, 0x12, b'E'),
                    (4, 0x12, b'e'),
                    (3 + 20, 0x12, b'e'),
                ],
            ));
        }
        let pts = base + at;
        events.push((pts - 9000, Event::Raw(TELETEXT_PID, pes(pts, &packets))));
    }
    let mut t = 0;
    while t < frames * FRAME {
        let pts = base + t;
        let es = [0x20, 0x00, 0x0F, 0x80, 0x00, 0x01, 0x00, 0x00, 0xFF];
        events.push((
            pts - 9000,
            Event::Raw(DVBSUB_PID, pes_packet(0xBD, pts, None, &es, true)),
        ));
        t += 2 * 90_000;
    }
    events.sort_by_key(|(t, _)| *t);

    // 4. Mux, with PAT/PMT every 100 ms.
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 1,
            pid: PMT_PID,
        }],
    )
    .to_section()
    .unwrap();
    let es = |stream_type, pid, descriptors| PmtStream {
        stream_type,
        pid,
        descriptors,
    };
    let pmt = Pmt {
        program_number: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: VIDEO_PID,
        program_descriptors: Vec::new(),
        streams: vec![
            es(stream_type::H264, VIDEO_PID, Vec::new()),
            es(
                stream_type::AAC_ADTS,
                AUDIO_PID,
                vec![Descriptor::new(tag::ISO_639_LANGUAGE, b"nld\0".to_vec()).unwrap()],
            ),
            es(
                stream_type::PRIVATE_PES,
                TELETEXT_PID,
                vec![
                    Descriptor::new(tag::TELETEXT, vec![b'n', b'l', b'd', 0x02 << 3, 0x88])
                        .unwrap(),
                ],
            ),
            es(
                stream_type::PRIVATE_PES,
                DVBSUB_PID,
                vec![
                    Descriptor::new(tag::SUBTITLING, vec![b'n', b'l', b'd', 0x10, 0, 1, 0, 1])
                        .unwrap(),
                ],
            ),
        ],
    }
    .to_section()
    .unwrap();
    let mut m = Muxer {
        cc: [0; 0x2000],
        out: Vec::new(),
    };
    let mut next_psi = 0;
    for (t, event) in events {
        if t >= next_psi {
            m.section(0, &pat);
            m.section(PMT_PID, &pmt);
            next_psi = t + 9000;
        }
        match event {
            Event::Video(v) => {
                let p = pes_packet(0xE0, v.pts.unwrap(), v.dts, &v.data, false);
                m.pes(VIDEO_PID, &p, Some(t));
            }
            Event::Audio(a) => {
                let p = pes_packet(0xC0, a.pts.unwrap(), None, &a.data, true);
                m.pes(AUDIO_PID, &p, None);
            }
            Event::Raw(pid, p) => m.pes(pid, &p, None),
        }
    }
    std::fs::write(&target, &m.out).unwrap();
    eprintln!("wrote {target}: {} bytes, first PTS {base}", m.out.len());
}
