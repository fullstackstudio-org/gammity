//! The newcamd protocol (version 5.25 as commonly implemented), client side.
//!
//! Written from the public protocol description, with the MIT crate `camd` as reference and
//! as an independent counterpart in the tests (CAS-AD-2); no GPL code was consulted.
//!
//! - [`crypt`]: key derivation, triple-DES (EDE2) CBC with XOR checksum, md5-crypt.
//! - [`frame`]: message layout and framing (bounded at [`frame::MAX_FRAME`] bytes).
//! - [`session`]: the handshake and message ids as a state machine without I/O.
//! - [`client`]: the tokio task per connection (reconnect, backoff, ECM queue, keepalive).
//!
//! newcamd is weakly protected (DES-derived keys, md5-crypt, no server authentication): run it
//! over a trusted network or a tunnel.

pub mod client;
pub mod crypt;
pub mod frame;
pub mod session;

pub use client::{
    CamClient, CamState, CamStats, CamStatsSnapshot, CamStatus, ClientConfig, EcmJob, EcmOutcome,
    EcmReply,
};
pub use frame::Route;
pub use session::{CardData, CardProvider, NewcamdSession, SessionConfig, SessionError};

/// Parses the `des_key` of a softcam: 28 hex digits, spaces allowed (`01 02 ... 14`).
pub fn parse_des_key(text: &str) -> Option<[u8; crypt::KEY_LEN]> {
    let compact: String = text.chars().filter(|c| *c != ' ').collect();
    let t = compact.trim();
    if t.len() != 28 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; crypt::KEY_LEN];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(t.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn des_key_parses() {
        assert_eq!(
            super::parse_des_key("0102030405060708091011121314"),
            Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14])
        );
        assert_eq!(super::parse_des_key("01"), None);
        assert_eq!(super::parse_des_key("zz02030405060708091011121314"), None);
    }
}
