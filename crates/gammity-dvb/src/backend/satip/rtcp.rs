//! What arrives on the RTP and RTCP channels of a SAT>IP stream: the RTP header of a TS
//! packet group (a small local parser: payload type 33, MPEG-2 TS) and the RTCP APP packet
//! `SES1` that carries the frontend status as text (SAT>IP specification 1.2.2, section 3.6).
//!
//! Everything here is parsed defensively: input comes from the network, strings are bounded,
//! numbers are parsed with `parse` (never indexed blindly), unknown fields are skipped.

use std::ops::Range;

use crate::backend::{FeStatus, SignalReading};

/// RTP payload type of MPEG-2 transport streams.
pub const PT_MP2T: u8 = 33;
/// Fixed RTP header length.
const RTP_FIXED: usize = 12;
/// RTCP payload type of an APP packet.
const RTCP_APP: u8 = 204;
/// The name of the SAT>IP APP packet.
const SES1: &[u8; 4] = b"SES1";
/// Longest APP string accepted (a real one is below 200 bytes).
pub const MAX_APP_STRING: usize = 1024;
/// Most RTCP packets looked at in one compound datagram.
const MAX_COMPOUND: usize = 16;

/// The RTP header of a datagram: sequence number, source and where the payload is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpHeader {
    /// Sequence number.
    pub seq: u16,
    /// Synchronization source.
    pub ssrc: u32,
    /// Payload position (CSRC list, extension and padding removed).
    pub payload: Range<usize>,
}

/// Why a datagram is not a usable RTP packet of a transport stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RtpError {
    /// Shorter than the fixed header.
    #[error("datagram shorter than an RTP header")]
    TooShort,
    /// Not RTP version 2.
    #[error("not RTP version 2")]
    Version,
    /// Not payload type 33.
    #[error("payload type {0} is not MPEG-2 TS")]
    PayloadType(u8),
    /// The CSRC list, extension or padding runs past the end.
    #[error("truncated RTP header")]
    Truncated,
}

/// Parses an RTP header and locates the payload. Never panics on arbitrary input.
///
/// # Errors
///
/// [`RtpError`] for anything that is not version 2, payload type 33 and well formed.
pub fn parse_rtp(d: &[u8]) -> Result<RtpHeader, RtpError> {
    let fixed = d.get(..RTP_FIXED).ok_or(RtpError::TooShort)?;
    let b0 = fixed[0];
    if b0 >> 6 != 2 {
        return Err(RtpError::Version);
    }
    let pt = fixed[1] & 0x7F;
    if pt != PT_MP2T {
        return Err(RtpError::PayloadType(pt));
    }
    let csrc = usize::from(b0 & 0x0F);
    let mut start = RTP_FIXED + csrc * 4;
    if b0 & 0x10 != 0 {
        let ext = d.get(start..start + 4).ok_or(RtpError::Truncated)?;
        let words = usize::from(u16::from_be_bytes([ext[2], ext[3]]));
        start += 4 + words * 4;
    }
    let mut end = d.len();
    if b0 & 0x20 != 0 {
        let pad = usize::from(*d.last().ok_or(RtpError::Truncated)?);
        end = end.checked_sub(pad).ok_or(RtpError::Truncated)?;
    }
    if start > end {
        return Err(RtpError::Truncated);
    }
    Ok(RtpHeader {
        seq: u16::from_be_bytes([fixed[2], fixed[3]]),
        ssrc: u32::from_be_bytes([fixed[8], fixed[9], fixed[10], fixed[11]]),
        payload: start..end,
    })
}

/// The `tuner=` part of an APP string: what the frontend of the server reports.
#[derive(Debug, Clone, PartialEq)]
pub struct TunerReport {
    /// Frontend number (`fe`).
    pub frontend: u8,
    /// Signal level, 0 (no signal) to 255.
    pub level: u8,
    /// Whether the frontend has lock.
    pub lock: bool,
    /// Signal quality, 0 (worst) to 15.
    pub quality: u8,
    /// The frequency the frontend is tuned to, in MHz, when reported.
    pub frequency_mhz: Option<f64>,
}

impl TunerReport {
    /// The status bits this report stands for.
    #[must_use]
    pub fn status(&self) -> FeStatus {
        if self.lock {
            FeStatus::locked()
        } else {
            FeStatus {
                signal: self.level > 0,
                carrier: false,
                viterbi: false,
                sync: false,
                lock: false,
                timedout: false,
            }
        }
    }

