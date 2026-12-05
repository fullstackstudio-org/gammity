//! PSI/SI carousel: pre-packetized tables inserted into the stream at their interval.
//!
//! [`Carousel`] is table-agnostic: an entry is a set of complete sections on one PID. PAT and
//! PMT (task 1.4) are two entries; SDT, EIT and TDT (phases 2 and 4) are just more entries set
//! by their own producers through [`Carousel::set_sections`] or [`Carousel::set_table`]. A
//! table can be split into parts with their own interval (the EIT schedule of the next day is
//! repeated more often than later days); all parts carry the table's one version number.
//!
//! Versioning: for long-form sections the carousel owns `version_number`. It hashes the
//! sections with the version bits masked out and the CRC left out; only when that content
//! changes does the version move on (mod 32), after which the version byte and CRC are
//! patched and the entry is re-packetized. With a [`PsiVersionStore`] the last version and
//! content hash per stream and table survive a restart of the stream task, so a receiver never
//! sees the version jump back after a hot reload. Short sections (TDT) have no version and are
//! sent as given.
//!
//! Continuity counters are kept per PID, so several tables on one PID (EIT present/following
//! and schedule on 0x12) form one continuous packet sequence.
//!
//! Timing: the carousel runs inside the stage chain. With steady input it inserts due tables
//! while processing input chunks; when input is slow or stalled the stream task runs the stage
//! chain on a timer instead (see [`PacketStage::next_wakeup`] and the stream task), at most
//! 20 ms after the table was due. A part is due when `now >= next_due`; after sending,
//! `next_due` advances by the interval (keeping the phase), or restarts from `now` when it
//! fell more than an interval behind. A changed table is sent at the next opportunity; the
//! parts of a table with several parts start spread over their interval.
//!
//! Hot path: emitting rewrites the continuity counters of the stored packets in place and
//! copies them into the batch; no allocation. Allocation happens only when a table changes.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gammity_ts::descriptor::KnownDescriptor;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::{
    PID_EIT, PID_SDT, PID_TDT, TABLE_ID_PAT, TABLE_ID_PMT, TABLE_ID_TDT, TABLE_ID_TOT,
};
use gammity_ts::{SectionPacketizer, Tdt, Tot, UtcTime, crc32_mpeg2};
use tokio::time::Instant;

use crate::batch::TsBatch;
use crate::stream::stages::custom::CustomTables;
use crate::stream::stages::eit_feed::{EitFeed, LiveEit};
use crate::stream::stages::psi_builder::{LiveService, ServiceSpec, build_sdt, sdt_ready};
use crate::stream::stages::{
    EitPolicy, ProcessingSpec, ProgramPlan, PsiMode, TDT_INTERVAL, TdtPolicy, plan,
};
use crate::stream::{PacketStage, StageCtx, StreamId};
use crate::time_offset::{TotSpec, local_time_offset_entry};

/// Identity of one table in the carousel (`table_id` plus `table_id_extension`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TableKey {
    /// `table_id`.
    pub table_id: u8,
    /// `table_id_extension` (tsid for PAT, program number for PMT, service id for EIT, ...).
    pub extension: u16,
}

/// Errors when setting carousel content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CarouselError {
    /// The PID is out of range.
    #[error("invalid PID {0:#06x}")]
    InvalidPid(u16),
    /// A section is shorter than its header or its length field disagrees.
    #[error("malformed section")]
    MalformedSection,
    /// No sections were given.
    #[error("no sections")]
    Empty,
}

/// Version number and content hash of a table, as remembered across stream restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VersionState {
    version: u8,
    content: u32,
}

/// Process-wide memory of PSI versions per stream and table. Cheap to clone. Only touched
/// when a table changes, never on the packet path.
#[derive(Debug, Clone, Default)]
pub struct PsiVersionStore(Arc<Mutex<HashMap<(StreamId, TableKey), VersionState>>>);

impl PsiVersionStore {
    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, stream: &StreamId, key: TableKey) -> Option<VersionState> {
        let map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(&(stream.clone(), key)).copied()
    }

    fn put(&self, stream: &StreamId, key: TableKey, state: VersionState) {
        let mut map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert((stream.clone(), key), state);
    }

    /// The last version used for `key` of `stream`.
    pub fn version(&self, stream: &StreamId, key: TableKey) -> Option<u8> {
        self.get(stream, key).map(|s| s.version)
    }

    /// The last version of a table of `stream` whose key matches `pred`.
    fn version_where(&self, stream: &StreamId, pred: impl Fn(TableKey) -> bool) -> Option<u8> {
        let map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.iter()
            .find(|((id, key), _)| id == stream && pred(*key))
            .map(|(_, state)| state.version)
    }
}

