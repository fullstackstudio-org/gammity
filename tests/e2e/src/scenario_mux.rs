//! Multiplex scenario (task 6.2f/6.2i): five file streams (H.264, MPEG-2, HEVC, a program of
//! the MPTS fixture and its audio-only program as radio), four of them with a generated EIT,
//! combined into one CBR MPTS on UDP. The output is checked with our own parsers (PAT, PMTs,
//! SDT names, NIT with LCN, EIT p/f per service, PCR against the byte position, continuity)
//! and, when installed, with TSDuck (`analyze`, `continuity`, `pcrverify`, `tables`). Then a
//! service is removed and added again by hot reload, with a capture running across both
//! changes: the other services must not see a continuity error or a PCR discontinuity.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::{Descriptor, KnownDescriptor, Nit, SectionAssembler};
use serde_json::{Value, json};

use crate::analyze::analyze;
use crate::capture::{Capture, UdpCapture, play};
use crate::config::file_input;
use crate::process::{Gammity, StartOptions, TempDir};
use crate::scenario_epg::{eits, xmltv};
use crate::scenario_processing::sdts;
use crate::tools;

/// Mux bitrate.
pub const BITRATE_KBPS: u64 = 20_000;
const TSID: u16 = 1001;
const ONID: u16 = 8720;

/// One service of the scenario: `(stream id, fixture, pnr, service_id, lcn, name, epg, eit
/// mode)`.
type Service = (
    &'static str,
    &'static str,
    Option<u16>,
    u16,
    u16,
    &'static str,
    bool,
    &'static str,
);

/// The five services.
const SERVICES: [Service; 5] = [
    (
        "s1",
        "h264_aac_spts.ts",
        None,
        101,
        1,
        "Mux One",
        true,
        "auto",
    ),
    (
        "s2",
        "mpeg2_mp2_spts.ts",
        None,
        102,
        2,
        "Mux Two",
        true,
        "auto",
    ),
    (
        "s3",
        "hevc_ac3_spts.ts",
        None,
        103,
        3,
        "Mux Three",
        true,
        "auto",
    ),
    // The stream generates EIT; the mux passes it in-band (rewritten to the mux ids).
    (
        "s4",
        "mpts_3programs.ts",
        Some(102),
        104,
        4,
        "Mux Four",
        true,
        "pass",
    ),
    (
        "s5",
        "mpts_3programs.ts",
        Some(103),
        105,
        5,
        "Mux Radio",
        false,
        "auto",
    ),
];

fn streams() -> Value {
    let list: Vec<Value> = SERVICES
        .iter()
        .map(|(id, fx, pnr, ..)| {
            let mut input = file_input(fx);
            if let Some(p) = pnr {
                input["pnr"] = json!(p);
            }
            let mut s = json!({ "id": id, "inputs": [input] });
            if SERVICES.iter().any(|x| x.0 == *id && x.6) {
                s["epg"] = json!({ "source": "guide", "channel": "ch1", "schedule_days": 1 });
            }
            s
        })
        .collect();
    Value::Array(list)
}

fn multiplexes(udp_port: u16, without: &[u16]) -> Value {
    multiplexes_at(udp_port, without, BITRATE_KBPS)
}

fn multiplexes_at(udp_port: u16, without: &[u16], kbps: u64) -> Value {
    let services: Vec<Value> = SERVICES
        .iter()
        .filter(|s| !without.contains(&s.3))
        .map(|(stream, _, _, sid, lcn, name, _, eit)| {
            let mut v = json!({ "stream": stream, "service_id": sid, "lcn": lcn, "name": name });
            if *eit != "auto" {
                v["eit"] = json!(eit);
            }
            if *sid == 105 {
                v["type"] = json!(2);
            }
            v
        })
        .collect();
    json!([{
        "id": "mux1", "name": "Test mux", "tsid": TSID, "onid": ONID,
        "network_id": ONID, "network_name": "Test Net", "provider": "Gammity",
        "bitrate_kbps": kbps,
        "nit": { "delivery": { "type": "dvb_c", "frequency_khz": 378000, "symbol_rate_kbd": 6900 } },
        "time": { "tot": { "country": "NLD", "timezone": "Europe/Amsterdam" } },
        "services": services,
        "outputs": [
            { "id": "udp", "type": "udp", "address": "127.0.0.1", "port": udp_port },
            { "id": "http", "type": "http_ts" }
        ]
    }])
}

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

