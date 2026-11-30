//! T2-MI decapsulation: DVB-T2 Modulator Interface packets in, the inner transport stream out.
//!
//! A T2-MI feed (ETSI TS 102 773) carries the baseband frames of a DVB-T2 multiplex inside an
//! ordinary transport stream: the T2-MI packets are mapped into the payload of one PID of the
//! "outer" TS. [`T2miDecap`] reassembles those packets, selects one PLP and rebuilds the "inner"
//! TS that was fed into that PLP's input processing (EN 302 755, clause 5.1).
//!
//! Layers, from the wire up:
//!
//! 1. Outer TS packets on the T2-MI PID carry a byte stream of T2-MI packets, delimited with a
//!    `pointer_field` like PSI sections (a TS packet with `payload_unit_start_indicator` starts
//!    with the number of bytes that still belong to the previous T2-MI packet). Trailing `0xFF`
//!    bytes are stuffing.
//! 2. A T2-MI packet is a 6-byte header (`packet_type`, `packet_count`, `superframe_idx`, a
//!    reserved field and `payload_len` in **bits**), the payload and a CRC-32/MPEG-2 over both.
//!    `packet_count` increments by one for every T2-MI packet, whatever its type.
//! 3. A baseband-frame packet (type `0x00`) has a 3-byte prefix (`frame_idx`, `plp_id`,
//!    `intl_frame_start` plus reserved bits) followed by the BBFRAME: a 10-byte BBHEADER, the
//!    data field (`DFL` bits) and padding.
//! 4. The data field holds fixed-size user packet (UP) records back to back; a record can be
//!    split over two frames and `SYNCD` gives the distance in bits to the first record start.
//!
//! Two data field formats exist, told apart by the BBHEADER CRC-8 (it is XORed with the mode):
//!
//! - **Normal mode** (mode 0): every UP has 188 bytes with the sync byte replaced by the CRC-8 of
//!   the previous UP's 187 following bytes. The decoder restores `0x47` and verifies the CRC-8
//!   (a mismatch is only counted, the packet is still emitted: the T2-MI CRC-32 already
//!   protected the data).
//! - **High efficiency mode** (mode 1): the sync byte is dropped, each UP has 187 bytes.
//!
//! With `ISSYI` set every UP record is followed by a 3-byte ISSY field, and with `NPD` (null
//! packet deletion) by one `DNP` byte (the number of null packets that were removed after this
//! UP); the decoder strips ISSY and re-inserts the deleted null packets.
//!
//! Implemented from ETSI TS 102 773 and ETSI EN 302 755. The width of the ISSY field (3 bytes,
//! [`ISSY_LEN`]) and the exact CRC-8 chaining across deleted null packets follow the author's
//! reading of the specification: **untested on real feeds** (no T2-MI source was available);
//! the synthetic fixtures of [`testing`] only prove self-consistency, see
//! `scripts/t2mi-crosscheck.sh` for the comparison against TSDuck.
//!
//! The module is pure (no I/O), never panics on arbitrary bytes and, once warmed up, does not
//! allocate per packet: all buffers are reused.

use crate::crc::crc32_mpeg2;
use crate::packet::{PID_NULL, SYNC_BYTE, TS_PACKET_SIZE};

pub mod testing;

/// Size of the fixed T2-MI packet header in bytes.
pub const T2MI_HEADER_LEN: usize = 6;
/// Size of the T2-MI packet CRC-32 in bytes.
pub const T2MI_CRC_LEN: usize = 4;
/// Size of the BBHEADER in bytes.
pub const BBHEADER_LEN: usize = 10;
/// Size of the fixed prefix of a baseband-frame T2-MI payload (`frame_idx`, `plp_id`, flags).
pub const BBFRAME_PREFIX_LEN: usize = 3;
/// Width of the ISSY field that follows each user packet when `ISSYI` is set.
pub const ISSY_LEN: usize = 3;
/// `packet_type` of a baseband frame.
pub const PACKET_TYPE_BASEBAND: u8 = 0x00;
/// `UPL` value (in bits) of a transport stream user packet.
pub const UPL_TS_BITS: u16 = 188 * 8;
/// `SYNCD` value meaning "no user packet starts in this data field".
pub const SYNCD_NONE: u16 = 0xFFFF;

