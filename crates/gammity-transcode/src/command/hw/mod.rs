//! Hardware pipelines (task 13.5, AD-60): decode, deinterlace, crop, scale and encode on a GPU,
//! with no copy to system memory unless a step has no device version.
//!
//! One graph builder serves the four families; the device filters come from the module of the
//! hardware API (`nvidia` for CUDA, `qsv`, `vaapi`) and the encoder options from the module of
//! the encoder family (`nvidia`, `qsv`, `vaapi`, `amf`). AMF encodes frames from system memory
//! on Linux, so an AMF pipeline decodes and filters through VAAPI and downloads each rendition
//! once before its encoder.
//!
//! Every copy to system memory is a [`SwHop`] in the [`PipelineSummary`]: software decoding with
//! one upload, a filter the build lacks (download, the software filter, upload), the one
//! download shared by the renditions encoded on the CPU, and the AMF download. A path without
//! hops is a full-device path: no `hwdownload` and no `hwupload` in the command.
//!
//! How each device step is written (checked against the ffmpeg 8.0 sources of the filters and
//! encoders, untested on real hardware):
//! - Crop on CUDA and VAAPI is the generic `crop` filter, which on hardware frames only moves the
//!   frame's crop fields; the next `scale_cuda` (with `passthrough=0`) or `scale_vaapi` (and
//!   `deinterlace_vaapi`) reads them as its input region. Every device chain therefore has a
//!   scaler after a crop. QSV crops in `vpp_qsv` (`cw`, `ch`, `cx`, `cy`).
//! - The pixel format of the encoder input is set by the device scaler (`format=nv12` or
//!   `p010le`); a chain without a size change still ends in a format-only scaler.
//! - `fit` pads with `pad_cuda` (8-bit only: the filter has no P010) or `pad_vaapi`; QSV has no
//!   pad and no aspect-keeping scaler, so `fit` and `crop` map the frames to VAAPI and back
//!   (`hwmap`, no copy). Without those filters the padding is a hop.

mod amf;
mod nvidia;
mod qsv;
mod select;
mod vaapi;

pub use select::{Candidate, Choice, SelectError, Selection, candidates, no_gpu_note, select};

use gammity_config::model::{
    DeinterlaceRate, HwKind, Interlace, PixFmt, RateControl, Resize, Video, VideoCodec, VideoEncode,
};

use super::filters::{self, ChainSpec, Shared};
use super::video::{self, EncodePlan, KeyframePlan, Rate};
use super::{BuildError, BuildNote, BuildRequest, SourceFacts, VideoPart};
use crate::probe::{Capabilities, DeviceHandle, HwApi, hw_decode_args, hw_device_args};
use crate::profile::ResolvedTranscoder;

/// A hardware family (`hw` other than `auto` and `none`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwFamily {
    /// NVIDIA: CUDA decode and filters, NVENC.
    Nvidia,
    /// Intel Quick Sync.
    Qsv,
    /// VAAPI (Intel and AMD through Mesa).
    Vaapi,
    /// AMD AMF encoders, decoding and filtering through VAAPI.
    Amf,
}

impl HwFamily {
    /// The order `hw: "auto"` tries.
    pub const AUTO_ORDER: [Self; 4] = [Self::Nvidia, Self::Qsv, Self::Vaapi, Self::Amf];

    /// The config name (`nvenc`, `qsv`, `vaapi`, `amf`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nvidia => "nvenc",
            Self::Qsv => "qsv",
            Self::Vaapi => "vaapi",
            Self::Amf => "amf",
        }
    }

    /// The family of a `hw` setting; `None` for `auto` and `none`.
    #[must_use]
    pub fn from_kind(kind: HwKind) -> Option<Self> {
        match kind {
            HwKind::Nvenc => Some(Self::Nvidia),
            HwKind::Qsv => Some(Self::Qsv),
            HwKind::Vaapi => Some(Self::Vaapi),
            HwKind::Amf => Some(Self::Amf),
            HwKind::Auto | HwKind::None => None,
        }
    }

    /// The suffix of the family's encoders.
    fn suffix(self) -> &'static str {
        match self {
            Self::Nvidia => "nvenc",
            Self::Qsv => "qsv",
            Self::Vaapi => "vaapi",
            Self::Amf => "amf",
        }
    }

    /// The encoder family of the `extra_args` allow-list.
    #[must_use]
    pub fn extra_family(self) -> gammity_config::extra_args::Family {
        use gammity_config::extra_args::Family;
        match self {
            Self::Nvidia => Family::Nvenc,
            Self::Qsv => Family::Qsv,
            Self::Vaapi => Family::Vaapi,
            Self::Amf => Family::Amf,
        }
    }

    /// The hardware encoder of `codec`, if the family has one. MPEG-2 runs on the CPU
    /// (AD-59). AV1 (task 13.10) has an encoder in every family; whether a device can run it
    /// (NVENC AV1 needs an Ada or newer GPU, QSV Arc or a newer iGPU, AMF RDNA3) is the
    /// probe's encoder test on that device.
    #[must_use]
    pub fn encoder(self, codec: VideoCodec) -> Option<&'static str> {
        let name = match (codec, self) {
            (VideoCodec::H264, Self::Nvidia) => "h264_nvenc",
            (VideoCodec::H264, Self::Qsv) => "h264_qsv",
            (VideoCodec::H264, Self::Vaapi) => "h264_vaapi",
            (VideoCodec::H264, Self::Amf) => "h264_amf",
            (VideoCodec::Hevc, Self::Nvidia) => "hevc_nvenc",
            (VideoCodec::Hevc, Self::Qsv) => "hevc_qsv",
            (VideoCodec::Hevc, Self::Vaapi) => "hevc_vaapi",
            (VideoCodec::Hevc, Self::Amf) => "hevc_amf",
            (VideoCodec::Av1, Self::Nvidia) => "av1_nvenc",
            (VideoCodec::Av1, Self::Qsv) => "av1_qsv",
            (VideoCodec::Av1, Self::Vaapi) => "av1_vaapi",
            (VideoCodec::Av1, Self::Amf) => "av1_amf",
            (VideoCodec::Mpeg2, _) => return None,
        };
        debug_assert!(name.ends_with(self.suffix()));
        Some(name)
    }

    /// The API that decodes and filters for this family (`None`: AMF with software decoding,
    /// which filters on the CPU).
    pub(in crate::command) fn api(self, decode: DecodeOn) -> Option<HwApi> {
        match self {
            Self::Nvidia => Some(HwApi::Cuda),
            Self::Qsv => Some(HwApi::Qsv),
            Self::Vaapi => Some(HwApi::Vaapi),
            Self::Amf => (decode == DecodeOn::Device).then_some(HwApi::Vaapi),
        }
    }
}

