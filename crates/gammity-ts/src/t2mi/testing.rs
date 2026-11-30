//! Test support: a T2-MI **encapsulator** that builds an outer TS from a known inner TS.
//!
//! No T2-MI feed or modulator hardware is needed to test the decapsulator: [`encapsulate`]
//! turns an inner transport stream into BBFRAMEs (normal or high efficiency mode, with or
//! without ISSY and null packet deletion, with a configurable data field size so that user
//! packets split across frames), wraps them in T2-MI packets and maps these onto an outer TS PID
//! with other PIDs interleaved.
//!
//! This is test and fixture code (also used by the integration tests of other crates and by the
//! `t2mi_tool` example for the TSDuck cross-check); it is written from the same reading of the
//! specification as the decoder, so a round trip proves self-consistency, not conformance:
//! fixtures built here are **untested on real feeds**. Allocation and speed do not matter here.

use super::{
    BBHEADER_LEN, ISSY_LEN, PACKET_TYPE_BASEBAND, SYNCD_NONE, T2MI_HEADER_LEN, UPL_TS_BITS, crc8,
};
use crate::crc::crc32_mpeg2;
use crate::packet::{PID_NULL, SYNC_BYTE, TS_PACKET_SIZE};

/// Data field format of a PLP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Normal mode: 188-byte user packets, the sync byte holds the CRC-8 of the previous one.
    Normal,
    /// High efficiency mode: the sync byte is dropped.
    HighEfficiency,
}

/// How one PLP is encapsulated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpConfig {
    /// PLP id placed in the T2-MI baseband frame packets.
    pub plp: u8,
    /// Normal or high efficiency mode.
    pub mode: Mode,
    /// Null packet deletion: null packets after a user packet become a `DNP` count.
    pub npd: bool,
    /// Append a 3-byte ISSY field to every user packet.
    pub issyi: bool,
    /// Data field capacity of every baseband frame in bytes. Records are cut at this size, so
    /// a value that is no multiple of the record size makes user packets split across frames.
    pub data_field_bytes: usize,
}

impl PlpConfig {
    /// A PLP in normal mode, no ISSY, no null packet deletion, 1000-byte data fields.
    #[must_use]
    pub fn new(plp: u8) -> Self {
        Self {
            plp,
            mode: Mode::Normal,
            npd: false,
            issyi: false,
            data_field_bytes: 1000,
        }
    }

    /// Sets the mode.
    #[must_use]
    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Sets null packet deletion.
    #[must_use]
    pub fn npd(mut self, npd: bool) -> Self {
        self.npd = npd;
        self
    }

    /// Sets the ISSY flag.
    #[must_use]
    pub fn issyi(mut self, issyi: bool) -> Self {
        self.issyi = issyi;
        self
    }

    /// Sets the data field capacity in bytes (at least 1).
    #[must_use]
    pub fn data_field_bytes(mut self, bytes: usize) -> Self {
        self.data_field_bytes = bytes.max(1);
        self
    }
}

/// One PLP with the inner TS it carries.
#[derive(Debug, Clone)]
pub struct PlpInput {
    /// How the PLP is encapsulated.
    pub config: PlpConfig,
    /// Inner TS: whole 188-byte packets.
    pub inner: Vec<u8>,
}

/// How the T2-MI packets are mapped onto the outer TS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OuterOptions {
    /// PID of the T2-MI stream.
    pub pid: u16,
    /// Other PIDs that get a packet after every `other_every` T2-MI packets of the outer PID.
    pub other_pids: Vec<u16>,
    /// Interleave period; 0 disables the other PIDs.
    pub other_every: usize,
    /// Start every T2-MI packet in a fresh TS packet (rest stuffed with `0xFF`) instead of
    /// packing several into one TS packet. TSDuck 3.45 does not accept the stuffing, so the
    /// cross-check uses the packed form; the decoder handles both.
    pub align: bool,
    /// Insert an L1-current packet before every round of baseband frames (a skipped type).
    pub aux_packets: bool,
}

impl OuterOptions {
    /// T2-MI on `pid`, two other PIDs interleaved, packed (continuous, no stuffing), with
    /// auxiliary packets.
    #[must_use]
    pub fn new(pid: u16) -> Self {
        Self {
            pid,
            other_pids: vec![0x0000, 0x0100],
            other_every: 5,
            align: false,
            aux_packets: true,
        }
    }
}

/// Builds the T2-MI packets of a stream: keeps the `packet_count`, superframe and frame counters.
#[derive(Debug)]
pub struct T2miBuilder {
    count: u8,
    /// Value of `superframe_idx` (4 bits) of the packets built next.
    pub superframe: u8,
    frame_idx: [u8; 256],
}