/// Sections of one table that share a repetition interval, as given to
/// [`Carousel::set_table`].
#[derive(Debug, Clone, Copy)]
pub struct TablePart<'a> {
    /// Repetition interval of these sections.
    pub interval: Duration,
    /// Complete sections (CRC included).
    pub sections: &'a [&'a [u8]],
}

/// One emission group of a table.
struct Part {
    interval: Duration,
    next_due: Instant,
    /// Packetized sections; continuity counters are rewritten on every emission.
    packets: Vec<u8>,
    /// Number of sections in the group (the layout of the table).
    sections: usize,
}

/// One table in the carousel.
struct Entry {
    key: TableKey,
    pid: u16,
    parts: Vec<Part>,
    state: VersionState,
}

impl Entry {
    fn next_due(&self) -> Option<Instant> {
        self.parts.iter().map(|p| p.next_due).min()
    }
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let packets: usize = self.parts.iter().map(|p| p.packets.len()).sum();
        f.debug_struct("Entry")
            .field("key", &self.key)
            .field("pid", &self.pid)
            .field("parts", &self.parts.len())
            .field("packets", &(packets / TS_PACKET_SIZE))
            .field("version", &self.state.version)
            .finish_non_exhaustive()
    }
}

/// Table-agnostic carousel. See the module docs.
#[derive(Debug, Default)]
pub struct Carousel {
    entries: Vec<Entry>,
    versions: Option<(PsiVersionStore, StreamId)>,
    /// Versions to continue from for tables that have no history of their own (a custom
    /// table that takes the place of a generated one), see [`Carousel::seed_version`].
    seeds: Vec<(TableKey, u8)>,
    /// Next continuity counter per PID.
    ccs: Vec<(u16, u8)>,
}

/// True for a long-form section (`section_syntax_indicator = 1`).
fn is_long(section: &[u8]) -> bool {
    section.get(1).is_some_and(|b| b & 0x80 != 0)
}

/// Hash of the sections with the version bits masked and the CRC excluded.
fn content_hash<'a>(sections: impl Iterator<Item = &'a [u8]>) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for s in sections {
        if is_long(s) && s.len() >= 12 {
            let body = &s[..s.len() - 4];
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, &body[..5]);
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, &[body[5] & 0xC1]);
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, &body[6..]);
        } else {
            // The TOT is a short section with a CRC; hashing its own CRC would make every TOT
            // hash alike (the CRC of data plus its CRC is constant).
            let body = match s.split_last_chunk::<4>() {
                Some((body, _)) if s.first() == Some(&TABLE_ID_TOT) => body,
                _ => s,
            };
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, body);
        }
        // Separator, so section boundaries count.
        crc = gammity_ts::crc::crc32_mpeg2_update(crc, &(s.len() as u32).to_be_bytes());
    }
    crc
}

/// Sets `version` in a long section and recomputes its CRC.
fn patch_version(section: &mut [u8], version: u8) {
    if !is_long(section) || section.len() < 12 {
        return;
    }
    section[5] = (section[5] & 0xC1) | ((version & 0x1F) << 1);
    let end = section.len() - 4;
    let crc = crc32_mpeg2(&section[..end]);
    section[end..].copy_from_slice(&crc.to_be_bytes());
}

fn check_section(s: &[u8]) -> Result<(), CarouselError> {
    let len = gammity_ts::section::section_length(s).ok_or(CarouselError::MalformedSection)?;
    if s.len() != 3 + len || (is_long(s) && s.len() < 12) {
        return Err(CarouselError::MalformedSection);
    }
    Ok(())
}

