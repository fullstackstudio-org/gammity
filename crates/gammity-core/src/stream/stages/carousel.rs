//! PSI/SI carousel: pre-packetized tables inserted into the stream at their interval.
//!
//! [`Carousel`] is table-agnostic: an entry is a set of complete sections on one PID with an
//! interval. PAT and PMT (task 1.4) are two entries; SDT, EIT and TDT (phases 2 and 4) are
//! just more entries set by their own producers through [`Carousel::set_sections`].
//!
//! Versioning: for long-form sections the carousel owns `version_number`. It hashes the
//! sections with the version bits masked out and the CRC left out; only when that content
//! changes does the version move on (mod 32), after which the version byte and CRC are
//! patched and the entry is re-packetized. With a [`PsiVersionStore`] the last version and
//! content hash per stream and table survive a restart of the stream task, so a receiver never
//! sees the version jump back after a hot reload. Short sections (TDT) have no version and are
//! sent as given.
//!
//! Timing: the carousel runs inside the stage chain. With steady input it inserts due tables
//! while processing input chunks; when input is slow or stalled the stream task runs the stage
//! chain on a timer instead (see [`PacketStage::next_wakeup`] and the stream task), at most
//! 20 ms after the table was due. An entry is due when `now >= next_due`; after sending,
//! `next_due` advances by the interval (keeping the phase), or restarts from `now` when it
//! fell more than an interval behind. A changed table is sent at the next opportunity.
//!
//! Hot path: emitting rewrites the continuity counters of the stored packets in place and
//! copies them into the batch; no allocation. Allocation happens only when a table changes.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::{PID_SDT, PID_TDT, TABLE_ID_PAT, TABLE_ID_PMT, TABLE_ID_TDT};
use gammity_ts::{SectionPacketizer, Tdt, UtcTime, crc32_mpeg2};
use tokio::time::Instant;

use crate::batch::TsBatch;
use crate::stream::stages::psi_builder::{LiveService, ServiceSpec, build_sdt, sdt_ready};
use crate::stream::stages::{ProcessingSpec, ProgramPlan, PsiMode, TDT_INTERVAL, TdtPolicy, plan};
use crate::stream::{PacketStage, StageCtx, StreamId};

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
}

/// One table in the carousel.
struct Entry {
    key: TableKey,
    pid: u16,
    interval: Duration,
    next_due: Option<Instant>,
    /// Packetized sections; continuity counters are rewritten on every emission.
    packets: Vec<u8>,
    cc: u8,
    state: VersionState,
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("key", &self.key)
            .field("pid", &self.pid)
            .field("interval", &self.interval)
            .field("packets", &(self.packets.len() / TS_PACKET_SIZE))
            .field("version", &self.state.version)
            .finish_non_exhaustive()
    }
}

/// Table-agnostic carousel. See the module docs.
#[derive(Debug, Default)]
pub struct Carousel {
    entries: Vec<Entry>,
    versions: Option<(PsiVersionStore, StreamId)>,
}

/// True for a long-form section (`section_syntax_indicator = 1`).
fn is_long(section: &[u8]) -> bool {
    section.get(1).is_some_and(|b| b & 0x80 != 0)
}

