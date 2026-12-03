//! Fitting a transcode ladder on a node (AD-48, task 15.8): which encoders, decoders and
//! filters the node must have, which GPUs take which renditions and how many CPU cores the
//! rest needs. Pure arithmetic on what the node reports ([`NodeTranscode`]) and what the job
//! asks ([`TranscodeDemand`]); the scheduler keeps the per-GPU load of its round and asks
//! [`plan`] before it places a ladder.
//!
//! [`plan`] mirrors the placement of the node's own GPU manager (`gammity_transcode::gpu`),
//! so what the scheduler expects is what the node does:
//!
//! 1. a GPU that fits the whole ladder (one decode session when the source is decoded on the
//!    device and one encode session per rendition, with their memory) takes it; the GPU with
//!    the most free sessions wins, then the one with the most free memory;
//! 2. else `on_full` decides: `fail` does not fit; `cpu` puts the renditions that do not fit
//!    on the GPU with room for most of them and encodes the rest in software; `split` puts
//!    the rest on a second NVIDIA GPU first;
//! 3. without a usable GPU (none, or every one degraded) a ladder with `hw: "auto"` or
//!    `on_full` other than `fail` is encoded in software.
//!
//! The [`Tier`] of a plan says how good the fit is: [`Tier::Full`] (everything the ladder
//! wants from a GPU is on one), [`Tier::Partial`] (some renditions on the CPU) or
//! [`Tier::Software`] (all of it). The scheduler takes the best tier any node offers, so the
//! CPU is a last resort.

use gammity_config::model::{HwKind, OnFull, VideoCodec};
use gammity_transcode::HwFamily;
use gammity_transcode::command::software_encoder;
use gammity_transcode::report::{BASE_CORES, OFFLOAD_CORES};

use super::capacity::{GpuFacts, JobUsage, NodeTranscode};
use super::jobs::{RenditionDemand, TranscodeDemand};

/// How well a ladder fits a node; lower is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Everything the ladder wants from a GPU runs on one (or the ladder wants none).
    Full,
    /// Some renditions are encoded on the CPU.
    Partial,
    /// All of it runs on the CPU although the ladder asks for a GPU.
    Software,
}

/// Sessions and memory taken on one GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpuLoad {
    /// Encoder and decoder sessions.
    pub sessions: u32,
    /// Video memory, MiB.
    pub memory_mb: u64,
}

/// Where a ladder runs on a node.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// How good the fit is.
    pub tier: Tier,
    /// What it takes on each GPU, by index in [`NodeTranscode::gpus`].
    pub gpu: Vec<(usize, GpuLoad)>,
    /// CPU cores it takes.
    pub cores: f64,
    /// The renditions the CPU encodes.
    pub on_cpu: Vec<String>,
}

impl Plan {
    /// The smallest free share of a GPU's sessions after the plan, over the GPUs it uses (1
    /// when it uses none). `load` is what is taken before the plan.
    #[must_use]
    pub fn gpu_headroom(&self, nt: &NodeTranscode, load: &[GpuLoad]) -> f64 {
        self.gpu
            .iter()
            .filter_map(|(i, add)| {
                let g = nt.gpus.get(*i)?;
                let used = load.get(*i).map_or(0, |l| l.sessions) + add.sessions;
                Some(
                    f64::from(g.max_sessions.saturating_sub(used))
                        / f64::from(g.max_sessions.max(1)),
                )
            })
            .fold(1.0_f64, f64::min)
    }
}

/// The load a node carries that the controller does not account for: what the node reports on
/// each GPU minus what its transcode jobs report holding there (other transcoders of the node,
/// capture inputs). The jobs of the round are added on top of it.
#[must_use]
pub fn baseline(nt: &NodeTranscode) -> Vec<GpuLoad> {
    nt.gpus
        .iter()
        .map(|g| {
            let (sessions, memory) = nt
                .jobs
                .values()
                .flat_map(|u| u.gpu.iter())
                .filter(|(id, ..)| *id == g.id)
                .fold((0_u32, 0_u64), |(s, m), (_, js, jm)| (s + js, m + jm));
            GpuLoad {
                sessions: g.sessions.saturating_sub(sessions),
                memory_mb: g.memory_used_mb.saturating_sub(memory),
            }
        })
        .collect()
}

