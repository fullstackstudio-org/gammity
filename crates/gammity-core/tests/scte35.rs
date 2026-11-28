//! SCTE-35 through the processor: pass-through with PSI regeneration, PID remap and PID
//! filters, the analyzer's cue log, and manual cue insertion (`tests/fixtures/scte35_spts.ts`,
//! see `tests/fixtures/README.md`).

use std::path::Path;

use bytes::Bytes;
use gammity_core::scte35::{CueAt, CueCommand, CueRequest, CueType, Scte35Injector, Scte35Spec};
use gammity_core::stream::stages::{PidMapping, PidRef, ProcessingSpec, ProcessorFactory};
use gammity_core::{Analyzer, AnalyzerHandle, PipelineFactory, StageCtx, TsBatch, TsChunk};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::scte35::{self, Cue, SpliceCommand};
use gammity_ts::{Pat, Pmt, SectionAssembler, TsPacket};
use tokio::time::Instant;

/// Splice points of the fixture (first video PTS 127920, keyframes every 2 s).
const OUT_PTS: u64 = 307_920;
const IN_PTS: u64 = 667_920;
const PO_START_PTS: u64 = 847_920;
const PO_END_PTS: u64 = 1_027_920;

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Runs `data` through a pipeline of `factory`, `chunk` packets at a time; `between` runs
/// after `at` input packets. Returns the output.
fn run(
    factory: &ProcessorFactory,
    data: &[u8],
    chunk: usize,
    mut between: impl FnMut(usize),
) -> Vec<u8> {
    let mut pipeline = factory.build();
    let mut batch = TsBatch::new();
    let base = Instant::now();
    let mut ctx = StageCtx::new(base, 0);
    let mut out = Vec::new();
    let pkts = data.as_chunks::<TS_PACKET_SIZE>().0;
    for (i, group) in pkts.chunks(chunk).enumerate() {
        between(i * chunk);
        ctx.now = base + std::time::Duration::from_millis(i as u64);
        let bytes: Vec<u8> = group.iter().flatten().copied().collect();
        let c = TsChunk::new(Bytes::from(bytes), std::time::Instant::now()).expect("aligned");
        pipeline.selector.select(&c, &mut batch, &mut ctx);
        for stage in &mut pipeline.stages {
            stage.process(&mut batch, &mut ctx);
        }
        batch.commit();
        while let Some(b) = batch.take_chunk(7) {
            out.extend_from_slice(&b);
        }
    }
    out
}

fn last_pmt(data: &[u8]) -> Pmt {
    let mut pat_asm = SectionAssembler::new();
    let mut pmt_pid = None;
    let mut asm = SectionAssembler::new();
    let mut last = None;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == 0 {
            pat_asm.push(&p, |s| {
                pmt_pid = Pat::parse(s)
                    .ok()
                    .and_then(|pat| pat.entries.first().map(|e| e.pid));
            });
        } else if Some(p.pid()) == pmt_pid {
            asm.push(&p, |s| last = Pmt::parse(s).ok());
        }
    }
    last.expect("PMT in output")
}

fn analyze(data: &[u8]) -> AnalyzerHandle {
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    a.feed(data, Instant::now());
    let s = h.snapshot();
    assert_eq!(s.cc_errors, 0, "CC errors: {:?}", s.pids);
    h
}

fn count(data: &[u8], pid: u16) -> usize {
    data.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter(|p| TsPacket::new(p).pid() == pid)
        .count()
}