/// TDT and TOT on PID 0x14: `(table_id, seconds into the capture)` of every section, timed
/// by its byte position at the mux bitrate.
fn time_tables(data: &[u8]) -> Vec<(u8, f64)> {
    let mut asm = SectionAssembler::new();
    let mut out = Vec::new();
    let bitrate = (BITRATE_KBPS * 1000) as f64;
    for (i, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        let p = TsPacket::new(raw);
        if p.pid() == 0x14 {
            let at = i as f64 * 1504.0 / bitrate;
            asm.push(&p, |s| out.push((s[0], at)));
        }
    }
    out
}

/// The TDT and the TOT repeat every 5 s (MUX-AD-8): in a capture of `seconds`, each comes at
/// least `seconds / 5 - 1` times, never more than 5.5 s apart.
fn assert_time_tables(data: &[u8], seconds: f64, what: &str) {
    let all = time_tables(data);
    for table_id in [0x70u8, 0x73] {
        let times: Vec<f64> = all
            .iter()
            .filter(|(t, _)| *t == table_id)
            .map(|(_, at)| *at)
            .collect();
        let want = (seconds / 5.0).floor() as usize - 1;
        assert!(
            times.len() >= want.max(1),
            "{what}: table {table_id:#x} {} time(s) in {seconds} s: {times:?}",
            times.len()
        );
        for w in times.windows(2) {
            assert!(
                w[1] - w[0] <= 5.5,
                "{what}: table {table_id:#x} {:.2} s apart: {times:?}",
                w[1] - w[0]
            );
        }
    }
}

/// The LCNs of the last NIT actual: `service_id -> lcn`.
fn nit_lcns(data: &[u8]) -> (Nit, BTreeMap<u16, u16>) {
    let nit = sections(data, 0x10)
        .iter()
        .filter(|s| s.first() == Some(&0x40))
        .map(|s| Nit::parse(s).expect("NIT CRC"))
        .next_back()
        .expect("NIT actual");
    let mut lcns = BTreeMap::new();
    for ts in &nit.transport_streams {
        for d in &ts.descriptors {
            if let Ok(Some(KnownDescriptor::LogicalChannel(entries))) = d.known() {
                for e in entries {
                    lcns.insert(e.service_id, e.lcn);
                }
            }
        }
    }
    (nit, lcns)
}

fn has_delivery(descriptors: &[Descriptor]) -> bool {
    descriptors.iter().any(|d| d.tag == 0x44)
}

/// The mux bitrate as the PCRs of `pid` say it: bits between the first and the last PCR over
/// their time difference.
fn pcr_bitrate(data: &[u8], pid: u16) -> f64 {
    let mut first: Option<(usize, u64)> = None;
    let mut last: Option<(usize, u64)> = None;
    for (i, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        let p = TsPacket::new(raw);
        if p.pid() != pid {
            continue;
        }
        if let Some(pcr) = p.pcr() {
            if p.discontinuity() {
                first = None;
            }
            let v = (i, pcr.to_27mhz());
            if first.is_none() {
                first = Some(v);
            }
            last = Some(v);
        }
    }
    let ((i0, p0), (i1, p1)) = (first.expect("PCR"), last.expect("PCR"));
    if i1 <= i0 + 1000 || p1 <= p0 {
        return f64::NAN;
    }
    ((i1 - i0) as f64 * 1504.0) * 27e6 / ((p1 - p0) as f64)
}

/// PCR jitter against the byte position: the largest difference (in 27 MHz ticks) between a
/// PCR and the one the position predicts from the previous PCR of its PID at the nominal
/// bitrate. The multiplexer stamps PCRs from slot times, so this stays within a few ticks
/// plus the clock model's correction.
fn pcr_position_error(data: &[u8], bitrate: f64) -> BTreeMap<u16, f64> {
    let mut last: BTreeMap<u16, (usize, u64)> = BTreeMap::new();
    let mut worst: BTreeMap<u16, f64> = BTreeMap::new();
    for (i, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        let p = TsPacket::new(raw);
        let Some(pcr) = p.pcr() else { continue };
        let v = pcr.to_27mhz();
        if let Some((pi, pv)) = last.insert(p.pid(), (i, v))
            && !p.discontinuity()
        {
            let want = (i - pi) as f64 * 1504.0 * 27e6 / bitrate;
            let err = (v as f64 - pv as f64 - want).abs();
            let w = worst.entry(p.pid()).or_default();
            *w = w.max(err);
        }
    }
    worst
}

