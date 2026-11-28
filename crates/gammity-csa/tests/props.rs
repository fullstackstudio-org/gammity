//! Property tests: round trips, panic freedom on arbitrary input, and the batch path
//! against a per-packet model built on the scalar reference.
//!
//! A round trip alone proves nothing about correctness (any invertible function passes);
//! that is what `vectors.rs` and `cross_dvb_csa.rs` are for. These tests guard the packet
//! handling: adaptation fields of every length, mixed parities, batch boundaries.

use gammity_csa::{
    Key, KeyPair, PACKET_SIZE, Packet, Parity, descramble_packets, reference, scramble_packets,
};
use proptest::prelude::*;

fn any_packet() -> impl Strategy<Value = Packet> {
    proptest::collection::vec(any::<u8>(), PACKET_SIZE).prop_map(|v| {
        let mut p = [0u8; PACKET_SIZE];
        p.copy_from_slice(&v);
        p
    })
}

/// A valid clear TS packet: payload only, adaptation field only, or both with an
/// adaptation field of any length.
fn clear_packet() -> impl Strategy<Value = Packet> {
    (any_packet(), 0u8..4, 0u8..=183).prop_map(|(mut p, kind, af_len)| {
        p[0] = 0x47;
        p[3] &= 0x0F;
        match kind {
            0 | 1 => p[3] |= 0x10,
            2 => {
                p[3] |= 0x30;
                p[4] = af_len;
            }
            _ => {
                p[3] |= 0x20;
                p[4] = 183;
            }
        }
        p
    })
}

fn payload_offset(p: &Packet) -> Option<usize> {
    if p[0] != 0x47 {
        return None;
    }
    match (p[3] >> 4) & 3 {
        1 => Some(4),
        3 if usize::from(p[4]) + 5 < PACKET_SIZE => Some(5 + usize::from(p[4])),
        _ => None,
    }
}

/// The batch path's contract, packet by packet, on top of the scalar reference.
fn model_descramble(p: &mut Packet, keys: &KeyPair) {
    let parity = match p[3] >> 6 {
        0b10 => Parity::Even,
        0b11 => Parity::Odd,
        _ => return,
    };
    let Some(key) = keys.get(parity) else {
        return;
    };
    if p[0] != 0x47 || ((p[3] >> 4) & 3 == 3 && usize::from(p[4]) + 5 > PACKET_SIZE) {
        return;
    }
    if let Some(offset) = payload_offset(p) {
        reference::descramble_payload(key, &mut p[offset..]);
    }
    p[3] &= 0x3F;
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn scramble_then_descramble_is_identity(
        packets in proptest::collection::vec(clear_packet(), 0..140),
        cw in any::<[u8; 8]>(),
        odd in any::<bool>(),
    ) {
        let key = Key::new(cw);
        let parity = if odd { Parity::Odd } else { Parity::Even };
        let mut work = packets.clone();
        let s = scramble_packets(&mut work, &key, parity);
        prop_assert_eq!(s.scrambled + s.skipped + s.already_scrambled + s.invalid, packets.len());
        prop_assert_eq!(s.invalid + s.already_scrambled, 0);
        let d = descramble_packets(&mut work, &KeyPair::same(key));
        prop_assert_eq!(d.descrambled, s.scrambled);
        prop_assert_eq!(work, packets);
    }

    #[test]
    fn arbitrary_input_never_panics_and_counts_every_packet(
        packets in proptest::collection::vec(any_packet(), 0..140),
        even in proptest::option::of(any::<[u8; 8]>()),
        odd in proptest::option::of(any::<[u8; 8]>()),
        parity_odd in any::<bool>(),
    ) {
        let keys = KeyPair { even: even.map(Key::new), odd: odd.map(Key::new) };
        let mut work = packets.clone();
        let d = descramble_packets(&mut work, &keys);
        prop_assert_eq!(d.descrambled + d.clear + d.missing_key + d.invalid, packets.len());

        let parity = if parity_odd { Parity::Odd } else { Parity::Even };
        let s = scramble_packets(&mut work, &Key::new([7; 8]), parity);
        prop_assert_eq!(s.scrambled + s.skipped + s.already_scrambled + s.invalid, packets.len());
    }

    #[test]
    fn batch_descramble_matches_the_per_packet_model(
        packets in proptest::collection::vec(any_packet(), 0..140),
        even in proptest::option::of(any::<[u8; 8]>()),
        odd in proptest::option::of(any::<[u8; 8]>()),
    ) {
        let keys = KeyPair { even: even.map(Key::new), odd: odd.map(Key::new) };
        let mut batch = packets.clone();
        descramble_packets(&mut batch, &keys);
        let mut model = packets;
        for p in &mut model {
            model_descramble(p, &keys);
        }
        prop_assert_eq!(batch, model);
    }

    #[test]
    fn batch_scramble_matches_the_reference(
        packets in proptest::collection::vec(clear_packet(), 0..140),
        cw in any::<[u8; 8]>(),
    ) {
        let key = Key::new(cw);
        let mut batch = packets.clone();
        scramble_packets(&mut batch, &key, Parity::Even);
        let mut model = packets;
        for p in &mut model {
            if let Some(offset) = payload_offset(p) {
                reference::scramble_payload(&key, &mut p[offset..]);
                p[3] = (p[3] & 0x3F) | 0x80;
            }
        }
        prop_assert_eq!(batch, model);
    }
}
