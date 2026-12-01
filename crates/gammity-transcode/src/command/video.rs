//! Video of one rendition: the encoder, its settings and the keyframe rules.
//!
//! Every video option is scoped with `:v` so it can never reach an audio encoder. Settings the
//! encoder takes through a parameter string (`-x264-params`, `-x265-params`,
//! `-svtav1-params`) are collected into one string of `key=value` pairs built from numbers and
//! enums only. The user's `encoder_options` and then `extra_args` come last, as separate
//! `-key:v value` arguments; the parameter-list items of `extra_args` are merged into gammity's
//! string by key (the keys gammity owns never pass the allow-list).

use gammity_config::model::{Interlace, PixFmt, RateControl, Resize, VideoCodec, VideoEncode};

use super::filters::{self, ChainSpec};
use super::{BuildError, SourceFacts};
use crate::probe::{Av1TsStatus, Capabilities};
use crate::profile::{Gop, ResolvedTranscoder};

/// Backstop for the keyframe interval when the frame rate is not known: frames in a second at
/// the highest frame rate the configuration accepts.
const MAX_FPS: f64 = 240.0;

/// What `plan` needs from the surrounding transcoder.
pub(super) struct Context<'a> {
    pub transcoder: &'a ResolvedTranscoder,
    pub capabilities: &'a Capabilities,
    pub source: &'a SourceFacts,
    pub shared: &'a super::filters::Shared,
}

/// The result for one encoded rendition.
pub(super) struct EncodePlan {
    /// Position among the encoded renditions: the label `[v<ordinal>]` of its filter output.
    pub ordinal: usize,
    /// The ffmpeg encoder.
    pub encoder: &'static str,
    /// The filter chain of this rendition.
    pub chain: Vec<String>,
    /// The output options of the video stream (without `-map`).
    pub args: Vec<String>,
    /// What the builder decided about this rendition's video (for the status).
    pub notes: Vec<super::BuildNote>,
}

/// The software encoder of `codec`.
pub fn encoder_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "libx264",
        VideoCodec::Hevc => "libx265",
        VideoCodec::Mpeg2 => "mpeg2video",
        VideoCodec::Av1 => "libsvtav1",
    }
}

/// Adds `-name:v value`.
#[allow(clippy::needless_pass_by_value)] // call sites pass numbers and strings alike
pub(super) fn opt(args: &mut Vec<String>, name: &str, value: impl ToString) {
    args.push(format!("-{name}:v"));
    args.push(value.to_string());
}

/// The rate-control numbers of a rendition, in kbit/s and kbit.
pub(super) struct Rate {
    pub mode: RateControl,
    pub bitrate: Option<u32>,
    pub min: Option<u32>,
    pub max: Option<u32>,
    pub buffer: Option<u32>,
    pub crf: Option<u32>,
}

pub(super) fn rate(id: &str, v: &VideoEncode) -> Result<Rate, BuildError> {
    let mode = v.rc.unwrap_or(if v.bitrate_kbps.is_some() {
        RateControl::Vbr
    } else {
        RateControl::Crf
    });
    let buffer_for = |kbps: u32| {
        let ms = u64::from(v.buffer_ms.unwrap_or(2000));
        u32::try_from((u64::from(kbps) * ms / 1000).max(1)).unwrap_or(u32::MAX)
    };
    let need_bitrate = || {
        v.bitrate_kbps.ok_or_else(|| BuildError::MissingBitrate {
            rendition: id.to_owned(),
            rc: mode,
        })
    };
    let mut r = Rate {
        mode,
        bitrate: None,
        min: None,
        max: None,
        buffer: None,
        crf: None,
    };
    match mode {
        RateControl::Cbr => {
            let b = need_bitrate()?;
            r.bitrate = Some(b);
            r.min = Some(b);
            r.max = Some(b);
            r.buffer = Some(buffer_for(b));
        }
        RateControl::Vbr => {
            let b = need_bitrate()?;
            r.bitrate = Some(b);
            // Without a peak rate there is no buffer model, unless one was asked for: then the
            // peak is the target.
            if let Some(max) = v.max_bitrate_kbps {
                r.max = Some(max);
                r.buffer = Some(buffer_for(max));
            } else if v.buffer_ms.is_some() {
                r.max = Some(b);
                r.buffer = Some(buffer_for(b));
            }
        }
        RateControl::Crf => {
            r.crf = Some(v.crf.ok_or_else(|| BuildError::MissingCrf {
                rendition: id.to_owned(),
            })?);
            if let Some(max) = v.max_bitrate_kbps {
                r.max = Some(max);
                r.buffer = Some(buffer_for(max));
            }
        }
    }
    Ok(r)
}

