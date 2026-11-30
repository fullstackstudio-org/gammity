//! One keyframe as a tiny MP4 (video thumbnails, task 16.9).
//!
//! [`keyframe_mp4`] takes a fragment of the kind [`KeyframeGrabber`](crate::KeyframeGrabber)
//! and [`first_fragment`](crate::first_fragment) produce (PAT/PMT, then the video packets from
//! a keyframe on) and wraps the first picture, as it is (no decoding, no scaling, no
//! `ffmpeg`), into a fragmented MP4: `ftyp`, `moov` (the same init segment the CMAF packager
//! writes, with `avcC` or `hvcC` from the parameter sets in the keyframe), and one `moof` +
//! `mdat` with the single sample. Players and `ffprobe` see a file of one frame whose
//! presentation time is zero.
//!
//! H.264 and HEVC only. A keyframe without parameter sets in the stream cannot be wrapped
//! (the decoder configuration would be missing): the caller gets [`ThumbError::NoParameterSets`].

use bytes::Bytes;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Codec, StreamKind};

use super::boxes::{FLAGS_SYNC, SampleInfo, init_segment, media_segment};
use super::{Source, Track, codec_name};
use crate::demux::{Pes, PesDemux};
use crate::psi::PsiTracker;

/// Duration of the one sample (a 25 fps frame on the 90 kHz clock).
const SAMPLE_DURATION: u32 = 3600;
/// Largest keyframe picture accepted.
const MAX_PICTURE: usize = 16 << 20;
/// The time scale of the track.
const TIMESCALE: u32 = 90_000;

/// Why a fragment could not be wrapped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ThumbError {
    /// The fragment has no PAT/PMT, or the program has no video.
    #[error("the fragment has no video program")]
    NoProgram,
    /// The video is not H.264 or HEVC.
    #[error("{0} cannot be wrapped (H.264 and HEVC only)")]
    UnsupportedCodec(String),
    /// No complete picture in the fragment.
    #[error("the fragment holds no complete picture")]
    NoPicture,
    /// The picture comes without SPS/PPS (VPS/SPS/PPS), so it cannot be described.
    #[error("the keyframe carries no parameter sets")]
    NoParameterSets,
}