/// Checks one capture of the full multiplex.
fn verify_full(cap: &Capture, services: &[u16], what: &str) {
    let a = analyze(&cap.data);
    a.assert_clean(what);
    let mut programs = a.program_numbers();
    programs.retain(|p| *p != 0);
    assert_eq!(
        programs.iter().copied().collect::<BTreeSet<_>>(),
        services.iter().copied().collect::<BTreeSet<_>>(),
        "{what}: PAT programs"
    );
    assert!(
        a.pat
            .as_ref()
            .is_some_and(|p| p.network_pid() == Some(0x10)),
        "{what}: PAT has the NIT entry"
    );
    // Names in the SDT.
    let sdt = sdts(&cap.data).last().expect("SDT").clone();
    assert_eq!(sdt.transport_stream_id, TSID);
    assert_eq!(sdt.original_network_id, ONID);
    for sid in services {
        let name = SERVICES.iter().find(|s| s.3 == *sid).expect("service").5;
        let svc = sdt
            .services
            .iter()
            .find(|s| s.service_id == *sid)
            .unwrap_or_else(|| panic!("{what}: service {sid} not in the SDT"));
        assert_eq!(svc.name().as_deref(), Some(name), "{what}: name of {sid}");
        assert_eq!(svc.running_status, 4, "{what}: running status of {sid}");
    }
    // NIT: network, delivery, LCN.
    let (nit, lcns) = nit_lcns(&cap.data);
    assert_eq!(nit.network_id, ONID);
    let ts = nit
        .transport_streams
        .iter()
        .find(|t| t.transport_stream_id == TSID)
        .expect("own transport stream in the NIT");
    assert!(has_delivery(&ts.descriptors), "{what}: cable delivery");
    for sid in services {
        let lcn = SERVICES.iter().find(|s| s.3 == *sid).expect("service").4;
        assert_eq!(lcns.get(sid), Some(&lcn), "{what}: LCN of {sid}");
    }
    // EIT p/f per service, with the mux ids.
    let eit = eits(&cap.data);
    for e in &eit {
        assert_eq!(
            (e.transport_stream_id, e.original_network_id),
            (TSID, ONID),
            "{what}: EIT ids"
        );
    }
    for (_, _, _, sid, _, _, epg, _) in SERVICES.iter().filter(|s| services.contains(&s.3)) {
        if *epg {
            assert!(
                eit.iter()
                    .any(|e| e.table_id == 0x4E && e.service_id == *sid && !e.events.is_empty()),
                "{what}: no EIT p/f for service {sid}"
            );
        }
    }
    // PCRs: bitrate and position.
    let bitrate = (BITRATE_KBPS * 1000) as f64;
    for pid in a.pcr_packets.keys() {
        let b = pcr_bitrate(&cap.data, *pid);
        if b.is_nan() {
            continue;
        }
        assert!(
            (b - bitrate).abs() / bitrate < 0.001,
            "{what}: PCR bitrate of {pid:#x} is {b}"
        );
    }
    for (pid, err) in pcr_position_error(&cap.data, bitrate) {
        // 500 ns = 13.5 ticks; the clock model may slew a little on top (<= 30 ppm of the
        // PCR interval).
        assert!(
            err <= 27.0 * 1.5,
            "{what}: PCR of {pid:#x} off by {err} ticks"
        );
    }
}

