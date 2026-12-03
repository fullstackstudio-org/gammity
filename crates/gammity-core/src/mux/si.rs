//! Mux SI: PAT, PMT, SDT, NIT (with LCN), TDT and TOT (task 6.2d, MUX-AD-8).
//!
//! [`MuxSi`] is the [`SiSource`] that fills the high-priority SI slots of a [`MuxCore`]. It
//! builds the tables from the [`MuxView`] the core hands over on every change, puts them into
//! a [`Carousel`] (which owns repetition, versioning and packetization) and serves the due
//! packets one per slot.
//!
//! # Tables
//!
//! | Table | PID | Content |
//! |---|---|---|
//! | PAT | 0x0000 | every service whose PMT is known, plus program 0 -> 0x0010 when the NIT is on |
//! | PMT | block base | the PMT the core built for the service (block PIDs, descriptors after the PMT hooks) |
//! | SDT actual | 0x0011 | every configured service; `running_status` 4 with a PMT, else 1 |
//! | NIT actual | 0x0010 | network name plus one transport stream loop per multiplex of the network |
//! | TDT / TOT | 0x0014 | system clock; the TOT carries the local time offset of an IANA zone |
//!
//! Service names follow the precedence service config, then the input SDT, then the id of the
//! stream. The provider follows service config, then the multiplex provider, then the input
//! SDT. The service type follows service config, then the input SDT, then the components of
//! the PMT. `free_CA_mode` is 1 for a service with `scramble`, else 0.
//!
//! # Network view
//!
//! With `nit.scope = network` the NIT lists every multiplex of the same `network_id`. The
//! multiplexes of one deployment share a [`NetworkDirectory`]: every [`MuxSi`] publishes its
//! own entry into it on each update, and rebuilds its NIT when the directory changes (a
//! service added to another multiplex shows up here without a restart). The runtime removes
//! the entry of a multiplex that stops.
//!
//! # Versions and continuity
//!
//! Versions are owned by the carousel through a [`PsiVersionStore`] under the multiplex id,
//! so a table only gets a new version when its content changes. Continuity counters are
//! stamped here, per PID. Both survive a restart of the mux task through [`SiCarry`] (see
//! [`MuxCarry`](crate::mux::MuxCarry)): the restarted source continues the counters and finds
//! its versions in the same store.
//!
//! # Time
//!
//! TDT and TOT are rebuilt every [`TIME_INTERVAL`] from a [`TimeSource`] so that the time they
//! carry is that of the moment they go out. The TOT local time offset (current offset, next
//! change and next offset) comes from the IANA zone through `jiff`, so daylight saving time
//! needs no configuration.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use crate::time_offset::{TotOffset, TotSpec, local_time_offset_entry};
use arc_swap::ArcSwap;
use gammity_ts::descriptor::{
    LcnEntry, LcnLayout, LocalTimeOffsetEntry, ServiceDescriptor, ServiceListEntry,
    lcn_descriptors, lcn_v2_descriptors, service_list_descriptors,
};
use gammity_ts::packet::{PID_PAT, TS_PACKET_SIZE};
use gammity_ts::psi::{
    PID_NIT, PID_SDT, PID_TDT, TABLE_ID_NIT_ACTUAL, TABLE_ID_PAT, TABLE_ID_PMT,
    TABLE_ID_SDT_ACTUAL, TABLE_ID_TDT, TABLE_ID_TOT,
};
use gammity_ts::text::{Charset, DvbString, encode_bounded};
use gammity_ts::{
    Descriptor, KnownDescriptor, Nit, NitTransportStream, Pat, PatEntry, Pmt, PmtStream, PsiError,
    Sdt, SdtService, StreamKind, Tdt, Tot, UtcTime,
};
use tokio::time::Instant;

use crate::batch::TsBatch;
use crate::mux::clock::{Ticks, duration_from_ticks};
use crate::mux::{MuxServiceEit, MuxView, ServiceView, SiSource};
use crate::stream::StreamId;
use crate::stream::stages::{Carousel, CustomTableSpec, CustomTables, PsiVersionStore, TableKey};

/// How often TDT and TOT are rebuilt (and so repeated).
pub const TIME_INTERVAL: Duration = Duration::from_secs(5);

/// Country code of a NorDig v2 channel list when the multiplex has no TOT country.
pub const FALLBACK_COUNTRY: [u8; 3] = *b"ZZZ";

/// How long a service without a PMT is kept out of PAT, SDT and NIT (a stream that is still
/// starting). The tables are not published at start-up before every service has a PMT or this
/// has passed, so a restart does not make receivers see versions (and a NIT rescan) for tables
/// that settle a moment later.
pub const SERVICE_GRACE: Duration = Duration::from_secs(2);

