//! Custom PSI/SI tables end to end, judged by TSDuck.
//!
//! The encoders of `custom_tables` are checked byte for byte against TSDuck fixtures; this
//! test runs the real binary and reads what comes out of the UDP output with `tsp`:
//!
//! - a stream (`processing.psi.custom_tables[]`: an SDT that replaces the generated one, a NIT
//!   that is added, a TOT that carries the clock with a `local_time_offset_descriptor`, a
//!   private table on its own PID and a table given as a raw hexadecimal section) and a
//!   multiplex (`custom_tables[]`: a replacing NIT, a BAT, an SDT other, a replacing TOT and
//!   two private tables);
//! - `tsp -P tables` decodes every table (XML), reports no invalid section (CRC) and no
//!   content change without a version change (`--invalid-sections --invalid-versions`), and
//!   `tsp -P continuity` finds no continuity error on any PID;
//! - the repetition interval of every section, timed on the PCRs of the capture;
//! - a live config change moves the version of the changed table by one and leaves the
//!   versions of the other tables alone.
//!
//! Skipped when `tsp` is missing (`E2E_REQUIRE=tsp` makes that a failure).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use gammity_e2e::capture::{Capture, UdpCapture};
use gammity_e2e::config::file_input;
use gammity_e2e::process::{Gammity, StartOptions};
use gammity_e2e::require_tool;
use gammity_e2e::tools::tsp_continuity;
use gammity_ts::packet::{TS_PACKET_SIZE, TsPacket};
use gammity_ts::{SectionAssembler, crc32_mpeg2};
use serde_json::{Value, json};

/// How long each phase of a scenario captures.
const PHASE: Duration = Duration::from_secs(9);

/// One complete section of the capture: where it ended and what it holds.
struct Found {
    /// Index of the packet that completed the section.
    packet: usize,
    bytes: Vec<u8>,
}

impl Found {
    fn table_id(&self) -> u8 {
        self.bytes[0]
    }

    /// `(table_id, table_id_extension, section_number)` of a long section.
    fn key(&self) -> (u8, u16, u8) {
        let ext = u16::from_be_bytes([self.bytes[3], self.bytes[4]]);
        (self.bytes[0], ext, self.bytes[6])
    }

    /// The 5-bit version of a long section.
    fn version(&self) -> u8 {
        (self.bytes[5] >> 1) & 0x1F
    }
}

/// Every section on `pid`, in capture order.
fn sections(data: &[u8], pid: u16) -> Vec<Found> {
    let mut asm = SectionAssembler::new();
    let mut out = Vec::new();
    for (i, raw) in data.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        let p = TsPacket::new(raw);
        if p.pid() == pid {
            asm.push(&p, |s| {
                out.push(Found {
                    packet: i,
                    bytes: s.to_vec(),
                });
            });
        }
    }
    out
}

/// Seconds since the start of the capture for every packet, from the PCRs of the first PCR
/// PID (a jump of more than half a second, as at the loop of a file input, counts as 40 ms).
struct Clock {
    points: Vec<(usize, f64)>,
}

impl Clock {
    fn new(data: &[u8]) -> Self {
        let packets = data.as_chunks::<TS_PACKET_SIZE>().0;
        let pcr_pid = packets
            .iter()
            .map(TsPacket::new)
            .find(|p| p.pcr().is_some())
            .map(|p| p.pid())
            .expect("a PCR in the capture");
        let mut points = Vec::new();
        let mut last = None;
        let mut t = 0.0;
        for (i, raw) in packets.iter().enumerate() {
            let p = TsPacket::new(raw);
            if p.pid() != pcr_pid {
                continue;
            }
            if let Some(pcr) = p.pcr() {
                if let Some(prev) = last {
                    let d = pcr.signed_ticks_since(prev) as f64 / 27_000_000.0;
                    t += if (0.0..0.5).contains(&d) { d } else { 0.04 };
                }
                last = Some(pcr);
                points.push((i, t));
            }
        }
        Self { points }
    }