/// Largest possible T2-MI packet (16-bit `payload_len` in bits).
const MAX_T2MI_PACKET: usize = T2MI_HEADER_LEN + 8192 + T2MI_CRC_LEN;
/// Largest user packet record: 188 bytes plus ISSY plus DNP.
const MAX_RECORD: usize = 188 + ISSY_LEN + 1;

/// CRC-8 as used by the BBHEADER and the normal mode user packets (EN 302 755, 5.1.4).
///
/// Generator polynomial `x^8 + x^7 + x^6 + x^4 + x^2 + 1` (`0xD5`), initial value 0, no
/// reflection, no final XOR (CRC-8/DVB-S2).
///
/// ```
/// assert_eq!(gammity_ts::t2mi::crc8(b"123456789"), 0xBC);
/// ```
#[must_use]
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in data {
        crc = CRC8_TABLE[usize::from(crc ^ byte)];
    }
    crc
}

static CRC8_TABLE: [u8; 256] = build_crc8_table();

const fn build_crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0xD5
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Counters of one decapsulator; all monotonically increasing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct T2miStats {
    /// Outer TS packets seen on the T2-MI PID.
    pub ts_packets: u64,
    /// Outer TS packets that were dropped for a continuity counter jump, a bad adaptation field
    /// or the transport error indicator (the reassembly resynchronises on the next start).
    pub ts_errors: u64,
    /// T2-MI packets that passed the CRC-32.
    pub t2mi_packets: u64,
    /// T2-MI packets of a type other than baseband frame (counted and skipped).
    pub other_packets: u64,
    /// T2-MI packets whose CRC-32 did not match (dropped, the reassembly resynchronises).
    pub crc_errors: u64,
    /// Times `packet_count` did not continue; the carry-over state is reset each time.
    pub count_gaps: u64,
    /// Sum of the T2-MI packets that `packet_count` jumps skipped.
    pub lost_t2mi_packets: u64,
    /// T2-MI packets cut short by a new start (declared length longer than what was sent).
    pub truncated_packets: u64,
    /// Baseband frames of any PLP.
    pub bb_frames: u64,
    /// Baseband frames of the selected PLP that were decoded.
    pub plp_frames: u64,
    /// Baseband frames with a BBHEADER CRC-8 error or inconsistent lengths (dropped).
    pub bad_frames: u64,
    /// Baseband frames of the selected PLP that are not a 188-byte transport stream (dropped).
    pub unsupported_frames: u64,
    /// Times a user packet that was split over frames could not be completed (data lost).
    pub carry_mismatches: u64,
    /// Normal mode user packets whose CRC-8 did not match the previous packet (still emitted).
    pub crc8_errors: u64,
    /// Inner TS packets emitted from user packets (null packets restored after `DNP` excluded).
    pub inner_packets: u64,
    /// Null packets re-inserted because of null packet deletion.
    pub null_packets_restored: u64,
}

/// A PLP observed in the T2-MI stream, for the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpSeen {
    /// PLP id as carried in the T2-MI baseband frame packet.
    pub plp: u8,
    /// Baseband frames seen for this PLP.
    pub frames: u64,
}

/// Layout of one user packet record in the data field, derived from the BBHEADER.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    high_efficiency: bool,
    issyi: bool,
    npd: bool,
}

impl Shape {
    /// Bytes of the user packet itself: 188 in normal mode, 187 without the sync byte.
    fn body_len(self) -> usize {
        if self.high_efficiency { 187 } else { 188 }
    }

    /// Bytes of one record: the user packet plus ISSY and DNP when present.
    fn record_len(self) -> usize {
        self.body_len() + if self.issyi { ISSY_LEN } else { 0 } + usize::from(self.npd)
    }
}

/// T2-MI decapsulator for one outer PID and one PLP.
///
/// Feed it whole, sync-aligned outer TS packets with [`push`](Self::push); it appends the inner
/// TS packets to the output buffer. Other PIDs in the input are ignored.
#[derive(Debug)]
pub struct T2miDecap {
    pid: u16,
    plp: u8,
    // Outer TS layer.
    last_cc: Option<u8>,
    synced: bool,
    asm: Vec<u8>,
    // T2-MI layer.
    last_count: Option<u8>,
    // Baseband layer.
    shape: Option<Shape>,
    aligned: bool,
    pending: Vec<u8>,
    prev_crc8: Option<u8>,
    stats: T2miStats,
    plp_frames: Box<[u64; 256]>,
}