/// The sections of one table, or why they could not be built.
type Sections = Result<Vec<Vec<u8>>, PsiError>;

/// Granularity of the housekeeping in [`MuxSi::next_packet`] (1 ms).
const TICK: Ticks = 27_000;

/// How far ahead of a pending carousel emission the TDT/TOT interval is kept: the carousel
/// interval of TDT/TOT is a multiple of [`TIME_INTERVAL`], so a rebuild always comes first.
const TIME_CAROUSEL_INTERVAL: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------------------
// Spec

/// Whether the multiplex sends a NIT (`nit.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NitMode {
    /// Generate the NIT.
    #[default]
    Generate,
    /// No NIT and no network entry in the PAT.
    Off,
}

/// Which multiplexes the NIT lists (`nit.scope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NitScope {
    /// Every multiplex with the same `network_id`.
    #[default]
    Network,
    /// Only this multiplex.
    SelfOnly,
}

/// Which logical channel descriptor the NIT carries (`nit.lcn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LcnMode {
    /// Tag 0x83 with `private_data_specifier` EACEM.
    #[default]
    Eacem,
    /// Tag 0x83 with `private_data_specifier` NorDig.
    NordigV1,
    /// Tag 0x87 (one channel list) with `private_data_specifier` NorDig.
    NordigV2,
    /// No channel numbers.
    None,
}

/// The NIT settings of a multiplex (`nit`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MuxNitSpec {
    /// Generate or off.
    pub mode: NitMode,
    /// Network-wide or this multiplex only.
    pub scope: NitScope,
    /// Channel number descriptor.
    pub lcn: LcnMode,
    /// The finished delivery system descriptor (cable 0x44, satellite 0x43, terrestrial 0x5A
    /// or the T2 extension) of this multiplex, if any. The config mapping builds it with the
    /// delivery types of `gammity-ts`.
    pub delivery: Option<Descriptor>,
    /// Extra raw descriptors for the transport stream loop (`nit.descriptors[]`).
    pub descriptors: Vec<Descriptor>,
}

/// The TOT of a multiplex (`time.tot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxTot {
    /// ISO 3166-1 alpha-3 country code.
    pub country: [u8; 3],
    /// IANA zone name.
    pub timezone: String,
    /// 6-bit `country_region_id`.
    pub region_id: u8,
}

/// The time tables of a multiplex (`time`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxTimeSpec {
    /// Send a TDT.
    pub tdt: bool,
    /// Send a TOT.
    pub tot: Option<MuxTot>,
}

impl Default for MuxTimeSpec {
    fn default() -> Self {
        Self {
            tdt: true,
            tot: None,
        }
    }
}

/// Repetition intervals (`si`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiIntervals {
    /// PAT.
    pub pat: Duration,
    /// Every PMT.
    pub pmt: Duration,
    /// SDT actual.
    pub sdt: Duration,
    /// NIT actual.
    pub nit: Duration,
}

impl Default for SiIntervals {
    fn default() -> Self {
        Self {
            pat: Duration::from_millis(100),
            pmt: Duration::from_millis(100),
            sdt: Duration::from_millis(500),
            nit: Duration::from_millis(2000),
        }
    }
}

/// The SI-only part of a multiplex spec: everything [`MuxSi`] needs beyond the ids, the
/// bitrate and the services. All of it changes live (MUX-AD-11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxSiSpec {
    /// Default provider name of the services.
    pub provider: Option<String>,
    /// Text encoding of names; text it cannot represent falls back to UTF-8.
    pub charset: Charset,
    /// `network_id` of the NIT.
    pub network_id: u16,
    /// Network name (network name descriptor; left out when empty).
    pub network_name: String,
    /// NIT settings.
    pub nit: MuxNitSpec,
    /// TDT/TOT settings.
    pub time: MuxTimeSpec,
    /// Repetition intervals.
    pub intervals: SiIntervals,
    /// Bitrate budget of the merged EIT in bit/s (`eit.max_kbps`; used by [`MuxEit`]).
    ///
    /// [`MuxEit`]: crate::mux::MuxEit
    pub eit_max_bps: u64,
    /// The operator's own tables (`custom_tables`).
    pub custom_tables: Vec<CustomTableSpec>,
}

impl Default for MuxSiSpec {
    fn default() -> Self {
        Self {
            provider: None,
            charset: Charset::Iso6937,
            network_id: 0,
            network_name: String::new(),
            nit: MuxNitSpec::default(),
            time: MuxTimeSpec::default(),
            intervals: SiIntervals::default(),
            eit_max_bps: DEFAULT_EIT_MAX_BPS,
            custom_tables: Vec::new(),
        }
    }
}

