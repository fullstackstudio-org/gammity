//! The parts of an SDP (RFC 8866) session description that an RTSP client needs: the media,
//! their control URLs, `rtpmap` and `fmtp`, turned into the codecs gammity can receive.

use gammity_ts::es_mux::AacConfig;

use super::auth::base64_decode;

/// Most media sections taken from one description.
const MAX_MEDIA: usize = 16;
/// Most parameter sets of one kind taken from an `fmtp` line.
const MAX_PARAMETER_SETS: usize = 8;

/// One `m=` section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Media {
    /// `video`, `audio`, `application`, ...
    pub kind: String,
    /// Payload types in the order of the `m=` line.
    pub formats: Vec<u8>,
    /// `a=control:` of the media.
    pub control: Option<String>,
    /// `a=rtpmap:` per payload type: encoding name, clock rate, channels.
    pub rtpmap: Vec<(u8, String, u32, Option<u8>)>,
    /// `a=fmtp:` per payload type (the raw parameter list).
    pub fmtp: Vec<(u8, String)>,
}

/// A parsed session description.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sdp {
    /// Session-level `a=control:`.
    pub control: Option<String>,
    pub media: Vec<Media>,
}

/// Parses an SDP. Unknown lines are ignored; it never fails, a garbage document just has no
/// usable media.
pub(crate) fn parse(text: &str) -> Sdp {
    let mut sdp = Sdp::default();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some((kind, value)) = line.split_once('=') else {
            continue;
        };
        match kind {
            "m" => {
                if sdp.media.len() >= MAX_MEDIA {
                    break;
                }
                let mut parts = value.split_whitespace();
                let media_kind = parts.next().unwrap_or("").to_ascii_lowercase();
                let _port = parts.next();
                let _proto = parts.next();
                let formats = parts
                    .filter_map(|f| f.parse::<u8>().ok())
                    .filter(|f| *f < 128)
                    .collect();
                sdp.media.push(Media {
                    kind: media_kind,
                    formats,
                    ..Media::default()
                });
            }
            "a" => {
                let (attr, arg) = value.split_once(':').unwrap_or((value, ""));
                let arg = arg.trim();
                match (attr, sdp.media.last_mut()) {
                    ("control", None) => sdp.control = Some(arg.to_owned()),
                    ("control", Some(m)) => m.control = Some(arg.to_owned()),
                    ("rtpmap", Some(m)) => {
                        if let Some(entry) = parse_rtpmap(arg)
                            && m.rtpmap.len() < 32
                        {
                            m.rtpmap.push(entry);
                        }
                    }
                    ("fmtp", Some(m)) => {
                        let (pt, params) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
                        if let Ok(pt) = pt.parse::<u8>()
                            && m.fmtp.len() < 32
                        {
                            m.fmtp.push((pt, params.trim().to_owned()));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    sdp
}

fn parse_rtpmap(arg: &str) -> Option<(u8, String, u32, Option<u8>)> {
    let (pt, rest) = arg.split_once(char::is_whitespace)?;
    let pt = pt.parse::<u8>().ok().filter(|p| *p < 128)?;
    let mut parts = rest.trim().split('/');
    let name = parts.next()?.to_ascii_uppercase();
    let clock = parts
        .next()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|c| *c > 0)?;
    let channels = parts.next().and_then(|c| c.trim().parse::<u8>().ok());
    Some((pt, name, clock, channels))
}

/// The `key=value` list of an `fmtp` line (keys lower-cased).
fn fmtp_params(params: &str) -> Vec<(String, String)> {
    params
        .split(';')
        .filter_map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let k = k.trim().to_ascii_lowercase();
            (!k.is_empty()).then(|| (k, v.trim().to_owned()))
        })
        .take(64)
        .collect()
}

/// What a track carries, as far as gammity is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Codec {
    /// MPEG-TS (RFC 2250), passed through.
    Mp2t,
    H264 {
        /// SPS and PPS from `sprop-parameter-sets`.
        params: Vec<Vec<u8>>,
    },
    H265 {
        /// VPS, SPS and PPS from `sprop-vps/sps/pps`.
        params: Vec<Vec<u8>>,
        /// DONL fields are present (`sprop-max-don-diff` > 0).
        donl: bool,
    },
    Aac {
        config: AacConfig,
        size_length: u32,
        index_length: u32,
        index_delta_length: u32,
        /// Samples per access unit (1024 unless `constantDuration` says otherwise).
        frame_samples: u32,
    },
    /// A codec gammity does not mux (G.711, MJPEG, Opus, ...): named for the status.
    Unsupported(String),
}

impl Codec {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Mp2t => "MP2T",
            Self::H264 { .. } => "H264",
            Self::H265 { .. } => "H265",
            Self::Aac { .. } => "AAC",
            Self::Unsupported(name) => name,
        }
    }
}

