//! The subtitle inserter on the subtitles fixture (`tests/fixtures/subtitles_spts.ts`:
//! teletext page 888, CC1, PMT on 0x1000): teletext is re-encoded as DVB subtitles and CC1
//! as teletext page 777. The new PIDs must appear in the PMT with the right descriptors,
//! have continuous counters, and decode back to the source text (the DVB bitmaps through
//! the DVB subtitle decoder, and through OCR when `GAMMITY_OCR_MODELS` is set).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use gammity_output::subtitle_insert::{InsertKind, InsertSpec, SubtitleInserter};
use gammity_segment::demux::{Pes, PesDemux};
use gammity_segment::subtitles::Source;
use gammity_ts::dvbsub::{DisplaySet, DvbSubDecoder};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::teletext::TeletextDecoder;
use gammity_ts::{KnownDescriptor, Pat, Pmt, SectionAssembler, TsPacket};

fn fixture() -> Vec<u8> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/subtitles_spts.ts");
    std::fs::read(path).expect("fixture")
}

fn specs() -> Vec<InsertSpec> {
    vec![
        InsertSpec {
            kind: InsertKind::Dvb,
            from: Source::Teletext { page: 888 },
            language: None,
            pid: None,
        },
        InsertSpec {
            kind: InsertKind::Teletext { page: 777 },
            from: Source::Cea608 { channel: 1 },
            language: Some("eng".into()),
            pid: Some(0x300),
        },
    ]
}

fn run(data: &[u8]) -> (Vec<u8>, Vec<u16>) {
    let mut ins = SubtitleInserter::new(&specs(), "test");
    let mut out = Vec::new();
    for chunk in data.chunks(7 * TS_PACKET_SIZE) {
        ins.push(chunk, &mut out);
    }
    ins.drain(Duration::from_secs(1), &mut out);
    (out, ins.pids())
}

fn last_pmt(ts: &[u8]) -> Pmt {
    let mut pat = SectionAssembler::new();
    let mut pmt_asm = SectionAssembler::new();
    let mut pmt_pid = None;
    let mut found = None;
    for raw in ts.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == 0 {
            pat.push(&p, |s| {
                if let Ok(t) = Pat::parse(s) {
                    pmt_pid = t
                        .entries
                        .iter()
                        .find(|e| e.program_number != 0)
                        .map(|e| e.pid);
                }
            });
        } else if Some(p.pid()) == pmt_pid {
            pmt_asm.push(&p, |s| found = Pmt::parse(s).ok());
        }
    }
    found.expect("a PMT")
}

#[test]
fn pmt_lists_the_inserted_pids() {
    let (out, pids) = run(&fixture());
    assert_eq!(pids[1], 0x300);
    assert!(pids[0] > 0x103 && pids[0] != 0x300, "{pids:?}");
    let pmt = last_pmt(&out);
    let dvb = pmt.stream(pids[0]).expect("DVB PID in the PMT");
    assert_eq!(dvb.stream_type, 0x06);
    let Ok(Some(KnownDescriptor::Subtitling(e))) = dvb.descriptors[0].known() else {
        panic!("no subtitling descriptor");
    };
    assert_eq!(e[0].language.as_str(), Some("nld"), "language of page 888");
    assert_eq!(e[0].composition_page_id, 1);
    let ttx = pmt.stream(0x300).expect("teletext PID in the PMT");
    let Ok(Some(KnownDescriptor::Teletext(e))) = ttx.descriptors[0].known() else {
        panic!("no teletext descriptor");
    };
    assert_eq!(e[0].teletext_type, 2);
    assert_eq!((e[0].magazine, e[0].page), (7, 0x77));
    assert_eq!(e[0].language.as_str(), Some("eng"));
    // The original streams are still there.
    for pid in [0x100, 0x101, 0x102, 0x103] {
        assert!(pmt.stream(pid).is_some());
    }
}

#[test]
fn counters_are_continuous_and_nothing_is_lost() {
    let data = fixture();
    let (out, pids) = run(&data);
    let mut last: HashMap<u16, u8> = HashMap::new();
    let count = |ts: &[u8], pid: u16| {
        ts.as_chunks::<TS_PACKET_SIZE>()
            .0
            .iter()
            .filter(|r| TsPacket::new(r).pid() == pid)
            .count()
    };
    for raw in out.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.payload().is_none() || p.pid() == 0x1FFF {
            continue;
        }
        if let Some(prev) = last.insert(p.pid(), p.cc()) {
            assert_eq!(p.cc(), (prev + 1) & 0x0F, "PID {:#x}", p.pid());
        }
    }
    for pid in [0x100, 0x101, 0x102, 0x103] {
        assert_eq!(count(&data, pid), count(&out, pid), "PID {pid:#x}");
    }
    assert!(count(&out, pids[0]) > 0 && count(&out, pids[1]) > 0);
}

fn pes_of(ts: &[u8], pid: u16) -> Vec<Pes> {
    let mut demux = PesDemux::new();
    demux.set_pids(&[(pid, 1 << 20)]);
    let mut out = Vec::new();
    for raw in ts.as_chunks::<TS_PACKET_SIZE>().0 {
        demux.push(raw, &mut out);
    }
    demux.flush(pid, &mut out);
    out
}

#[test]
fn cc_becomes_teletext() {
    let (out, _) = run(&fixture());
    let mut dec = TeletextDecoder::new(&[777]);
    let mut updates = Vec::new();
    for pes in pes_of(&out, 0x300) {
        dec.push_pes(pes.pts, &pes.data, &mut updates);
    }
    let texts: Vec<String> = updates
        .iter()
        .map(|u| u.update.screen.text())
        .filter(|t| !t.is_empty())
        .collect();
    assert!(
        texts.contains(&"Closed captions\nfrom gammity".to_owned()),
        "{texts:?}"
    );
    assert!(texts.contains(&"Second caption".to_owned()), "{texts:?}");
    assert!(updates.iter().any(|u| u.update.screen.is_empty()), "erased");
}

#[test]
fn teletext_becomes_dvb_subtitles() {
    let (out, pids) = run(&fixture());
    let mut dec = DvbSubDecoder::new(1, None);
    let mut sets: Vec<DisplaySet> = Vec::new();
    for pes in pes_of(&out, pids[0]) {
        dec.push_pes(pes.pts, &pes.data, &mut sets);
    }
    let shown: Vec<&DisplaySet> = sets.iter().filter(|s| !s.is_empty()).collect();
    assert_eq!(shown.len(), 2, "two teletext pages: {}", sets.len());
    assert!(sets.iter().any(DisplaySet::is_empty), "cleared");
    // Two lines on the first page: one region tall enough for both.
    assert!(shown[0].regions[0].height > shown[1].regions[0].height);
    let Some(dir) = std::env::var_os("GAMMITY_OCR_MODELS") else {
        return;
    };
    let engine = gammity_ocr::engine::Engine::load(&PathBuf::from(dir)).unwrap();
    let read = |s: &DisplaySet| {
        let lines = gammity_ocr::preprocess::lines(s);
        let refs: Vec<_> = lines.iter().collect();
        engine.recognize(&refs).unwrap().join("\n")
    };
    assert_eq!(
        read(shown[0]),
        "Goedenavond, dit is een test.\nÉén ijsje in het café."
    );
    assert_eq!(read(shown[1]), "Tweede ondertitel");
}