#[test]
fn analyzer_logs_the_fixture_cues() {
    let data = fixture("scte35_spts.ts");
    let h = analyze(&data);
    let cues = h.scte35_recent();
    let got: Vec<(Option<u32>, Option<Cue>, Option<u64>)> = cues
        .iter()
        .map(|c| {
            (
                c.section.event_id(),
                c.section.cue(),
                c.section.splice_pts(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                Some(100),
                Some(Cue::Out {
                    duration: Some(360_000)
                }),
                Some(OUT_PTS)
            ),
            (Some(100), Some(Cue::In), Some(IN_PTS)),
            (
                Some(200),
                Some(Cue::Out {
                    duration: Some(180_000)
                }),
                Some(PO_START_PTS)
            ),
            (Some(200), Some(Cue::In), Some(PO_END_PTS)),
        ],
        "repeats are logged once"
    );
    assert!(cues.iter().all(|c| c.pid == 500));
    assert_eq!(
        h.scte35_counts(),
        vec![("splice_insert", 2), ("time_signal", 2)]
    );
    assert!(
        cues[2]
            .summary()
            .contains("Provider Placement Opportunity Start (0x34) upid Ad-ID ABCD01234567"),
        "{}",
        cues[2].summary()
    );
}

#[test]
fn cues_pass_regeneration_and_pid_remap() {
    let data = fixture("scte35_spts.ts");
    let spec = ProcessingSpec {
        pid_map: vec![PidMapping {
            from: PidRef::Scte35,
            to: 0x600,
        }],
        ..ProcessingSpec::default()
    };
    let out = run(&ProcessorFactory::new(spec), &data, 7, |_| {});
    let pmt = last_pmt(&out);
    let s = pmt
        .streams
        .iter()
        .find(|s| s.pid == 0x600)
        .expect("remapped");
    assert_eq!(s.stream_type, scte35::STREAM_TYPE);
    assert!(scte35::has_cuei_registration(&pmt), "program loop kept");
    assert_eq!(count(&out, 0x600), count(&data, 500));
    assert_eq!(count(&out, 500), 0);
    let h = analyze(&out);
    let pts: Vec<Option<u64>> = h
        .scte35_recent()
        .iter()
        .map(|c| c.section.splice_pts())
        .collect();
    assert_eq!(
        pts,
        vec![
            Some(OUT_PTS),
            Some(IN_PTS),
            Some(PO_START_PTS),
            Some(PO_END_PTS)
        ]
    );
}

#[test]
fn keep_pids_needs_the_scte35_selector() {
    let data = fixture("scte35_spts.ts");
    let keep = |refs: Vec<PidRef>| ProcessingSpec {
        keep_pids: refs,
        ..ProcessingSpec::default()
    };
    let out = run(
        &ProcessorFactory::new(keep(vec![PidRef::Video, PidRef::Audio])),
        &data,
        7,
        |_| {},
    );
    assert_eq!(count(&out, 500), 0);
    assert!(scte35::pids(&last_pmt(&out)).is_empty());
    let out = run(
        &ProcessorFactory::new(keep(vec![PidRef::Video, PidRef::Audio, PidRef::Scte35])),
        &data,
        7,
        |_| {},
    );
    assert_eq!(count(&out, 500), count(&data, 500));
    assert_eq!(scte35::pids(&last_pmt(&out)), vec![500]);
}

#[test]
fn manual_cues_get_a_pid_and_pmt_entry() {
    let data = fixture("h264_aac_spts.ts");
    let spec = ProcessingSpec {
        scte35: Scte35Spec {
            pid: 0x1F5,
            insert: true,
        },
        ..ProcessingSpec::default()
    };
    let injector = Scte35Injector::new(0x1F5);
    let factory = ProcessorFactory::new(spec).with_scte35(injector.clone());
    let mut sent = Vec::new();
    let out = run(&factory, &data, 7, |at| {
        if at == 210 {
            assert!(injector.ready(), "PMT known by now");
            let req = CueRequest {
                kind: CueType::Out,
                duration_90k: Some(30 * 90_000),
                event_id: Some(4242),
                at: CueAt::Now,
                command: CueCommand::SpliceInsert,
            };
            sent.push(injector.insert(&req).unwrap());
            let req = CueRequest {
                kind: CueType::In,
                event_id: None,
                at: CueAt::Pts(123_456),
                command: CueCommand::TimeSignal,
                ..req
            };
            sent.push(injector.insert(&req).unwrap());
        }
    });
    let pmt = last_pmt(&out);
    assert!(
        pmt.streams
            .iter()
            .any(|s| s.pid == 0x1F5 && s.stream_type == 0x86)
    );
    assert!(scte35::has_cuei_registration(&pmt));
    assert_eq!(sent[0].event_id, 4242);
    assert_eq!(sent[1].event_id, 4242, "in reuses the out event id");
    assert!(sent[0].pts.is_some(), "now = the latest picture's PTS");
    let h = analyze(&out);
    let cues = h.scte35_recent();
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0].raw, sent[0].section);
    assert_eq!(cues[0].pid, 0x1F5);
    assert!(matches!(
        cues[0].section.command(),
        Some(SpliceCommand::Insert(_))
    ));
    assert_eq!(cues[1].section.splice_pts(), Some(123_456));
    assert_eq!(cues[1].section.cue(), Some(Cue::In));
}

