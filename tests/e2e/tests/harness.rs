//! Self-tests of the harness: if the checkers cannot see a broken stream, no scenario result
//! means anything.

use gammity_e2e::analyze::analyze;
use gammity_e2e::capture::Capture;
use gammity_e2e::config::Transform;
use gammity_e2e::process::{fixture, tcp_port, udp_port};
use gammity_e2e::require_tool;
use gammity_e2e::sender::LoopingStream;
use gammity_e2e::tools;
use gammity_e2e::verify::verify;
use gammity_ts::packet::TS_PACKET_SIZE;

#[test]
fn the_fixtures_analyse_clean() {
    for name in [
        "h264_aac_spts.ts",
        "mpeg2_mp2_spts.ts",
        "hevc_ac3_spts.ts",
        "mpts_3programs.ts",
    ] {
        let a = analyze(&fixture(name));
        a.assert_clean(name);
        assert!(!a.es_pids().is_empty(), "{name}: no streams");
    }
    assert_eq!(
        analyze(&fixture("mpts_3programs.ts"))
            .program_numbers()
            .len(),
        3
    );
}

#[test]
fn a_looping_stream_stays_continuous_across_passes() {
    let source = fixture("h264_aac_spts.ts");
    let packets = source.len() / TS_PACKET_SIZE;
    let mut stream = LoopingStream::new(&source);
    let looped = stream.next_message(packets * 3 + 5);
    let a = analyze(&looped);
    a.assert_clean("three passes");
    assert!(stream.rate() > 1000.0);
}

#[test]
fn the_analyser_flags_lost_packets() {
    let mut data = fixture("h264_aac_spts.ts");
    // Cut 40 packets out of the middle.
    let cut = 100 * TS_PACKET_SIZE;
    data.drain(cut..cut + 40 * TS_PACKET_SIZE);
    let a = analyze(&data);
    assert!(
        !a.cc_errors.is_empty(),
        "a gap must show as continuity errors"
    );
}

#[test]
fn the_analyser_flags_damage_and_misalignment() {
    let mut data = fixture("h264_aac_spts.ts");
    data[0] = 0x00;
    data.push(0x47);
    let a = analyze(&data);
    assert_eq!(a.sync_errors, 1);
    assert_eq!(a.trailing_bytes, 1);
}

#[test]
fn stray_pids_are_reported() {
    let mut data = fixture("h264_aac_spts.ts");
    // A packet on an undeclared PID (0x0333).
    let mut stray = [0xFFu8; TS_PACKET_SIZE];
    stray[..4].copy_from_slice(&[0x47, 0x03, 0x33, 0x10]);
    data.extend_from_slice(&stray);
    assert_eq!(analyze(&data).stray_pids(&[0x11]), vec![0x0333]);
}

#[test]
fn ports_are_unique_within_the_process() {
    let tcp: std::collections::HashSet<u16> = (0..50).map(|_| tcp_port()).collect();
    let udp: std::collections::HashSet<u16> = (0..50).map(|_| udp_port()).collect();
    assert_eq!(tcp.len(), 50);
    assert_eq!(udp.len(), 50);
}

#[test]
fn ffprobe_reads_the_program_layout() {
    require_tool!("ffprobe");
    let path = gammity_e2e::process::fixture_path("mpts_3programs.ts");
    let probe = tools::ffprobe(&path);
    assert_eq!(
        probe.keys().copied().collect::<Vec<_>>(),
        vec![101, 102, 103]
    );
    assert_eq!(probe[&103].len(), 1, "program 103 is audio only");
}

#[test]
fn tsduck_flags_a_broken_stream_and_accepts_a_clean_one() {
    require_tool!("tsp");
    let mut data = fixture("h264_aac_spts.ts");
    let clean = Capture::from_bytes(data.clone());
    assert_eq!(tools::tsp_continuity(&clean.path()), Vec::<String>::new());
    let cut = 100 * TS_PACKET_SIZE;
    data.drain(cut..cut + 30 * TS_PACKET_SIZE);
    let broken = Capture::from_bytes(data);
    assert!(
        !tools::tsp_continuity(&broken.path()).is_empty(),
        "TSDuck must see the gap"
    );
}

/// The fixture itself is a valid stream, so `verify` must accept it as "no processing" and
/// reject it when a filter or remap should have changed it.
#[test]
fn verify_accepts_an_untouched_stream() {
    let capture = Capture::from_bytes(fixture("h264_aac_spts.ts"));
    verify(&capture, "h264_aac_spts.ts", &Transform::none(), "identity");
}

#[test]
#[should_panic(expected = "streams in the PMT")]
fn verify_rejects_audio_that_should_have_been_dropped() {
    let capture = Capture::from_bytes(fixture("h264_aac_spts.ts"));
    let t = Transform::dropping(&[0x101]);
    verify(&capture, "h264_aac_spts.ts", &t, "audio still there");
}

#[test]
#[should_panic(expected = "PCR PID")]
fn verify_rejects_a_remap_that_did_not_happen() {
    let capture = Capture::from_bytes(fixture("h264_aac_spts.ts"));
    let t = Transform::remapping(&[(0x100, 0x200)]);
    verify(&capture, "h264_aac_spts.ts", &t, "video not remapped");
}

#[test]
#[should_panic(expected = "programs in the PAT")]
fn verify_rejects_the_wrong_program() {
    let capture = Capture::from_bytes(fixture("mpts_3programs.ts"));
    verify(
        &capture,
        "mpts_3programs.ts",
        &Transform::program(102),
        "whole MPTS",
    );
}
