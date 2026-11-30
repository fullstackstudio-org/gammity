//! Intel Quick Sync: `vpp_qsv` and the QSV encoders (`h264_qsv`, `hevc_qsv`).
//!
//! The QSV device is created on top of a VAAPI device on the render node, which also lets the
//! graph map frames to VAAPI and back (`hwmap`, no copy) for what `vpp_qsv` cannot do: `fit`
//! (padding) and `crop` (an aspect-keeping scale). Decoding uses the QSV decoders
//! (`h264_qsv`, `hevc_qsv`, `mpeg2_qsv`) with `-hwaccel qsv`.
//!
//! `vpp_qsv` (ffmpeg 8.0 `vf_vpp_qsv.c`): crop with `cw`, `ch`, `cx`, `cy`; size with `w`, `h`
//! (expressions over `iw`, `ih`); `format`; deinterlacing with `deinterlace=2` (advanced) and
//! `rate=frame|field`. The deinterlacer follows the frames' field flags, so `adaptive` and `on`
//! behave the same.
//!
//! Encoder options (`qsvenc.c`): the rate control follows from the rates (`maxrate` equal to
//! `b` is CBR, `global_quality` alone is ICQ, `b` plus `global_quality` is QVBR); presets
//! `veryfast`..`veryslow`; `-forced_idr 1` makes forced keyframes IDR pictures;
//! `-adaptive_i 0 -adaptive_b 0` stop scene-change frame decisions; `-flags +ildct` encodes
//! fields. Levels are numbers (`41` for H.264 4.1, `123` for HEVC 4.1).

use gammity_config::model::{Crop, Interlace, RateControl, VideoCodec};

use super::{Encode, Keep, Scale};
use crate::command::BuildError;
use crate::command::filters::DeintPlan;
use crate::command::video::opt;
use crate::probe::Capabilities;

/// `vpp_qsv=...` (the caller never asks it to keep the aspect: that goes through VAAPI).
pub(super) fn scale(s: &Scale) -> String {
    debug_assert_eq!(s.keep, Keep::Exact);
    let mut parts = Vec::new();
    if let Some(w) = &s.w {
        parts.push(format!("w={w}"));
    }
    if let Some(h) = &s.h {
        parts.push(format!("h={h}"));
    }
    parts.push(format!("format={}", s.format));
    format!("vpp_qsv={}", parts.join(":"))
}

/// The shared crop, done by the VPP (real pixels, so every branch sees the cropped picture).
pub(super) fn crop(c: &Crop) -> String {
    format!(
        "vpp_qsv=cw={}:ch={}:cx={}:cy={}",
        c.width, c.height, c.x, c.y
    )
}

/// The VPP deinterlacer; `None` when the build has no `vpp_qsv`.
pub(super) fn deinterlace(caps: &Capabilities, _plan: &DeintPlan, field: bool) -> Option<String> {
    caps.has_filter("vpp_qsv").then(|| {
        format!(
            "vpp_qsv=deinterlace=2:rate={}",
            if field { "field" } else { "frame" }
        )
    })
}

/// The level as the QSV encoders take it.
fn level(codec: VideoCodec, level: &str) -> Option<u32> {
    if level == "1b" {
        return Some(9);
    }
    let (major, minor) = match level.split_once('.') {
        Some((a, b)) => (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?),
        None => (level.parse::<u32>().ok()?, 0),
    };
    let idc = major * 10 + minor;
    Some(match codec {
        VideoCodec::Hevc => idc * 3,
        _ => idc,
    })
}

/// The QSV options of one rendition.
pub(super) fn encode(e: &Encode<'_>, args: &mut Vec<String>) -> Result<(), BuildError> {
    let v = e.v;
    let preset = match e.preset_step()? {
        None | Some(4) => "medium",
        Some(1 | 2) => "veryfast",
        Some(3) => "faster",
        Some(5) => "slow",
        Some(6) => "slower",
        Some(_) => "veryslow",
    };
    opt(args, "preset", preset);
    if let Some(p) = e.profile() {
        opt(args, "profile", p);
    }
    if let Some(l) = &v.level {
        let n = level(v.codec, l).ok_or_else(|| e.unsupported("this level"))?;
        opt(args, "level", n);
    }
    let rc = e.rc;
    match rc.mode {
        RateControl::Cbr => e.bitrate_args(args),
        RateControl::Vbr => {
            if let Some(b) = rc.bitrate {
                opt(args, "b", format!("{b}k"));
            }
            // A peak equal to the target would make the encoder pick CBR.
            if let Some(max) = rc.max.filter(|m| Some(*m) != rc.bitrate) {
                opt(args, "maxrate", format!("{max}k"));
                if let Some(buf) = rc.buffer {
                    opt(args, "bufsize", format!("{buf}k"));
                }
            }
        }
        RateControl::Crf => {
            // ICQ; with a peak rate QVBR (quality, capped by `b`).
            if let Some(max) = rc.max {
                opt(args, "b", format!("{max}k"));
            }
            if let Some(crf) = rc.crf {
                opt(args, "global_quality", crf);
            }
        }
    }
    if let Some(n) = v.refs {
        opt(args, "refs", n);
    }
    if let Some(n) = v.b_frames {
        opt(args, "bf", n);
    }
    match v.interlace {
        Some(Interlace::Tff | Interlace::Bff) => opt(args, "flags", "+ildct"),
        Some(Interlace::Mbaff) => return Err(e.unsupported("mbaff on QSV")),
        None => {}
    }
    opt(args, "adaptive_i", 0);
    opt(args, "adaptive_b", 0);
    e.keyframe_args(args);
    opt(args, "forced_idr", 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_numbers() {
        assert_eq!(level(VideoCodec::H264, "4.1"), Some(41));
        assert_eq!(level(VideoCodec::H264, "1b"), Some(9));
        assert_eq!(level(VideoCodec::H264, "5"), Some(50));
        assert_eq!(level(VideoCodec::Hevc, "4.1"), Some(123));
        assert_eq!(level(VideoCodec::Hevc, "6.2"), Some(186));
        assert_eq!(level(VideoCodec::Hevc, "x"), None);
    }
}