/// Default `eit.max_kbps` in bit/s.
pub const DEFAULT_EIT_MAX_BPS: u64 = 500_000;

// ---------------------------------------------------------------------------------------
// Shared network view

/// One service of a multiplex as the NIT of the network describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkService {
    /// `service_id`.
    pub service_id: u16,
    /// `service_type`.
    pub service_type: u8,
    /// Logical channel number, if the service has one.
    pub lcn: Option<u16>,
    /// `visible_service_flag`.
    pub visible: bool,
}

/// One multiplex as the NIT of its network describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkMux {
    /// Id of the multiplex.
    pub id: String,
    /// `network_id` (the multiplexes of one network share it).
    pub network_id: u16,
    /// `transport_stream_id`.
    pub tsid: u16,
    /// `original_network_id`.
    pub onid: u16,
    /// Delivery system descriptor, if any.
    pub delivery: Option<Descriptor>,
    /// Extra transport stream loop descriptors.
    pub descriptors: Vec<Descriptor>,
    /// The services, in config order.
    pub services: Vec<NetworkService>,
}

/// Snapshot type of [`NetworkDirectory`].
pub type NetworkSnapshot = Arc<Vec<Arc<NetworkMux>>>;

/// The multiplexes that are on air, shared by their [`MuxSi`] instances. Cheap to clone;
/// readers never block.
#[derive(Debug, Clone, Default)]
pub struct NetworkDirectory(Arc<ArcSwap<Vec<Arc<NetworkMux>>>>);

impl NetworkDirectory {
    /// An empty directory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces the entry of `mux.id`. Nothing changes (and no reader sees a new
    /// snapshot) when the entry is the same as the one present.
    pub fn publish(&self, mux: NetworkMux) {
        let mux = Arc::new(mux);
        self.0.rcu(|cur| {
            if cur.iter().any(|m| **m == *mux) {
                return Arc::clone(cur);
            }
            let mut next: Vec<Arc<NetworkMux>> =
                cur.iter().filter(|m| m.id != mux.id).cloned().collect();
            next.push(Arc::clone(&mux));
            Arc::new(next)
        });
    }

    /// Removes the entry of `id` (a multiplex that stopped).
    pub fn remove(&self, id: &str) {
        self.0.rcu(|cur| {
            if cur.iter().all(|m| m.id != id) {
                return Arc::clone(cur);
            }
            Arc::new(cur.iter().filter(|m| m.id != id).cloned().collect())
        });
    }

    /// The current entries.
    #[must_use]
    pub fn snapshot(&self) -> NetworkSnapshot {
        self.0.load_full()
    }
}

/// What the multiplex really sends for the EIT flags of the SDT: `(schedule,
/// present/following)` per `service_id`. The EIT source (6.2e) writes it; services that are
/// not in it follow the input SDT (and are off with `eit = off`). Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct EitFlags(Arc<ArcSwap<BTreeMap<u16, (bool, bool)>>>);

impl EitFlags {
    /// A handle with no flags.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the flags (no-op when unchanged).
    pub fn set(&self, flags: BTreeMap<u16, (bool, bool)>) {
        if **self.0.load() != flags {
            self.0.store(Arc::new(flags));
        }
    }

    fn snapshot(&self) -> Arc<BTreeMap<u16, (bool, bool)>> {
        self.0.load_full()
    }
}

/// Where TDT and TOT take the time from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeSource {
    /// The system clock.
    #[default]
    System,
    /// A fixed point on the mux clock: `unix_secs` at mux time `at`, running at the mux
    /// clock rate (tests, and replay on a fake clock).
    Anchored {
        /// Unix time at `at`.
        unix_secs: i64,
        /// The mux time of the anchor.
        at: Ticks,
    },
}