/// Packetizes the parts of a table with `version`. Part `i` of `n` is first due at
/// `now + interval * i / n`, so a table with many parts spreads over its interval instead of
/// leaving in one burst.
fn build_parts(
    packetizer: &SectionPacketizer,
    parts: &[TablePart<'_>],
    version: u8,
    now: Instant,
) -> Vec<Part> {
    let n = u32::try_from(parts.len()).unwrap_or(u32::MAX).max(1);
    let mut owned = Vec::new();
    parts
        .iter()
        .zip(0u32..)
        .map(|(part, i)| {
            let mut packets = Vec::new();
            for s in part.sections {
                owned.clear();
                owned.extend_from_slice(s);
                patch_version(&mut owned, version);
                packetizer.packetize(&owned, 0, &mut packets);
            }
            Part {
                interval: part.interval,
                next_due: now + part.interval * i / n,
                packets,
                sections: part.sections.len(),
            }
        })
        .collect()
}

impl Carousel {
    /// Creates an empty carousel.
    pub fn new() -> Self {
        Self::default()
    }

    /// Remembers versions in `store` under `stream`.
    #[must_use]
    pub fn with_version_store(mut self, store: PsiVersionStore, stream: StreamId) -> Self {
        self.versions = Some((store, stream));
        self
    }

    /// Sets (or replaces) the content of a table that is sent as a whole at `interval`, and
    /// returns its version. See [`Carousel::set_table`].
    pub fn set_sections(
        &mut self,
        key: TableKey,
        pid: u16,
        interval: Duration,
        sections: &[&[u8]],
        now: Instant,
    ) -> Result<u8, CarouselError> {
        self.set_table(key, pid, &[TablePart { interval, sections }], now)
    }

    /// Sets (or replaces) the content of a table and returns its version.
    ///
    /// The sections of all `parts` together are the table; every part repeats at its own
    /// interval, and all of them carry the same version. Sections are complete (CRC
    /// included; for long sections the version and CRC are overwritten). When the content
    /// (ignoring version and CRC) and the PID are unchanged, the version stays: with the same
    /// split into parts only the intervals are updated, with another split the table is
    /// re-packetized under its current version. A new or changed table is due immediately.
    pub fn set_table(
        &mut self,
        key: TableKey,
        pid: u16,
        parts: &[TablePart<'_>],
        now: Instant,
    ) -> Result<u8, CarouselError> {
        let packetizer = SectionPacketizer::new(pid).map_err(|_| CarouselError::InvalidPid(pid))?;
        if parts.iter().all(|p| p.sections.is_empty()) {
            return Err(CarouselError::Empty);
        }
        for s in parts.iter().flat_map(|p| p.sections) {
            check_section(s)?;
        }
        let content = content_hash(parts.iter().flat_map(|p| p.sections.iter().copied()));
        let idx = self.entries.iter().position(|e| e.key == key);
        let previous = match idx.and_then(|i| self.entries.get(i)) {
            Some(e) => Some(e.state),
            None => self
                .versions
                .as_ref()
                .and_then(|(s, id)| s.get(id, key))
                .or_else(|| {
                    // Content 0 never matches a real hash in practice: the next version is
                    // the seed plus one.
                    self.seeds
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, version)| VersionState {
                            version: *version,
                            content: 0,
                        })
                }),
        };
        if let Some(e) = idx.and_then(|i| self.entries.get_mut(i))
            && e.state.content == content
            && e.pid == pid
        {
            let same_layout = e.parts.len() == parts.len()
                && e.parts
                    .iter()
                    .zip(parts)
                    .all(|(a, b)| a.sections == b.sections.len());
            if same_layout {
                for (a, b) in e.parts.iter_mut().zip(parts) {
                    a.interval = b.interval;
                    // A shorter interval applies from now on.
                    a.next_due = a.next_due.min(now + b.interval);
                }
            } else {
                e.parts = build_parts(&packetizer, parts, e.state.version, now);
            }
            return Ok(e.state.version);
        }
        let version = match previous {
            Some(p) if p.content == content => p.version,
            Some(p) => (p.version + 1) & 0x1F,
            None => 0,
        };
        let state = VersionState { version, content };
        let built = build_parts(&packetizer, parts, version, now);
        if let Some((store, id)) = &self.versions {
            store.put(id, key, state);
        }
        match idx.and_then(|i| self.entries.get_mut(i)) {
            Some(e) => {
                e.pid = pid;
                e.parts = built;
                e.state = state;
            }
            None => self.entries.push(Entry {
                key,
                pid,
                parts: built,
                state,
            }),
        }
        Ok(version)
    }

    /// The version a table whose key matches `pred` has: the one being sent, else the last
    /// one remembered in the version store.
    pub fn version_where(&self, pred: impl Fn(TableKey) -> bool) -> Option<u8> {
        self.entries
            .iter()
            .find(|e| pred(e.key))
            .map(|e| e.state.version)
            .or_else(|| {
                self.versions
                    .as_ref()
                    .and_then(|(store, id)| store.version_where(id, &pred))
            })
    }

    /// Lets `key`, when it has no history of its own, continue after `version`: its first
    /// content goes out as `version + 1`. A table that takes the place of another one (same
    /// identity, other key) uses this, so receivers see a new version and read it.
    pub fn seed_version(&mut self, key: TableKey, version: u8) {
        self.seeds.retain(|(k, _)| *k != key);
        self.seeds.push((key, version));
    }

    /// Makes every part of `key` due at `now`, also when its content did not change since the
    /// last emission (which leaves the schedule alone). A table whose content is rewritten
    /// on a clock of its own, such as a custom TDT or TOT, uses this to repeat at that clock.
    pub fn make_due(&mut self, key: TableKey, now: Instant) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.key == key) {
            for part in &mut e.parts {
                part.next_due = part.next_due.min(now);
            }
        }
    }

    /// Removes a table. Returns false when it was not present.
    pub fn remove(&mut self, key: TableKey) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.key != key);
        before != self.entries.len()
    }

    /// The current version of a table.
    pub fn version(&self, key: TableKey) -> Option<u8> {
        self.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| e.state.version)
    }

    /// The keys of all tables, in entry order.
    pub fn keys(&self) -> impl Iterator<Item = TableKey> + '_ {
        self.entries.iter().map(|e| e.key)
    }

    /// Number of tables.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the carousel holds no tables.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// When the next table is due, if the carousel holds any.
    pub fn next_due(&self) -> Option<Instant> {
        self.entries.iter().filter_map(Entry::next_due).min()
    }

    /// Inserts the packets of every due table part at the front of the batch window, in entry
    /// order, and schedules the next emission.
    pub fn emit_due(&mut self, now: Instant, batch: &mut TsBatch) {
        let Self { entries, ccs, .. } = self;
        let mut at = 0usize;
        for e in entries.iter_mut() {
            for part in &mut e.parts {
                if now < part.next_due {
                    continue;
                }
                let slot = match ccs.iter().position(|(pid, _)| *pid == e.pid) {
                    Some(i) => i,
                    None => {
                        ccs.push((e.pid, 0));
                        ccs.len() - 1
                    }
                };
                let Some((_, cc)) = ccs.get_mut(slot) else {
                    continue;
                };
                for p in part.packets.as_chunks_mut::<TS_PACKET_SIZE>().0 {
                    p[3] = (p[3] & 0xF0) | *cc;
                    *cc = (*cc + 1) & 0x0F;
                }
                if batch.insert_packets(at, &part.packets).is_ok() {
                    at += part.packets.len() / TS_PACKET_SIZE;
                }
                let mut next = part.next_due + part.interval;
                if next <= now {
                    next = now + part.interval;
                }
                part.next_due = next;
            }
        }
    }
}

