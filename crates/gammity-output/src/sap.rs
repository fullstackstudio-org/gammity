//! SAP/SDP announcements (RFC 2974, RFC 8866) for multicast UDP outputs.
//!
//! Every [`SAP_INTERVAL`] the output sends one SAP packet with an SDP description of the
//! stream to the well-known SAP group (224.2.127.254:9875, or `ff0e::2:7ffe` for IPv6), so
//! players with SAP discovery (VLC "Network streams (SAP)") list it under the stream name.
//! On stop a deletion packet withdraws the announcement.
//!
//! RFC 2974 asks for at least 300 s between announcements under a 4 kbit/s budget per scope;
//! receivers in practice expect a few seconds (VLC announces every 5 s by default). One
//! packet of about 300 bytes per 5 s stays far below that budget for any realistic number of
//! outputs.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

/// Port of SAP announcements.
pub(crate) const SAP_PORT: u16 = 9875;
/// SAP group for IPv4 (global scope).
pub(crate) const SAP_GROUP_V4: Ipv4Addr = Ipv4Addr::new(224, 2, 127, 254);
/// SAP group for IPv6 (global scope, `ff0e::2:7ffe`).
pub(crate) const SAP_GROUP_V6: Ipv6Addr = Ipv6Addr::new(0xff0e, 0, 0, 0, 0, 0, 2, 0x7ffe);
/// Time between two announcements.
pub(crate) const SAP_INTERVAL: Duration = Duration::from_secs(5);

/// The SAP destination for a stream sent to `dest`.
pub(crate) fn sap_destination(dest: SocketAddr) -> SocketAddr {
    match dest {
        SocketAddr::V4(_) => SocketAddr::new(SAP_GROUP_V4.into(), SAP_PORT),
        SocketAddr::V6(_) => SocketAddr::new(SAP_GROUP_V6.into(), SAP_PORT),
    }
}

/// What an SDP description says about a stream.
#[derive(Debug, Clone)]
pub(crate) struct SessionInfo<'a> {
    /// Session name (`s=`): the stream name.
    pub name: &'a str,
    /// Address the stream is sent from (`o=`; also the SAP originating source).
    pub origin: IpAddr,
    /// Destination group and port of the stream.
    pub dest: SocketAddr,
    /// Multicast TTL (IPv4 `c=` line).
    pub ttl: u8,
    /// RTP (`RTP/AVP 33`) or plain UDP (`udp mpeg`).
    pub rtp: bool,
    /// Session id and version (`o=`).
    pub session_id: u64,
    pub version: u64,
}

/// The SDP description of a stream.
pub(crate) fn sdp(info: &SessionInfo<'_>) -> String {
    let family = |ip: IpAddr| if ip.is_ipv4() { "IP4" } else { "IP6" };
    // Line breaks or other control characters would end the line early.
    let name: String = info
        .name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let name = if name.trim().is_empty() { "-" } else { &name };
    let mut s = String::new();
    let _ = write!(s, "v=0\r\n");
    let _ = write!(
        s,
        "o=- {} {} IN {} {}\r\n",
        info.session_id,
        info.version,
        family(info.origin),
        info.origin
    );
    let _ = write!(s, "s={name}\r\n");
    match info.dest.ip() {
        IpAddr::V4(group) => {
            let _ = write!(s, "c=IN IP4 {group}/{}\r\n", info.ttl);
        }
        IpAddr::V6(group) => {
            let _ = write!(s, "c=IN IP6 {group}\r\n");
        }
    }
    let _ = write!(s, "t=0 0\r\n");
    let _ = write!(s, "a=tool:gammity\r\n");
    let _ = write!(s, "a=type:broadcast\r\n");
    let _ = write!(s, "a=recvonly\r\n");
    if info.rtp {
        let _ = write!(s, "m=video {} RTP/AVP 33\r\n", info.dest.port());
    } else {
        let _ = write!(s, "m=video {} udp mpeg\r\n", info.dest.port());
    }
    s
}