impl Default for T2miBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl T2miBuilder {
    /// A builder starting at `packet_count` 0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            count: 0,
            superframe: 0,
            frame_idx: [0; 256],
        }
    }

    /// Sets the `packet_count` of the next packet.
    pub fn set_count(&mut self, count: u8) {
        self.count = count;
    }

    /// Builds one T2-MI packet whose payload length is `payload_bits` (at most `8 * len`; the
    /// payload is padded to whole bytes).
    pub fn packet(&mut self, packet_type: u8, payload: &[u8], payload_bits: u16) -> Vec<u8> {
        let mut out = Vec::with_capacity(T2MI_HEADER_LEN + payload.len() + 4);
        out.push(packet_type);
        out.push(self.count);
        out.push((self.superframe & 0x0F) << 4);
        out.push(0);
        out.extend_from_slice(&payload_bits.to_be_bytes());
        out.extend_from_slice(payload);
        let crc = crc32_mpeg2(&out);
        out.extend_from_slice(&crc.to_be_bytes());
        self.count = self.count.wrapping_add(1);
        out
    }

    /// Builds a baseband frame packet for `plp` around one BBFRAME.
    pub fn baseband_packet(&mut self, plp: u8, bbframe: &[u8]) -> Vec<u8> {
        let frame_idx = &mut self.frame_idx[usize::from(plp)];
        let mut payload = Vec::with_capacity(3 + bbframe.len());
        payload.push(*frame_idx);
        payload.push(plp);
        payload.push(0x80); // intl_frame_start = 1, reserved = 0
        payload.extend_from_slice(bbframe);
        *frame_idx = frame_idx.wrapping_add(1);
        let bits = u16::try_from(payload.len() * 8).unwrap_or(u16::MAX);
        self.packet(PACKET_TYPE_BASEBAND, &payload, bits)
    }
}

fn is_canonical_null(packet: &[u8]) -> bool {
    packet[..4] == [SYNC_BYTE, 0x1F, 0xFF, 0x10] && packet[4..].iter().all(|&b| b == 0xFF)
}

/// Turns `inner` into the byte stream of user packet records and the start offset of each.
fn records(config: &PlpConfig, inner: &[u8]) -> (Vec<u8>, Vec<usize>) {
    let mut stream = Vec::new();
    let mut starts = Vec::new();
    let mut prev_crc = 0u8;
    let mut issy = 0u32;
    // The record under construction and its DNP counter.
    let mut open: Option<Vec<u8>> = None;
    let mut dnp = 0u8;

    let finish = |stream: &mut Vec<u8>, starts: &mut Vec<usize>, record: Vec<u8>, dnp: u8| {
        starts.push(stream.len());
        stream.extend_from_slice(&record);
        if config.npd {
            stream.push(dnp);
        }
    };

    for packet in inner.as_chunks::<TS_PACKET_SIZE>().0 {
        let null = u16::from(packet[1] & 0x1F) << 8 | u16::from(packet[2]) == PID_NULL;
        if config.npd && null && is_canonical_null(packet) && open.is_some() && dnp < u8::MAX {
            dnp += 1;
            continue;
        }
        if let Some(record) = open.take() {
            finish(&mut stream, &mut starts, record, dnp);
            dnp = 0;
        }
        let mut record = Vec::with_capacity(192);
        match config.mode {
            Mode::Normal => {
                record.push(prev_crc);
                prev_crc = crc8(&packet[1..]);
            }
            Mode::HighEfficiency => {}
        }
        record.extend_from_slice(&packet[1..]);
        if config.issyi {
            let bytes = issy.to_be_bytes();
            record.extend_from_slice(&bytes[4 - ISSY_LEN..]);
            issy = issy.wrapping_add(1);
        }
        open = Some(record);
    }
    if let Some(record) = open.take() {
        finish(&mut stream, &mut starts, record, dnp);
    }
    (stream, starts)
}

