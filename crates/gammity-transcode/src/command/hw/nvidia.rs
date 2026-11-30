//! NVIDIA: CUDA filters and NVENC (`h264_nvenc`, `hevc_nvenc`).
//!
//! Decoding is `-hwaccel cuda -hwaccel_output_format cuda` (NVDEC), frames stay CUDA frames.
//! Filters: `scale_cuda` (size, aspect-keeping modes and the output format; it reads the
//! frame's crop fields, so it must not pass frames through after a crop), `bwdif_cuda` or
//! `yadif_cuda` (same options as the CPU deinterlacers), `pad_cuda` (8-bit formats only).
//!
//! NVENC options (ffmpeg 8.0 `nvenc_h264.c`, `nvenc_hevc.c`): presets `p1`..`p7`; `-rc cbr`
//! with `-cbr_padding 1` writes filler data and the buffering-period SEI of a CBR HRD;
//! `-rc vbr` with `-cq` and `-b 0` is the constant-quality mode; `-no-scenecut 1` stops scene
//! cut keyframes, `-forced-idr 1` turns forced keyframes into IDR pictures; `-flags +ildct`
//! encodes fields (where the GPU supports field encoding; the field order comes from the
//! frames, set by `setfield`). MBAFF is not available.

use gammity_config::model::{Interlace, RateControl};

use super::{Encode, Keep, Scale};
use crate::command::BuildError;
use crate::command::filters::DeintPlan;
use crate::command::video::opt;
use crate::probe::Capabilities;

/// `scale_cuda=...`.
pub(super) fn scale(s: &Scale) -> String {
    let mut out = String::from("scale_cuda=");
    let mut parts = Vec::new();
    if let Some(w) = &s.w {
        parts.push(format!("w={w}"));
    }
    if let Some(h) = &s.h {
        parts.push(format!("h={h}"));
    }
    match s.keep {
        Keep::Exact => {}
        Keep::Decrease => {
            parts.push("force_original_aspect_ratio=decrease:force_divisible_by=2".into())
        }
        Keep::Increase => {
            parts.push("force_original_aspect_ratio=increase:force_divisible_by=2".into())
        }
    }
    parts.push(format!("format={}", s.format));
    if s.after_crop {
        // Same size and format would pass the frame through with its crop fields unapplied.
        parts.push("passthrough=0".into());
    }
    out.push_str(&parts.join(":"));
    out
}

/// `bwdif_cuda` (or `yadif_cuda`) with the options of the CPU deinterlacer; `None` when the
/// build has neither.
pub(super) fn deinterlace(caps: &Capabilities, plan: &DeintPlan, field: bool) -> Option<String> {
    let name = ["bwdif_cuda", "yadif_cuda"]
        .into_iter()
        .find(|n| caps.has_filter(n))?;
    Some(format!(
        "{name}=mode={}:parity={}:deint={}",
        if field { "send_field" } else { "send_frame" },
        plan.parity,
        plan.deint
    ))
}

/// The NVENC options of one rendition.
pub(super) fn encode(e: &Encode<'_>, args: &mut Vec<String>) -> Result<(), BuildError> {
    let v = e.v;
    let preset = e.preset_step()?.unwrap_or(4);
    opt(args, "preset", format!("p{preset}"));
    if let Some(p) = e.profile() {
        opt(args, "profile", p);
    }
    if let Some(l) = &v.level {
        opt(args, "level", l);
    }
    match e.rc.mode {
        RateControl::Cbr => {
            opt(args, "rc", "cbr");
            e.bitrate_args(args);
            // Filler data and the buffering-period SEI: a CBR stream with an HRD.
            opt(args, "cbr_padding", 1);
        }
        RateControl::Vbr => {
            opt(args, "rc", "vbr");
            e.bitrate_args(args);
        }
        RateControl::Crf => {
            opt(args, "rc", "vbr");
            if let Some(crf) = e.rc.crf {
                opt(args, "cq", crf);
            }
            // Without a target the constant-quality mode is not capped by an average rate.
            opt(args, "b", 0);
            e.bitrate_args(args);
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
        Some(Interlace::Mbaff) => return Err(e.unsupported("mbaff on NVENC")),
        None => {}
    }
    opt(args, "no-scenecut", 1);
    e.keyframe_args(args);
    opt(args, "forced-idr", 1);
    Ok(())
}
