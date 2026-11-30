//! In-process fake counterparts for tests (feature `test-util`; CAS-AD-11).
//!
//! The test ECM format is no real CA system and carries no real keys: an ECM section with
//! table id 0x80 or 0x81 whose data is the magic `GTST`, a four-byte nonce and the control word
//! pair (even, odd) XOR a fixed mask. [`FakeNewcamdServer`] answers such ECMs with the pair;
//! [`FakeEcmg`] makes them from the control words of a Simulcrypt `CW_provision`, and
//! [`FakeEmmgClient`] plays an EMM generator.

pub mod ecmg;
pub mod emmg_client;
pub mod newcamd_server;

pub use ecmg::{FakeEcmg, FakeEcmgConfig, ecm_for};
pub use emmg_client::FakeEmmgClient;
pub use newcamd_server::{FakeMode, FakeNewcamdConfig, FakeNewcamdServer};

/// Magic at the start of the data of a test ECM.
pub const TEST_ECM_MAGIC: [u8; 4] = *b"GTST";

const MASK: [u8; 16] = [
    0x5C, 0x36, 0xA9, 0x0F, 0xE1, 0x72, 0x3B, 0xD4, 0x18, 0x8E, 0x67, 0xC2, 0x4D, 0xF0, 0x29, 0x93,
];

/// A test ECM section carrying `cw` (even, odd); `nonce` makes otherwise equal ECMs differ.
pub fn test_ecm(table_id: u8, cw: &[u8; 16], nonce: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity(24);
    data.extend_from_slice(&TEST_ECM_MAGIC);
    data.extend_from_slice(&nonce.to_be_bytes());
    data.extend(cw.iter().zip(MASK).map(|(c, m)| c ^ m));
    let len = u16::try_from(data.len()).unwrap_or(0);
    let mut s = vec![
        table_id,
        0x70 | u8::try_from(len >> 8).unwrap_or(0),
        (len & 0xFF) as u8,
    ];
    s.extend_from_slice(&data);
    s
}

/// The control word pair of a test ECM section, if it is one.
pub fn decode_test_ecm(section: &[u8]) -> Option<[u8; 16]> {
    if !matches!(section.first(), Some(0x80 | 0x81)) {
        return None;
    }
    let data = section.get(3..)?;
    if data.get(..4)? != TEST_ECM_MAGIC {
        return None;
    }
    let enc = data.get(8..24)?;
    let mut cw = [0u8; 16];
    for (o, (c, m)) in cw.iter_mut().zip(enc.iter().zip(MASK)) {
        *o = c ^ m;
    }
    Some(cw)
}

/// The channel number of a test ECM section: the top byte of its nonce. Tests use it to
/// play several ECM channels (like the ChIDs of Irdeto) that a card may or may not be
/// subscribed to.
pub fn test_ecm_channel(section: &[u8]) -> Option<u8> {
    decode_test_ecm(section)?;
    section.get(7).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ecm_roundtrip() {
        let cw: [u8; 16] = core::array::from_fn(|i| i as u8 * 3);
        let s = test_ecm(0x81, &cw, 7);
        assert_eq!(gammity_ts::section::section_length(&s), Some(s.len() - 3));
        assert_eq!(decode_test_ecm(&s), Some(cw));
        assert_ne!(test_ecm(0x81, &cw, 8), s);
        assert_eq!(decode_test_ecm(&[0x80, 0x70, 0x02, 1, 2]), None);
        assert_eq!(decode_test_ecm(&s[..10]), None);
        assert_eq!(test_ecm_channel(&test_ecm(0x80, &cw, 0x0500_0001)), Some(5));
        assert_eq!(test_ecm_channel(&[0x80, 0x70, 0x02, 1, 2]), None);
    }
}
