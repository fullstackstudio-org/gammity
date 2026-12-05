//! Processor v1 against the fixtures in `tests/fixtures`.
//!
//! Every test drives a real [`ProcessorFactory`] pipeline the way the stream task does
//! (select, stages, commit) and checks the output with our own parsers, the [`Analyzer`] and,
//! when it is installed, `ffprobe -show_programs -show_streams`.
//!
//! Clock: the tests use the *packet clock*. Each input packet gets a timestamp interpolated
//! from the PCR of the input (linear between consecutive PCRs), and `StageCtx::now` is set to
//! that time before the packet's chunk is processed. Input is fed one packet per chunk, so the
//! carousel can fire at packet granularity (the fixtures run at 0.2-0.6 Mbit/s, where a
//! 7-packet chunk would span 20-50 ms). This makes the interval check deterministic without a
//! runtime.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use bytes::Bytes;
use gammity_core::analyzer::psi::{ProgramFilter, PsiTracker};
use gammity_core::stream::stages::{PidMapping, PidRef, ProcessingSpec, ProcessorFactory, PsiMode};
use gammity_core::{
    Analyzer, AnalyzerHandle, Pipeline, PipelineFactory, StageCtx, TsBatch, TsChunk,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::pmt::stream_type;
use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionAssembler, SectionPacketizer, TsPacket};
use tokio::time::Instant;

type Packet = [u8; TS_PACKET_SIZE];

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn packets(data: &[u8]) -> &[Packet] {
    data.as_chunks::<TS_PACKET_SIZE>().0
}

/// Time of every packet from the PCR of the first PID that carries one.
fn packet_times(data: &[u8]) -> Vec<Duration> {
    let pkts = packets(data);
    let mut pcr_pid = None;
    let mut points: Vec<(usize, u64)> = Vec::new();
    for (i, raw) in pkts.iter().enumerate() {
        let p = TsPacket::new(raw);
        if let Some(pcr) = p.pcr() {
            let pid = *pcr_pid.get_or_insert(p.pid());
            if pid == p.pid() {
                points.push((i, pcr.to_27mhz()));
            }
        }
    }
    assert!(points.len() >= 2, "fixture needs at least two PCRs");
    let (i0, t0) = points[0];
    let at = |(ia, ta): (usize, u64), (ib, tb): (usize, u64), i: usize| -> f64 {
        let rate = (tb - ta) as f64 / (ib - ia) as f64;
        ta as f64 + rate * (i as f64 - ia as f64) - t0 as f64
    };
    (0..pkts.len())
        .map(|i| {
            let seg = points
                .windows(2)
                .find(|w| i <= w[1].0)
                .unwrap_or(&points[points.len() - 2..]);
            let ticks = at(seg[0], seg[1], i).max(-(i0 as f64));
            // Shift so the first packet is at 0 or later.
            Duration::from_nanos(((ticks.max(0.0)) * 1000.0 / 27.0) as u64)
        })
        .collect()
}

/// Output of a pipeline run: packets and the clock value they were emitted at.
struct Run {
    out: Vec<Packet>,
    times: Vec<Duration>,
}

impl Run {
    fn bytes(&self) -> Vec<u8> {
        self.out.iter().flatten().copied().collect()
    }

    fn pids(&self) -> std::collections::BTreeSet<u16> {
        self.out.iter().map(|p| TsPacket::new(p).pid()).collect()
    }

    fn count(&self, pid: u16) -> usize {
        self.out
            .iter()
            .filter(|p| TsPacket::new(p).pid() == pid)
            .count()
    }
}

/// Drives a pipeline like the stream task does, `chunk` packets per input chunk.
struct Driver {
    pipeline: Pipeline,
    batch: TsBatch,
    ctx: StageCtx,
    base: Instant,
}

impl Driver {
    fn new(spec: ProcessingSpec) -> Self {
        Self::with_factory(&ProcessorFactory::new(spec))
    }

    fn with_factory(factory: &ProcessorFactory) -> Self {
        let base = Instant::now();
        Self {
            pipeline: factory.build(),
            batch: TsBatch::new(),
            ctx: StageCtx::new(base, 0),
            base,
        }
    }

    fn feed(&mut self, data: &[u8], times: &[Duration], chunk: usize, run: &mut Run) {
        let pkts = packets(data);
        for (i, group) in pkts.chunks(chunk).enumerate() {
            let at = times[(i * chunk + group.len() - 1).min(times.len() - 1)];
            self.ctx.now = self.base + at;
            let bytes: Vec<u8> = group.iter().flatten().copied().collect();
            let c = TsChunk::new(Bytes::from(bytes), std::time::Instant::now()).expect("aligned");
            self.pipeline
                .selector
                .select(&c, &mut self.batch, &mut self.ctx);
            for stage in &mut self.pipeline.stages {
                stage.process(&mut self.batch, &mut self.ctx);
            }
            self.batch.commit();
            while let Some(b) = self.batch.take_chunk(7) {
                for p in packets(&b) {
                    run.out.push(*p);
                    run.times.push(at);
                }
            }
        }
    }
}

fn process(spec: ProcessingSpec, data: &[u8], chunk: usize) -> Run {
    let times = packet_times(data);
    let mut run = Run {
        out: Vec::new(),
        times: Vec::new(),
    };
    Driver::new(spec).feed(data, &times, chunk, &mut run);
    run
}

/// Every section on `pid`, with the emission time of the packet that completed it.
fn sections(run: &Run, pid: u16) -> Vec<(Duration, Vec<u8>)> {
    let mut asm = SectionAssembler::new();
    let mut out = Vec::new();
    for (p, t) in run.out.iter().zip(&run.times) {
        let pkt = TsPacket::new(p);
        if pkt.pid() == pid {
            asm.push(&pkt, |s| out.push((*t, s.to_vec())));
        }
    }
    out
}

/// Input PSI of the program `pnr` (or the first one).
fn input_pmt(data: &[u8], pnr: Option<u16>) -> (u16, Pmt) {
    let mut t = PsiTracker::new(pnr.map_or(ProgramFilter::First, ProgramFilter::Number));
    for raw in packets(data) {
        t.push(&TsPacket::new(raw));
        if let Some((pid, pmt)) = t.first_pmt() {
            return (pid, pmt.clone());
        }
    }
    panic!("no PMT in input");
}

/// Checks the output PSI (CRC valid on every section, one PAT entry, PMT at the PAT's PID,
/// intervals) and returns the last PMT and its PID.
fn check_psi(run: &Run, pnr: u16, interval: Duration) -> (u16, Pmt) {
    let pats = sections(run, 0);
    assert!(pats.len() >= 15, "PAT repeated over 2 s: {}", pats.len());
    let pat = Pat::parse(&pats[0].1).expect("PAT CRC");
    assert_eq!(pat.entries.len(), 1);
    let pmt_pid = pat.pmt_pid(pnr).expect("program in PAT");
    for (_, s) in &pats {
        assert_eq!(Pat::parse(s).expect("PAT CRC"), pat);
    }
    let pmts = sections(run, pmt_pid);
    assert!(pmts.len() >= 15);
    let mut last = None;
    for (_, s) in &pmts {
        let pmt = Pmt::parse(s).expect("PMT CRC");
        assert_eq!(pmt.program_number, pnr);
        last = Some(pmt);
    }
    for list in [&pats, &pmts] {
        for w in list.windows(2).skip(1) {
            let d = w[1].0 - w[0].0;
            let lo = interval - Duration::from_millis(20);
            let hi = interval + Duration::from_millis(20);
            assert!(
                lo <= d && d <= hi,
                "PSI interval {d:?} outside {lo:?}..{hi:?}"
            );
        }
    }
    (pmt_pid, last.expect("PMT"))
}

/// Runs the output through the analyzer: no CC errors, no sync errors.
fn check_clean(run: &Run) -> AnalyzerHandle {
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    let base = Instant::now();
    for (p, t) in run.out.iter().zip(&run.times) {
        a.feed(p, base + *t);
    }
    let s = h.snapshot();
    assert_eq!(s.cc_errors, 0, "CC errors in output: {:?}", s.pids);
    assert_eq!(s.sync_errors, 0);
    h
}

