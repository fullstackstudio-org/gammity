//! What a node tells its cluster about transcoding (task 15.8): the capability set of the
//! probe (which encoders, decoders and filters really work, per GPU), the GPU table with
//! sessions, memory and degraded marks, the software cores the workers take, and per
//! transcoder what its worker holds right now. The controller's scheduler counts this instead
//! of its own estimates once a ladder runs.
//!
//! Everything here is plain data built from the capability probe, the GPU table and the
//! transcoder statuses; [`crate::TranscoderManager::node_report`] gathers the inputs.

use std::collections::BTreeMap;

use gammity_config::model::{HwKind, Rendition, Video};

use crate::gpu::{GpuHold, GpuStatus};
use crate::probe::{Capabilities, DeviceTestKind, GpuVendor};
use crate::stats::TranscoderState;

/// CPU cores a worker takes for demuxing, muxing and the audio of its ladder, whatever the
/// renditions are.
pub const BASE_CORES: f64 = 0.5;

/// CPU cores a rendition takes that the CPU does not encode (copied, or encoded on a GPU).
pub const OFFLOAD_CORES: f64 = 0.25;

/// The filters the status document names when ffmpeg lists them: the ones the cluster
/// scheduler requires for a ladder (everything else is not worth the bytes in a status that
/// is polled every second).
pub const REPORTED_FILTERS: [&str; 12] = [
    "scale",
    "overlay",
    "drawtext",
    "yadif",
    "bwdif",
    "scale_cuda",
    "bwdif_cuda",
    "yadif_cuda",
    "pad_cuda",
    "scale_vaapi",
    "deinterlace_vaapi",
    "vpp_qsv",
];

/// The CPU cores a software rendition takes, by its height (unknown: like 1080p); a copied
/// rendition takes [`OFFLOAD_CORES`].
#[must_use]
pub fn rendition_cores(r: &Rendition) -> f64 {
    match &r.video {
        Video::Copy(_) => OFFLOAD_CORES,
        Video::Encode(e) => match e.height.or(e.width.map(|w| w * 9 / 16)) {
            Some(h) if h <= 480 => 1.0,
            Some(h) if h <= 720 => 1.5,
            Some(h) if h <= 1080 => 3.0,
            Some(_) => 6.0,
            None => 3.0,
        },
    }
}

/// Whether the encoder runs on the CPU (everything but the hardware families).
#[must_use]
pub fn is_software_encoder(name: &str) -> bool {
    !["_nvenc", "_qsv", "_vaapi", "_amf"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// One GPU as the cluster sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuInfo {
    /// `nvidia:<index>` or the render node path.
    pub id: String,
    /// Vendor.
    pub vendor: GpuVendor,
    /// Model name, where known.
    pub name: Option<String>,
    /// NVIDIA device index, where there is one.
    pub index: Option<u32>,
    /// Switched on in `settings.transcoding.gpus[]`.
    pub enabled: bool,
    /// Avoided after a device error.
    pub degraded: bool,
    /// Most sessions gammity starts on it.
    pub max_sessions: u32,
    /// Sessions reserved by running workers.
    pub sessions: u32,
    /// Most video memory gammity reserves on it, MiB (`None`: not limited).
    pub memory_max_mb: Option<u64>,
    /// Video memory reserved by running workers, MiB.
    pub memory_used_mb: u64,
    /// Video encoders that passed their test on it.
    pub encoders: Vec<String>,
    /// Source codecs it decodes (`h264`, `hevc`, `mpeg2`).
    pub decoders: Vec<String>,
    /// Device filters that passed their test on it.
    pub filters: Vec<String>,
}

/// What one transcoder takes on this node.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JobUse {
    /// Whether the worker runs and delivers.
    pub running: bool,
    /// What it holds on each GPU.
    pub gpu: Vec<GpuHold>,
    /// The CPU cores it takes (0 while no worker runs).
    pub cpu_cores: f64,
    /// A rendition that wants a GPU runs on the CPU (or waits) because a GPU is degraded.
    pub gpu_degraded: bool,
    /// The ladder asks for a GPU (`hw` other than `none`) but encodes video on the CPU, for
    /// whatever reason (no GPU had room when the worker started, none is usable, one is
    /// degraded). The cluster scheduler moves such a ladder to a node where it fits on GPUs.
    pub software: bool,
}

/// The transcoding part of a node's status.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NodeReport {
    /// Video encoders that passed their test on the CPU.
    pub encoders: Vec<String>,
    /// The [`REPORTED_FILTERS`] ffmpeg lists.
    pub filters: Vec<String>,
    /// The GPUs.
    pub gpus: Vec<GpuInfo>,
    /// CPU cores all workers take together.
    pub cores: f64,
    /// Per transcoder id.
    pub jobs: BTreeMap<String, JobUse>,
}