/// How long the SDT waits for the input SDT before it is sent with the fallback name, when
/// the config does not name the service. Avoids a version change right after the start.
pub const SDT_INPUT_GRACE: Duration = Duration::from_secs(2);

/// The regenerated tables of [`PsiCarousel`].
#[derive(Debug, Clone, Copy)]
enum Slot {
    Pat,
    Pmt,
    Sdt,
}

/// The outgoing ids of the service, as written into the SDT and the generated EIT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ServiceIds {
    service_id: u16,
    transport_stream_id: u16,
    original_network_id: u16,
}

/// Writes the outgoing ids into a copy of an EIT section (the CRC is recomputed when the
/// carousel patches the version).
fn patch_eit_ids(section: &[u8], ids: ServiceIds) -> Vec<u8> {
    let mut s = section.to_vec();
    if is_long(&s) && s.len() >= 18 {
        s[3..5].copy_from_slice(&ids.service_id.to_be_bytes());
        s[8..10].copy_from_slice(&ids.transport_stream_id.to_be_bytes());
        s[10..12].copy_from_slice(&ids.original_network_id.to_be_bytes());
    }
    s
}

/// The TOT section for `spec` at `unix` (UTC `utc`): one local time offset descriptor. `None`
/// when the zone is unknown or the section cannot be built.
#[must_use]
pub fn tot_section(spec: &TotSpec, unix: i64, utc: UtcTime, who: &str) -> Option<Vec<u8>> {
    let entry = local_time_offset_entry(spec, unix, utc, who)?;
    let descriptor = KnownDescriptor::LocalTimeOffset(vec![entry])
        .to_descriptor()
        .ok()?;
    Tot {
        utc,
        descriptors: vec![descriptor],
    }
    .to_section()
    .ok()
}

/// The `psi_carousel` stage: regenerated PAT, PMT and SDT of the plan, a generated TDT and the
/// generated EIT (regenerate mode).
///
/// The SDT follows the plan (output ids, what the input SDT says about the service) and the
/// [`LiveService`] settings. A change of those settings only rebuilds the SDT, so a hot reload
/// that renames the service moves the SDT version and nothing else.
///
/// With [`EitPolicy::Generate`] and a [`LiveEit`] handle, the EIT tables of the current
/// [`EitFeed`] are carouselled on PID 0x12 with the ids of the SDT (they are sent once the SDT
/// is, so they never carry an `original_network_id` that changes a moment later). A new feed
/// only touches the tables whose content changed; tables that disappear from the feed stop.
/// The SDT's EIT flags follow the feed.
#[derive(Debug)]
pub struct PsiCarousel {
    spec: Arc<ProcessingSpec>,
    carousel: Carousel,
    generation: u64,
    pat_key: Option<TableKey>,
    pmt_key: Option<TableKey>,
    sdt_key: Option<TableKey>,
    service: LiveService,
    service_seen: Option<Arc<ServiceSpec>>,
    /// The SDT must be rebuilt.
    sdt_dirty: bool,
    /// When the first output PSI was available (start of the SDT grace period).
    output_since: Option<Instant>,
    tdt_next: Option<Instant>,
    eit: Option<LiveEit>,
    eit_seen: Option<Arc<EitFeed>>,
    /// The generated EIT must be put into the carousel again.
    eit_dirty: bool,
    /// Ids of the SDT last built; the generated EIT uses them.
    sdt_ids: Option<ServiceIds>,
    /// Keys of the generated EIT tables in the carousel.
    eit_keys: Vec<TableKey>,
    /// The operator's own tables (`processing.psi.custom_tables`).
    custom: CustomTables,
    /// The generated tables or the output PIDs changed: the custom tables are applied again.
    custom_dirty: bool,
}

