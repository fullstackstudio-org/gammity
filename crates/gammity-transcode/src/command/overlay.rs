//! Logos and burn-in planes in the filter graph (task 13.7, AD-62).
//!
//! The pipelines build the graph without overlays; [`apply`] then rewrites it. For every
//! rendition with an overlay the chain that ends in `[v<n>]` is cut before its closing
//! `setsar` stage (everything before it is scaled picture, everything after it only labels the
//! output) and the overlay stages go in between:
//!
//! ```text
//! [s0]crop,scale[oa0];
//! [1:v]format=rgba,colorchannelmixer=aa=0.8[lg0];
//! [oa0][lg0]overlay=x=main_w-overlay_w-16:y=16:format=auto[ob0];
//! [ob0][0:#8000]overlay=x=0:y=0:format=auto[oc0];
//! [oc0]setsar=sar=1/1,format=yuv420p[v0]
//! ```
//!
//! - the logo is a PNG input (`-i`), one frame that the overlay filter repeats;
//! - the plane is a DVB subtitle stream inside the main input (see [`crate::overlay::inject`]),
//!   which ffmpeg turns into video frames of the size of the picture (`sub2video`);
//! - a `before_resize` logo goes on the decoded picture, before crop, deinterlacing and the
//!   split;
//! - on a device path the overlay is the device's own filter (`overlay_cuda`, `overlay_vaapi`,
//!   `overlay_qsv`) with the logo and the plane uploaded to the device; a build without that
//!   filter downloads the picture, overlays on the CPU and uploads again, and says so as a
//!   software hop.
//! - `overlay_cuda` only blends `yuva420p` or `yuv420p` onto a `yuv420p` picture (never onto
//!   `nv12`, the format of the device scaler and the decoder), so on a CUDA side the picture is
//!   turned into `yuv420p` (`scale_cuda=format=yuv420p`) before the first overlay and back into
//!   `nv12` after the last one; the encoder input stays as it is without overlays. A 10-bit
//!   rendition (`p010le`) has no CUDA overlay format at all, and the `scale_cuda` of ffmpeg 4.4
//!   cannot convert formats: both overlay through system memory.
//!
//! Only numbers, the fixed variable names of the overlay filters and PIDs end up in the graph:
//! the text of a burn-in never does (gammity draws it, see [`crate::overlay::render`]), and the
//! logo files are `-i` arguments, never part of a filter string.

use gammity_config::model::{PixFmt, Video, VideoEncode};

use super::hw::SwHop;
use super::{BuildError, BuildRequest, Pipeline};
use crate::overlay::plan::{LogoPlan, OverlayPlan};
use crate::overlay::plane::place_expr;
use crate::probe::HwApi;

/// Where the frames of a rendition are at the overlay point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    /// In system memory.
    Cpu,
    /// On the device of `api`; `cuda` is the index of a second GPU the frames were sent to.
    Device { api: HwApi, cuda: Option<u32> },
}

impl Side {
    fn filter(self) -> Option<&'static str> {
        match self {
            Self::Cpu => None,
            Self::Device { api, .. } => Some(match api {
                HwApi::Cuda => "overlay_cuda",
                HwApi::Vaapi => "overlay_vaapi",
                HwApi::Qsv => "overlay_qsv",
            }),
        }
    }

    /// The upload of an overlay image to this side.
    /// Whether the overlay filter of this side needs the picture in `yuv420p` (see the module
    /// docs): only `overlay_cuda` does.
    fn wants_planar(self) -> bool {
        matches!(
            self,
            Self::Device {
                api: HwApi::Cuda,
                ..
            }
        )
    }

    fn upload(self) -> String {
        match self {
            Self::Device {
                api: HwApi::Cuda,
                cuda: Some(j),
            } => format!("hwupload_cuda=device={j}"),
            Self::Device { api, .. } => api.upload().to_owned(),
            Self::Cpu => String::new(),
        }
    }
}

/// The result of [`apply`].
pub(super) struct Applied {
    /// The graph with the overlays in it.
    pub graph: String,
    /// `-i <file>` arguments of the logos, input 1 onwards.
    pub inputs: Vec<String>,
    /// Copies to system memory the overlays cause.
    pub hops: Vec<SwHop>,
}