fn tsduck(cap: &Capture, what: &str) {
    if !tools::have("tsp") {
        return;
    }
    let path = cap.path();
    let report = tools::tsp_analyze(&path);
    for label in ["With transport error", "Discontinuities"] {
        if let Some(n) = tools::tsp_counter(&report, label) {
            assert_eq!(n, 0, "{what}: tsp analyze {label}:\n{report}");
        }
    }
    let continuity = tools::tsp_continuity(&path);
    assert!(
        continuity.is_empty(),
        "{what}: tsp continuity:\n{}",
        continuity.join("\n")
    );
    let pcr = tools::tsp_pcrverify(&path, BITRATE_KBPS * 1000, 14);
    assert!(pcr.is_empty(), "{what}: tsp pcrverify:\n{}", pcr.join("\n"));
    let nit = tools::tsp_tables(&path, 0x10);
    assert!(nit.contains("Test Net"), "{what}: TSDuck NIT:\n{nit}");
    // LCNs as TSDuck decodes them (EACEM descriptor 0x83 after the private data specifier).
    let flat = nit.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("Specifier: 0x00000028"),
        "{what}: TSDuck NIT lacks the EACEM private data specifier:\n{nit}"
    );
    for s in SERVICES {
        let line = format!(
            "Service Id: {} ({:#06X}), Visible: 1, Channel number: {}",
            s.3, s.3, s.4
        )
        .replace("0X", "0x");
        assert!(
            flat.contains(&line),
            "{what}: TSDuck NIT lacks `{line}`:\n{nit}"
        );
    }
    let sdt = tools::tsp_tables(&path, 0x11);
    for s in SERVICES {
        assert!(
            sdt.contains(s.5),
            "{what}: TSDuck SDT lacks {}:\n{sdt}",
            s.5
        );
    }
    let eit = tools::tsp_tables(&path, 0x12);
    assert!(
        !eit.to_ascii_lowercase().contains("crc error"),
        "{what}: TSDuck EIT:\n{eit}"
    );
}

/// Waits until the UDP capture has `want` more bytes than `from`, and returns the bytes
/// since `from` (whole packets). Fails when the receiver itself lost datagrams, so a gap in
/// the capture is always gammity's.
async fn take(rx: &UdpCapture, g: &mut Gammity, from: usize, want: usize) -> Capture {
    let all = rx.collect(from + want, g).await;
    rx.assert_no_receiver_loss("mux");
    let start = from / TS_PACKET_SIZE * TS_PACKET_SIZE;
    Capture::from_bytes(all.data[start..].to_vec())
}