/// `ffprobe -show_programs -show_streams` on the output, if ffprobe is installed.
fn ffprobe(run: &Run, name: &str) -> Option<serde_json::Value> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let path = dir.join(format!("processor-{name}.ts"));
    std::fs::write(&path, run.bytes()).expect("write output");
    let out = match Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_programs",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(&path)
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            eprintln!("ffprobe not available ({e}); skipping ffprobe check");
            return None;
        }
    };
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "ffprobe reported errors: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(serde_json::from_slice(&out.stdout).expect("ffprobe json"))
}

/// `(pid, codec_name)` of the streams of the single program ffprobe reports, plus pmt/pcr pid.
fn ffprobe_program(v: &serde_json::Value, pnr: u16) -> (u64, u64, Vec<(u16, String)>) {
    let programs = v["programs"].as_array().expect("programs");
    assert_eq!(programs.len(), 1, "one program: {v}");
    let p = &programs[0];
    assert_eq!(p["program_id"].as_u64(), Some(u64::from(pnr)));
    let streams = p["streams"]
        .as_array()
        .expect("streams")
        .iter()
        .map(|s| {
            let id = s["id"].as_str().expect("id");
            let pid = u16::from_str_radix(id.trim_start_matches("0x"), 16).expect("hex");
            (pid, s["codec_name"].as_str().unwrap_or("").to_string())
        })
        .collect();
    (
        p["pmt_pid"].as_u64().expect("pmt"),
        p["pcr_pid"].as_u64().expect("pcr"),
        streams,
    )
}

fn map(from: u16, to: u16) -> PidMapping {
    PidMapping {
        from: PidRef::Pid(from),
        to,
    }
}

fn pids(list: &[u16]) -> Vec<PidRef> {
    list.iter().copied().map(PidRef::Pid).collect()
}

#[test]
fn h264_aac_remap_pids_and_pmt_pid() {
    let data = fixture("h264_aac_spts.ts");
    let spec = ProcessingSpec {
        pid_map: vec![map(0x100, 0x200), map(0x1000, 0x50)],
        ..ProcessingSpec::default()
    };
    let run = process(spec, &data, 1);
    let (pmt_pid, pmt) = check_psi(&run, 1, Duration::from_millis(100));
    assert_eq!(pmt_pid, 0x50);
    assert_eq!(pmt.pcr_pid, 0x200);
    let es: Vec<(u8, u16)> = pmt.streams.iter().map(|s| (s.stream_type, s.pid)).collect();
    assert_eq!(
        es,
        vec![(stream_type::H264, 0x200), (stream_type::AAC_ADTS, 0x101)]
    );
    assert_eq!(run.pids(), [0, 0x11, 0x50, 0x101, 0x200].into());
    // No packet lost: every input ES packet is in the output.
    let input_count = |pid| {
        packets(&data)
            .iter()
            .filter(|p| TsPacket::new(p).pid() == pid)
            .count()
    };
    assert_eq!(run.count(0x200), input_count(0x100));
    assert_eq!(run.count(0x101), input_count(0x101));
    check_clean(&run);

    if let Some(v) = ffprobe(&run, "h264") {
        let (pmt, pcr, streams) = ffprobe_program(&v, 1);
        assert_eq!((pmt, pcr), (0x50, 0x200));
        assert_eq!(streams, vec![(0x200, "h264".into()), (0x101, "aac".into())]);
    }
}

#[test]
fn mpeg2_mp2_drop_audio_with_7_packet_chunks() {
    let data = fixture("mpeg2_mp2_spts.ts");
    let spec = ProcessingSpec {
        drop_pids: pids(&[0x211]),
        ..ProcessingSpec::default()
    };
    // 7-packet chunks: the datagram size of a real UDP source. The interval check is not
    // meaningful at this bitrate with that granularity, so only content is checked here.
    let run7 = process(spec.clone(), &data, 7);
    assert_eq!(run7.pids(), [0, 0x11, 0x200, 0x210].into());
    check_clean(&run7);

    let run = process(spec, &data, 1);
    let (pmt_pid, pmt) = check_psi(&run, 0x0102, Duration::from_millis(100));
    assert_eq!(pmt_pid, 0x200);
    assert_eq!(pmt.streams.len(), 1);
    assert_eq!(pmt.streams[0].pid, 0x210);
    assert_eq!(run.count(0x211), 0);
    check_clean(&run);
    if let Some(v) = ffprobe(&run, "mpeg2") {
        let (_, pcr, streams) = ffprobe_program(&v, 0x0102);
        assert_eq!(pcr, 0x210);
        assert_eq!(streams, vec![(0x210, "mpeg2video".into())]);
    }
}

#[test]
fn hevc_keep_pids_and_remap_keeps_descriptors() {
    let data = fixture("hevc_ac3_spts.ts");
    let spec = ProcessingSpec {
        keep_pids: pids(&[0xFB0, 0xFB2]),
        pid_map: vec![map(0xFB2, 0x300)],
        ..ProcessingSpec::default()
    };
    let run = process(spec, &data, 1);
    let (_, pmt) = check_psi(&run, 0x2001, Duration::from_millis(100));
    let (_, input) = input_pmt(&data, None);
    assert_eq!(pmt.streams.len(), 2);
    assert_eq!(pmt.streams[0], input.streams[0]);
    assert_eq!(
        pmt.streams[1],
        PmtStream {
            pid: 0x300,
            ..input.streams[2].clone()
        }
    );
    assert_eq!(pmt.program_descriptors, input.program_descriptors);
    assert_eq!(run.count(0xFB1), 0);
    assert_eq!(run.count(0xFB2), 0);
    assert!(run.count(0x300) > 0);
    check_clean(&run);
    if let Some(v) = ffprobe(&run, "hevc") {
        let (_, _, streams) = ffprobe_program(&v, 0x2001);
        assert_eq!(
            streams,
            vec![(0xFB0, "hevc".into()), (0x300, "eac3".into())]
        );
    }
}

#[test]
fn mpts_selects_program_by_pnr_and_first_by_default() {
    let data = fixture("mpts_3programs.ts");
    for (pnr, expect) in [(Some(102u16), 102u16), (Some(103), 103), (None, 101)] {
        let spec = ProcessingSpec {
            pnr,
            ..ProcessingSpec::default()
        };
        let run = process(spec, &data, 1);
        let (in_pmt_pid, input) = input_pmt(&data, Some(expect));
        let (pmt_pid, pmt) = check_psi(&run, expect, Duration::from_millis(100));
        assert_eq!(pmt_pid, in_pmt_pid);
        assert_eq!(pmt.streams, input.streams);
        assert_eq!(pmt.pcr_pid, input.pcr_pid);
        let mut expected: std::collections::BTreeSet<u16> =
            input.streams.iter().map(|s| s.pid).collect();
        expected.insert(0);
        expected.insert(0x11); // regenerated SDT
        expected.insert(pmt_pid);
        expected.insert(input.pcr_pid);
        assert_eq!(run.pids(), expected, "program {expect}");
        check_clean(&run);
        if let Some(v) = ffprobe(&run, &format!("mpts{expect}")) {
            let (_, _, streams) = ffprobe_program(&v, expect);
            let pids: Vec<u16> = streams.iter().map(|s| s.0).collect();
            let want: Vec<u16> = input.streams.iter().map(|s| s.pid).collect();
            assert_eq!(pids, want);
        }
    }
}

#[test]
fn dropped_pcr_stream_keeps_pcr_only_packets() {
    let data = fixture("h264_aac_spts.ts");
    let spec = ProcessingSpec {
        drop_pids: pids(&[0x100]),
        ..ProcessingSpec::default()
    };
    let run = process(spec, &data, 1);
    let (_, pmt) = check_psi(&run, 1, Duration::from_millis(100));
    assert_eq!(pmt.pcr_pid, 0x100);
    assert_eq!(pmt.streams.len(), 1);
    let pcr_packets: Vec<&Packet> = run
        .out
        .iter()
        .filter(|p| TsPacket::new(p).pid() == 0x100)
        .collect();
    assert!(!pcr_packets.is_empty());
    for p in &pcr_packets {
        let t = TsPacket::new(p);
        assert!(!t.has_payload() && t.pcr().is_some());
    }
    check_clean(&run);
    if let Some(v) = ffprobe(&run, "pcronly") {
        let (_, pcr, streams) = ffprobe_program(&v, 1);
        assert_eq!(pcr, 0x100);
        assert_eq!(streams, vec![(0x101, "aac".into())]);
    }
}