/// A number for a filter string: no exponent, at most three decimals.
fn number(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// Splits `s` at the top-level occurrences of `sep` (not inside brackets or quotes).
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    let mut quote = false;
    for (i, c) in s.char_indices() {
        match c {
            '\'' => quote = !quote,
            '(' | '[' if !quote => depth += 1,
            ')' | ']' if !quote => depth -= 1,
            c if c == sep && depth == 0 && !quote => {
                parts.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// One chain of the graph: `[in]f1,f2[out]`.
struct Segment {
    input: String,
    filters: Vec<String>,
    outputs: Vec<String>,
}

fn parse(segment: &str) -> Option<Segment> {
    let rest = segment.strip_prefix('[')?;
    let (input, mut body) = rest.split_once(']')?;
    let mut outputs = Vec::new();
    while body.ends_with(']') {
        let open = body.rfind('[')?;
        outputs.insert(0, body[open + 1..body.len() - 1].to_owned());
        body = &body[..open];
    }
    if outputs.is_empty() {
        return None;
    }
    Some(Segment {
        input: input.to_owned(),
        filters: split_top(body, ',')
            .into_iter()
            .map(str::to_owned)
            .collect(),
        outputs,
    })
}

fn render(s: &Segment) -> String {
    let filters = if s.filters.iter().all(String::is_empty) {
        "null".to_owned()
    } else {
        s.filters.join(",")
    };
    let outs: String = s.outputs.iter().map(|o| format!("[{o}]")).collect();
    format!("[{}]{}{}", s.input, filters, outs)
}

/// The format a device chain has before an overlay that goes through system memory.
fn hop_format(v: &VideoEncode) -> &'static str {
    if v.pix_fmt.is_some_and(PixFmt::is_10bit) {
        "p010le"
    } else {
        "nv12"
    }
}

/// The logo input chain: `[n:v]...[label]`.
fn logo_input(n: usize, logo: &LogoPlan, side: Side, label: &str) -> String {
    let mut f: Vec<String> = Vec::new();
    let opaque = logo.opacity >= 0.999;
    if side != Side::Cpu || !opaque {
        f.push("format=rgba".into());
    }
    if !opaque {
        f.push(format!("colorchannelmixer=aa={}", number(logo.opacity)));
    }
    if side != Side::Cpu {
        f.push("format=yuva420p".into());
        f.push(side.upload());
    }
    if f.is_empty() {
        f.push("null".into());
    }
    format!("[{n}:v]{}[{label}]", f.join(","))
}

/// Why an overlay on `side` goes through system memory, or `None` when the device overlays it.
fn hop_reason(side: Side, caps: &crate::probe::Capabilities, ten_bit: bool) -> Option<String> {
    let filter = side.filter()?;
    if !caps.has_filter(filter) {
        return Some(format!("this ffmpeg has no {filter} filter"));
    }
    if side.wants_planar() {
        if ten_bit {
            return Some(format!("{filter} has no 10-bit format"));
        }
        if !caps.filter_takes("scale_cuda", "format") {
            return Some(format!(
                "this ffmpeg's scale_cuda cannot make the yuv420p picture {filter} needs"
            ));
        }
    }
    None
}

/// The two-input overlay filter at `(x, y)`. A plane ends with the picture (`shortest`): the
/// subtitle stream a plane travels on carries a page time-out that outlasts the video.
fn overlay_filter(side: Side, x: &str, y: &str, plane: bool) -> String {
    let end = if plane { ":shortest=1" } else { "" };
    match side.filter() {
        None => format!("overlay=x={x}:y={y}:format=auto{end}"),
        Some(name) => format!("{name}=x={x}:y={y}{end}"),
    }
}

/// Everything the stages of one picture need, to keep the argument lists short.
struct Stage<'a> {
    id: &'a str,
    side: Side,
    /// Overlay through system memory because the device lacks its overlay filter.
    hop: bool,
    format: &'static str,
}

/// Where frames are for a rendition (or for the decoded picture when `rendition` is `None`).
fn side_of(req: &BuildRequest<'_>, rendition: Option<(&str, &VideoEncode)>) -> Side {
    let Pipeline::Hardware(hw) = &req.pipeline else {
        return Side::Cpu;
    };
    let Some(api) = hw.family.api(hw.decode) else {
        return Side::Cpu;
    };
    match rendition {
        None => {
            if hw.decode == super::DecodeOn::Device {
                Side::Device { api, cuda: None }
            } else {
                Side::Cpu
            }
        }
        Some((id, v)) => {
            let cpu = hw.cpu_renditions.iter().any(|c| c.id == id)
                || hw.family.encoder(v.codec).is_none();
            if cpu {
                return Side::Cpu;
            }
            if let Some(split) = &hw.split
                && split.renditions.iter().any(|r| r == id)
                && let super::HwDevice::Index(j) = &split.device
            {
                return Side::Device {
                    api: HwApi::Cuda,
                    cuda: Some(*j),
                };
            }
            Side::Device { api, cuda: None }
        }
    }
}

/// Rewrites `graph` for the overlays of `plan`.
///
/// # Errors
/// [`BuildError::OverlayGraph`] when the graph does not have the shape the pipelines produce.
pub(super) fn apply(
    graph: &str,
    plan: &OverlayPlan,
    req: &BuildRequest<'_>,
) -> Result<Applied, BuildError> {
    let t = req.transcoder;
    let caps = req.capabilities;
    let mut segments: Vec<Segment> = split_top(graph, ';')
        .into_iter()
        .map(|s| {
            parse(s).ok_or(BuildError::OverlayGraph(
                "a chain of the graph is malformed",
            ))
        })
        .collect::<Result<_, _>>()?;
    let mut extra: Vec<String> = Vec::new();
    let mut inputs: Vec<String> = Vec::new();
    let mut hops: Vec<SwHop> = Vec::new();
    let mut next_input = 1usize;

    // The logo on the decoded picture: in front of everything else.
    if let Some(logo) = &plan.shared_logo {
        let side = side_of(req, None);
        let reason = hop_reason(side, caps, false);
        let hop = reason.is_some();
        let eff = if hop { Side::Cpu } else { side };
        let planar = eff.wants_planar();
        let first =
            segments
                .iter_mut()
                .find(|s| s.input == "0:v:0")
                .ok_or(BuildError::OverlayGraph(
                    "the graph does not read the video",
                ))?;
        first.input = "lgm".into();
        let (x, y) = place_expr(logo.position, logo.offset);
        extra.push(format!(
            "[0:v:0]{}[lga]",
            if hop {
                "hwdownload,format=nv12"
            } else if planar {
                "scale_cuda=format=yuv420p"
            } else {
                "null"
            }
        ));
        extra.push(logo_input(next_input, logo, eff, "lgb"));
        extra.push(format!(
            "[lga][lgb]{}[lgc]",
            overlay_filter(eff, &x, &y, false)
        ));
        extra.push(if hop {
            format!("[lgc]format=nv12,{}[lgm]", side.upload())
        } else if planar {
            "[lgc]scale_cuda=format=nv12[lgm]".to_owned()
        } else {
            "[lgc]null[lgm]".to_owned()
        });
        inputs.extend(["-i".into(), logo.path.display().to_string()]);
        next_input += 1;
        if let Some(reason) = reason {
            hops.push(SwHop {
                stage: "overlay",
                rendition: None,
                detail: format!("{reason}: the logo is drawn on the downloaded picture"),
            });
        }
    }

    for r in &plan.renditions {
        let Some((_, Video::Encode(v))) = t
            .renditions
            .iter()
            .find(|x| x.id == r.id)
            .map(|x| (&x.id, &x.video))
        else {
            return Err(BuildError::OverlayGraph(
                "an overlay names a copied rendition",
            ));
        };
        let label = format!("v{}", r.ordinal);
        let at = segments
            .iter()
            .position(|s| s.outputs.len() == 1 && s.outputs[0] == label)
            .ok_or(BuildError::OverlayGraph(
                "a rendition has no chain in the graph",
            ))?;
        let side = side_of(req, Some((&r.id, v)));
        let reason = hop_reason(side, caps, v.pix_fmt.is_some_and(PixFmt::is_10bit));
        let hop = reason.is_some();
        let eff = if hop { Side::Cpu } else { side };
        let planar = eff.wants_planar();
        let stage = Stage {
            id: &r.id,
            side,
            hop,
            format: hop_format(v),
        };
        let mut seg = segments.remove(at);
        let cut = seg
            .filters
            .iter()
            .position(|f| f.starts_with("setsar="))
            .ok_or(BuildError::OverlayGraph(
                "a rendition chain has no setsar stage",
            ))?;
        let tail: Vec<String> = seg.filters.split_off(cut);
        let n = r.ordinal;
        let mut head = seg;
        head.outputs = vec![format!("oa{n}")];
        if stage.hop {
            head.filters.push("hwdownload".into());
            head.filters.push(format!("format={}", stage.format));
        }
        if planar {
            head.filters.push("scale_cuda=format=yuv420p".into());
        }
        let mut path = format!("oa{n}");
        let mut stages: Vec<String> = Vec::new();
        if let Some(logo) = &r.logo {
            let (x, y) = place_expr(logo.position, logo.offset);
            stages.push(logo_input(next_input, logo, eff, &format!("lg{n}")));
            stages.push(format!(
                "[{path}][lg{n}]{}[ob{n}]",
                overlay_filter(eff, &x, &y, false)
            ));
            path = format!("ob{n}");
            inputs.extend(["-i".into(), logo.path.display().to_string()]);
            next_input += 1;
        }
        if let Some(plane) = &r.plane {
            let source = format!("0:#{}", plane.pid);
            let plane_label = if eff == Side::Cpu {
                source
            } else {
                stages.push(format!("[{source}]format=yuva420p,{}[pl{n}]", eff.upload()));
                format!("pl{n}")
            };
            stages.push(format!(
                "[{path}][{plane_label}]{}[oc{n}]",
                overlay_filter(eff, "0", "0", true)
            ));
            path = format!("oc{n}");
        }
        let mut closing = Segment {
            input: path,
            filters: Vec::new(),
            outputs: vec![label],
        };
        if stage.hop {
            closing.filters.push(format!("format={}", stage.format));
            closing.filters.push(stage.side.upload());
            hops.push(SwHop {
                stage: "overlay",
                rendition: Some(stage.id.to_owned()),
                detail: format!(
                    "{}: download, overlay on the CPU, upload",
                    reason.as_deref().unwrap_or("no device overlay")
                ),
            });
        }
        if planar {
            closing.filters.push("scale_cuda=format=nv12".into());
        }
        closing.filters.extend(tail);
        let mut at = at;
        segments.insert(at, head);
        at += 1;
        for s in stages {
            segments.insert(at, parse(&s).ok_or(BuildError::OverlayGraph("internal"))?);
            at += 1;
        }
        segments.insert(at, closing);
    }

    // The chains of the shared logo come first: they feed `[lgm]`.
    let mut all = extra;
    all.extend(segments.iter().map(render));
    Ok(Applied {
        graph: all.join(";"),
        inputs,
        hops,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphs_split_into_segments_and_filters() {
        let s = parse("[s0]crop=w=1:h=2,scale=w=trunc(iw/2)*2:h=ih[v0]").unwrap();
        assert_eq!(s.input, "s0");
        assert_eq!(s.outputs, ["v0"]);
        assert_eq!(s.filters, ["crop=w=1:h=2", "scale=w=trunc(iw/2)*2:h=ih"]);
        let head = parse("[0:v:0]yadif=mode=send_frame,split=2[s0][s1]").unwrap();
        assert_eq!(head.outputs, ["s0", "s1"]);
        assert_eq!(head.filters, ["yadif=mode=send_frame", "split=2"]);
        assert_eq!(
            render(&head),
            "[0:v:0]yadif=mode=send_frame,split=2[s0][s1]"
        );
    }

    #[test]
    fn numbers_have_no_noise() {
        assert_eq!(number(0.8), "0.8");
        assert_eq!(number(1.0), "1");
        assert_eq!(number(0.3333333), "0.333");
        assert_eq!(number(0.0), "0");
    }

    #[test]
    fn top_level_splitting_ignores_brackets() {
        assert_eq!(split_top("a,b(c,d),e", ','), ["a", "b(c,d)", "e"]);
        assert_eq!(split_top("[a]x[b];[b]y[c]", ';'), ["[a]x[b]", "[b]y[c]"]);
    }
}
