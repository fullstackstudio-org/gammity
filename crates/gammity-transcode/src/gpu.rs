//! The GPU manager (task 13.6, AD-61): GPUs are resources with accounting; a full or failing GPU
//! degrades a rendition, not the stream.
//!
//! - **Device table.** Every GPU the probe found, with its limits: `settings.transcoding.gpus[]`
//!   (`max_sessions`, `max_memory_mb`, `enabled`), else [`DEFAULT_MAX_SESSIONS`] sessions and the
//!   memory the probe reports.
//! - **Accounting.** A worker reserves its sessions (one decode session when the source is decoded
//!   on the device, one encode session per rendition encoded there) and an estimate of their video
//!   memory before it is spawned, and releases them when it has exited ([`Reservation`] is
//!   released on drop). Check and reservation happen under one lock, so concurrent starts can never
//!   exceed a limit.
//! - **Usage.** Every 5 s, off the async runtime, `nvidia-smi` (when present, time-limited) gives
//!   memory and utilisation of NVIDIA GPUs and sysfs (`mem_info_vram_*`, `gpu_busy_percent`, where
//!   the driver has them) those of the others; otherwise the table shows the sessions only.
//! - **Placement.** `device: "auto"` puts the whole ladder on the device with the most free
//!   sessions that fits it (ties: the most free memory). When no device fits it whole, `on_full`
//!   decides per rendition: `cpu` encodes the renditions that do not fit in software in the same
//!   process, `split` puts them on a second GPU (NVIDIA only: one download and one upload between
//!   the devices), `fail` does not start the transcoder until there is room.
//! - **Device failure.** A worker that dies with a device error ([`classify_failure`]) marks the
//!   device `degraded` for 5 minutes; placement avoids it, so the restart lands on another device
//!   or on the CPU. Running ladders are never moved: a device that frees up is used by the next
//!   start (or `POST /transcoders/{id}/restart`).
//!
//! None of this has run on real GPUs yet (no hardware): it is tested against probe data, fake
//! devices and a fake `nvidia-smi`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::{GpuLimit, OnFull, Video};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::command::{
    Candidate, Choice, CpuRendition, DecodeOn, HwDevice, HwFamily, Pipeline, SelectError,
    SourceFacts, SplitDevice,
};
use crate::probe::{Capabilities, GpuVendor};
use crate::profile::ResolvedTranscoder;
use crate::stats::now_ms;

/// Sessions a GPU takes when `settings.transcoding.gpus[]` does not limit it.
pub const DEFAULT_MAX_SESSIONS: u32 = 16;
/// How long a device stays `degraded` after a device error.
pub const DEGRADED_FOR: Duration = Duration::from_secs(300);
/// How often the usage is read.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Longest a usage tool may run.
pub const POLL_TIMEOUT: Duration = Duration::from_secs(3);
/// Measured usage older than this is not used for placement.
const USAGE_FRESH: Duration = Duration::from_secs(15);

/// What went wrong on a device, read from ffmpeg's messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FaultKind {
    /// The device or its driver could not be opened.
    DeviceOpen,
    /// The hardware encoder could not be opened (often: no free encoder session).
    EncoderOpen,
    /// The device ran out of memory.
    OutOfMemory,
    /// The device stopped working (fell off the bus, hang, reset).
    DeviceLost,
}

impl FaultKind {
    /// Stable name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeviceOpen => "device open failed",
            Self::EncoderOpen => "encoder open failed",
            Self::OutOfMemory => "out of memory",
            Self::DeviceLost => "device lost",
        }
    }
}

/// Whether an ffmpeg message is a device error, and which. Only meaningful for a worker that ran
/// a hardware pipeline: a software worker never marks a GPU.
#[must_use]
pub fn classify_failure(line: &str) -> Option<FaultKind> {
    const LOST: &[&str] = &[
        "CUDA_ERROR_LAUNCH_FAILED",
        "CUDA_ERROR_ILLEGAL_ADDRESS",
        "CUDA_ERROR_ECC_UNCORRECTABLE",
        "CUDA_ERROR_HARDWARE_STACK_ERROR",
        "CUDA_ERROR_NO_DEVICE",
        "CUDA_ERROR_DEVICE_UNAVAILABLE",
        "GPU is lost",
        "fallen off the bus",
        "MFX_ERR_DEVICE_LOST",
        "MFX_ERR_DEVICE_FAILED",
        "GPU HANG",
        "GPU hang",
        "VA_STATUS_ERROR_HW_BUSY",
        "Failed to sync surface",
        "Failed to sync frame",
    ];
    const MEMORY: &[&str] = &[
        "CUDA_ERROR_OUT_OF_MEMORY",
        "NV_ENC_ERR_OUT_OF_MEMORY",
        "MFX_ERR_MEMORY_ALLOC",
        "VA_STATUS_ERROR_ALLOCATION_FAILED",
        "Failed to allocate a vaapi/",
        "Failed to allocate frame pool",
    ];
    const ENCODER: &[&str] = &[
        "OpenEncodeSessionEx failed",
        "NV_ENC_ERR_INCOMPATIBLE_CLIENT_KEY",
        "No capable devices found",
        "No NVENC capable devices found",
        "Error creating a MFX session",
        "Failed to initialise VAAPI connection",
        "Failed to create encode pipeline",
    ];
    const OPEN: &[&str] = &[
        "Cannot load libcuda",
        "Cannot load libnvidia-encode",
        "Device creation failed",
        "Failed to create a VAAPI device",
        "No VA display found",
        "cuInit(0) failed",
        "cuCtxCreate",
        "Failed to initialise VAAPI",
    ];
    if LOST.iter().any(|p| line.contains(p)) {
        return Some(FaultKind::DeviceLost);
    }
    if MEMORY.iter().any(|p| line.contains(p)) {
        return Some(FaultKind::OutOfMemory);
    }
    // NVENC reports a session limit as "OpenEncodeSessionEx failed: out of memory (10)".
    if ENCODER.iter().any(|p| line.contains(p)) {
        return Some(FaultKind::EncoderOpen);
    }
    if line.contains("out of memory")
        && [
            "cuda", "CUDA", "nvenc", "qsv", "vaapi", "amf", "hwupload", "hwframe",
        ]
        .iter()
        .any(|m| line.contains(m))
    {
        return Some(FaultKind::OutOfMemory);
    }
    if OPEN.iter().any(|p| line.contains(p)) {
        return Some(FaultKind::DeviceOpen);
    }
    None
}

