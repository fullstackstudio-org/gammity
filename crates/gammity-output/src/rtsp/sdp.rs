//! The SDP of a `DESCRIBE` answer (RFC 8866, RFC 2326 C.1).
//!
//! One media section per offered track, each with a control attribute `trackID=<id>`
//! relative to the `Content-Base` of the answer:
//!
//! - H.264: `H264/90000`, `packetization-mode=1`, `profile-level-id` and
//!   `sprop-parameter-sets` (RFC 6184 8.1).
//! - H.265: `H265/90000` with `sprop-vps`, `sprop-sps` and `sprop-pps` (RFC 7798 7.1).
//! - AAC: `mpeg4-generic/<rate>/<channels>`, AAC-hbr with the AudioSpecificConfig in
//!   `config` (RFC 3640 3.3.6).
//! - Opus: `opus/48000/2`, `sprop-stereo=1` for a stereo track (RFC 7587 7).
//! - G.711: the static payload types 0 (PCMU) and 8 (PCMA) (RFC 3551).

use std::fmt::Write as _;

use gammity_rtsp::auth::base64_encode;

use super::media::{AudioCodec, AudioDesc, VideoCodec, VideoDesc};

/// Dynamic payload type of the video track.
pub(crate) const PT_VIDEO: u8 = 96;
/// Dynamic payload type of an AAC or Opus track.
pub(crate) const PT_AUDIO: u8 = 97;

/// A G.711 variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum G711 {
    /// mu-law, static payload type 0.
    Pcmu,
    /// A-law, static payload type 8.
    Pcma,
}

/// One media section.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Media<'a> {
    Video(&'a VideoDesc),
    Audio(&'a AudioDesc),
    /// 8 kHz mono G.711 (no transport stream type maps to it; kept for completeness).
    #[allow(dead_code)]
    G711(G711),
}

impl Media<'_> {
    /// The RTP clock rate of the track.
    pub(crate) fn clock_rate(&self) -> u32 {
        match self {
            Self::Video(_) => 90_000,
            Self::Audio(a) => match a.codec {
                AudioCodec::Aac => a.rate.max(1),
                AudioCodec::Opus => 48_000,
            },
            Self::G711(_) => 8_000,
        }
    }

    /// The payload type of the track.
    pub(crate) fn payload_type(&self) -> u8 {
        match self {
            Self::Video(_) => PT_VIDEO,
            Self::Audio(_) => PT_AUDIO,
            Self::G711(G711::Pcmu) => 0,
            Self::G711(G711::Pcma) => 8,
        }
    }
}

