//! What gammity checks of an SDP offer before str0m parses it, and the choice of the H.264
//! payload type among the ones the browser accepted.
//!
//! str0m does the offer/answer itself; this module bounds the input (size, line count,
//! media sections) so a hostile offer costs nothing, and tells apart "an offer we cannot
//! answer" from "a broken offer" for the WHEP status codes.

use std::fmt;

/// Largest offer accepted (browsers send 3 to 8 KiB).
pub const MAX_OFFER: usize = 32 * 1024;
/// Most lines of an offer.
const MAX_LINES: usize = 2000;
/// Most media sections of an offer.
const MAX_MEDIA: usize = 16;

/// Why an offer is refused before negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfferError {
    /// Larger than [`MAX_OFFER`] or with too many lines or media sections.
    TooLarge,
    /// Not an SDP session description.
    Malformed(&'static str),
    /// A description without audio or video to receive.
    NoMedia,
}

impl fmt::Display for OfferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "the offer is too large"),
            Self::Malformed(why) => write!(f, "the offer is not a valid SDP: {why}"),
            Self::NoMedia => write!(f, "the offer asks for neither audio nor video"),
        }
    }
}

/// What the offer asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OfferKinds {
    /// It has a video section.
    pub video: bool,
    /// It has an audio section.
    pub audio: bool,
}

/// Checks the shape of an offer; see the module docs.
pub fn check_offer(sdp: &str) -> Result<OfferKinds, OfferError> {
    if sdp.len() > MAX_OFFER {
        return Err(OfferError::TooLarge);
    }
    if !sdp.starts_with("v=0") {
        return Err(OfferError::Malformed("it does not start with v=0"));
    }
    if sdp
        .bytes()
        .any(|b| b == 0 || (b.is_ascii_control() && b != b'\r' && b != b'\n' && b != b'\t'))
    {
        return Err(OfferError::Malformed("it contains control characters"));
    }
    let mut kinds = OfferKinds::default();
    let mut media = 0;
    for (n, line) in sdp.lines().enumerate() {
        if n >= MAX_LINES {
            return Err(OfferError::TooLarge);
        }
        if let Some(m) = line.strip_prefix("m=") {
            media += 1;
            if media > MAX_MEDIA {
                return Err(OfferError::TooLarge);
            }
            match m.split(' ').next() {
                Some("video") => kinds.video = true,
                Some("audio") => kinds.audio = true,
                _ => {}
            }
        }
    }
    if media == 0 {
        return Err(OfferError::Malformed("it has no media section"));
    }
    if !kinds.video && !kinds.audio {
        return Err(OfferError::NoMedia);
    }
    Ok(kinds)
}

/// The `a=mid` of the first video and the first audio section of an SDP.
#[must_use]
pub fn first_mids(sdp: &str) -> (Option<String>, Option<String>) {
    let (mut video, mut audio) = (None, None);
    let mut kind = "";
    for line in sdp.lines() {
        if let Some(m) = line.strip_prefix("m=") {
            kind = m.split(' ').next().unwrap_or("");
        } else if let Some(mid) = line.strip_prefix("a=mid:") {
            let mid = mid.trim();
            match kind {
                "video" if video.is_none() => video = Some(mid.to_owned()),
                "audio" if audio.is_none() => audio = Some(mid.to_owned()),
                _ => {}
            }
        }
    }
    (video, audio)
}

/// One H.264 payload type the answer accepted: `(packetization-mode, profile-level-id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H264Option {
    /// The payload type number.
    pub pt: u8,
    /// `packetization-mode` (1: FU-A and STAP-A allowed).
    pub mode: u8,
    /// `profile-level-id` (`0x42e01f` and the like).
    pub profile_level_id: u32,
}

/// The profile of `profile-level-id`, ordered by what a decoder of it can decode.
fn rank(profile_level_id: u32) -> u8 {
    let idc = (profile_level_id >> 16) as u8;
    let constraints = (profile_level_id >> 8) as u8;
    match idc {
        // Constrained baseline (constraint_set1) decodes the least.
        66 if constraints & 0x40 != 0 => 1,
        66 => 2,
        77 => 3,
        88 => 3,
        100 => 4,
        _ => 5,
    }
}

/// The payload type to send the stream's H.264 with: packetization mode 1 (an access unit
/// of a broadcast stream does not fit single NAL mode), the source's own profile when the
/// browser accepted it, else the most capable profile it accepted. `None` when the answer
/// has no H.264 with packetization mode 1. `source` is the `profile-level-id` of the stream
/// (from its SPS), when known.
#[must_use]
pub fn pick_h264(options: &[H264Option], source: Option<u32>) -> Option<H264Option> {
    let usable = options.iter().filter(|o| o.mode == 1);
    if let Some(src) = source {
        let same = usable.clone().find(|o| {
            (o.profile_level_id >> 16) == (src >> 16) && rank(o.profile_level_id) == rank(src)
        });
        if same.is_some() {
            return same.copied();
        }
    }
    usable.max_by_key(|o| rank(o.profile_level_id)).copied()
}

