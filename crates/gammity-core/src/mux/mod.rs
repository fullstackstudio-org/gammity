//! The MPTS multiplexer core (task 6.2c, design addendum 6.2 "multiplexes[]").
//!
//! [`MuxCore`] builds one constant-bitrate MPTS out of the transport streams of several
//! streams. It is pure: no tokio, no I/O, no locks, no clock of its own. The mux task (6.2f)
//! feeds it the chunks of every service's StreamBus with [`MuxCore::push`] and drains the
//! output with [`MuxCore::poll`]; hot reload goes through [`MuxCore::apply`].
//!
//! ```text
//! StreamBus chunks --push(service_id, bytes, recv)--> per service: PSI follow, PID block
//!   remap, PCR clock model, due times, bounded queue
//! poll(now) --> one packet per CBR slot: SI (SiSource) > earliest due service packet >
//!   EIT (SiSource) > null; PCR restamped from the clock model; CC per output PID
//! ```
//!
//! - [`clock`]: [`Ticks`] (27 MHz local time) and the per-program [`ClockModel`] (MUX-AD-4).
//! - [`sched`]: the exact CBR [`SlotGrid`] (MUX-AD-3).
//! - [`pids`]: PID blocks, the sticky PID mapping and the owner table (MUX-AD-6).
//! - [`core`]: [`MuxCore`] itself, slot priority (MUX-AD-5) and continuity (MUX-AD-7).
//! - [`service`]: the per-service state (ingest and queue).
//! - [`si`]: [`MuxSi`], the SI source (PAT, PMT, SDT, NIT with LCN, TDT/TOT; 6.2d).
//! - [`eit`]: [`MuxEit`], the merged EIT on PID 0x0012 (6.2e).
//! - [`task`] and [`manager`]: the runtime ([`MuxManager`]; ingest and mux tasks, outputs,
//!   hot reload; 6.2f).
//!
//! SI tables are not built here: the core asks a [`SiSource`] for an SI packet in every slot
//! ([`MuxSi`] for PAT/PMT/SDT/NIT/TDT/TOT, [`MuxEit`] for the EIT) and tells
//! it about every change of the services through [`MuxView`].

pub mod ca;
pub mod clock;
pub mod core;
pub mod eit;
pub mod manager;
pub mod pids;
pub mod sched;
pub mod service;
pub mod si;
pub mod task;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use gammity_ts::Pmt;
use gammity_ts::packet::TS_PACKET_SIZE;

use crate::stream::stages::InputService;

pub use self::ca::{
    CaHandle, MuxCa, MuxCaFactory, MuxCaHandle, ServiceCa, ServiceCaFactory, ServiceCaHandle,
};
pub use self::clock::{
    Anchor, ClockModel, PcrUpdate, TICKS_PER_SECOND, Ticks, duration_from_ticks,
    ticks_from_duration,
};
pub use self::core::{MuxApplyError, MuxCarry, MuxCore};
pub use self::eit::{EitFeeds, MuxEit};
pub use self::manager::{MuxManager, MuxManagerConfig, MuxRunSpec};
pub use self::pids::{AUX_PID_START, FIRST_SERVICE_PID, PidBlock, PidOwners, StickyMap};
pub use self::sched::SlotGrid;
pub use self::si::{
    DEFAULT_EIT_MAX_BPS, EitFlags, LcnMode, MuxNitSpec, MuxSi, MuxSiSpec, MuxTimeSpec, MuxTot,
    NetworkDirectory, NetworkMux, NetworkService, NitMode, NitScope, SiCarry, SiIntervals,
    TimeSource,
};

/// Default `delay_ms`.
pub const DEFAULT_DELAY: Duration = Duration::from_millis(250);

/// How output PIDs are assigned (`pids.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MuxPidMode {
    /// One block per service.
    #[default]
    Auto,
    /// Keep the PIDs of the streams; a clash makes the later service `pid_conflict`.
    Preserve,
}

/// PID assignment of a multiplex (`pids`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxPidSpec {
    /// Auto or preserve.
    pub mode: MuxPidMode,
    /// First PID of the first automatic block.
    pub start: u16,
    /// PIDs per block: 16, 32 or 64.
    pub block: u16,
}

