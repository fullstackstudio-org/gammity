//! The checks every scenario runs on its capture, derived from the fixture and the
//! [`Transform`] the stream applied (nothing is hard-coded per fixture).

use std::collections::{BTreeSet, HashMap};

use crate::analyze::{Analysis, analyze, es_payloads, foreign_payloads};
use crate::capture::Capture;
use crate::config::Transform;
use crate::process::{fixture, fixture_path};
use crate::tools::{self, Probe};

/// Elementary stream PIDs of a fixture by kind (of one program, or of all programs).
pub fn pids_of(fixture_name: &str, pnr: Option<u16>, kind: gammity_ts::StreamKind) -> Vec<u16> {
    let src = analyze(&fixture(fixture_name));
    src.pmts
        .values()
        .filter(|p| pnr.is_none_or(|n| n == p.program_number))
        .flat_map(|p| p.streams.iter())
        .filter(|s| s.kind() == kind)
        .map(|s| s.pid)
        .collect()
}

/// PIDs a processor may legitimately pass besides PAT/PMT/ES (SDT/BAT).
const ALLOWED_SI: [u16; 1] = [0x0011];

/// Bytes of the elementary streams of one pass over the fixture that survive `transform`.
fn kept_bytes(fixture_name: &str, transform: &Transform) -> usize {
    let src = analyze(&fixture(fixture_name));
    let packets: usize = src
        .pmts
        .values()
        .filter(|p| {
            transform
                .expected_pnr()
                .is_none_or(|n| n == p.program_number)
        })
        .flat_map(|p| p.streams.iter().map(|s| s.pid))
        .filter(|pid| !transform.drop.contains(pid))
        .map(|pid| src.count(pid))
        .sum();
    packets * 188
}

/// How many bytes of output a scenario must capture: 1.5 passes of the elementary streams that
/// survive `transform`, at least 12 KB.
pub fn want_bytes(fixture_name: &str, transform: &Transform) -> usize {
    (kept_bytes(fixture_name, transform) * 3 / 2).max(12 * 1024)
}

/// Like [`want_bytes`] but less than one pass (80 %), for sources that restart at the end of
/// the file: a looping file source restarts every PID's continuity counter at the wrap and
/// only flags its pacing PCR, so such a scenario must not capture past the first wrap.
pub fn want_bytes_before_wrap(fixture_name: &str, transform: &Transform) -> usize {
    (kept_bytes(fixture_name, transform) * 4 / 5).max(4 * 1024)
}

/// The expected ffprobe view of the output: the source's, minus other programs and dropped
/// PIDs, with PIDs renumbered.
fn expected_probe(fixture_name: &str, transform: &Transform) -> Probe {
    let mut probe = tools::ffprobe(&fixture_path(fixture_name));
    probe.retain(|pnr, _| transform.expected_pnr().is_none_or(|n| n == *pnr));
    probe
        .into_iter()
        .map(|(pnr, streams)| {
            let streams = streams
                .into_iter()
                .filter(|(pid, _)| !transform.drop.contains(pid))
                .map(|(pid, v)| (transform.map_pid(pid), v))
                .collect();
            (pnr, streams)
        })
        .collect()
}

/// Checks a capture against everything that is known about the scenario. `what` names the
/// scenario in failure messages.
pub fn verify(capture: &Capture, fixture_name: &str, transform: &Transform, what: &str) {
    verify_with(capture, fixture_name, transform, what, true);
}

/// Like [`verify`]; `payloads` turns the byte-for-byte payload comparison on or off. It must
/// be off when an external tool (ffmpeg) re-muxed the stream before gammity saw it.
pub fn verify_with(
    capture: &Capture,
    fixture_name: &str,
    transform: &Transform,
    what: &str,
    payloads: bool,
) {
    let out = analyze(&capture.data);
    out.assert_clean(what);
    let src = analyze(&fixture(fixture_name));

    check_psi(&out, &src, transform, what);
    check_packets(&out, &src, capture, fixture_name, transform, what, payloads);

    if tools::have("ffprobe") {
        let got = tools::ffprobe(&capture.path());
        let want = expected_probe(fixture_name, transform);
        assert_eq!(
            got, want,
            "{what}: ffprobe disagrees with the expected programs/streams"
        );
    }
    if tools::have("tsp") {
        let problems = tools::tsp_continuity(&capture.path());
        assert!(
            problems.is_empty(),
            "{what}: TSDuck reports:\n{}",
            problems.join("\n")
        );
    }
}