impl TimeSource {
    fn unix(self, now: Ticks) -> i64 {
        match self {
            Self::System => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0)),
            Self::Anchored { unix_secs, at } => {
                let elapsed = i64::try_from(now.saturating_sub(at) / crate::mux::TICKS_PER_SECOND)
                    .unwrap_or(0);
                unix_secs.saturating_add(elapsed)
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Carry

/// What a restart of the mux task keeps of an SI source: the versions (through the shared
/// [`PsiVersionStore`]) and the continuity counters.
#[derive(Debug, Clone)]
pub struct SiCarry {
    pub(crate) versions: PsiVersionStore,
    pub(crate) ccs: Vec<(u16, u8)>,
}

// ---------------------------------------------------------------------------------------
// The SI source

/// The resolved facts about one service, taken from a [`MuxView`].
#[derive(Debug, Clone)]
struct OwnService {
    service_id: u16,
    name: DvbString,
    provider: DvbString,
    service_type: u8,
    lcn: Option<u16>,
    visible: bool,
    pmt_pid: Option<u16>,
    pmt: Option<Pmt>,
    eit: MuxServiceEit,
    /// The service is scrambled (`free_CA_mode`).
    scrambled: bool,
    /// What the input SDT said: `(schedule, present/following)`.
    input_eit: (bool, bool),
}

/// The multiplex as of the last [`SiSource::update`].
#[derive(Debug, Clone)]
struct Own {
    id: String,
    tsid: u16,
    onid: u16,
    si: MuxSiSpec,
    /// Every configured service.
    all: Vec<OwnService>,
    /// The services that are on the tables: `all` without those still within their grace.
    services: Vec<OwnService>,
    /// Start-up: nothing is published until no service is pending.
    held: bool,
}

impl Own {
    fn network_mux(&self) -> NetworkMux {
        NetworkMux {
            id: self.id.clone(),
            network_id: self.si.network_id,
            tsid: self.tsid,
            onid: self.onid,
            delivery: self.si.nit.delivery.clone(),
            descriptors: self.si.nit.descriptors.clone(),
            services: self
                .services
                .iter()
                .map(|s| NetworkService {
                    service_id: s.service_id,
                    service_type: s.service_type,
                    lcn: s.lcn,
                    visible: s.visible,
                })
                .collect(),
        }
    }
}

/// The SI source of a multiplex. See the module docs.
#[derive(Debug)]
pub struct MuxSi {
    id: String,
    carousel: Carousel,
    versions: PsiVersionStore,
    network: NetworkDirectory,
    network_seen: Option<NetworkSnapshot>,
    eit_flags: EitFlags,
    eit_seen: Option<Arc<BTreeMap<u16, (bool, bool)>>>,
    time_source: TimeSource,
    /// Origin of the mapping from mux ticks to the carousel's clock.
    origin: Option<(Instant, Ticks)>,
    own: Option<Own>,
    /// When each service was first seen in a view (for the grace period).
    first_seen: Vec<(u16, Ticks)>,
    /// A set of tables has been published (the start-up hold is over).
    published: bool,
    /// When the grace of the first pending service ends.
    next_grace: Option<Ticks>,
    /// Services that currently have a PMT in the carousel.
    pmt_services: Vec<u16>,
    batch: TsBatch,
    pending: VecDeque<[u8; TS_PACKET_SIZE]>,
    ccs: Vec<(u16, u8)>,
    next_due: Option<Instant>,
    tick_next: Ticks,
    time_next: Ticks,
    /// The operator's own tables.
    custom: CustomTables,
}

impl MuxSi {
    /// An SI source for the multiplex `id`, with its own network directory and version
    /// store.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        let versions = PsiVersionStore::new();
        Self {
            carousel: Carousel::new().with_version_store(versions.clone(), StreamId::new(&id)),
            id,
            versions,
            network: NetworkDirectory::new(),
            network_seen: None,
            eit_flags: EitFlags::new(),
            eit_seen: None,
            time_source: TimeSource::System,
            origin: None,
            own: None,
            first_seen: Vec::new(),
            published: false,
            next_grace: None,
            pmt_services: Vec::new(),
            batch: TsBatch::new(),
            pending: VecDeque::new(),
            ccs: Vec::new(),
            next_due: None,
            tick_next: 0,
            time_next: 0,
            custom: CustomTables::default(),
        }
    }

    /// Shares `network` with the other multiplexes (for `nit.scope = network`).
    #[must_use]
    pub fn with_network(mut self, network: NetworkDirectory) -> Self {
        self.network = network;
        self
    }

    /// Remembers table versions in `store` (shared across the process) instead of a private
    /// one.
    #[must_use]
    pub fn with_version_store(mut self, store: PsiVersionStore) -> Self {
        self.carousel = Carousel::new().with_version_store(store.clone(), StreamId::new(&self.id));
        self.versions = store;
        self
    }

    /// Takes the EIT flags of the SDT from `flags`.
    #[must_use]
    pub fn with_eit_flags(mut self, flags: EitFlags) -> Self {
        self.eit_flags = flags;
        self
    }

    /// Takes the time for TDT and TOT from `source`.
    #[must_use]
    pub fn with_time_source(mut self, source: TimeSource) -> Self {
        self.time_source = source;
        self
    }

    /// The network directory this source publishes into.
    #[must_use]
    pub fn network(&self) -> &NetworkDirectory {
        &self.network
    }

    /// The current version of a table, if it is being sent.
    #[must_use]
    pub fn version(&self, key: TableKey) -> Option<u8> {
        self.carousel.version(key)
    }

    // -- clock mapping --------------------------------------------------------------------

    fn instant(&mut self, now: Ticks) -> Instant {
        let (base, at) = *self.origin.get_or_insert_with(|| (Instant::now(), now));
        base + duration_from_ticks(now.saturating_sub(at))
    }

    // -- carousel plumbing ----------------------------------------------------------------

    fn set(&mut self, key: TableKey, pid: u16, interval: Duration, sections: Sections, now: Ticks) {
        if self.custom.replaces(key) {
            self.remove(key);
            return;
        }
        let at = self.instant(now);
        let result = sections.map_err(|e| e.to_string()).and_then(|sections| {
            let refs: Vec<&[u8]> = sections.iter().map(Vec::as_slice).collect();
            self.carousel
                .set_sections(key, pid, interval, &refs, at)
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        if let Err(e) = result {
            tracing::warn!(
                mux = %self.id,
                table_id = key.table_id,
                error = %e,
                "cannot carousel SI table"
            );
        }
        self.next_due = self.carousel.next_due();
    }

    fn remove(&mut self, key: TableKey) {
        if self.custom.owns(key) {
            return;
        }
        if self.carousel.remove(key) {
            self.next_due = self.carousel.next_due();
        }
    }

    // -- table builders -------------------------------------------------------------------

    fn build_pat(&mut self, now: Ticks) {
        let Some(own) = self.own.as_ref().filter(|o| !o.held) else {
            return;
        };
        let mut entries = Vec::with_capacity(own.services.len() + 1);
        if own.si.nit.mode == NitMode::Generate {
            entries.push(PatEntry {
                program_number: 0,
                pid: PID_NIT,
            });
        }
        entries.extend(own.services.iter().filter_map(|s| {
            let (pid, _) = s.pmt_pid.zip(s.pmt.as_ref())?;
            Some(PatEntry {
                program_number: s.service_id,
                pid,
            })
        }));
        let sections = Pat::new(own.tsid, 0, entries).to_sections();
        let interval = own.si.intervals.pat;
        self.set(table(TABLE_ID_PAT, 0), PID_PAT, interval, sections, now);
    }

    fn build_pmts(&mut self, now: Ticks) {
        let Some(own) = self.own.as_ref().filter(|o| !o.held) else {
            return;
        };
        let interval = own.si.intervals.pmt;
        let live: Vec<(u16, u16, Sections)> = own
            .services
            .iter()
            .filter_map(|s| {
                let (pid, pmt) = s.pmt_pid.zip(s.pmt.as_ref())?;
                Some((s.service_id, pid, pmt.to_section().map(|s| vec![s])))
            })
            .collect();
        let gone: Vec<u16> = self
            .pmt_services
            .iter()
            .copied()
            .filter(|id| live.iter().all(|(l, _, _)| l != id))
            .collect();
        for id in gone {
            self.remove(table(TABLE_ID_PMT, id));
        }
        self.pmt_services = live.iter().map(|(id, _, _)| *id).collect();
        for (id, pid, sections) in live {
            self.set(table(TABLE_ID_PMT, id), pid, interval, sections, now);
        }
    }

    fn build_sdt(&mut self, now: Ticks) {
        let Some(own) = self.own.as_ref().filter(|o| !o.held) else {
            return;
        };
        let flags = self.eit_flags.snapshot();
        let services: Vec<SdtService> = own
            .services
            .iter()
            .map(|s| {
                let (eit_schedule, eit_present_following) = match (s.eit, flags.get(&s.service_id))
                {
                    (MuxServiceEit::Off, _) => (false, false),
                    (_, Some(&f)) => f,
                    (_, None) => s.input_eit,
                };
                SdtService {
                    service_id: s.service_id,
                    eit_schedule,
                    eit_present_following,
                    running_status: if s.pmt.is_some() { 4 } else { 1 },
                    free_ca_mode: s.scrambled,
                    descriptors: KnownDescriptor::Service(ServiceDescriptor {
                        service_type: s.service_type,
                        provider_name: s.provider.clone(),
                        service_name: s.name.clone(),
                    })
                    .to_descriptor()
                    .into_iter()
                    .collect(),
                }
            })
            .collect();
        let sdt = Sdt {
            actual: true,
            transport_stream_id: own.tsid,
            original_network_id: own.onid,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            services,
        };
        let interval = own.si.intervals.sdt;
        self.set(
            table(TABLE_ID_SDT_ACTUAL, 0),
            PID_SDT,
            interval,
            sdt.to_sections(),
            now,
        );
        self.eit_seen = Some(flags);
    }

    fn build_nit(&mut self, now: Ticks) {
        let Some(own) = self.own.as_ref().filter(|o| !o.held) else {
            return;
        };
        let key = table(TABLE_ID_NIT_ACTUAL, 0);
        if own.si.nit.mode == NitMode::Off {
            self.remove(key);
            return;
        }
        let snapshot = self.network.snapshot();
        let sections = nit_sections(own, &snapshot);
        let interval = own.si.intervals.nit;
        self.set(key, PID_NIT, interval, sections, now);
        self.network_seen = Some(snapshot);
    }

    /// Works out which services are on the tables now and rebuilds PAT, PMTs, SDT and NIT.
    fn rebuild(&mut self, now: Ticks) {
        let Some(own) = &mut self.own else { return };
        let deadline = |id: u16| {
            let first = self
                .first_seen
                .iter()
                .find(|(i, _)| *i == id)
                .map_or(now, |(_, t)| *t);
            first + crate::mux::ticks_from_duration(SERVICE_GRACE)
        };
        let pending: Vec<bool> = own
            .all
            .iter()
            .map(|s| s.pmt.is_none() && now < deadline(s.service_id))
            .collect();
        self.next_grace = own
            .all
            .iter()
            .zip(&pending)
            .filter(|(_, p)| **p)
            .map(|(s, _)| deadline(s.service_id))
            .min();
        own.held = !self.published && pending.contains(&true);
        own.services = own
            .all
            .iter()
            .zip(&pending)
            .filter(|(_, p)| !**p)
            .map(|(s, _)| s.clone())
            .collect();
        if own.held {
            return;
        }
        self.published = true;
        let mux = own.network_mux();
        self.network.publish(mux);
        self.build_pat(now);
        self.build_pmts(now);
        self.build_sdt(now);
        self.build_nit(now);
        self.apply_custom(now);
    }

    /// Puts the custom tables into the carousel (or holds them back), after the generated
    /// tables or the PIDs of the services changed.
    fn apply_custom(&mut self, now: Ticks) {
        let Some(own) = self.own.as_ref().filter(|o| !o.held) else {
            return;
        };
        if self.custom.is_empty() {
            return;
        }
        let busy: Vec<u16> = own
            .all
            .iter()
            .flat_map(|s| {
                s.pmt_pid
                    .into_iter()
                    .chain(s.pmt.iter().flat_map(|p| p.streams.iter().map(|st| st.pid)))
            })
            .collect();
        let at = self.instant(now);
        self.custom.apply(&mut self.carousel, &busy, at);
        self.next_due = self.carousel.next_due();
    }

    fn build_time(&mut self, now: Ticks) {
        let Some(own) = &self.own else { return };
        let (tdt, tot) = (own.si.time.tdt, own.si.time.tot.clone());
        let unix = self.time_source.unix(now);
        let Some(utc) = UtcTime::from_unix(unix) else {
            tracing::warn!(mux = %self.id, unix, "system time is outside the DVB time range");
            return;
        };
        let tdt_key = table(TABLE_ID_TDT, 0);
        if tdt {
            let section = Tdt { utc }.to_section();
            self.set(
                tdt_key,
                PID_TDT,
                TIME_CAROUSEL_INTERVAL,
                Ok(vec![section]),
                now,
            );
        } else {
            self.remove(tdt_key);
        }
        let tot_key = table(TABLE_ID_TOT, 0);
        match tot.and_then(|t| local_time_offset(&t, unix, utc, &self.id)) {
            Some(entry) => {
                let sections = KnownDescriptor::LocalTimeOffset(vec![entry])
                    .to_descriptor()
                    .and_then(|d| {
                        Tot {
                            utc,
                            descriptors: vec![d],
                        }
                        .to_section()
                    })
                    .map(|s| vec![s]);
                self.set(tot_key, PID_TDT, TIME_CAROUSEL_INTERVAL, sections, now);
            }
            None => self.remove(tot_key),
        }
        self.time_next = now + crate::mux::ticks_from_duration(TIME_INTERVAL);
        self.apply_custom(now);
    }

    // -- housekeeping ---------------------------------------------------------------------

    fn tick(&mut self, now: Ticks) {
        if now < self.tick_next || self.own.is_none() {
            return;
        }
        self.tick_next = now + TICK;
        if self.next_grace.is_some_and(|g| now >= g) {
            self.rebuild(now);
        }
        let snapshot = self.network.snapshot();
        if self
            .network_seen
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, &snapshot))
        {
            self.build_nit(now);
        }
        let flags = self.eit_flags.snapshot();
        if self
            .eit_seen
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, &flags))
        {
            self.build_sdt(now);
        }
        if now >= self.time_next {
            self.build_time(now);
        }
        if self
            .custom
            .next_due()
            .is_some_and(|due| self.instant(now) >= due)
        {
            let at = self.instant(now);
            self.custom.tick(&mut self.carousel, at);
            self.next_due = self.carousel.next_due();
        }
    }

    fn fill_pending(&mut self, now: Ticks) {
        let Some(due) = self.next_due else { return };
        let at = self.instant(now);
        if at < due {
            return;
        }
        self.carousel.emit_due(at, &mut self.batch);
        self.pending.extend(self.batch.iter().copied());
        self.batch.clear();
        self.next_due = self.carousel.next_due();
    }

    fn stamp_cc(&mut self, packet: &mut [u8; TS_PACKET_SIZE]) {
        let pid = u16::from_be_bytes([packet[1] & 0x1F, packet[2]]);
        let cc = match self.ccs.iter_mut().find(|(p, _)| *p == pid) {
            Some((_, cc)) => cc,
            None => {
                self.ccs.push((pid, 0));
                match self.ccs.last_mut() {
                    Some((_, cc)) => cc,
                    None => return,
                }
            }
        };
        packet[3] = (packet[3] & 0xF0) | *cc;
        *cc = (*cc + 1) & 0x0F;
    }
}