impl Default for MuxPidSpec {
    fn default() -> Self {
        Self {
            mode: MuxPidMode::Auto,
            start: 0x100,
            block: 16,
        }
    }
}

/// How the EIT of a service is produced (`services[].eit`; used by the SI sources).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MuxServiceEit {
    /// The stream's generator when it has one, else pass.
    #[default]
    Auto,
    /// Pass the stream's EIT actual.
    Pass,
    /// No EIT.
    Off,
}

/// One service of a multiplex (core side of `multiplexes[].services[]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxServiceSpec {
    /// `service_id` in the multiplex; the key of the service in the core.
    pub service_id: u16,
    /// Id of the stream that supplies it.
    pub stream: String,
    /// Program to take from the stream; `None` takes the first.
    pub pnr: Option<u16>,
    /// Explicit block base (auto mode).
    pub pid_base: Option<u16>,
    /// Logical channel number.
    pub lcn: Option<u16>,
    /// `visible_service_flag`.
    pub visible: bool,
    /// Service name override.
    pub name: Option<String>,
    /// Provider name override.
    pub provider: Option<String>,
    /// DVB service type override.
    pub service_type: Option<u8>,
    /// EIT mode.
    pub eit: MuxServiceEit,
    /// Simulcrypt scrambling of the service (`services[].scramble`), see [`ca`].
    pub scramble: Option<ServiceCaHandle>,
}

impl MuxServiceSpec {
    /// A service with defaults for everything but its id and stream.
    #[must_use]
    pub fn new(service_id: u16, stream: impl Into<String>) -> Self {
        Self {
            service_id,
            stream: stream.into(),
            pnr: None,
            pid_base: None,
            lcn: None,
            visible: true,
            name: None,
            provider: None,
            service_type: None,
            eit: MuxServiceEit::Auto,
            scramble: None,
        }
    }

    /// Whether a change from `self` to `other` needs the service taken off and put back on
    /// (MUX-AD-11: `service_id`, `stream`, `pnr`, `pid_base`, and `scramble`).
    #[must_use]
    pub fn replaces(&self, other: &Self) -> bool {
        self.service_id != other.service_id
            || self.stream != other.stream
            || self.pnr != other.pnr
            || self.pid_base != other.pid_base
            || self.scramble != other.scramble
    }
}

/// Core-side description of one multiplex. `si` holds the SI-only parts of the config
/// (network, NIT, time, intervals); the config mapping (6.2f) fills it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxSpec {
    /// Id of the multiplex (shares the namespace of streams).
    pub id: String,
    /// `transport_stream_id`.
    pub tsid: u16,
    /// `original_network_id`.
    pub onid: u16,
    /// Constant output bitrate in bit/s.
    pub bitrate_bps: u64,
    /// Queueing delay (`delay_ms`).
    pub delay: Duration,
    /// PID assignment.
    pub pids: MuxPidSpec,
    /// The services, in config order.
    pub services: Vec<MuxServiceSpec>,
    /// Network, NIT, time and interval settings for [`MuxSi`]. All of it changes live.
    pub si: MuxSiSpec,
    /// CAT and EMMs when services are scrambled (see [`ca`]). Changes live.
    pub ca: Option<MuxCaHandle>,
}

impl MuxSpec {
    /// Whether going from `self` to `other` needs a restart of the mux task (MUX-AD-11:
    /// `bitrate_kbps`, `delay_ms`, `pids.*`).
    #[must_use]
    pub fn needs_restart(&self, other: &Self) -> bool {
        self.bitrate_bps != other.bitrate_bps
            || self.delay != other.delay
            || self.pids != other.pids
    }
}

/// State of one service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServiceState {
    /// No PMT yet, or no data for a while (the stream is off or stalled).
    #[default]
    Waiting,
    /// On air.
    Running,
    /// Its PIDs clash with another service (preserve mode) or no block was free.
    PidConflict,
    /// Packets were dropped in the last second (late beyond `delay`, or the queue was full).
    Overflow,
}