/// Adds `plan` to `load`.
pub fn apply(load: &mut [GpuLoad], plan: &Plan) {
    for (i, add) in &plan.gpu {
        if let Some(l) = load.get_mut(*i) {
            l.sessions += add.sessions;
            l.memory_mb += add.memory_mb;
        }
    }
}

/// The plan a node reports for a running ladder: what its worker holds right now.
#[must_use]
pub fn measured(t: &TranscodeDemand, nt: &NodeTranscode, usage: &JobUsage) -> Option<Plan> {
    let cores = t.cpu_override.or(usage.cpu_cores)?;
    let gpu = usage
        .gpu
        .iter()
        .filter_map(|(id, sessions, memory_mb)| {
            let i = nt.gpus.iter().position(|g| g.id == *id)?;
            Some((
                i,
                GpuLoad {
                    sessions: *sessions,
                    memory_mb: *memory_mb,
                },
            ))
        })
        .collect();
    // A ladder that asks for a GPU but encodes on the CPU: all of it when it holds nothing on
    // a GPU, else part of it.
    let tier = if usage.gpu_degraded {
        Tier::Partial
    } else if usage.software && t.wants_gpu() {
        if usage.gpu.is_empty() {
            Tier::Software
        } else {
            Tier::Partial
        }
    } else {
        Tier::Full
    };
    Some(Plan {
        tier,
        gpu,
        cores,
        on_cpu: Vec::new(),
    })
}

fn families(hw: HwKind) -> Vec<HwFamily> {
    match HwFamily::from_kind(hw) {
        Some(f) => vec![f],
        None => HwFamily::AUTO_ORDER.to_vec(),
    }
}

/// Whether `g` passed the test of an encoder of one of `fams` for `codec`.
fn can_encode(g: &GpuFacts, codec: VideoCodec, fams: &[HwFamily]) -> bool {
    fams.iter()
        .filter_map(|f| f.encoder(codec))
        .any(|e| g.encoders.contains(e))
}

/// Whether the ladder may use `g` at all: it is switched on and is the GPU the ladder is
/// pinned to, if it is pinned.
fn allowed(t: &TranscodeDemand, g: &GpuFacts) -> bool {
    g.enabled && t.device.as_ref().is_none_or(|d| *d == g.id)
}

fn hw_name(hw: HwKind) -> &'static str {
    match hw {
        HwKind::Auto => "auto",
        HwKind::None => "none",
        HwKind::Nvenc => "nvenc",
        HwKind::Qsv => "qsv",
        HwKind::Vaapi => "vaapi",
        HwKind::Amf => "amf",
    }
}

/// Whether the node can run the ladder at all, whatever its load: the filters, an encoder for
/// every video, and for a pipeline pinned to a family a GPU that has its encoder. This is the
/// constraint that never changes with load: a ladder that needs `hevc_nvenc` is never placed
/// on a node without it.
///
/// # Errors
/// What the node lacks, for people.
pub fn supports(t: &TranscodeDemand, nt: &NodeTranscode) -> Result<(), String> {
    if let Some(f) = t.filters.iter().find(|f| !nt.filters.contains(*f)) {
        return Err(format!("ffmpeg has no filter {f}"));
    }
    if let Some(pin) = &t.device
        && t.hw != HwKind::None
        && !nt.gpus.iter().any(|g| g.id == *pin && g.enabled)
    {
        return Err(format!("no GPU {pin}"));
    }
    let fams = families(t.hw);
    for r in &t.renditions {
        let Some(codec) = r.codec else { continue };
        let software = software_encoder(codec);
        let soft_ok = nt.encoders.contains(software);
        let hw_ok = || {
            nt.gpus
                .iter()
                .any(|g| allowed(t, g) && can_encode(g, codec, &fams))
        };
        match t.hw {
            HwKind::None if !soft_ok => return Err(format!("no encoder {software}")),
            HwKind::Auto if !soft_ok && !hw_ok() => {
                return Err(format!("no encoder for {codec:?} (not {software} either)"));
            }
            HwKind::None | HwKind::Auto => {}
            hw if !hw_ok() => {
                let wanted = fams
                    .first()
                    .and_then(|f| f.encoder(codec))
                    .unwrap_or("a hardware encoder");
                return Err(format!("no GPU with {wanted} (hw: {})", hw_name(hw)));
            }
            _ => {}
        }
    }
    Ok(())
}