impl PsiCarousel {
    /// Creates the stage.
    pub fn new(spec: Arc<ProcessingSpec>) -> Self {
        let custom = CustomTables::new("stream", spec.custom_tables.clone());
        Self {
            spec,
            carousel: Carousel::new(),
            generation: 0,
            pat_key: None,
            pmt_key: None,
            sdt_key: None,
            service: LiveService::default(),
            service_seen: None,
            sdt_dirty: false,
            output_since: None,
            tdt_next: None,
            eit: None,
            eit_seen: None,
            eit_dirty: false,
            sdt_ids: None,
            eit_keys: Vec::new(),
            custom,
            custom_dirty: true,
        }
    }

    /// Remembers versions in `store` under `stream`.
    #[must_use]
    pub fn with_version_store(mut self, store: PsiVersionStore, stream: StreamId) -> Self {
        self.custom = CustomTables::new(stream.as_str(), self.spec.custom_tables.clone());
        self.carousel = self.carousel.with_version_store(store, stream);
        self
    }

    /// Takes the SDT service settings from `service`.
    #[must_use]
    pub fn with_service(mut self, service: LiveService) -> Self {
        self.service = service;
        self
    }

    /// Takes the generated EIT from `eit` (used with [`EitPolicy::Generate`]).
    #[must_use]
    pub fn with_eit(mut self, eit: LiveEit) -> Self {
        self.eit = Some(eit);
        self
    }

    /// The underlying carousel (to add more tables).
    pub fn carousel_mut(&mut self) -> &mut Carousel {
        &mut self.carousel
    }

    /// The underlying carousel.
    pub fn carousel(&self) -> &Carousel {
        &self.carousel
    }

    /// The live EIT handle, when this stage generates EIT.
    fn generated_eit(&self) -> Option<&LiveEit> {
        self.eit
            .as_ref()
            .filter(|_| self.spec.tables.eit == EitPolicy::Generate)
    }

