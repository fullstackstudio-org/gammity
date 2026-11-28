//! Helpers to make transport stream fixtures in code, for tests of this crate and of the
//! crates built on it (the fake backend replays what these produce).

use gammity_ts::Pcr;

/// Size of a transport stream packet.
pub const PACKET_SIZE: usize = 188;

/// What [`build_ts`] generates.
#[derive(Debug, Clone)]
pub struct TsSpec {
    /// The PIDs, visited round-robin: packet `k` has PID `pids[k % pids.len()]`.
    pub pids: Vec<u16>,
    /// The number of packets.
    pub packets: usize,
    /// The bitrate the PCRs describe, in bits per second.
    pub bitrate_bps: u64,
    /// The PID that carries the PCR (adaptation-field-only packets with a PCR); `None` for no
    /// PCR at all.
    pub pcr_pid: Option<u16>,
}

impl TsSpec {
    /// A spec with the PCR on the first PID.
    #[must_use]
    pub fn new(pids: &[u16], packets: usize, bitrate_bps: u64) -> Self {
        Self {
            pids: pids.to_vec(),
            packets,
            bitrate_bps,
            pcr_pid: pids.first().copied(),
        }
    }
}

/// Generates a transport stream.
///
/// Payload packets of a PID have a continuity counter that counts per PID and a payload filled
/// with the low byte of the PID. The PCR PID only carries adaptation fields, with the PCR of
/// the packet's position at the stated bitrate. An empty `pids` list gives an empty stream.
#[must_use]
pub fn build_ts(spec: &TsSpec) -> Vec<u8> {
    if spec.pids.is_empty() || spec.bitrate_bps == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(spec.packets * PACKET_SIZE);
    let mut counters = vec![0u8; spec.pids.len()];
    for k in 0..spec.packets {
        let slot = k % spec.pids.len();
        let pid = spec.pids[slot];
        let mut packet = [0xFFu8; PACKET_SIZE];
        packet[0] = 0x47;
        packet[1] = u8::try_from((pid >> 8) & 0x1F).unwrap_or(0);
        packet[2] = u8::try_from(pid & 0xFF).unwrap_or(0);
        if spec.pcr_pid == Some(pid) {
            // Adaptation field only: length 183, flags with the PCR flag, the PCR, stuffing.
            packet[3] = 0x20;
            packet[4] = 183;
            packet[5] = 0x10;
            let bits = (k as u128) * (PACKET_SIZE as u128) * 8;
            let ticks = bits * 27_000_000 / u128::from(spec.bitrate_bps);
            let pcr = Pcr::from_27mhz(u64::try_from(ticks).unwrap_or(0));
            packet[6..12].copy_from_slice(&pcr.to_bytes());
        } else {
            packet[3] = 0x10 | (counters[slot] & 0x0F);
            counters[slot] = counters[slot].wrapping_add(1);
            let fill = u8::try_from(pid & 0xFF).unwrap_or(0);
            packet[4..].fill(fill);
        }
        out.extend_from_slice(&packet);
    }
    out
}

/// The PID of every packet in `data` (which must be packet aligned).
#[must_use]
pub fn pids_of(data: &[u8]) -> Vec<u16> {
    data.as_chunks::<PACKET_SIZE>()
        .0
        .iter()
        .map(|p| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]))
        .collect()
}

/// One program of a [`MptsSpec`].
#[derive(Debug, Clone)]
pub struct ProgramSpec {
    /// `program_number`.
    pub pnr: u16,
    /// The PMT PID.
    pub pmt_pid: u16,
    /// The PCR PID (default: the first stream, `0x1FFF` without streams).
    pub pcr_pid: u16,
    /// The PMT version.
    pub version: u8,
    /// The elementary streams as (`stream_type`, PID).
    pub streams: Vec<(u8, u16)>,
    /// The service name in the SDT.
    pub name: String,
    /// CA descriptors in the PMT as (CA system id, ECM PID).
    pub ecm: Vec<(u16, u16)>,
    /// The provider name in the SDT (default `Test`).
    pub provider: String,
    /// The `service_type` in the SDT (default 0x01, digital television).
    pub service_type: u8,
    /// The `free_CA_mode` in the SDT (default false).
    pub free_ca_mode: bool,
}