impl T2miDecap {
    /// Creates a decapsulator that extracts PLP `plp` from the T2-MI stream on `pid`.
    #[must_use]
    pub fn new(pid: u16, plp: u8) -> Self {
        Self {
            pid: pid & 0x1FFF,
            plp,
            last_cc: None,
            synced: false,
            asm: Vec::with_capacity(MAX_T2MI_PACKET + TS_PACKET_SIZE),
            last_count: None,
            shape: None,
            aligned: false,
            pending: Vec::with_capacity(MAX_RECORD),
            prev_crc8: None,
            stats: T2miStats::default(),
            plp_frames: Box::new([0; 256]),
        }
    }

    /// The outer PID that carries the T2-MI packets.
    #[must_use]
    pub fn pid(&self) -> u16 {
        self.pid
    }

    /// The selected PLP id.
    #[must_use]
    pub fn plp(&self) -> u8 {
        self.plp
    }

    /// The counters so far.
    #[must_use]
    pub fn stats(&self) -> T2miStats {
        self.stats
    }

    /// The PLPs seen in baseband frames so far (including the selected one), sorted by id.
    #[must_use]
    pub fn plps_seen(&self) -> Vec<PlpSeen> {
        self.plp_frames
            .iter()
            .enumerate()
            .filter(|&(_, &frames)| frames > 0)
            .map(|(plp, &frames)| PlpSeen {
                plp: plp as u8,
                frames,
            })
            .collect()
    }

    /// Forgets all stream state (reassembly, continuity, carry-over), e.g. after a retune.
    /// The counters and the PLP list are kept.
    pub fn reset(&mut self) {
        self.last_cc = None;
        self.synced = false;
        self.asm.clear();
        self.last_count = None;
        self.reset_carry();
    }

    /// Pushes outer TS packets; the inner TS packets are appended to `out`.
    ///
    /// `ts` should hold whole, aligned 188-byte packets (a trailing partial packet is ignored).
    /// Packets that do not start with the sync byte are skipped. Returns the number of inner TS
    /// packets appended.
    pub fn push(&mut self, ts: &[u8], out: &mut Vec<u8>) -> usize {
        let before = out.len();
        for packet in ts.as_chunks::<TS_PACKET_SIZE>().0 {
            self.push_packet(packet, out);
        }
        (out.len() - before) / TS_PACKET_SIZE
    }

    // ---- outer TS layer ----

    fn push_packet(&mut self, packet: &[u8], out: &mut Vec<u8>) {
        if packet[0] != SYNC_BYTE {
            return;
        }
        let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
        if pid != self.pid {
            return;
        }
        self.stats.ts_packets += 1;
        let pusi = packet[1] & 0x40 != 0;
        let afc = (packet[3] >> 4) & 0x03;
        let cc = packet[3] & 0x0F;
        if packet[1] & 0x80 != 0 {
            // Transport error indicator: the content cannot be trusted.
            self.ts_loss();
            return;
        }
        if afc & 0x01 == 0 {
            // No payload (adaptation field only or reserved): the counter does not advance.
            return;
        }
        match self.last_cc {
            Some(last) if last == cc => return, // duplicate packet
            Some(last) if (last + 1) & 0x0F != cc => self.ts_loss(),
            _ => {}
        }
        self.last_cc = Some(cc);
        let mut start = 4;
        if afc & 0x02 != 0 {
            start += 1 + usize::from(packet[4]);
        }
        if start > TS_PACKET_SIZE {
            self.ts_loss();
            return;
        }
        self.feed_payload(&packet[start..], pusi, out);
    }

    /// An outer packet was lost or damaged: drop the partial T2-MI packet and wait for a start.
    fn ts_loss(&mut self) {
        self.stats.ts_errors += 1;
        self.asm.clear();
        self.synced = false;
    }

    fn feed_payload(&mut self, payload: &[u8], pusi: bool, out: &mut Vec<u8>) {
        if pusi {
            let Some((&pointer, rest)) = payload.split_first() else {
                self.ts_loss();
                return;
            };
            let pointer = usize::from(pointer);
            if pointer > rest.len() {
                self.ts_loss();
                return;
            }
            if self.synced {
                // The bytes before the pointer finish the packet that was being assembled.
                self.asm.extend_from_slice(&rest[..pointer]);
                self.extract(out);
                if !self.asm.is_empty() {
                    self.stats.truncated_packets += 1;
                    self.asm.clear();
                }
            }
            self.synced = true;
            self.asm.extend_from_slice(&rest[pointer..]);
            self.extract(out);
        } else if self.synced {
            self.asm.extend_from_slice(payload);
            self.extract(out);
        }
    }

