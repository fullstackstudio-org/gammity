//! AV1 of a rendition in the AOM transport stream format (restores what ffmpeg's MPEG-TS
//! muxer does not write).
//!
//! ffmpeg 8 writes an AV1 stream into MPEG-TS as plain private data: stream type `0x06` with
//! no `AV01` registration descriptor and no AV1 video descriptor, `stream_id` `0xE0`, and the
//! temporal units in the low-overhead format of section 5 of the AV1 specification (OBUs with
//! `obu_size`, temporal delimiters included). The AOM specification "Carriage of AV1 in
//! MPEG-2 TS", which gammity follows everywhere else ([`gammity_ts::av1`]), wants the
//! registration and the video descriptor in the PMT, `stream_id` `0xBD`, and the start-code
//! format. Without them gammity's own consumers (the RTMP output, the HLS and DASH packagers,
//! the keyframe scanner) do not see the rendition's video as AV1.
//!
//! [`Av1Restorer`] sits between ffmpeg's output and the rendition's bus, in front of the
//! restart mark. It is created only for a rendition whose video is encoded as AV1, and the
//! video is the first elementary stream of the rendition's PMT (the command builder maps it
//! first):
//!
//! - The PMT is rewritten: the first stream gets the `AV01` registration and, once a
//!   sequence header has been seen, the AV1 video descriptor (profile, level, tier, bit depth,
//!   chroma). The CRC is recomputed; the version is the one ffmpeg wrote and is bumped when the
//!   rewritten content changes (once, when the sequence header becomes known).
//! - Each PES packet of the video PID is collected until the next one starts, converted
//!   (`stream_id` `0xBD` with the PES length set whenever it fits, temporal delimiters left
//!   out, the start-code format with emulation prevention) and written again with a continuity counter of its own. PCRs on the PID are
//!   not delayed with it: each one goes out at once in an adaptation-only packet. The video
//!   therefore leaves one frame later than ffmpeg wrote it.
//!
//! A stream that is already in the AOM format (a newer ffmpeg) or that is not private data
//! passes untouched, as does everything else.

use std::collections::HashMap;

use gammity_ts::av1::{self, SequenceHeader};
use gammity_ts::descriptor::{Descriptor, tag};
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE, TsPacket};
use gammity_ts::pes::{PesHeader, encode_timestamp};
use gammity_ts::psi::pat::Pat;
use gammity_ts::psi::pmt::{Pmt, stream_type};
use gammity_ts::section::SectionAssembler;

use crate::scte35::{MAX_PMT_PACKETS, PmtPid, fall_back, section_version, write_section};

/// A temporal unit larger than this is not one (a 4K key frame at a high bitrate stays far
/// below it).
const MAX_PES_BYTES: usize = 16 * 1024 * 1024;

/// What happens to the packets of the video PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The PMT has not named it yet: its packets are held back.
    Unknown,
    /// Section 5 OBUs in private data: converted.
    Convert,
    /// Already AOM AV1, or not private data: passes untouched.
    Pass,
}

/// The video PID.
#[derive(Debug)]
struct Video {
    pid: u16,
    mode: Mode,
    /// Continuity counter of the next packet written.
    cc: u8,
    /// Counter of the last input packet.
    last_cc: Option<u8>,
    /// The PES packet being collected.
    buf: Vec<u8>,
    active: bool,
    /// The newest sequence header.
    seq: Option<SequenceHeader>,
}

/// Rewrites the PMT and the video packets of one AV1 rendition (see the module docs).
#[derive(Debug)]
pub(crate) struct Av1Restorer {
    pat: SectionAssembler,
    pmts: HashMap<u16, PmtPid>,
    video: Option<Video>,
    /// Temporal units converted.
    units: u64,
}

impl Av1Restorer {
    /// A restorer for a rendition whose video is AV1; `None` for any other.
    pub(crate) fn new(av1: bool) -> Option<Self> {
        av1.then(|| Self {
            pat: SectionAssembler::new(),
            pmts: HashMap::new(),
            video: None,
            units: 0,
        })
    }

    /// The number of temporal units converted so far.
    #[cfg(test)]
    pub(crate) fn units(&self) -> u64 {
        self.units
    }

