//! Processor v2 scenarios: one MPTS source shared by several streams, each with its own
//! program number, transport stream id and service name, and a hot reload that only renames
//! the service.

use std::collections::BTreeSet;
use std::time::Duration;

use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::{Pat, Pmt, Sdt, SectionAssembler};
use serde_json::{Value, json};

use crate::analyze::analyze;
use crate::capture::{Capture, UdpCapture};
use crate::config::{Transform, udp_input, udp_output};
use crate::process::{Gammity, fixture, fixture_path, udp_port};
use crate::sender::{LoopingStream, udp_sender};
use crate::tools;
use crate::verify::want_bytes;

/// One outgoing channel cut from the MPTS.
#[derive(Debug, Clone)]
pub struct Channel {
    /// Program of the MPTS to select (`pnr` on the input).
    pub pnr: u16,
    /// Outgoing program number (`processing.set_pnr`).
    pub set_pnr: u16,
    /// Outgoing transport stream id (`processing.set_tsid`).
    pub tsid: u16,
    /// Service name (`processing.service.name`).
    pub name: String,
}

/// The stream config of one channel: UDP in on `in_port` (shared), UDP out on `out_port`.
pub fn channel_stream(id: &str, in_port: u16, ch: &Channel, out_port: u16) -> Value {
    let mut input = udp_input(in_port);
    input["pnr"] = json!(ch.pnr);
    json!({
        "id": id,
        "inputs": [input],
        "outputs": [udp_output(out_port)],
        "processing": {
            "set_pnr": ch.set_pnr,
            "set_tsid": ch.tsid,
            "service": { "name": ch.name, "provider": "gammity e2e" }
        }
    })
}

/// Every complete section on `pid` of a capture.
fn sections(data: &[u8], pid: u16) -> Vec<Vec<u8>> {
    let mut asm = SectionAssembler::new();
    let mut out = Vec::new();
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == pid {
            asm.push(&p, |s| out.push(s.to_vec()));
        }
    }
    out
}

/// The SDT sections of a capture (CRC checked).
pub fn sdts(data: &[u8]) -> Vec<Sdt> {
    sections(data, 0x11)
        .iter()
        .map(|s| Sdt::parse(s).expect("SDT CRC"))
        .collect()
}

/// Checks one channel's capture: an SPTS with the outgoing ids, the source program's streams,
/// an SDT with only our service, and clean according to our analyzer, ffprobe and TSDuck.
pub fn verify_channel(cap: &Capture, fx: &str, ch: &Channel, what: &str) {
    let out = analyze(&cap.data);
    out.assert_clean(what);
    let src = analyze(&fixture(fx));

    assert_eq!(
        out.program_numbers(),
        vec![ch.set_pnr],
        "{what}: PAT programs"
    );
    let pat = out.pat.as_ref().expect("PAT");
    assert_eq!(pat.transport_stream_id, ch.tsid, "{what}: PAT tsid");
    let want = &src.pmts[&ch.pnr];
    let got = out
        .pmts
        .get(&ch.set_pnr)
        .unwrap_or_else(|| panic!("{what}: no PMT for program {}", ch.set_pnr));
    let streams =
        |p: &Pmt| -> Vec<(u16, u8)> { p.streams.iter().map(|s| (s.pid, s.stream_type)).collect() };
    assert_eq!(streams(got), streams(want), "{what}: PMT streams");
    assert_eq!(got.pcr_pid, want.pcr_pid, "{what}: PCR PID");
    let stray = out.stray_pids(&[0x11]);
    assert!(stray.is_empty(), "{what}: stray PIDs {stray:x?}");

    let sdts = sdts(&cap.data);
    assert!(sdts.len() >= 2, "{what}: SDT sent {} time(s)", sdts.len());
    for sdt in &sdts {
        assert!(sdt.actual);
        assert_eq!(sdt.transport_stream_id, ch.tsid, "{what}: SDT tsid");
        assert_eq!(sdt.services.len(), 1, "{what}: only our own service");
        let s = &sdt.services[0];
        assert_eq!(s.service_id, ch.set_pnr, "{what}: SDT service id");
        assert_eq!(s.name().as_deref(), Some(ch.name.as_str()), "{what}: name");
        assert_eq!(s.provider().as_deref(), Some("gammity e2e"));
        assert_eq!(sdt.version, sdts[0].version, "{what}: SDT version moved");
    }

    if tools::have("ffprobe") {
        let path = cap.path();
        let mut want_probe = tools::ffprobe(&fixture_path(fx));
        let program = want_probe.remove(&ch.pnr).expect("program in fixture");
        let got_probe = tools::ffprobe(&path);
        assert_eq!(
            got_probe.keys().copied().collect::<Vec<_>>(),
            vec![ch.set_pnr],
            "{what}: ffprobe programs"
        );
        assert_eq!(got_probe[&ch.set_pnr], program, "{what}: ffprobe streams");
        let names = tools::ffprobe_service_names(&path);
        assert_eq!(
            names.get(&ch.set_pnr).map(String::as_str),
            Some(ch.name.as_str()),
            "{what}: ffprobe service name"
        );
    }
    if tools::have("tsp") {
        let path = cap.path();
        let problems = tools::tsp_continuity(&path);
        assert!(
            problems.is_empty(),
            "{what}: TSDuck reports:\n{}",
            problems.join("\n")
        );
        let report = tools::tsp_analyze(&path);
        assert!(
            report.contains(&ch.name),
            "{what}: tsp -P analyze does not show the service name:\n{report}"
        );
        for label in [
            "With invalid sync",
            "With transport error",
            "Suspect and ignored",
            "Unreferenced",
        ] {
            assert_eq!(
                tools::tsp_counter(&report, label),
                Some(0),
                "{what}: tsp -P analyze counter {label:?}:\n{report}"
            );
        }
    }
}