impl ServiceState {
    fn to_u8(self) -> u8 {
        match self {
            Self::Waiting => 0,
            Self::Running => 1,
            Self::PidConflict => 2,
            Self::Overflow => 3,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Running,
            2 => Self::PidConflict,
            3 => Self::Overflow,
            _ => Self::Waiting,
        }
    }

    /// The name used by the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Running => "running",
            Self::PidConflict => "pid_conflict",
            Self::Overflow => "overflow",
        }
    }
}

/// Counters of one service, readable without locks. Updated by the core once per
/// [`MuxCore::poll`] (and on [`MuxCore::push`] for the input side).
#[derive(Debug)]
pub struct ServiceStats {
    /// The `service_id`.
    pub service_id: u16,
    state: AtomicU8,
    block_base: AtomicU32,
    /// Packets taken into the queue.
    pub packets_in: AtomicU64,
    /// Packets sent.
    pub packets_out: AtomicU64,
    /// Packets that could not make their due time (sent in the next free slot).
    pub late_packets: AtomicU64,
    /// Packets dropped: more than `delay` late, or the queue was full.
    pub overflow_dropped: AtomicU64,
    /// Re-anchors of the clock model.
    pub clock_resync: AtomicU64,
    /// Packets lost on the StreamBus (reported by the ingest task).
    pub input_lagged: AtomicU64,
    /// Streams left out because their group of the PID block was full.
    pub pid_block_exhausted: AtomicU64,
    /// Frequency offset of the clock model, ppb.
    pub eps_ppb: AtomicI64,
    /// Time the last PCR packet spent in the queue, microseconds.
    pub queue_time_us: AtomicU64,
    /// Packets in the queue.
    pub queue_packets: AtomicU64,
}

impl ServiceStats {
    /// Fresh counters for `service_id`.
    #[must_use]
    pub fn new(service_id: u16) -> Self {
        Self {
            service_id,
            state: AtomicU8::new(ServiceState::Waiting.to_u8()),
            block_base: AtomicU32::new(u32::MAX),
            packets_in: AtomicU64::new(0),
            packets_out: AtomicU64::new(0),
            late_packets: AtomicU64::new(0),
            overflow_dropped: AtomicU64::new(0),
            clock_resync: AtomicU64::new(0),
            input_lagged: AtomicU64::new(0),
            pid_block_exhausted: AtomicU64::new(0),
            eps_ppb: AtomicI64::new(0),
            queue_time_us: AtomicU64::new(0),
            queue_packets: AtomicU64::new(0),
        }
    }

    /// The state.
    #[must_use]
    pub fn state(&self) -> ServiceState {
        ServiceState::from_u8(self.state.load(Ordering::Relaxed))
    }

    pub(crate) fn set_state(&self, s: ServiceState) {
        self.state.store(s.to_u8(), Ordering::Relaxed);
    }

    /// The first PID of the service's block, if it has one.
    #[must_use]
    pub fn block_base(&self) -> Option<u16> {
        u16::try_from(self.block_base.load(Ordering::Relaxed)).ok()
    }

    pub(crate) fn set_block(&self, block: Option<PidBlock>) {
        self.block_base.store(
            block.map_or(u32::MAX, |b| u32::from(b.base)),
            Ordering::Relaxed,
        );
    }
}

/// Counters of a multiplex, readable without locks.
#[derive(Debug)]
pub struct MuxStats {
    /// Slots filled (= packets sent).
    pub slots: AtomicU64,
    /// Slots that carried a service packet.
    pub payload_packets: AtomicU64,
    /// Slots that carried an SI packet (PAT/PMT/SDT/NIT/TDT/TOT).
    pub si_packets: AtomicU64,
    /// Slots that carried an EIT packet.
    pub eit_packets: AtomicU64,
    /// Slots that carried a null packet.
    pub null_packets: AtomicU64,
    /// Slots that carried a CA packet (ECM, CAT, EMM).
    pub ca_packets: AtomicU64,
    /// Times the mux fell more than a second behind and skipped slots.
    pub slot_skips: AtomicU64,
    /// EIT sections that had to wait for the `eit.max_kbps` budget.
    pub eit_deferred: AtomicU64,
    /// Passed EIT sections dropped because the EIT queue was full.
    pub eit_dropped: AtomicU64,
    services: ArcSwap<Vec<Arc<ServiceStats>>>,
}