    /// Passes whole packets through and appends the result to `out`. Bytes that are not a
    /// whole packet at the end are not looked at (the caller aligns the stream).
    pub(crate) fn process(&mut self, data: &[u8], out: &mut Vec<u8>) {
        for raw in data.chunks(TS_PACKET_SIZE) {
            let Some(packet) = TsPacket::from_slice(raw).filter(TsPacket::has_sync) else {
                out.extend_from_slice(raw);
                continue;
            };
            let pid = packet.pid();
            if pid == 0 {
                let pmts = &mut self.pmts;
                self.pat.push(&packet, |section| {
                    if let Ok(pat) = Pat::parse(section) {
                        for e in pat.programs() {
                            pmts.entry(e.pid).or_default();
                        }
                    }
                });
                out.extend_from_slice(raw);
            } else if self.pmts.contains_key(&pid) {
                self.pmt_packet(pid, &packet, raw, out);
            } else if self.video.as_ref().is_some_and(|v| v.pid == pid) {
                self.video_packet(&packet, raw, out);
            } else {
                out.extend_from_slice(raw);
            }
        }
    }

    fn pmt_packet(&mut self, pid: u16, packet: &TsPacket<'_>, raw: &[u8], out: &mut Vec<u8>) {
        let Some(state) = self.pmts.get_mut(&pid) else {
            return;
        };
        if packet.pusi() && !state.held.is_empty() && !state.owned {
            out.append(&mut state.held);
        }
        if !state.owned {
            state.held.extend_from_slice(raw);
        }
        let mut done: Vec<Vec<u8>> = Vec::new();
        state
            .asm
            .push(packet, |section| done.push(section.to_vec()));
        if done.is_empty() {
            if state.owned {
                return;
            }
            if state.held.len() > MAX_PMT_PACKETS * TS_PACKET_SIZE {
                out.append(&mut state.held);
            }
            return;
        }
        let held = std::mem::take(&mut state.held);
        for section in done {
            self.rewrite_pmt(pid, &section, &held, out);
        }
    }

    /// Writes the PMT `section` with the AV1 descriptors on its first stream, or the packets
    /// `held` as they came when there is nothing to change.
    fn rewrite_pmt(&mut self, pid: u16, section: &[u8], held: &[u8], out: &mut Vec<u8>) {
        let Some(state) = self.pmts.get_mut(&pid) else {
            return;
        };
        let Some(mut pmt) = Pmt::parse(section).ok() else {
            fall_back(pid, section, held, state, out);
            return;
        };
        let Some(first) = pmt.streams.first_mut() else {
            fall_back(pid, section, held, state, out);
            return;
        };
        let mode = if first.is_av1() || first.stream_type != stream_type::PRIVATE_PES {
            Mode::Pass
        } else {
            Mode::Convert
        };
        let video = self.video.get_or_insert(Video {
            pid: first.pid,
            mode: Mode::Unknown,
            cc: 0,
            last_cc: None,
            buf: Vec::new(),
            active: false,
            seq: None,
        });
        if video.pid != first.pid || video.mode != mode {
            *video = Video {
                pid: first.pid,
                mode,
                cc: video.cc,
                last_cc: None,
                buf: Vec::new(),
                active: false,
                seq: video.seq,
            };
        }
        if mode == Mode::Pass {
            fall_back(pid, section, held, state, out);
            return;
        }
        first.descriptors.push(Descriptor {
            tag: tag::REGISTRATION,
            data: av1::REGISTRATION.to_vec(),
        });
        if let Some(seq) = &video.seq {
            first.descriptors.push(Descriptor {
                tag: av1::VIDEO_DESCRIPTOR_TAG,
                data: seq.ts_descriptor().to_vec(),
            });
        }
        // The version follows the content: ffmpeg repeats one PMT with one version.
        pmt.version = 0;
        let Ok(key) = pmt.to_section() else {
            fall_back(pid, section, held, state, out);
            return;
        };
        if state.last.as_deref() != Some(&key) {
            state.version = match state.last {
                None => section_version(section),
                Some(_) => (state.version + 1) & 0x1F,
            };
            state.last = Some(key);
        }
        pmt.version = state.version;
        match pmt.to_section() {
            Ok(rewritten) => {
                state.owned = true;
                write_section(pid, &rewritten, &mut state.cc, out);
            }
            Err(_) => fall_back(pid, section, held, state, out),
        }
    }