impl ProgramSpec {
    /// A program named `Service <pnr>`, PCR on the first stream, version 0, no CA.
    #[must_use]
    pub fn new(pnr: u16, pmt_pid: u16, streams: &[(u8, u16)]) -> Self {
        Self {
            pnr,
            pmt_pid,
            pcr_pid: streams.first().map_or(0x1FFF, |s| s.1),
            version: 0,
            streams: streams.to_vec(),
            name: format!("Service {pnr}"),
            ecm: Vec::new(),
            provider: "Test".to_owned(),
            service_type: 0x01,
            free_ca_mode: false,
        }
    }
}

/// A multi-program transport stream for [`build_mpts`].
#[derive(Debug, Clone)]
pub struct MptsSpec {
    /// `transport_stream_id` (default 1).
    pub tsid: u16,
    /// `original_network_id` (default 1).
    pub onid: u16,
    /// The programs.
    pub programs: Vec<ProgramSpec>,
    /// CA descriptors of the CAT as (CA system id, EMM PID); no CAT when empty.
    pub emm: Vec<(u16, u16)>,
    /// Elementary stream packets after the first PSI block (default 0: PSI only).
    pub packets: usize,
    /// A PSI block (PAT, CAT, PMTs, SDT) after every this many stream packets (default 100).
    pub psi_every: usize,
    /// The bitrate the PCRs describe (default 2 Mbit/s).
    pub bitrate_bps: u64,
    /// Whether to send the PMTs (default true).
    pub with_pmts: bool,
    /// Whether to send the SDT (default true).
    pub with_sdt: bool,
    /// More sections sent with every PSI block, as (PID, section): a NIT, an EIT, ...
    pub extra: Vec<(u16, Vec<u8>)>,
}

impl MptsSpec {
    /// A spec with the defaults above.
    #[must_use]
    pub fn new(programs: Vec<ProgramSpec>) -> Self {
        Self {
            tsid: 1,
            onid: 1,
            programs,
            emm: Vec::new(),
            packets: 0,
            psi_every: 100,
            bitrate_bps: 2_000_000,
            with_pmts: true,
            with_sdt: true,
            extra: Vec::new(),
        }
    }
}

/// Builds the sections of the PSI block of `spec`: `(PID, section)` in sending order.
///
/// # Panics
///
/// When a table does not fit its sections (a spec too large for a test fixture).
#[must_use]
pub fn psi_sections(spec: &MptsSpec) -> Vec<(u16, Vec<u8>)> {
    use gammity_ts::{
        Cat, KnownDescriptor, Pat, PatEntry, Pmt, Sdt, SdtService,
        descriptor::{CaDescriptor, ServiceDescriptor},
        psi::pmt::PmtStream,
        text::Charset,
    };
    let ca = |system: u16, pid: u16| {
        KnownDescriptor::Ca(CaDescriptor {
            ca_system_id: system,
            ca_pid: pid,
            private_data: Vec::new(),
        })
        .to_descriptor()
        .expect("CA descriptor")
    };
    let mut out = Vec::new();
    let pat = Pat::new(
        spec.tsid,
        0,
        spec.programs
            .iter()
            .map(|p| PatEntry {
                program_number: p.pnr,
                pid: p.pmt_pid,
            })
            .collect(),
    );
    for s in pat.to_sections().expect("PAT") {
        out.push((0x0000, s));
    }
    if !spec.emm.is_empty() {
        let cat = Cat::new(0, spec.emm.iter().map(|(s, p)| ca(*s, *p)).collect());
        for s in cat.to_sections().expect("CAT") {
            out.push((0x0001, s));
        }
    }
    if spec.with_pmts {
        for p in &spec.programs {
            let pmt = Pmt {
                program_number: p.pnr,
                version: p.version,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: p.pcr_pid,
                program_descriptors: p.ecm.iter().map(|(s, e)| ca(*s, *e)).collect(),
                streams: p
                    .streams
                    .iter()
                    .map(|(stream_type, pid)| PmtStream {
                        stream_type: *stream_type,
                        pid: *pid,
                        descriptors: Vec::new(),
                    })
                    .collect(),
            };
            out.push((p.pmt_pid, pmt.to_section().expect("PMT")));
        }
    }
    if spec.with_sdt {
        let sdt = Sdt {
            actual: true,
            transport_stream_id: spec.tsid,
            original_network_id: spec.onid,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            services: spec
                .programs
                .iter()
                .map(|p| SdtService {
                    service_id: p.pnr,
                    eit_schedule: false,
                    eit_present_following: false,
                    running_status: 4,
                    free_ca_mode: p.free_ca_mode,
                    descriptors: vec![
                        KnownDescriptor::Service(ServiceDescriptor::new(
                            p.service_type,
                            &p.provider,
                            &p.name,
                            Charset::Utf8,
                        ))
                        .to_descriptor()
                        .expect("service descriptor"),
                    ],
                })
                .collect(),
        };
        for s in sdt.to_sections().expect("SDT") {
            out.push((0x0011, s));
        }
    }
    out.extend(spec.extra.iter().cloned());
    out
}