    fn update(&mut self, ctx: &StageCtx) {
        let Some(plan) = plan(ctx) else { return };
        if self
            .service_seen
            .as_ref()
            .is_none_or(|seen| !self.service.is_current(seen))
        {
            self.service_seen = Some(self.service.get());
            self.sdt_dirty = true;
        }
        if let Some(live) = self.generated_eit()
            && self
                .eit_seen
                .as_ref()
                .is_none_or(|seen| !live.is_current(seen))
        {
            let feed = live.get();
            let flags = |f: &EitFeed| (f.present_following, f.schedule);
            if self.eit_seen.as_deref().map(flags) != Some(flags(&feed)) {
                self.sdt_dirty = true;
            }
            self.eit_seen = Some(feed);
            self.eit_dirty = true;
        }
        if plan.generation != self.generation {
            self.generation = plan.generation;
            self.sdt_dirty = true;
            self.custom_dirty = true;
            self.update_pat_pmt(plan, ctx.now);
        }
        if plan.mode != PsiMode::Regenerate {
            return;
        }
        let Some(out) = plan.output.as_ref() else {
            return;
        };
        let since = *self.output_since.get_or_insert(ctx.now);
        if self.sdt_dirty {
            let live = self.service_seen.clone().unwrap_or_default();
            let input = plan.input_service.as_ref();
            if sdt_ready(&live, input) || ctx.now >= since + SDT_INPUT_GRACE {
                self.sdt_dirty = false;
                let eit = self.generated_eit().and(self.eit_seen.as_deref());
                let sdt = build_sdt(&self.spec, &live, input, out, eit);
                let ids = ServiceIds {
                    service_id: out.pmt.program_number,
                    transport_stream_id: sdt.transport_stream_id,
                    original_network_id: sdt.original_network_id,
                };
                if self.sdt_ids != Some(ids) {
                    self.sdt_ids = Some(ids);
                    self.eit_dirty = true;
                }
                let interval = self.spec.sdt_interval;
                let key = TableKey {
                    table_id: sdt.table_id(),
                    extension: sdt.transport_stream_id,
                };
                self.set_table(Slot::Sdt, key, PID_SDT, interval, sdt.to_section(), ctx.now);
            }
        }
        if self.eit_dirty
            && let Some(ids) = self.sdt_ids
            && let Some(feed) = self.eit_seen.clone()
        {
            self.eit_dirty = false;
            self.apply_eit(&feed, ids, ctx.now);
        }
        if self.spec.tables.tdt == TdtPolicy::Generate && self.tdt_next.is_none_or(|t| ctx.now >= t)
        {
            self.tdt_next = Some(ctx.now + TDT_INTERVAL);
            let unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
            if let Some(utc) = UtcTime::from_unix(unix) {
                let key = TableKey {
                    table_id: TABLE_ID_TDT,
                    extension: 0,
                };
                let section = Tdt { utc }.to_section();
                if self.custom.replaces(key) {
                    self.leave_out(key);
                } else if let Err(e) =
                    self.carousel
                        .set_sections(key, PID_TDT, TDT_INTERVAL, &[&section], ctx.now)
                {
                    tracing::warn!(error = %e, "cannot carousel the generated TDT");
                }
                if let Some(spec) = &self.spec.tables.tot
                    && let Some(section) = tot_section(spec, unix, utc, "stream")
                {
                    let key = TableKey {
                        table_id: TABLE_ID_TOT,
                        extension: 0,
                    };
                    if self.custom.replaces(key) {
                        self.leave_out(key);
                    } else if let Err(e) =
                        self.carousel
                            .set_sections(key, PID_TDT, TDT_INTERVAL, &[&section], ctx.now)
                    {
                        tracing::warn!(error = %e, "cannot carousel the generated TOT");
                    }
                }
                self.custom_dirty = true;
            }
        }
        if self.custom_dirty {
            self.custom_dirty = false;
            let busy: Vec<u16> = std::iter::once(out.pmt_pid)
                .chain(out.pmt.streams.iter().map(|s| s.pid))
                .chain(plan.ca_pids.iter().copied())
                .collect();
            self.custom.apply(&mut self.carousel, &busy, ctx.now);
        }
        self.custom.tick(&mut self.carousel, ctx.now);
    }

    /// Takes a generated table out of the carousel because a custom table replaces it
    /// (unless the custom table uses the same key).
    fn leave_out(&mut self, key: TableKey) {
        if !self.custom.owns(key) {
            self.carousel.remove(key);
        }
    }

    /// Puts the tables of `feed` into the carousel with the outgoing `ids` and removes the
    /// generated tables that are no longer part of it.
    fn apply_eit(&mut self, feed: &EitFeed, ids: ServiceIds, now: Instant) {
        let mut keys = Vec::with_capacity(feed.tables.len());
        for table in &feed.tables {
            let key = TableKey {
                table_id: table.table_id,
                extension: ids.service_id,
            };
            if self.custom.replaces(key) {
                continue;
            }
            let patched: Vec<Vec<Vec<u8>>> = table
                .parts
                .iter()
                .map(|p| p.sections.iter().map(|s| patch_eit_ids(s, ids)).collect())
                .collect();
            let refs: Vec<Vec<&[u8]>> = patched
                .iter()
                .map(|p| p.iter().map(Vec::as_slice).collect())
                .collect();
            let parts: Vec<TablePart<'_>> = table
                .parts
                .iter()
                .zip(&refs)
                .map(|(p, sections)| TablePart {
                    interval: p.interval,
                    sections,
                })
                .collect();
            match self.carousel.set_table(key, PID_EIT, &parts, now) {
                Ok(_) => keys.push(key),
                Err(e) => tracing::warn!(
                    table_id = table.table_id,
                    error = %e,
                    "cannot carousel generated EIT"
                ),
            }
        }
        for old in std::mem::take(&mut self.eit_keys) {
            if !keys.contains(&old) {
                self.leave_out(old);
            }
        }
        self.eit_keys = keys;
        self.custom_dirty = true;
    }