#[test]
fn passthrough_forwards_everything_but_drop_pids() {
    let data = fixture("h264_aac_spts.ts");
    let spec = ProcessingSpec {
        psi_mode: PsiMode::Passthrough,
        drop_pids: pids(&[0x101]),
        pid_map: vec![map(0x100, 0x200)], // ignored in passthrough
        ..ProcessingSpec::default()
    };
    let run = process(spec, &data, 7);
    let expected: Vec<u8> = packets(&data)
        .iter()
        .filter(|p| TsPacket::new(p).pid() != 0x101)
        .flatten()
        .copied()
        .collect();
    assert_eq!(run.bytes(), expected);
}

#[test]
fn input_switch_keeps_cc_continuous_and_marks_pcr_discontinuity() {
    let data = fixture("h264_aac_spts.ts");
    let times = packet_times(&data);
    let mut run = Run {
        out: Vec::new(),
        times: Vec::new(),
    };
    let mut d = Driver::new(ProcessingSpec {
        timestamps: gammity_core::Timestamps::Passthrough,
        ..ProcessingSpec::default()
    });
    let half = packets(&data).len() / 2 * TS_PACKET_SIZE;
    d.feed(&data[..half], &times, 7, &mut run);
    let before = run.out.len();
    // Switch to an "other input" that starts from the beginning: every CC jumps.
    d.pipeline.input_switch(&mut d.ctx);
    let later: Vec<Duration> = times.iter().map(|t| *t + Duration::from_secs(1)).collect();
    d.feed(&data, &later, 7, &mut run);
    let first_after = TsPacket::new(&run.out[before]);
    assert_eq!(
        first_after.pid(),
        0x100,
        "discontinuity packet on the PCR PID first"
    );
    assert!(first_after.discontinuity() && !first_after.has_payload());
    check_clean(&run);
}

#[test]
fn continuous_timestamps_do_not_flag_a_switch_and_keep_the_pcr_going() {
    let data = fixture("h264_aac_spts.ts");
    let times = packet_times(&data);
    let mut run = Run {
        out: Vec::new(),
        times: Vec::new(),
    };
    let mut d = Driver::new(ProcessingSpec::default());
    let half = packets(&data).len() / 2 * TS_PACKET_SIZE;
    d.feed(&data[..half], &times, 7, &mut run);
    let before = run.out.len();
    // A hard switch (no splice information) to an input that starts from the beginning: its
    // clock is seconds behind.
    d.pipeline.input_switch(&mut d.ctx);
    let later: Vec<Duration> = times.iter().map(|t| *t + Duration::from_secs(1)).collect();
    d.feed(&data, &later, 7, &mut run);
    assert!(
        run.out[before..]
            .iter()
            .all(|p| !TsPacket::new(p).discontinuity()),
        "nothing flagged"
    );
    // The PCR never goes backwards over the switch.
    let pcrs: Vec<u64> = run
        .out
        .iter()
        .filter_map(|p| TsPacket::new(p).pcr())
        .map(|p| p.to_27mhz())
        .collect();
    assert!(pcrs.windows(2).all(|w| w[1] > w[0]), "PCR went backwards");
    check_clean(&run);
}

#[test]
fn input_switch_takes_the_known_psi_of_the_new_input() {
    // The new input has another PID layout. The stream task switches once its monitor knows
    // the new PAT/PMT and hands them over, so its packets pass before its next PMT arrives.
    let first = fixture("h264_aac_spts.ts");
    let second = fixture("mpeg2_mp2_spts.ts");
    let mut run = Run {
        out: Vec::new(),
        times: Vec::new(),
    };
    let mut d = Driver::new(ProcessingSpec::default());
    d.feed(&first, &packet_times(&first), 7, &mut run);
    let known = AnalyzerHandle::new();
    Analyzer::new(known.clone()).feed(&second, Instant::now());
    let (pmt_pid, pmt) = input_pmt(&second, None);
    let video = pmt
        .streams
        .iter()
        .find(|s| s.stream_type == stream_type::MPEG2_VIDEO)
        .expect("mpeg2 video")
        .pid;
    // The new input's data without any PAT/PMT: only a plan from the known PSI passes it.
    let stripped: Vec<u8> = packets(&second)
        .iter()
        .filter(|p| {
            let pid = TsPacket::new(p).pid();
            pid != 0 && pid != pmt_pid
        })
        .flatten()
        .copied()
        .collect();
    d.ctx.input_psi = known.psi();
    d.pipeline.input_switch(&mut d.ctx);
    d.ctx.input_psi = None;
    let before = run.out.len();
    let later: Vec<Duration> = packet_times(&stripped)
        .iter()
        .map(|t| *t + Duration::from_secs(60))
        .collect();
    d.feed(&stripped, &later, 7, &mut run);
    let after = &run.out[before..];
    assert!(
        after.iter().any(|p| TsPacket::new(p).pid() == video),
        "the new input's video passes without its PMT on the wire"
    );
}

/// Builds a synthetic SPTS: PSI every `psi_every` packets, ES packets on the PMT's PIDs.
struct Synth {
    out: Vec<u8>,
    cc: std::collections::HashMap<u16, u8>,
}

impl Synth {
    fn section(&mut self, pid: u16, section: &[u8]) {
        let cc = self.cc.entry(pid).or_default();
        *cc = SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(section, *cc, &mut self.out);
    }

    fn es(&mut self, pid: u16) {
        let cc = self.cc.entry(pid).or_default();
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | *cc;
        *cc = (*cc + 1) & 0x0F;
        self.out.extend_from_slice(&p);
    }
}

fn synth_pmt(version: u8, pids: &[u16]) -> Vec<u8> {
    Pmt {
        program_number: 1,
        version,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: 0x100,
        program_descriptors: Vec::new(),
        streams: pids
            .iter()
            .map(|&pid| PmtStream {
                stream_type: if pid == 0x100 { 0x1B } else { 0x0F },
                pid,
                descriptors: Vec::new(),
            })
            .collect(),
    }
    .to_section()
    .expect("pmt")
}

#[test]
fn pmt_change_bumps_output_version_exactly_once() {
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 1,
            pid: 0x1000,
        }],
    )
    .to_section()
    .expect("pat");
    // v0: two streams. v1: a third stream (output changes). v2: same content as v1 with a new
    // input version (no output change). v3: adds 0x103, which is dropped (no output change).
    let phases = [
        synth_pmt(0, &[0x100, 0x101]),
        synth_pmt(1, &[0x100, 0x101, 0x102]),
        synth_pmt(2, &[0x100, 0x101, 0x102]),
        synth_pmt(3, &[0x100, 0x101, 0x102, 0x103]),
    ];
    let mut s = Synth {
        out: Vec::new(),
        cc: Default::default(),
    };
    for pmt in &phases {
        for _ in 0..20 {
            s.section(0, &pat);
            s.section(0x1000, pmt);
            for _ in 0..10 {
                for pid in [0x100, 0x101, 0x102, 0x103] {
                    s.es(pid);
                }
            }
        }
    }
    // 1 ms per packet: 42 packets per PSI round, so the 100 ms carousel fires every ~2 rounds.
    let n = s.out.len() / TS_PACKET_SIZE;
    let times: Vec<Duration> = (0..n as u64).map(Duration::from_millis).collect();
    let spec = ProcessingSpec {
        drop_pids: pids(&[0x103]),
        ..ProcessingSpec::default()
    };
    let mut run = Run {
        out: Vec::new(),
        times: Vec::new(),
    };
    Driver::new(spec).feed(&s.out, &times, 1, &mut run);

    let versions: Vec<u8> = sections(&run, 0x1000)
        .iter()
        .map(|(_, s)| Pmt::parse(s).expect("CRC").version)
        .collect();
    let mut distinct = versions.clone();
    distinct.dedup();
    assert_eq!(distinct, vec![0, 1], "output PMT versions: {versions:?}");
    let last = sections(&run, 0x1000)
        .last()
        .map(|(_, s)| Pmt::parse(s).expect("CRC"));
    assert_eq!(last.map(|p| p.streams.len()), Some(3));
    // The PAT never changed, so its version never moved.
    assert!(
        sections(&run, 0)
            .iter()
            .all(|(_, s)| Pat::parse(s).expect("CRC").version == 0)
    );
    assert_eq!(run.count(0x103), 0);
    check_clean(&run);
}