    /// The reading on the percent scale: `level` (0..=255) as signal strength, `quality`
    /// (0..=15) as quality. SAT>IP reports no dBm, dB or error counts, so those stay `None`
    /// (values are never converted between scales).
    #[must_use]
    pub fn reading(&self) -> SignalReading {
        SignalReading {
            signal_pct: Some((f64::from(self.level) / 255.0 * 100.0).round()),
            snr_pct: Some((f64::from(self.quality) / 15.0 * 100.0).round()),
            ..SignalReading::default()
        }
    }
}

/// An APP report of the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// The `ver=` field (`1.0`).
    pub version: Option<String>,
    /// The satellite position.
    pub source: Option<u8>,
    /// The frontend status.
    pub tuner: Option<TunerReport>,
    /// The PIDs the server is sending, `all` or `none` as `None` and the list otherwise.
    pub pids: Option<Vec<u16>>,
}

/// The reports in an RTCP datagram: every APP packet named `SES1`, in order. Other packet
/// types (sender reports, source descriptions) are skipped.
#[must_use]
pub fn parse_rtcp(datagram: &[u8]) -> Vec<Report> {
    let mut reports = Vec::new();
    let mut rest = datagram;
    for _ in 0..MAX_COMPOUND {
        let Some(head) = rest.get(..4) else {
            break;
        };
        if head[0] >> 6 != 2 {
            break;
        }
        let words = usize::from(u16::from_be_bytes([head[2], head[3]]));
        let len = (words + 1) * 4;
        let Some(packet) = rest.get(..len) else {
            break;
        };
        if head[1] == RTCP_APP
            && let Some(report) = parse_app(packet)
        {
            reports.push(report);
        }
        rest = &rest[len..];
    }
    reports
}

/// One RTCP APP packet: header, SSRC, `SES1`, two reserved bytes, the string length and the
/// string (padded with zeros to a 32-bit boundary).
fn parse_app(packet: &[u8]) -> Option<Report> {
    if packet.get(8..12)? != SES1 {
        return None;
    }
    let declared = usize::from(u16::from_be_bytes([*packet.get(14)?, *packet.get(15)?]));
    let body = packet.get(16..)?;
    let len = declared.min(body.len()).min(MAX_APP_STRING);
    let text = std::str::from_utf8(&body[..len]).ok()?;
    parse_app_string(text.trim_end_matches('\0'))
}

/// Parses the string of an APP packet:
/// `ver=1.0;src=1;tuner=1,240,1,15,11361,h,dvbs2,8psk,on,0.35,27500,23;pids=0,16,17`.
///
/// Only the first four fields of `tuner=` (frontend, level, lock, quality) and the frequency
/// are used: the rest depends on the delivery system and is only the echo of the tuning.
#[must_use]
pub fn parse_app_string(text: &str) -> Option<Report> {
    if text.len() > MAX_APP_STRING {
        return None;
    }
    let mut report = Report {
        version: None,
        source: None,
        tuner: None,
        pids: None,
    };
    for field in text.split(';') {
        let Some((name, value)) = field.split_once('=') else {
            continue;
        };
        match name.trim() {
            "ver" => {
                let v = value.trim();
                if v.len() <= 16 && v.chars().all(|c| c.is_ascii_graphic()) {
                    report.version = Some(v.to_owned());
                }
            }
            "src" => report.source = value.trim().parse().ok(),
            "tuner" => report.tuner = parse_tuner(value),
            "pids" => report.pids = parse_pids(value),
            _ => {}
        }
    }
    (report.tuner.is_some() || report.pids.is_some() || report.version.is_some()).then_some(report)
}