/// The GPU a pipeline runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HwDevice {
    /// A CUDA device index (NVIDIA).
    Index(u32),
    /// A DRM render node such as `/dev/dri/renderD128` (QSV, VAAPI, AMF).
    RenderNode(String),
}

impl HwDevice {
    /// The id the probe uses for the device (`nvidia:<index>` or the render node).
    #[must_use]
    pub fn probe_id(&self) -> String {
        match self {
            Self::Index(i) => format!("nvidia:{i}"),
            Self::RenderNode(node) => node.clone(),
        }
    }

    fn handle(&self) -> DeviceHandle<'_> {
        match self {
            Self::Index(i) => DeviceHandle::Index(*i),
            Self::RenderNode(node) => DeviceHandle::Node(node),
        }
    }
}

/// Where the source is decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeOn {
    /// On the device; frames stay there.
    Device,
    /// In software, then one upload to the device.
    Software,
}

/// A rendition encoded on the CPU inside a hardware pipeline, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuRendition {
    /// The rendition id.
    pub id: String,
    /// Why it is not encoded on the device.
    pub reason: String,
}

/// A hardware pipeline: family, device, where the source is decoded and which renditions are
/// encoded on the CPU in the same process (mixed ladders: a codec the device cannot encode, or
/// the GPU manager of task 13.6 moving renditions off a full GPU).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwPipeline {
    /// The family.
    pub family: HwFamily,
    /// The device.
    pub device: HwDevice,
    /// Where the source is decoded.
    pub decode: DecodeOn,
    /// Why the source is decoded in software, when it is.
    pub decode_reason: Option<String>,
    /// Renditions encoded on the CPU.
    pub cpu_renditions: Vec<CpuRendition>,
    /// Renditions encoded on a second GPU (`on_full: "split"`, task 13.6).
    pub split: Option<SplitDevice>,
}

/// The second GPU of a split ladder: the renditions that did not fit on the first one. The
/// frames reach it through system memory: the one download that also feeds the CPU renditions,
/// then one upload per rendition to the second device. Only CUDA devices can be split this way
/// (`hwupload_cuda` takes a device index; the generic upload only knows the filter device).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitDevice {
    /// The second device.
    pub device: HwDevice,
    /// The renditions it encodes.
    pub renditions: Vec<String>,
}

/// A copy of the frames to or through system memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwHop {
    /// The step: `decode`, `deinterlace`, `resize`, `pad`, `cpu_renditions` or `encode`.
    pub stage: &'static str,
    /// The rendition it concerns (`None`: the shared part of the graph).
    pub rendition: Option<String>,
    /// What happens and why.
    pub detail: String,
}

impl SwHop {
    /// The hop as one status line.
    #[must_use]
    pub fn text(&self) -> String {
        match &self.rendition {
            Some(r) => format!("{} ({r}): {}", self.stage, self.detail),
            None => format!("{}: {}", self.stage, self.detail),
        }
    }
}

/// Where the video of a command is decoded and processed (status fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineSummary {
    /// `none` (software) or the family (`nvenc`, `qsv`, `vaapi`, `amf`).
    pub hw: &'static str,
    /// The device (`nvidia:0`, a render node); `None` in software.
    pub device: Option<String>,
    /// The decoder: `software`, `cuda`, `vaapi` or `qsv (h264_qsv)`.
    pub decoder: String,
    /// The copies to system memory (empty on a full-device path and in software).
    pub sw_hops: Vec<SwHop>,
    /// The second GPU of a split ladder (`on_full: "split"`).
    pub split_device: Option<String>,
}

impl PipelineSummary {
    /// The summary of a software pipeline.
    #[must_use]
    pub fn software() -> Self {
        Self {
            hw: "none",
            device: None,
            decoder: "software".into(),
            sw_hops: Vec::new(),
            split_device: None,
        }
    }
}

/// The output pixel format of a device chain.
fn device_format(v: &VideoEncode) -> &'static str {
    if v.pix_fmt.is_some_and(PixFmt::is_10bit) {
        "p010le"
    } else {
        "nv12"
    }
}

/// How a device scaler keeps the aspect ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Keep {
    /// Exactly the given size.
    Exact,
    /// Inside the given size (`fit`).
    Decrease,
    /// Covering the given size (`crop`).
    Increase,
}

/// One device scaler call.
#[derive(Debug, Clone)]
pub(super) struct Scale {
    /// Width expression (`None`: the input width).
    pub w: Option<String>,
    /// Height expression (`None`: the input height).
    pub h: Option<String>,
    /// Aspect handling.
    pub keep: Keep,
    /// Output pixel format (`nv12` or `p010le`).
    pub format: &'static str,
    /// The frames carry a crop to apply (CUDA must not pass them through).
    pub after_crop: bool,
}