#[test]
fn analyzer_on_raw_input() {
    for (name, programs) in [("h264_aac_spts.ts", 1usize), ("mpts_3programs.ts", 3)] {
        let data = fixture(name);
        let times = packet_times(&data);
        let h = AnalyzerHandle::new();
        let mut a = Analyzer::new(h.clone());
        let base = Instant::now();
        let mut psi_updates = 0;
        let mut rx = h.subscribe_psi();
        for (p, t) in packets(&data).iter().zip(&times) {
            a.feed(p, base + *t);
            if rx.has_changed().unwrap_or(false) {
                rx.borrow_and_update();
                psi_updates += 1;
            }
        }
        let s = h.snapshot();
        assert_eq!(s.packets as usize, packets(&data).len());
        assert_eq!(s.cc_errors, 0);
        assert!(s.onair, "{name}");
        assert!(!s.scrambled);
        let psi = s.psi.expect("psi");
        assert_eq!(psi.pmts.len(), programs);
        // PAT first, then one update per PMT: the repeated sections do not republish.
        assert_eq!(psi_updates, programs + 1, "{name}");
        // Bitrate of the first 1 s window roughly matches the file average.
        let avg = (data.len() * 8) as f64 / times.last().expect("times").as_secs_f64();
        let ratio = s.bitrate_bps as f64 / avg;
        assert!(
            (0.5..2.0).contains(&ratio),
            "{name}: {} vs {avg}",
            s.bitrate_bps
        );
        assert!(s.pids.iter().all(|p| p.cc_errors == 0));
    }
}

// ---- Processor v2 (task 2.2) ----

use gammity_core::StreamId;
use gammity_core::stream::stages::{
    EitPolicy, Languages, LiveService, PidLayout, PsiVersionStore, ServiceSpec, SiPolicy, SiTables,
    TdtPolicy,
};
use gammity_ts::{Eit, Sdt, Tdt};

fn sdts(run: &Run) -> Vec<(Duration, Sdt)> {
    sections(run, 0x11)
        .into_iter()
        .map(|(t, s)| (t, Sdt::parse(&s).expect("SDT CRC")))
        .collect()
}

fn named(name: &str) -> LiveService {
    LiveService::new(ServiceSpec {
        name: Some(name.into()),
        provider: Some("gammity".into()),
        fallback_name: "fallback".into(),
        ..ServiceSpec::default()
    })
}

fn empty_run() -> Run {
    Run {
        out: Vec::new(),
        times: Vec::new(),
    }
}

/// One MPTS, three outgoing SPTS (what three streams sharing one source each see): every one
/// with its own program number, tsid and service name.
#[test]
fn mpts_to_three_spts_with_set_pnr_tsid_and_service_name() {
    let data = fixture("mpts_3programs.ts");
    let times = packet_times(&data);
    for (pnr, out_pnr, tsid) in [(101u16, 1u16, 1001u16), (102, 2, 1002), (103, 3, 1003)] {
        let spec = ProcessingSpec {
            pnr: Some(pnr),
            set_pnr: Some(out_pnr),
            set_tsid: Some(tsid),
            set_onid: Some(0x2200),
            ..ProcessingSpec::default()
        };
        let name = format!("Channel {out_pnr}");
        let factory = ProcessorFactory::new(spec).with_service(named(&name));
        let mut run = empty_run();
        Driver::with_factory(&factory).feed(&data, &times, 1, &mut run);

        let (_, pmt) = check_psi(&run, out_pnr, Duration::from_millis(100));
        let (_, input) = input_pmt(&data, Some(pnr));
        assert_eq!(pmt.streams, input.streams);
        let pat = Pat::parse(&sections(&run, 0)[0].1).expect("PAT");
        assert_eq!(pat.transport_stream_id, tsid);

        let sdts = sdts(&run);
        assert!(sdts.len() >= 3, "SDT repeated: {}", sdts.len());
        for w in sdts.windows(2) {
            let d = w[1].0 - w[0].0;
            assert!(
                (Duration::from_millis(480)..=Duration::from_millis(520)).contains(&d),
                "SDT interval {d:?}"
            );
        }
        let sdt = &sdts[0].1;
        assert!(sdt.actual);
        assert_eq!(
            (sdt.transport_stream_id, sdt.original_network_id),
            (tsid, 0x2200)
        );
        assert_eq!(sdt.services.len(), 1, "only our own service");
        let service = &sdt.services[0];
        assert_eq!(service.service_id, out_pnr);
        assert_eq!(service.name().as_deref(), Some(name.as_str()));
        assert_eq!(service.provider().as_deref(), Some("gammity"));
        assert!(sdts.iter().all(|(_, s)| s.version == sdt.version));
        check_clean(&run);
        if let Some(v) = ffprobe(&run, &format!("v2-mpts{pnr}")) {
            let (_, _, streams) = ffprobe_program(&v, out_pnr);
            assert_eq!(streams.len(), input.streams.len());
            let p = &v["programs"][0];
            assert_eq!(
                p["tags"]["service_name"].as_str(),
                Some(name.as_str()),
                "{v}"
            );
        }
    }
}

/// The first PMT section of the output.
fn pmt_section(run: &Run) -> Vec<u8> {
    let pat = Pat::parse(&sections(run, 0)[0].1).expect("PAT");
    let pid = pat.entries[0].pid;
    sections(run, pid)[0].1.clone()
}

/// Two inputs with the same composition (H.264 + AAC) but different PIDs, PMT PID and program
/// number give a byte-identical PMT with `pid_layout: normalize`.
#[test]
fn normalize_gives_byte_identical_pmt_for_inputs_of_the_same_composition() {
    let spec = |pnr| ProcessingSpec {
        pnr,
        set_pnr: Some(1),
        pid_layout: PidLayout::Normalize,
        ..ProcessingSpec::default()
    };
    let (fa, fb) = (fixture("h264_aac_spts.ts"), fixture("mpts_3programs.ts"));
    let a = process(spec(None), &fa, 1);
    let b = process(spec(Some(101)), &fb, 1);
    let (in_a, in_b) = (input_pmt(&fa, None), input_pmt(&fb, Some(101)));
    assert_ne!(in_a.0, in_b.0, "the inputs differ in PMT PID");
    assert_ne!(in_a.1.streams[0].pid, in_b.1.streams[0].pid);
    let (pa, pb) = (pmt_section(&a), pmt_section(&b));
    assert_eq!(pa, pb, "normalized PMT sections differ");
    let pmt = Pmt::parse(&pa).expect("PMT");
    let pids: Vec<u16> = pmt.streams.iter().map(|s| s.pid).collect();
    assert_eq!(pids, vec![0x101, 0x110]);
    assert_eq!(pmt.pcr_pid, 0x101);
    assert_eq!(a.pids(), [0, 0x11, 0x100, 0x101, 0x110].into());
    check_clean(&a);
    check_clean(&b);
}

/// A service name change through the live settings (what a hot reload does) moves only the
/// SDT version; PAT and PMT keep theirs, also when the stream task restarts afterwards.
#[test]
fn service_name_change_bumps_only_the_sdt_version() {
    let data = fixture("h264_aac_spts.ts");
    let times = packet_times(&data);
    let live = named("Before");
    let factory = ProcessorFactory::new(ProcessingSpec::default())
        .with_service(live.clone())
        .with_version_store(PsiVersionStore::new(), StreamId::new("s"));
    let mut run = empty_run();
    let mut d = Driver::with_factory(&factory);
    d.feed(&data, &times, 1, &mut run);
    live.set(ServiceSpec {
        name: Some("After".into()),
        ..(*live.get()).clone()
    });
    let later: Vec<Duration> = times.iter().map(|t| *t + Duration::from_secs(3)).collect();
    // The fixture starts over (counters restart), as after an input switch.
    d.pipeline.input_switch(&mut d.ctx);
    d.feed(&data, &later, 1, &mut run);
    // A restart (new pipeline from the same factory) with unchanged settings.
    let mut run2 = empty_run();
    Driver::with_factory(&factory).feed(&data, &times, 1, &mut run2);

    let mut distinct: Vec<(u8, Option<String>)> = sdts(&run)
        .into_iter()
        .map(|(_, s)| (s.version, s.services[0].name()))
        .collect();
    distinct.dedup();
    assert_eq!(
        distinct,
        vec![(0, Some("Before".into())), (1, Some("After".into()))]
    );
    for r in [&run, &run2] {
        assert!(
            sections(r, 0)
                .iter()
                .all(|(_, s)| Pat::parse(s).expect("PAT").version == 0)
        );
        assert!(
            sections(r, 0x1000)
                .iter()
                .all(|(_, s)| Pmt::parse(s).expect("PMT").version == 0)
        );
    }
    assert!(
        sdts(&run2)
            .iter()
            .all(|(_, s)| { s.version == 1 && s.services[0].name().as_deref() == Some("After") })
    );
    check_clean(&run);
}

