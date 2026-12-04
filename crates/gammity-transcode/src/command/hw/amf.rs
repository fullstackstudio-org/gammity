//! AMD AMF encoders (`h264_amf`, `hevc_amf`, `av1_amf`).
//!
//! On Linux the AMF encoders read frames from system memory (`nv12`, `yuv420p`, `p010`; ffmpeg
//! 8.0 `amfenc.c` takes VAAPI frames nowhere), so the family decodes and filters through VAAPI
//! on the card's render node and downloads each rendition once before its encoder (a hop the
//! status lists), or runs the filters on the CPU when the source is decoded in software. The
//! default for AMD cards stays the VAAPI family, which `hw: "auto"` tries first.
//!
//! Options (`amfenc_h264.c`, `amfenc_hevc.c`): `-quality speed|balanced|quality`;
//! `-rc cbr|vbr_peak|vbr_latency|cqp`; CBR with `-enforce_hrd 1 -filler_data 1`; `crf` maps
//! to CQP with `-qp_i`/`-qp_p` (and `-qp_b` for H.264); `-forced_idr 1` makes forced keyframes
//! IDR pictures. The HEVC encoder has no B-frames option; neither has interlaced encoding.

use gammity_config::model::{RateControl, VideoCodec};

use super::Encode;
use crate::command::BuildError;
use crate::command::video::opt;

/// The profile names of the AMF encoders.
fn profile(name: &str) -> &str {
    match name {
        "baseline" => "constrained_baseline",
        other => other,
    }
}

/// The AMF options of one rendition.
pub(super) fn encode(e: &Encode<'_>, args: &mut Vec<String>) -> Result<(), BuildError> {
    let v = e.v;
    if v.interlace.is_some() {
        return Err(e.unsupported("interlaced output on AMF"));
    }
    if v.b_frames.is_some() && v.codec == VideoCodec::Hevc {
        return Err(e.unsupported("b_frames on the AMF HEVC encoder"));
    }
    e.no_capped_crf()?;
    if let Some(step) = e.preset_step()? {
        let quality = match step {
            1 | 2 => "speed",
            3..=5 => "balanced",
            _ => "quality",
        };
        opt(args, "quality", quality);
    }
    if let Some(p) = e.profile() {
        opt(args, "profile", profile(p));
    }
    if let Some(l) = &v.level {
        opt(args, "level", l);
    }
    match e.rc.mode {
        RateControl::Cbr => {
            opt(args, "rc", "cbr");
            e.bitrate_args(args);
            opt(args, "enforce_hrd", 1);
            opt(args, "filler_data", 1);
        }
        RateControl::Vbr => {
            opt(
                args,
                "rc",
                if e.rc.max.is_some() {
                    "vbr_peak"
                } else {
                    "vbr_latency"
                },
            );
            e.bitrate_args(args);
        }
        RateControl::Crf => {
            opt(args, "rc", "cqp");
            if let Some(crf) = e.rc.crf {
                // av1_amf takes the quantiser as an AV1 qindex (0 to 255).
                let qp = if e.av1() {
                    Encode::av1_qindex(crf)
                } else {
                    crf
                };
                opt(args, "qp_i", qp);
                opt(args, "qp_p", qp);
                if v.codec == VideoCodec::H264 {
                    opt(args, "qp_b", qp);
                }
            }
        }
    }
    if let Some(n) = v.refs {
        opt(args, "refs", n);
    }
    if let Some(n) = v.b_frames {
        opt(args, "bf", n);
    }
    e.keyframe_args(args);
    // av1_amf has no `forced_idr`: a forced AV1 keyframe is a key frame already.
    if !e.av1() {
        opt(args, "forced_idr", 1);
    }
    Ok(())
}
