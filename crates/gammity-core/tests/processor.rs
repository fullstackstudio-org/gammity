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
use gammity_core::stream::stages::{PidMapping, ProcessingSpec, ProcessorFactory, PsiMode};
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
        let base = Instant::now();
        Self {
            pipeline: ProcessorFactory::new(spec).build(),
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
    PidMapping { from, to }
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
    assert_eq!(run.pids(), [0, 0x50, 0x101, 0x200].into());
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
        drop_pids: vec![0x211],
        ..ProcessingSpec::default()
    };
    // 7-packet chunks: the datagram size of a real UDP source. The interval check is not
    // meaningful at this bitrate with that granularity, so only content is checked here.
    let run7 = process(spec.clone(), &data, 7);
    assert_eq!(run7.pids(), [0, 0x200, 0x210].into());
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
        keep_pids: vec![0xFB0, 0xFB2],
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
        drop_pids: vec![0x100],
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
        drop_pids: vec![0x101],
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
    let mut d = Driver::new(ProcessingSpec::default());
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
        drop_pids: vec![0x103],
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