/// `-b:v`, `-minrate:v`, `-maxrate:v`, `-bufsize:v`.
pub(super) fn rate_args(args: &mut Vec<String>, r: &Rate) {
    if let Some(b) = r.bitrate {
        opt(args, "b", format!("{b}k"));
    }
    if let Some(b) = r.min {
        opt(args, "minrate", format!("{b}k"));
    }
    if let Some(b) = r.max {
        opt(args, "maxrate", format!("{b}k"));
    }
    if let Some(b) = r.buffer {
        opt(args, "bufsize", format!("{b}k"));
    }
}

/// The x264/x265 preset names; `p1` to `p7` (the NVENC scale) map onto them.
pub(super) fn software_preset(
    codec: VideoCodec,
    id: &str,
    preset: Option<&str>,
) -> Result<String, BuildError> {
    let Some(preset) = preset else {
        return Ok("veryfast".into());
    };
    let mapped = match preset {
        "p1" => "ultrafast",
        "p2" => "superfast",
        "p3" => "veryfast",
        "p4" => "medium",
        "p5" => "slow",
        "p6" => "slower",
        "p7" => "veryslow",
        "ultrafast" | "superfast" | "veryfast" | "faster" | "fast" | "medium" | "slow"
        | "slower" | "veryslow" | "placebo" => preset,
        _ => {
            return Err(BuildError::InvalidPreset {
                rendition: id.to_owned(),
                preset: preset.to_owned(),
                codec,
            });
        }
    };
    Ok(mapped.to_owned())
}

/// The SVT-AV1 preset number (0 slowest, 13 fastest): a number as it is, a name or `pN` mapped.
fn svt_preset(id: &str, preset: Option<&str>) -> Result<u32, BuildError> {
    let Some(preset) = preset else {
        return Ok(10);
    };
    if let Ok(n) = preset.parse::<u32>()
        && n <= 13
    {
        return Ok(n);
    }
    let name = software_preset(VideoCodec::Av1, id, Some(preset))?;
    Ok(match name.as_str() {
        "ultrafast" => 12,
        "superfast" => 11,
        "veryfast" => 10,
        "faster" => 9,
        "fast" => 8,
        "medium" => 6,
        "slow" => 4,
        "slower" => 3,
        "veryslow" => 2,
        _ => 0,
    })
}

/// MPEG-2 profile and level names to the numbers ffmpeg takes.
fn mpeg2_profile(name: &str) -> Option<&'static str> {
    match name {
        "simple" => Some("5"),
        "main" => Some("4"),
        _ => None,
    }
}

fn mpeg2_level(name: &str) -> Option<&'static str> {
    match name {
        "low" => Some("10"),
        "main" => Some("8"),
        "high1440" => Some("6"),
        "high" => Some("4"),
        _ => None,
    }
}

/// How the keyframes are placed.
pub(super) struct KeyframePlan {
    /// `-g`: the interval, or the backstop for the forced keyframes.
    pub gop_frames: u32,
    /// Interval in frames (`gop_frames` setting): exact, no forced keyframes.
    pub exact: bool,
    /// Interval in seconds: forced on the source timeline.
    pub seconds: Option<f64>,
}

pub(super) fn keyframes(gop: Gop, fps: Option<f64>) -> KeyframePlan {
    match gop {
        Gop::Frames(n) => KeyframePlan {
            gop_frames: n.max(1),
            exact: true,
            seconds: None,
        },
        Gop::Seconds(s) => {
            // The forced keyframes decide; the encoder's own interval only has to be a bit
            // longer, so it never cuts first.
            let frames = (s * fps.unwrap_or(MAX_FPS)).ceil() + 1.0;
            KeyframePlan {
                gop_frames: frames.clamp(2.0, f64::from(u32::MAX)) as u32,
                exact: false,
                seconds: Some(s),
            }
        }
    }
}

/// `-force_key_frames` expression: a keyframe on the first frame, then on the first frame at or
/// after every multiple of `seconds` on the (source) timeline. With `-copyts` the clock starts
/// at the source's timestamps, so the grid is the same in every rendition.
pub(super) fn force_key_frames(seconds: f64) -> String {
    format!("expr:if(isnan(prev_forced_t),1,gte(t,(floor(prev_forced_t/{seconds})+1)*{seconds}))")
}

pub(super) fn unsupported(id: &str, what: &'static str, codec: VideoCodec) -> BuildError {
    BuildError::Unsupported {
        rendition: id.to_owned(),
        what,
        codec,
    }
}

