//! Picking the pipeline of a transcoder from the probe (task 13.5, AD-60).
//!
//! - `hw: "none"` is software. `hw: "auto"` tries NVENC, QSV, VAAPI and AMF in that order and
//!   falls back to software; an explicit family must work or the transcoder fails (AD-35:
//!   `failed`, retried every 60 s).
//! - A device is usable for a ladder when it matches `device` (an index for NVIDIA, a render
//!   node for the others, `auto` for the first one that works; task 13.6 adds placement by free
//!   sessions), its encoder test passed for at least one rendition's codec, and the device
//!   scaler of the family exists in the build and did not fail its test on that device.
//! - Renditions the device cannot encode (MPEG-2, 10-bit H.264, interlaced output with a size
//!   change or on VAAPI/AMF, a codec whose test failed, such as AV1 on an NVIDIA GPU older
//!   than Ada) are encoded on the CPU in the same process.
//! - Decoding: `decode: "sw"` is software; `auto` decodes on the device when the probe's decode
//!   test of the source codec passed on it, else in software with one upload; `hw` needs the
//!   device decoder and fails when its test failed or the codec has no hardware decoder.

use gammity_config::model::{DecodeMode, HwKind, PixFmt, Video, VideoCodec, VideoEncode};

use super::{CpuRendition, DecodeOn, HwDevice, HwFamily, HwPipeline};
use crate::command::{Pipeline, SourceCodec, SourceFacts};
use crate::probe::{Capabilities, DeviceTestKind, GpuDevice, GpuVendor, HwApi};
use crate::profile::{DeviceSelector, ResolvedTranscoder};

/// The chosen pipeline and what the operator should know about the choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The pipeline to build.
    pub pipeline: Pipeline,
    /// Why a fallback happened (status notes).
    pub notes: Vec<String>,
}

/// Why an explicit hardware family cannot run the transcoder.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    /// No device of the family can run the ladder.
    #[error("hw {hw:?} cannot run this transcoder: {reason}")]
    NoDevice {
        /// The family.
        hw: &'static str,
        /// Why, per device tried.
        reason: String,
    },
}

/// What the probe allows for a transcoder before GPU capacity is considered (task 13.6 places
/// it with the [`crate::gpu::GpuManager`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// No device is needed or wanted: `hw: "none"`, nothing to encode, open GOPs, or no GPU can
    /// run the ladder under `hw: "auto"`. The notes say why, when there is something to say.
    Software(Vec<String>),
    /// Devices that can run the ladder, in preference order (family order of `hw: "auto"`,
    /// then probe order).
    Devices {
        /// The usable pipelines, one per device.
        candidates: Vec<Candidate>,
        /// Why devices were skipped, all of them.
        skipped: Vec<String>,
        /// `hw` names a family (`nvenc`, `qsv`, `vaapi`, `amf`): no other family may run it.
        explicit: bool,
        /// Devices of the same families that `device` does not name but could run the ladder:
        /// only the second GPU of a split ladder (`on_full: "split"`) may come from here.
        others: Vec<Candidate>,
    },
    /// An explicit family has no usable device.
    Error(SelectError),
}

/// A device the probe says can run the ladder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The pipeline on that device (with the renditions it cannot encode on the CPU).
    pub pipeline: HwPipeline,
    /// The devices skipped before this one and why (status notes when this one is chosen).
    pub skipped_before: Vec<String>,
}

impl Candidate {
    /// The status notes of running this candidate as it is.
    #[must_use]
    pub fn notes(&self, explicit: bool) -> Vec<String> {
        let pipeline = &self.pipeline;
        let mut notes = Vec::new();
        if !explicit && !self.skipped_before.is_empty() {
            notes.push(format!(
                "hw auto skipped {}",
                self.skipped_before.join("; ")
            ));
        }
        if let Some(r) = &pipeline.decode_reason {
            notes.push(format!("the source is decoded in software: {r}"));
        }
        for c in &pipeline.cpu_renditions {
            notes.push(format!(
                "rendition {:?} is encoded on the CPU: {}",
                c.id, c.reason
            ));
        }
        notes
    }
}