/// A synthetic SPTS with DVB SI: SDT (our service and another), EIT p/f actual for both
/// services, EIT other, NIT, CAT and TDT.
fn si_stream() -> (Vec<u8>, Vec<Duration>) {
    use gammity_ts::descriptor::ServiceDescriptor;
    use gammity_ts::text::Charset;
    use gammity_ts::{Cat, EitEvent, KnownDescriptor, Nit, SdtService, UtcTime};

    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 1,
            pid: 0x1000,
        }],
    )
    .to_section()
    .expect("pat");
    let pmt = synth_pmt(0, &[0x100, 0x101]);
    let service = |id, name: &str| SdtService {
        service_id: id,
        eit_schedule: false,
        eit_present_following: true,
        running_status: 4,
        free_ca_mode: false,
        descriptors: vec![
            KnownDescriptor::Service(ServiceDescriptor::new(
                0x19,
                "Input P",
                name,
                Charset::Iso6937,
            ))
            .to_descriptor()
            .expect("descriptor"),
        ],
    };
    let sdt = Sdt {
        actual: true,
        transport_stream_id: 1,
        original_network_id: 0x55,
        version: 4,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: vec![service(2, "Other"), service(1, "Input Name")],
    }
    .to_section()
    .expect("sdt");
    let eit = |table_id, service_id| {
        Eit {
            table_id,
            service_id,
            version: 1,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            transport_stream_id: 1,
            original_network_id: 0x55,
            segment_last_section_number: 0,
            last_table_id: table_id,
            events: vec![EitEvent::new(1_800_000_000, 3600, Vec::new())],
        }
        .to_section()
        .expect("eit")
    };
    let nit = Nit {
        actual: true,
        network_id: 0x55,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        network_descriptors: Vec::new(),
        transport_streams: Vec::new(),
    }
    .to_section()
    .expect("nit");
    let cat = Cat {
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        descriptors: Vec::new(),
    }
    .to_section()
    .expect("cat");
    let tdt = Tdt {
        utc: UtcTime::from_unix(1_800_000_000).expect("time"),
    }
    .to_section();

    let mut s = Synth {
        out: Vec::new(),
        cc: Default::default(),
    };
    for _ in 0..60 {
        s.section(0, &pat);
        s.section(0x1000, &pmt);
        s.section(0x11, &sdt);
        s.section(0x12, &eit(0x4E, 1));
        s.section(0x12, &eit(0x4E, 2));
        s.section(0x12, &eit(0x4F, 1));
        s.section(0x10, &nit);
        s.section(0x01, &cat);
        s.section(0x14, &tdt);
        for _ in 0..20 {
            for pid in [0x100, 0x101] {
                s.es(pid);
            }
        }
    }
    let n = s.out.len() / TS_PACKET_SIZE;
    // 1 ms per packet.
    let times = (0..n as u64).map(Duration::from_millis).collect();
    (s.out, times)
}

fn run_with(spec: ProcessingSpec, service: LiveService) -> Run {
    let (data, times) = si_stream();
    let mut run = empty_run();
    Driver::with_factory(&ProcessorFactory::new(spec).with_service(service))
        .feed(&data, &times, 7, &mut run);
    run
}

#[test]
fn eit_is_rewritten_and_si_policies_apply() {
    let spec = ProcessingSpec {
        set_pnr: Some(9),
        set_tsid: Some(77),
        set_onid: Some(5),
        tables: SiTables {
            nit: SiPolicy::Pass,
            eit: EitPolicy::Pass,
            cat: SiPolicy::Drop,
            tdt: TdtPolicy::Drop,
            tot: None,
        },
        ..ProcessingSpec::default()
    };
    // No name in the config: the input SDT's name and provider pass through.
    let run = run_with(spec, LiveService::default());
    let eits: Vec<Eit> = sections(&run, 0x12)
        .iter()
        .map(|(_, s)| Eit::parse(s).expect("EIT CRC"))
        .collect();
    assert!(eits.len() >= 50, "EIT forwarded: {}", eits.len());
    for e in &eits {
        assert_eq!(e.table_id, 0x4E, "EIT other dropped");
        assert_eq!(
            (e.service_id, e.transport_stream_id, e.original_network_id),
            (9, 77, 5)
        );
    }
    assert!(run.count(0x10) > 0, "NIT passes");
    assert_eq!(run.count(0x01), 0, "CAT dropped");
    assert_eq!(run.count(0x14), 0, "TDT dropped");
    let sdts = sdts(&run);
    let sdt = &sdts.last().expect("SDT").1;
    assert_eq!((sdt.transport_stream_id, sdt.original_network_id), (77, 5));
    assert_eq!(sdt.services.len(), 1);
    let s = &sdt.services[0];
    assert_eq!(s.service_id, 9);
    assert_eq!(s.name().as_deref(), Some("Input Name"));
    assert_eq!(s.provider().as_deref(), Some("Input P"));
    assert_eq!(
        s.service_descriptor().expect("descriptor").service_type,
        0x19
    );
    assert!(s.eit_present_following);
    // The SDT waited for the input SDT instead of announcing the fallback name first.
    assert!(sdts.iter().all(|(_, x)| x.version == sdts[0].1.version));
    check_clean(&run);
}

#[test]
fn eit_drop_and_tdt_generate() {
    let spec = ProcessingSpec {
        tables: SiTables {
            eit: EitPolicy::Drop,
            tdt: TdtPolicy::Generate,
            ..SiTables::default()
        },
        ..ProcessingSpec::default()
    };
    let run = run_with(spec, named("Mine"));
    assert_eq!(run.count(0x12), 0, "EIT dropped");
    assert_eq!(run.count(0x10), 0, "NIT dropped by default");
    let tdts = sections(&run, 0x14);
    assert!(!tdts.is_empty(), "TDT generated");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    for (_, t) in &tdts {
        let at = Tdt::parse(t)
            .expect("TDT")
            .utc
            .to_unix()
            .expect("valid time");
        assert!((now - at).abs() < 60, "generated from the system clock");
    }
    let s = &sdts(&run)[0].1.services[0];
    assert_eq!(s.name().as_deref(), Some("Mine"));
    assert!(!s.eit_present_following, "no EIT, so no EIT flag");
}

#[test]
fn tdt_generate_with_a_tot() {
    use gammity_core::time_offset::{TotOffset, TotSpec};
    let spec = ProcessingSpec {
        tables: SiTables {
            tdt: TdtPolicy::Generate,
            tot: Some(TotSpec {
                country: *b"NLD",
                region_id: 0,
                offset: TotOffset::Zone("Europe/Amsterdam".to_owned()),
            }),
            ..SiTables::default()
        },
        ..ProcessingSpec::default()
    };
    let run = run_with(spec, named("Mine"));
    let all = sections(&run, 0x14);
    let tots: Vec<_> = all.iter().filter(|(_, s)| s[0] == 0x73).collect();
    assert!(all.iter().any(|(_, s)| s[0] == 0x70), "TDT still generated");
    assert!(!tots.is_empty(), "TOT generated");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    for (_, t) in tots {
        let tot = gammity_ts::Tot::parse(t).expect("TOT with a valid CRC");
        assert!((now - tot.utc.to_unix().expect("time")).abs() < 60);
        let entries = tot.local_time_offsets();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].country, *b"NLD");
        assert!(matches!(entries[0].offset(), 60 | 120), "CET or CEST");
    }
}