/// A media section resolved to one payload type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrackSpec {
    pub kind: String,
    pub control: Option<String>,
    pub payload_type: u8,
    pub clock_rate: u32,
    pub codec: Codec,
}

/// Resolves a media section: the first payload type with a codec gammity supports, otherwise
/// the first payload type (as [`Codec::Unsupported`]). `None` when the section is empty.
pub(crate) fn track(media: &Media) -> Option<TrackSpec> {
    let mut first = None;
    for &pt in &media.formats {
        let spec = resolve(media, pt);
        if !matches!(spec.codec, Codec::Unsupported(_)) {
            return Some(spec);
        }
        first.get_or_insert(spec);
    }
    first
}

fn resolve(media: &Media, pt: u8) -> TrackSpec {
    let map = media.rtpmap.iter().find(|(p, ..)| *p == pt);
    let fmtp = media
        .fmtp
        .iter()
        .find(|(p, _)| *p == pt)
        .map(|(_, f)| fmtp_params(f))
        .unwrap_or_default();
    let get = |k: &str| fmtp.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let (name, clock, channels) = match map {
        Some((_, name, clock, channels)) => (name.clone(), *clock, *channels),
        None => match pt {
            0 => ("PCMU".to_owned(), 8000, Some(1)),
            8 => ("PCMA".to_owned(), 8000, Some(1)),
            14 => ("MPA".to_owned(), 90_000, None),
            26 => ("JPEG".to_owned(), 90_000, None),
            32 => ("MPV".to_owned(), 90_000, None),
            33 => ("MP2T".to_owned(), 90_000, None),
            _ => (format!("PT {pt}"), 90_000, None),
        },
    };
    let codec = match name.as_str() {
        "MP2T" => Codec::Mp2t,
        "H264" => Codec::H264 {
            params: get("sprop-parameter-sets")
                .map(|v| decode_sets(v.split(',')))
                .unwrap_or_default(),
        },
        "H265" | "HEVC" => {
            let mut params = Vec::new();
            for key in ["sprop-vps", "sprop-sps", "sprop-pps"] {
                if let Some(v) = get(key) {
                    params.extend(decode_sets(v.split(',')));
                }
            }
            Codec::H265 {
                params,
                donl: get("sprop-max-don-diff")
                    .and_then(|v| v.parse::<u32>().ok())
                    .is_some_and(|v| v > 0),
            }
        }
        "MPEG4-GENERIC" => aac(&get, clock, channels)
            .unwrap_or_else(|| Codec::Unsupported("MPEG4-GENERIC (not AAC-hbr)".to_owned())),
        _ => Codec::Unsupported(name.clone()),
    };
    TrackSpec {
        kind: media.kind.clone(),
        control: media.control.clone(),
        payload_type: pt,
        clock_rate: clock,
        codec,
    }
}

fn decode_sets<'a>(values: impl Iterator<Item = &'a str>) -> Vec<Vec<u8>> {
    values
        .filter_map(|v| base64_decode(v.trim()))
        .filter(|v| !v.is_empty() && v.len() <= 4096)
        .take(MAX_PARAMETER_SETS)
        .collect()
}