    fn video_packet(&mut self, packet: &TsPacket<'_>, raw: &[u8], out: &mut Vec<u8>) {
        let Some(video) = self.video.as_mut() else {
            return;
        };
        match video.mode {
            Mode::Unknown => return,
            Mode::Pass => {
                out.extend_from_slice(raw);
                return;
            }
            Mode::Convert => {}
        }
        // The clock goes on at once, ahead of the frame it came with.
        if let Some(af) = packet.adaptation_field()
            && let Some(pcr) = af.pcr()
        {
            write_pcr_packet(
                video.pid,
                video.cc.wrapping_sub(1) & 0x0F,
                pcr.to_bytes(),
                af.discontinuity(),
                out,
            );
        }
        if packet.tei() || packet.is_scrambled() {
            video.active = false;
            video.buf.clear();
            return;
        }
        let Some(payload) = packet.payload() else {
            return;
        };
        let cc = packet.cc();
        if !packet.pusi() {
            if video.last_cc == Some(cc) {
                return; // a duplicate
            }
            if video.last_cc.is_some_and(|l| cc != (l + 1) & 0x0F) {
                video.active = false;
                video.buf.clear();
            }
        }
        video.last_cc = Some(cc);
        if packet.pusi() {
            if video.active && convert(video, out) {
                self.units += 1;
            }
            video.buf.clear();
            video.active = true;
        }
        if !video.active {
            return;
        }
        video.buf.extend_from_slice(payload);
        if video.buf.len() > MAX_PES_BYTES {
            video.buf.clear();
            video.active = false;
        }
    }
}

/// Converts the PES packet in `video.buf` and writes it; returns whether a temporal unit was
/// written. A new sequence header is kept for the AV1 video descriptor of the next PMT (a
/// changed descriptor changes the PMT's content, so its version is bumped there).
fn convert(video: &mut Video, out: &mut Vec<u8>) -> bool {
    let Ok(header) = PesHeader::parse(&video.buf) else {
        return false;
    };
    let end = match header.payload_length() {
        Some(n) => (header.payload_offset + n).min(video.buf.len()),
        None => video.buf.len(),
    };
    let Some(payload) = video.buf.get(header.payload_offset..end) else {
        return false;
    };
    let mut es = Vec::with_capacity(payload.len() + payload.len() / 64 + 16);
    if av1::is_start_code_format(payload) {
        es.extend_from_slice(payload);
    } else {
        let Some(obus) = av1::parse_obus(payload) else {
            return false;
        };
        if let Some((_, seq)) = av1::find_sequence_header(&obus) {
            video.seq = Some(seq);
        }
        let kept: Vec<av1::Obu<'_>> = obus
            .into_iter()
            .filter(|o| o.obu_type != av1::OBU_TEMPORAL_DELIMITER)
            .collect();
        if kept.is_empty() {
            return false;
        }
        av1::to_start_code(&kept, &mut es);
    }
    let mut pes = Vec::with_capacity(es.len() + 19);
    pes.extend_from_slice(&[0x00, 0x00, 0x01, av1::STREAM_ID, 0x00, 0x00]);
    let pts = header.pts;
    let dts = header.dts.filter(|d| Some(*d) != pts);
    // '10', data_alignment_indicator.
    pes.push(0x84);
    match (pts, dts) {
        (Some(pts), Some(dts)) => {
            pes.extend_from_slice(&[0xC0, 10]);
            pes.extend_from_slice(&encode_timestamp(0x3, pts));
            pes.extend_from_slice(&encode_timestamp(0x1, dts));
        }
        (Some(pts), None) => {
            pes.extend_from_slice(&[0x80, 5]);
            pes.extend_from_slice(&encode_timestamp(0x2, pts));
        }
        _ => pes.extend_from_slice(&[0x00, 0]),
    }
    pes.extend_from_slice(&es);
    // private_stream_1 may not use the unbounded length: it is set whenever it fits (as
    // gammity's own muxer does).
    if let Ok(len) = u16::try_from(pes.len() - 6) {
        pes[4..6].copy_from_slice(&len.to_be_bytes());
    }
    write_pes(video.pid, &pes, &mut video.cc, out);
    true
}

