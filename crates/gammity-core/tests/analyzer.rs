//! The full analyzer against the fixtures in `tests/fixtures`, clean and with deliberate errors
//! (a dropped packet, shifted PCRs, scrambling bits, a corrupted PES header).
//!
//! Packets are fed in chunks of 7 (one UDP datagram) with arrival times interpolated from the
//! PCR, like a steady network would deliver them.

use std::path::Path;
use std::time::{Duration, Instant as StdInstant};

use gammity_core::analyzer::{Analyzer, AnalyzerHandle, AnalyzerSnapshot, PidSnapshot};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Pcr, TsPacket};
use tokio::time::Instant;

type Packet = [u8; TS_PACKET_SIZE];

fn fixture(name: &str) -> Vec<Packet> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    data.as_chunks::<TS_PACKET_SIZE>().0.to_vec()
}

/// Arrival time of every packet, interpolated between the PCRs of the first PCR PID.
fn packet_times(pkts: &[Packet]) -> Vec<Duration> {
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
    let t0 = points[0].1;
    (0..pkts.len())
        .map(|i| {
            let seg = points
                .windows(2)
                .find(|w| i <= w[1].0)
                .unwrap_or(&points[points.len() - 2..]);
            let ((ia, ta), (ib, tb)) = (seg[0], seg[1]);
            let rate = (tb - ta) as f64 / (ib - ia) as f64;
            let ticks = ta as f64 + rate * (i as f64 - ia as f64) - t0 as f64;
            Duration::from_nanos((ticks.max(0.0) * 1000.0 / 27.0) as u64)
        })
        .collect()
}

/// Runs `pkts` through a fresh analyzer (arrival times from `times`) and closes the window.
fn analyze(pkts: &[Packet], times: &[Duration]) -> AnalyzerSnapshot {
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    let base = Instant::now();
    let mut last = Duration::ZERO;
    for (i, chunk) in pkts.chunks(7).enumerate() {
        let at = times.get(i * 7).copied().unwrap_or(last);
        last = at;
        a.feed_packets(chunk.iter(), base + at);
    }
    // Close the window that holds the end of the file, so the per-PID table is complete.
    a.tick(base + last + Duration::from_secs(5));
    h.snapshot()
}

fn pid(s: &AnalyzerSnapshot, pid: u16) -> PidSnapshot {
    *s.pids
        .iter()
        .find(|p| p.pid == pid)
        .unwrap_or_else(|| panic!("PID {pid:#x} not in the table"))
}

/// Error counters of a snapshot, for one-line comparisons.
#[derive(Debug, PartialEq, Eq)]
struct Errors {
    cc: u64,
    pes_start: u64,
    pes_length: u64,
    pcr_disc: u64,
    sync: u64,
    tei: u64,
}

fn errors(s: &AnalyzerSnapshot) -> Errors {
    Errors {
        cc: s.cc_errors,
        pes_start: s.pes_start_errors,
        pes_length: s.pes_length_errors,
        pcr_disc: s.pcr_discontinuities,
        sync: s.sync_errors,
        tei: s.tei_errors,
    }
}

const CLEAN: Errors = Errors {
    cc: 0,
    pes_start: 0,
    pes_length: 0,
    pcr_disc: 0,
    sync: 0,
    tei: 0,
};