/// Measured use of a GPU.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GpuUsage {
    /// Video memory in use (by everything on the device), MiB.
    pub memory_used_mb: Option<u64>,
    /// Video memory of the device, MiB.
    pub memory_total_mb: Option<u64>,
    /// Utilisation of the device, percent.
    pub utilization: Option<f64>,
    /// Utilisation of the video encoder, percent.
    pub encoder_utilization: Option<f64>,
    /// Utilisation of the video decoder, percent.
    pub decoder_utilization: Option<f64>,
    /// Where it was read: `nvidia-smi` or `sysfs`.
    pub source: String,
    /// When it was read, Unix milliseconds.
    pub at_ms: u64,
}

/// One GPU in `GET /transcoding/capabilities` (`gpus`) and the metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GpuStatus {
    /// `nvidia:<index>` or the render node path.
    pub id: String,
    /// Vendor.
    pub vendor: GpuVendor,
    /// Model name, where known.
    pub name: Option<String>,
    /// `false` when `settings.transcoding.gpus[]` switched it off.
    pub enabled: bool,
    /// Most sessions gammity starts on it.
    pub max_sessions: u32,
    /// Whether `max_sessions` comes from the config (otherwise the default).
    pub max_sessions_configured: bool,
    /// Most video memory gammity reserves on it, MiB (`null`: not known, not limited).
    pub max_memory_mb: Option<u64>,
    /// Sessions reserved by running workers (decode plus encode).
    pub sessions: u32,
    /// Decode sessions reserved.
    pub decode_sessions: u32,
    /// Encode sessions reserved.
    pub encode_sessions: u32,
    /// Video memory reserved by running workers (an estimate per session), MiB.
    pub memory_reserved_mb: u64,
    /// The transcoders with sessions on it.
    pub transcoders: Vec<String>,
    /// The latest measured use (`null`: no tool reads this device, sessions only).
    pub usage: Option<GpuUsage>,
    /// Avoided after a device error until `degraded_until_ms`.
    pub degraded: bool,
    /// End of the degraded period, Unix milliseconds.
    pub degraded_until_ms: Option<u64>,
    /// The device error that degraded it.
    pub degraded_reason: Option<String>,
    /// Device errors seen since gammity started.
    pub faults: u64,
}

/// What one transcoder holds on one GPU (see [`GpuManager::holds_of`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GpuHold {
    /// `nvidia:<index>` or the render node path.
    pub device: String,
    /// Decode sessions held.
    pub decode_sessions: u32,
    /// Encode sessions held.
    pub encode_sessions: u32,
    /// Estimated video memory held, MiB.
    pub memory_mb: u64,
}

/// One GPU and its accounting.
#[derive(Debug, Clone)]
struct Device {
    id: String,
    vendor: GpuVendor,
    name: Option<String>,
    probed_memory_mb: Option<u64>,
    /// From the config; `None`: no entry.
    limit: Option<GpuLimit>,
    decode_sessions: u32,
    encode_sessions: u32,
    memory_reserved_mb: u64,
    /// Reservations per transcoder id (count).
    users: HashMap<String, u32>,
    /// What each transcoder holds here, summed over its reservations.
    held: HashMap<String, Demand>,
    usage: Option<(GpuUsage, Instant)>,
    degraded_until: Option<Instant>,
    degraded_reason: Option<String>,
    faults: u64,
    /// Still reported by the latest probe.
    present: bool,
}

impl Device {
    fn enabled(&self) -> bool {
        self.limit.as_ref().is_none_or(|l| l.enabled)
    }

    fn max_sessions(&self) -> u32 {
        self.limit
            .as_ref()
            .and_then(|l| l.max_sessions)
            .unwrap_or(DEFAULT_MAX_SESSIONS)
    }

    fn max_memory_mb(&self) -> Option<u64> {
        self.limit
            .as_ref()
            .and_then(|l| l.max_memory_mb)
            .map(u64::from)
            .or(self.probed_memory_mb)
    }

    fn sessions(&self) -> u32 {
        self.decode_sessions + self.encode_sessions
    }

