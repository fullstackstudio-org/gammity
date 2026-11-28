//! Cross-check against the independent `dvb-csa` crate (MIT OR Apache-2.0, dev-dependency
//! only, never in the binary). Its authors validated it against libdvbcsa known-answer
//! vectors and TSDuck output.
//!
//! Random control words (raw 64-bit and checksum-corrected) and random payloads of every
//! length from 0 to 184 bytes. Our ciphertext must equal theirs byte for byte, and each
//! side must descramble what the other scrambled, both at payload level and on whole TS
//! packets through our batch path.

use dvb_csa::ControlWord;
use dvb_csa::ts::{KeyParity, descramble_ts_packet, scramble_ts_packet};
use gammity_csa::{
    Key, KeyPair, PACKET_SIZE, Packet, Parity, cw_checksum, descramble_packets, reference,
    scramble_packets,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn bytes(&mut self, out: &mut [u8]) {
        for b in out {
            *b = self.next() as u8;
        }
    }

    fn cw(&mut self) -> [u8; 8] {
        let cw = self.next().to_le_bytes();
        if self.next().is_multiple_of(2) {
            cw_checksum(cw)
        } else {
            cw
        }
    }
}

#[test]
fn payload_level_agrees_with_dvb_csa() {
    let mut rng = Rng(1);
    for round in 0..40 {
        let cw = rng.cw();
        let ours = Key::new(cw);
        let theirs = ControlWord::from_bytes(cw);
        for len in 0..=184 {
            let mut plain = vec![0u8; len];
            rng.bytes(&mut plain);

            let mut a = plain.clone();
            reference::scramble_payload(&ours, &mut a);
            let mut b = plain.clone();
            dvb_csa::scramble(&theirs, &mut b);
            assert_eq!(a, b, "round {round} len {len}: ciphertext differs");

            dvb_csa::descramble(&theirs, &mut a);
            assert_eq!(
                a, plain,
                "round {round} len {len}: dvb-csa cannot descramble ours"
            );
            reference::descramble_payload(&ours, &mut b);
            assert_eq!(
                b, plain,
                "round {round} len {len}: we cannot descramble dvb-csa"
            );
        }
    }
}

/// A random TS packet with a payload: payload only, or an adaptation field of any length.
fn random_packet(rng: &mut Rng) -> Packet {
    let mut p = [0u8; PACKET_SIZE];
    rng.bytes(&mut p);
    p[0] = 0x47;
    p[1] &= 0x1F;
    if rng.next().is_multiple_of(3) {
        p[3] = (p[3] & 0x0F) | 0x10;
    } else {
        p[3] = (p[3] & 0x0F) | 0x30;
        p[4] = (rng.next() % 183) as u8;
    }
    p
}

fn parity_of(p: &Packet) -> KeyParity {
    if p[3] >> 6 == 0b11 {
        KeyParity::Odd
    } else {
        KeyParity::Even
    }
}

#[test]
fn packet_batches_agree_with_dvb_csa() {
    let mut rng = Rng(2);
    for round in 0..30 {
        let (even_cw, odd_cw) = (rng.cw(), rng.cw());
        let keys = KeyPair::new(Key::new(even_cw), Key::new(odd_cw));
        let even = ControlWord::from_bytes(even_cw);
        let odd = ControlWord::from_bytes(odd_cw);
        let count = (rng.next() % 150) as usize;
        let clear: Vec<Packet> = (0..count).map(|_| random_packet(&mut rng)).collect();

        // Scramble half with each parity on our side.
        let mut ours = clear.clone();
        let (first, second) = ours.split_at_mut(count / 2);
        scramble_packets(first, keys.even.as_ref().unwrap(), Parity::Even);
        scramble_packets(second, keys.odd.as_ref().unwrap(), Parity::Odd);

        let mut theirs = clear.clone();
        for (i, p) in theirs.iter_mut().enumerate() {
            let (cw, parity) = if i < count / 2 {
                (&even, KeyParity::Even)
            } else {
                (&odd, KeyParity::Odd)
            };
            scramble_ts_packet(cw, parity, p).unwrap();
        }
        assert_eq!(ours, theirs, "round {round}: scrambled packets differ");

        // Each side descrambles the other's output (shuffled parities in one batch).
        for p in &mut ours {
            let cw = if parity_of(p) == KeyParity::Odd {
                &odd
            } else {
                &even
            };
            descramble_ts_packet(cw, parity_of(p), p).unwrap();
        }
        assert_eq!(ours, clear, "round {round}: dvb-csa cannot descramble ours");
        descramble_packets(&mut theirs, &keys);
        assert_eq!(theirs, clear, "round {round}: we cannot descramble dvb-csa");
    }
}

#[test]
fn interleaved_parities_agree_with_dvb_csa() {
    let mut rng = Rng(3);
    for _ in 0..20 {
        let (even_cw, odd_cw) = (rng.cw(), rng.cw());
        let keys = KeyPair::new(Key::new(even_cw), Key::new(odd_cw));
        let even = ControlWord::from_bytes(even_cw);
        let odd = ControlWord::from_bytes(odd_cw);
        let clear: Vec<Packet> = (0..64).map(|_| random_packet(&mut rng)).collect();
        let mut scrambled = clear.clone();
        for p in &mut scrambled {
            if rng.next().is_multiple_of(2) {
                scramble_ts_packet(&even, KeyParity::Even, p).unwrap();
            } else {
                scramble_ts_packet(&odd, KeyParity::Odd, p).unwrap();
            }
        }
        let stats = descramble_packets(&mut scrambled, &keys);
        assert_eq!(stats.descrambled, 64);
        assert_eq!(scrambled, clear);
    }
}