impl Default for MuxStats {
    fn default() -> Self {
        Self {
            slots: AtomicU64::new(0),
            payload_packets: AtomicU64::new(0),
            si_packets: AtomicU64::new(0),
            eit_packets: AtomicU64::new(0),
            null_packets: AtomicU64::new(0),
            ca_packets: AtomicU64::new(0),
            slot_skips: AtomicU64::new(0),
            eit_deferred: AtomicU64::new(0),
            eit_dropped: AtomicU64::new(0),
            services: ArcSwap::from_pointee(Vec::new()),
        }
    }
}

impl MuxStats {
    /// The services, in config order.
    #[must_use]
    pub fn services(&self) -> Arc<Vec<Arc<ServiceStats>>> {
        self.services.load_full()
    }

    /// The counters of one service.
    #[must_use]
    pub fn service(&self, service_id: u16) -> Option<Arc<ServiceStats>> {
        self.services
            .load()
            .iter()
            .find(|s| s.service_id == service_id)
            .cloned()
    }

    pub(crate) fn set_services(&self, services: Vec<Arc<ServiceStats>>) {
        self.services.store(Arc::new(services));
    }
}

/// What the SI sources see of one service.
#[derive(Debug, Clone, Copy)]
pub struct ServiceView<'a> {
    /// The configured service.
    pub spec: &'a MuxServiceSpec,
    /// Its state.
    pub state: ServiceState,
    /// Its PID block (auto mode).
    pub block: Option<PidBlock>,
    /// `transport_stream_id` of the input PAT.
    pub input_tsid: Option<u16>,
    /// The input PMT of the selected program.
    pub input_pmt: Option<&'a Pmt>,
    /// PMT PID of the service in the multiplex, once its PMT is known.
    pub pmt_pid: Option<u16>,
    /// The PMT of the service in the multiplex: `program_number = service_id`, block PIDs,
    /// input descriptors, after the PMT hooks. Its version is the SI source's business.
    pub pmt: Option<&'a Pmt>,
    /// What the input SDT actual says about the program.
    pub input_service: Option<&'a InputService>,
}

/// What the SI sources see of the multiplex.
#[derive(Debug, Clone)]
pub struct MuxView<'a> {
    /// The spec.
    pub spec: &'a MuxSpec,
    /// The services in config order.
    pub services: Vec<ServiceView<'a>>,
}

/// A producer of SI packets for the slots of a multiplex (6.2d: PAT/PMT/SDT/NIT/TDT/TOT;
/// 6.2e: EIT). It owns its continuity counters and versions; the core sends what it gets.
pub trait SiSource: Send + std::fmt::Debug {
    /// The services changed (added, removed, new PMT, new input SDT, new state) or the spec
    /// did. Called from [`MuxCore::poll`] before the slots of that poll, never per packet.
    fn update(&mut self, view: &MuxView<'_>, now: Ticks);

    /// Fills `packet` with the next packet that is due at slot time `now`. Returns false when
    /// nothing is due (the slot goes to the next priority).
    fn next_packet(&mut self, now: Ticks, packet: &mut [u8; TS_PACKET_SIZE]) -> bool;

    /// One input packet on the EIT PID (0x0012) of service `service_id`, received at `now`
    /// (for `services[].eit = pass`). Called by [`MuxCore::push`]; the default ignores it.
    fn input_packet(&mut self, _service_id: u16, _packet: &[u8; TS_PACKET_SIZE], _now: Ticks) {}

    /// What to keep over a restart of the mux task (versions, continuity counters), taken by
    /// [`MuxCore::suspend`]. The default keeps nothing.
    fn suspend(&self) -> Option<SiCarry> {
        None
    }

    /// Continues from `carry` (taken from the previous source of the same multiplex). Called
    /// once, by [`MuxCore::with_si`] / [`MuxCore::with_eit`] on a core made with
    /// [`MuxCore::resume`], before the first update.
    fn resume(&mut self, _carry: &SiCarry) {}
}