/// Generates a multi-program transport stream: a PSI block, then the elementary stream
/// packets of all programs round-robin with a PSI block every [`MptsSpec::psi_every`]
/// packets. Every PID has a continuous continuity counter; every 20th packet of a PCR PID
/// carries a PCR for its position at [`MptsSpec::bitrate_bps`].
///
/// # Panics
///
/// See [`psi_sections`].
#[must_use]
pub fn build_mpts(spec: &MptsSpec) -> Vec<u8> {
    use std::collections::HashMap;

    use gammity_ts::SectionPacketizer;

    let psi = psi_sections(spec);
    let mut cc: HashMap<u16, u8> = HashMap::new();
    let mut out = Vec::new();
    let emit_psi = |out: &mut Vec<u8>, cc: &mut HashMap<u16, u8>| {
        for (pid, section) in &psi {
            let packetizer = SectionPacketizer::new(*pid).expect("PID");
            let next = packetizer.packetize(section, cc.get(pid).copied().unwrap_or(0), out);
            cc.insert(*pid, next);
        }
    };
    emit_psi(&mut out, &mut cc);
    let es: Vec<(u16, bool)> = spec
        .programs
        .iter()
        .flat_map(|p| {
            p.streams
                .iter()
                .map(move |(_, pid)| (*pid, *pid == p.pcr_pid))
        })
        .collect();
    if es.is_empty() {
        return out;
    }
    let mut sent: HashMap<u16, usize> = HashMap::new();
    for k in 0..spec.packets {
        if k > 0 && spec.psi_every > 0 && k % spec.psi_every == 0 {
            emit_psi(&mut out, &mut cc);
        }
        let (pid, is_pcr) = es[k % es.len()];
        let counter = cc.entry(pid).or_insert(0);
        let n = sent.entry(pid).or_insert(0);
        let mut packet = [0xFFu8; PACKET_SIZE];
        packet[0] = 0x47;
        packet[1] = u8::try_from((pid >> 8) & 0x1F).unwrap_or(0);
        packet[2] = u8::try_from(pid & 0xFF).unwrap_or(0);
        let fill = u8::try_from(pid & 0xFF).unwrap_or(0);
        if is_pcr && (*n).is_multiple_of(20) {
            // Adaptation field with a PCR, then payload.
            packet[3] = 0x30 | (*counter & 0x0F);
            packet[4] = 7;
            packet[5] = 0x10;
            let position = (out.len() / PACKET_SIZE) as u128;
            let ticks = position * (PACKET_SIZE as u128) * 8 * 27_000_000
                / u128::from(spec.bitrate_bps.max(1));
            let pcr = Pcr::from_27mhz(u64::try_from(ticks).unwrap_or(0));
            packet[6..12].copy_from_slice(&pcr.to_bytes());
            packet[12..].fill(fill);
        } else {
            packet[3] = 0x10 | (*counter & 0x0F);
            packet[4..].fill(fill);
        }
        *counter = (*counter + 1) & 0x0F;
        *n += 1;
        out.extend_from_slice(&packet);
    }
    out
}