/// A device scaler of `api`.
fn scaler(api: HwApi, caps: &Capabilities, s: &Scale) -> String {
    match api {
        HwApi::Cuda => nvidia::scale(caps, s),
        HwApi::Vaapi => vaapi::scale(s),
        HwApi::Qsv => qsv::scale(s),
    }
}

/// The name of the scaler of `api`, as the probe and `-filters` list it.
fn scaler_name(api: HwApi) -> &'static str {
    match api {
        HwApi::Cuda => "scale_cuda",
        HwApi::Vaapi => "scale_vaapi",
        HwApi::Qsv => "vpp_qsv",
    }
}

/// `format`, then the upload of `api`.
fn upload(api: HwApi, format: &str) -> [String; 2] {
    [format!("format={format}"), api.upload().to_owned()]
}

/// A device format conversion (so the download format is known), the download, and the
/// software format.
fn download(api: HwApi, caps: &Capabilities, format: &'static str) -> Vec<String> {
    let convert = scaler(
        api,
        caps,
        &Scale {
            w: None,
            h: None,
            keep: Keep::Exact,
            format,
            after_crop: false,
        },
    );
    let mut ops = Vec::new();
    // A `scale_cuda` that cannot convert formats (ffmpeg 4.4) has nothing to do here.
    if convert != "scale_cuda" {
        ops.push(convert);
    }
    ops.push("hwdownload".into());
    ops.push(format!("format={format}"));
    ops
}

/// Everything the graph builder needs about the transcoder.
struct Ctx<'a> {
    t: &'a ResolvedTranscoder,
    req: &'a BuildRequest<'a>,
    src: &'a SourceFacts,
    hw: &'a HwPipeline,
    hops: Vec<SwHop>,
}