#[test]
fn insertion_shares_an_input_scte35_pid_without_breaking_continuity() {
    let data = fixture("scte35_spts.ts");
    let spec = ProcessingSpec {
        scte35: Scte35Spec {
            pid: 500,
            insert: true,
        },
        ..ProcessingSpec::default()
    };
    let injector = Scte35Injector::new(500);
    let factory = ProcessorFactory::new(spec).with_scte35(injector.clone());
    let out = run(&factory, &data, 7, |at| {
        if at == 1400 {
            injector
                .insert(&CueRequest {
                    kind: CueType::Out,
                    duration_90k: None,
                    event_id: Some(7),
                    at: CueAt::Pts(1_000),
                    command: CueCommand::SpliceInsert,
                })
                .unwrap();
        }
    });
    assert_eq!(scte35::pids(&last_pmt(&out)), vec![500], "no second stream");
    let h = analyze(&out);
    let ids: Vec<Option<u32>> = h
        .scte35_recent()
        .iter()
        .map(|c| c.section.event_id())
        .collect();
    assert_eq!(ids.len(), 5, "{ids:?}");
    assert!(ids.contains(&Some(7)));
}

#[test]
fn cues_pass_into_the_mpts_with_the_service_pmt() {
    use gammity_core::mux::{
        MuxCore, MuxPidSpec, MuxServiceSpec, MuxSi, MuxSiSpec, MuxSpec, TICKS_PER_SECOND,
    };
    let data = fixture("scte35_spts.ts");
    let spec = MuxSpec {
        ca: None,
        id: "mux-scte35".into(),
        tsid: 1001,
        onid: 8720,
        bitrate_bps: 2_000_000,
        delay: std::time::Duration::from_millis(250),
        pids: MuxPidSpec::default(),
        services: vec![MuxServiceSpec::new(101, "s1".to_owned())],
        si: MuxSiSpec::default(),
    };
    let mut core = MuxCore::new(spec, 0).with_si(Box::new(MuxSi::new("mux-scte35")));
    let pkts = data.as_chunks::<TS_PACKET_SIZE>().0;
    // The fixture is 12 s long; deliver it evenly.
    let per_packet = 12 * TICKS_PER_SECOND / pkts.len() as u64;
    let mut out = Vec::new();
    let mut now = 0;
    for (i, group) in pkts.chunks(7).enumerate() {
        let arrival = (i * 7) as u64 * per_packet;
        while now < arrival {
            now += TICKS_PER_SECOND / 200;
            core.poll(now, &mut out);
        }
        let bytes: Vec<u8> = group.iter().flatten().copied().collect();
        core.push(101, &bytes, arrival);
    }
    for _ in 0..200 {
        now += TICKS_PER_SECOND / 200;
        core.poll(now, &mut out);
    }
    let pairs = core.pids_of(101);
    let &(out_pid, _) = pairs
        .iter()
        .find(|(_, i)| *i == 500)
        .expect("SCTE-35 PID mapped");
    assert_eq!(count(&out, out_pid), count(&data, 500));
    // Null packets (constant counter) are not analyzed.
    let out: Vec<u8> = out
        .as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter(|p| TsPacket::new(p).pid() != 0x1FFF)
        .flatten()
        .copied()
        .collect();
    let h = analyze(&out);
    let psi = h.psi().expect("PSI");
    let pmt = &psi.pmt(101).expect("service PMT").pmt;
    assert!(
        pmt.streams
            .iter()
            .any(|s| s.pid == out_pid && s.stream_type == scte35::STREAM_TYPE),
        "{pmt:?}"
    );
    assert!(scte35::has_cuei_registration(pmt));
    let pts: Vec<Option<u64>> = h
        .scte35_recent()
        .iter()
        .map(|c| c.section.splice_pts())
        .collect();
    assert_eq!(
        pts,
        vec![
            Some(OUT_PTS),
            Some(IN_PTS),
            Some(PO_START_PTS),
            Some(PO_END_PTS)
        ]
    );
}