    /// Puts `section` into the carousel as the table of `slot`, removing the slot's previous
    /// table when its key changed (new tsid or program number).
    fn set_table(
        &mut self,
        slot: Slot,
        key: TableKey,
        pid: u16,
        interval: Duration,
        section: Result<Vec<u8>, gammity_ts::PsiError>,
        now: Instant,
    ) {
        let slot = match slot {
            Slot::Pat => &mut self.pat_key,
            Slot::Pmt => &mut self.pmt_key,
            Slot::Sdt => &mut self.sdt_key,
        };
        let old = slot.replace(key);
        self.custom_dirty = true;
        if let Some(old) = old.filter(|o| *o != key) {
            self.leave_out(old);
        }
        if self.custom.replaces(key) {
            self.leave_out(key);
            return;
        }
        let result = match section {
            Ok(section) => self
                .carousel
                .set_sections(key, pid, interval, &[&section], now)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = result {
            tracing::warn!(table_id = key.table_id, error = %e, "cannot carousel regenerated table");
        }
    }

    fn update_pat_pmt(&mut self, plan: &ProgramPlan, now: Instant) {
        let Some(out) = plan
            .output
            .as_ref()
            .filter(|_| plan.mode == PsiMode::Regenerate)
        else {
            return;
        };
        let (pat_interval, pmt_interval) = (self.spec.pat_interval, self.spec.pmt_interval);
        let pat_key = TableKey {
            table_id: TABLE_ID_PAT,
            extension: out.pat.transport_stream_id,
        };
        let pmt_key = TableKey {
            table_id: TABLE_ID_PMT,
            extension: out.pmt.program_number,
        };
        self.set_table(
            Slot::Pat,
            pat_key,
            gammity_ts::packet::PID_PAT,
            pat_interval,
            out.pat.to_section(),
            now,
        );
        self.set_table(
            Slot::Pmt,
            pmt_key,
            out.pmt_pid,
            pmt_interval,
            out.pmt.to_section(),
            now,
        );
    }

    /// When the SDT grace period ends, if the SDT is still waiting for it.
    fn sdt_deadline(&self) -> Option<Instant> {
        if !self.sdt_dirty {
            return None;
        }
        self.output_since.map(|t| t + SDT_INPUT_GRACE)
    }
}

impl PacketStage for PsiCarousel {
    fn process(&mut self, batch: &mut TsBatch, ctx: &mut StageCtx) {
        self.update(ctx);
        self.carousel.emit_due(ctx.now, batch);
    }