/// PAT and PMT: the right programs, streams, stream types and PCR PID.
fn check_psi(out: &Analysis, src: &Analysis, t: &Transform, what: &str) {
    let want_programs: BTreeSet<u16> = src
        .program_numbers()
        .into_iter()
        .filter(|n| t.expected_pnr().is_none_or(|p| p == *n))
        .collect();
    let got_programs: BTreeSet<u16> = out.program_numbers().into_iter().collect();
    assert_eq!(got_programs, want_programs, "{what}: programs in the PAT");
    assert!(
        out.pat_count >= 2,
        "{what}: PAT sent only {} time(s)",
        out.pat_count
    );

    for pnr in &want_programs {
        let want = &src.pmts[pnr];
        let got = out
            .pmts
            .get(pnr)
            .unwrap_or_else(|| panic!("{what}: no PMT for program {pnr}"));
        assert!(
            out.pmt_count[pnr] >= 2,
            "{what}: PMT of {pnr} sent only {} time(s)",
            out.pmt_count[pnr]
        );
        assert_eq!(
            got.pcr_pid,
            t.map_pid(want.pcr_pid),
            "{what}: PCR PID of program {pnr}"
        );
        let want_streams: Vec<(u16, u8)> = want
            .streams
            .iter()
            .filter(|s| !t.drop.contains(&s.pid))
            .map(|s| (t.map_pid(s.pid), s.stream_type))
            .collect();
        let mut got_streams: Vec<(u16, u8)> =
            got.streams.iter().map(|s| (s.pid, s.stream_type)).collect();
        let mut want_sorted = want_streams;
        want_sorted.sort_unstable();
        got_streams.sort_unstable();
        assert_eq!(
            got_streams, want_sorted,
            "{what}: streams in the PMT of program {pnr}"
        );
    }
}

/// Packets on the wire: dropped PIDs absent, remapped PIDs present, no stray PIDs, PCRs on
/// the PCR PID, and payloads untouched.
fn check_packets(
    out: &Analysis,
    src: &Analysis,
    capture: &Capture,
    fixture_name: &str,
    t: &Transform,
    what: &str,
    payloads: bool,
) {
    for pid in &t.drop {
        assert_eq!(
            out.count(*pid),
            0,
            "{what}: dropped PID {pid:#x} still on the wire"
        );
    }
    for (from, to) in &t.remap {
        if !t.remap.iter().any(|(_, other_to)| other_to == from) {
            assert_eq!(
                out.count(*from),
                0,
                "{what}: source PID {from:#x} still on the wire"
            );
        }
        assert!(
            out.count(*to) > 0,
            "{what}: no packets on remapped PID {to:#x}"
        );
    }
    for pid in out.es_pids() {
        assert!(
            out.count(pid) > 0,
            "{what}: PMT lists PID {pid:#x} but it carries nothing"
        );
    }
    let stray = out.stray_pids(&ALLOWED_SI);
    assert!(
        stray.is_empty(),
        "{what}: stray PIDs on the wire: {stray:x?}"
    );
    for pmt in out.pmts.values() {
        assert!(
            out.pcr_packets.get(&pmt.pcr_pid).copied().unwrap_or(0) >= 2,
            "{what}: no PCRs on PCR PID {:#x}",
            pmt.pcr_pid
        );
    }

    if !payloads {
        return;
    }
    // Payloads must be byte-identical to the source's, only PIDs and CCs may differ.
    let source_data = fixture(fixture_name);
    let source = es_payloads(&source_data, &src.pmt_pids());
    let to_source: HashMap<u16, u16> = t.remap.iter().map(|(from, to)| (*to, *from)).collect();
    // PSI/SI is regenerated (the SDT carries only the selected service), so only elementary
    // stream payloads are compared.
    let mut regenerated = out.pmt_pids();
    regenerated.extend(ALLOWED_SI);
    let foreign = foreign_payloads(&capture.data, &source, &regenerated, &to_source);
    assert_eq!(
        foreign, 0,
        "{what}: {foreign} packets carry payload that is not in the source"
    );
}