/// Writes `pes` as packets on `pid`: the first with `payload_unit_start_indicator`, the last
/// padded with adaptation field stuffing.
fn write_pes(pid: u16, pes: &[u8], cc: &mut u8, out: &mut Vec<u8>) {
    let mut rest = pes;
    let mut first = true;
    while !rest.is_empty() {
        let take = rest.len().min(TS_PACKET_SIZE - 4);
        let start = out.len();
        let stuffing = TS_PACKET_SIZE - 4 - take;
        out.extend_from_slice(&[
            SYNC_BYTE,
            (if first { 0x40 } else { 0x00 }) | ((pid >> 8) as u8 & 0x1F),
            pid as u8,
            (if stuffing > 0 { 0x30 } else { 0x10 }) | (*cc & 0x0F),
        ]);
        if stuffing > 0 {
            out.push((stuffing - 1) as u8);
            if stuffing > 1 {
                out.push(0x00);
                out.resize(start + 4 + stuffing, 0xFF);
            }
        }
        out.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
        *cc = (*cc + 1) & 0x0F;
        first = false;
    }
}

/// An adaptation-only packet with a PCR (the counter of the last payload packet: an
/// adaptation-only packet does not advance it).
fn write_pcr_packet(pid: u16, cc: u8, pcr: [u8; 6], discontinuity: bool, out: &mut Vec<u8>) {
    let start = out.len();
    out.extend_from_slice(&[
        SYNC_BYTE,
        (pid >> 8) as u8 & 0x1F,
        pid as u8,
        0x20 | (cc & 0x0F),
        183,
        0x10 | if discontinuity { 0x80 } else { 0x00 },
    ]);
    out.extend_from_slice(&pcr);
    out.resize(start + TS_PACKET_SIZE, 0xFF);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_ts::psi::pat::PatEntry;
    use gammity_ts::psi::pmt::PmtStream;
    use gammity_ts::section::SectionPacketizer;

    const PMT_PID: u16 = 0x1000;
    const VIDEO_PID: u16 = 0x100;

    /// The sequence header ffmpeg's libsvtav1 writes for 160x90 main profile 8-bit 4:2:0.
    const SEQ: [u8; 13] = [
        0x0a, 0x0b, 0x02, 0x00, 0x00, 0x05, 0x1d, 0xa7, 0xec, 0x80, 0x5f, 0x00, 0x08,
    ];

    /// PAT and PMT with continuity counter `cc`.
    fn psi(cc: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: PMT_PID,
            }],
        )
        .to_section()
        .unwrap();
        SectionPacketizer::new(0)
            .unwrap()
            .packetize(&pat, cc, &mut out);
        let pmt = Pmt {
            program_number: 1,
            version: 3,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: VIDEO_PID,
            program_descriptors: Vec::new(),
            streams: vec![
                PmtStream {
                    stream_type: stream_type::PRIVATE_PES,
                    pid: VIDEO_PID,
                    descriptors: Vec::new(),
                },
                PmtStream {
                    stream_type: 0x0F,
                    pid: 0x101,
                    descriptors: Vec::new(),
                },
            ],
        }
        .to_section()
        .unwrap();
        SectionPacketizer::new(PMT_PID)
            .unwrap()
            .packetize(&pmt, cc, &mut out);
        out
    }

    /// A temporal unit as ffmpeg 8 writes it: temporal delimiter, (sequence header), frame.
    fn unit(key: bool, size: usize) -> Vec<u8> {
        let mut tu = vec![0x12, 0x00];
        if key {
            tu.extend_from_slice(&SEQ);
        }
        let mut frame = vec![if key { 0x10 } else { 0x30 }];
        // Bytes that need emulation prevention in the start-code format.
        frame.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x00, 0x00]);
        frame.resize(size, 0x5A);
        av1::write_obu(&[av1::OBU_FRAME << 3], &frame, &mut tu);
        tu
    }

    /// ffmpeg's packets of one PES (stream_id 0xE0, length 0, PTS and DTS) with a PCR on the
    /// first packet.
    fn ffmpeg_pes(tu: &[u8], pts: u64, dts: u64, cc: &mut u8, pcr: Option<u64>) -> Vec<u8> {
        let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0xC0, 10];
        pes.extend_from_slice(&encode_timestamp(3, pts));
        pes.extend_from_slice(&encode_timestamp(1, dts));
        pes.extend_from_slice(tu);
        let mut out = Vec::new();
        let mut rest = &pes[..];
        let mut first = true;
        while !rest.is_empty() {
            // The adaptation field content (flags and PCR) of this packet, if any.
            let content: Vec<u8> = match pcr.filter(|_| first) {
                Some(pcr) => {
                    let base = pcr / 300;
                    vec![
                        0x10,
                        (base >> 25) as u8,
                        (base >> 17) as u8,
                        (base >> 9) as u8,
                        (base >> 1) as u8,
                        ((base & 1) << 7) as u8 | 0x7E,
                        0,
                    ]
                }
                None => Vec::new(),
            };
            let max = if content.is_empty() {
                184
            } else {
                184 - 1 - content.len()
            };
            let n = rest.len().min(max);
            let mut p = vec![SYNC_BYTE, if first { 0x41 } else { 0x01 }, 0x00];
            if content.is_empty() && n == 184 {
                p.push(0x10 | (*cc & 0x0F));
            } else {
                p.push(0x30 | (*cc & 0x0F));
                let af_total = 184 - n;
                p.push((af_total - 1) as u8);
                if af_total > 1 {
                    if content.is_empty() {
                        p.push(0x00);
                    } else {
                        p.extend_from_slice(&content);
                    }
                    p.resize(4 + af_total, 0xFF);
                }
            }
            p.extend_from_slice(&rest[..n]);
            assert_eq!(p.len(), TS_PACKET_SIZE);
            out.extend_from_slice(&p);
            rest = &rest[n..];
            *cc = (*cc + 1) & 0x0F;
            first = false;
        }
        out
    }

    fn pmts(data: &[u8]) -> Vec<Pmt> {
        let mut asm = SectionAssembler::new();
        let mut out = Vec::new();
        for raw in data.chunks(TS_PACKET_SIZE) {
            let p = TsPacket::from_slice(raw).unwrap();
            if p.pid() == PMT_PID {
                asm.push(&p, |s| out.push(Pmt::parse(s).unwrap()));
            }
        }
        out
    }

    /// The PES packets of the video PID, reassembled.
    fn video_pes(data: &[u8]) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = Vec::new();
        let mut cc: Option<u8> = None;
        for raw in data.chunks(TS_PACKET_SIZE) {
            let p = TsPacket::from_slice(raw).unwrap();
            if p.pid() != VIDEO_PID {
                continue;
            }
            let Some(payload) = p.payload() else {
                continue;
            };
            if let Some(last) = cc {
                assert_eq!(p.cc(), (last + 1) & 0x0F, "continuity");
            }
            cc = Some(p.cc());
            if p.pusi() {
                out.push(payload.to_vec());
            } else {
                out.last_mut().unwrap().extend_from_slice(payload);
            }
        }
        out
    }

    #[test]
    fn ffmpeg_av1_becomes_aom_av1() {
        let mut r = Av1Restorer::new(true).unwrap();
        let mut input = psi(0);
        let mut cc = 0;
        input.extend(ffmpeg_pes(
            &unit(true, 900),
            93_600,
            90_000,
            &mut cc,
            Some(27_000_000),
        ));
        input.extend(psi(1));
        input.extend(ffmpeg_pes(&unit(false, 300), 97_200, 93_600, &mut cc, None));
        // The key frame is converted (and its sequence header known) from here on.
        input.extend(psi(2));
        input.extend(ffmpeg_pes(&unit(false, 10), 100_800, 97_200, &mut cc, None));
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert_eq!(out.len() % TS_PACKET_SIZE, 0);
        // The last unit waits for the next PES start.
        assert_eq!(r.units(), 2);

        let pmts = pmts(&out);
        // Before the sequence header: the registration only; after it, the video descriptor
        // too and a new version.
        let first = &pmts[0];
        assert!(first.streams[0].is_av1());
        assert_eq!(first.streams[0].descriptors.len(), 1);
        assert_eq!(first.version, 3);
        let last = pmts.last().unwrap();
        let d = &last.streams[0].descriptors;
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].tag, av1::VIDEO_DESCRIPTOR_TAG);
        assert_eq!(d[1].data[0], 0x81);
        assert_eq!(last.version, 4);
        assert_eq!(last.streams[1].stream_type, 0x0F);

        let pes = video_pes(&out);
        assert_eq!(pes.len(), 2);
        for (i, p) in pes.iter().enumerate() {
            let h = PesHeader::parse(p).unwrap();
            assert_eq!(p[3], av1::STREAM_ID);
            assert_eq!(h.pts, Some(93_600 + 3600 * i as u64));
            assert_eq!(h.dts, Some(90_000 + 3600 * i as u64));
            let es = &p[h.payload_offset..];
            assert!(av1::is_start_code_format(es));
            let mut back = Vec::new();
            assert!(av1::from_start_code(es, &mut back));
            let obus = av1::parse_obus(&back).unwrap();
            assert!(
                obus.iter()
                    .all(|o| o.obu_type != av1::OBU_TEMPORAL_DELIMITER)
            );
            assert_eq!(av1::is_key_frame(&obus, false), i == 0);
            assert_eq!(
                obus.iter().any(|o| o.obu_type == av1::OBU_SEQUENCE_HEADER),
                i == 0
            );
        }

        // The PCR went out on its own, ahead of the converted frame.
        let pcr_packets: Vec<&[u8]> = out
            .chunks(TS_PACKET_SIZE)
            .filter(|raw| {
                let p = TsPacket::from_slice(raw).unwrap();
                p.pid() == VIDEO_PID && p.adaptation_field().and_then(|af| af.pcr()).is_some()
            })
            .collect();
        assert_eq!(pcr_packets.len(), 1);
        let p = TsPacket::from_slice(pcr_packets[0]).unwrap();
        assert!(p.payload().is_none_or(<[u8]>::is_empty));
        assert_eq!(
            p.adaptation_field().unwrap().pcr().unwrap().to_27mhz(),
            27_000_000
        );

        // The keyframe scanner reads the result.
        let mut scanner = gammity_ts::KeyframeScanner::new(gammity_ts::VideoCodec::Av1);
        let frames: Vec<bool> = out
            .chunks(TS_PACKET_SIZE)
            .map(|raw| TsPacket::from_slice(raw).unwrap())
            .filter(|p| p.pid() == VIDEO_PID)
            .filter_map(|p| scanner.push(&p))
            .map(|f| f.keyframe)
            .collect();
        assert_eq!(frames, [true, false]);
    }

    #[test]
    fn aom_av1_and_other_renditions_pass_untouched() {
        assert!(Av1Restorer::new(false).is_none());
        // A PMT that already has the registration: nothing changes.
        let mut r = Av1Restorer::new(true).unwrap();
        let mut input = Vec::new();
        let pat = Pat::new(
            1,
            0,
            vec![PatEntry {
                program_number: 1,
                pid: PMT_PID,
            }],
        )
        .to_section()
        .unwrap();
        SectionPacketizer::new(0)
            .unwrap()
            .packetize(&pat, 0, &mut input);
        let pmt = Pmt {
            program_number: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            pcr_pid: VIDEO_PID,
            program_descriptors: Vec::new(),
            streams: vec![PmtStream {
                stream_type: stream_type::PRIVATE_PES,
                pid: VIDEO_PID,
                descriptors: gammity_ts::es_mux::EsCodec::Av1 {
                    descriptor: [0x81, 0, 0x0C, 0xC0],
                }
                .descriptors(),
            }],
        }
        .to_section()
        .unwrap();
        SectionPacketizer::new(PMT_PID)
            .unwrap()
            .packetize(&pmt, 0, &mut input);
        let mut cc = 0;
        input.extend(ffmpeg_pes(&[0, 0, 1, 0x0A], 1, 1, &mut cc, None));
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert_eq!(out, input);
    }
}