/// Builds the chain and the output options of one encoded rendition.
#[allow(clippy::too_many_lines)] // one linear walk over the settings, per codec below
pub(super) fn plan(
    ctx: &Context<'_>,
    id: &str,
    v: &VideoEncode,
    ordinal: usize,
) -> Result<EncodePlan, BuildError> {
    let t = ctx.transcoder;
    let encoder = encoder_name(v.codec);
    if !ctx.capabilities.has_encoder(encoder) {
        return Err(BuildError::EncoderUnavailable {
            rendition: id.to_owned(),
            encoder,
        });
    }
    if v.codec == VideoCodec::Av1 && ctx.capabilities.av1_ts.status == Av1TsStatus::Unsupported {
        return Err(BuildError::Av1NotCarried);
    }
    // Settings the codec does not have.
    if v.codec == VideoCodec::Av1 && v.interlace.is_some() {
        return Err(unsupported(id, "interlaced output", v.codec));
    }
    if v.interlace == Some(Interlace::Mbaff) && v.codec != VideoCodec::H264 {
        return Err(unsupported(id, "mbaff", v.codec));
    }
    if v.b_frames.is_some() && v.codec == VideoCodec::Av1 {
        return Err(unsupported(id, "b_frames", v.codec));
    }
    if v.refs.is_some() && matches!(v.codec, VideoCodec::Mpeg2 | VideoCodec::Av1) {
        return Err(unsupported(id, "refs", v.codec));
    }
    let ten_bit = v.pix_fmt.is_some_and(PixFmt::is_10bit);
    if ten_bit && v.codec == VideoCodec::Mpeg2 {
        return Err(unsupported(id, "10-bit output", v.codec));
    }
    let rc = rate(id, v)?;
    if rc.mode == RateControl::Crf && v.codec == VideoCodec::Mpeg2 {
        return Err(unsupported(id, "rate control \"crf\"", v.codec));
    }

    // The frame rate the encoder will see, where it is known.
    let fps = v.fps.or(t.fps);
    let known_fps = fps.map(|f| f.as_f64()).or_else(|| {
        let source = ctx.source.fps?.as_f64();
        Some(if ctx.shared.doubles_rate {
            source * 2.0
        } else {
            source
        })
    });

    let chain = filters::rendition_chain(&ChainSpec {
        rendition: id,
        fps,
        width: v.width,
        height: v.height,
        resize: v.resize.unwrap_or(Resize::Fit),
        background: v.background.as_deref(),
        sar: v.sar.as_deref(),
        dar: v.dar.as_deref(),
        interlace: v.interlace,
        pix_fmt: if ten_bit { "yuv420p10le" } else { "yuv420p" },
        source: ctx.source,
    })?;

    let key = keyframes(t.gop, known_fps);
    let extra = super::resolve_extra(
        id,
        gammity_config::extra_args::Track::Video,
        gammity_config::extra_args::Family::software_video(v.codec),
        &v.extra_args,
        ":v",
    )?;
    let options = super::resolve_encoder_options(
        id,
        gammity_config::extra_args::Family::software_video(v.codec),
        &v.encoder_options,
    )?;
    let mut args = Vec::new();
    args.push("-c:v".to_owned());
    args.push(encoder.to_owned());
    let mut params: Vec<String> = Vec::new();
    let open = u8::from(t.open_gop);
    match v.codec {
        VideoCodec::H264 => {
            opt(
                &mut args,
                "preset",
                software_preset(v.codec, id, v.preset.as_deref())?,
            );
            if let Some(p) = &v.profile {
                opt(&mut args, "profile", p);
            }
            if let Some(l) = &v.level {
                opt(&mut args, "level", l);
            }
            rate_args(&mut args, &rc);
            if let Some(crf) = rc.crf {
                opt(&mut args, "crf", crf);
            }
            if let Some(n) = v.refs {
                opt(&mut args, "refs", n);
            }
            if let Some(n) = v.b_frames {
                opt(&mut args, "bf", n);
            }
            opt(&mut args, "sc_threshold", 0);
            params.push(format!("open-gop={open}"));
            if rc.mode == RateControl::Cbr {
                params.push("nal-hrd=cbr".into());
            }
            match v.interlace {
                Some(Interlace::Tff) => params.extend(["tff=1".into(), "pic-struct=1".into()]),
                Some(Interlace::Bff) => params.extend(["bff=1".into(), "pic-struct=1".into()]),
                // x264 codes interlaced pictures as MBAFF; `interlaced` is top field first.
                Some(Interlace::Mbaff) => {
                    params.extend(["interlaced=1".into(), "pic-struct=1".into()]);
                }
                None => {}
            }
        }
        VideoCodec::Hevc => {
            opt(
                &mut args,
                "preset",
                software_preset(v.codec, id, v.preset.as_deref())?,
            );
            if let Some(p) = &v.profile {
                opt(&mut args, "profile", p);
            }
            rate_args(&mut args, &rc);
            if let Some(crf) = rc.crf {
                opt(&mut args, "crf", crf);
            }
            params.push(format!("open-gop={open}"));
            params.push("scenecut=0".into());
            if let Some(l) = &v.level {
                params.push(format!("level-idc={l}"));
            }
            if let Some(n) = v.refs {
                params.push(format!("ref={n}"));
            }
            if let Some(n) = v.b_frames {
                params.push(format!("bframes={n}"));
            }
            if rc.mode == RateControl::Cbr {
                params.push("strict-cbr=1".into());
            }
            if v.interlace.is_some() {
                params.push("field=1".into());
            }
        }
        VideoCodec::Mpeg2 => {
            if let Some(p) = &v.profile {
                let code =
                    mpeg2_profile(p).ok_or_else(|| unsupported(id, "this profile", v.codec))?;
                opt(&mut args, "profile", code);
            }
            if let Some(l) = &v.level {
                let code = mpeg2_level(l).ok_or_else(|| unsupported(id, "this level", v.codec))?;
                opt(&mut args, "level", code);
            }
            rate_args(&mut args, &rc);
            if let Some(n) = v.b_frames {
                opt(&mut args, "bf", n);
            }
            // The encoder refuses closed GOPs with scene detection; this value turns it off.
            opt(&mut args, "sc_threshold", 1_000_000_000);
            let mut flags = String::new();
            if !t.open_gop {
                flags.push_str("+cgop");
            }
            // Field order comes from the `setfield` filter of the chain.
            if v.interlace.is_some() {
                flags.push_str("+ildct+ilme");
            }
            if !flags.is_empty() {
                opt(&mut args, "flags", flags);
            }
        }
        VideoCodec::Av1 => {
            opt(&mut args, "preset", svt_preset(id, v.preset.as_deref())?);
            // SVT-AV1 takes a peak rate only together with `crf` and has no buffer model
            // through ffmpeg: `vbr` and `cbr` pass the bitrate alone.
            if let Some(b) = rc.bitrate {
                opt(&mut args, "b", format!("{b}k"));
            }
            if let Some(crf) = rc.crf {
                opt(&mut args, "crf", crf);
                if let Some(max) = rc.max {
                    opt(&mut args, "maxrate", format!("{max}k"));
                }
            }
            params.push("scd=0".into());
            // 1 is a CRA (open GOP), 2 an IDR (closed).
            params.push(format!("irefresh-type={}", if t.open_gop { 1 } else { 2 }));
            if let Some(l) = &v.level {
                params.push(format!("level={l}"));
            }
            if rc.mode == RateControl::Cbr {
                // CBR needs the low-delay prediction structure (no B-frames).
                params.push("rc=2".into());
                params.push("pred-struct=1".into());
            }
        }
    }

    opt(&mut args, "g", key.gop_frames);
    if key.exact {
        opt(&mut args, "keyint_min", key.gop_frames);
    }
    if let Some(seconds) = key.seconds {
        opt(&mut args, "force_key_frames", force_key_frames(seconds));
        if matches!(v.codec, VideoCodec::H264 | VideoCodec::Hevc) {
            opt(&mut args, "forced-idr", 1);
        }
    }
    let params = gammity_config::extra_args::merge_params(&params, &options.params);
    let params = gammity_config::extra_args::merge_params(&params, &extra.params);
    if !params.is_empty() {
        let name = match v.codec {
            VideoCodec::H264 => Some("x264-params"),
            VideoCodec::Hevc => Some("x265-params"),
            VideoCodec::Av1 => Some("svtav1-params"),
            VideoCodec::Mpeg2 => None,
        };
        if let Some(name) = name {
            opt(&mut args, name, params.join(":"));
        }
    }
    // The escape hatch comes last, so an option can refine what the builder set.
    for (key, value) in &options.plain {
        opt(&mut args, key, value);
    }
    // Free arguments come after everything gammity set, so they can override it.
    extra.apply(&mut args, ":v");
    Ok(EncodePlan {
        ordinal,
        encoder,
        chain,
        args,
        notes: options.notes.into_iter().chain(extra.notes).collect(),
    })
}