    fn free_sessions(&self) -> u32 {
        self.max_sessions().saturating_sub(self.sessions())
    }

    /// Free memory for placement: the limit minus the reservations, and, when a fresh
    /// measurement exists, never more than the device really has free.
    fn free_memory_mb(&self, now: Instant) -> u64 {
        let by_limit = self
            .max_memory_mb()
            .map_or(u64::MAX, |m| m.saturating_sub(self.memory_reserved_mb));
        let measured = self
            .usage
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) <= USAGE_FRESH)
            .and_then(|(u, _)| {
                let total = u.memory_total_mb.or(self.probed_memory_mb)?;
                Some(total.saturating_sub(u.memory_used_mb?))
            })
            .unwrap_or(u64::MAX);
        by_limit.min(measured)
    }

    fn degraded(&self, now: Instant) -> bool {
        self.degraded_until.is_some_and(|until| until > now)
    }

    fn room_text(&self) -> String {
        let mut text = format!("{}/{} sessions", self.sessions(), self.max_sessions());
        if let Some(m) = self.max_memory_mb() {
            text.push_str(&format!(
                ", {} of {m} MiB reserved",
                self.memory_reserved_mb
            ));
        }
        text
    }
}

/// What a worker takes on one device.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Demand {
    decode: u32,
    encode: u32,
    memory_mb: u64,
}

#[derive(Debug, Default)]
struct Table {
    devices: Vec<Device>,
    /// `settings.transcoding.gpus[]`, also for devices the probe has not reported (yet).
    limits: Vec<GpuLimit>,
}

impl Table {
    /// Gives every device its config entry.
    fn relink(&mut self) {
        let limits = std::mem::take(&mut self.limits);
        for d in &mut self.devices {
            d.limit = limits.iter().find(|l| limit_id(&l.device) == d.id).cloned();
        }
        self.limits = limits;
    }

    /// Adds `need` (the decode and the renditions in `fits`) of `transcoder` to `device`.
    fn add(
        &mut self,
        parts: &mut Vec<(String, Demand)>,
        transcoder: &str,
        device: &str,
        need: &Need,
        fits: &[Want],
    ) {
        let demand = Demand {
            decode: u32::from(need.decode_mb.is_some()),
            encode: u32::try_from(fits.len()).unwrap_or(u32::MAX),
            memory_mb: need.decode_mb.unwrap_or(0) + fits.iter().map(|w| w.memory_mb).sum::<u64>(),
        };
        if let Some(d) = self.get_mut(device) {
            d.decode_sessions += demand.decode;
            d.encode_sessions += demand.encode;
            d.memory_reserved_mb += demand.memory_mb;
            *d.users.entry(transcoder.to_owned()).or_insert(0) += 1;
            let held = d.held.entry(transcoder.to_owned()).or_default();
            held.decode += demand.decode;
            held.encode += demand.encode;
            held.memory_mb += demand.memory_mb;
        }
        parts.push((device.to_owned(), demand));
    }

    fn get(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Device> {
        self.devices.iter_mut().find(|d| d.id == id)
    }
}

#[derive(Debug)]
struct Inner {
    table: Mutex<Table>,
    degrade_for: Duration,
}

impl Inner {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The GPUs of this node; see the module docs. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct GpuManager {
    inner: Arc<Inner>,
}

impl Default for GpuManager {
    fn default() -> Self {
        Self::new()
    }
}

/// The sessions one worker holds; released when dropped (after the worker has exited).
#[derive(Debug)]
pub struct Reservation {
    inner: Arc<Inner>,
    transcoder: String,
    parts: Vec<(String, Demand)>,
}

impl Reservation {
    /// The devices it holds sessions on.
    #[must_use]
    pub fn devices(&self) -> Vec<String> {
        self.parts.iter().map(|(id, _)| id.clone()).collect()
    }

    /// Sessions it holds on `device` (decode plus encode).
    #[must_use]
    pub fn sessions_on(&self, device: &str) -> u32 {
        self.parts
            .iter()
            .filter(|(id, _)| id == device)
            .map(|(_, d)| d.decode + d.encode)
            .sum()
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut table = self.inner.table();
        for (id, demand) in &self.parts {
            if let Some(d) = table.get_mut(id) {
                d.decode_sessions = d.decode_sessions.saturating_sub(demand.decode);
                d.encode_sessions = d.encode_sessions.saturating_sub(demand.encode);
                d.memory_reserved_mb = d.memory_reserved_mb.saturating_sub(demand.memory_mb);
                if let Some(n) = d.users.get_mut(&self.transcoder) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        d.users.remove(&self.transcoder);
                    }
                }
                if let Some(h) = d.held.get_mut(&self.transcoder) {
                    h.decode = h.decode.saturating_sub(demand.decode);
                    h.encode = h.encode.saturating_sub(demand.encode);
                    h.memory_mb = h.memory_mb.saturating_sub(demand.memory_mb);
                    if *h == Demand::default() {
                        d.held.remove(&self.transcoder);
                    }
                }
            }
        }
        // Devices the probe no longer reports go once nothing holds them.
        table
            .devices
            .retain(|d| d.present || d.sessions() > 0 || d.memory_reserved_mb > 0);
    }
}