#[test]
fn selectors_and_languages_on_the_hevc_fixture() {
    use gammity_ts::Codec;
    let data = fixture("hevc_ac3_spts.ts");
    // The input PMT itself changes once early on (ffmpeg fills in the AC-3 descriptor), so the
    // last output PMT is checked rather than the PSI intervals.
    let out_pids = |spec: ProcessingSpec| {
        let run = process(spec, &data, 1);
        let (_, last) = sections(&run, 0xFA0).pop().expect("PMT");
        let pmt = Pmt::parse(&last).expect("PMT CRC");
        assert_eq!(pmt.program_number, 0x2001);
        check_clean(&run);
        pmt.streams.iter().map(|s| s.pid).collect::<Vec<u16>>()
    };
    // Keep the video and the German audio by selector.
    let keep = ProcessingSpec {
        keep_pids: vec![PidRef::Video, PidRef::AudioLang(*b"deu")],
        ..ProcessingSpec::default()
    };
    assert_eq!(out_pids(keep), vec![0xFB0, 0xFB2]);
    // English preferred over German; the codec selector renumbers the E-AC-3.
    let prefer = ProcessingSpec {
        languages: Languages {
            audio: vec![*b"eng", *b"deu"],
            subtitle: Vec::new(),
        },
        pid_map: vec![PidMapping {
            from: PidRef::Codec(Codec::Eac3),
            to: 0x300,
        }],
        ..ProcessingSpec::default()
    };
    assert_eq!(out_pids(prefer), vec![0xFB0, 0xFB1, 0x300]);
    // German first, then English: the order of the audio streams follows the preference.
    let order = ProcessingSpec {
        languages: Languages {
            audio: vec![*b"deu", *b"eng"],
            subtitle: Vec::new(),
        },
        ..ProcessingSpec::default()
    };
    assert_eq!(out_pids(order), vec![0xFB0, 0xFB2, 0xFB1]);
    // Only German: the AC-3 (English) goes.
    let only = ProcessingSpec {
        languages: Languages {
            audio: vec![*b"deu"],
            subtitle: Vec::new(),
        },
        ..ProcessingSpec::default()
    };
    assert_eq!(out_pids(only), vec![0xFB0, 0xFB2]);
}

// ---- Generated EIT (task 4.2) ----

use gammity_core::stream::stages::{EitFeed, LiveEit, SiPart, SiTable};

/// A feed with a present/following table whose present event is called `title`, and with
/// `schedule` a schedule table of two parts (ids are placeholders, as the generator makes
/// them).
fn feed(title: &str, schedule: bool) -> EitFeed {
    use gammity_ts::descriptor::{Language, ShortEventDescriptor};
    use gammity_ts::text::Charset;
    use gammity_ts::{EitEvent, EitService, KnownDescriptor};

    let ids = EitService {
        service_id: 0,
        transport_stream_id: 0,
        original_network_id: 0,
    };
    let event = |start: i64, name: &str| {
        EitEvent::new(
            start,
            1800,
            vec![
                KnownDescriptor::ShortEvent(ShortEventDescriptor::new(
                    Language(*b"nld"),
                    name,
                    "",
                    Charset::Utf8,
                ))
                .to_descriptor()
                .expect("descriptor"),
            ],
        )
    };
    let pf = Eit::present_following(
        ids,
        true,
        0,
        Some(event(1_764_288_000, title)),
        Some(event(1_764_289_800, "Next")),
    );
    let mut tables = vec![SiTable {
        table_id: 0x4E,
        parts: vec![SiPart {
            interval: Duration::from_secs(2),
            sections: pf.iter().map(|e| e.to_section().expect("pf")).collect(),
        }],
    }];
    if schedule {
        let sections = Eit::schedule(
            ids,
            true,
            0,
            1_764_288_000,
            &[
                event(1_764_288_000, title),
                event(1_764_288_000 + 4 * 3600, "Later"),
            ],
        )
        .expect("schedule");
        let bytes: Vec<Vec<u8>> = sections
            .iter()
            .map(|e| e.to_section().expect("s"))
            .collect();
        let (first, rest) = bytes.split_at(1);
        tables.push(SiTable {
            table_id: 0x50,
            parts: vec![
                SiPart {
                    interval: Duration::from_millis(500),
                    sections: first.to_vec(),
                },
                SiPart {
                    interval: Duration::from_secs(1),
                    sections: rest.to_vec(),
                },
            ],
        });
    }
    EitFeed {
        present_following: true,
        schedule,
        tables,
    }
}

fn eits(run: &Run) -> Vec<(Duration, Eit)> {
    sections(run, 0x12)
        .into_iter()
        .map(|(t, s)| (t, Eit::parse(&s).expect("EIT CRC")))
        .collect()
}

fn present_title(e: &Eit) -> Option<String> {
    e.events
        .first()
        .and_then(|ev| ev.short_event())
        .map(|s| s.event_name.decode())
}

/// The generated EIT replaces the input's, carries the outgoing ids and its own versions,
/// shares PID 0x12 without CC errors, and a new feed (new EPG data) reaches the running
/// pipeline: only the changed table moves its version, the SDT flags follow.
#[test]
fn generated_eit_replaces_the_input_eit_and_follows_the_feed() {
    let (data, times) = si_stream();
    let live = LiveEit::new();
    live.set(feed("Één", false));
    let spec = ProcessingSpec {
        set_pnr: Some(9),
        set_tsid: Some(77),
        set_onid: Some(5),
        tables: SiTables {
            eit: EitPolicy::Generate,
            ..SiTables::default()
        },
        ..ProcessingSpec::default()
    };
    let factory = ProcessorFactory::new(spec)
        .with_eit(live.clone())
        .with_version_store(PsiVersionStore::new(), StreamId::new("s"));
    let mut run = empty_run();
    let mut d = Driver::with_factory(&factory);
    d.feed(&data, &times, 7, &mut run);

    let first = eits(&run);
    assert!(first.len() >= 2, "p/f sent: {}", first.len());
    for (_, e) in &first {
        assert_eq!(e.table_id, 0x4E);
        assert_eq!(
            (e.service_id, e.transport_stream_id, e.original_network_id),
            (9, 77, 5)
        );
        assert_eq!(e.version, 0);
        // The input's event (start 1_800_000_000) never passes.
        assert!(
            e.events
                .iter()
                .all(|ev| ev.start_unix() != Some(1_800_000_000))
        );
    }
    let pf_times: Vec<(Duration, &Eit)> = first
        .iter()
        .filter(|(_, e)| e.section_number == 0)
        .map(|(t, e)| (*t, e))
        .collect();
    assert_eq!(present_title(pf_times[0].1).as_deref(), Some("Één"));
    // Present/following every 2 s.
    for w in pf_times.windows(2) {
        let gap = w[1].0 - w[0].0;
        assert!(
            (Duration::from_millis(1950)..=Duration::from_millis(2050)).contains(&gap),
            "p/f interval {gap:?}"
        );
    }
    let sdt = sdts(&run).pop().expect("SDT").1;
    assert!(sdt.services[0].eit_present_following);
    assert!(!sdt.services[0].eit_schedule);
    let sdt_version = sdt.version;

    // New EPG data: another present event and a schedule.
    live.set(feed("Twee", true));
    let later: Vec<Duration> = times.iter().map(|t| *t + Duration::from_secs(3)).collect();
    d.pipeline.input_switch(&mut d.ctx);
    let mut second = empty_run();
    d.feed(&data, &later, 7, &mut second);
    let after = eits(&second);
    let pf: Vec<&Eit> = after
        .iter()
        .map(|(_, e)| e)
        .filter(|e| e.table_id == 0x4E && e.section_number == 0)
        .collect();
    assert!(!pf.is_empty());
    assert!(pf.iter().all(|e| e.version == 1));
    assert_eq!(present_title(pf[0]).as_deref(), Some("Twee"));
    let schedule: Vec<&Eit> = after
        .iter()
        .map(|(_, e)| e)
        .filter(|e| e.table_id == 0x50)
        .collect();
    assert!(schedule.len() >= 4, "schedule sent: {}", schedule.len());
    assert!(schedule.iter().all(|e| e.version == 0 && e.service_id == 9));
    let sdt = sdts(&second).pop().expect("SDT").1;
    assert!(sdt.services[0].eit_schedule);
    assert_eq!(sdt.version, (sdt_version + 1) & 0x1F);

    let mut all = run;
    all.out.extend(second.out);
    all.times.extend(second.times);
    check_clean(&all);

    // Schedule gone from the feed: its table stops.
    live.set(feed("Twee", false));
    let latest: Vec<Duration> = times.iter().map(|t| *t + Duration::from_secs(6)).collect();
    d.pipeline.input_switch(&mut d.ctx);
    let mut third = empty_run();
    d.feed(&data, &latest, 7, &mut third);
    assert!(eits(&third).iter().all(|(_, e)| e.table_id == 0x4E));
}