/// The whole SDP: `tracks` are `(track id, media)`; `session_id` goes into the origin line,
/// `server_ip` is the address of the connection, `name` the session name.
pub(crate) fn describe(
    session_id: u64,
    server_ip: std::net::IpAddr,
    name: &str,
    tracks: &[(u8, Media<'_>)],
) -> String {
    let family = if server_ip.is_ipv6() { "IP6" } else { "IP4" };
    let any = if server_ip.is_ipv6() { "::" } else { "0.0.0.0" };
    let name: String = name.chars().filter(|c| !c.is_control()).take(128).collect();
    let mut s = String::with_capacity(512);
    let _ = write!(
        s,
        "v=0\r\no=- {session_id} 1 IN {family} {server_ip}\r\ns={}\r\nc=IN {family} {any}\r\n\
         t=0 0\r\na=tool:gammity\r\na=range:npt=0-\r\na=control:*\r\n",
        if name.is_empty() { "gammity" } else { &name }
    );
    for (id, media) in tracks {
        media_section(&mut s, *id, media);
    }
    s
}

fn media_section(s: &mut String, id: u8, media: &Media<'_>) {
    let pt = media.payload_type();
    match media {
        Media::Video(v) => {
            let _ = write!(s, "m=video 0 RTP/AVP {pt}\r\n");
            match v.codec {
                VideoCodec::H264 => {
                    let _ = write!(s, "a=rtpmap:{pt} H264/90000\r\n");
                    let mut fmtp = format!("a=fmtp:{pt} packetization-mode=1");
                    if let Some(sps) = v.sps.first().filter(|sps| sps.len() >= 4) {
                        let _ = write!(
                            fmtp,
                            ";profile-level-id={:02X}{:02X}{:02X}",
                            sps[1], sps[2], sps[3]
                        );
                    }
                    let sets: Vec<String> = v
                        .sps
                        .iter()
                        .chain(&v.pps)
                        .map(|n| base64_encode(n))
                        .collect();
                    if !sets.is_empty() {
                        let _ = write!(fmtp, ";sprop-parameter-sets={}", sets.join(","));
                    }
                    s.push_str(&fmtp);
                    s.push_str("\r\n");
                }
                VideoCodec::H265 => {
                    let _ = write!(s, "a=rtpmap:{pt} H265/90000\r\n");
                    let join = |sets: &[Vec<u8>]| {
                        sets.iter()
                            .map(|n| base64_encode(n))
                            .collect::<Vec<_>>()
                            .join(",")
                    };
                    let _ = write!(
                        s,
                        "a=fmtp:{pt} sprop-vps={};sprop-sps={};sprop-pps={}\r\n",
                        join(&v.vps),
                        join(&v.sps),
                        join(&v.pps)
                    );
                }
                // The RTSP reader refuses AV1; the payload format of the AV1 RTP
                // specification, for completeness.
                VideoCodec::Av1 => {
                    let _ = write!(s, "a=rtpmap:{pt} AV1/90000\r\n");
                }
            }
        }
        Media::Audio(a) => {
            let _ = write!(s, "m=audio 0 RTP/AVP {pt}\r\n");
            match a.codec {
                AudioCodec::Aac => {
                    let _ = write!(
                        s,
                        "a=rtpmap:{pt} mpeg4-generic/{}/{}\r\n",
                        a.rate,
                        a.channels.max(1)
                    );
                    let config = a
                        .asc
                        .map(|c| format!("{:02X}{:02X}", c[0], c[1]))
                        .unwrap_or_default();
                    let _ = write!(
                        s,
                        "a=fmtp:{pt} streamtype=5;profile-level-id=1;mode=AAC-hbr;sizelength=13;\
                         indexlength=3;indexdeltalength=3;config={config}\r\n"
                    );
                }
                AudioCodec::Opus => {
                    let _ = write!(s, "a=rtpmap:{pt} opus/48000/2\r\n");
                    if a.channels >= 2 {
                        let _ = write!(s, "a=fmtp:{pt} sprop-stereo=1\r\n");
                    }
                }
            }
        }
        Media::G711(g) => {
            let _ = write!(s, "m=audio 0 RTP/AVP {pt}\r\n");
            let name = match g {
                G711::Pcmu => "PCMU",
                G711::Pcma => "PCMA",
            };
            let _ = write!(s, "a=rtpmap:{pt} {name}/8000\r\n");
        }
    }
    let _ = write!(s, "a=control:trackID={id}\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_and_aac() {
        let v = VideoDesc {
            codec: VideoCodec::H264,
            vps: Vec::new(),
            sps: vec![vec![0x67, 0x64, 0x00, 0x1F, 0xAC]],
            pps: vec![vec![0x68, 0xEE, 0x3C, 0x80]],
        };
        let a = AudioDesc {
            codec: AudioCodec::Aac,
            rate: 48_000,
            channels: 2,
            asc: Some([0x11, 0x90]),
        };
        let sdp = describe(
            7,
            "127.0.0.1".parse().unwrap(),
            "tv",
            &[(0, Media::Video(&v)), (1, Media::Audio(&a))],
        );
        assert!(sdp.starts_with("v=0\r\no=- 7 1 IN IP4 127.0.0.1\r\ns=tv\r\n"));
        assert!(sdp.contains("m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n"));
        assert!(sdp.contains(
            "a=fmtp:96 packetization-mode=1;profile-level-id=64001F;sprop-parameter-sets=Z2QAH6w=,aO48gA==\r\n"
        ));
        assert!(sdp.contains("a=control:trackID=0\r\n"));
        assert!(sdp.contains("a=rtpmap:97 mpeg4-generic/48000/2\r\n"));
        assert!(sdp.contains(
            "mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config=1190\r\n"
        ));
        assert!(sdp.contains("a=control:trackID=1\r\n"));
        assert_eq!(Media::Audio(&a).clock_rate(), 48_000);
    }

    #[test]
    fn h265_opus_and_g711() {
        let v = VideoDesc {
            codec: VideoCodec::H265,
            vps: vec![vec![0x40, 0x01]],
            sps: vec![vec![0x42, 0x01]],
            pps: vec![vec![0x44, 0x01]],
        };
        let o = AudioDesc {
            codec: AudioCodec::Opus,
            rate: 48_000,
            channels: 2,
            asc: None,
        };
        let sdp = describe(
            1,
            "::1".parse().unwrap(),
            "",
            &[
                (0, Media::Video(&v)),
                (2, Media::Audio(&o)),
                (3, Media::G711(G711::Pcma)),
            ],
        );
        assert!(sdp.contains("IN IP6 ::1\r\ns=gammity\r\nc=IN IP6 ::\r\n"));
        assert!(sdp.contains("a=fmtp:96 sprop-vps=QAE=;sprop-sps=QgE=;sprop-pps=RAE=\r\n"));
        assert!(sdp.contains("a=rtpmap:97 opus/48000/2\r\na=fmtp:97 sprop-stereo=1\r\n"));
        assert!(sdp.contains("m=audio 0 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\na=control:trackID=3"));
        assert_eq!(Media::G711(G711::Pcmu).payload_type(), 0);
        assert_eq!(Media::G711(G711::Pcmu).clock_rate(), 8_000);
    }
}