/// The note of a ladder that runs on the CPU because no GPU can run it.
#[must_use]
pub fn no_gpu_note(skipped: &[String]) -> String {
    format!(
        "no GPU can run this transcoder, it runs on the CPU ({})",
        skipped.join("; ")
    )
}

/// Picks the pipeline: the first device that can run the ladder, without looking at its load
/// (the GPU manager of task 13.6 does that with [`candidates`]).
///
/// # Errors
/// [`SelectError`] when an explicit family (`hw` other than `auto` and `none`) has no usable
/// device.
pub fn select(
    t: &ResolvedTranscoder,
    caps: &Capabilities,
    source: &SourceFacts,
) -> Result<Selection, SelectError> {
    match candidates(t, caps, source) {
        Choice::Software(notes) => Ok(Selection {
            pipeline: Pipeline::Software,
            notes,
        }),
        Choice::Error(e) => Err(e),
        Choice::Devices {
            candidates,
            skipped,
            explicit,
            ..
        } => match candidates.into_iter().next() {
            Some(c) => Ok(Selection {
                notes: c.notes(explicit),
                pipeline: Pipeline::Hardware(c.pipeline),
            }),
            None => Ok(Selection {
                pipeline: Pipeline::Software,
                notes: vec![no_gpu_note(&skipped)],
            }),
        },
    }
}

/// Every device the probe says can run the ladder, in preference order.
#[must_use]
pub fn candidates(t: &ResolvedTranscoder, caps: &Capabilities, source: &SourceFacts) -> Choice {
    let families: &[HwFamily] = match t.hw {
        HwKind::None => return Choice::Software(Vec::new()),
        HwKind::Auto => &HwFamily::AUTO_ORDER,
        kind => match HwFamily::from_kind(kind) {
            Some(f) => match f {
                HwFamily::Nvidia => &[HwFamily::Nvidia],
                HwFamily::Qsv => &[HwFamily::Qsv],
                HwFamily::Vaapi => &[HwFamily::Vaapi],
                HwFamily::Amf => &[HwFamily::Amf],
            },
            None => return Choice::Software(Vec::new()),
        },
    };
    let explicit = t.hw != HwKind::Auto;
    let encoded: Vec<(&str, &VideoEncode)> = t
        .renditions
        .iter()
        .filter_map(|r| match &r.video {
            Video::Encode(v) => Some((r.id.as_str(), v.as_ref())),
            Video::Copy(_) => None,
        })
        .collect();
    if encoded.is_empty() {
        // Nothing to encode: no device needed.
        return Choice::Software(Vec::new());
    }
    if t.open_gop {
        return Choice::Software(vec![
            "open GOPs need a software encoder: the transcoder runs on the CPU".into(),
        ]);
    }

    let mut reasons = Vec::new();
    let mut found = Vec::new();
    let mut others = Vec::new();
    for &family in families {
        if t.device != DeviceSelector::Auto {
            for device in caps
                .devices
                .iter()
                .filter(|d| fits(family, d) && !matches_selector(&t.device, d))
            {
                if let Ok(pipeline) = try_device(t, caps, source, family, device, &encoded) {
                    others.push(Candidate {
                        pipeline,
                        skipped_before: Vec::new(),
                    });
                }
            }
        }
        let devices: Vec<&GpuDevice> = caps
            .devices
            .iter()
            .filter(|d| fits(family, d) && matches_selector(&t.device, d))
            .collect();
        if devices.is_empty() {
            reasons.push(format!("{}: no matching device", family.as_str()));
            continue;
        }
        for device in devices {
            match try_device(t, caps, source, family, device, &encoded) {
                Ok(pipeline) => found.push(Candidate {
                    pipeline,
                    skipped_before: reasons.clone(),
                }),
                Err(reason) => {
                    reasons.push(format!("{} on {}: {reason}", family.as_str(), device.id));
                }
            }
        }
    }
    if explicit && found.is_empty() {
        return Choice::Error(SelectError::NoDevice {
            hw: families.first().map_or("auto", |f| f.as_str()),
            reason: reasons.join("; "),
        });
    }
    if found.is_empty() {
        return Choice::Software(vec![no_gpu_note(&reasons)]);
    }
    Choice::Devices {
        candidates: found,
        skipped: reasons,
        explicit,
        others,
    }
}

