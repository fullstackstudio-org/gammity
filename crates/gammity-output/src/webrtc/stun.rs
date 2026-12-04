//! The little of STUN (RFC 8489) the shared WebRTC port needs outside str0m:
//!
//! - [`local_ufrag`]: which session a binding request from an address the port does not know
//!   yet belongs to (the `USERNAME` attribute is `<our ufrag>:<their ufrag>`). The message
//!   integrity is checked later by the session itself; here only the routing is decided.
//! - [`binding_request`] and [`mapped_address`]: asking a STUN server for the public address
//!   of the port (the server-reflexive candidate).
//!
//! Every parser is bounded and never panics: the input is whatever arrived on a UDP port.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The magic cookie of every RFC 5389+ message.
const MAGIC: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];
const HEADER: usize = 20;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
/// Longest ufrag accepted for routing (RFC 8839 allows 4 to 256 characters).
const MAX_UFRAG: usize = 256;

/// Whether `packet` looks like a STUN message (RFC 7983 demultiplexing: first byte 0..=3,
/// the magic cookie, a length that fits).
#[must_use]
pub(crate) fn is_stun(packet: &[u8]) -> bool {
    packet.len() >= HEADER
        && packet[0] < 4
        && packet[4..8] == MAGIC
        && usize::from(u16::from_be_bytes([packet[2], packet[3]])) + HEADER <= packet.len()
}

fn kind(packet: &[u8]) -> u16 {
    u16::from_be_bytes([packet[0], packet[1]])
}

/// The attributes of a STUN message as `(type, value)`, stopping at the first malformed one.
fn attributes(packet: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    let mut body = packet.get(HEADER..HEADER + len).unwrap_or_default();
    std::iter::from_fn(move || {
        if body.len() < 4 {
            return None;
        }
        let t = u16::from_be_bytes([body[0], body[1]]);
        let l = usize::from(u16::from_be_bytes([body[2], body[3]]));
        let value = body.get(4..4 + l)?;
        let padded = (4 + l).next_multiple_of(4).min(body.len());
        body = &body[padded..];
        Some((t, value))
    })
}

/// The local ufrag of a binding request: the part of `USERNAME` before the colon. `None` for
/// anything else.
#[must_use]
pub(crate) fn local_ufrag(packet: &[u8]) -> Option<&str> {
    if !is_stun(packet) || kind(packet) != BINDING_REQUEST {
        return None;
    }
    let (_, username) = attributes(packet).find(|(t, _)| *t == ATTR_USERNAME)?;
    let username = std::str::from_utf8(username).ok()?;
    let (ours, _) = username.split_once(':')?;
    (!ours.is_empty() && ours.len() <= MAX_UFRAG).then_some(ours)
}

