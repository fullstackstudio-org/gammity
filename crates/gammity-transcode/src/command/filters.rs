//! The filter graph: the shared part (crop, deinterlace), the split, and the chain of one
//! rendition (frame rate, pixel aspect, resize strategy, SAR, pixel format, field flags).
//!
//! Only numbers and enums are written into filter strings. Anything a user typed (ids, texts)
//! stays out; colours are parsed to `0xRRGGBB` and ratios to two integers first.

use gammity_config::model::{Crop, Deinterlace, DeinterlaceRate, Fps, Interlace, Resize};

use super::{BuildError, FieldOrder, SourceFacts};
use crate::probe::Capabilities;
use crate::profile::ResolvedTranscoder;

/// The part of the graph every rendition shares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Shared {
    /// Filters in order: crop, deinterlace.
    pub chain: Vec<String>,
    /// Whether the deinterlacer runs in double-rate mode, which doubles the frame rate.
    pub doubles_rate: bool,
}

/// Builds crop and deinterlace.
pub(super) fn shared_chain(
    t: &ResolvedTranscoder,
    caps: &Capabilities,
    source: &SourceFacts,
) -> Result<Shared, BuildError> {
    let mut chain = Vec::new();
    if let Some(crop) = &t.crop {
        chain.push(crop_filter(crop, source)?);
    }
    let mut doubles_rate = false;
    if let Some(plan) = deinterlace_plan(t.deinterlace, source.field_order) {
        let name = deinterlacer(caps)?;
        let field = t.deinterlace_rate == DeinterlaceRate::Field;
        doubles_rate = field;
        chain.push(format!(
            "{name}=mode={}:parity={}:deint={}",
            if field { "send_field" } else { "send_frame" },
            plan.parity,
            plan.deint,
        ));
    }
    Ok(Shared {
        chain,
        doubles_rate,
    })
}

/// `crop=w:h:x:y` after checking that the area is even-sized and inside the source.
pub(super) fn crop_filter(crop: &Crop, source: &SourceFacts) -> Result<String, BuildError> {
    if [crop.x, crop.y, crop.width, crop.height]
        .iter()
        .any(|v| v % 2 != 0)
    {
        return Err(BuildError::InvalidCrop(
            "x, y, width and height must be even",
        ));
    }
    if crop.width == 0 || crop.height == 0 {
        return Err(BuildError::InvalidCrop("the cropped area is empty"));
    }
    if let Some(w) = source.width
        && u64::from(crop.x) + u64::from(crop.width) > u64::from(w)
    {
        return Err(BuildError::InvalidCrop("the area is wider than the source"));
    }
    if let Some(h) = source.height
        && u64::from(crop.y) + u64::from(crop.height) > u64::from(h)
    {
        return Err(BuildError::InvalidCrop(
            "the area is taller than the source",
        ));
    }
    Ok(format!(
        "crop=w={}:h={}:x={}:y={}",
        crop.width, crop.height, crop.x, crop.y
    ))
}

pub(super) struct DeintPlan {
    /// `all` or `interlaced`.
    pub deint: &'static str,
    /// `tff`, `bff` or `auto`.
    pub parity: &'static str,
}

/// What the deinterlacer does for the configured mode and the source facts (`None`: nothing).
///
/// `auto` follows the source: progressive stays untouched, a known field order is deinterlaced
/// frame by frame with that parity, and an unknown source is deinterlaced adaptively, which
/// leaves frames the decoder did not flag as interlaced alone.
pub(super) fn deinterlace_plan(mode: Deinterlace, order: FieldOrder) -> Option<DeintPlan> {
    let parity = match order {
        FieldOrder::Tff => "tff",
        FieldOrder::Bff => "bff",
        FieldOrder::Unknown | FieldOrder::Progressive => "auto",
    };
    let deint = match mode {
        Deinterlace::Off => return None,
        Deinterlace::On => "all",
        Deinterlace::Adaptive => "interlaced",
        Deinterlace::Auto => match order {
            FieldOrder::Progressive => return None,
            FieldOrder::Tff | FieldOrder::Bff => "all",
            FieldOrder::Unknown => "interlaced",
        },
    };
    Some(DeintPlan { deint, parity })
}

