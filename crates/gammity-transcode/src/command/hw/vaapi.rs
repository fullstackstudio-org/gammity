//! VAAPI (Intel and AMD through Mesa): VAAPI filters and encoders (`h264_vaapi`,
//! `hevc_vaapi`). The filters also serve the AMF family, which encodes from system memory.
//!
//! Filters (ffmpeg 8.0 `vaapi_vpp.c` and the filters on it): `scale_vaapi` (size,
//! aspect-keeping modes and the output format; its input region is the frame's crop, so a
//! generic `crop` before it is applied on the device), `deinterlace_vaapi`
//! (`rate=frame|field`, `auto=1` leaves progressive frames alone), `pad_vaapi`.
//!
//! Encoder options (`vaapi_encode.h`, `vaapi_encode_h264.c`, `vaapi_encode_h265.c`):
//! `-rc_mode CBR|VBR|CQP` with `-b`, `-maxrate`, `-bufsize` (CBR and VBR write HRD
//! parameters; H.264 also the buffering-period and picture-timing SEI by default); `crf` maps
//! to CQP with `-qp` (ICQ and QVBR exist on some drivers only); presets map to
//! `-compression_level` (1 best quality .. 7 fastest, driver-specific); a forced keyframe is
//! always an IDR picture. VAAPI has no reference-count option and no interlaced encoding.

use gammity_config::model::RateControl;

use super::{Encode, Keep, Scale};
use crate::command::filters::DeintPlan;
use crate::command::video::opt;
use crate::command::{BuildError, BuildNote};
use crate::probe::Capabilities;

/// `scale_vaapi=...`.
pub(super) fn scale(s: &Scale) -> String {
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
    format!("scale_vaapi={}", parts.join(":"))
}

/// `deinterlace_vaapi`; `None` when the build has none. The parity comes from the frames.
pub(super) fn deinterlace(caps: &Capabilities, plan: &DeintPlan, field: bool) -> Option<String> {
    caps.has_filter("deinterlace_vaapi").then(|| {
        format!(
            "deinterlace_vaapi=rate={}:auto={}",
            if field { "field" } else { "frame" },
            u8::from(plan.deint == "interlaced")
        )
    })
}

/// The profile names of the VAAPI encoders.
fn profile(name: &str) -> &str {
    match name {
        "baseline" => "constrained_baseline",
        other => other,
    }
}

/// The VAAPI options of one rendition.
pub(super) fn encode(
    e: &Encode<'_>,
    args: &mut Vec<String>,
    notes: &mut Vec<BuildNote>,
) -> Result<(), BuildError> {
    let v = e.v;
    if v.interlace.is_some() {
        return Err(e.unsupported("interlaced output on VAAPI"));
    }
    e.no_capped_crf()?;
    if let Some(step) = e.preset_step()? {
        opt(args, "compression_level", 8 - step);
    }
    if let Some(p) = e.profile() {
        opt(args, "profile", profile(p));
    }
    if let Some(l) = &v.level {
        opt(args, "level", l);
    }
    match e.rc.mode {
        RateControl::Cbr => {
            opt(args, "rc_mode", "CBR");
            e.bitrate_args(args);
        }
        RateControl::Vbr => {
            opt(args, "rc_mode", "VBR");
            e.bitrate_args(args);
        }
        RateControl::Crf => {
            opt(args, "rc_mode", "CQP");
            if let Some(crf) = e.rc.crf {
                // av1_vaapi has no `qp`: it reads the constant qindex from `global_quality`.
                if e.av1() {
                    opt(args, "global_quality", Encode::av1_qindex(crf));
                } else {
                    opt(args, "qp", crf);
                }
            }
        }
    }
    if v.refs.is_some() {
        notes.push(BuildNote::Ignored {
            setting: "refs",
            reason: "the VAAPI encoders take the reference structure from the driver",
        });
    }
    if let Some(n) = v.b_frames {
        opt(args, "bf", n);
    }
    e.keyframe_args(args);
    Ok(())
}