/// Indices of the packets on `pid` (optionally only those with/without PUSI or PCR).
fn on_pid(pkts: &[Packet], pid: u16, f: impl Fn(&TsPacket<'_>) -> bool) -> Vec<usize> {
    pkts.iter()
        .enumerate()
        .filter(|(_, raw)| {
            let p = TsPacket::new(raw);
            p.pid() == pid && f(&p)
        })
        .map(|(i, _)| i)
        .collect()
}

/// Offset of the payload in a packet.
fn payload_offset(raw: &Packet) -> usize {
    let p = TsPacket::new(raw);
    TS_PACKET_SIZE - p.payload().map_or(0, <[u8]>::len)
}

/// Writes `pcr` into the PCR field of a packet that has one.
fn set_pcr(raw: &mut Packet, pcr: Pcr) {
    raw[6..12].copy_from_slice(&pcr.to_bytes());
}

const VIDEO: u16 = 0x100;
const AUDIO: u16 = 0x101;

#[test]
fn clean_fixture_has_no_errors_and_pcr_numbers() {
    let pkts = fixture("h264_aac_spts.ts");
    let times = packet_times(&pkts);
    let s = analyze(&pkts, &times);
    assert_eq!(errors(&s), CLEAN);
    let v = pid(&s, VIDEO);
    let pcr = v.pcr.expect("PCR on the video PID");
    assert!(pcr.pcrs > 10, "{pcr:?}");
    assert!(
        pcr.interval_max_ns > 0 && pcr.interval_max_ns <= 100_000_000,
        "{pcr:?}"
    );
    assert!(pid(&s, AUDIO).pcr.is_none());
    assert_eq!(s.pcr_repetition_errors, pcr.repetition_errors);
}

#[test]
fn a_dropped_packet_is_one_cc_error_and_nothing_else() {
    // MP2 audio on 0x211: bounded PES over two packets each.
    let pkts = fixture("mpeg2_mp2_spts.ts");
    let times = packet_times(&pkts);
    let drop = |pid_: u16, idx: usize| {
        let mut broken = pkts.clone();
        broken.remove(idx);
        let mut t = times.clone();
        t.remove(idx);
        let s = analyze(&broken, &t);
        assert_eq!(
            errors(&s),
            Errors { cc: 1, ..CLEAN },
            "PID {pid_:#x}, packet {idx}"
        );
        assert_eq!(pid(&s, pid_).cc_errors, 1);
        s
    };
    assert_eq!(analyzer_errors(&pkts, &times), CLEAN);
    // The second packet of a bounded audio PES: the PES is abandoned, not a length error.
    let s = drop(0x211, on_pid(&pkts, 0x211, |p| !p.pusi())[3]);
    assert_eq!(pid(&s, 0x210).cc_errors, 0);
    // The first packet of an audio PES: the rest of it is not followed.
    drop(0x211, on_pid(&pkts, 0x211, |p| p.pusi())[5]);
    // A video packet in the middle of a PES, and one that starts a PES.
    drop(0x210, on_pid(&pkts, 0x210, |p| !p.pusi())[20]);
    drop(0x210, on_pid(&pkts, 0x210, |p| p.pusi())[3]);
}

fn analyzer_errors(pkts: &[Packet], times: &[Duration]) -> Errors {
    errors(&analyze(pkts, times))
}

#[test]
fn shifted_pcrs_are_discontinuities() {
    let pkts = fixture("h264_aac_spts.ts");
    let times = packet_times(&pkts);
    let with_pcr = on_pid(&pkts, VIDEO, |p| p.pcr().is_some());
    assert!(with_pcr.len() > 10);
    let shift = |raw: &mut Packet, ms: u64| {
        let pcr = TsPacket::new(raw).pcr().expect("pcr");
        set_pcr(raw, Pcr::from_27mhz(pcr.to_27mhz() + ms * 27_000));
    };

    // From the fifth PCR on, every PCR is 500 ms later: one jump.
    let mut broken = pkts.clone();
    for &i in &with_pcr[4..] {
        shift(&mut broken[i], 500);
    }
    let s = analyze(&broken, &times);
    assert_eq!(
        errors(&s),
        Errors {
            pcr_disc: 1,
            ..CLEAN
        }
    );
    assert_eq!(pid(&s, VIDEO).pcr.expect("pcr").discontinuities, 1);

    // One PCR 300 ms off: a jump there and one back.
    let mut broken = pkts.clone();
    shift(&mut broken[with_pcr[6]], 300);
    assert_eq!(
        analyzer_errors(&broken, &times),
        Errors {
            pcr_disc: 2,
            ..CLEAN
        }
    );

    // The same jump announced with discontinuity_indicator is legal.
    let mut flagged = pkts;
    for (n, &i) in with_pcr[4..].iter().enumerate() {
        shift(&mut flagged[i], 500);
        if n == 0 {
            flagged[i][5] |= 0x80;
        }
    }
    assert_eq!(analyzer_errors(&flagged, &times), CLEAN);
}

#[test]
fn scrambling_bits_mark_the_pid_scrambled_without_other_errors() {
    let pkts = fixture("h264_aac_spts.ts");
    let times = packet_times(&pkts);
    let mut broken = pkts.clone();
    let audio = on_pid(&pkts, AUDIO, |_| true);
    let last = *audio.last().expect("audio");
    // Scramble the last few audio packets ("odd key"): they land in the final window.
    let scrambled: Vec<usize> = audio.iter().rev().take(5).copied().collect();
    for &i in &scrambled {
        broken[i][3] |= 0xC0;
    }
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    let base = Instant::now();
    for (i, chunk) in broken.chunks(7).enumerate() {
        a.feed_packets(chunk.iter(), base + times[i * 7]);
    }
    // Close the window holding the last packets without starting an empty one.
    a.tick(base + times[last] + Duration::from_secs(1));
    let s = h.snapshot();
    assert_eq!(errors(&s), CLEAN);
    assert!(s.scrambled);
    assert!(pid(&s, AUDIO).scrambled);
    assert!(!pid(&s, VIDEO).scrambled);
}

#[test]
fn a_corrupted_pes_header_is_one_start_error() {
    let pkts = fixture("h264_aac_spts.ts");
    let times = packet_times(&pkts);
    for target in [AUDIO, VIDEO] {
        let idx = on_pid(&pkts, target, |p| p.pusi())[4];
        let mut broken = pkts.clone();
        let at = payload_offset(&broken[idx]);
        // 00 00 01 -> 00 00 02
        broken[idx][at + 2] = 0x02;
        let s = analyze(&broken, &times);
        assert_eq!(
            errors(&s),
            Errors {
                pes_start: 1,
                ..CLEAN
            },
            "PID {target:#x}"
        );
        assert_eq!(pid(&s, target).pes_start_errors, 1);
    }

    // A wrong PES_packet_length on a bounded (audio) PES is a length error.
    let idx = on_pid(&pkts, AUDIO, |p| p.pusi())[4];
    let mut broken = pkts;
    let at = payload_offset(&broken[idx]);
    let len = u16::from_be_bytes([broken[idx][at + 4], broken[idx][at + 5]]);
    assert!(len > 0, "audio PES are bounded");
    broken[idx][at + 4..at + 6].copy_from_slice(&(len + 10).to_be_bytes());
    assert_eq!(
        analyzer_errors(&broken, &times),
        Errors {
            pes_length: 1,
            ..CLEAN
        }
    );
}

#[test]
fn sync_and_tei_errors_are_counted_and_skipped() {
    let pkts = fixture("h264_aac_spts.ts");
    let times = packet_times(&pkts);
    let mut broken = pkts.clone();
    // One bad sync byte and one transport error indicator on video packets.
    let video = on_pid(&pkts, VIDEO, |p| !p.pusi());
    broken[video[2]][0] = 0x00;
    broken[video[30]][1] |= 0x80;
    let e = analyzer_errors(&broken, &times);
    // Both packets are skipped, which breaks the video continuity twice.
    assert_eq!(
        e,
        Errors {
            sync: 1,
            tei: 1,
            cc: 2,
            ..CLEAN
        }
    );
}

/// Program number, PCR PID and `(PID, stream_type)` of the streams.
type Expected = (u16, u16, &'static [(u16, u8)]);

/// The PSI tree of the MPTS fixture against `ffprobe -show_programs` (ffmpeg 9.0.1):
///
/// ```text
/// program 101 pmt 0x300 pcr 0x400: 0x400 h264 (0x1B), 0x401 aac (0x0F); service "Een"
/// program 102 pmt 0x301 pcr 0x402: 0x402 mpeg2video (0x02), 0x403 mp2 (0x03); "Twee"
/// program 103 pmt 0x302 pcr 0x404: 0x404 aac (0x0F); "Drie"
/// service_provider "FFmpeg" for all three
/// ```
#[test]
fn mpts_tree_matches_ffprobe() {
    let pkts = fixture("mpts_3programs.ts");
    let times = packet_times(&pkts);
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    let base = Instant::now();
    for (i, chunk) in pkts.chunks(7).enumerate() {
        a.feed_packets(chunk.iter(), base + times[i * 7]);
    }
    a.tick(base + Duration::from_secs(10));
    let tree = h.psi_tree().expect("tree");
    let pat = tree.psi.pat.as_ref().expect("pat");
    let programs: Vec<(u16, u16)> = pat.programs().map(|e| (e.program_number, e.pid)).collect();
    assert_eq!(programs, vec![(101, 0x300), (102, 0x301), (103, 0x302)]);
    let expect: [Expected; 3] = [
        (101, 0x400, &[(0x400, 0x1B), (0x401, 0x0F)]),
        (102, 0x402, &[(0x402, 0x02), (0x403, 0x03)]),
        (103, 0x404, &[(0x404, 0x0F)]),
    ];
    for (number, pcr_pid, streams) in expect {
        let pmt = &tree.psi.pmt(number).expect("pmt").pmt;
        assert_eq!(pmt.pcr_pid, pcr_pid, "program {number}");
        let got: Vec<(u16, u8)> = pmt.streams.iter().map(|s| (s.pid, s.stream_type)).collect();
        assert_eq!(got, streams, "program {number}");
    }
    let sdt = tree.si.sdt_actual.as_ref().expect("sdt");
    let services: Vec<(u16, Option<String>, Option<String>)> = sdt
        .services
        .iter()
        .map(|s| (s.service_id, s.name(), s.provider()))
        .collect();
    let ff = Some("FFmpeg".to_owned());
    assert_eq!(
        services,
        vec![
            (101, Some("Een".to_owned()), ff.clone()),
            (102, Some("Twee".to_owned()), ff.clone()),
            (103, Some("Drie".to_owned()), ff),
        ]
    );
    // Every program's PCR PID has PCR statistics and the stream is clean.
    let s = h.snapshot();
    assert_eq!(errors(&s), CLEAN);
    for pcr_pid in [0x400, 0x402, 0x404] {
        assert!(pid(&s, pcr_pid).pcr.is_some(), "PCR on {pcr_pid:#x}");
    }
}

#[test]
fn si_fixture_fills_the_whole_tree_and_republishes_only_on_change() {
    let pkts = fixture("si_tables.ts");
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    let base = Instant::now();
    a.feed_packets(pkts.iter(), base);
    a.tick(base + Duration::from_secs(1));
    let tree = h.psi_tree().expect("tree");
    let si = &tree.si;
    assert!(si.cat.is_some(), "CAT");
    let nit = si.nit_actual.as_ref().expect("NIT actual");
    assert!(nit.network_name().is_some());
    assert!(!si.nit_other.is_empty(), "NIT other");
    assert!(si.sdt_actual.is_some(), "SDT actual");
    assert!(!si.sdt_other.is_empty(), "SDT other");
    assert!(
        si.eit_pf.iter().any(|e| e.actual && e.present.is_some()),
        "EIT p/f actual"
    );
    assert!(si.eit_pf.iter().any(|e| !e.actual), "EIT p/f other");
    assert!(si.tot.is_some(), "TOT");
    assert!(h.snapshot().stream_time_unix.is_some(), "TDT time");

    // The same tables again: no new revision.
    let rev = tree.revision;
    let mut rx = h.subscribe_psi_tree();
    rx.mark_unchanged();
    a.feed_packets(pkts.iter(), base + Duration::from_secs(2));
    a.tick(base + Duration::from_secs(3));
    assert!(!rx.has_changed().expect("open"));
    assert_eq!(h.psi_tree_revision(), rev);
}

#[test]
fn state_stays_within_40_kib_with_200_pids() {
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h);
    let mut data = Vec::new();
    for i in 0..200u16 {
        let mut p = [0xFFu8; TS_PACKET_SIZE];
        let pid = 0x100 + i;
        p[0] = 0x47;
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        // Adaptation field with a PCR on every PID: the PCR trackers are capped too.
        p[3] = 0x30;
        p[4] = 7;
        p[5] = 0x10;
        data.extend_from_slice(&p);
    }
    a.feed(&data, Instant::now());
    let bytes = a.state_bytes();
    assert!(bytes <= 40 * 1024, "{bytes} bytes");
}

/// Timed run, not a gate: `cargo test --release -p gammity-core --test analyzer -- --ignored
/// --nocapture bench`.
#[test]
#[ignore = "benchmark; run in release with --nocapture"]
fn bench_analyzer_ns_per_packet() {
    let pkts = fixture("mpts_3programs.ts");
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    let mut now = Instant::now();
    // Warm up (PSI, slots, PCR trackers).
    for chunk in pkts.chunks(7) {
        a.feed_packets(chunk.iter(), now);
    }
    let rounds = 2_000_000 / pkts.len() + 1;
    let total = rounds * pkts.len();
    let start = StdInstant::now();
    for _ in 0..rounds {
        for chunk in pkts.chunks(7) {
            now += Duration::from_micros(30);
            a.feed_packets(std::hint::black_box(chunk).iter(), now);
        }
    }
    let elapsed = start.elapsed();
    let ns = elapsed.as_nanos() as f64 / total as f64;
    println!("analyzer: {total} packets in {elapsed:?}: {ns:.1} ns/packet");
    assert!(h.snapshot().packets > 0);
}

#[test]
fn closed_captions_are_detected_on_the_video_pid() {
    let pkts = fixture("subtitles_spts.ts");
    let times = packet_times(&pkts);
    let s = analyze(&pkts, &times);
    assert_eq!(pid(&s, 0x100).captions, 0b0001, "CC1 on the video PID");
    assert_eq!(pid(&s, 0x101).captions, 0, "nothing on audio");
    let clean = analyze(
        &fixture("h264_aac_spts.ts"),
        &packet_times(&fixture("h264_aac_spts.ts")),
    );
    assert!(clean.pids.iter().all(|p| p.captions == 0));
}