/// The plan for one worker: the pipeline for the builder, the notes for the status and the
/// reservation to hold while it runs.
#[derive(Debug)]
pub struct Placement {
    /// The pipeline.
    pub pipeline: Pipeline,
    /// Why renditions moved off a GPU, and the notes of the selection.
    pub notes: Vec<String>,
    /// The sessions it holds (`None` for a software pipeline).
    pub reservation: Option<Reservation>,
}

/// Why a transcoder cannot be placed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaceError {
    /// The probe allows no device for an explicit family (permanent: `failed`).
    #[error(transparent)]
    Select(#[from] SelectError),
    /// `on_full: "fail"` and no device has room for the whole ladder now (waits for room).
    #[error("{0}")]
    Full(String),
}

/// A rendition that would be encoded on a device: its id and memory estimate.
#[derive(Debug, Clone)]
struct Want {
    id: String,
    memory_mb: u64,
}

/// What a candidate needs on its device.
#[derive(Debug, Clone)]
struct Need {
    decode_mb: Option<u64>,
    renditions: Vec<Want>,
}

/// How a need fits on a device: the renditions that fit (first fit, in ladder order) and those
/// that do not.
#[derive(Debug, Clone)]
struct Fit {
    fits: Vec<Want>,
    rest: Vec<Want>,
    /// Free sessions and memory before.
    free: (u32, u64),
}

impl Fit {
    fn whole(&self) -> bool {
        self.rest.is_empty() && !self.fits.is_empty()
    }
}

fn fit(device: &Device, need: &Need, now: Instant) -> Fit {
    let mut sessions = device.free_sessions();
    let mut memory = device.free_memory_mb(now);
    let free = (sessions, memory);
    let mut fits = Vec::new();
    let mut rest = Vec::new();
    let decode_ok = match need.decode_mb {
        None => true,
        Some(mb) if sessions >= 1 && memory >= mb => {
            sessions -= 1;
            memory -= mb;
            true
        }
        Some(_) => false,
    };
    for r in &need.renditions {
        if decode_ok && sessions >= 1 && memory >= r.memory_mb {
            sessions -= 1;
            memory -= r.memory_mb;
            fits.push(r.clone());
        } else {
            rest.push(r.clone());
        }
    }
    Fit { fits, rest, free }
}

/// Rough video memory of one session in MiB: a fixed part plus a surface pool for the frame size
/// (NV12, 1.5 bytes per pixel; 20 surfaces for a decoder, 24 for an encoder).
#[must_use]
pub fn estimate_memory_mb(width: u32, height: u32, encode: bool) -> u64 {
    let pixels = u64::from(width) * u64::from(height);
    let (base, surfaces) = if encode { (128, 24) } else { (96, 20) };
    base + pixels * 3 / 2 * surfaces / (1024 * 1024)
}

/// The frame size of a rendition: its own, the other side derived from the source's aspect ratio
/// (16:9 when not known), else the source's (1920x1080 when not known).
fn rendition_size(w: Option<u32>, h: Option<u32>, src: &SourceFacts) -> (u32, u32) {
    let (sw, sh) = match (src.width, src.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => (1920, 1080),
    };
    match (w, h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, (u64::from(w) * u64::from(sh) / u64::from(sw)) as u32),
        (None, Some(h)) => ((u64::from(h) * u64::from(sw) / u64::from(sh)) as u32, h),
        (None, None) => (sw, sh),
    }
}

fn need_of(c: &Candidate, t: &ResolvedTranscoder, src: &SourceFacts) -> Need {
    let p = &c.pipeline;
    let decode_mb = (p.decode == DecodeOn::Device).then(|| {
        let (w, h) = rendition_size(None, None, src);
        estimate_memory_mb(w, h, false)
    });
    let renditions = t
        .renditions
        .iter()
        .filter_map(|r| match &r.video {
            Video::Encode(v)
                if !p.cpu_renditions.iter().any(|c| c.id == r.id)
                    && p.family.encoder(v.codec).is_some() =>
            {
                let (w, h) = rendition_size(v.width, v.height, src);
                Some(Want {
                    id: r.id.clone(),
                    memory_mb: estimate_memory_mb(w, h, true),
                })
            }
            _ => None,
        })
        .collect();
    Need {
        decode_mb,
        renditions,
    }
}

/// The table id of a `settings.transcoding.gpus[].device` (`0` is `nvidia:0`).
fn limit_id(device: &str) -> String {
    if device.bytes().all(|b| b.is_ascii_digit()) {
        format!("nvidia:{device}")
    } else {
        device.to_owned()
    }
}

/// The family of a candidate, for grouping.
fn family_key(f: HwFamily) -> &'static str {
    f.as_str()
}

