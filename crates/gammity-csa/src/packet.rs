//! Descrambling and scrambling of whole 188-byte TS packets, in batches.

use crate::bitslice::{BitslicedStream, LANES};
use crate::{Key, KeyPair, Parity, block, reference};

/// Size of a transport stream packet.
pub const PACKET_SIZE: usize = 188;

/// One transport stream packet.
pub type Packet = [u8; PACKET_SIZE];

const SYNC_BYTE: u8 = 0x47;
const TSC_MASK: u8 = 0xC0;

/// Below this many packets with a payload of 8 bytes or more, the scalar stream cipher is
/// cheaper than the 64-lane bitsliced one.
const BITSLICE_MIN_LANES: usize = 3;

/// What [`descramble_packets`] did with each packet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DescrambleStats {
    /// Scrambled packets that were descrambled (`transport_scrambling_control` now `00`).
    /// Includes scrambled packets without payload or with a payload under 8 bytes, which
    /// CSA leaves as they are: only their scrambling bits are cleared.
    pub descrambled: usize,
    /// Packets that were not scrambled; left untouched.
    pub clear: usize,
    /// Scrambled packets whose parity has no key; left untouched (still scrambled).
    pub missing_key: usize,
    /// Packets that are not valid TS packets (sync byte, reserved
    /// `transport_scrambling_control = 01`, adaptation field longer than the packet); left
    /// untouched.
    pub invalid: usize,
}

impl DescrambleStats {
    /// Adds the counters of `other`.
    pub fn add(&mut self, other: Self) {
        self.descrambled += other.descrambled;
        self.clear += other.clear;
        self.missing_key += other.missing_key;
        self.invalid += other.invalid;
    }
}

/// What [`scramble_packets`] did with each packet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrambleStats {
    /// Packets that are now scrambled with the requested parity. A payload under 8 bytes is
    /// left as it is by CSA; only the scrambling bits are set.
    pub scrambled: usize,
    /// Packets left clear: no payload, or not selected by the filter.
    pub skipped: usize,
    /// Packets that were already scrambled; left untouched.
    pub already_scrambled: usize,
    /// Packets that are not valid TS packets; left untouched.
    pub invalid: usize,
}

impl ScrambleStats {
    /// Adds the counters of `other`.
    pub fn add(&mut self, other: Self) {
        self.scrambled += other.scrambled;
        self.skipped += other.skipped;
        self.already_scrambled += other.already_scrambled;
        self.invalid += other.invalid;
    }
}

/// Where the payload of a packet starts, `Ok(None)` if it has none, `Err(())` if the header
/// is not valid.
fn payload_offset(packet: &Packet) -> Result<Option<usize>, ()> {
    if packet[0] != SYNC_BYTE {
        return Err(());
    }
    match (packet[3] >> 4) & 0b11 {
        0b01 => Ok(Some(4)),
        0b11 => {
            let offset = 5 + usize::from(packet[4]);
            match offset {
                PACKET_SIZE => Ok(None),
                o if o > PACKET_SIZE => Err(()),
                o => Ok(Some(o)),
            }
        }
        // Adaptation field only, or the reserved value 00: no payload.
        _ => Ok(None),
    }
}

/// One packet whose payload is long enough for CSA to change it.
#[derive(Clone, Copy, Default)]
struct Job {
    /// Index in the chunk.
    index: u8,
    /// Payload offset in the packet.
    offset: u8,
    /// Which of the two keys applies (0 even, 1 odd).
    key: u8,
}

/// Descrambles every scrambled packet in `packets` in place and clears its
/// `transport_scrambling_control` bits.
///
/// The key is chosen per packet by its parity; packets whose parity has no key, clear
/// packets and invalid packets are left untouched. Packets may mix parities and payload
/// lengths freely. Up to 64 packets are processed together through the bitsliced stream
/// cipher; nothing is allocated.
pub fn descramble_packets(packets: &mut [Packet], keys: &KeyPair) -> DescrambleStats {
    let mut stats = DescrambleStats::default();
    for chunk in packets.chunks_mut(LANES) {
        stats.add(descramble_chunk(chunk, keys));
    }
    stats
}

/// Descrambles one packet (see [`descramble_packets`]).
pub fn descramble_packet(packet: &mut Packet, keys: &KeyPair) -> DescrambleStats {
    descramble_packets(core::slice::from_mut(packet), keys)
}

/// Scrambles every clear packet with a payload in `packets` with `key` and marks it with
/// `parity`. Packets that are already scrambled, have no payload or are invalid are left
/// untouched.
///
/// Which packets should be scrambled at all (only audio and video, never PSI/SI) is the
/// caller's choice; use [`scramble_packets_where`] to select.
pub fn scramble_packets(packets: &mut [Packet], key: &Key, parity: Parity) -> ScrambleStats {
    scramble_packets_where(packets, key, parity, |_| true)
}