/// Builds the video part of a hardware command.
pub(in crate::command) fn video(
    req: &BuildRequest<'_>,
    hw: &HwPipeline,
) -> Result<VideoPart, BuildError> {
    let t = req.transcoder;
    let caps = req.capabilities;
    let src = req.source;
    let api = hw.family.api(hw.decode);
    let on_cpu = |id: &str| hw.cpu_renditions.iter().find(|c| c.id == id);

    // Encoded renditions with their position (label `[v<ordinal>]`) and side.
    struct Item<'v> {
        index: usize,
        ordinal: usize,
        id: &'v str,
        v: &'v VideoEncode,
        cpu: bool,
        split: bool,
    }
    // The second GPU of a split ladder: a CUDA index other than the first device.
    let split_index = match &hw.split {
        None => None,
        Some(split) => match (hw.family, &split.device, &hw.device) {
            (HwFamily::Nvidia, HwDevice::Index(j), HwDevice::Index(i)) if i != j => Some(*j),
            _ => return Err(BuildError::BadSplit),
        },
    };
    let on_split = |id: &str| {
        hw.split
            .as_ref()
            .is_some_and(|s| s.renditions.iter().any(|r| r == id))
    };
    let mut items = Vec::new();
    for (index, r) in t.renditions.iter().enumerate() {
        if let Video::Encode(v) = &r.video {
            let ordinal = items.len();
            let cpu = on_cpu(&r.id).is_some() || hw.family.encoder(v.codec).is_none();
            items.push(Item {
                index,
                ordinal,
                id: &r.id,
                v,
                cpu,
                split: !cpu && on_split(&r.id),
            });
        }
    }
    if !items.iter().any(|i| !i.cpu && !i.split) {
        // Nothing for the device: the selection should not have chosen it.
        return Err(BuildError::NoDeviceRendition);
    }

    let mut ctx = Ctx {
        t,
        req,
        src,
        hw,
        hops: Vec::new(),
    };
    let deint = filters::deinterlace_plan(t.deinterlace, src.field_order);
    let field = t.deinterlace_rate == DeinterlaceRate::Field;
    let shared_sw = Shared {
        chain: Vec::new(),
        doubles_rate: deint.is_some() && field,
    };

    // Options before the input.
    let mut input = Vec::new();
    if let Some(api) = api {
        input.extend(hw_device_args(api, hw.device.handle()).ok_or(
            BuildError::DeviceMismatch {
                family: hw.family.as_str(),
            },
        )?);
        if hw.decode == DecodeOn::Device {
            input.extend(hw_decode_args(
                api,
                src.video_codec.and_then(super::SourceCodec::probe_name),
            ));
        }
    }
    let decoder = match (api, hw.decode) {
        (Some(HwApi::Qsv), DecodeOn::Device) => {
            match src
                .video_codec
                .and_then(super::SourceCodec::probe_name)
                .and_then(crate::probe::qsv_decoder)
            {
                Some(d) => format!("qsv ({d})"),
                None => "qsv".into(),
            }
        }
        (Some(api), DecodeOn::Device) => api.hwaccel().to_owned(),
        _ => "software".into(),
    };
    if hw.decode == DecodeOn::Software {
        let reason = hw
            .decode_reason
            .clone()
            .unwrap_or_else(|| "decode is set to sw".into());
        ctx.hops.push(SwHop {
            stage: "decode",
            rendition: None,
            detail: match api {
                Some(_) => format!("decoded on the CPU and uploaded once ({reason})"),
                None => format!("decoded and filtered on the CPU ({reason})"),
            },
        });
    }

    let crop = match &t.crop {
        Some(c) => Some(filters::crop_filter(c, src)?),
        None => None,
    };
    let device_items: Vec<&Item<'_>> = items.iter().filter(|i| !i.cpu && !i.split).collect();
    let cpu_items: Vec<&Item<'_>> = items.iter().filter(|i| i.cpu).collect();
    let split_items: Vec<&Item<'_>> = items.iter().filter(|i| i.split).collect();

    // Chains per encoded rendition, plus encoder plans.
    let mut chains: Vec<(usize, Vec<String>)> = Vec::new();
    let mut plans: Vec<Option<EncodePlan>> = t.renditions.iter().map(|_| None).collect();
    let graph = match api {
        // AMF with software decoding: the CPU graph of task 13.2, AMF encoders on the device.
        None => {
            let shared = filters::shared_chain(t, caps, src)?;
            for item in &items {
                let (chain, plan) = if item.cpu {
                    cpu_plan(&ctx, item.id, item.v, item.ordinal, &shared)?
                } else {
                    let chain = sw_chain(&ctx, item.id, item.v, device_format(item.v))?;
                    let plan = device_plan(&ctx, item.id, item.v, item.ordinal, &shared)?;
                    ctx.hops.push(SwHop {
                        stage: "encode",
                        rendition: Some(item.id.to_owned()),
                        detail: "the AMF encoder reads frames from system memory on Linux".into(),
                    });
                    (chain, plan)
                };
                chains.push((item.ordinal, chain));
                plans[item.index] = Some(plan);
            }
            let refs: Vec<&[String]> = {
                chains.sort_by_key(|(o, _)| *o);
                chains.iter().map(|(_, c)| c.as_slice()).collect()
            };
            filters::graph(&shared, &refs).unwrap_or_default()
        }
        Some(api) => {
            let dl_fmt = if cpu_items
                .iter()
                .chain(&split_items)
                .any(|i| i.v.pix_fmt.is_some_and(PixFmt::is_10bit))
            {
                "p010le"
            } else {
                "nv12"
            };
            let up_fmt = if device_items
                .iter()
                .any(|i| i.v.pix_fmt.is_some_and(PixFmt::is_10bit))
            {
                "p010le"
            } else {
                "nv12"
            };
            // The device deinterlacer, if the build has one.
            let device_deint = deint
                .as_ref()
                .map(|plan| device_deinterlacer(api, caps, plan, field));

            // Device branches and their chains.
            let mut device_chains = Vec::new();
            for item in &device_items {
                let pending_crop = match (&crop, hw.decode, api) {
                    (Some(c), DecodeOn::Device, HwApi::Cuda | HwApi::Vaapi) => Some(c.clone()),
                    _ => None,
                };
                let mut chain = device_chain(&mut ctx, api, item.id, item.v, pending_crop)?;
                if hw.family == HwFamily::Amf {
                    let fmt = device_format(item.v);
                    chain.extend(["hwdownload".to_owned(), format!("format={fmt}")]);
                    ctx.hops.push(SwHop {
                        stage: "encode",
                        rendition: Some(item.id.to_owned()),
                        detail: "the AMF encoder reads frames from system memory on Linux: one \
                                 hwdownload after the VAAPI filters"
                            .into(),
                    });
                }
                let plan = device_plan(&ctx, item.id, item.v, item.ordinal, &shared_sw)?;
                device_chains.push((item.ordinal, chain));
                plans[item.index] = Some(plan);
            }
            // CPU branches.
            let mut cpu_chains = Vec::new();
            for item in &cpu_items {
                let (chain, plan) = cpu_plan(&ctx, item.id, item.v, item.ordinal, &shared_sw)?;
                cpu_chains.push((item.ordinal, chain));
                plans[item.index] = Some(plan);
            }
            // Branches of the second GPU: the frames come from system memory (the shared
            // download, or the software decoder) and go up once to that device.
            if let Some(j) = split_index {
                let upload_j = format!("hwupload_cuda=device={j}");
                for item in &split_items {
                    let mut chain = vec![
                        format!("format={}", device_format(item.v)),
                        upload_j.clone(),
                    ];
                    // Any upload inside the device chain (a pad on the CPU) must go to the
                    // second device too: the generic `hwupload` uses the filter device.
                    chain.extend(
                        device_chain(&mut ctx, api, item.id, item.v, None)?
                            .into_iter()
                            .map(|f| if f == "hwupload" { upload_j.clone() } else { f }),
                    );
                    ctx.hops.push(SwHop {
                        stage: "split",
                        rendition: Some(item.id.to_owned()),
                        detail: format!(
                            "encoded on the second GPU nvidia:{j}: one upload from system memory"
                        ),
                    });
                    let plan = device_plan(&ctx, item.id, item.v, item.ordinal, &shared_sw)?;
                    cpu_chains.push((item.ordinal, chain));
                    plans[item.index] = Some(plan);
                }
            }

            let mut g = Graph::default();
            let mut head: Vec<String> = Vec::new();
            let device_tails: Vec<(String, Vec<String>)> = device_chains
                .into_iter()
                .map(|(o, c)| (format!("v{o}"), c))
                .collect();
            cpu_chains.sort_by_key(|(o, _)| *o);
            let cpu_tails: Vec<(String, Vec<String>)> = cpu_chains
                .into_iter()
                .map(|(o, c)| (format!("v{o}"), c))
                .collect();
            match hw.decode {
                DecodeOn::Device => {
                    if let (Some(c), HwApi::Qsv) = (&t.crop, api) {
                        head.push(qsv::crop(c));
                    }
                    if let (Some(plan), Some(device)) = (&deint, &device_deint) {
                        match device {
                            Some(f) => head.push(f.clone()),
                            None => {
                                // No device deinterlacer in this build: download, deinterlace
                                // on the CPU, upload.
                                let sw = filters::deinterlacer(caps)?;
                                head.extend(download(api, caps, up_fmt));
                                head.push(sw_deint(sw, plan, field));
                                head.extend(upload(api, up_fmt));
                                ctx.hops.push(SwHop {
                                    stage: "deinterlace",
                                    rendition: None,
                                    detail: format!(
                                        "this ffmpeg has no device deinterlacer for {}: \
                                         download, {sw}, upload",
                                        api.hwaccel()
                                    ),
                                });
                            }
                        }
                    }
                    let mut tails = device_tails;
                    if !cpu_tails.is_empty() {
                        // One download feeds every CPU rendition.
                        let mut dl: Vec<String> = download(api, caps, dl_fmt).to_vec();
                        if matches!(api, HwApi::Cuda | HwApi::Vaapi)
                            && let Some(c) = &crop
                        {
                            dl.push(c.clone());
                        }
                        let ids: Vec<&str> = cpu_items.iter().map(|i| i.id).collect();
                        let split_ids: Vec<&str> = split_items.iter().map(|i| i.id).collect();
                        ctx.hops.push(SwHop {
                            stage: "cpu_renditions",
                            rendition: None,
                            detail: match (ids.is_empty(), split_ids.is_empty()) {
                                (_, true) => format!(
                                    "one hwdownload feeds the renditions encoded on the CPU: {}",
                                    ids.join(", ")
                                ),
                                (true, false) => format!(
                                    "one hwdownload feeds the renditions of the second GPU: {}",
                                    split_ids.join(", ")
                                ),
                                (false, false) => format!(
                                    "one hwdownload feeds the renditions encoded on the CPU: {} \
                                     and those of the second GPU: {}",
                                    ids.join(", "),
                                    split_ids.join(", ")
                                ),
                            },
                        });
                        let cpu = g.label("d");
                        tails.push((cpu.clone(), dl));
                        g.branch("0:v:0", head, tails);
                        g.branch(&cpu, Vec::new(), cpu_tails);
                    } else {
                        g.branch("0:v:0", head, tails);
                    }
                }
                DecodeOn::Software => {
                    if let Some(c) = &crop {
                        head.push(c.clone());
                    }
                    // Without a device deinterlacer the frames are deinterlaced before the
                    // upload, where they are in system memory anyway.
                    let mut up_side: Vec<String> = Vec::new();
                    let mut sw_side: Vec<String> = Vec::new();
                    match (&deint, &device_deint) {
                        (Some(plan), Some(Some(f))) => {
                            up_side.extend(upload(api, up_fmt));
                            up_side.push(f.clone());
                            sw_side.push(sw_deint(filters::deinterlacer(caps)?, plan, field));
                        }
                        (Some(plan), _) => {
                            head.push(sw_deint(filters::deinterlacer(caps)?, plan, field));
                            up_side.extend(upload(api, up_fmt));
                        }
                        (None, _) => up_side.extend(upload(api, up_fmt)),
                    }
                    if cpu_tails.is_empty() {
                        head.extend(up_side);
                        g.branch("0:v:0", head, device_tails);
                    } else {
                        // Split in system memory: the CPU renditions never touch the device.
                        let up = g.label("u");
                        let sw = g.label("w");
                        g.branch(
                            "0:v:0",
                            head,
                            vec![(up.clone(), up_side), (sw.clone(), sw_side)],
                        );
                        g.branch(&up, Vec::new(), device_tails);
                        g.branch(&sw, Vec::new(), cpu_tails);
                    }
                }
            }
            g.render()
        }
    };

    let summary = PipelineSummary {
        hw: hw.family.as_str(),
        device: Some(hw.device.probe_id()),
        decoder,
        sw_hops: ctx.hops,
        split_device: split_index.map(|j| HwDevice::Index(j).probe_id()),
    };
    Ok(VideoPart {
        input,
        graph: Some(graph),
        plans,
        summary,
    })
}