fn table(table_id: u8, extension: u16) -> TableKey {
    TableKey {
        table_id,
        extension,
    }
}

/// Encodes a name in `charset`, or in UTF-8 when the charset cannot represent it.
fn encode_text(text: &str, charset: Charset, budget: usize) -> DvbString {
    let first = DvbString(encode_bounded(text, charset, budget).0);
    if first.decode() == text {
        return first;
    }
    DvbString(encode_bounded(text, Charset::Utf8, budget).0)
}

/// Service type derived from the components when nothing else names one.
fn derived_service_type(pmt: Option<&Pmt>) -> u8 {
    let Some(pmt) = pmt else { return 0x01 };
    let kinds: Vec<StreamKind> = pmt.streams.iter().map(PmtStream::kind).collect();
    if kinds.contains(&StreamKind::Video) {
        0x01
    } else if kinds.contains(&StreamKind::Audio) {
        0x02
    } else {
        0x0C
    }
}

/// Resolves the SDT facts of one service (names, type, EIT hints) from the view.
fn resolve_service(view: &MuxView<'_>, s: &ServiceView<'_>) -> OwnService {
    let si = &view.spec.si;
    let desc = s.input_service.and_then(|i| i.descriptor.as_ref());
    let service_type = s
        .spec
        .service_type
        .or(desc.map(|d| d.service_type))
        .unwrap_or_else(|| derived_service_type(s.pmt));
    // service_type + two length bytes; provider and name share the rest.
    let budget = 255 - 3;
    let provider = match (&s.spec.provider, &si.provider, desc) {
        (Some(p), _, _) | (None, Some(p), _) => encode_text(p, si.charset, budget / 2),
        (None, None, Some(d)) => d.provider_name.clone(),
        (None, None, None) => DvbString::default(),
    };
    let left = budget.saturating_sub(provider.as_bytes().len());
    let name = match (&s.spec.name, desc) {
        (Some(n), _) => encode_text(n, si.charset, left),
        (None, Some(d)) if d.service_name.as_bytes().len() <= left => d.service_name.clone(),
        _ => encode_text(&s.spec.stream, si.charset, left),
    };
    OwnService {
        service_id: s.spec.service_id,
        name,
        provider,
        service_type,
        lcn: s.spec.lcn,
        visible: s.spec.visible,
        pmt_pid: s.pmt_pid,
        pmt: s.pmt.cloned(),
        eit: s.spec.eit,
        scrambled: s.spec.scramble.is_some(),
        input_eit: s.input_service.map_or((false, false), |i| {
            (i.eit_schedule, i.eit_present_following)
        }),
    }
}

