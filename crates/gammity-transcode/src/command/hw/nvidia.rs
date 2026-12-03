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
//!
//! ffmpeg 4.4 (Ubuntu 22.04, built against nv-codec-headers 11.1, the newest NVENC API a
//! Kepler GPU on the legacy 470 driver accepts) differs from 8.x; the probe reads which
//! options the build takes (`Capabilities::filter_takes`, `encoder_takes`) and the builder
//! adapts, checked against `ffmpeg -h filter=scale_cuda` and `-h encoder=h264_nvenc` of 4.4.2:
//! - `scale_cuda` has no `format` (no pixel format conversion on the device; NVDEC delivers
//!   `nv12` for 8-bit sources, which NVENC takes); it cannot
//!   apply the crop fields of a frame either, so a rendition that needs a device crop or a
//!   10-bit conversion is encoded on the CPU ([`legacy_scaler`]).
//! - there is no `pad_cuda` and no `bwdif_cuda` (the builder already falls back to a CPU pad
//!   and `yadif_cuda`).
//! - `h264_nvenc` has no `cbr_padding`: the CBR stream is encoded with `-rc cbr` alone.
//!   `preset` (p1 to p7), `rc`, `cq`, `no-scenecut` and `forced-idr` exist in both.

use gammity_config::model::{Interlace, RateControl};

use super::{Encode, Keep, Scale};
use crate::command::BuildError;
use crate::command::filters::DeintPlan;
use crate::command::video::opt;
use crate::probe::Capabilities;

/// Whether this ffmpeg's `scale_cuda` is the old one (4.4): no `format` option, so it cannot
/// convert pixel formats, and no way to apply a crop. Builds without the filter (or whose
/// options were not probed) count as current.
pub(super) fn legacy_scaler(caps: &Capabilities) -> bool {
    !caps.filter_takes("scale_cuda", "format")
}

/// `scale_cuda=...`. Options the build lacks are left out (see the module docs).
pub(super) fn scale(caps: &Capabilities, s: &Scale) -> String {
    let divisible = caps.filter_takes("scale_cuda", "force_divisible_by");
    let mut parts = Vec::new();
    if let Some(w) = &s.w {
        parts.push(format!("w={w}"));
    }
    if let Some(h) = &s.h {
        parts.push(format!("h={h}"));
    }
    match s.keep {
        Keep::Exact => {}
        Keep::Decrease | Keep::Increase => {
            let how = if s.keep == Keep::Decrease {
                "decrease"
            } else {
                "increase"
            };
            parts.push(if divisible {
                format!("force_original_aspect_ratio={how}:force_divisible_by=2")
            } else {
                format!("force_original_aspect_ratio={how}")
            });
        }
    }
    if caps.filter_takes("scale_cuda", "format") {
        parts.push(format!("format={}", s.format));
    }
    if s.after_crop {
        // Same size and format would pass the frame through with its crop fields unapplied.
        parts.push("passthrough=0".into());
    }
    if parts.is_empty() {
        // A scaler without anything to do (a format-only scaler on a build that cannot
        // convert): the frames pass through.
        return "scale_cuda".into();
    }
    format!("scale_cuda={}", parts.join(":"))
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
    // av1_nvenc has no profile option: it writes the main profile (8 and 10 bits).
    if let Some(p) = e.profile().filter(|_| !e.av1()) {
        opt(args, "profile", p);
    }
    if let Some(l) = &v.level {
        opt(args, "level", l);
    }
    match e.rc.mode {
        RateControl::Cbr => {
            opt(args, "rc", "cbr");
            e.bitrate_args(args);
            // Filler data and the buffering-period SEI: a CBR stream with an HRD (newer
            // ffmpeg; 4.4 has no such option).
            if e.caps.encoder_takes(e.encoder, "cbr_padding") {
                opt(args, "cbr_padding", 1);
            }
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