/// A software deinterlacer with the options of task 13.2.
fn sw_deint(name: &str, plan: &filters::DeintPlan, field: bool) -> String {
    format!(
        "{name}=mode={}:parity={}:deint={}",
        if field { "send_field" } else { "send_frame" },
        plan.parity,
        plan.deint
    )
}

/// The device deinterlacer of `api`; `None` when the build has none.
fn device_deinterlacer(
    api: HwApi,
    caps: &crate::probe::Capabilities,
    plan: &filters::DeintPlan,
    field: bool,
) -> Option<String> {
    match api {
        HwApi::Cuda => nvidia::deinterlace(caps, plan, field),
        HwApi::Vaapi => vaapi::deinterlace(caps, plan, field),
        HwApi::Qsv => qsv::deinterlace(caps, plan, field),
    }
}

/// The software chain of a rendition with an explicit pixel format.
fn sw_chain(
    ctx: &Ctx<'_>,
    id: &str,
    v: &VideoEncode,
    pix_fmt: &'static str,
) -> Result<Vec<String>, BuildError> {
    filters::rendition_chain(&ChainSpec {
        rendition: id,
        fps: v.fps.or(ctx.t.fps),
        width: v.width,
        height: v.height,
        resize: v.resize.unwrap_or(Resize::Fit),
        background: v.background.as_deref(),
        sar: v.sar.as_deref(),
        dar: v.dar.as_deref(),
        interlace: v.interlace,
        pix_fmt,
        source: ctx.src,
    })
}

/// A rendition encoded on the CPU: the software chain and encoder of task 13.2, noted.
fn cpu_plan(
    ctx: &Ctx<'_>,
    id: &str,
    v: &VideoEncode,
    ordinal: usize,
    shared: &Shared,
) -> Result<(Vec<String>, EncodePlan), BuildError> {
    let vctx = video::Context {
        transcoder: ctx.t,
        capabilities: ctx.req.capabilities,
        source: ctx.src,
        shared,
    };
    let mut plan = video::plan(&vctx, id, v, ordinal)?;
    let reason = ctx
        .hw
        .cpu_renditions
        .iter()
        .find(|c| c.id == id)
        .map_or_else(
            || {
                format!(
                    "{} has no {:?} encoder in this pipeline",
                    ctx.hw.family.as_str(),
                    v.codec
                )
            },
            |c| c.reason.clone(),
        );
    plan.notes.push(BuildNote::OnCpu { reason });
    let chain = std::mem::take(&mut plan.chain);
    Ok((chain, plan))
}