/// What [`build`] needs to know about one transcoder.
#[derive(Debug, Clone)]
pub struct JobInput {
    /// Transcoder id.
    pub id: String,
    /// Its state.
    pub state: TranscoderState,
    /// The hardware pipeline it asks for.
    pub hw: HwKind,
    /// Its ladder with the encoder the running command uses per rendition (`None`: unknown or
    /// copied).
    pub renditions: Vec<(Rendition, Option<String>)>,
    /// What it holds on the GPUs.
    pub holds: Vec<GpuHold>,
}

/// Builds the report from the probe, the GPU table and the transcoders.
#[must_use]
pub fn build(
    caps: &Capabilities,
    gpus: &[GpuStatus],
    any_degraded: bool,
    jobs: &[JobInput],
) -> NodeReport {
    let mut encoders: Vec<String> = caps
        .tests
        .iter()
        .filter(|t| t.ok && t.device == "cpu")
        .map(|t| t.encoder.clone())
        .collect();
    encoders.sort();
    encoders.dedup();
    let filters = REPORTED_FILTERS
        .iter()
        .filter(|f| caps.has_filter(f))
        .map(|f| (*f).to_owned())
        .collect();
    let gpu_infos = gpus
        .iter()
        .map(|g| {
            let device = caps.devices.iter().find(|d| d.id == g.id);
            let mut enc: Vec<String> = caps
                .tests
                .iter()
                .filter(|t| t.ok && t.device == g.id)
                .map(|t| t.encoder.clone())
                .collect();
            enc.sort();
            enc.dedup();
            let by_kind = |kind: DeviceTestKind| {
                let mut names: Vec<String> = caps
                    .device_tests
                    .iter()
                    .filter(|t| t.ok && t.device == g.id && t.kind == kind)
                    .map(|t| t.name.clone())
                    .collect();
                names.sort();
                names.dedup();
                names
            };
            GpuInfo {
                id: g.id.clone(),
                vendor: g.vendor,
                name: g.name.clone(),
                index: device.and_then(|d| d.index),
                enabled: g.enabled,
                degraded: g.degraded,
                max_sessions: g.max_sessions,
                sessions: g.sessions,
                memory_max_mb: g.max_memory_mb,
                memory_used_mb: g.memory_reserved_mb,
                encoders: enc,
                decoders: by_kind(DeviceTestKind::Decode),
                filters: by_kind(DeviceTestKind::Filter),
            }
        })
        .collect();
    let mut per_job = BTreeMap::new();
    let mut cores = 0.0;
    for job in jobs {
        let used = job_use(job, any_degraded);
        cores += used.cpu_cores;
        per_job.insert(job.id.clone(), used);
    }
    NodeReport {
        encoders,
        filters,
        gpus: gpu_infos,
        cores,
        jobs: per_job,
    }
}