/// Like [`scramble_packets`], but only packets for which `select` returns `true` are
/// scrambled; the others count as skipped.
pub fn scramble_packets_where(
    packets: &mut [Packet],
    key: &Key,
    parity: Parity,
    mut select: impl FnMut(&Packet) -> bool,
) -> ScrambleStats {
    let mut stats = ScrambleStats::default();
    for chunk in packets.chunks_mut(LANES) {
        stats.add(scramble_chunk(chunk, key, parity, &mut select));
    }
    stats
}

/// Scrambles one packet (see [`scramble_packets`]).
pub fn scramble_packet(packet: &mut Packet, key: &Key, parity: Parity) -> ScrambleStats {
    scramble_packets(core::slice::from_mut(packet), key, parity)
}

fn descramble_chunk(chunk: &mut [Packet], keys: &KeyPair) -> DescrambleStats {
    let mut stats = DescrambleStats::default();
    let mut jobs = [Job::default(); LANES];
    let mut count = 0;
    for (index, packet) in chunk.iter_mut().enumerate() {
        let Some(parity) = Parity::from_tsc_bits(packet[3] >> 6) else {
            if packet[3] & TSC_MASK == 0 {
                stats.clear += 1;
            } else {
                stats.invalid += 1;
            }
            continue;
        };
        if keys.get(parity).is_none() {
            stats.missing_key += 1;
            continue;
        }
        match payload_offset(packet) {
            Err(()) => {
                stats.invalid += 1;
                continue;
            }
            Ok(Some(offset)) if PACKET_SIZE - offset >= 8 => {
                jobs[count] = Job {
                    index: index as u8,
                    offset: offset as u8,
                    key: u8::from(parity == Parity::Odd),
                };
                count += 1;
            }
            Ok(_) => {}
        }
        packet[3] &= !TSC_MASK;
        stats.descrambled += 1;
    }
    if count == 0 {
        return stats;
    }
    // Both keys are present wherever a job uses them; fill a missing one with the other.
    let (Some(even), Some(odd)) = (
        keys.even.as_ref().or(keys.odd.as_ref()),
        keys.odd.as_ref().or(keys.even.as_ref()),
    ) else {
        return stats;
    };
    let pair = [even, odd];
    let jobs = &jobs[..count];

    xor_keystream(chunk, jobs, pair);
    for job in jobs {
        let kk = pair[usize::from(job.key)].round_keys();
        decrypt_chain(
            kk,
            &mut chunk[usize::from(job.index)][usize::from(job.offset)..],
        );
    }
    stats
}

fn scramble_chunk(
    chunk: &mut [Packet],
    key: &Key,
    parity: Parity,
    select: &mut impl FnMut(&Packet) -> bool,
) -> ScrambleStats {
    let mut stats = ScrambleStats::default();
    let mut jobs = [Job::default(); LANES];
    let mut count = 0;
    for (index, packet) in chunk.iter_mut().enumerate() {
        let offset = match payload_offset(packet) {
            Err(()) => {
                stats.invalid += 1;
                continue;
            }
            Ok(None) => {
                stats.skipped += 1;
                continue;
            }
            Ok(Some(offset)) => offset,
        };
        if packet[3] & TSC_MASK != 0 {
            stats.already_scrambled += 1;
            continue;
        }
        if !select(packet) {
            stats.skipped += 1;
            continue;
        }
        if PACKET_SIZE - offset >= 8 {
            jobs[count] = Job {
                index: index as u8,
                offset: offset as u8,
                key: 0,
            };
            count += 1;
        }
        packet[3] = (packet[3] & !TSC_MASK) | (parity.tsc_bits() << 6);
        stats.scrambled += 1;
    }
    let jobs = &jobs[..count];
    encrypt_chains(chunk, jobs, key);
    xor_keystream(chunk, jobs, [key, key]);
    stats
}