    /// Whether packet `i` lies between the first and the last PCR (outside, there is no time).
    fn covers(&self, i: usize) -> bool {
        matches!((self.points.first(), self.points.last()), (Some(a), Some(b)) if (a.0..=b.0).contains(&i))
    }

    /// The time of packet `i`, interpolated between the PCRs around it.
    fn at(&self, i: usize) -> f64 {
        let n = self.points.partition_point(|(p, _)| *p <= i);
        match (n.checked_sub(1), self.points.get(n)) {
            (Some(a), Some(b)) => {
                let (a, b) = (self.points[a], *b);
                a.1 + (b.1 - a.1) * (i - a.0) as f64 / (b.0 - a.0) as f64
            }
            (Some(a), None) => self.points[a].1,
            (None, _) => 0.0,
        }
    }
}

/// TSDuck's verdict on the tables of `pids` in a capture: the XML of the complete tables and
/// everything it complained about (invalid sections, content changes without a new version).
struct Tsp {
    xml: String,
    log: String,
}

fn tsp_tables(path: &Path, pids: &[u16]) -> Tsp {
    let dir = path.parent().expect("capture dir");
    let xml_path = dir.join("tables.xml");
    let mut cmd = Command::new("tsp");
    cmd.args(["-I", "file"]).arg(path).args(["-P", "tables"]);
    for pid in pids {
        cmd.arg("--pid").arg(pid.to_string());
    }
    let out = cmd
        .args(["--invalid-sections", "--invalid-versions", "--xml-output"])
        .arg(&xml_path)
        .args(["-O", "drop"])
        .output()
        .expect("run tsp");
    Tsp {
        xml: std::fs::read_to_string(&xml_path).unwrap_or_default(),
        log: format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

impl Tsp {
    /// Whitespace-free XML, so a table can be matched without caring about the layout.
    fn compact(&self) -> String {
        self.xml.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn assert_clean(&self, what: &str) {
        let log = self.log.to_ascii_lowercase();
        assert!(
            !log.contains("invalid") && !log.contains("error") && !log.contains("crc"),
            "{what}: TSDuck complains:\n{}",
            self.log
        );
    }

    /// The XML of the table element `name` (`<SDT ...>` up to its closing tag).
    fn table(&self, name: &str) -> String {
        let compact = self.compact();
        let start = compact
            .find(&format!("<{name} "))
            .unwrap_or_else(|| panic!("TSDuck found no <{name}> table:\n{}", self.xml));
        let end = compact[start..]
            .find(&format!("</{name}>"))
            .map_or(compact.len(), |e| start + e);
        compact[start..end].to_owned()
    }
}

#[track_caller]
fn assert_has(haystack: &str, needle: &str, what: &str) {
    assert!(
        haystack.contains(needle),
        "{what}: no {needle:?} in\n{haystack}"
    );
}

/// What a table must look like on the wire: PID, table id and the interval it was asked for.
struct Wire {
    pid: u16,
    table_id: u8,
    interval_s: f64,
}

/// Every section is CRC-correct, the sections of each table repeat at the configured
/// interval (within a tolerance), and a single version runs through the whole capture unless
/// `versions` allows the one step of a live change.
fn check_wire(data: &[u8], clock: &Clock, wire: &[Wire], what: &str) {
    for w in wire {
        let found: Vec<Found> = sections(data, w.pid)
            .into_iter()
            .filter(|f| f.table_id() == w.table_id && clock.covers(f.packet))
            .collect();
        assert!(
            found.len() >= 4,
            "{what}: PID {:#x} table {:#x}: only {} section(s)",
            w.pid,
            w.table_id,
            found.len()
        );
        // The CRC of every section (long sections; the TDT has none).
        for f in &found {
            if f.bytes[1] & 0x80 != 0 {
                let n = f.bytes.len();
                assert_eq!(
                    crc32_mpeg2(&f.bytes[..n - 4]),
                    u32::from_be_bytes(f.bytes[n - 4..].try_into().unwrap()),
                    "{what}: PID {:#x} table {:#x}: bad CRC",
                    w.pid,
                    w.table_id
                );
            }
        }
        // Repetition: gaps between the arrivals of one section.
        let mut by_key: BTreeMap<(u8, u16, u8), Vec<f64>> = BTreeMap::new();
        for f in &found {
            let key = if f.bytes[1] & 0x80 != 0 {
                f.key()
            } else {
                (f.table_id(), 0, 0)
            };
            by_key.entry(key).or_default().push(clock.at(f.packet));
        }
        for (key, times) in by_key {
            let in_order: Vec<f64> = times.windows(2).map(|t| t[1] - t[0]).collect();
            let mut gaps = in_order.clone();
            gaps.sort_by(f64::total_cmp);
            let (min, median, max) = (gaps[0], gaps[gaps.len() / 2], gaps[gaps.len() - 1]);
            assert!(
                (median - w.interval_s).abs() <= w.interval_s * 0.15,
                "{what}: PID {:#x} section {key:?}: median gap {median:.3} s, want {} s ({} gaps)",
                w.pid,
                w.interval_s,
                gaps.len()
            );
            assert!(
                min >= w.interval_s * 0.5 && max <= w.interval_s * 1.5,
                "{what}: PID {:#x} section {key:?}: gaps {min:.3}..{max:.3} s, want {} s: {:.3?}",
                w.pid,
                w.interval_s,
                in_order
            );
        }
    }
}

/// The versions the long sections of `pid` carried, in order of appearance, per table id.
fn versions(data: &[u8], pid: u16, table_id: u8) -> Vec<u8> {
    let mut seen: Vec<u8> = Vec::new();
    for f in sections(data, pid)
        .iter()
        .filter(|f| f.table_id() == table_id)
    {
        if seen.last() != Some(&f.version()) {
            seen.push(f.version());
        }
    }
    seen
}

fn assert_continuity(cap: &Capture, what: &str) {
    let problems = tsp_continuity(&cap.path());
    assert!(problems.is_empty(), "{what}: continuity: {problems:#?}");
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// The TOT of a capture: the clock of the server in it, moving on between repetitions, with
/// the same offsets in every repetition.
fn check_tot(data: &[u8], pid: u16, what: &str) {
    let tots: Vec<Found> = sections(data, pid)
        .into_iter()
        .filter(|f| f.table_id() == 0x73)
        .collect();
    let time_of = |f: &Found| {
        // MJD (16 bits) and BCD time (24 bits) at offset 3.
        let mjd = i64::from(u16::from_be_bytes([f.bytes[3], f.bytes[4]]));
        let bcd = |b: u8| i64::from(b >> 4) * 10 + i64::from(b & 0xF);
        (mjd - 40_587) * 86_400 + bcd(f.bytes[5]) * 3600 + bcd(f.bytes[6]) * 60 + bcd(f.bytes[7])
    };
    let first = time_of(tots.first().expect("a TOT"));
    let last = time_of(tots.last().unwrap());
    assert!(
        last > first,
        "{what}: the TOT time does not move: {first} .. {last}"
    );
    assert!(
        (now() - 120..=now() + 5).contains(&last),
        "{what}: the TOT time {last} is not the clock of the server ({})",
        now()
    );
    // The same offsets in every repetition.
    for f in &tots {
        let end = f.bytes.len() - 4;
        assert_eq!(
            f.bytes[8..end],
            tots[0].bytes[8..end],
            "{what}: the TOT changed"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Stream
// ---------------------------------------------------------------------------------------------

fn stream_tables(sdt_name: &str) -> Value {
    json!([
        { "name": "SDT", "mode": "replace", "interval_ms": 250, "table": {
            "type": "sdt", "transport_stream_id": 1, "original_network_id": 8720,
            "services": [{ "service_id": 1, "eit_present_following": false, "descriptors": [
                { "type": "service", "service_type": 1,
                  "service_provider_name": "E2E Provider", "service_name": sdt_name }] }] } },
        { "name": "NIT", "interval_ms": 500, "table": {
            "type": "nit", "network_id": 8720,
            "descriptors": [{ "type": "network_name", "network_name": "E2E Net" }],
            "transport_streams": [{ "transport_stream_id": 1, "original_network_id": 8720, "descriptors": [
                { "type": "service_list", "services": [{ "service_id": 1, "service_type": 1 }] },
                { "type": "cable_delivery_system", "frequency": 378_000_000, "fec_outer": 2,
                  "modulation": 5, "symbol_rate": 6_900_000, "fec_inner": 15 }] }] } },
        { "name": "TOT", "mode": "replace", "interval_ms": 500, "table": {
            "type": "tot", "descriptors": [{ "type": "local_time_offset", "regions": [
                { "country_code": "NLD", "local_time_offset": 60,
                  "time_of_change": "2027-03-28 01:00:00", "next_time_offset": 120 },
                { "country_code": "BRA", "country_region_id": 2, "local_time_offset": -180,
                  "time_of_change": "2027-03-28 01:00:00", "next_time_offset": -180 }] }] } },
        { "name": "Private", "pid": 768, "interval_ms": 250, "table": {
            "type": "generic_long", "table_id": 128, "table_id_extension": 7,
            "sections": ["010203", "04"] } },
        { "name": "Raw", "pid": 769, "interval_ms": 500,
          "hex": ["81f00d0001c10000aabbccdd00000000"] }
    ])
}

fn stream_config(port: u16, sdt_name: &str) -> Value {
    json!([{
        "id": "s1",
        "inputs": [file_input("h264_aac_spts.ts")],
        "processing": { "psi": { "mode": "regenerate", "tdt": "drop", "custom_tables": stream_tables(sdt_name) } },
        "outputs": [{ "type": "udp", "id": "udp", "address": "127.0.0.1", "port": port }]
    }])
}

const STREAM_PIDS: [u16; 5] = [0x10, 0x11, 0x14, 768, 769];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_custom_tables_are_valid_for_tsduck_and_follow_a_live_change() {
    require_tool!("tsp");
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(stream_config(rx.port, "E2E Custom One"));

    // Phase 1: the configured tables, as TSDuck decodes them.
    let one = rx.wait(usize::MAX, PHASE).await;
    g.assert_alive();
    rx.assert_no_receiver_loss("stream");
    let mark = one.data.len();
    let tsp = tsp_tables(&one.path(), &STREAM_PIDS);
    tsp.assert_clean("stream");
    let sdt = tsp.table("SDT");
    assert_has(&sdt, "actual=\"true\"", "SDT");
    assert_has(&sdt, "transport_stream_id=\"0x0001\"", "SDT");
    assert_has(&sdt, "original_network_id=\"0x2210\"", "SDT");
    assert_has(&sdt, "service_name=\"E2E Custom One\"", "SDT");
    assert_has(&sdt, "service_provider_name=\"E2E Provider\"", "SDT");
    let nit = tsp.table("NIT");
    assert_has(&nit, "network_id=\"0x2210\"", "NIT");
    assert_has(&nit, "network_name=\"E2E Net\"", "NIT");
    assert_has(&nit, "frequency=\"378,000,000\"", "NIT");
    assert_has(&nit, "service_id=\"0x0001\"", "NIT");
    let tot = tsp.table("TOT");
    assert_has(&tot, "country_code=\"NLD\"", "TOT");
    assert_has(&tot, "local_time_offset=\"60\"", "TOT");
    assert_has(&tot, "next_time_offset=\"120\"", "TOT");
    assert_has(&tot, "country_code=\"BRA\"", "TOT");
    assert_has(&tot, "country_region_id=\"2\"", "TOT");
    assert_has(&tot, "local_time_offset=\"-180\"", "TOT");
    let compact = tsp.compact();
    assert_has(&compact, "table_id=\"0x80\"", "private table");
    assert_has(&compact, "table_id_ext=\"0x0007\"", "private table");
    assert_has(
        &compact,
        "<section> 01 02 03 </section>",
        "private section 0",
    );
    assert_has(&compact, "<section> 04 </section>", "private section 1");
    assert_has(&compact, "table_id=\"0x81\"", "raw table");
    assert_has(&compact, "<section> AA BB CC DD </section>", "raw section");
    // The generated SDT is gone: nothing else claims the name of the service.
    assert!(!compact.contains("Service01"), "{compact}");

    // The wire: CRC, repetition, the clock in the TOT, continuity.
    let clock = Clock::new(&one.data);
    check_wire(
        &one.data,
        &clock,
        &[
            Wire {
                pid: 0x11,
                table_id: 0x42,
                interval_s: 0.25,
            },
            Wire {
                pid: 0x10,
                table_id: 0x40,
                interval_s: 0.5,
            },
            Wire {
                pid: 0x14,
                table_id: 0x73,
                interval_s: 0.5,
            },
            Wire {
                pid: 768,
                table_id: 0x80,
                interval_s: 0.25,
            },
            Wire {
                pid: 769,
                table_id: 0x81,
                interval_s: 0.5,
            },
        ],
        "stream",
    );
    check_tot(&one.data, 0x14, "stream");
    assert_continuity(&one, "stream");

    // Phase 2: change the service name live. Only the SDT gets a new version.
    g.rewrite_streams(stream_config(rx.port, "E2E Custom Two"));
    tokio::time::sleep(PHASE).await;
    g.assert_alive();
    let all = rx.wait(mark, Duration::from_secs(1)).await;
    let tsp = tsp_tables(&all.path(), &STREAM_PIDS);
    tsp.assert_clean("stream after the change");
    let vs = versions(&all.data, 0x11, 0x42);
    assert_eq!(
        vs.len(),
        2,
        "SDT versions over the change: {vs:?}\n{}",
        g.log()
    );
    assert_eq!(
        vs[1],
        (vs[0] + 1) % 32,
        "the SDT version moves by one: {vs:?}"
    );
    let last_sdt = sections(&all.data, 0x11)
        .into_iter()
        .rfind(|f| f.table_id() == 0x42)
        .unwrap();
    assert!(
        String::from_utf8_lossy(&last_sdt.bytes).contains("E2E Custom Two"),
        "the last SDT carries the new name"
    );
    for (pid, table_id) in [(0x10u16, 0x40u8), (768, 0x80), (769, 0x81)] {
        assert_eq!(
            versions(&all.data, pid, table_id).len(),
            1,
            "PID {pid:#x}: an unchanged table keeps its version"
        );
    }
    assert_continuity(&all, "stream after the change");
    rx.assert_no_receiver_loss("stream after the change");
}

// ---------------------------------------------------------------------------------------------
// Multiplex
// ---------------------------------------------------------------------------------------------

fn mux_tables(network_name: &str) -> Value {
    json!([
        { "name": "NIT", "mode": "replace", "interval_ms": 500, "table": {
            "type": "nit", "network_id": 8720,
            "descriptors": [{ "type": "network_name", "network_name": network_name }],
            "transport_streams": [{ "transport_stream_id": 1001, "original_network_id": 8720, "descriptors": [
                { "type": "service_list", "services": [{ "service_id": 101, "service_type": 1 }] },
                { "type": "cable_delivery_system", "frequency": 378_000_000, "fec_outer": 2,
                  "modulation": 5, "symbol_rate": 6_900_000, "fec_inner": 15 }] }] } },
        { "name": "BAT", "interval_ms": 1000, "table": {
            "type": "bat", "bouquet_id": 5,
            "descriptors": [{ "type": "bouquet_name", "bouquet_name": "E2E Bouquet" }],
            "transport_streams": [{ "transport_stream_id": 1001, "original_network_id": 8720, "descriptors": [
                { "type": "service_list", "services": [{ "service_id": 101, "service_type": 1 }] }] }] } },
        { "name": "SDT other", "interval_ms": 1000, "table": {
            "type": "sdt", "actual": false, "transport_stream_id": 2002, "original_network_id": 8720,
            "services": [{ "service_id": 201, "descriptors": [
                { "type": "service", "service_type": 1,
                  "service_provider_name": "Other", "service_name": "Elsewhere" }] }] } },
        { "name": "TOT", "mode": "replace", "interval_ms": 500, "table": {
            "type": "tot", "descriptors": [{ "type": "local_time_offset", "regions": [
                { "country_code": "NLD", "local_time_offset": 60,
                  "time_of_change": "2027-03-28 01:00:00", "next_time_offset": 120 },
                { "country_code": "GBR", "local_time_offset": 0,
                  "time_of_change": "2027-03-28 01:00:00", "next_time_offset": 60 }] }] } },
        { "name": "Private", "pid": 768, "interval_ms": 250, "table": {
            "type": "generic_long", "table_id": 128, "table_id_extension": 7,
            "sections": ["010203", "04"] } },
        { "name": "Raw", "pid": 769, "interval_ms": 500,
          "hex": ["81f00d0001c10000aabbccdd00000000"] }
    ])
}

fn mux_config(port: u16, network_name: &str) -> Value {
    json!([{
        "id": "mux1", "name": "E2E mux", "tsid": 1001, "onid": 8720,
        "network_id": 8720, "network_name": "Generated Net", "provider": "Gammity",
        "bitrate_kbps": 4000,
        "services": [{ "stream": "s1", "service_id": 101, "lcn": 1, "name": "Mux One" }],
        "custom_tables": mux_tables(network_name),
        "outputs": [{ "id": "udp", "type": "udp", "address": "127.0.0.1", "port": port }]
    }])
}

const MUX_PIDS: [u16; 6] = [0x10, 0x11, 0x14, 768, 769, 0];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multiplex_custom_tables_are_valid_for_tsduck_and_follow_a_live_change() {
    require_tool!("tsp");
    let rx = UdpCapture::start().await;
    let streams = json!([{ "id": "s1", "inputs": [file_input("h264_aac_spts.ts")] }]);
    let mut g = Gammity::start_with(
        streams,
        StartOptions {
            extra: Some(json!({ "multiplexes": mux_config(rx.port, "E2E Mux Net") })),
            ..StartOptions::default()
        },
    );

    let one = rx.wait(usize::MAX, PHASE).await;
    g.assert_alive();
    rx.assert_no_receiver_loss("mux");
    let mark = one.data.len();
    let tsp = tsp_tables(&one.path(), &MUX_PIDS);
    tsp.assert_clean("mux");
    let nit = tsp.table("NIT");
    assert_has(&nit, "network_name=\"E2E Mux Net\"", "NIT");
    assert_has(&nit, "transport_stream_id=\"0x03E9\"", "NIT");
    assert_has(&nit, "frequency=\"378,000,000\"", "NIT");
    let bat = tsp.table("BAT");
    assert_has(&bat, "bouquet_id=\"0x0005\"", "BAT");
    assert_has(&bat, "bouquet_name=\"E2E Bouquet\"", "BAT");
    assert_has(&bat, "service_id=\"0x0065\"", "BAT");
    let compact = tsp.compact();
    assert_has(&compact, "actual=\"false\"", "SDT other");
    assert_has(&compact, "service_name=\"Elsewhere\"", "SDT other");
    assert_has(&compact, "service_name=\"Mux One\"", "SDT actual");
    let tot = tsp.table("TOT");
    assert_has(&tot, "country_code=\"NLD\"", "TOT");
    assert_has(&tot, "country_code=\"GBR\"", "TOT");
    assert_has(&tot, "next_time_offset=\"60\"", "TOT");
    assert_has(
        &compact,
        "<section> 01 02 03 </section>",
        "private section 0",
    );
    assert_has(&compact, "<section> 04 </section>", "private section 1");
    assert_has(&compact, "<section> AA BB CC DD </section>", "raw section");
    assert!(!compact.contains("Generated Net"), "{compact}");

    let clock = Clock::new(&one.data);
    check_wire(
        &one.data,
        &clock,
        &[
            Wire {
                pid: 0x10,
                table_id: 0x40,
                interval_s: 0.5,
            },
            Wire {
                pid: 0x11,
                table_id: 0x4A,
                interval_s: 1.0,
            },
            Wire {
                pid: 0x11,
                table_id: 0x46,
                interval_s: 1.0,
            },
            Wire {
                pid: 0x14,
                table_id: 0x73,
                interval_s: 0.5,
            },
            Wire {
                pid: 768,
                table_id: 0x80,
                interval_s: 0.25,
            },
            Wire {
                pid: 769,
                table_id: 0x81,
                interval_s: 0.5,
            },
        ],
        "mux",
    );
    check_tot(&one.data, 0x14, "mux");
    assert_continuity(&one, "mux");

    // Live change: the network name moves the version of the NIT and of nothing else.
    g.rewrite_section("multiplexes", mux_config(rx.port, "E2E Mux Net 2"));
    tokio::time::sleep(PHASE).await;
    g.assert_alive();
    let all = rx.wait(mark, Duration::from_secs(1)).await;
    let tsp = tsp_tables(&all.path(), &MUX_PIDS);
    tsp.assert_clean("mux after the change");
    let vs = versions(&all.data, 0x10, 0x40);
    assert_eq!(
        vs.len(),
        2,
        "NIT versions over the change: {vs:?}\n{}",
        g.log()
    );
    assert_eq!(
        vs[1],
        (vs[0] + 1) % 32,
        "the NIT version moves by one: {vs:?}"
    );
    let last_nit = sections(&all.data, 0x10)
        .into_iter()
        .rfind(|f| f.table_id() == 0x40)
        .unwrap();
    assert!(String::from_utf8_lossy(&last_nit.bytes).contains("E2E Mux Net 2"));
    for (pid, table_id) in [(0x11u16, 0x4Au8), (0x11, 0x46), (768, 0x80), (769, 0x81)] {
        assert_eq!(
            versions(&all.data, pid, table_id).len(),
            1,
            "PID {pid:#x} table {table_id:#x}: an unchanged table keeps its version"
        );
    }
    assert_continuity(&all, "mux after the change");
}

// ---------------------------------------------------------------------------------------------
// The checks must be able to fail
// ---------------------------------------------------------------------------------------------

/// A capture with one flipped CRC byte must make TSDuck complain, or the clean verdicts above
/// mean nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tsduck_check_notices_a_broken_crc() {
    require_tool!("tsp");
    let rx = UdpCapture::start().await;
    let mut g = Gammity::start(stream_config(rx.port, "E2E Custom One"));
    let cap = rx.wait(usize::MAX, Duration::from_secs(4)).await;
    g.assert_alive();
    let mut data = cap.data;
    let packets = data.as_chunks::<TS_PACKET_SIZE>().0.len();
    // One payload byte of the last private table damaged: its CRC no longer fits.
    let at = (0..packets)
        .rev()
        .find(|i| {
            let p = TsPacket::new(data[i * 188..(i + 1) * 188].try_into().unwrap());
            p.pid() == 768 && p.pusi()
        })
        .expect("a private table packet");
    // 4 header bytes, the pointer field, the 8 bytes of the section header.
    data[at * 188 + 13] ^= 0xFF;
    let broken = Capture::from_bytes(data);
    let tsp = tsp_tables(&broken.path(), &STREAM_PIDS);
    let log = tsp.log.to_ascii_lowercase();
    assert!(
        log.contains("invalid") || log.contains("crc"),
        "TSDuck did not notice a damaged section:\n{}",
        tsp.log
    );
}