/// Whether a browser that accepted `chosen` is expected to decode a stream of profile
/// `source`: the same or a more capable profile.
#[must_use]
pub fn profile_fits(chosen: u32, source: u32) -> bool {
    rank(chosen) >= rank(source)
}

/// The `profile-level-id` of an H.264 SPS NAL unit (header byte included).
#[must_use]
pub fn sps_profile_level_id(sps: &[u8]) -> Option<u32> {
    let b = sps.get(1..4)?;
    Some((u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]))
}

/// A readable name of a `profile-level-id`.
#[must_use]
pub fn profile_name(profile_level_id: u32) -> &'static str {
    match rank(profile_level_id) {
        1 => "Constrained Baseline",
        2 => "Baseline",
        3 => "Main",
        4 => "High",
        _ => "High 10/4:2:2/4:4:4",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
        a=group:BUNDLE 0 1\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 97\r\nc=IN IP4 0.0.0.0\r\n\
        a=mid:0\r\na=recvonly\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=recvonly\r\n";

    #[test]
    fn offers_are_bounded_and_shaped() {
        assert_eq!(
            check_offer(CHROME),
            Ok(OfferKinds {
                video: true,
                audio: true
            })
        );
        assert_eq!(
            check_offer(&"v=0\r\n".repeat(20_000)),
            Err(OfferError::TooLarge)
        );
        let many = format!("v=0\r\n{}", "a=x\r\n".repeat(MAX_LINES));
        assert_eq!(check_offer(&many), Err(OfferError::TooLarge));
        let sections = format!("v=0\r\n{}", "m=video 9 X 96\r\n".repeat(MAX_MEDIA + 1));
        assert_eq!(check_offer(&sections), Err(OfferError::TooLarge));
        assert!(matches!(
            check_offer("hello"),
            Err(OfferError::Malformed(_))
        ));
        assert!(matches!(
            check_offer("v=0\r\ns=-\r\n"),
            Err(OfferError::Malformed(_))
        ));
        assert!(matches!(
            check_offer("v=0\r\nm=video\0"),
            Err(OfferError::Malformed(_))
        ));
        assert_eq!(
            check_offer("v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n"),
            Err(OfferError::NoMedia)
        );
        assert_eq!(
            check_offer("v=0\r\nm=audio 9 X 111\r\n"),
            Ok(OfferKinds {
                video: false,
                audio: true
            })
        );
    }

    fn opt(pt: u8, mode: u8, profile_level_id: u32) -> H264Option {
        H264Option {
            pt,
            mode,
            profile_level_id,
        }
    }

    #[test]
    fn the_source_profile_wins_else_the_most_capable() {
        let chrome = [
            opt(102, 1, 0x42001f),
            opt(127, 0, 0x42001f),
            opt(108, 1, 0x42e01f),
            opt(123, 1, 0x4d001f),
            opt(114, 1, 0x64001f),
        ];
        assert_eq!(pick_h264(&chrome, Some(0x640028)).map(|o| o.pt), Some(114));
        assert_eq!(pick_h264(&chrome, Some(0x4d401f)).map(|o| o.pt), Some(123));
        assert_eq!(pick_h264(&chrome, Some(0x42c01e)).map(|o| o.pt), Some(108));
        assert_eq!(pick_h264(&chrome, None).map(|o| o.pt), Some(114));
        // Firefox: constrained baseline and baseline only.
        let firefox = [
            opt(126, 1, 0x42e01f),
            opt(97, 0, 0x42e01f),
            opt(105, 1, 0x42001f),
        ];
        let pick = pick_h264(&firefox, Some(0x640028)).unwrap();
        assert_eq!(pick.pt, 105);
        assert!(!profile_fits(pick.profile_level_id, 0x640028));
        assert!(profile_fits(pick.profile_level_id, 0x42e01e));
        // Single NAL mode only: nothing usable.
        assert_eq!(pick_h264(&[opt(97, 0, 0x42e01f)], None), None);
    }

    #[test]
    fn mids_of_the_first_sections() {
        assert_eq!(
            first_mids(CHROME),
            (Some("0".to_owned()), Some("1".to_owned()))
        );
        assert_eq!(
            first_mids("v=0\r\nm=audio 9 X 111\r\na=mid:a\r\n"),
            (None, Some("a".to_owned()))
        );
    }

    #[test]
    fn sps_profile() {
        assert_eq!(
            sps_profile_level_id(&[0x67, 0x64, 0x00, 0x28, 0xac]),
            Some(0x640028)
        );
        assert_eq!(sps_profile_level_id(&[0x67, 0x64]), None);
        assert_eq!(profile_name(0x640028), "High");
        assert_eq!(profile_name(0x42e01f), "Constrained Baseline");
    }
}