/// The NIT sections of `own`: the multiplexes of the network (or only `own`), by
/// `(original_network_id, transport_stream_id)`.
fn nit_sections(own: &Own, directory: &[Arc<NetworkMux>]) -> Result<Vec<Vec<u8>>, PsiError> {
    let me = own.network_mux();
    let mut muxes: Vec<NetworkMux> = Vec::new();
    if own.si.nit.scope == NitScope::Network {
        muxes.extend(
            directory
                .iter()
                .filter(|m| m.network_id == me.network_id && m.id != me.id)
                .map(|m| (**m).clone()),
        );
    }
    muxes.push(me);
    muxes.sort_by_key(|m| (m.onid, m.tsid));
    let country = own
        .si
        .time
        .tot
        .as_ref()
        .map_or(FALLBACK_COUNTRY, |t| t.country);
    let network_descriptors = if own.si.network_name.is_empty() {
        Vec::new()
    } else {
        let name = encode_text(&own.si.network_name, own.si.charset, 255);
        vec![KnownDescriptor::NetworkName(name).to_descriptor()?]
    };
    let transport_streams = muxes
        .iter()
        .map(|m| transport_stream(own, m, country))
        .collect::<Result<Vec<_>, _>>()?;
    Nit {
        actual: true,
        network_id: own.si.network_id,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        network_descriptors,
        transport_streams,
    }
    .to_sections()
}