/// Hash of the sections with the version bits masked and the CRC excluded.
fn content_hash(sections: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for s in sections {
        if is_long(s) && s.len() >= 12 {
            let body = &s[..s.len() - 4];
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, &body[..5]);
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, &[body[5] & 0xC1]);
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, &body[6..]);
        } else {
            crc = gammity_ts::crc::crc32_mpeg2_update(crc, s);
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

    /// Sets (or replaces) the content of a table and returns its version.
    ///
    /// `sections` are complete sections (CRC included; for long sections the version and
    /// CRC are overwritten). When the content (ignoring version and CRC) and the PID are
    /// unchanged, nothing happens. A new or changed table is due immediately.
    pub fn set_sections(
        &mut self,
        key: TableKey,
        pid: u16,
        interval: Duration,
        sections: &[&[u8]],
        now: Instant,
    ) -> Result<u8, CarouselError> {
        let packetizer = SectionPacketizer::new(pid).map_err(|_| CarouselError::InvalidPid(pid))?;
        if sections.is_empty() {
            return Err(CarouselError::Empty);
        }
        for s in sections {
            check_section(s)?;
        }
        let content = content_hash(sections);
        let idx = self.entries.iter().position(|e| e.key == key);
        let previous = match idx.and_then(|i| self.entries.get(i)) {
            Some(e) => Some(e.state),
            None => self.versions.as_ref().and_then(|(s, id)| s.get(id, key)),
        };
        if let Some(e) = idx.and_then(|i| self.entries.get_mut(i)) {
            e.interval = interval;
            if e.state.content == content && e.pid == pid {
                return Ok(e.state.version);
            }
        }
        let version = match previous {
            Some(p) if p.content == content => p.version,
            Some(p) => (p.version + 1) & 0x1F,
            None => 0,
        };
        let state = VersionState { version, content };
        let mut packets = Vec::new();
        let mut owned = Vec::new();
        for s in sections {
            owned.clear();
            owned.extend_from_slice(s);
            patch_version(&mut owned, version);
            packetizer.packetize(&owned, 0, &mut packets);
        }
        if let Some((store, id)) = &self.versions {
            store.put(id, key, state);
        }
        match idx.and_then(|i| self.entries.get_mut(i)) {
            Some(e) => {
                if e.pid != pid {
                    e.cc = 0;
                }
                e.pid = pid;
                e.packets = packets;
                e.state = state;
                e.next_due = Some(now);
            }
            None => self.entries.push(Entry {
                key,
                pid,
                interval,
                next_due: Some(now),
                packets,
                cc: 0,
                state,
            }),
        }
        Ok(version)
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
        self.entries.iter().filter_map(|e| e.next_due).min()
    }

    /// Inserts the packets of every due table at the front of the batch window, in entry
    /// order, and schedules the next emission.
    pub fn emit_due(&mut self, now: Instant, batch: &mut TsBatch) {
        let mut at = 0usize;
        for e in &mut self.entries {
            let Some(due) = e.next_due else { continue };
            if now < due {
                continue;
            }
            for p in e.packets.as_chunks_mut::<TS_PACKET_SIZE>().0 {
                p[3] = (p[3] & 0xF0) | e.cc;
                e.cc = (e.cc + 1) & 0x0F;
            }
            if batch.insert_packets(at, &e.packets).is_ok() {
                at += e.packets.len() / TS_PACKET_SIZE;
            }
            let mut next = due + e.interval;
            if next <= now {
                next = now + e.interval;
            }
            e.next_due = Some(next);
        }
    }
}

/// How long the SDT waits for the input SDT before it is sent with the fallback name, when
/// the config does not name the service. Avoids a version change right after the start.
pub const SDT_INPUT_GRACE: Duration = Duration::from_secs(1);

/// The regenerated tables of [`PsiCarousel`].
#[derive(Debug, Clone, Copy)]
enum Slot {
    Pat,
    Pmt,
    Sdt,
}

/// The `psi_carousel` stage: regenerated PAT, PMT and SDT of the plan, and a generated TDT
/// (regenerate mode).
///
/// The SDT follows the plan (output ids, what the input SDT says about the service) and the
/// [`LiveService`] settings. A change of those settings only rebuilds the SDT, so a hot reload
/// that renames the service moves the SDT version and nothing else.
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
}

impl PsiCarousel {
    /// Creates the stage.
    pub fn new(spec: Arc<ProcessingSpec>) -> Self {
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
        }
    }

    /// Remembers versions in `store` under `stream`.
    #[must_use]
    pub fn with_version_store(mut self, store: PsiVersionStore, stream: StreamId) -> Self {
        self.carousel = self.carousel.with_version_store(store, stream);
        self
    }

    /// Takes the SDT service settings from `service`.
    #[must_use]
    pub fn with_service(mut self, service: LiveService) -> Self {
        self.service = service;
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
        if plan.generation != self.generation {
            self.generation = plan.generation;
            self.sdt_dirty = true;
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
                let sdt = build_sdt(&self.spec, &live, input, out);
                let interval = self.spec.sdt_interval;
                let key = TableKey {
                    table_id: sdt.table_id(),
                    extension: sdt.transport_stream_id,
                };
                self.set_table(Slot::Sdt, key, PID_SDT, interval, sdt.to_section(), ctx.now);
            }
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
                if let Err(e) =
                    self.carousel
                        .set_sections(key, PID_TDT, TDT_INTERVAL, &[&section], ctx.now)
                {
                    tracing::warn!(error = %e, "cannot carousel the generated TDT");
                }
            }
        }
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
        if let Some(old) = old.filter(|o| *o != key) {
            self.carousel.remove(old);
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
        [self.carousel.next_due(), self.sdt_deadline(), self.tdt_next]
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
}