/// One UDP MPTS source shared by one stream per channel; every output is checked.
pub async fn mpts_to_spts_channels(fx: &str, channels: &[Channel]) {
    let in_port = udp_port();
    let mut receivers = Vec::new();
    let mut streams = Vec::new();
    for (i, ch) in channels.iter().enumerate() {
        let rx = UdpCapture::start().await;
        streams.push(channel_stream(&format!("ch{i}"), in_port, ch, rx.port));
        receivers.push(rx);
    }
    let mut g = Gammity::start(Value::Array(streams));
    let _tx = udp_sender(in_port, LoopingStream::fixture(fx));
    for (ch, rx) in channels.iter().zip(&receivers) {
        let want = want_bytes(fx, &Transform::program(ch.pnr));
        let cap = rx.collect(want, &mut g).await;
        verify_channel(&cap, fx, ch, &format!("mpts->spts {ch:?}"));
    }
    // The streams share one source: they all name the same UDP port, which gammity binds once
    // (a second socket on the same unicast port would not receive the stream).
    g.assert_alive();
}

/// PAT and PMT versions of a capture (all sections).
fn pat_pmt_versions(data: &[u8]) -> BTreeSet<(u16, u8)> {
    let mut out = BTreeSet::new();
    for s in sections(data, 0) {
        let pat = Pat::parse(&s).expect("PAT CRC");
        out.insert((0, pat.version));
        for e in pat.programs() {
            for s in sections(data, e.pid) {
                out.insert((e.pid, Pmt::parse(&s).expect("PMT CRC").version));
            }
        }
    }
    out
}

/// A hot reload that only changes the service name: the stream keeps running (no restart),
/// the SDT gets the new name with the next version, PAT and PMT keep their versions.
pub async fn service_rename_is_live(fx: &str, mut ch: Channel) {
    let in_port = udp_port();
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(json!([channel_stream("ch", in_port, &ch, rx.port)]));
    let _tx = udp_sender(in_port, LoopingStream::fixture(fx));
    let want = want_bytes(fx, &Transform::program(ch.pnr));
    let before = rx.collect(want, &mut g).await;
    let old_name = ch.name.clone();
    ch.name = format!("{old_name} renamed");
    g.rewrite_streams(json!([channel_stream("ch", in_port, &ch, rx.port)]));

    // Wait until the renamed SDT shows up, then capture a little more.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let after = loop {
        let cap = rx.collect(before.data.len() + 4096, &mut g).await;
        let renamed = sdts(&cap.data)
            .iter()
            .any(|s| s.services[0].name().as_deref() == Some(ch.name.as_str()));
        if renamed {
            break rx.collect(cap.data.len() + want / 2, &mut g).await;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the renamed SDT never appeared:\n{}",
            g.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let a = analyze(&after.data);
    a.assert_clean("service rename");
    let mut distinct: Vec<(u8, Option<String>)> = sdts(&after.data)
        .into_iter()
        .map(|s| (s.version, s.services[0].name()))
        .collect();
    distinct.dedup();
    // Under load the startup SDT can settle once (the input SDT arriving after the 1 s wait,
    // with its provider name) before the rename, so only the transition to the new name is
    // checked: exactly one version step, and nothing after it.
    let first_new = distinct
        .iter()
        .position(|(_, name)| name.as_deref() == Some(ch.name.as_str()))
        .expect("renamed SDT present");
    assert!(
        first_new >= 1,
        "an SDT with the old name came first: {distinct:?}"
    );
    assert_eq!(
        distinct.len(),
        first_new + 1,
        "one SDT version step for the rename and none after it: {distinct:?}"
    );
    let (old_version, old) = &distinct[first_new - 1];
    let (new_version, _) = &distinct[first_new];
    assert_eq!(old.as_deref(), Some(old_name.as_str()));
    assert_eq!(*new_version, (old_version + 1) & 0x1F);
    let psi = pat_pmt_versions(&after.data);
    assert_eq!(psi.len(), 2, "PAT and PMT kept one version each: {psi:?}");
    let log = g.log();
    assert!(
        log.contains("change=update_meta"),
        "the rename was not applied as a live update:\n{log}"
    );
    assert!(
        !log.contains("restarting stream"),
        "the stream restarted for a rename:\n{log}"
    );
}