    // ---- T2-MI layer ----

    /// Takes every complete T2-MI packet off the front of `asm` and decodes it.
    fn extract(&mut self, out: &mut Vec<u8>) {
        let mut asm = std::mem::take(&mut self.asm);
        let mut offset = 0;
        loop {
            let buf = &asm[offset..];
            if buf.is_empty() {
                break;
            }
            if buf[0] == 0xFF {
                // Stuffing up to the end of the TS packet (or the pointer boundary).
                offset = asm.len();
                break;
            }
            if buf.len() < T2MI_HEADER_LEN {
                break;
            }
            let payload_len = usize::from(u16::from_be_bytes([buf[4], buf[5]])).div_ceil(8);
            let total = T2MI_HEADER_LEN + payload_len + T2MI_CRC_LEN;
            if buf.len() < total {
                break;
            }
            let (body, crc) = buf[..total].split_at(total - T2MI_CRC_LEN);
            let stored = u32::from_be_bytes([crc[0], crc[1], crc[2], crc[3]]);
            if crc32_mpeg2(body) != stored {
                // The length field cannot be trusted either: wait for the next start.
                self.stats.crc_errors += 1;
                self.synced = false;
                offset = asm.len();
                break;
            }
            self.t2mi_packet(body[0], body[1], &body[T2MI_HEADER_LEN..], out);
            offset += total;
        }
        asm.drain(..offset);
        self.asm = asm;
    }

    fn t2mi_packet(&mut self, packet_type: u8, count: u8, payload: &[u8], out: &mut Vec<u8>) {
        self.stats.t2mi_packets += 1;
        if let Some(last) = self.last_count {
            let expected = last.wrapping_add(1);
            if count != expected {
                self.stats.count_gaps += 1;
                self.stats.lost_t2mi_packets += u64::from(count.wrapping_sub(expected));
                self.reset_carry();
            }
        }
        self.last_count = Some(count);
        if packet_type != PACKET_TYPE_BASEBAND {
            self.stats.other_packets += 1;
            return;
        }
        self.baseband_frame(payload, out);
    }

    // ---- baseband layer ----

    /// Forgets the split user packet and the CRC-8 chain: the next frame must realign on SYNCD.
    fn reset_carry(&mut self) {
        self.pending.clear();
        self.aligned = false;
        self.prev_crc8 = None;
    }

    fn baseband_frame(&mut self, payload: &[u8], out: &mut Vec<u8>) {
        self.stats.bb_frames += 1;
        if payload.len() < BBFRAME_PREFIX_LEN + BBHEADER_LEN {
            self.stats.bad_frames += 1;
            return;
        }
        let plp = payload[1];
        self.plp_frames[usize::from(plp)] += 1;
        if plp != self.plp {
            return;
        }
        let frame = &payload[BBFRAME_PREFIX_LEN..];
        let header = &frame[..BBHEADER_LEN];
        // The CRC-8 is XORed with the mode: 0 normal, 1 high efficiency.
        let mode = crc8(&header[..BBHEADER_LEN - 1]) ^ header[BBHEADER_LEN - 1];
        if mode > 1 {
            self.stats.bad_frames += 1;
            self.reset_carry();
            return;
        }
        let matype1 = header[0];
        let upl = u16::from_be_bytes([header[2], header[3]]);
        if matype1 >> 6 != 0b11 || upl != UPL_TS_BITS {
            // Generic streams (GSE, GFPS, GCS) or an odd user packet length.
            self.stats.unsupported_frames += 1;
            self.reset_carry();
            return;
        }
        let dfl_bits = usize::from(u16::from_be_bytes([header[4], header[5]]));
        let syncd = u16::from_be_bytes([header[7], header[8]]);
        let data_end = BBHEADER_LEN + dfl_bits / 8;
        if !dfl_bits.is_multiple_of(8) || data_end > frame.len() {
            self.stats.bad_frames += 1;
            self.reset_carry();
            return;
        }
        let shape = Shape {
            high_efficiency: mode == 1,
            issyi: matype1 & 0x08 != 0,
            npd: matype1 & 0x04 != 0,
        };
        if self.shape != Some(shape) {
            // A format change cannot continue a split record.
            self.reset_carry();
            self.shape = Some(shape);
        }
        self.stats.plp_frames += 1;
        self.data_field(&frame[BBHEADER_LEN..data_end], syncd, shape, out);
    }