    fn next_wakeup(&self) -> Option<Instant> {
        [
            self.carousel.next_due(),
            self.sdt_deadline(),
            self.tdt_next,
            self.custom.next_due(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::packet::SYNC_BYTE;
    use gammity_ts::{Pat, PatEntry, TsPacket};

    fn pat(tsid: u16, version: u8, pmt_pid: u16) -> Vec<u8> {
        Pat::new(
            tsid,
            version,
            vec![PatEntry {
                program_number: 1,
                pid: pmt_pid,
            }],
        )
        .to_section()
        .expect("pat")
    }

    const KEY: TableKey = TableKey {
        table_id: 0,
        extension: 1,
    };

    fn emitted(c: &mut Carousel, now: Instant) -> Vec<[u8; TS_PACKET_SIZE]> {
        let mut b = TsBatch::new();
        c.emit_due(now, &mut b);
        b.iter().copied().collect()
    }

    #[test]
    fn a_new_tot_is_sent_again() {
        // The CRC of data plus its own CRC is constant: a hash that included the TOT's CRC
        // would treat every TOT as unchanged.
        let tot = |secs: i64| {
            gammity_ts::Tot {
                utc: gammity_ts::UtcTime::from_unix(secs).expect("time"),
                descriptors: Vec::new(),
            }
            .to_section()
            .expect("tot")
        };
        let key = TableKey {
            table_id: TABLE_ID_TOT,
            extension: 0,
        };
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let iv = Duration::from_secs(30);
        c.set_sections(key, PID_TDT, iv, &[&tot(1_000_000_000)], t0)
            .expect("set");
        assert_eq!(emitted(&mut c, t0).len(), 1);
        c.set_sections(key, PID_TDT, iv, &[&tot(1_000_000_005)], t0)
            .expect("set");
        assert_eq!(emitted(&mut c, t0).len(), 1, "the new TOT is due at once");
    }

    #[test]
    fn version_moves_only_on_content_change() {
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let iv = Duration::from_millis(100);
        assert_eq!(c.set_sections(KEY, 0, iv, &[&pat(1, 7, 0x100)], t0), Ok(0));
        // Different input version, same content: same output version.
        assert_eq!(c.set_sections(KEY, 0, iv, &[&pat(1, 9, 0x100)], t0), Ok(0));
        assert_eq!(c.set_sections(KEY, 0, iv, &[&pat(1, 9, 0x200)], t0), Ok(1));
        let out = emitted(&mut c, t0);
        assert_eq!(out.len(), 1);
        let pkt = TsPacket::new(&out[0]);
        let payload = pkt.payload().expect("payload");
        let len = gammity_ts::section::section_length(&payload[1..]).expect("len");
        let parsed = Pat::parse(&payload[1..4 + len]).expect("valid CRC");
        assert_eq!((parsed.version, parsed.pmt_pid(1)), (1, Some(0x200)));
    }

    #[test]
    fn version_store_survives_restart() {
        let store = PsiVersionStore::new();
        let id = StreamId::new("s");
        let t0 = Instant::now();
        let iv = Duration::from_millis(100);
        let mut a = Carousel::new().with_version_store(store.clone(), id.clone());
        a.set_sections(KEY, 0, iv, &[&pat(1, 0, 0x100)], t0)
            .expect("set");
        a.set_sections(KEY, 0, iv, &[&pat(1, 0, 0x101)], t0)
            .expect("set");
        // Restart with the same content: version stays; with new content: moves on.
        let mut b = Carousel::new().with_version_store(store.clone(), id.clone());
        assert_eq!(b.set_sections(KEY, 0, iv, &[&pat(1, 0, 0x101)], t0), Ok(1));
        let mut c = Carousel::new().with_version_store(store, id);
        assert_eq!(c.set_sections(KEY, 0, iv, &[&pat(1, 0, 0x102)], t0), Ok(2));
    }

    #[test]
    fn interval_and_continuity() {
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let iv = Duration::from_millis(100);
        c.set_sections(KEY, 0, iv, &[&pat(1, 0, 0x100)], t0)
            .expect("set");
        let mut ccs = Vec::new();
        for ms in (0..=1000).step_by(10) {
            for p in emitted(&mut c, t0 + Duration::from_millis(ms)) {
                assert_eq!(p[0], SYNC_BYTE);
                ccs.push((ms, p[3] & 0x0F));
            }
        }
        assert_eq!(ccs.len(), 11);
        for (i, (ms, cc)) in ccs.iter().enumerate() {
            assert_eq!(*ms, i as u64 * 100);
            assert_eq!(usize::from(*cc), i & 0x0F);
        }
        // Far behind: restart from now instead of bursting.
        let late = emitted(&mut c, t0 + Duration::from_secs(5));
        assert_eq!(late.len(), 1);
        assert!(emitted(&mut c, t0 + Duration::from_millis(5050)).is_empty());
        assert_eq!(emitted(&mut c, t0 + Duration::from_millis(5100)).len(), 1);
    }

    #[test]
    fn tables_on_one_pid_share_the_continuity_counter() {
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let other = TableKey {
            table_id: 0,
            extension: 2,
        };
        c.set_sections(KEY, 0, Duration::from_millis(100), &[&pat(1, 0, 0x100)], t0)
            .expect("set");
        c.set_sections(
            other,
            0,
            Duration::from_millis(30),
            &[&pat(2, 0, 0x100)],
            t0,
        )
        .expect("set");
        let mut ccs = Vec::new();
        for ms in (0..=500).step_by(10) {
            for p in emitted(&mut c, t0 + Duration::from_millis(ms)) {
                ccs.push(p[3] & 0x0F);
            }
        }
        assert!(ccs.len() > 10);
        for (i, cc) in ccs.iter().enumerate() {
            assert_eq!(usize::from(*cc), i & 0x0F, "continuous across both tables");
        }
    }

    #[test]
    fn parts_share_a_version_and_repeat_at_their_own_interval() {
        let t0 = Instant::now();
        let mut c = Carousel::new();
        let a = pat(1, 0, 0x100);
        let b = pat(1, 0, 0x101);
        let fast = [a.as_slice()];
        let slow = [b.as_slice()];
        let parts = [
            TablePart {
                interval: Duration::from_millis(100),
                sections: &fast,
            },
            TablePart {
                interval: Duration::from_millis(300),
                sections: &slow,
            },
        ];
        assert_eq!(c.set_table(KEY, 0, &parts, t0), Ok(0));
        let mut sent = Vec::new();
        for ms in (0..1200).step_by(10) {
            for p in emitted(&mut c, t0 + Duration::from_millis(ms)) {
                let pkt = TsPacket::new(&p);
                let payload = pkt.payload().expect("payload");
                let len = gammity_ts::section::section_length(&payload[1..]).expect("len");
                let parsed = Pat::parse(&payload[1..4 + len]).expect("valid CRC");
                assert_eq!(parsed.version, 0);
                sent.push(parsed.pmt_pid(1).expect("pid"));
            }
        }
        let fast_count = sent.iter().filter(|&&p| p == 0x100).count();
        let slow_count = sent.iter().filter(|&&p| p == 0x101).count();
        assert_eq!(fast_count, 12);
        assert_eq!(slow_count, 4);
        // Same content split differently: same version.
        let both = [a.as_slice(), b.as_slice()];
        let whole = [TablePart {
            interval: Duration::from_millis(100),
            sections: &both,
        }];
        assert_eq!(c.set_table(KEY, 0, &whole, t0), Ok(0));
    }
}