/// The device chain of one rendition: crop (CUDA and VAAPI), frame rate, pixel aspect, resize
/// strategy, pixel format, SAR and field flags.
fn device_chain(
    ctx: &mut Ctx<'_>,
    api: HwApi,
    id: &str,
    v: &VideoEncode,
    pending_crop: Option<String>,
) -> Result<Vec<String>, BuildError> {
    let caps = ctx.req.capabilities;
    let format = device_format(v);
    let mut chain = Vec::new();
    let mut after_crop = false;
    if let Some(c) = pending_crop {
        chain.push(c);
        after_crop = true;
    }
    if let Some(fps) = v.fps.or(ctx.t.fps) {
        chain.push(format!("fps={fps}"));
    }
    let spec = ChainSpec {
        rendition: id,
        fps: None,
        width: v.width,
        height: v.height,
        resize: v.resize.unwrap_or(Resize::Fit),
        background: v.background.as_deref(),
        sar: v.sar.as_deref(),
        dar: v.dar.as_deref(),
        interlace: v.interlace,
        pix_fmt: format,
        source: ctx.src,
    };
    let both = v.width.is_some() && v.height.is_some();
    let out_sar = filters::output_sar(&spec, both)?;
    let mut scaled = false;
    let push_scale = |chain: &mut Vec<String>, s: Scale| {
        chain.push(scaler(api, caps, &s));
    };
    if let Some(factor) = filters::aspect_factor(out_sar, ctx.src.sar) {
        push_scale(
            &mut chain,
            Scale {
                w: Some(format!("trunc({factor}/2)*2")),
                h: Some("ih".into()),
                keep: Keep::Exact,
                format,
                after_crop,
            },
        );
        after_crop = false;
        scaled = true;
    }
    match (v.width, v.height) {
        (Some(w), Some(h)) => {
            let resize = v.resize.unwrap_or(Resize::Fit);
            match resize {
                Resize::Scale => push_scale(
                    &mut chain,
                    Scale {
                        w: Some(w.to_string()),
                        h: Some(h.to_string()),
                        keep: Keep::Exact,
                        format,
                        after_crop,
                    },
                ),
                Resize::Fit | Resize::Crop => {
                    let color =
                        filters::parse_color(id, v.background.as_deref().unwrap_or("#000000"))?;
                    let ops = keep_aspect(ctx, api, id, w, h, resize, color, format, after_crop)?;
                    chain.extend(ops);
                }
            }
            scaled = true;
        }
        (Some(w), None) => {
            push_scale(
                &mut chain,
                Scale {
                    w: Some(w.to_string()),
                    h: Some(keep_dim(api, "h", w)),
                    keep: Keep::Exact,
                    format,
                    after_crop,
                },
            );
            scaled = true;
        }
        (None, Some(h)) => {
            push_scale(
                &mut chain,
                Scale {
                    w: Some(keep_dim(api, "w", h)),
                    h: Some(h.to_string()),
                    keep: Keep::Exact,
                    format,
                    after_crop,
                },
            );
            scaled = true;
        }
        (None, None) => {}
    }
    if !scaled {
        // The format (and a pending crop) still need a scaler.
        push_scale(
            &mut chain,
            Scale {
                w: None,
                h: None,
                keep: Keep::Exact,
                format,
                after_crop,
            },
        );
    }
    let _ = caps;
    chain.push(format!("setsar=sar={}/{}", out_sar.0, out_sar.1));
    if let Some(interlace) = v.interlace {
        let order = match interlace {
            Interlace::Tff => "tff",
            Interlace::Bff => "bff",
            Interlace::Mbaff => {
                return Err(video::unsupported(id, "mbaff on a GPU encoder", v.codec));
            }
        };
        chain.push(format!("setfield=mode={order}"));
    }
    Ok(chain)
}

/// The other dimension when only one is set: the input aspect, rounded to even numbers.
fn keep_dim(api: HwApi, which: &str, given: u32) -> String {
    match (api, which) {
        // `scale_cuda` and `scale_vaapi` evaluate sizes like `scale` does: -2 keeps the aspect.
        (HwApi::Cuda | HwApi::Vaapi, _) => "-2".into(),
        // `vpp_qsv` has only -1 (odd sizes possible): compute it.
        (HwApi::Qsv, "h") => format!("trunc({given}*ih/iw/2)*2"),
        (HwApi::Qsv, _) => format!("trunc({given}*iw/ih/2)*2"),
    }
}