/// `bwdif` where the build has it, else `yadif`.
pub(super) fn deinterlacer(caps: &Capabilities) -> Result<&'static str, BuildError> {
    for name in ["bwdif", "yadif"] {
        if caps.filters.iter().any(|f| f == name) {
            return Ok(name);
        }
    }
    Err(BuildError::FilterUnavailable { filter: "bwdif" })
}

/// Joins the shared chain, the split and the rendition chains into one `-filter_complex`
/// value; `None` when nothing is encoded.
pub(super) fn graph(shared: &Shared, chains: &[&[String]]) -> Option<String> {
    let n = chains.len();
    if n == 0 {
        return None;
    }
    let mut head = String::from("[0:v:0]");
    for filter in &shared.chain {
        head.push_str(filter);
        head.push(',');
    }
    if n == 1 {
        return Some(format!("{head}{}[v0]", chains[0].join(",")));
    }
    let mut graph = format!("{head}split={n}");
    for i in 0..n {
        graph.push_str(&format!("[s{i}]"));
    }
    for (i, chain) in chains.iter().enumerate() {
        graph.push_str(&format!(";[s{i}]{}[v{i}]", chain.join(",")));
    }
    Some(graph)
}

/// What the chain of one rendition needs to know.
pub(super) struct ChainSpec<'a> {
    /// Rendition id (for error messages).
    pub rendition: &'a str,
    /// Output frame rate, when it is set.
    pub fps: Option<Fps>,
    /// Output width.
    pub width: Option<u32>,
    /// Output height.
    pub height: Option<u32>,
    /// Resize strategy when both dimensions are set.
    pub resize: Resize,
    /// Background colour of `fit`, `#rrggbb`.
    pub background: Option<&'a str>,
    /// Output sample aspect ratio `N:D`.
    pub sar: Option<&'a str>,
    /// Output display aspect ratio `N:D`.
    pub dar: Option<&'a str>,
    /// Interlaced output.
    pub interlace: Option<Interlace>,
    /// The pixel format name for the `format` filter.
    pub pix_fmt: &'static str,
    /// Facts about the source.
    pub source: &'a SourceFacts,
}

/// The chain of one rendition, in order: frame rate, pixel aspect correction, resize strategy,
/// SAR, pixel format, field flags.
pub(super) fn rendition_chain(spec: &ChainSpec<'_>) -> Result<Vec<String>, BuildError> {
    let both = spec.width.is_some() && spec.height.is_some();
    let out_sar = output_sar(spec, both)?;
    let interl = if spec.interlace.is_some() {
        ":interl=1"
    } else {
        ""
    };
    let mut chain = Vec::new();
    if let Some(fps) = spec.fps {
        chain.push(format!("fps={fps}"));
    }
    // Bring the source pixels onto the pixel grid of the output first (square pixels by
    // default), so every strategy below works in pixels of the output's aspect.
    if let Some(stage) = pixel_aspect_stage(out_sar, spec.source.sar, interl) {
        chain.push(stage);
    }
    match (spec.width, spec.height) {
        (Some(w), Some(h)) => match spec.resize {
            Resize::Scale => chain.push(format!("scale=w={w}:h={h}{interl}")),
            Resize::Fit => {
                chain.push(format!(
                    "scale=w={w}:h={h}:force_original_aspect_ratio=decrease:force_divisible_by=2{interl}"
                ));
                let color = parse_color(spec.rendition, spec.background.unwrap_or("#000000"))?;
                chain.push(format!(
                    "pad=w={w}:h={h}:x=(ow-iw)/2:y=(oh-ih)/2:color=0x{color:06X}"
                ));
            }
            Resize::Crop => {
                chain.push(format!(
                    "scale=w={w}:h={h}:force_original_aspect_ratio=increase:force_divisible_by=2{interl}"
                ));
                chain.push(format!("crop=w={w}:h={h}"));
            }
        },
        (Some(w), None) => chain.push(format!("scale=w={w}:h=-2{interl}")),
        (None, Some(h)) => chain.push(format!("scale=w=-2:h={h}{interl}")),
        (None, None) => {}
    }
    chain.push(format!("setsar=sar={}/{}", out_sar.0, out_sar.1));
    chain.push(format!("format={}", spec.pix_fmt));
    if let Some(interlace) = spec.interlace {
        let order = match interlace {
            Interlace::Tff => "tff",
            Interlace::Bff => "bff",
            Interlace::Mbaff => match spec.source.field_order {
                FieldOrder::Bff => "bff",
                _ => "tff",
            },
        };
        chain.push(format!("setfield=mode={order}"));
    }
    Ok(chain)
}