/// Whether the family can drive the device at all.
fn fits(family: HwFamily, d: &GpuDevice) -> bool {
    match family {
        HwFamily::Nvidia => d.vendor == GpuVendor::Nvidia && d.index.is_some(),
        HwFamily::Qsv => d.vendor == GpuVendor::Intel && d.render_node.is_some(),
        HwFamily::Vaapi => d.vendor != GpuVendor::Nvidia && d.render_node.is_some(),
        HwFamily::Amf => d.vendor == GpuVendor::Amd && d.render_node.is_some(),
    }
}

fn matches_selector(selector: &DeviceSelector, d: &GpuDevice) -> bool {
    match selector {
        DeviceSelector::Auto => true,
        DeviceSelector::Index(i) => d.index == Some(*i),
        DeviceSelector::RenderNode(node) => d.render_node.as_deref() == Some(node.as_str()),
    }
}

/// Why a rendition cannot be encoded on the device (`None`: it can).
fn cpu_reason(
    family: HwFamily,
    caps: &Capabilities,
    device_id: &str,
    v: &VideoEncode,
) -> Option<String> {
    let Some(encoder) = family.encoder(v.codec) else {
        return Some(format!("{} has no {:?} encoder", family.as_str(), v.codec));
    };
    let ten_bit = v.pix_fmt.is_some_and(PixFmt::is_10bit);
    if v.codec == VideoCodec::H264 && (ten_bit || v.profile.as_deref() == Some("high10")) {
        return Some("10-bit H.264 is encoded on the CPU".into());
    }
    if family == HwFamily::Nvidia && super::nvidia::legacy_scaler(caps) {
        // ffmpeg 4.4: `scale_cuda` has no `format` and does not apply crop fields.
        if ten_bit {
            return Some(
                "this ffmpeg's scale_cuda cannot convert pixel formats (10-bit output \
                 needs a newer ffmpeg)"
                    .into(),
            );
        }
        if v.width.is_some()
            && v.height.is_some()
            && v.resize == Some(gammity_config::model::Resize::Crop)
        {
            return Some(
                "this ffmpeg's scale_cuda cannot crop to fill (resize \"crop\" needs a newer ffmpeg)"
                    .into(),
            );
        }
    }
    if v.interlace.is_some() {
        if matches!(family, HwFamily::Vaapi | HwFamily::Amf) {
            return Some(format!("{} has no interlaced encoding", family.as_str()));
        }
        if v.width.is_some() || v.height.is_some() {
            return Some("interlaced output with a size change needs the CPU scaler".into());
        }
        if v.interlace == Some(gammity_config::model::Interlace::Mbaff) {
            return Some("MBAFF needs libx264".into());
        }
    }
    if !caps.has_encoder(encoder) {
        return Some(format!("this ffmpeg has no {encoder}"));
    }
    if !caps.encoder_works(device_id, encoder) {
        let why = caps
            .tests
            .iter()
            .find(|t| t.device == device_id && t.encoder == encoder)
            .map_or_else(
                || ": it did not run".to_owned(),
                |t| format!(": {}", t.error.as_deref().unwrap_or("no reason")),
            );
        let hint = if v.codec == VideoCodec::Av1 {
            match family {
                HwFamily::Nvidia => " (AV1 encoding needs an NVIDIA Ada (RTX 40) or newer GPU)",
                HwFamily::Qsv => " (AV1 encoding needs Intel Arc or a Meteor Lake or newer iGPU)",
                HwFamily::Vaapi => {
                    " (AV1 encoding needs Intel Arc or newer, or AMD RDNA3 or newer)"
                }
                HwFamily::Amf => " (AV1 encoding needs AMD RDNA3 (RX 7000) or newer)",
            }
        } else {
            ""
        };
        return Some(format!(
            "the probe test of {encoder} did not pass on {device_id}{why}{hint}"
        ));
    }
    None
}