impl GpuManager {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::with_degrade_for(DEGRADED_FOR)
    }

    /// An empty table whose devices stay degraded for `degrade_for` (tests shorten it).
    #[must_use]
    pub fn with_degrade_for(degrade_for: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                table: Mutex::new(Table::default()),
                degrade_for,
            }),
        }
    }

    /// Brings the device list in line with a probe result. Counters and reservations of known
    /// devices stay; devices the probe no longer reports stay while something holds them.
    pub fn sync(&self, caps: &Capabilities) {
        let mut table = self.inner.table();
        for d in &mut table.devices {
            d.present = false;
        }
        for g in &caps.devices {
            match table.get_mut(&g.id) {
                Some(d) => {
                    d.vendor = g.vendor;
                    d.name.clone_from(&g.name);
                    d.probed_memory_mb = g.memory_mb;
                    d.present = true;
                }
                None => table.devices.push(Device {
                    id: g.id.clone(),
                    vendor: g.vendor,
                    name: g.name.clone(),
                    probed_memory_mb: g.memory_mb,
                    limit: None,
                    decode_sessions: 0,
                    encode_sessions: 0,
                    memory_reserved_mb: 0,
                    users: HashMap::new(),
                    held: HashMap::new(),
                    usage: None,
                    degraded_until: None,
                    degraded_reason: None,
                    faults: 0,
                    present: true,
                }),
            }
        }
        table
            .devices
            .retain(|d| d.present || d.sessions() > 0 || d.memory_reserved_mb > 0);
        table.relink();
    }

    /// Applies `settings.transcoding.gpus[]`. Running workers keep their sessions even when a
    /// new limit is lower; new starts see the new limit.
    pub fn set_limits(&self, limits: &[GpuLimit]) {
        let mut table = self.inner.table();
        table.limits = limits.to_vec();
        table.relink();
    }

    /// Places a transcoder: picks the pipeline from the probe's [`Choice`] by capacity and
    /// `on_full`, and reserves its sessions. Check and reservation are one step under the table
    /// lock.
    ///
    /// # Errors
    /// [`PlaceError::Select`] when an explicit family has no usable device (disabled devices
    /// count as missing); [`PlaceError::Full`] with `on_full: "fail"` when nothing has room for
    /// the whole ladder.
    pub fn place(
        &self,
        transcoder: &str,
        t: &ResolvedTranscoder,
        choice: &Choice,
        src: &SourceFacts,
    ) -> Result<Placement, PlaceError> {
        self.place_at(transcoder, t, choice, src, Instant::now())
    }

    fn place_at(
        &self,
        transcoder: &str,
        t: &ResolvedTranscoder,
        choice: &Choice,
        src: &SourceFacts,
        now: Instant,
    ) -> Result<Placement, PlaceError> {
        let software = |notes: Vec<String>| Placement {
            pipeline: Pipeline::Software,
            notes,
            reservation: None,
        };
        let (candidates, skipped, explicit, others) = match choice {
            Choice::Software(notes) => return Ok(software(notes.clone())),
            Choice::Error(e) => return Err(PlaceError::Select(e.clone())),
            Choice::Devices {
                candidates,
                skipped,
                explicit,
                others,
            } => (candidates, skipped, *explicit, others),
        };
        let mut table = self.inner.table();

        // Switched off in the config: as if the device were not there.
        let mut reasons = skipped.clone();
        let enabled: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| {
                let id = c.pipeline.device.probe_id();
                let on = table.get(&id).is_none_or(Device::enabled);
                if !on {
                    reasons.push(format!("{id} is disabled in settings.transcoding.gpus"));
                }
                on
            })
            .collect();
        if enabled.is_empty() {
            if explicit {
                let hw = candidates
                    .first()
                    .map_or("auto", |c| c.pipeline.family.as_str());
                return Err(PlaceError::Select(SelectError::NoDevice {
                    hw,
                    reason: reasons.join("; "),
                }));
            }
            return Ok(software(vec![crate::command::no_gpu_note(&reasons)]));
        }

        // Degraded: avoided until the period ends.
        let usable: Vec<&Candidate> = enabled
            .iter()
            .copied()
            .filter(|c| {
                let id = c.pipeline.device.probe_id();
                table.get(&id).is_none_or(|d| !d.degraded(now))
            })
            .collect();
        if usable.is_empty() {
            let why: Vec<String> = enabled
                .iter()
                .filter_map(|c| {
                    let id = c.pipeline.device.probe_id();
                    let d = table.get(&id)?;
                    Some(format!(
                        "{id} is degraded ({})",
                        d.degraded_reason.as_deref().unwrap_or("device error")
                    ))
                })
                .collect();
            let text = why.join("; ");
            if t.on_full == OnFull::Fail {
                return Err(PlaceError::Full(format!(
                    "waiting for a GPU (on_full: fail): {text}"
                )));
            }
            return Ok(software(vec![format!(
                "every GPU that can run this transcoder is degraded, it runs on the CPU: {text}"
            )]));
        }

        // Each usable candidate with its need and fit, in preference order.
        let rows: Vec<(&Candidate, Need, Fit)> = usable
            .iter()
            .map(|c| {
                let need = need_of(c, t, src);
                let id = c.pipeline.device.probe_id();
                let f = match table.get(&id) {
                    Some(d) => fit(d, &need, now),
                    // Not in the table (no sync yet): unlimited.
                    None => Fit {
                        fits: need.renditions.clone(),
                        rest: Vec::new(),
                        free: (u32::MAX, u64::MAX),
                    },
                };
                (*c, need, f)
            })
            .collect();
        let mut families: Vec<&'static str> = Vec::new();
        for (c, ..) in &rows {
            let k = family_key(c.pipeline.family);
            if !families.contains(&k) {
                families.push(k);
            }
        }
        // Most free sessions, then most free memory; the earlier candidate on a tie.
        let best =
            |list: Vec<usize>, score: &dyn Fn(usize) -> (usize, u32, u64)| -> Option<usize> {
                let mut best: Option<(usize, (usize, u32, u64))> = None;
                for i in list {
                    let s = score(i);
                    if best.is_none_or(|(_, b)| s > b) {
                        best = Some((i, s));
                    }
                }
                best.map(|(i, _)| i)
            };

        // A device that fits the whole ladder, family by family.
        for fam in &families {
            let whole: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, (c, _, f))| family_key(c.pipeline.family) == *fam && f.whole())
                .map(|(i, _)| i)
                .collect();
            if let Some(i) = best(whole, &|i| (0, rows[i].2.free.0, rows[i].2.free.1)) {
                let (c, need, _) = &rows[i];
                let notes = c.notes(explicit);
                let mut parts = Vec::new();
                table.add(
                    &mut parts,
                    transcoder,
                    &c.pipeline.device.probe_id(),
                    need,
                    &need.renditions,
                );
                return Ok(Placement {
                    pipeline: Pipeline::Hardware(c.pipeline.clone()),
                    notes,
                    reservation: Some(self.reservation(transcoder, parts)),
                });
            }
        }

        // No device fits it whole: `on_full`, within the preferred family.
        let fam = families[0];
        let in_fam: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, (c, ..))| family_key(c.pipeline.family) == fam)
            .map(|(i, _)| i)
            .collect();
        let room: Vec<String> = in_fam
            .iter()
            .filter_map(|&i| {
                let id = rows[i].0.pipeline.device.probe_id();
                table.get(&id).map(|d| format!("{id}: {}", d.room_text()))
            })
            .collect();
        if t.on_full == OnFull::Fail {
            return Err(PlaceError::Full(format!(
                "waiting for room on a GPU (on_full: fail): {}",
                room.join("; ")
            )));
        }
        let primary = best(in_fam.clone(), &|i| {
            (rows[i].2.fits.len(), rows[i].2.free.0, rows[i].2.free.1)
        });
        let Some(p) = primary.filter(|&i| !rows[i].2.fits.is_empty()) else {
            return Ok(software(vec![format!(
                "no GPU has room for this transcoder, it runs on the CPU ({})",
                room.join("; ")
            )]));
        };
        let (c, need, f) = &rows[p];
        let primary_id = c.pipeline.device.probe_id();
        let mut pipeline = c.pipeline.clone();
        let mut notes = c.notes(explicit);
        let mut overflow = f.rest.clone();
        let full_text = table
            .get(&primary_id)
            .map_or_else(String::new, Device::room_text);

        // `split`: the rest on a second NVIDIA GPU, the one that takes most of it (also one
        // that a fixed `device` does not name).
        let mut second: Option<(String, Need, Vec<Want>, HwDevice)> = None;
        if t.on_full == OnFull::Split && !overflow.is_empty() {
            if pipeline.family == HwFamily::Nvidia {
                let pool: Vec<&Candidate> = in_fam
                    .iter()
                    .filter(|&&i| i != p)
                    .map(|&i| rows[i].0)
                    .chain(others.iter().filter(|o| {
                        o.pipeline.family == HwFamily::Nvidia
                            && o.pipeline.device != pipeline.device
                            && table
                                .get(&o.pipeline.device.probe_id())
                                .is_some_and(|d| d.enabled() && !d.degraded(now))
                    }))
                    .collect();
                let mut scored: Vec<(&Candidate, Fit)> = Vec::new();
                for oc in pool {
                    let id = oc.pipeline.device.probe_id();
                    let Some(d) = table.get(&id) else { continue };
                    // Only renditions this device can encode, no decode on it.
                    let eligible: Vec<Want> = overflow
                        .iter()
                        .filter(|w| !oc.pipeline.cpu_renditions.iter().any(|c| c.id == w.id))
                        .cloned()
                        .collect();
                    let n = Need {
                        decode_mb: None,
                        renditions: eligible,
                    };
                    scored.push((oc, fit(d, &n, now)));
                }
                let pick = best((0..scored.len()).collect(), &|k| {
                    (
                        scored[k].1.fits.len(),
                        scored[k].1.free.0,
                        scored[k].1.free.1,
                    )
                });
                if let Some(k) = pick.filter(|&k| !scored[k].1.fits.is_empty()) {
                    let (oc, sf) = &scored[k];
                    let id = oc.pipeline.device.probe_id();
                    overflow.retain(|w| !sf.fits.iter().any(|s| s.id == w.id));
                    notes.push(format!(
                        "no room on {primary_id} ({full_text}): renditions {} are encoded on \
                         the second GPU {id}",
                        sf.fits
                            .iter()
                            .map(|w| format!("{:?}", w.id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                    second = Some((
                        id,
                        Need {
                            decode_mb: None,
                            renditions: sf.fits.clone(),
                        },
                        sf.fits.clone(),
                        oc.pipeline.device.clone(),
                    ));
                }
            } else {
                notes.push(format!(
                    "on_full: split needs NVIDIA devices; {} runs on the CPU instead",
                    pipeline.family.as_str()
                ));
            }
        }
        for w in &overflow {
            let reason = format!(
                "no room on {primary_id} ({full_text}, on_full: {})",
                on_full_name(t.on_full)
            );
            notes.push(format!(
                "rendition {:?} is encoded on the CPU: {reason}",
                w.id
            ));
            pipeline.cpu_renditions.push(CpuRendition {
                id: w.id.clone(),
                reason,
            });
        }
        let mut parts = Vec::new();
        table.add(&mut parts, transcoder, &primary_id, need, &f.fits);
        if let Some((id, n, fits, device)) = second {
            table.add(&mut parts, transcoder, &id, &n, &fits);
            pipeline.split = Some(SplitDevice {
                device,
                renditions: fits.iter().map(|w| w.id.clone()).collect(),
            });
        }
        Ok(Placement {
            pipeline: Pipeline::Hardware(pipeline),
            notes,
            reservation: Some(self.reservation(transcoder, parts)),
        })
    }

    fn reservation(&self, transcoder: &str, parts: Vec<(String, Demand)>) -> Reservation {
        Reservation {
            inner: Arc::clone(&self.inner),
            transcoder: transcoder.to_owned(),
            parts,
        }
    }

    /// Marks a device `degraded` after a device error. Returns `true` when it was not degraded
    /// before (the caller raises `gpu_degraded`).
    pub fn degrade(&self, device: &str, reason: &str) -> bool {
        let now = Instant::now();
        let mut table = self.inner.table();
        let Some(d) = table.get_mut(device) else {
            return false;
        };
        let fresh = !d.degraded(now);
        d.faults += 1;
        d.degraded_until = Some(now + self.inner.degrade_for);
        d.degraded_reason = Some(reason.to_owned());
        fresh
    }

    /// Whether a device is degraded now.
    #[must_use]
    pub fn is_degraded(&self, device: &str) -> bool {
        let now = Instant::now();
        self.inner
            .table()
            .get(device)
            .is_some_and(|d| d.degraded(now))
    }

    /// Stores measured usage (from [`poll_usage`]).
    pub fn set_usage(&self, usage: Vec<(String, GpuUsage)>) {
        let now = Instant::now();
        let mut table = self.inner.table();
        for (id, u) in usage {
            if let Some(d) = table.get_mut(&id) {
                d.usage = Some((u, now));
            }
        }
    }

    /// What the poller should read: NVIDIA indices and render nodes.
    #[must_use]
    pub fn poll_targets(&self) -> (bool, Vec<String>) {
        let table = self.inner.table();
        let nvidia = table
            .devices
            .iter()
            .any(|d| d.vendor == GpuVendor::Nvidia && d.id.starts_with("nvidia:"));
        let nodes = table
            .devices
            .iter()
            .filter(|d| d.id.starts_with('/'))
            .map(|d| d.id.clone())
            .collect();
        (nvidia, nodes)
    }

    /// What `transcoder` holds on each GPU right now (empty for a software worker or one that
    /// is not running). The cluster reports it per job, so the scheduler counts what a ladder
    /// really takes instead of its estimate.
    #[must_use]
    pub fn holds_of(&self, transcoder: &str) -> Vec<GpuHold> {
        let table = self.inner.table();
        table
            .devices
            .iter()
            .filter_map(|d| {
                let h = d.held.get(transcoder)?;
                Some(GpuHold {
                    device: d.id.clone(),
                    decode_sessions: h.decode,
                    encode_sessions: h.encode,
                    memory_mb: h.memory_mb,
                })
            })
            .collect()
    }

    /// Whether any GPU is avoided after a device error right now.
    #[must_use]
    pub fn any_degraded(&self) -> bool {
        let now = Instant::now();
        self.inner.table().devices.iter().any(|d| d.degraded(now))
    }

    /// The table, in probe order.
    #[must_use]
    pub fn snapshot(&self) -> Vec<GpuStatus> {
        let now = Instant::now();
        let now_ms = now_ms();
        let table = self.inner.table();
        table
            .devices
            .iter()
            .map(|d| {
                let degraded = d.degraded(now);
                let mut transcoders: Vec<String> = d.users.keys().cloned().collect();
                transcoders.sort();
                GpuStatus {
                    id: d.id.clone(),
                    vendor: d.vendor,
                    name: d.name.clone(),
                    enabled: d.enabled(),
                    max_sessions: d.max_sessions(),
                    max_sessions_configured: d
                        .limit
                        .as_ref()
                        .is_some_and(|l| l.max_sessions.is_some()),
                    max_memory_mb: d.max_memory_mb(),
                    sessions: d.sessions(),
                    decode_sessions: d.decode_sessions,
                    encode_sessions: d.encode_sessions,
                    memory_reserved_mb: d.memory_reserved_mb,
                    transcoders,
                    usage: d.usage.as_ref().map(|(u, _)| u.clone()),
                    degraded,
                    degraded_until_ms: d.degraded_until.filter(|_| degraded).map(|until| {
                        let left = until.saturating_duration_since(now);
                        now_ms.saturating_add(u64::try_from(left.as_millis()).unwrap_or(u64::MAX))
                    }),
                    degraded_reason: d.degraded_reason.clone().filter(|_| degraded),
                    faults: d.faults,
                }
            })
            .collect()
    }
}

fn on_full_name(o: OnFull) -> &'static str {
    match o {
        OnFull::Cpu => "cpu",
        OnFull::Split => "split",
        OnFull::Fail => "fail",
    }
}

/// Where the usage poller reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSources {
    /// The `nvidia-smi` executable.
    pub nvidia_smi: PathBuf,
    /// The DRM class directory in sysfs (`/sys/class/drm`).
    pub sysfs_drm: PathBuf,
    /// Longest a tool may run.
    pub timeout: Duration,
}