fn parse_tuner(value: &str) -> Option<TunerReport> {
    let mut fields = value.split(',').map(str::trim);
    let frontend = fields.next()?.parse().ok()?;
    let level = fields.next()?.parse().ok()?;
    let lock = match fields.next()? {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let quality: u8 = fields.next()?.parse().ok()?;
    let frequency_mhz = fields
        .next()
        .and_then(|f| f.parse::<f64>().ok())
        .filter(|f| f.is_finite() && *f >= 0.0);
    Some(TunerReport {
        frontend,
        level,
        lock,
        quality: quality.min(15),
        frequency_mhz,
    })
}

fn parse_pids(value: &str) -> Option<Vec<u16>> {
    let mut pids = Vec::new();
    for item in value.split(',').map(str::trim).take(8192) {
        if let Ok(pid) = item.parse::<u16>()
            && pid < 0x2000
        {
            pids.push(pid);
        }
    }
    Some(pids)
}

/// Builds an APP packet of a report string (used by the fake server and the tests).
#[must_use]
pub fn build_app(ssrc: u32, text: &str) -> Vec<u8> {
    let text = text.as_bytes();
    let padded = text.len().div_ceil(4) * 4;
    let words = (16 + padded) / 4 - 1;
    let mut p = Vec::with_capacity(16 + padded);
    p.extend_from_slice(&[0x80, RTCP_APP]);
    p.extend_from_slice(&u16::try_from(words).unwrap_or(u16::MAX).to_be_bytes());
    p.extend_from_slice(&ssrc.to_be_bytes());
    p.extend_from_slice(SES1);
    p.extend_from_slice(&[0, 0]);
    p.extend_from_slice(&u16::try_from(text.len()).unwrap_or(u16::MAX).to_be_bytes());
    p.extend_from_slice(text);
    p.resize(16 + padded, 0);
    p
}

/// Wraps TS packets in an RTP packet (used by the fake server and the tests).
#[must_use]
pub fn build_rtp(seq: u16, timestamp: u32, ssrc: u32, ts: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(RTP_FIXED + ts.len());
    p.extend_from_slice(&[0x80, PT_MP2T]);
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend_from_slice(&timestamp.to_be_bytes());
    p.extend_from_slice(&ssrc.to_be_bytes());
    p.extend_from_slice(ts);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str =
        "ver=1.0;src=1;tuner=1,240,1,15,11361,h,dvbs2,8psk,on,0.35,27500,23;pids=0,16,17";

    #[test]
    fn an_app_string_gives_lock_level_and_quality() {
        let r = parse_app_string(APP).unwrap();
        assert_eq!(r.version.as_deref(), Some("1.0"));
        assert_eq!(r.source, Some(1));
        let t = r.tuner.unwrap();
        assert_eq!((t.frontend, t.level, t.lock, t.quality), (1, 240, true, 15));
        assert_eq!(t.frequency_mhz, Some(11361.0));
        assert_eq!(r.pids, Some(vec![0, 16, 17]));
    }

    #[test]
    fn the_signal_mapping() {
        let mut t = parse_app_string(APP).unwrap().tuner.unwrap();
        assert_eq!(t.status(), FeStatus::locked());
        let reading = t.reading();
        assert_eq!(reading.signal_pct, Some(94.0));
        assert_eq!(reading.snr_pct, Some(100.0));
        assert_eq!(reading.signal_dbm, None);
        assert_eq!(reading.snr_db, None);
        assert_eq!(reading.ber, None);

        // A signal without lock.
        t.lock = false;
        t.level = 100;
        t.quality = 3;
        let status = t.status();
        assert!(status.signal && !status.lock && !status.carrier);
        assert_eq!(t.reading().signal_pct, Some(39.0));
        assert_eq!(t.reading().snr_pct, Some(20.0));

        // No signal at all.
        t.level = 0;
        assert_eq!(t.status(), FeStatus::default());
        assert_eq!(t.reading().signal_pct, Some(0.0));
    }

    #[test]
    fn the_quality_is_capped_at_the_scale() {
        let r = parse_app_string("ver=1.0;tuner=1,255,1,99,474").unwrap();
        assert_eq!(r.tuner.unwrap().quality, 15);
    }

    #[test]
    fn terrestrial_strings_parse_too() {
        let r = parse_app_string("ver=1.1;tuner=2,200,1,12,474,8,dvbt2,32k,256qam,19128,35,0,0,0")
            .unwrap();
        let t = r.tuner.unwrap();
        assert_eq!(
            (t.frontend, t.lock, t.frequency_mhz),
            (2, true, Some(474.0))
        );
        assert_eq!(r.version.as_deref(), Some("1.1"));
    }

    #[test]
    fn pids_all_and_none_are_empty_lists() {
        assert_eq!(
            parse_app_string("ver=1.0;pids=all").unwrap().pids,
            Some(vec![])
        );
        assert_eq!(
            parse_app_string("ver=1.0;pids=none").unwrap().pids,
            Some(vec![])
        );
        // PIDs above 13 bits are dropped.
        assert_eq!(
            parse_app_string("ver=1.0;pids=0,8191,8192,x").unwrap().pids,
            Some(vec![0, 8191])
        );
    }

    #[test]
    fn garbage_strings_give_nothing() {
        for bad in [
            "",
            ";;;",
            "tuner=",
            "tuner=a,b,c,d",
            "tuner=1,300,1,5",
            "tuner=1,100,2,5",
            "nothing here",
        ] {
            let r = parse_app_string(bad);
            assert!(r.is_none_or(|r| r.tuner.is_none()), "{bad:?}");
        }
        assert!(parse_app_string(&"a=b;".repeat(1000)).is_none());
    }

    #[test]
    fn an_app_packet_round_trips() {
        let packet = build_app(0xDEAD_BEEF, APP);
        assert_eq!(packet.len() % 4, 0);
        let reports = parse_rtcp(&packet);
        assert_eq!(reports, vec![parse_app_string(APP).unwrap()]);
        // Padding to the word boundary does not leak into the string.
        for extra in 0..4 {
            let text = format!("{APP}{}", "x".repeat(extra));
            let reports = parse_rtcp(&build_app(1, &text));
            assert_eq!(reports.len(), 1);
        }
    }

    #[test]
    fn compound_packets_skip_what_is_not_an_app() {
        // A sender report (type 200, 28 bytes) in front of the APP packet.
        let mut sr = vec![0x80, 200, 0, 6];
        sr.extend_from_slice(&[0; 24]);
        let mut datagram = sr;
        datagram.extend_from_slice(&build_app(7, APP));
        assert_eq!(parse_rtcp(&datagram).len(), 1);
        // An APP packet of another application.
        let mut other = build_app(7, APP);
        other[8..12].copy_from_slice(b"XXXX");
        assert!(parse_rtcp(&other).is_empty());
    }

    #[test]
    fn hostile_rtcp_never_panics() {
        let mut p = build_app(1, APP);
        // A length that runs past the datagram.
        p[2] = 0xFF;
        assert!(parse_rtcp(&p).is_empty());
        // A string length larger than the packet.
        let mut p = build_app(1, APP);
        p[14] = 0xFF;
        p[15] = 0xFF;
        let _ = parse_rtcp(&p);
        // Every prefix of a valid packet.
        let p = build_app(1, APP);
        for n in 0..p.len() {
            let _ = parse_rtcp(&p[..n]);
        }
        // Wrong version.
        let mut p = build_app(1, APP);
        p[0] = 0x40;
        assert!(parse_rtcp(&p).is_empty());
        // Invalid UTF-8.
        let mut p = build_app(1, "ver=1.0;tuner=1,2,1,3");
        p[16] = 0xFF;
        assert!(parse_rtcp(&p).is_empty());
    }

    #[test]
    fn rtp_headers() {
        let ts = [0x47u8; 188 * 2];
        let p = build_rtp(65_535, 9000, 0xAABB_CCDD, &ts);
        let h = parse_rtp(&p).unwrap();
        assert_eq!((h.seq, h.ssrc), (65_535, 0xAABB_CCDD));
        assert_eq!(&p[h.payload], &ts[..]);
    }

    #[test]
    fn rtp_extensions_csrcs_and_padding_are_skipped() {
        let mut p = vec![0xB2, PT_MP2T, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1];
        p.extend_from_slice(&[0; 8]); // two CSRCs
        p.extend_from_slice(&[0xBE, 0xDE, 0, 1, 1, 2, 3, 4]); // one extension word
        p.extend_from_slice(&[0x47; 188]);
        p.extend_from_slice(&[0, 0, 3]); // padding
        let h = parse_rtp(&p).unwrap();
        assert_eq!(h.payload.len(), 188);
        assert_eq!(p[h.payload.start], 0x47);
    }

    #[test]
    fn rtp_rejects_what_is_not_ts_over_rtp() {
        assert_eq!(parse_rtp(&[0x80; 4]), Err(RtpError::TooShort));
        assert_eq!(parse_rtp(&[0x47; 188]), Err(RtpError::Version));
        let mut p = build_rtp(1, 0, 1, &[0x47; 188]);
        p[1] = 96;
        assert_eq!(parse_rtp(&p), Err(RtpError::PayloadType(96)));
        let mut p = build_rtp(1, 0, 1, &[0x47; 188]);
        p[0] |= 0x20; // padding bit with a pad count larger than the packet
        *p.last_mut().unwrap() = 255;
        assert_eq!(parse_rtp(&p), Err(RtpError::Truncated));
        let mut p = build_rtp(1, 0, 1, &[]);
        p[0] |= 0x10; // an extension that is not there
        assert_eq!(parse_rtp(&p), Err(RtpError::Truncated));
    }
}