    fn data_field(&mut self, data: &[u8], syncd: u16, shape: Shape, out: &mut Vec<u8>) {
        let record_len = shape.record_len();
        let mut pending = std::mem::take(&mut self.pending);

        let first_start = if syncd == SYNCD_NONE {
            // The whole field continues the split record (and may exactly finish it).
            if self.aligned && !pending.is_empty() {
                pending.extend_from_slice(data);
                match pending.len().cmp(&record_len) {
                    std::cmp::Ordering::Less => {}
                    std::cmp::Ordering::Equal => {
                        self.emit_record(&pending, shape, out);
                        pending.clear();
                    }
                    std::cmp::Ordering::Greater => {
                        self.stats.carry_mismatches += 1;
                        pending.clear();
                        self.aligned = false;
                        self.prev_crc8 = None;
                    }
                }
            }
            self.pending = pending;
            return;
        } else if syncd.is_multiple_of(8) && usize::from(syncd / 8) <= data.len() {
            usize::from(syncd / 8)
        } else {
            self.stats.bad_frames += 1;
            pending.clear();
            self.pending = pending;
            self.aligned = false;
            self.prev_crc8 = None;
            return;
        };

        // Bytes before the first record start finish the record split from the previous frame.
        if first_start > 0 {
            if self.aligned && !pending.is_empty() && pending.len() + first_start == record_len {
                pending.extend_from_slice(&data[..first_start]);
                self.emit_record(&pending, shape, out);
            } else if self.aligned || !pending.is_empty() {
                self.stats.carry_mismatches += 1;
                self.prev_crc8 = None;
            }
        } else if self.aligned && !pending.is_empty() {
            // The previous frame promised a continuation that is not there.
            self.stats.carry_mismatches += 1;
            self.prev_crc8 = None;
        }
        pending.clear();

        let mut records = data[first_start..].chunks_exact(record_len);
        for record in records.by_ref() {
            self.emit_record(record, shape, out);
        }
        pending.extend_from_slice(records.remainder());
        self.pending = pending;
        self.aligned = true;
    }

    /// Turns one complete record into an inner TS packet plus restored null packets.
    fn emit_record(&mut self, record: &[u8], shape: Shape, out: &mut Vec<u8>) {
        let body = &record[..shape.body_len()];
        out.push(SYNC_BYTE);
        if shape.high_efficiency {
            out.extend_from_slice(body);
        } else {
            if let Some(prev) = self.prev_crc8
                && prev != body[0]
            {
                self.stats.crc8_errors += 1;
            }
            self.prev_crc8 = Some(crc8(&body[1..]));
            out.extend_from_slice(&body[1..]);
        }
        self.stats.inner_packets += 1;
        if shape.npd {
            let deleted = record[record.len() - 1];
            for _ in 0..deleted {
                push_null_packet(out);
            }
            self.stats.null_packets_restored += u64::from(deleted);
        }
    }
}

/// Appends one null packet (PID `0x1FFF`, payload `0xFF`) to `out`.
fn push_null_packet(out: &mut Vec<u8>) {
    out.extend_from_slice(&[SYNC_BYTE, (PID_NULL >> 8) as u8, PID_NULL as u8, 0x10]);
    out.resize(out.len() + TS_PACKET_SIZE - 4, 0xFF);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc8_check_value() {
        assert_eq!(crc8(b"123456789"), 0xBC);
        assert_eq!(crc8(&[]), 0);
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut decap = T2miDecap::new(0x1000, 0);
        let mut out = Vec::new();
        let mut packet = [0u8; TS_PACKET_SIZE];
        for i in 0..2000u32 {
            for (j, b) in packet.iter_mut().enumerate() {
                *b = (i.wrapping_mul(31).wrapping_add(j as u32 * 7) >> 3) as u8;
            }
            packet[0] = SYNC_BYTE;
            packet[1] = 0x50;
            packet[2] = 0x00;
            decap.push(&packet, &mut out);
        }
        assert!(out.is_empty());
    }

    #[test]
    fn shape_lengths() {
        let s = |hem, issyi, npd| Shape {
            high_efficiency: hem,
            issyi,
            npd,
        };
        assert_eq!(s(false, false, false).record_len(), 188);
        assert_eq!(s(true, false, false).record_len(), 187);
        assert_eq!(s(true, true, true).record_len(), 191);
        assert_eq!(s(false, true, true).record_len(), 192);
    }
}