/// With EIT generation and an empty feed (no generator yet), nothing is sent on 0x12 and the
/// SDT does not announce EIT.
#[test]
fn generate_without_feed_sends_no_eit() {
    let (data, times) = si_stream();
    let spec = ProcessingSpec {
        tables: SiTables {
            eit: EitPolicy::Generate,
            ..SiTables::default()
        },
        ..ProcessingSpec::default()
    };
    let factory = ProcessorFactory::new(spec).with_eit(LiveEit::new());
    let mut run = empty_run();
    Driver::with_factory(&factory).feed(&data, &times, 7, &mut run);
    assert_eq!(run.count(0x12), 0);
    let s = &sdts(&run)[0].1.services[0];
    assert!(!s.eit_present_following && !s.eit_schedule);
}

// ---------------------------------------------------------------------------------------------
// CA hooks (task 8.3): stage slot, CaPlan, processing.ca.

use gammity_core::stream::stages::{CaMode, CaPlan, CaSelect, StageFactory, StageSlot};
use gammity_core::{PacketStage, ProgramPlan};
use gammity_ts::descriptor::CaDescriptor;
use gammity_ts::{Cat, Descriptor, KnownDescriptor};
use std::sync::{Arc, Mutex};

fn ca_desc(caid: u16, pid: u16) -> Descriptor {
    KnownDescriptor::Ca(CaDescriptor {
        ca_system_id: caid,
        ca_pid: pid,
        private_data: Vec::new(),
    })
    .to_descriptor()
    .expect("ca descriptor")
}

/// PMT of a scrambled program: program-level CA descriptor 0x0B00 -> ECM `ecm`, and the audio
/// with its own 0x0D00 -> ECM 0x510.
fn scrambled_pmt(version: u8, ecm: u16) -> Vec<u8> {
    Pmt {
        program_number: 1,
        version,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: 0x100,
        program_descriptors: vec![ca_desc(0x0B00, ecm)],
        streams: vec![
            PmtStream {
                stream_type: 0x1B,
                pid: 0x100,
                descriptors: Vec::new(),
            },
            PmtStream {
                stream_type: 0x0F,
                pid: 0x101,
                descriptors: vec![ca_desc(0x0D00, 0x510)],
            },
        ],
    }
    .to_section()
    .expect("pmt")
}

/// A scrambled SPTS with ECMs on `ecm` and 0x510, a CAT naming EMM PID 0x700 and EMMs on it.
fn scrambled_stream(phases: &[(u8, u16)]) -> (Vec<u8>, Vec<Duration>) {
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 1,
            pid: 0x1000,
        }],
    )
    .to_section()
    .expect("pat");
    let cat = Cat::new(0, vec![ca_desc(0x0B00, 0x700)])
        .to_section()
        .expect("cat");
    let mut s = Synth {
        out: Vec::new(),
        cc: Default::default(),
    };
    for &(version, ecm) in phases {
        let pmt = scrambled_pmt(version, ecm);
        for _ in 0..20 {
            s.section(0, &pat);
            s.section(1, &cat);
            s.section(0x1000, &pmt);
            for pid in [ecm, 0x510, 0x700] {
                s.es(pid);
            }
            for _ in 0..10 {
                s.es(0x100);
                s.es(0x101);
            }
        }
    }
    let n = s.out.len() / TS_PACKET_SIZE;
    (s.out, (0..n as u64).map(Duration::from_millis).collect())
}

/// What a test stage in a slot saw.
#[derive(Debug, Default)]
struct Seen {
    pids: std::collections::BTreeSet<u16>,
    plans: Vec<Option<CaPlan>>,
    modes: Vec<CaMode>,
}

#[derive(Debug, Clone, Default)]
struct Spy(Arc<Mutex<Seen>>);

struct SpyStage(Spy, Option<u64>);

impl PacketStage for SpyStage {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        let mut seen = self.0.0.lock().expect("spy");
        for p in batch.iter() {
            seen.pids.insert(TsPacket::new(p).pid());
        }
        if let Some(plan) = ctx.program.as_deref()
            && self.1 != Some(plan.generation)
        {
            self.1 = Some(plan.generation);
            let plan: &ProgramPlan = plan;
            seen.plans.push(plan.ca.clone());
            seen.modes.push(plan.ca_mode);
        }
    }
}

impl StageFactory for Spy {
    fn build(&self) -> Box<dyn PacketStage> {
        Box::new(SpyStage(self.clone(), None))
    }
}

fn run_ca(spec: ProcessingSpec, data: &[u8], times: &[Duration]) -> (Run, Spy) {
    let spy = Spy::default();
    let factory =
        ProcessorFactory::new(spec).with_stage(StageSlot::AfterSelect, Arc::new(spy.clone()));
    let mut run = Run {
        out: Vec::new(),
        times: Vec::new(),
    };
    Driver::with_factory(&factory).feed(data, times, 1, &mut run);
    (run, spy)
}

fn last_pmt(run: &Run) -> Pmt {
    let s = sections(run, 0x1000);
    Pmt::parse(&s.last().expect("an output PMT").1).expect("CRC")
}

fn ca_pids_in(pmt: &Pmt) -> Vec<u16> {
    let all = pmt
        .program_descriptors
        .iter()
        .chain(pmt.streams.iter().flat_map(|s| s.descriptors.iter()));
    all.filter_map(|d| match d.known() {
        Ok(Some(KnownDescriptor::Ca(ca))) => Some(ca.ca_pid),
        _ => None,
    })
    .collect()
}

#[test]
fn descrambling_input_gets_a_ca_plan_and_strip_removes_ca_data() {
    let (data, times) = scrambled_stream(&[(0, 0x500)]);
    let spec = ProcessingSpec {
        ca_select: vec![Some(CaSelect {
            emm: true,
            ..CaSelect::default()
        })],
        ..ProcessingSpec::default()
    };
    let (run, spy) = run_ca(spec, &data, &times);
    let seen = spy.0.lock().expect("spy");
    // The stage after select sees the ECM and EMM PIDs and the CAT.
    for pid in [0x500, 0x510, 0x700, 0x001] {
        assert!(seen.pids.contains(&pid), "stage sees {pid:#x}");
    }
    let plan = seen.plans.last().cloned().flatten().expect("a CA plan");
    let ecm: Vec<(u16, u16, Vec<u16>)> = plan
        .ecm
        .iter()
        .map(|e| (e.pid, e.caid, e.es_pids.clone()))
        .collect();
    assert_eq!(
        ecm,
        vec![(0x500, 0x0B00, vec![0x100]), (0x510, 0x0D00, vec![0x101])],
        "program level covers the video, the audio's own descriptor wins"
    );
    assert_eq!(
        plan.emm.iter().map(|e| e.pid).collect::<Vec<_>>(),
        vec![0x700]
    );
    assert_eq!(
        seen.modes.last(),
        Some(&CaMode::Strip),
        "auto strips while descrambling"
    );
    // Nothing of it reaches the output, and the PMT has no CA descriptor.
    for pid in [0x500, 0x510, 0x700, 0x001] {
        assert_eq!(run.count(pid), 0, "{pid:#x} stripped");
    }
    assert!(ca_pids_in(&last_pmt(&run)).is_empty());
    assert!(run.count(0x100) > 0 && run.count(0x101) > 0);
}

#[test]
fn caid_filter_keeps_only_the_wanted_ecm() {
    let (data, times) = scrambled_stream(&[(0, 0x500)]);
    let spec = ProcessingSpec {
        ca_select: vec![Some(CaSelect {
            caids: vec![0x0D00],
            ..CaSelect::default()
        })],
        ..ProcessingSpec::default()
    };
    let (_, spy) = run_ca(spec, &data, &times);
    let seen = spy.0.lock().expect("spy");
    let plan = seen.plans.last().cloned().flatten().expect("a CA plan");
    assert_eq!(plan.ecm.len(), 1);
    assert_eq!(plan.ecm[0].pid, 0x510);
    assert!(plan.emm.is_empty(), "EMM not asked for");
    assert!(
        !seen.pids.contains(&0x700),
        "EMM PID not copied without emm"
    );
}