impl UsageSources {
    /// The sources of a probe configuration.
    #[must_use]
    pub fn from_probe(opts: &crate::probe::ProbeOptions) -> Self {
        Self {
            nvidia_smi: opts.nvidia_smi.clone(),
            sysfs_drm: opts.sysfs_drm.clone(),
            timeout: POLL_TIMEOUT,
        }
    }
}

/// The query of the usage poller.
pub const NVIDIA_SMI_USAGE_QUERY: &str = "--query-gpu=index,memory.used,memory.total,\
                                          utilization.gpu,utilization.encoder,utilization.decoder";

/// The rows of `nvidia-smi --query-gpu=index,memory.used,memory.total,utilization.gpu,
/// utilization.encoder,utilization.decoder --format=csv,noheader,nounits`. Fields a driver does
/// not report (`[N/A]`, `[Not Supported]`) are `None`; a row without an index is skipped.
#[must_use]
pub fn parse_usage_csv(text: &str, at_ms: u64) -> Vec<(String, GpuUsage)> {
    fn num(s: Option<&str>) -> Option<f64> {
        s.map(str::trim)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
    }
    text.lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split(',').map(str::trim).collect();
            let index: u32 = cols.first()?.parse().ok()?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let mb = |i: usize| num(cols.get(i).copied()).map(|v| v as u64);
            Some((
                format!("nvidia:{index}"),
                GpuUsage {
                    memory_used_mb: mb(1),
                    memory_total_mb: mb(2),
                    utilization: num(cols.get(3).copied()),
                    encoder_utilization: num(cols.get(4).copied()),
                    decoder_utilization: num(cols.get(5).copied()),
                    source: "nvidia-smi".into(),
                    at_ms,
                },
            ))
        })
        .collect()
}