/// One GPU's view of a ladder: what fits and what does not (the check of the node's GPU
/// manager, in the order of the ladder).
struct Row<'a> {
    index: usize,
    gpu: &'a GpuFacts,
    fits: Vec<&'a RenditionDemand>,
    rest: Vec<&'a RenditionDemand>,
    forced_cpu: Vec<&'a RenditionDemand>,
    decode_fits: bool,
    free: (u32, u64),
}

fn free_of(g: &GpuFacts, load: GpuLoad) -> (u32, u64) {
    (
        g.max_sessions.saturating_sub(load.sessions),
        g.memory_max_mb
            .map_or(u64::MAX, |m| m.saturating_sub(load.memory_mb)),
    )
}

fn row<'a>(
    t: &'a TranscodeDemand,
    index: usize,
    g: &'a GpuFacts,
    load: GpuLoad,
    fams: &[HwFamily],
    with_decode: bool,
) -> Row<'a> {
    let free = free_of(g, load);
    let (mut sessions, mut memory) = free;
    let mut decode_fits = true;
    if with_decode && t.decode_on_gpu {
        if sessions >= 1 && memory >= t.decode_memory_mb {
            sessions -= 1;
            memory -= t.decode_memory_mb;
        } else {
            decode_fits = false;
        }
    }
    let mut fits = Vec::new();
    let mut rest = Vec::new();
    let mut forced_cpu = Vec::new();
    for r in t.renditions.iter().filter(|r| r.codec.is_some()) {
        let Some(codec) = r.codec else { continue };
        if !can_encode(g, codec, fams) {
            forced_cpu.push(r);
        } else if decode_fits && sessions >= 1 && memory >= r.memory_mb {
            sessions -= 1;
            memory -= r.memory_mb;
            fits.push(r);
        } else {
            rest.push(r);
        }
    }
    Row {
        index,
        gpu: g,
        fits,
        rest,
        forced_cpu,
        decode_fits,
        free,
    }
}

fn holds(t: &TranscodeDemand, r: &Row<'_>, with_decode: bool) -> GpuLoad {
    let decode = with_decode && t.decode_on_gpu && r.decode_fits;
    GpuLoad {
        sessions: u32::from(decode) + u32::try_from(r.fits.len()).unwrap_or(u32::MAX),
        memory_mb: if decode { t.decode_memory_mb } else { 0 }
            + r.fits.iter().map(|x| x.memory_mb).sum::<u64>(),
    }
}