/// `fit` (scale inside, pad) and `crop` (scale covering, crop) on the device.
#[allow(clippy::too_many_arguments)]
fn keep_aspect(
    ctx: &mut Ctx<'_>,
    api: HwApi,
    id: &str,
    w: u32,
    h: u32,
    resize: Resize,
    color: u32,
    format: &'static str,
    after_crop: bool,
) -> Result<Vec<String>, BuildError> {
    let caps = ctx.req.capabilities;
    // QSV has no aspect-keeping scaler and no pad: map to VAAPI and back (no copy).
    let (via, wrap) = match api {
        HwApi::Qsv => {
            if caps.has_filter("scale_vaapi")
                && caps.has_filter("hwmap")
                && (resize == Resize::Crop || caps.has_filter("pad_vaapi"))
            {
                (HwApi::Vaapi, true)
            } else {
                return Ok(sw_keep_aspect(ctx, api, id, w, h, resize, color, format));
            }
        }
        other => (other, false),
    };
    let mut ops = Vec::new();
    if wrap {
        ops.push("hwmap=derive_device=vaapi".to_owned());
    }
    let keep = if resize == Resize::Fit {
        Keep::Decrease
    } else {
        Keep::Increase
    };
    ops.push(scaler(
        via,
        caps,
        &Scale {
            w: Some(w.to_string()),
            h: Some(h.to_string()),
            keep,
            format,
            after_crop,
        },
    ));
    if resize == Resize::Fit {
        match device_pad(via, caps, w, h, color, format) {
            Some(pad) => ops.push(pad),
            None => {
                // No device pad for this format: pad on the CPU.
                let sw_fmt = if format == "p010le" {
                    "yuv420p10le"
                } else {
                    "yuv420p"
                };
                if wrap {
                    ops.push("hwmap=derive_device=qsv".into());
                    ops.push("format=qsv".into());
                }
                ops.extend(download(api, caps, format));
                ops.push(format!("format={sw_fmt}"));
                ops.push(sw_pad(w, h, color));
                ops.extend(upload(api, format));
                ctx.hops.push(SwHop {
                    stage: "pad",
                    rendition: Some(id.to_owned()),
                    detail: format!(
                        "no device pad filter for {format} in this ffmpeg: download, pad, upload"
                    ),
                });
                return Ok(ops);
            }
        }
    } else {
        // The crop moves the frame's crop fields; the next scaler applies them.
        ops.push(format!("crop=w={w}:h={h}"));
        ops.push(scaler(
            via,
            caps,
            &Scale {
                w: Some(w.to_string()),
                h: Some(h.to_string()),
                keep: Keep::Exact,
                format,
                after_crop: true,
            },
        ));
    }
    if wrap {
        ops.push("hwmap=derive_device=qsv".into());
        ops.push("format=qsv".into());
    }
    Ok(ops)
}

/// `fit` or `crop` through system memory, for a family without the device filters.
#[allow(clippy::too_many_arguments)]
fn sw_keep_aspect(
    ctx: &mut Ctx<'_>,
    api: HwApi,
    id: &str,
    w: u32,
    h: u32,
    resize: Resize,
    color: u32,
    format: &'static str,
) -> Vec<String> {
    let sw_fmt = if format == "p010le" {
        "yuv420p10le"
    } else {
        "yuv420p"
    };
    let mut ops: Vec<String> = download(api, ctx.req.capabilities, format).to_vec();
    ops.push(format!("format={sw_fmt}"));
    match resize {
        Resize::Fit => {
            ops.push(format!(
                "scale=w={w}:h={h}:force_original_aspect_ratio=decrease:force_divisible_by=2"
            ));
            ops.push(sw_pad(w, h, color));
        }
        _ => {
            ops.push(format!(
                "scale=w={w}:h={h}:force_original_aspect_ratio=increase:force_divisible_by=2"
            ));
            ops.push(format!("crop=w={w}:h={h}"));
        }
    }
    ops.extend(upload(api, format));
    ctx.hops.push(SwHop {
        stage: "resize",
        rendition: Some(id.to_owned()),
        detail: "this ffmpeg lacks the VAAPI filters QSV borrows for fit and crop: download, \
                 scale, upload"
            .into(),
    });
    ops
}

/// The software pad of `fit`.
fn sw_pad(w: u32, h: u32, color: u32) -> String {
    format!("pad=w={w}:h={h}:x=(ow-iw)/2:y=(oh-ih)/2:color=0x{color:06X}")
}

/// The device pad of `api`, if the build has one for `format`.
fn device_pad(
    api: HwApi,
    caps: &crate::probe::Capabilities,
    w: u32,
    h: u32,
    color: u32,
    format: &str,
) -> Option<String> {
    let name = match api {
        // `pad_cuda` takes 8-bit formats only.
        HwApi::Cuda if format == "nv12" => "pad_cuda",
        HwApi::Vaapi => "pad_vaapi",
        _ => return None,
    };
    caps.has_filter(name).then(|| {
        format!("{name}=w={w}:h={h}:x=trunc((ow-iw)/4)*2:y=trunc((oh-ih)/4)*2:color=0x{color:06X}")
    })
}

/// The encoder plan of a device rendition.
fn device_plan(
    ctx: &Ctx<'_>,
    id: &str,
    v: &VideoEncode,
    ordinal: usize,
    shared: &Shared,
) -> Result<EncodePlan, BuildError> {
    let t = ctx.t;
    let caps = ctx.req.capabilities;
    let family = ctx.hw.family;
    let encoder = family
        .encoder(v.codec)
        .ok_or_else(|| video::unsupported(id, "this codec on a GPU", v.codec))?;
    if !caps.has_encoder(encoder) {
        return Err(BuildError::EncoderUnavailable {
            rendition: id.to_owned(),
            encoder,
        });
    }
    if v.codec == VideoCodec::Av1 && caps.av1_ts.status == crate::probe::Av1TsStatus::Unsupported {
        return Err(BuildError::Av1NotCarried);
    }
    if t.open_gop {
        return Err(video::unsupported(
            id,
            "open GOPs on a GPU encoder",
            v.codec,
        ));
    }
    let ten_bit = v.pix_fmt.is_some_and(PixFmt::is_10bit);
    if ten_bit && v.codec == VideoCodec::H264 {
        return Err(video::unsupported(
            id,
            "10-bit H.264 on a GPU encoder",
            v.codec,
        ));
    }
    let rc = video::rate(id, v)?;
    let fps = v.fps.or(t.fps);
    let known_fps = fps.map(|f| f.as_f64()).or_else(|| {
        let source = ctx.src.fps?.as_f64();
        Some(if shared.doubles_rate {
            source * 2.0
        } else {
            source
        })
    });
    let key = video::keyframes(t.gop, known_fps);
    let enc = Encode {
        id,
        v,
        rc: &rc,
        key: &key,
        ten_bit,
        caps,
        encoder,
    };
    let mut notes = Vec::new();
    let mut args = vec!["-c:v".to_owned(), encoder.to_owned()];
    match family {
        HwFamily::Nvidia => nvidia::encode(&enc, &mut args)?,
        HwFamily::Qsv => qsv::encode(&enc, &mut args)?,
        HwFamily::Vaapi => vaapi::encode(&enc, &mut args, &mut notes)?,
        HwFamily::Amf => amf::encode(&enc, &mut args)?,
    }
    let options = super::resolve_encoder_options(id, family.extra_family(), &v.encoder_options)?;
    for (key, value) in &options.plain {
        video::opt(&mut args, key, value);
    }
    notes.extend(options.notes);
    let extra = super::resolve_extra(
        id,
        gammity_config::extra_args::Track::Video,
        family.extra_family(),
        &v.extra_args,
        ":v",
    )?;
    extra.apply(&mut args, ":v");
    notes.extend(extra.notes);
    Ok(EncodePlan {
        ordinal,
        encoder,
        chain: Vec::new(),
        args,
        notes,
    })
}

