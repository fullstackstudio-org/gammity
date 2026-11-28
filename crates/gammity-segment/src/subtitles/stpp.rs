//! TTML in fragmented MP4 (ISO/IEC 14496-30, sample entry `stpp`, IMSC1 text profile), for
//! DASH.
//!
//! Like [`super::wvtt`] the track timescale is 90 kHz, so segment times are the output
//! timeline itself. A media segment holds one sync sample covering the whole segment: the
//! TTML document of its cues ([`super::ttml`], times on the media timeline).

use super::wvtt::init_with;
use super::{SubtitleSegment, SubtitleTrack, ttml};
use crate::cmaf::boxes::{FLAGS_SYNC, SampleInfo, media_segment};

/// The codecs string of the track: TTML, IMSC1 text profile.
pub const CODECS: &str = "stpp.ttml.im1t";

/// The init segment of a TTML text track: handler `subt`, a `sthd` media header and an
/// `stpp` sample entry with the TTML namespace (no schema location or auxiliary MIME
/// types).
#[must_use]
pub fn init(track: &SubtitleTrack) -> Vec<u8> {
    init_with(track, b"subt", b"sthd", |w| {
        w.begin(b"stpp");
        w.zeros(6);
        w.u16(1); // data_reference_index
        w.bytes(ttml::TTML_NAMESPACE.as_bytes());
        w.u8(0); // end of namespace
        w.u8(0); // schema_location (empty)
        w.u8(0); // auxiliary_mime_types (empty)
        w.end();
    })
}

/// The media segment of track index `track` for `segment`: one sample of the segment's
/// duration holding the TTML document (`tfdt` = the segment start on the output timeline).
/// `language` is the RFC 5646 tag of the track, for `xml:lang`.
#[must_use]
pub fn media(segment: &SubtitleSegment, track: usize, language: Option<&str>) -> Vec<u8> {
    let doc = ttml::document(segment.track_cues(track), segment.local_start, language);
    let info = SampleInfo {
        duration: u32::try_from(segment.duration_90k.max(1)).unwrap_or(u32::MAX),
        size: u32::try_from(doc.len()).unwrap_or(u32::MAX),
        flags: FLAGS_SYNC,
        cts_offset: 0,
    };
    media_segment(
        segment.sequence as u32,
        segment.local_start,
        &[info],
        doc.as_bytes(),
        false,
    )
}
