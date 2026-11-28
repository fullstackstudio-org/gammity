//! Pure Rust DVB Common Scrambling Algorithm (DVB-CSA, also called CSA1/CSA2) on whole
//! MPEG transport stream packets.
//!
//! This crate is the only place in gammity that does CSA arithmetic. It has no I/O, no
//! async, no `unsafe` and allocates nothing on the packet path.
//!
//! # The algorithm
//!
//! CSA (ETSI ETR 289) scrambles the payload of a TS packet with a 64-bit control word in
//! two layers: a 64-bit block cipher in reverse CBC mode over the whole 8-byte blocks,
//! followed by a stream cipher that is initialised with the first (block-cipher-only)
//! block and covers the remaining blocks and the residue (the last `len % 8` bytes).
//! Payloads shorter than 8 bytes stay as they are. The TS header and any adaptation field
//! are never scrambled; the two `transport_scrambling_control` bits tell which key of the
//! crypto period was used (`10` even, `11` odd).
//!
//! # Usage
//!
//! ```
//! use gammity_csa::{Key, KeyPair, Packet, Parity, descramble_packets, scramble_packets};
//!
//! let key = Key::with_checksum([0x11, 0x22, 0x33, 0, 0x44, 0x55, 0x66, 0]);
//! let mut packets: Vec<Packet> = vec![[0xAB; 188]; 10];
//! for p in &mut packets {
//!     p[..4].copy_from_slice(&[0x47, 0x01, 0x00, 0x10]); // PID 0x100, payload only
//! }
//! let clear = packets.clone();
//!
//! let stats = scramble_packets(&mut packets, &key, Parity::Even);
//! assert_eq!(stats.scrambled, 10);
//! assert_eq!(packets[0][3] >> 6, 0b10);
//!
//! let stats = descramble_packets(&mut packets, &KeyPair::same(key));
//! assert_eq!(stats.descrambled, 10);
//! assert_eq!(packets, clear);
//! ```
//!
//! Control words come in two conventions. [`Key::new`] uses all 64 bits as given (what a
//! CAM delivers; some systems use all 64 bits). [`Key::with_checksum`] first recomputes the
//! checksum bytes 3 and 7 ([`cw_checksum`]), which is how BISS session words and most
//! head-ends work.
//!
//! # Performance
//!
//! The batch functions process up to 64 packets at once. The stream cipher, the costly
//! half, runs bitsliced over `u64` words (one bit lane per packet, every lane with its own
//! key and IV), and the block cipher runs on one `u64` per block with four blocks
//! interleaved. Batches of fewer than three packets use the scalar stream cipher, which is
//! cheaper there. [`reference`](mod@reference) holds the plain scalar implementation the fast paths are
//! tested against. Throughput figures are in `docs/perf.md`.
//!
//! # Legal note
//!
//! This crate implements a published scrambling algorithm and contains no keys, card data
//! or server addresses. Descrambling is only lawful for content you hold the rights to or
//! have the provider's permission for, and sharing control words or cards is prohibited in
//! many countries. Whether conditional access functionality may be used is the
//! responsibility of the operator running gammity; see `docs/cas.md`.
#![forbid(unsafe_code)]

mod bitslice;
mod block;
mod key;
mod packet;
pub mod reference;
mod tables;

pub use key::{Key, KeyPair, Parity, cw_checksum, has_valid_checksum};
pub use packet::{
    DescrambleStats, PACKET_SIZE, Packet, ScrambleStats, descramble_packet, descramble_packets,
    scramble_packet, scramble_packets, scramble_packets_where,
};

/// Holds the current key pair of one key slot and descrambles packets with it.
///
/// A thin convenience around [`descramble_packets`] for callers that keep the keys between
/// batches and get packets as raw bytes.
#[derive(Debug, Clone, Default)]
pub struct Descrambler {
    keys: KeyPair,
}

impl Descrambler {
    /// A descrambler with no keys (every scrambled packet counts as `missing_key`).
    pub fn new() -> Self {
        Self::default()
    }

    /// A descrambler with `keys`.
    pub fn with_keys(keys: KeyPair) -> Self {
        Self { keys }
    }

    /// Sets the even key.
    pub fn set_even(&mut self, key: Option<Key>) {
        self.keys.even = key;
    }

    /// Sets the odd key.
    pub fn set_odd(&mut self, key: Option<Key>) {
        self.keys.odd = key;
    }

    /// The current keys.
    pub fn keys(&self) -> &KeyPair {
        &self.keys
    }

    /// Descrambles whole packets in place (see [`descramble_packets`]).
    pub fn descramble_packets(&self, packets: &mut [Packet]) -> DescrambleStats {
        descramble_packets(packets, &self.keys)
    }

    /// Descrambles a buffer of whole packets in place. A trailing partial packet is left
    /// untouched and counted as invalid.
    pub fn descramble(&self, bytes: &mut [u8]) -> DescrambleStats {
        let (packets, rest) = bytes.as_chunks_mut::<PACKET_SIZE>();
        let mut stats = descramble_packets(packets, &self.keys);
        if !rest.is_empty() {
            stats.invalid += 1;
        }
        stats
    }
}

/// Scrambles packets with one key and parity.
#[derive(Debug, Clone)]
pub struct Scrambler {
    key: Key,
    parity: Parity,
}

impl Scrambler {
    /// A scrambler that marks packets with `parity`.
    pub fn new(key: Key, parity: Parity) -> Self {
        Self { key, parity }
    }

    /// Replaces the key and parity (start of a new crypto period).
    pub fn set_key(&mut self, key: Key, parity: Parity) {
        self.key = key;
        self.parity = parity;
    }

    /// The parity packets are marked with.
    pub fn parity(&self) -> Parity {
        self.parity
    }

    /// Scrambles whole clear packets in place (see [`scramble_packets`]).
    pub fn scramble_packets(&self, packets: &mut [Packet]) -> ScrambleStats {
        scramble_packets(packets, &self.key, self.parity)
    }

    /// Scrambles the clear packets for which `select` returns `true`.
    pub fn scramble_packets_where(
        &self,
        packets: &mut [Packet],
        select: impl FnMut(&Packet) -> bool,
    ) -> ScrambleStats {
        scramble_packets_where(packets, &self.key, self.parity, select)
    }

    /// Scrambles a buffer of whole packets in place. A trailing partial packet is left
    /// untouched and counted as invalid.
    pub fn scramble(&self, bytes: &mut [u8]) -> ScrambleStats {
        let (packets, rest) = bytes.as_chunks_mut::<PACKET_SIZE>();
        let mut stats = scramble_packets(packets, &self.key, self.parity);
        if !rest.is_empty() {
            stats.invalid += 1;
        }
        stats
    }
}