/// Wraps the first picture of `fragment` (whole TS packets, PAT/PMT first) into an MP4.
///
/// # Errors
///
/// See [`ThumbError`].
pub fn keyframe_mp4(fragment: &[Bytes]) -> Result<Bytes, ThumbError> {
    let mut psi = PsiTracker::new();
    let mut media: Vec<&[u8; TS_PACKET_SIZE]> = Vec::new();
    for part in fragment {
        for raw in part.as_chunks::<TS_PACKET_SIZE>().0 {
            let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
            if psi.is_psi_pid(pid) {
                psi.push(raw);
            } else {
                media.push(raw);
            }
        }
    }
    let pmt = psi.pmt().ok_or(ThumbError::NoProgram)?;
    let video = pmt
        .streams
        .iter()
        .find(|s| s.kind() == StreamKind::Video)
        .ok_or(ThumbError::NoProgram)?;
    let source = match video.codec() {
        Codec::H264 => Source::H264,
        Codec::Hevc => Source::Hevc,
        other => return Err(ThumbError::UnsupportedCodec(codec_name(other))),
    };
    let pid = video.pid;

    let mut demux = PesDemux::new();
    demux.set_pids(&[(pid, MAX_PICTURE)]);
    let mut pes: Vec<Pes> = Vec::new();
    for raw in media {
        demux.push(raw, &mut pes);
    }
    demux.flush(pid, &mut pes);

    let mut track = Track::new(pid, "video".into(), source, None);
    // The picture is the first PES with a time stamp; parameter sets of the other PES (and
    // of the keyframe itself) feed the decoder configuration.
    let mut first = None;
    for p in pes.iter().filter(|p| p.pid == pid) {
        track.push_pes(p);
        if first.is_none() && !track.samples.is_empty() {
            first = Some(track.samples.remove(0));
        }
    }
    let sample = first.ok_or(ThumbError::NoPicture)?;
    let entry = track.entry().ok_or(ThumbError::NoParameterSets)?;

    let init = init_segment(&entry, TIMESCALE, None);
    let info = SampleInfo {
        duration: SAMPLE_DURATION,
        size: u32::try_from(sample.data.len()).map_err(|_| ThumbError::NoPicture)?,
        flags: FLAGS_SYNC,
        cts_offset: 0,
    };
    let media = media_segment(1, 0, &[info], &sample.data, true);
    // `media_segment` starts with `styp`, which belongs to segments of a stream, not to a file.
    let styp = media
        .get(..4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .filter(|n| media.get(4..8) == Some(b"styp") && *n <= media.len())
        .unwrap_or(0);
    let mut out = Vec::with_capacity(init.len() + media.len() - styp);
    out.extend_from_slice(&init);
    out.extend_from_slice(&media[styp..]);
    Ok(Bytes::from(out))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::PathBuf;

    use super::*;
    use crate::first_fragment;
    use crate::mp4check::{check_fragment, check_init, check_length_prefixed, parse_boxes};

    fn fixture(name: &str) -> Bytes {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(name);
        Bytes::from(std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
    }

    fn wrap(name: &str) -> Bytes {
        let fragment = first_fragment(&fixture(name), 4 << 20).expect("fragment");
        keyframe_mp4(&fragment).expect("mp4")
    }

    #[test]
    fn an_h264_keyframe_becomes_a_valid_one_frame_mp4() {
        let mp4 = wrap("h264_aac_spts.ts");
        let init = check_init(&mp4).unwrap();
        assert_eq!(init.sample_entry, "avc1");
        assert_eq!(init.handler, "vide");
        assert_eq!(init.timescale, 90_000);
        let frag = check_fragment(&mp4).unwrap();
        assert_eq!(frag.sizes.len(), 1);
        assert_eq!(frag.base_time, 0);
        assert_eq!(frag.cts, vec![0]);
        // A sync sample ("depends on no other", not a non-sync sample).
        assert_eq!(frag.flags[0] & 0x0001_0000, 0);
        // The mdat payload is a run of whole NAL units (length prefixed).
        let boxes = parse_boxes(&mp4, 0).unwrap();
        let mdat = boxes.iter().find(|b| b.kind == "mdat").unwrap();
        let payload = &mp4[mdat.offset + 8..mdat.offset + mdat.size];
        assert!(check_length_prefixed(payload).unwrap() >= 1);
        // The file is ftyp, moov, moof, mdat: no `styp`.
        let kinds: Vec<&str> = boxes.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["ftyp", "moov", "moof", "mdat"]);
    }

    #[test]
    fn an_hevc_keyframe_becomes_a_valid_one_frame_mp4() {
        let mp4 = wrap("hevc_ac3_spts.ts");
        let init = check_init(&mp4).unwrap();
        assert_eq!(init.sample_entry, "hvc1");
        let frag = check_fragment(&mp4).unwrap();
        assert_eq!(frag.sizes.len(), 1);
        assert_eq!(frag.durations, vec![SAMPLE_DURATION]);
    }

    #[test]
    fn other_codecs_and_empty_input_are_refused() {
        let mpeg2 = fixture("mpeg2_mp2_spts.ts");
        let whole = Bytes::from(mpeg2.to_vec());
        assert!(matches!(
            keyframe_mp4(std::slice::from_ref(&whole)),
            Err(ThumbError::UnsupportedCodec(_))
        ));
        assert_eq!(keyframe_mp4(&[]), Err(ThumbError::NoProgram));
        assert_eq!(
            keyframe_mp4(&[Bytes::from(vec![0u8; 188])]),
            Err(ThumbError::NoProgram)
        );
    }

    #[test]
    fn a_fragment_without_video_packets_has_no_picture() {
        let fragment = first_fragment(&fixture("h264_aac_spts.ts"), 4 << 20).unwrap();
        // The PAT/PMT alone.
        assert_eq!(
            keyframe_mp4(&fragment[..1]),
            Err(ThumbError::NoPicture),
            "PSI only"
        );
    }

    /// `ffprobe` (when installed) opens both files and counts exactly one frame.
    #[test]
    fn ffprobe_sees_one_frame() {
        for (name, codec) in [("h264_aac_spts.ts", "h264"), ("hevc_ac3_spts.ts", "hevc")] {
            let dir =
                std::env::temp_dir().join(format!("gammity-thumb-{}-{codec}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("thumb.mp4");
            std::fs::write(&file, wrap(name)).unwrap();
            let out = std::process::Command::new("ffprobe")
                .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
                .args([
                    "-show_entries",
                    "stream=codec_name,nb_read_frames",
                    "-of",
                    "csv=p=0",
                ])
                .arg(&file)
                .output();
            let _ = std::fs::remove_dir_all(&dir);
            let Ok(out) = out else {
                eprintln!("ffprobe not installed, skipping");
                return;
            };
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "ffprobe failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(text.trim(), format!("{codec},1"), "{name}");
        }
    }
}