/// The pipeline on one device, or why the device cannot run the ladder.
fn try_device(
    t: &ResolvedTranscoder,
    caps: &Capabilities,
    source: &SourceFacts,
    family: HwFamily,
    device: &GpuDevice,
    encoded: &[(&str, &VideoEncode)],
) -> Result<HwPipeline, String> {
    let hw_device = match (family, device.index, device.render_node.as_deref()) {
        (HwFamily::Nvidia, Some(i), _) => HwDevice::Index(i),
        (_, _, Some(node)) if family != HwFamily::Nvidia => HwDevice::RenderNode(node.to_owned()),
        _ => return Err("no usable device handle".into()),
    };
    let id = hw_device.probe_id();
    let mut cpu = Vec::new();
    for (rid, v) in encoded {
        if let Some(reason) = cpu_reason(family, caps, &id, v) {
            cpu.push(CpuRendition {
                id: (*rid).to_owned(),
                reason,
            });
        }
    }
    if cpu.len() == encoded.len() {
        let mut reasons: Vec<&str> = cpu.iter().map(|c| c.reason.as_str()).collect();
        reasons.dedup();
        return Err(format!(
            "no rendition can be encoded on it ({})",
            reasons.join("; ")
        ));
    }

    // Decoding.
    let api = match family {
        HwFamily::Nvidia => HwApi::Cuda,
        HwFamily::Qsv => HwApi::Qsv,
        HwFamily::Vaapi | HwFamily::Amf => HwApi::Vaapi,
    };
    let codec = source.video_codec;
    let test = codec
        .and_then(SourceCodec::probe_name)
        .and_then(|name| caps.device_test(&id, api.family(), DeviceTestKind::Decode, name));
    let qsv_missing = api == HwApi::Qsv
        && codec
            .and_then(SourceCodec::probe_name)
            .and_then(crate::probe::qsv_decoder)
            .is_some_and(|d| !caps.has_decoder(d));
    let (decode, decode_reason) = match t.decode {
        DecodeMode::Sw => (DecodeOn::Software, Some("decode is set to sw".to_owned())),
        DecodeMode::Auto => match (codec, test) {
            (_, Some(test)) if test.ok && !qsv_missing => (DecodeOn::Device, None),
            (None, _) => (
                DecodeOn::Software,
                Some("the source codec is not known".to_owned()),
            ),
            (Some(SourceCodec::Other), _) => (
                DecodeOn::Software,
                Some("the source codec has no hardware decoder".to_owned()),
            ),
            (Some(_), Some(test)) => (
                DecodeOn::Software,
                Some(format!(
                    "the decode test failed on {id}: {}",
                    test.error.as_deref().unwrap_or("no reason")
                )),
            ),
            (Some(_), None) => (
                DecodeOn::Software,
                Some(format!("no decode test of the source codec ran on {id}")),
            ),
        },
        DecodeMode::Hw => {
            if codec == Some(SourceCodec::Other) || qsv_missing {
                return Err("decode is hw but the source codec has no hardware decoder".into());
            }
            if let Some(test) = test.filter(|t| !t.ok) {
                return Err(format!(
                    "decode is hw but the decode test failed: {}",
                    test.error.as_deref().unwrap_or("no reason")
                ));
            }
            (DecodeOn::Device, None)
        }
    };

    // ffmpeg 4.4's `scale_cuda` cannot apply the crop fields of a frame: the shared crop
    // would not take effect on device frames.
    if family == HwFamily::Nvidia && t.crop.is_some() && super::nvidia::legacy_scaler(caps) {
        return Err(
            "the transcoder crops the picture, which this ffmpeg's scale_cuda cannot apply \
             on the device (it needs a newer ffmpeg)"
                .into(),
        );
    }

    // The scaler every device chain uses (AMF with software decoding filters on the CPU).
    if family != HwFamily::Amf || decode == DecodeOn::Device {
        let scaler = super::scaler_name(api);
        if !caps.has_filter(scaler) {
            return Err(format!("this ffmpeg has no {scaler} filter"));
        }
        if let Some(test) = caps
            .device_test(&id, api.family(), DeviceTestKind::Filter, scaler)
            .filter(|t| !t.ok)
        {
            return Err(format!(
                "the {scaler} test failed: {}",
                test.error.as_deref().unwrap_or("no reason")
            ));
        }
    }
    Ok(HwPipeline {
        family,
        device: hw_device,
        decode,
        decode_reason,
        cpu_renditions: cpu,
        split: None,
    })
}