/// What the encoder option mappings of the families need.
pub(super) struct Encode<'a> {
    pub id: &'a str,
    pub v: &'a VideoEncode,
    pub rc: &'a Rate,
    pub key: &'a KeyframePlan,
    pub ten_bit: bool,
    /// What this ffmpeg can do (options that older builds lack are left out).
    pub caps: &'a Capabilities,
    /// The ffmpeg encoder name.
    pub encoder: &'static str,
}

impl Encode<'_> {
    /// The preset on the `p1` (fastest) to `p7` (slowest) scale; `None` when not set.
    pub(super) fn preset_step(&self) -> Result<Option<u8>, BuildError> {
        let Some(preset) = self.v.preset.as_deref() else {
            return Ok(None);
        };
        let name = video::software_preset(self.v.codec, self.id, Some(preset))?;
        Ok(Some(match name.as_str() {
            "ultrafast" => 1,
            "superfast" => 2,
            "veryfast" | "faster" => 3,
            "fast" | "medium" => 4,
            "slow" => 5,
            "slower" => 6,
            _ => 7,
        }))
    }

    /// `-g` and the forced keyframes on the source timeline (AD-36).
    pub(super) fn keyframe_args(&self, args: &mut Vec<String>) {
        video::opt(args, "g", self.key.gop_frames);
        if let Some(seconds) = self.key.seconds {
            video::opt(args, "force_key_frames", video::force_key_frames(seconds));
        }
    }

    /// `-b`, `-maxrate` and `-bufsize` of the rate.
    pub(super) fn bitrate_args(&self, args: &mut Vec<String>) {
        if let Some(b) = self.rc.bitrate {
            video::opt(args, "b", format!("{b}k"));
        }
        if let Some(b) = self.rc.max {
            video::opt(args, "maxrate", format!("{b}k"));
        }
        if let Some(b) = self.rc.buffer {
            video::opt(args, "bufsize", format!("{b}k"));
        }
    }

    /// The profile, `main10` for 10-bit HEVC when none is set (AV1 `main` covers 8 and 10
    /// bits).
    pub(super) fn profile(&self) -> Option<&str> {
        match (self.v.profile.as_deref(), self.v.codec, self.ten_bit) {
            (Some(p), _, _) => Some(p),
            (None, VideoCodec::Hevc, true) => Some("main10"),
            _ => None,
        }
    }

    pub(super) fn unsupported(&self, what: &'static str) -> BuildError {
        video::unsupported(self.id, what, self.v.codec)
    }

    /// Errors for `crf` together with a peak rate, which the family cannot combine.
    pub(super) fn no_capped_crf(&self) -> Result<(), BuildError> {
        if self.rc.mode == RateControl::Crf && self.rc.max.is_some() {
            return Err(self.unsupported("rate control \"crf\" with max_bitrate_kbps"));
        }
        Ok(())
    }

    /// Whether this rendition is AV1.
    pub(super) fn av1(&self) -> bool {
        self.v.codec == VideoCodec::Av1
    }

    /// The `crf` (0 to 63, the scale of the software AV1 encoders) as an AV1 `qindex` (0 to
    /// 255), which the VAAPI and AMF AV1 encoders take as their constant quantiser: the
    /// quantizer-to-qindex table of libaom and SVT-AV1 (four steps per value, 63 is 255).
    pub(super) fn av1_qindex(crf: u32) -> u32 {
        if crf >= 63 { 255 } else { crf * 4 }
    }
}

/// A filter graph built from labelled chains.
#[derive(Debug, Default)]
struct Graph {
    chains: Vec<String>,
    next: usize,
}

impl Graph {
    /// A fresh intermediate label.
    fn label(&mut self, prefix: &str) -> String {
        let label = format!("{prefix}{}", self.next);
        self.next += 1;
        label
    }

    /// `[input]filters[out...]`, with a split when there is more than one output.
    fn chain(&mut self, input: &str, filters: Vec<String>, outputs: &[String]) {
        let mut filters = filters;
        if outputs.len() > 1 {
            filters.push(format!("split={}", outputs.len()));
        }
        if filters.is_empty() {
            filters.push("null".into());
        }
        let outs: String = outputs.iter().map(|o| format!("[{o}]")).collect();
        self.chains
            .push(format!("[{input}]{}{outs}", filters.join(",")));
    }

    /// `head` from `input`, then one branch per tail `(label, chain)`; a single tail continues
    /// the head without a split.
    fn branch(&mut self, input: &str, head: Vec<String>, tails: Vec<(String, Vec<String>)>) {
        if tails.len() == 1 {
            let mut head = head;
            let (label, chain) = tails.into_iter().next().unwrap_or_default();
            head.extend(chain);
            self.chain(input, head, &[label]);
            return;
        }
        let splits: Vec<String> = tails.iter().map(|_| self.label("s")).collect();
        self.chain(input, head, &splits);
        for (split, (label, chain)) in splits.iter().zip(tails) {
            self.chain(split, chain, &[label]);
        }
    }

    fn render(self) -> String {
        self.chains.join(";")
    }
}