/// The scenario. See the module docs.
pub async fn five_spts_to_one_mpts() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let (doc, _) = xmltv(now);
    let dir = TempDir::new("mux");
    let path = dir.path().join("guide.xml");
    std::fs::write(&path, doc).expect("write XMLTV");

    let rx = UdpCapture::start().await;
    let mut g = Gammity::start_with(
        streams(),
        StartOptions {
            extra: Some(json!({
                "epg": { "sources": [{ "id": "guide", "path": path }] },
                "multiplexes": multiplexes(rx.port, &[]),
            })),
            ..StartOptions::default()
        },
    );
    let bytes_per_second = (BITRATE_KBPS * 1000 / 8) as usize;
    let all: Vec<u16> = SERVICES.iter().map(|s| s.3).collect();

    // Let the EPG load and the generators publish, then take 8 s.
    let warm = rx.collect(bytes_per_second * 4, &mut g).await;
    let cap = take(&rx, &mut g, warm.data.len(), bytes_per_second * 8).await;
    verify_full(&cap, &all, "mux: five services");
    assert_time_tables(&cap.data, 8.0, "mux: five services");
    tsduck(&cap, "mux: five services");

    // HTTP-TS on /play/{mux-id} starts with PAT and the PMTs.
    let http = play(&mut g, "mux1", 7 * TS_PACKET_SIZE * 10).await;
    let first: Vec<u16> = http.data.as_chunks::<TS_PACKET_SIZE>().0[..6]
        .iter()
        .map(|p| TsPacket::new(p).pid())
        .collect();
    assert_eq!(first[0], 0, "HTTP-TS starts with the PAT: {first:?}");

    // The PIDs of the services that stay.
    let a = analyze(&cap.data);
    let pids_of = |sid: u16| -> BTreeSet<u16> {
        let pmt = &a.pmts[&sid];
        let mut p: BTreeSet<u16> = pmt.streams.iter().map(|s| s.pid).collect();
        p.insert(pmt.pcr_pid);
        p
    };
    let stay: Vec<u16> = vec![101, 102, 104, 105];
    let before: BTreeMap<u16, BTreeSet<u16>> = stay.iter().map(|s| (*s, pids_of(*s))).collect();

    // Remove service 103 live, then add it back, with one capture across both.
    let mark = rx.len();
    g.rewrite_section("multiplexes", multiplexes(rx.port, &[103]));
    tokio::time::sleep(Duration::from_secs(4)).await;
    let now_len = rx.len();
    let without = take(&rx, &mut g, now_len, bytes_per_second * 3).await;
    let wa = analyze(&without.data);
    assert!(
        !wa.program_numbers().contains(&103),
        "103 still in the PAT after the reload:\n{}",
        g.log()
    );
    g.rewrite_section("multiplexes", multiplexes(rx.port, &[]));
    tokio::time::sleep(Duration::from_secs(4)).await;
    let across = take(&rx, &mut g, mark, 0).await;
    let after = take(&rx, &mut g, across.data.len() + mark, bytes_per_second * 4).await;
    verify_full(&after, &all, "mux: after the reloads");

    let x = analyze(&across.data);
    let bitrate = (BITRATE_KBPS * 1000) as f64;
    let after_a = analyze(&after.data);
    for sid in &stay {
        let pids = &before[sid];
        assert_eq!(
            &after_a.pmts[sid]
                .streams
                .iter()
                .map(|s| s.pid)
                .chain([after_a.pmts[sid].pcr_pid])
                .collect::<BTreeSet<_>>(),
            pids,
            "service {sid} moved PIDs"
        );
        for pid in pids {
            assert_eq!(
                x.cc_errors.get(pid),
                None,
                "service {sid}: CC error on {pid:#x} across the reloads"
            );
        }
        // The file inputs loop (every pass flags its PCR), so discontinuities come at the
        // period of the fixture; one caused by the reloads would come in between.
        let fx = SERVICES.iter().find(|s| s.3 == *sid).expect("service").1;
        let period = fixture_seconds(fx);
        let pcr_pid = after_a.pmts[sid].pcr_pid;
        let times: Vec<f64> = x
            .discontinuity_at
            .iter()
            .filter(|i| TsPacket::new(&x_packet(&across.data, **i)).pid() == pcr_pid)
            .map(|i| *i as f64 * 1504.0 / bitrate)
            .collect();
        // One wrap can flag two packets of the PID (the source's own flag on an audio packet
        // of a radio service whose PCR PID is its audio PID, then the re-anchored PCR).
        let mut events: Vec<f64> = Vec::new();
        for t in times {
            if events.last().is_none_or(|l| t - l > 0.3) {
                events.push(t);
            }
        }
        for w in events.windows(2) {
            assert!(
                w[1] - w[0] >= period * 0.8,
                "service {sid}: discontinuity on {pcr_pid:#x} {:.3} s after the previous one (loop period {period:.3} s) across the reloads",
                w[1] - w[0]
            );
        }
    }
    assert!(
        g.log().contains("multiplexer updated live"),
        "the reload was not live:\n{}",
        g.log()
    );
    assert!(
        !g.log().contains("multiplexer restarts"),
        "the multiplexer restarted:\n{}",
        g.log()
    );

    // A new bitrate restarts the multiplexer (not the streams); the counters continue.
    let mark = rx.len();
    g.rewrite_section("multiplexes", multiplexes_at(rx.port, &[], 24_000));
    tokio::time::sleep(Duration::from_secs(5)).await;
    let across = take(&rx, &mut g, mark, 0).await;
    let tail_len = rx.len();
    let faster = take(&rx, &mut g, tail_len, 3_000_000).await;
    let log = g.log();
    assert!(
        log.contains("multiplexer restarts with the new settings"),
        "no planned restart:\n{log}"
    );
    assert!(
        !log.contains("restarting stream"),
        "a stream restarted with the multiplexer:\n{log}"
    );
    let x = analyze(&across.data);
    assert!(
        x.cc_errors.is_empty(),
        "continuity across the restart: {:?} at (packet, PID) {:?}",
        x.cc_errors,
        x.cc_error_at
    );
    let fa = analyze(&faster.data);
    let pid = *fa.pcr_packets.keys().next().expect("a PCR PID");
    let b = pcr_bitrate(&faster.data, pid);
    assert!(
        b.is_nan() || (b - 24e6).abs() / 24e6 < 0.001,
        "bitrate after the restart: {b}"
    );
}

/// Play time of one pass of a fixture, from its PCRs.
fn fixture_seconds(fx: &str) -> f64 {
    let s = crate::sender::LoopingStream::fixture(fx);
    crate::process::fixture(fx).len() as f64 / s.rate()
}

fn x_packet(data: &[u8], index: usize) -> [u8; TS_PACKET_SIZE] {
    let mut p = [0u8; TS_PACKET_SIZE];
    p.copy_from_slice(&data[index * TS_PACKET_SIZE..(index + 1) * TS_PACKET_SIZE]);
    p
}