/// A SAP packet (RFC 2974 section 3) carrying `sdp`: an announcement, or a deletion when
/// `delete` is set. No authentication, no encryption, no compression.
pub(crate) fn sap_packet(origin: IpAddr, sdp: &str, delete: bool) -> Vec<u8> {
    let mut p = Vec::with_capacity(24 + 16 + sdp.len());
    let mut flags = 0x20; // V=1
    if origin.is_ipv6() {
        flags |= 0x10; // A: 128-bit originating source
    }
    if delete {
        flags |= 0x04; // T: deletion
    }
    p.push(flags);
    p.push(0); // authentication length
    p.extend_from_slice(&message_id_hash(sdp).to_be_bytes());
    match origin {
        IpAddr::V4(ip) => p.extend_from_slice(&ip.octets()),
        IpAddr::V6(ip) => p.extend_from_slice(&ip.octets()),
    }
    p.extend_from_slice(b"application/sdp\0");
    p.extend_from_slice(sdp.as_bytes());
    p
}

/// 16-bit message id hash: changes when the description changes, never 0.
fn message_id_hash(sdp: &str) -> u16 {
    let h = fnv1a(sdp.as_bytes());
    // Truncation intended: fold the 64-bit hash into 16 bits.
    let folded = (h ^ (h >> 16) ^ (h >> 32) ^ (h >> 48)) as u16;
    folded.max(1)
}

/// FNV-1a, a small stable hash (session ids and message hashes; not security related).
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(rtp: bool) -> SessionInfo<'static> {
        SessionInfo {
            name: "News\nHD",
            origin: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            dest: "239.0.0.1:1234".parse().unwrap(),
            ttl: 16,
            rtp,
            session_id: 42,
            version: 7,
        }
    }

    #[test]
    fn sdp_describes_the_stream() {
        let s = sdp(&info(false));
        assert_eq!(
            s,
            "v=0\r\no=- 42 7 IN IP4 192.0.2.10\r\ns=News HD\r\nc=IN IP4 239.0.0.1/16\r\n\
             t=0 0\r\na=tool:gammity\r\na=type:broadcast\r\na=recvonly\r\n\
             m=video 1234 udp mpeg\r\n"
        );
        assert!(sdp(&info(true)).ends_with("m=video 1234 RTP/AVP 33\r\n"));
        let v6 = SessionInfo {
            origin: "2001:db8::1".parse().unwrap(),
            dest: "[ff0e::1]:5000".parse().unwrap(),
            ..info(false)
        };
        let s = sdp(&v6);
        assert!(s.contains("o=- 42 7 IN IP6 2001:db8::1\r\n"));
        assert!(s.contains("c=IN IP6 ff0e::1\r\n"));
    }

    #[test]
    fn sap_header_follows_rfc_2974() {
        let body = sdp(&info(false));
        let p = sap_packet(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), &body, false);
        assert_eq!(p[0], 0x20, "V=1, IPv4, announcement");
        assert_eq!(p[1], 0, "no authentication");
        let hash = u16::from_be_bytes([p[2], p[3]]);
        assert_ne!(hash, 0);
        assert_eq!(&p[4..8], &[192, 0, 2, 10]);
        assert_eq!(&p[8..24], b"application/sdp\0");
        assert_eq!(&p[24..], body.as_bytes());

        let del = sap_packet(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), &body, true);
        assert_eq!(del[0], 0x24, "T bit set for deletion");
        assert_eq!(&del[2..4], &p[2..4], "same message id hash");

        let v6 = sap_packet("2001:db8::1".parse().unwrap(), &body, false);
        assert_eq!(v6[0], 0x30, "A bit for an IPv6 origin");
        assert_eq!(&v6[20..36], b"application/sdp\0");
    }

    #[test]
    fn destinations_and_hash() {
        assert_eq!(
            sap_destination("239.1.1.1:1234".parse().unwrap()),
            "224.2.127.254:9875".parse().unwrap()
        );
        assert_eq!(
            sap_destination("[ff0e::1]:1234".parse().unwrap()),
            "[ff0e::2:7ffe]:9875".parse().unwrap()
        );
        assert_ne!(message_id_hash("a"), message_id_hash("b"));
    }
}