/// The transport stream loop entry of `m`: delivery system, service list, channel numbers
/// in the layout of `own`, then the raw extras.
fn transport_stream(
    own: &Own,
    m: &NetworkMux,
    country: [u8; 3],
) -> Result<NitTransportStream, PsiError> {
    let mut descriptors = Vec::new();
    descriptors.extend(m.delivery.iter().cloned());
    let list: Vec<ServiceListEntry> = m
        .services
        .iter()
        .map(|s| ServiceListEntry {
            service_id: s.service_id,
            service_type: s.service_type,
        })
        .collect();
    descriptors.extend(service_list_descriptors(&list)?);
    let channels: Vec<LcnEntry> = m
        .services
        .iter()
        .filter_map(|s| {
            Some(LcnEntry {
                service_id: s.service_id,
                visible: s.visible,
                lcn: s.lcn?,
            })
        })
        .collect();
    let lcn = match own.si.nit.lcn {
        LcnMode::Eacem => lcn_descriptors(LcnLayout::Eacem, &channels),
        LcnMode::NordigV1 => lcn_descriptors(LcnLayout::NordigV1, &channels),
        LcnMode::NordigV2 => {
            let name = encode_text(&own.si.network_name, own.si.charset, 32);
            lcn_v2_descriptors(1, &name, country, &channels)
        }
        LcnMode::None => Ok(Vec::new()),
    };
    match lcn {
        Ok(d) => descriptors.extend(d),
        Err(e) => tracing::warn!(
            mux = %m.id,
            error = %e,
            "channel numbers do not fit the NIT layout; left out"
        ),
    }
    descriptors.extend(m.descriptors.iter().cloned());
    Ok(NitTransportStream {
        transport_stream_id: m.tsid,
        original_network_id: m.onid,
        descriptors,
    })
}