/// The usage of a render node from sysfs (AMD's `amdgpu` has `mem_info_vram_used`,
/// `mem_info_vram_total` and `gpu_busy_percent`); `None` when the driver offers none of them.
fn sysfs_usage(sysfs_drm: &Path, node: &str, at_ms: u64) -> Option<GpuUsage> {
    let name = Path::new(node).file_name()?;
    let dir = sysfs_drm.join(name).join("device");
    let read = |f: &str| -> Option<u64> {
        std::fs::read_to_string(dir.join(f))
            .ok()
            .and_then(|s| s.trim().parse().ok())
    };
    let used = read("mem_info_vram_used").map(|b| b / (1024 * 1024));
    let total = read("mem_info_vram_total").map(|b| b / (1024 * 1024));
    #[allow(clippy::cast_precision_loss)]
    let busy = read("gpu_busy_percent").map(|p| p as f64);
    if used.is_none() && total.is_none() && busy.is_none() {
        return None;
    }
    Some(GpuUsage {
        memory_used_mb: used,
        memory_total_mb: total,
        utilization: busy,
        encoder_utilization: None,
        decoder_utilization: None,
        source: "sysfs".into(),
        at_ms,
    })
}

/// Reads the usage once: `nvidia-smi` when `nvidia` (time-limited; a failure gives nothing) and
/// sysfs for the render nodes. Blocking: run it off the async runtime.
#[must_use]
pub fn poll_usage(
    sources: &UsageSources,
    nvidia: bool,
    nodes: &[String],
) -> Vec<(String, GpuUsage)> {
    let at_ms = now_ms();
    let mut out = Vec::new();
    if nvidia {
        let args: Vec<OsString> = [NVIDIA_SMI_USAGE_QUERY, "--format=csv,noheader,nounits"]
            .iter()
            .map(OsString::from)
            .collect();
        match crate::probe::run(&sources.nvidia_smi, &args, sources.timeout) {
            Ok(done) if done.success => {
                out.extend(parse_usage_csv(
                    &String::from_utf8_lossy(&done.stdout),
                    at_ms,
                ));
            }
            Ok(done) => tracing::debug!(
                "nvidia-smi usage query failed: {}",
                String::from_utf8_lossy(&done.stderr).trim()
            ),
            Err(e) => tracing::debug!("nvidia-smi usage query failed: {e}"),
        }
    }
    for node in nodes {
        if let Some(u) = sysfs_usage(&sources.sysfs_drm, node, at_ms) {
            out.push((node.clone(), u));
        }
    }
    out
}

impl GpuManager {
    /// Reads the usage every `interval` on a blocking thread until `cancel`; does nothing while
    /// the table has no device.
    pub async fn run_poller(
        self,
        sources: Arc<Mutex<UsageSources>>,
        interval: Duration,
        cancel: tokio_util::sync::CancellationToken,
    ) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = ticker.tick() => {}
            }
            let (nvidia, nodes) = self.poll_targets();
            if !nvidia && nodes.is_empty() {
                continue;
            }
            let src = sources
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let read = tokio::task::spawn_blocking(move || poll_usage(&src, nvidia, &nodes));
            tokio::select! {
                () = cancel.cancelled() => return,
                r = read => if let Ok(usage) = r {
                    self.set_usage(usage);
                },
            }
        }
    }
}