/// Builds the BBFRAMEs (BBHEADER, data field, zero padding to a fixed size) for one PLP.
///
/// The data field capacity is capped at 8000 bytes so that the T2-MI length field fits.
#[must_use]
pub fn bb_frames(config: &PlpConfig, inner: &[u8]) -> Vec<Vec<u8>> {
    let capacity = config.data_field_bytes.clamp(1, 8000);
    let (stream, starts) = records(config, inner);
    let mut frames = Vec::new();
    for (index, chunk) in stream.chunks(capacity).enumerate() {
        let from = index * capacity;
        let to = from + chunk.len();
        let syncd = starts
            .iter()
            .find(|&&s| s >= from && s < to)
            .map_or(SYNCD_NONE, |&s| ((s - from) * 8) as u16);
        let mut frame = Vec::with_capacity(BBHEADER_LEN + capacity);
        let matype1 = 0xC0 // TS
            | 0x20 // single input stream
            | 0x10 // constant coding and modulation
            | if config.issyi { 0x08 } else { 0 }
            | if config.npd { 0x04 } else { 0 };
        frame.extend_from_slice(&[matype1, 0]);
        frame.extend_from_slice(&UPL_TS_BITS.to_be_bytes());
        frame.extend_from_slice(&((chunk.len() * 8) as u16).to_be_bytes());
        frame.push(SYNC_BYTE);
        frame.extend_from_slice(&syncd.to_be_bytes());
        let mode_bit = u8::from(config.mode == Mode::HighEfficiency);
        frame.push(crc8(&frame) ^ mode_bit);
        frame.extend_from_slice(chunk);
        frame.resize(BBHEADER_LEN + capacity, 0);
        frames.push(frame);
    }
    frames
}

/// Writes outer TS packets, interleaving the other PIDs.
struct OuterWriter<'a> {
    options: &'a OuterOptions,
    out: Vec<u8>,
    cc: u8,
    other_cc: Vec<u8>,
    other_next: usize,
    emitted: usize,
}

impl OuterWriter<'_> {
    /// Emits one TS packet of the T2-MI PID (`payload` is padded with `0xFF` to 184 bytes),
    /// preceded by a packet of another PID when it is that PID's turn.
    fn emit(&mut self, pusi: bool, mut payload: Vec<u8>) {
        let options = self.options;
        if options.other_every > 0
            && !options.other_pids.is_empty()
            && self.emitted > 0
            && self.emitted.is_multiple_of(options.other_every)
        {
            let slot = self.other_next % options.other_pids.len();
            self.other_next += 1;
            let pid = options.other_pids[slot];
            self.out.extend_from_slice(&[
                SYNC_BYTE,
                (pid >> 8) as u8 & 0x1F,
                pid as u8,
                0x10 | self.other_cc[slot],
            ]);
            self.other_cc[slot] = (self.other_cc[slot] + 1) & 0x0F;
            self.out
                .resize(self.out.len() + TS_PACKET_SIZE - 4, (pid & 0xFF) as u8);
        }
        payload.resize(TS_PACKET_SIZE - 4, 0xFF);
        self.out.extend_from_slice(&[
            SYNC_BYTE,
            (u8::from(pusi) << 6) | ((options.pid >> 8) as u8 & 0x1F),
            options.pid as u8,
            0x10 | self.cc,
        ]);
        self.cc = (self.cc + 1) & 0x0F;
        self.out.extend_from_slice(&payload);
        self.emitted += 1;
    }
}

/// Maps whole T2-MI packets onto the outer TS PID (pointer field handling, other PIDs).
///
/// Packed mode (`options.align == false`): the T2-MI packets form one continuous byte stream
/// without stuffing; a TS packet gets the start indicator and a pointer when a T2-MI packet
/// starts in its first 183 payload bytes (a start in the very last byte stays unmarked; the
/// decoder follows the length fields). Only the end of the stream is padded with `0xFF`.
///
/// Aligned mode: every T2-MI packet starts in a fresh TS packet with `pointer_field` 0 and the
/// rest of its last TS packet is stuffed with `0xFF`. The decoder accepts that; TSDuck 3.45 does
/// not (it stops after the first stuffed packet), so the cross-check uses packed mode.
#[must_use]
pub fn map_to_ts(packets: &[Vec<u8>], options: &OuterOptions) -> Vec<u8> {
    let mut writer = OuterWriter {
        options,
        out: Vec::new(),
        cc: 0,
        other_cc: vec![0; options.other_pids.len()],
        other_next: 0,
        emitted: 0,
    };
    if options.align {
        for packet in packets {
            let (head, rest) = packet.split_at(packet.len().min(183));
            let mut payload = vec![0u8];
            payload.extend_from_slice(head);
            writer.emit(true, payload);
            for chunk in rest.chunks(184) {
                writer.emit(false, chunk.to_vec());
            }
        }
        return writer.out;
    }

    let stream: Vec<u8> = packets.concat();
    let mut starts = Vec::with_capacity(packets.len());
    let mut offset = 0;
    for packet in packets {
        starts.push(offset);
        offset += packet.len();
    }
    let mut pos = 0;
    while pos < stream.len() {
        let first = starts.iter().find(|&&s| s >= pos && s < pos + 183);
        if let Some(&start) = first {
            let end = (pos + 183).min(stream.len());
            let mut payload = vec![(start - pos) as u8];
            payload.extend_from_slice(&stream[pos..end]);
            writer.emit(true, payload);
            pos = end;
        } else {
            let end = (pos + 184).min(stream.len());
            writer.emit(false, stream[pos..end].to_vec());
            pos = end;
        }
    }
    writer.out
}

