//! RTCP for RTSP play (RFC 3550): sender reports out, receiver reports and `BYE` in.
//!
//! A sender report maps the RTP time stamps of a track to wall-clock (NTP) time, so a
//! player can line up audio and video; every report is a compound packet with an SDES
//! `CNAME`, as RFC 3550 6.1 asks. Incoming packets are only looked at for what they are
//! (a report keeps the session alive, a `BYE` ends it); a packet that does not parse is
//! ignored.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds from 1900 (NTP era 0) to 1970.
const NTP_UNIX_OFFSET: u64 = 2_208_988_800;
/// The `CNAME` the server announces.
const CNAME: &[u8] = b"gammity";
/// Most RTCP packets looked at in one compound packet.
const MAX_COMPOUND: usize = 16;

/// The 64-bit NTP time stamp of `t`.
pub(crate) fn ntp(t: SystemTime) -> u64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs().wrapping_add(NTP_UNIX_OFFSET);
    let frac = (u64::from(d.subsec_nanos()) << 32) / 1_000_000_000;
    (secs << 32) | frac
}

/// A sender report with an SDES `CNAME` chunk.
pub(crate) fn sender_report(
    ssrc: u32,
    ntp: u64,
    rtp_time: u32,
    packets: u32,
    octets: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(28 + 20);
    // SR: V=2, P=0, RC=0, PT=200, length 6 (28 bytes).
    out.extend_from_slice(&[0x80, 200, 0, 6]);
    out.extend_from_slice(&ssrc.to_be_bytes());
    out.extend_from_slice(&ntp.to_be_bytes());
    out.extend_from_slice(&rtp_time.to_be_bytes());
    out.extend_from_slice(&packets.to_be_bytes());
    out.extend_from_slice(&octets.to_be_bytes());
    // SDES: V=2, SC=1, PT=202; chunk: SSRC, CNAME item, end, padding to 32 bits.
    let mut chunk = Vec::with_capacity(16);
    chunk.extend_from_slice(&ssrc.to_be_bytes());
    chunk.push(1);
    chunk.push(CNAME.len() as u8);
    chunk.extend_from_slice(CNAME);
    chunk.push(0);
    while chunk.len() % 4 != 0 {
        chunk.push(0);
    }
    let words = u16::try_from(chunk.len() / 4).unwrap_or(0);
    out.extend_from_slice(&[0x81, 202]);
    out.extend_from_slice(&words.to_be_bytes());
    out.extend_from_slice(&chunk);
    out
}

/// What an incoming RTCP compound packet says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Incoming {
    /// It held at least one valid RTCP packet (the player is alive).
    pub(crate) valid: bool,
    /// It held a `BYE`.
    pub(crate) bye: bool,
}

/// Looks at an incoming RTCP compound packet.
pub(crate) fn parse(data: &[u8]) -> Incoming {
    let mut seen = Incoming::default();
    let mut rest = data;
    for _ in 0..MAX_COMPOUND {
        let Some(h) = rest.get(..4) else { break };
        if h[0] >> 6 != 2 {
            break;
        }
        let len = (usize::from(u16::from_be_bytes([h[2], h[3]])) + 1) * 4;
        if rest.len() < len || !(200..=207).contains(&h[1]) {
            break;
        }
        seen.valid = true;
        if h[1] == 203 {
            seen.bye = true;
        }
        rest = &rest[len..];
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn ntp_time_stamps() {
        let t = UNIX_EPOCH + Duration::from_millis(1500);
        let v = ntp(t);
        assert_eq!(v >> 32, NTP_UNIX_OFFSET + 1);
        assert_eq!(v & 0xFFFF_FFFF, 1 << 31);
    }

    #[test]
    fn sender_reports_are_compound_with_a_cname() {
        let sr = sender_report(0xAABB_CCDD, 0x0102_0304_0506_0708, 90_000, 10, 1000);
        assert_eq!(sr.len() % 4, 0);
        assert_eq!(&sr[..4], &[0x80, 200, 0, 6]);
        assert_eq!(&sr[4..8], &0xAABB_CCDDu32.to_be_bytes());
        assert_eq!(&sr[8..16], &0x0102_0304_0506_0708u64.to_be_bytes());
        assert_eq!(&sr[16..20], &90_000u32.to_be_bytes());
        assert_eq!(&sr[20..24], &10u32.to_be_bytes());
        assert_eq!(&sr[24..28], &1000u32.to_be_bytes());
        assert_eq!(sr[29], 202);
        assert_eq!(&sr[36..38], &[1, 7]);
        assert_eq!(&sr[38..45], b"gammity");
        let seen = parse(&sr);
        assert!(seen.valid && !seen.bye);
    }

    #[test]
    fn receiver_reports_and_bye() {
        // RR with no report blocks, then a BYE.
        let mut data = vec![0x80, 201, 0, 1, 0, 0, 0, 1];
        data.extend_from_slice(&[0x81, 203, 0, 1, 0, 0, 0, 1]);
        assert_eq!(
            parse(&data),
            Incoming {
                valid: true,
                bye: true
            }
        );
        assert_eq!(parse(&[0x80, 201, 0, 5]), Incoming::default());
        assert_eq!(parse(&[0x40, 201, 0, 0]), Incoming::default());
        assert_eq!(parse(&[0x80, 96, 0, 0]), Incoming::default());
    }

    mod prop {
        use super::super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
                let _ = parse(&bytes);
            }
        }
    }
}