/// A binding request with transaction id `id` and no attributes.
#[must_use]
pub(crate) fn binding_request(id: [u8; 12]) -> [u8; HEADER] {
    let mut out = [0u8; HEADER];
    out[..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    out[4..8].copy_from_slice(&MAGIC);
    out[8..].copy_from_slice(&id);
    out
}

/// The transaction id of a binding success response, `None` for anything else.
#[must_use]
pub(crate) fn success_id(packet: &[u8]) -> Option<[u8; 12]> {
    if !is_stun(packet) || kind(packet) != BINDING_SUCCESS {
        return None;
    }
    packet[8..HEADER].try_into().ok()
}

/// The address a binding success response reports (`XOR-MAPPED-ADDRESS`, else
/// `MAPPED-ADDRESS`).
#[must_use]
pub(crate) fn mapped_address(packet: &[u8]) -> Option<SocketAddr> {
    let id = success_id(packet)?;
    let mut plain = None;
    for (t, value) in attributes(packet) {
        match t {
            ATTR_XOR_MAPPED_ADDRESS => return address(value, Some(&id)),
            ATTR_MAPPED_ADDRESS => plain = address(value, None),
            _ => {}
        }
    }
    plain
}

/// Decodes an address attribute; `xor` is the transaction id for the XOR form.
fn address(value: &[u8], xor: Option<&[u8; 12]>) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let mut port = u16::from_be_bytes([value[2], value[3]]);
    if xor.is_some() {
        port ^= 0x2112;
    }
    let ip = match value[1] {
        0x01 => {
            let mut b: [u8; 4] = value.get(4..8)?.try_into().ok()?;
            if xor.is_some() {
                for (x, m) in b.iter_mut().zip(MAGIC) {
                    *x ^= m;
                }
            }
            IpAddr::V4(Ipv4Addr::from(b))
        }
        0x02 => {
            let mut b: [u8; 16] = value.get(4..20)?.try_into().ok()?;
            if let Some(id) = xor {
                let mask = MAGIC.iter().chain(id.iter());
                for (x, m) in b.iter_mut().zip(mask) {
                    *x ^= m;
                }
            }
            IpAddr::V6(Ipv6Addr::from(b))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A binding request with `USERNAME` = `user` (padded) and one more attribute after it.
    fn request(user: &str) -> Vec<u8> {
        let mut attrs = Vec::new();
        attrs.extend_from_slice(&ATTR_USERNAME.to_be_bytes());
        attrs.extend_from_slice(&u16::try_from(user.len()).unwrap().to_be_bytes());
        attrs.extend_from_slice(user.as_bytes());
        while attrs.len() % 4 != 0 {
            attrs.push(0);
        }
        // PRIORITY
        attrs.extend_from_slice(&[0x00, 0x24, 0x00, 0x04, 1, 2, 3, 4]);
        let mut p = binding_request([5; 12]).to_vec();
        p[2..4].copy_from_slice(&u16::try_from(attrs.len()).unwrap().to_be_bytes());
        p.extend_from_slice(&attrs);
        p
    }

    #[test]
    fn routes_by_the_local_ufrag() {
        assert_eq!(local_ufrag(&request("abcd:wxyz")), Some("abcd"));
        assert_eq!(local_ufrag(&request("abc:w")), Some("abc"));
        assert_eq!(local_ufrag(&request("nocolon")), None);
        assert_eq!(local_ufrag(&request(":x")), None);
        // Not a request, not STUN, truncated.
        let mut response = request("abcd:wxyz");
        response[1] = 0x01;
        response[0] = 0x01;
        assert_eq!(local_ufrag(&response), None);
        assert_eq!(local_ufrag(b"\x80\x60rtp packet here........"), None);
        let full = request("abcd:wxyz");
        for n in 0..full.len() {
            let _ = local_ufrag(&full[..n]);
        }
    }

    #[test]
    fn rtp_rtcp_and_dtls_are_not_stun() {
        assert!(!is_stun(&[0x80; 40]));
        assert!(!is_stun(&[
            0x16, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(is_stun(&binding_request([0; 12])));
    }

    #[test]
    fn reads_the_xor_mapped_address() {
        // RFC 5769 2.2: IPv4 response, 192.0.2.1:32853.
        let id = [
            0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        ];
        let mut p = vec![0x01, 0x01, 0x00, 0x0c];
        p.extend_from_slice(&MAGIC);
        p.extend_from_slice(&id);
        p.extend_from_slice(&[
            0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43,
        ]);
        assert_eq!(success_id(&p), Some(id));
        assert_eq!(mapped_address(&p), Some("192.0.2.1:32853".parse().unwrap()));
        // RFC 5769 2.3: IPv6, [2001:db8:1234:5678:11:2233:4455:6677]:32853.
        let mut p6 = vec![0x01, 0x01, 0x00, 0x18];
        p6.extend_from_slice(&MAGIC);
        p6.extend_from_slice(&id);
        p6.extend_from_slice(&[
            0x00, 0x20, 0x00, 0x14, 0x00, 0x02, 0xa1, 0x47, 0x01, 0x13, 0xa9, 0xfa, 0xa5, 0xd3,
            0xf1, 0x79, 0xbc, 0x25, 0xf4, 0xb5, 0xbe, 0xd2, 0xb9, 0xd9,
        ]);
        assert_eq!(
            mapped_address(&p6),
            Some(
                "[2001:db8:1234:5678:11:2233:4455:6677]:32853"
                    .parse()
                    .unwrap()
            )
        );
        assert_eq!(mapped_address(&binding_request(id)), None);
    }
}