/// XORs each job's payload from byte 8 on with the keystream of a stream cipher keyed by
/// its control word and initialised with its first 8 payload bytes.
fn xor_keystream(chunk: &mut [Packet], jobs: &[Job], keys: [&Key; 2]) {
    if jobs.len() < BITSLICE_MIN_LANES {
        for job in jobs {
            let payload = &mut chunk[usize::from(job.index)][usize::from(job.offset)..];
            reference::xor_keystream(keys[usize::from(job.key)], payload);
        }
        return;
    }
    let mut cws = [0u64; LANES];
    let mut ivs = [0u64; LANES];
    let mut longest = 0;
    for (lane, job) in jobs.iter().enumerate() {
        let packet = &chunk[usize::from(job.index)];
        let offset = usize::from(job.offset);
        cws[lane] = keys[usize::from(job.key)].cw_le();
        ivs[lane] = load_u64(&packet[offset..]);
        longest = longest.max(PACKET_SIZE - offset);
    }
    let mut stream = BitslicedStream::new(&cws);
    stream.init(&ivs);
    let mut keystream = [0u64; LANES];
    for start in (8..longest).step_by(8) {
        stream.next_block(&mut keystream);
        for (lane, job) in jobs.iter().enumerate() {
            let begin = usize::from(job.offset) + start;
            if begin >= PACKET_SIZE {
                continue;
            }
            let end = (begin + 8).min(PACKET_SIZE);
            let bytes = keystream[lane].to_le_bytes();
            let packet = &mut chunk[usize::from(job.index)];
            for (b, k) in packet[begin..end].iter_mut().zip(bytes) {
                *b ^= k;
            }
        }
    }
    cws.fill(0);
    keystream.fill(0);
}

/// Undoes the block cipher chain of one payload whose keystream has already been removed:
/// `plain[i] = D(ib[i]) ^ ib[i + 1]`, with `ib[n] = 0`.
fn decrypt_chain(kk: &[u8; 56], payload: &mut [u8]) {
    let n = payload.len() / 8;
    let next = |payload: &[u8], i: usize| if i < n { load_block(payload, i) } else { 0 };
    let mut i = 0;
    while i + 4 <= n {
        let mut v = [0, 1, 2, 3].map(|j| load_block(payload, i + j));
        block::decrypt(kk, &mut v);
        // Ascending order: block i + j + 1 is still the intermediate value when read.
        for (j, d) in v.into_iter().enumerate() {
            let plain = d ^ next(payload, i + j + 1);
            store_block(payload, i + j, plain);
        }
        i += 4;
    }
    while i < n {
        let mut v = [load_block(payload, i)];
        block::decrypt(kk, &mut v);
        let plain = v[0] ^ next(payload, i + 1);
        store_block(payload, i, plain);
        i += 1;
    }
}

/// Runs the block cipher chain of every job from its last block to its first:
/// `ib[i] = E(data[i] ^ ib[i + 1])`, with `ib[n] = 0`. Four packets are interleaved.
fn encrypt_chains(chunk: &mut [Packet], jobs: &[Job], key: &Key) {
    let kk = key.round_keys();
    for group in jobs.chunks(4) {
        let mut blocks = [0usize; 4];
        for (k, job) in group.iter().enumerate() {
            blocks[k] = (PACKET_SIZE - usize::from(job.offset)) / 8;
        }
        let steps = blocks.iter().copied().max().unwrap_or(0);
        let mut chain = [0u64; 4];
        for step in 0..steps {
            let mut v = [0u64; 4];
            for (k, job) in group.iter().enumerate() {
                if step < blocks[k] {
                    let payload = &chunk[usize::from(job.index)][usize::from(job.offset)..];
                    v[k] = load_block(payload, blocks[k] - 1 - step) ^ chain[k];
                }
            }
            block::encrypt([kk; 4], &mut v);
            for (k, job) in group.iter().enumerate() {
                if step < blocks[k] {
                    let payload = &mut chunk[usize::from(job.index)][usize::from(job.offset)..];
                    store_block(payload, blocks[k] - 1 - step, v[k]);
                    chain[k] = v[k];
                }
            }
        }
    }
}

fn load_u64(bytes: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(b)
}

fn load_block(payload: &[u8], i: usize) -> u64 {
    load_u64(&payload[8 * i..])
}

fn store_block(payload: &mut [u8], i: usize, v: u64) {
    payload[8 * i..8 * i + 8].copy_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_offsets() {
        let mut p = [0u8; PACKET_SIZE];
        p[0] = SYNC_BYTE;
        p[3] = 0x10;
        assert_eq!(payload_offset(&p), Ok(Some(4)));
        p[3] = 0x20;
        assert_eq!(payload_offset(&p), Ok(None));
        p[3] = 0x00;
        assert_eq!(payload_offset(&p), Ok(None));
        p[3] = 0x30;
        p[4] = 0;
        assert_eq!(payload_offset(&p), Ok(Some(5)));
        p[4] = 182;
        assert_eq!(payload_offset(&p), Ok(Some(187)));
        p[4] = 183;
        assert_eq!(payload_offset(&p), Ok(None));
        p[4] = 184;
        assert_eq!(payload_offset(&p), Err(()));
        p[0] = 0;
        assert_eq!(payload_offset(&p), Err(()));
    }
}