/// The plan for the ladder on the node, given what is taken on its GPUs (`load`, in the order
/// of [`NodeTranscode::gpus`]).
///
/// # Errors
/// Why the ladder does not fit the node now: it lacks something ([`supports`]), or there is
/// no room for it on a GPU and `on_full` forbids the CPU.
pub fn plan(t: &TranscodeDemand, nt: &NodeTranscode, load: &[GpuLoad]) -> Result<Plan, String> {
    supports(t, nt)?;
    if !t.wants_gpu() {
        return cpu_plan(t, nt, Vec::new(), Tier::Full);
    }
    let fams = families(t.hw);
    let rows: Vec<Row<'_>> = nt
        .gpus
        .iter()
        .enumerate()
        .filter(|(_, g)| allowed(t, g) && !g.degraded)
        .filter(|(_, g)| {
            t.renditions
                .iter()
                .any(|r| r.codec.is_some_and(|c| can_encode(g, c, &fams)))
        })
        .map(|(i, g)| {
            row(
                t,
                i,
                g,
                load.get(i).copied().unwrap_or_default(),
                &fams,
                true,
            )
        })
        .collect();
    if rows.is_empty() {
        // No GPU to use now: none that can encode this ladder, or every one is degraded.
        let degraded = nt.gpus.iter().any(|g| {
            allowed(t, g)
                && g.degraded
                && t.renditions
                    .iter()
                    .any(|r| r.codec.is_some_and(|c| can_encode(g, c, &fams)))
        });
        if degraded && t.on_full == OnFull::Fail {
            return Err("every GPU that can run it is degraded (on_full: fail)".to_owned());
        }
        return cpu_plan(t, nt, all_video(t), Tier::Software);
    }
    // A GPU that fits the whole ladder; the one with the most free sessions, then memory.
    let best = |list: &[&Row<'_>]| -> Option<usize> {
        list.iter()
            .max_by(|a, b| a.free.cmp(&b.free).then_with(|| b.index.cmp(&a.index)))
            .map(|r| r.index)
    };
    let whole: Vec<&Row<'_>> = rows
        .iter()
        .filter(|r| r.rest.is_empty() && !r.fits.is_empty())
        .collect();
    if let Some(i) = best(&whole)
        && let Some(r) = rows.iter().find(|r| r.index == i)
    {
        let tier = if r.forced_cpu.is_empty() {
            Tier::Full
        } else {
            Tier::Partial
        };
        let on_cpu = r.forced_cpu.clone();
        return finish(t, nt, vec![(r.index, holds(t, r, true))], &on_cpu, tier);
    }
    // No GPU fits it whole.
    if t.on_full == OnFull::Fail {
        return Err("no GPU has room for the whole ladder (on_full: fail)".to_owned());
    }
    let primary_pool: Vec<&Row<'_>> = rows.iter().collect();
    let primary = primary_pool
        .iter()
        .max_by(|a, b| {
            a.fits
                .len()
                .cmp(&b.fits.len())
                .then_with(|| a.free.cmp(&b.free))
                .then_with(|| b.index.cmp(&a.index))
        })
        .copied();
    let Some(primary) = primary.filter(|r| !r.fits.is_empty()) else {
        return cpu_plan(t, nt, all_video(t), Tier::Software);
    };
    let mut on_cpu: Vec<&RenditionDemand> = primary.forced_cpu.clone();
    let mut overflow: Vec<&RenditionDemand> = primary.rest.clone();
    let mut parts = vec![(primary.index, holds(t, primary, true))];
    if t.on_full == OnFull::Split && !overflow.is_empty() && primary.gpu.vendor == "nvidia" {
        // The rest on a second NVIDIA GPU (no decode there): the one that takes most of it.
        let overflow_demand = TranscodeDemand {
            renditions: overflow.iter().map(|r| (*r).clone()).collect(),
            decode_on_gpu: false,
            ..t.clone()
        };
        let second = nt
            .gpus
            .iter()
            .enumerate()
            .filter(|(i, g)| {
                *i != primary.index && g.vendor == "nvidia" && allowed(t, g) && !g.degraded
            })
            .map(|(i, g)| {
                row(
                    &overflow_demand,
                    i,
                    g,
                    load.get(i).copied().unwrap_or_default(),
                    &fams,
                    false,
                )
            })
            .max_by(|a, b| {
                a.fits
                    .len()
                    .cmp(&b.fits.len())
                    .then_with(|| a.free.cmp(&b.free))
                    .then_with(|| b.index.cmp(&a.index))
            });
        if let Some(second) = second.filter(|r| !r.fits.is_empty()) {
            let taken: Vec<String> = second.fits.iter().map(|r| r.id.clone()).collect();
            parts.push((second.index, holds(&overflow_demand, &second, false)));
            overflow.retain(|r| !taken.contains(&r.id));
        }
    }
    on_cpu.extend(overflow);
    let tier = if on_cpu.is_empty() {
        Tier::Full
    } else {
        Tier::Partial
    };
    finish(t, nt, parts, &on_cpu, tier)
}