fn aac<'a>(
    get: &dyn Fn(&str) -> Option<&'a str>,
    clock: u32,
    channels: Option<u8>,
) -> Option<Codec> {
    let mode = get("mode")?;
    if !mode.eq_ignore_ascii_case("AAC-hbr") && !mode.eq_ignore_ascii_case("AAC-lbr") {
        return None;
    }
    let config = match get("config") {
        Some(hexstr) => AacConfig::parse(&hex_decode(hexstr)?)?,
        None => AacConfig::lc(clock, channels.unwrap_or(1))?,
    };
    let num = |k: &str, default: u32| {
        get(k)
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(default)
    };
    let size_length = num("sizelength", 0);
    let index_length = num("indexlength", 0);
    let index_delta_length = num("indexdeltalength", 0);
    if !(1..=16).contains(&size_length) || index_length > 8 || index_delta_length > 8 {
        return None;
    }
    let frame_samples = num("constantduration", 1024);
    Some(Codec::Aac {
        config,
        size_length,
        index_length,
        index_delta_length,
        frame_samples: if (1..=8192).contains(&frame_samples) {
            frame_samples
        } else {
            1024
        },
    })
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) || s.len() > 256 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What mediamtx serves for an ffmpeg H.264 + AAC publisher.
    const MEDIAMTX: &str = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=No Name\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\n\
        m=video 0 RTP/AVP 96\r\na=control:trackID=0\r\na=rtpmap:96 H264/90000\r\n\
        a=fmtp:96 packetization-mode=1; profile-level-id=42C00B; sprop-parameter-sets=Z0LAC9oKN+TARAAAAwAEAAADAMo8UKqA,aM48gA==\r\n\
        m=audio 0 RTP/AVP 97\r\na=control:trackID=1\r\na=rtpmap:97 mpeg4-generic/48000/1\r\n\
        a=fmtp:97 config=1188; indexdeltalength=3; indexlength=3; mode=AAC-hbr; profile-level-id=1; sizelength=13; streamtype=5\r\n";

    #[test]
    fn h264_and_aac() {
        let sdp = parse(MEDIAMTX);
        assert_eq!(sdp.media.len(), 2);
        let v = track(&sdp.media[0]).unwrap();
        assert_eq!(
            (v.kind.as_str(), v.payload_type, v.clock_rate),
            ("video", 96, 90_000)
        );
        assert_eq!(v.control.as_deref(), Some("trackID=0"));
        let Codec::H264 { params } = &v.codec else {
            panic!("{v:?}")
        };
        assert_eq!(params.len(), 2);
        assert_eq!(params[0][0] & 0x1F, 7);
        assert_eq!(params[1][0] & 0x1F, 8);
        let a = track(&sdp.media[1]).unwrap();
        assert_eq!(a.clock_rate, 48_000);
        assert_eq!(
            a.codec,
            Codec::Aac {
                config: AacConfig::parse(&[0x11, 0x88]).unwrap(),
                size_length: 13,
                index_length: 3,
                index_delta_length: 3,
                frame_samples: 1024,
            }
        );
    }

    #[test]
    fn camera_style_descriptions() {
        // An IP camera: session control, absolute media control, H.265, PCMA on a static PT.
        let text = "v=0\no=- 1 1 IN IP4 10.0.0.2\ns=Media\na=control:*\n\
            m=video 0 RTP/AVP 96\na=rtpmap:96 H265/90000\n\
            a=fmtp:96 sprop-vps=QAEMAf//AWAAAAMAAAMAAAMAAAMAlqwJ; sprop-sps=QgEBAWAAAAMAAAMAAAMAAAMAlqAFAgHx5Zrkkya5/w==; sprop-pps=RAHA8vA8kA==\n\
            a=control:rtsp://10.0.0.2/stream1/track1\n\
            m=audio 0 RTP/AVP 8\na=control:track2\n\
            m=application 0 RTP/AVP 107\na=rtpmap:107 vnd.onvif.metadata/90000\n";
        let sdp = parse(text);
        assert_eq!(sdp.control.as_deref(), Some("*"));
        let v = track(&sdp.media[0]).unwrap();
        let Codec::H265 { params, donl } = &v.codec else {
            panic!("{v:?}")
        };
        assert_eq!(params.len(), 3);
        assert_eq!((params[0][0] >> 1) & 0x3F, 32);
        assert!(!donl);
        assert_eq!(v.control.as_deref(), Some("rtsp://10.0.0.2/stream1/track1"));
        let a = track(&sdp.media[1]).unwrap();
        assert_eq!(a.codec, Codec::Unsupported("PCMA".into()));
        assert_eq!(a.clock_rate, 8000);
        let m = track(&sdp.media[2]).unwrap();
        assert!(matches!(m.codec, Codec::Unsupported(_)));
    }

    #[test]
    fn mp2t_static_payload_type() {
        let sdp = parse("v=0\r\nm=video 0 RTP/AVP 33\r\na=control:track0\r\n");
        let t = track(&sdp.media[0]).unwrap();
        assert_eq!((t.codec, t.clock_rate), (Codec::Mp2t, 90_000));
    }

    #[test]
    fn prefers_a_supported_payload_type() {
        let sdp = parse(
            "m=audio 0 RTP/AVP 0 97\na=rtpmap:97 MPEG4-GENERIC/44100/2\na=fmtp:97 mode=AAC-hbr;sizeLength=13;indexLength=3;indexDeltaLength=3\n",
        );
        let t = track(&sdp.media[0]).unwrap();
        assert_eq!(t.payload_type, 97);
        let Codec::Aac { config, .. } = t.codec else {
            panic!()
        };
        assert_eq!((config.sample_rate(), config.channels), (44_100, 2));
    }

    #[test]
    fn garbage_does_not_panic() {
        for text in [
            "",
            "m=",
            "m=video x y 300 abc",
            "a=rtpmap:\na=fmtp:",
            "m=audio 0 RTP/AVP 97\na=rtpmap:97 mpeg4-generic/0\na=fmtp:97 config=XYZ;mode=AAC-hbr;sizelength=99",
            "m=video 0 RTP/AVP 96\na=rtpmap:96 H264/90000\na=fmtp:96 sprop-parameter-sets=!!!,====",
            "\u{0}\u{1}=\u{2}",
        ] {
            let sdp = parse(text);
            for m in &sdp.media {
                let _ = track(m);
            }
        }
        let many: String = (0..100).map(|_| "m=video 0 RTP/AVP 96\n").collect();
        assert_eq!(parse(&many).media.len(), MAX_MEDIA);
    }
}