/// The sample aspect ratio of the output: `sar`, or derived from `dar`, or square pixels.
pub(super) fn output_sar(spec: &ChainSpec<'_>, both: bool) -> Result<(u32, u32), BuildError> {
    if let Some(text) = spec.sar {
        return parse_ratio(spec.rendition, text);
    }
    if let Some(text) = spec.dar {
        let (dn, dd) = parse_ratio(spec.rendition, text)?;
        let (Some(w), Some(h), true) = (spec.width, spec.height, both) else {
            return Err(BuildError::DarNeedsSize {
                rendition: spec.rendition.to_owned(),
            });
        };
        // sar = dar / (w / h)
        return Ok(reduce(
            u64::from(dn) * u64::from(h),
            u64::from(dd) * u64::from(w),
        ));
    }
    Ok((1, 1))
}

/// A scale that changes the width by `source sar / output sar`, unless the source already has
/// the aspect of the output. `sar` is evaluated by ffmpeg per frame, so a source whose aspect
/// is not known here is still handled; for a square source it is a pass-through.
fn pixel_aspect_stage(out: (u32, u32), source: Option<(u32, u32)>, interl: &str) -> Option<String> {
    let factor = aspect_factor(out, source)?;
    Some(format!("scale=w=trunc({factor}/2)*2:h=ih{interl}"))
}

/// The width expression that brings source pixels onto the output's pixel grid, or `None` when
/// the source already has the output's aspect. Device scalers (task 13.5) use it too.
pub(super) fn aspect_factor(out: (u32, u32), source: Option<(u32, u32)>) -> Option<String> {
    if let Some((n, d)) = source {
        // A missing aspect (0:1 or 1:0) counts as square.
        let (n, d) = if n == 0 || d == 0 { (1, 1) } else { (n, d) };
        if u64::from(n) * u64::from(out.1) == u64::from(d) * u64::from(out.0) {
            return None;
        }
    }
    Some(if out == (1, 1) {
        "iw*sar".to_owned()
    } else {
        format!("iw*sar*{}/{}", out.1, out.0)
    })
}

fn reduce(n: u64, d: u64) -> (u32, u32) {
    fn gcd(a: u64, b: u64) -> u64 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let g = gcd(n, d).max(1);
    let clamp = |v: u64| u32::try_from(v / g).unwrap_or(u32::MAX).max(1);
    (clamp(n), clamp(d))
}

/// `N:D` with both parts from 1 to 65535, reduced.
pub(super) fn parse_ratio(rendition: &str, text: &str) -> Result<(u32, u32), BuildError> {
    let invalid = || BuildError::InvalidRatio {
        rendition: rendition.to_owned(),
        value: text.to_owned(),
    };
    let (n, d) = text.split_once(':').ok_or_else(invalid)?;
    let parse = |v: &str| {
        (!v.is_empty() && v.len() <= 5 && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.parse::<u64>().ok())
            .flatten()
            .filter(|v| (1..=65_535).contains(v))
            .ok_or_else(invalid)
    };
    Ok(reduce(parse(n)?, parse(d)?))
}

/// `#rrggbb` to a number.
pub(super) fn parse_color(rendition: &str, text: &str) -> Result<u32, BuildError> {
    text.strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .ok_or_else(|| BuildError::InvalidColor {
            rendition: rendition.to_owned(),
            value: text.to_owned(),
        })
}