fn all_video(t: &TranscodeDemand) -> Vec<&RenditionDemand> {
    t.renditions.iter().filter(|r| r.codec.is_some()).collect()
}

/// A plan with `parts` on GPUs and `on_cpu` encoded in software.
fn finish(
    t: &TranscodeDemand,
    nt: &NodeTranscode,
    parts: Vec<(usize, GpuLoad)>,
    on_cpu: &[&RenditionDemand],
    tier: Tier,
) -> Result<Plan, String> {
    check_software(nt, on_cpu)?;
    let cores = t.cpu_override.unwrap_or_else(|| {
        let cpu: f64 = on_cpu.iter().map(|r| r.cores).sum();
        let offloaded = t.renditions.len().saturating_sub(on_cpu.len());
        #[allow(clippy::cast_precision_loss)]
        let offload = offloaded as f64 * OFFLOAD_CORES;
        BASE_CORES + cpu + offload
    });
    Ok(Plan {
        tier,
        gpu: parts,
        cores,
        on_cpu: on_cpu.iter().map(|r| r.id.clone()).collect(),
    })
}

/// A plan that encodes `on_cpu` in software and everything else (copies) on the side.
fn cpu_plan(
    t: &TranscodeDemand,
    nt: &NodeTranscode,
    on_cpu: Vec<&RenditionDemand>,
    tier: Tier,
) -> Result<Plan, String> {
    // A ladder that wants no GPU encodes all of its video on the CPU.
    let on_cpu = if on_cpu.is_empty() {
        all_video(t)
    } else {
        on_cpu
    };
    finish(t, nt, Vec::new(), &on_cpu, tier)
}