#[test]
fn pass_forwards_ecm_cat_and_emm_with_consistent_remap() {
    let (data, times) = scrambled_stream(&[(0, 0x500)]);
    // The video is remapped onto the ECM PID: the ECM moves and its descriptor follows.
    let spec = ProcessingSpec {
        pid_map: vec![map(0x100, 0x500)],
        ..ProcessingSpec::default()
    };
    let (run, spy) = run_ca(spec, &data, &times);
    assert_eq!(spy.0.lock().expect("spy").modes.last(), Some(&CaMode::Pass));
    assert!(spy.0.lock().expect("spy").plans.iter().all(Option::is_none));
    let pmt = last_pmt(&run);
    assert_eq!(ca_pids_in(&pmt), vec![0x1F00, 0x510]);
    assert!(run.count(0x1F00) > 0, "moved ECM passes");
    assert!(run.count(0x510) > 0, "ECM passes");
    assert!(run.count(0x001) > 0, "CAT passes");
    assert!(run.count(0x700) > 0, "EMM passes");
    // Explicit strip on an input that does not descramble.
    let spec = ProcessingSpec {
        ca: CaMode::Strip,
        ..ProcessingSpec::default()
    };
    let (run, _) = run_ca(spec, &data, &times);
    for pid in [0x500, 0x510, 0x700, 0x001] {
        assert_eq!(run.count(pid), 0);
    }
    assert!(ca_pids_in(&last_pmt(&run)).is_empty());
}

#[test]
fn a_new_pmt_version_with_another_ecm_pid_replaces_the_plan() {
    let (data, times) = scrambled_stream(&[(0, 0x500), (1, 0x520)]);
    let spec = ProcessingSpec {
        ca_select: vec![Some(CaSelect {
            caids: vec![0x0B00],
            ..CaSelect::default()
        })],
        ..ProcessingSpec::default()
    };
    let (_, spy) = run_ca(spec, &data, &times);
    let seen = spy.0.lock().expect("spy");
    let ecm_pids: Vec<Vec<u16>> = seen
        .plans
        .iter()
        .flatten()
        .map(|p| p.ecm.iter().map(|e| e.pid).collect())
        .collect();
    assert_eq!(ecm_pids.first(), Some(&vec![0x500]));
    assert_eq!(ecm_pids.last(), Some(&vec![0x520]));
    assert!(seen.pids.contains(&0x520));
}

#[test]
fn an_inert_stage_leaves_clear_streams_byte_identical() {
    let data = fixture("h264_aac_spts.ts");
    let times = packet_times(&data);
    let mut plain = Run {
        out: Vec::new(),
        times: Vec::new(),
    };
    Driver::new(ProcessingSpec::default()).feed(&data, &times, 1, &mut plain);
    let (with_stage, _) = run_ca(ProcessingSpec::default(), &data, &times);
    assert_eq!(plain.bytes(), with_stage.bytes());
}

// ---------------------------------------------------------------------------------------
// Custom tables

use gammity_core::stream::stages::CustomTableSpec;
use gammity_ts::section::LongSection;

fn long_section(table_id: u8, extension: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    LongSection {
        table_id,
        private_indicator: true,
        table_id_extension: extension,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        body,
    }
    .write(4093, &mut out)
    .expect("section");
    out
}

fn custom(label: &str, pid: u16, ms: u64, replace: bool, section: Vec<u8>) -> CustomTableSpec {
    CustomTableSpec {
        label: label.to_owned(),
        pid,
        interval: Duration::from_millis(ms),
        replace,
        table_id: section[0],
        extension: u16::from_be_bytes([section[3], section[4]]),
        sections: vec![section],
        live_time: false,
    }
}

/// Emission times of the sections on `pid` with `table_id`.
fn times_of(run: &Run, pid: u16, table_id: u8) -> Vec<(Duration, Vec<u8>)> {
    sections(run, pid)
        .into_iter()
        .filter(|(_, s)| s[0] == table_id)
        .collect()
}

fn assert_interval(list: &[(Duration, Vec<u8>)], interval: Duration, what: &str) {
    assert!(list.len() >= 4, "{what}: only {} sections", list.len());
    for w in list.windows(2).skip(1) {
        let d = w[1].0 - w[0].0;
        let (lo, hi) = (
            interval - Duration::from_millis(20),
            interval + Duration::from_millis(20),
        );
        assert!(
            lo <= d && d <= hi,
            "{what}: interval {d:?} outside {lo:?}..{hi:?}"
        );
    }
}

#[test]
fn custom_tables_go_out_at_their_interval_and_replace_the_generated_sdt() {
    // A BAT next to the SDT on PID 0x11, an AIT-like private table on its own PID, an SDT
    // actual that replaces the generated one, and a table on a PID that is an elementary
    // stream of the program (held back).
    let bat = long_section(0x4A, 5, &[0xF0, 0x00, 0xF0, 0x00]);
    let ait = long_section(0x74, 0x0010, &[0xF0, 0x00, 0xF0, 0x00]);
    let sdt = Sdt {
        actual: true,
        transport_stream_id: 1,
        original_network_id: 2,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        services: vec![gammity_ts::SdtService {
            service_id: 1,
            eit_schedule: false,
            eit_present_following: false,
            running_status: 4,
            free_ca_mode: false,
            descriptors: KnownDescriptor::Service(gammity_ts::descriptor::ServiceDescriptor::new(
                1,
                "Op",
                "Custom",
                gammity_ts::Charset::Iso6937,
            ))
            .to_descriptor()
            .into_iter()
            .collect(),
        }],
    }
    .to_section()
    .expect("sdt");
    let held = long_section(0x80, 1, &[1, 2, 3]);
    let spec = ProcessingSpec {
        custom_tables: vec![
            custom("bat", 0x11, 200, false, bat),
            custom("ait", 0x1F00, 500, false, ait),
            custom("sdt", 0x11, 300, true, sdt),
            custom("on an ES PID", 0x100, 100, false, held),
        ],
        ..ProcessingSpec::default()
    };
    let run = run_with(spec, named("Generated"));
    check_clean(&run);

    let bats = times_of(&run, 0x11, 0x4A);
    assert_interval(&bats, Duration::from_millis(200), "BAT");
    let aits = times_of(&run, 0x1F00, 0x74);
    assert_interval(&aits, Duration::from_millis(500), "AIT");
    for (_, s) in bats.iter().chain(&aits) {
        let end = s.len() - 4;
        assert_eq!(
            gammity_ts::crc32_mpeg2(&s[..end]).to_be_bytes(),
            s[end..],
            "CRC"
        );
    }
    let sdts = times_of(&run, 0x11, 0x42);
    assert_interval(&sdts, Duration::from_millis(300), "custom SDT");
    for (_, s) in &sdts {
        let parsed = Sdt::parse(s).expect("SDT");
        assert_eq!(
            parsed.services[0].name().as_deref(),
            Some("Custom"),
            "the generated SDT is replaced"
        );
    }
    assert!(
        sections(&run, 0x100).iter().all(|(_, s)| s[0] != 0x80),
        "a table on an elementary stream PID is held back"
    );
}

/// What `processing.psi.mode: auto` resolves to for a whole-transponder `dvb` input: the PSI is
/// passed through, so every program of the multi-program stream reaches the output, where the
/// default rebuilt tables carry the first one only.
#[test]
fn passthrough_carries_every_program_of_an_mpts_and_regenerate_only_the_first() {
    let data = fixture("mpts_3programs.ts");
    let input_pids: std::collections::BTreeSet<u16> = packets(&data)
        .iter()
        .map(|p| TsPacket::new(p).pid())
        .filter(|&pid| pid != 0x1FFF)
        .collect();
    let passed = process(
        ProcessingSpec {
            psi_mode: PsiMode::Passthrough,
            ..ProcessingSpec::default()
        },
        &data,
        7,
    );
    assert!(passed.pids().is_superset(&input_pids));
    let rebuilt = process(ProcessingSpec::default(), &data, 7);
    assert!(rebuilt.pids().len() < input_pids.len());
}