/// The local time offset entry of `tot` at `unix`, see [`local_time_offset_entry`].
fn local_time_offset(
    tot: &MuxTot,
    unix: i64,
    utc: UtcTime,
    mux: &str,
) -> Option<LocalTimeOffsetEntry> {
    let spec = TotSpec {
        country: tot.country,
        region_id: tot.region_id,
        offset: TotOffset::Zone(tot.timezone.clone()),
    };
    local_time_offset_entry(&spec, unix, utc, mux)
}

impl SiSource for MuxSi {
    fn update(&mut self, view: &MuxView<'_>, now: Ticks) {
        let spec = view.spec;
        let all: Vec<OwnService> = view
            .services
            .iter()
            .map(|s| resolve_service(view, s))
            .collect();
        self.first_seen
            .retain(|(id, _)| all.iter().any(|s| s.service_id == *id));
        for s in &all {
            if self.first_seen.iter().all(|(id, _)| *id != s.service_id) {
                self.first_seen.push((s.service_id, now));
            }
        }
        let time_changed = self.own.as_ref().is_none_or(|o| o.si.time != spec.si.time);
        if self
            .own
            .as_ref()
            .is_none_or(|o| o.si.custom_tables != spec.si.custom_tables)
        {
            self.custom.clear(&mut self.carousel);
            self.custom = CustomTables::new(spec.id.clone(), spec.si.custom_tables.clone());
        }
        self.own = Some(Own {
            id: spec.id.clone(),
            tsid: spec.tsid,
            onid: spec.onid,
            si: spec.si.clone(),
            all,
            services: Vec::new(),
            held: true,
        });
        self.rebuild(now);
        if time_changed {
            self.build_time(now);
        }
    }

    fn next_packet(&mut self, now: Ticks, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        self.tick(now);
        if self.pending.is_empty() {
            self.fill_pending(now);
        }
        let Some(mut p) = self.pending.pop_front() else {
            return false;
        };
        self.stamp_cc(&mut p);
        *packet = p;
        true
    }

    fn suspend(&self) -> Option<SiCarry> {
        Some(SiCarry {
            versions: self.versions.clone(),
            ccs: self.ccs.clone(),
        })
    }

    fn resume(&mut self, carry: &SiCarry) {
        self.carousel =
            Carousel::new().with_version_store(carry.versions.clone(), StreamId::new(&self.id));
        self.custom = CustomTables::default();
        self.versions = carry.versions.clone();
        self.ccs.clone_from(&carry.ccs);
    }
}