/// The continuity errors of `pid` in `data`: payload packets whose counter is not the
/// previous one plus one (duplicates count too).
#[must_use]
pub fn cc_errors(data: &[u8], pid: u16) -> usize {
    let mut last: Option<u8> = None;
    let mut errors = 0;
    for p in data.as_chunks::<PACKET_SIZE>().0 {
        let packet_pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if packet_pid != pid || p[3] & 0x10 == 0 {
            continue;
        }
        let cc = p[3] & 0x0F;
        if let Some(prev) = last
            && cc != (prev + 1) & 0x0F
        {
            errors += 1;
        }
        last = Some(cc);
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpts_streams_have_continuous_counters_and_psi() {
        let mut spec = MptsSpec::new(vec![
            ProgramSpec::new(101, 0x100, &[(0x1B, 0x101), (0x0F, 0x102)]),
            ProgramSpec::new(102, 0x200, &[(0x1B, 0x201)]),
        ]);
        spec.packets = 1000;
        let ts = build_mpts(&spec);
        assert_eq!(ts.len() % PACKET_SIZE, 0);
        let pids = pids_of(&ts);
        for pid in [0x000, 0x011, 0x100, 0x200, 0x101, 0x102, 0x201] {
            assert!(pids.contains(&pid), "{pid:#x}");
            assert_eq!(cc_errors(&ts, pid), 0, "{pid:#x}");
        }
        let pcr = ts
            .as_chunks::<PACKET_SIZE>()
            .0
            .iter()
            .filter_map(|p| gammity_ts::TsPacket::from_slice(p)?.pcr())
            .count();
        assert!(pcr > 10);
    }

    #[test]
    fn built_streams_are_aligned_and_round_robin() {
        let ts = build_ts(&TsSpec::new(&[0x100, 0x101, 0x102], 9, 8_000_000));
        assert_eq!(ts.len(), 9 * PACKET_SIZE);
        assert!(ts.as_chunks::<PACKET_SIZE>().0.iter().all(|p| p[0] == 0x47));
        assert_eq!(
            pids_of(&ts),
            [
                0x100, 0x101, 0x102, 0x100, 0x101, 0x102, 0x100, 0x101, 0x102
            ]
        );
    }

    #[test]
    fn pcr_follows_the_bitrate() {
        let ts = build_ts(&TsSpec::new(&[0x100, 0x101], 11, 8_000_000));
        let p = gammity_ts::TsPacket::from_slice(&ts[10 * PACKET_SIZE..11 * PACKET_SIZE]).unwrap();
        // Packet 10: 10 * 188 * 8 bits at 8 Mbit/s = 1.88 ms = 50760 ticks of 27 MHz.
        assert_eq!(p.pcr().unwrap().to_27mhz(), 50_760);
    }

    #[test]
    fn continuity_counters_count_per_pid() {
        let ts = build_ts(&TsSpec::new(&[0x100, 0x101, 0x102], 12, 8_000_000));
        let ccs: Vec<u8> = ts
            .as_chunks::<PACKET_SIZE>()
            .0
            .iter()
            .filter(|p| p[2] == 0x01)
            .map(|p| p[3] & 0x0F)
            .collect();
        assert_eq!(ccs, [0, 1, 2, 3]);
    }

    #[test]
    fn empty_specs_give_empty_streams() {
        assert!(build_ts(&TsSpec::new(&[], 10, 1)).is_empty());
        assert!(build_ts(&TsSpec::new(&[1], 10, 0)).is_empty());
    }
}