fn job_use(job: &JobInput, any_degraded: bool) -> JobUse {
    let running = job.state == TranscoderState::Running;
    if !running {
        // A ladder that waits for room on a GPU (`on_full: "fail"`) while one is degraded
        // wants to be somewhere else.
        return JobUse {
            running: false,
            gpu: Vec::new(),
            cpu_cores: 0.0,
            gpu_degraded: any_degraded
                && job.hw != HwKind::None
                && job.state == TranscoderState::Queued,
            software: false,
        };
    }
    let mut cores = BASE_CORES;
    let mut software_video = false;
    for (rendition, encoder) in &job.renditions {
        let on_cpu = match (&rendition.video, encoder) {
            (Video::Copy(_), _) => false,
            (Video::Encode(_), Some(name)) => is_software_encoder(name),
            (Video::Encode(_), None) => job.hw == HwKind::None,
        };
        if on_cpu {
            software_video = true;
            cores += rendition_cores(rendition);
        } else {
            cores += OFFLOAD_CORES;
        }
    }
    JobUse {
        running: true,
        gpu: job.holds.clone(),
        cpu_cores: cores,
        gpu_degraded: any_degraded && job.hw != HwKind::None && software_video,
        software: job.hw != HwKind::None && software_video,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testing;

    fn ladder(ids: &[(&str, u32)]) -> Vec<Rendition> {
        ids.iter()
            .map(|(id, h)| {
                serde_json::from_value(serde_json::json!({
                    "id": id, "video": { "codec": "h264", "height": h }
                }))
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn the_capability_set_comes_from_the_probe_tests() {
        let mut caps = testing::nvidia_capabilities(2, 8000);
        caps.tests.push(crate::probe::EncodeTest {
            device: "cpu".into(),
            family: crate::probe::EncoderFamily::Software,
            codec: "h264".into(),
            encoder: "libx264".into(),
            ok: true,
            error: None,
            took_ms: 1,
        });
        // hevc_nvenc fails on the second GPU.
        caps.tests
            .iter_mut()
            .find(|t| t.device == "nvidia:1" && t.encoder == "hevc_nvenc")
            .unwrap()
            .ok = false;
        let m = crate::GpuManager::new();
        m.sync(&caps);
        let r = build(&caps, &m.snapshot(), false, &[]);
        assert_eq!(r.encoders, ["libx264"]);
        assert!(r.filters.contains(&"scale".to_owned()));
        assert_eq!(r.gpus.len(), 2);
        assert_eq!(r.gpus[0].encoders, ["h264_nvenc", "hevc_nvenc"]);
        assert_eq!(r.gpus[1].encoders, ["h264_nvenc"]);
        assert_eq!(r.gpus[1].index, Some(1));
        assert_eq!(r.gpus[0].memory_max_mb, Some(8000));
    }

    #[test]
    fn a_running_ladder_takes_cores_by_where_each_rendition_is_encoded() {
        let caps = testing::nvidia_capabilities(1, 8000);
        let m = crate::GpuManager::new();
        m.sync(&caps);
        let renditions = ladder(&[("hd", 1080), ("sd", 360)]);
        let job = JobInput {
            id: "t".into(),
            state: TranscoderState::Running,
            hw: HwKind::Nvenc,
            renditions: vec![
                (renditions[0].clone(), Some("h264_nvenc".into())),
                (renditions[1].clone(), Some("libx264".into())),
            ],
            holds: Vec::new(),
        };
        let r = build(&caps, &m.snapshot(), false, std::slice::from_ref(&job));
        // 0.5 base + 0.25 (hd on the GPU) + 1.0 (sd on the CPU).
        assert!((r.cores - 1.75).abs() < 1e-9, "{}", r.cores);
        assert!(!r.jobs["t"].gpu_degraded);
        // A rendition of a GPU ladder is encoded on the CPU.
        assert!(r.jobs["t"].software);
        // With a degraded GPU the CPU rendition is a GPU rendition that fell back.
        let r = build(&caps, &m.snapshot(), true, &[job]);
        assert!(r.jobs["t"].gpu_degraded);
    }

    #[test]
    fn an_idle_transcoder_takes_nothing() {
        let caps = testing::capabilities();
        let job = JobInput {
            id: "t".into(),
            state: TranscoderState::Idle,
            hw: HwKind::Auto,
            renditions: Vec::new(),
            holds: Vec::new(),
        };
        let r = build(&caps, &[], true, &[job]);
        assert_eq!(r.cores, 0.0);
        assert!(!r.jobs["t"].running);
        assert!(!r.jobs["t"].gpu_degraded);
        assert!(!r.jobs["t"].software);
    }

    #[test]
    fn a_ladder_entirely_on_the_gpu_or_without_a_gpu_is_not_software() {
        let caps = testing::nvidia_capabilities(1, 8000);
        let m = crate::GpuManager::new();
        m.sync(&caps);
        let renditions = ladder(&[("hd", 1080)]);
        let mut job = JobInput {
            id: "t".into(),
            state: TranscoderState::Running,
            hw: HwKind::Auto,
            renditions: vec![(renditions[0].clone(), Some("h264_nvenc".into()))],
            holds: Vec::new(),
        };
        let r = build(&caps, &m.snapshot(), false, std::slice::from_ref(&job));
        assert!(!r.jobs["t"].software);
        // `hw: auto` that fell back to libx264: software.
        job.renditions[0].1 = Some("libx264".into());
        let r = build(&caps, &m.snapshot(), false, std::slice::from_ref(&job));
        assert!(r.jobs["t"].software);
        // `hw: none` never asked for a GPU.
        job.hw = HwKind::None;
        let r = build(&caps, &m.snapshot(), false, &[job]);
        assert!(!r.jobs["t"].software);
    }

    #[test]
    fn software_encoders_are_told_from_hardware_ones() {
        assert!(is_software_encoder("libx264"));
        assert!(is_software_encoder("mpeg2video"));
        assert!(!is_software_encoder("hevc_nvenc"));
        assert!(!is_software_encoder("h264_vaapi"));
    }
}