/// The CPU needs a software encoder for what it encodes.
fn check_software(nt: &NodeTranscode, on_cpu: &[&RenditionDemand]) -> Result<(), String> {
    for r in on_cpu {
        if let Some(codec) = r.codec {
            let name = software_encoder(codec);
            if !nt.encoders.contains(name) {
                return Err(format!(
                    "rendition {} does not fit on a GPU and the node has no {name} for the CPU",
                    r.id
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    /// A ladder of H.264 renditions of 1080p, 720p, ... as `hw`/`on_full` say.
    pub(crate) fn ladder(n: usize, hw: HwKind, on_full: OnFull) -> TranscodeDemand {
        let heights = [1080_u32, 720, 540, 360, 288, 240];
        TranscodeDemand {
            hw,
            device: None,
            decode_on_gpu: hw != HwKind::None,
            decode_memory_mb: 100,
            on_full,
            renditions: (0..n)
                .map(|i| RenditionDemand {
                    id: format!("r{i}"),
                    codec: Some(VideoCodec::H264),
                    memory_mb: 200,
                    cores: if heights[i % 6] > 720 { 3.0 } else { 1.0 },
                })
                .collect(),
            filters: vec!["scale".to_owned()],
            cpu_override: None,
            gpu_upgrade: true,
        }
    }

    pub(crate) fn gpu(i: u32, max_sessions: u32) -> GpuFacts {
        GpuFacts {
            id: format!("nvidia:{i}"),
            vendor: "nvidia".to_owned(),
            enabled: true,
            degraded: false,
            max_sessions,
            sessions: 0,
            memory_max_mb: Some(8000),
            memory_used_mb: 0,
            encoders: ["h264_nvenc", "hevc_nvenc"].map(String::from).into(),
        }
    }

    pub(crate) fn node(gpus: Vec<GpuFacts>) -> NodeTranscode {
        NodeTranscode {
            encoders: ["libx264", "libx265"].map(String::from).into(),
            filters: ["scale", "overlay"].map(String::from).into(),
            gpus,
            jobs: BTreeMap::new(),
        }
    }

    fn zero(n: &NodeTranscode) -> Vec<GpuLoad> {
        vec![GpuLoad::default(); n.gpus.len()]
    }

    #[test]
    fn the_whole_ladder_goes_on_the_gpu_with_most_free_sessions() {
        let nt = node(vec![gpu(0, 4), gpu(1, 6)]);
        let t = ladder(2, HwKind::Nvenc, OnFull::Cpu);
        let p = plan(&t, &nt, &zero(&nt)).unwrap();
        assert_eq!(p.tier, Tier::Full);
        // nvidia:1 has 6 free sessions; decode plus two renditions.
        assert_eq!(p.gpu.len(), 1);
        assert_eq!(p.gpu[0].0, 1);
        assert_eq!(p.gpu[0].1.sessions, 3);
        assert_eq!(p.gpu[0].1.memory_mb, 100 + 2 * 200);
        // Three sessions of nvidia:1 are taken: 3 free there, 4 on nvidia:0.
        let mut load = zero(&nt);
        apply(&mut load, &p);
        let next = plan(&t, &nt, &load).unwrap();
        assert_eq!(next.gpu[0].0, 0);
    }

    #[test]
    fn on_full_cpu_keeps_what_does_not_fit_in_software_and_fail_refuses() {
        let nt = node(vec![gpu(0, 3)]);
        let t = ladder(4, HwKind::Nvenc, OnFull::Cpu);
        let p = plan(&t, &nt, &zero(&nt)).unwrap();
        // Decode and two renditions on the GPU, two on the CPU: 3 + 1 + base.
        assert_eq!(p.tier, Tier::Partial);
        assert_eq!(p.on_cpu, ["r2", "r3"]);
        assert_eq!(p.gpu[0].1.sessions, 3);
        let fail = ladder(4, HwKind::Nvenc, OnFull::Fail);
        assert!(
            plan(&fail, &nt, &zero(&nt))
                .unwrap_err()
                .contains("on_full")
        );
    }

    #[test]
    fn on_full_split_uses_a_second_nvidia_gpu_before_the_cpu() {
        let nt = node(vec![gpu(0, 3), gpu(1, 3)]);
        // Decode and two renditions on the first GPU, three more on the second, two left.
        let t = ladder(7, HwKind::Nvenc, OnFull::Split);
        let p = plan(&t, &nt, &zero(&nt)).unwrap();
        assert_eq!(p.gpu.len(), 2);
        assert_eq!(p.gpu[1].1.sessions, 3);
        assert_eq!(p.tier, Tier::Partial);
        assert_eq!(p.on_cpu, ["r5", "r6"]);
        // With room for all of it on two GPUs nothing is left for the CPU.
        let all = ladder(5, HwKind::Nvenc, OnFull::Split);
        let p = plan(&all, &nt, &zero(&nt)).unwrap();
        assert_eq!((p.tier, p.on_cpu.len()), (Tier::Full, 0));
    }

    #[test]
    fn a_missing_encoder_filter_or_gpu_is_a_constraint_not_a_load() {
        let mut t = ladder(1, HwKind::Nvenc, OnFull::Cpu);
        t.renditions[0].codec = Some(VideoCodec::Hevc);
        let mut nt = node(vec![gpu(0, 4)]);
        nt.gpus[0].encoders.remove("hevc_nvenc");
        let e = plan(&t, &nt, &zero(&nt)).unwrap_err();
        assert!(e.contains("hevc_nvenc"), "{e}");
        // No GPU at all.
        let cpu_only = node(Vec::new());
        assert!(supports(&t, &cpu_only).is_err());
        // The same ladder with `auto` runs in software.
        t.hw = HwKind::Auto;
        let p = plan(&t, &cpu_only, &[]).unwrap();
        assert_eq!(p.tier, Tier::Software);
        // A filter the node lacks.
        t.filters.push("drawtext".to_owned());
        assert!(supports(&t, &cpu_only).unwrap_err().contains("drawtext"));
    }

    #[test]
    fn a_degraded_gpu_is_not_used_and_fail_waits() {
        let mut nt = node(vec![gpu(0, 8)]);
        nt.gpus[0].degraded = true;
        let t = ladder(2, HwKind::Auto, OnFull::Cpu);
        let p = plan(&t, &nt, &zero(&nt)).unwrap();
        assert_eq!(p.tier, Tier::Software);
        let fail = ladder(2, HwKind::Auto, OnFull::Fail);
        assert!(
            plan(&fail, &nt, &zero(&nt))
                .unwrap_err()
                .contains("degraded")
        );
        // `auto` with no GPU at all runs in software even with `fail`.
        let none = node(Vec::new());
        assert_eq!(plan(&fail, &none, &[]).unwrap().tier, Tier::Software);
    }

    #[test]
    fn a_pinned_device_is_the_only_candidate() {
        let nt = node(vec![gpu(0, 8), gpu(1, 2)]);
        let mut t = ladder(1, HwKind::Nvenc, OnFull::Cpu);
        t.device = Some("nvidia:1".to_owned());
        let p = plan(&t, &nt, &zero(&nt)).unwrap();
        assert_eq!(p.gpu[0].0, 1);
        t.device = Some("nvidia:7".to_owned());
        assert!(supports(&t, &nt).unwrap_err().contains("nvidia:7"));
    }

    #[test]
    fn a_running_ladder_reports_its_tier() {
        let nt = node(vec![gpu(0, 8)]);
        let t = ladder(2, HwKind::Auto, OnFull::Cpu);
        let usage = |gpu: Vec<(String, u32, u64)>, software: bool, degraded: bool| JobUsage {
            gpu,
            cpu_cores: Some(2.0),
            gpu_degraded: degraded,
            software,
        };
        let on_gpu = vec![("nvidia:0".to_owned(), 3, 600)];
        let tier = |u: &JobUsage| measured(&t, &nt, u).unwrap().tier;
        assert_eq!(tier(&usage(on_gpu.clone(), false, false)), Tier::Full);
        assert_eq!(tier(&usage(Vec::new(), true, false)), Tier::Software);
        assert_eq!(tier(&usage(on_gpu, true, false)), Tier::Partial);
        assert_eq!(tier(&usage(Vec::new(), true, true)), Tier::Partial);
        // A node of an older version does not report `software`: as before, a full fit.
        assert_eq!(tier(&usage(Vec::new(), false, false)), Tier::Full);
        // A ladder that never asked for a GPU is always a full fit.
        let none = ladder(2, HwKind::None, OnFull::Cpu);
        let u = usage(Vec::new(), true, false);
        assert_eq!(measured(&none, &nt, &u).unwrap().tier, Tier::Full);
    }

    #[test]
    fn the_baseline_leaves_out_what_the_jobs_report() {
        let mut nt = node(vec![gpu(0, 8)]);
        nt.gpus[0].sessions = 5;
        nt.gpus[0].memory_used_mb = 900;
        nt.jobs.insert(
            "transcode:a".to_owned(),
            JobUsage {
                gpu: vec![("nvidia:0".to_owned(), 3, 500)],
                cpu_cores: Some(1.0),
                gpu_degraded: false,
                software: false,
            },
        );
        // Two sessions and 400 MiB belong to something the controller does not place.
        assert_eq!(
            baseline(&nt),
            vec![GpuLoad {
                sessions: 2,
                memory_mb: 400
            }]
        );
        let t = ladder(2, HwKind::Nvenc, OnFull::Cpu);
        let p = measured(&t, &nt, &nt.jobs["transcode:a"].clone());
        assert_eq!(p.unwrap().gpu[0].1.sessions, 3);
    }

    #[test]
    fn a_ladder_without_a_gpu_wish_takes_only_cores() {
        let nt = node(Vec::new());
        let t = ladder(2, HwKind::None, OnFull::Cpu);
        let p = plan(&t, &nt, &[]).unwrap();
        assert_eq!(p.tier, Tier::Full);
        assert!(
            (p.cores - (BASE_CORES + 3.0 + 1.0)).abs() < 1e-9,
            "{}",
            p.cores
        );
        let mut limited = t.clone();
        limited.cpu_override = Some(1.0);
        assert!((plan(&limited, &nt, &[]).unwrap().cores - 1.0).abs() < 1e-9);
        // No libx264 on the node.
        let mut bare = node(Vec::new());
        bare.encoders = BTreeSet::new();
        assert!(plan(&t, &bare, &[]).is_err());
    }
}