/// Encapsulates one or more PLPs into an outer TS.
///
/// The baseband frames of the PLPs are interleaved round-robin (one frame per PLP per round); each
/// round starts with an L1-current packet when `options.aux_packets` is set, and four rounds make
/// one superframe. Returns the outer TS.
#[must_use]
pub fn encapsulate(plps: &[PlpInput], options: &OuterOptions) -> Vec<u8> {
    let frames: Vec<Vec<Vec<u8>>> = plps
        .iter()
        .map(|plp| bb_frames(&plp.config, &plp.inner))
        .collect();
    let rounds = frames.iter().map(Vec::len).max().unwrap_or(0);
    let mut builder = T2miBuilder::new();
    let mut packets = Vec::new();
    for round in 0..rounds {
        builder.superframe = ((round / 4) & 0x0F) as u8;
        if options.aux_packets {
            // An L1-current-like packet with a bit length that is no multiple of 8.
            packets.push(builder.packet(0x01, &[0xA5, 0x5A, 0x80], 17));
        }
        for (plp, plp_frames) in plps.iter().zip(&frames) {
            if let Some(frame) = plp_frames.get(round) {
                packets.push(builder.baseband_packet(plp.config.plp, frame));
            }
        }
    }
    map_to_ts(&packets, options)
}

/// A deterministic inner TS of `packets` packets: three payload PIDs with correct continuity
/// counters and pseudo-random payloads, null packets sprinkled in (two at the very start, runs,
/// three at the end and, for long streams, a burst of 300), so that null packet deletion has
/// something to remove.
#[must_use]
pub fn inner_stream(packets: usize, seed: u64) -> Vec<u8> {
    const PIDS: [u16; 3] = [0x0100, 0x0101, 0x0200];
    let mut state = seed | 1;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut cc = [0u8; 3];
    let mut out = Vec::with_capacity(packets * TS_PACKET_SIZE);
    let burst = if packets > 800 { 400..700 } else { 0..0 };
    for i in 0..packets {
        let null = i < 2 || i + 3 >= packets || burst.contains(&i) || next() % 6 == 0;
        if null {
            out.extend_from_slice(&[SYNC_BYTE, 0x1F, 0xFF, 0x10]);
            out.resize(out.len() + TS_PACKET_SIZE - 4, 0xFF);
            continue;
        }
        let slot = (next() % 3) as usize;
        let pid = PIDS[slot];
        out.extend_from_slice(&[SYNC_BYTE, (pid >> 8) as u8, pid as u8, 0x10 | cc[slot]]);
        cc[slot] = (cc[slot] + 1) & 0x0F;
        for _ in 0..(TS_PACKET_SIZE - 4) / 8 {
            out.extend_from_slice(&next().to_be_bytes());
        }
        out.extend_from_slice(&next().to_be_bytes()[..(TS_PACKET_SIZE - 4) % 8]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outer_ts_is_aligned_and_carries_pusi() {
        let inner = inner_stream(40, 3);
        let plp = PlpInput {
            config: PlpConfig::new(0),
            inner,
        };
        let outer = encapsulate(&[plp], &OuterOptions::new(0x1000));
        assert_eq!(outer.len() % TS_PACKET_SIZE, 0);
        assert!(
            outer
                .as_chunks::<TS_PACKET_SIZE>()
                .0
                .iter()
                .all(|p| p[0] == SYNC_BYTE)
        );
        assert!(
            outer
                .as_chunks::<TS_PACKET_SIZE>()
                .0
                .iter()
                .any(|p| p[1] & 0x5F == 0x50 && p[2] == 0)
        );
    }

    #[test]
    fn inner_stream_has_valid_shape() {
        let inner = inner_stream(1000, 9);
        assert_eq!(inner.len(), 1000 * TS_PACKET_SIZE);
        assert!(
            inner
                .as_chunks::<TS_PACKET_SIZE>()
                .0
                .iter()
                .all(|p| p[0] == SYNC_BYTE)
        );
        assert!(
            inner
                .as_chunks::<TS_PACKET_SIZE>()
                .0
                .iter()
                .any(|p| p[1] == 0x1F)
        );
    }
}
