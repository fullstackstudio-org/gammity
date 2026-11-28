//! The merged EIT of a multiplex (task 6.2e, MUX-AD-9).
//!
//! [`MuxEit`] is the [`SiSource`] behind the EIT priority of a [`MuxCore`](crate::mux::MuxCore)
//! slot: it sends one EIT stream on PID 0x0012 with the present/following and schedule
//! sub-tables of every service of the multiplex.
//!
//! # Sources per service (`services[].eit`)
//!
//! | Mode | EIT of the service |
//! |---|---|
//! | `auto` | the [`LiveEit`] feed of the stream's EIT generator when [`EitFeeds`] lists the stream, else `pass` |
//! | `pass` | the EIT actual (0x4E, 0x50..=0x5F) the stream sends in-band, filtered on its own `service_id` |
//! | `off` | nothing |
//!
//! Every section gets the `service_id`, `transport_stream_id` and `original_network_id` of
//! the multiplex (CRC recomputed). Generated feeds go through two [`Carousel`]s (one for
//! present/following, one for the schedule), which own repetition (the intervals of the feed),
//! versions (in the shared [`PsiVersionStore`] under the multiplex id, so a restart never
//! moves a version back) and packetization: a new feed of one stream only re-packetizes the
//! sub-tables of that stream whose content changed. Passed sections follow the repetition of
//! the source and keep its version.
//!
//! # Sending
//!
//! Sections are sent one after the other with one continuity counter: once the first packet
//! of a section went out, the next EIT slots carry the rest of that section, so sections never
//! interleave. A new section is taken from the present/following queue first, then from the
//! schedule queue. A token bucket of `eit_max_bps` (`eit.max_kbps`) limits the EIT: when it is
//! empty the slot goes to null and the section waits ([`MuxStats::eit_deferred`]); since
//! present/following always goes first, the schedule is delayed first. A carousel only hands
//! out due tables when its queue is empty, so a budget below the feed bitrate stretches the
//! repetition instead of growing a queue. Passed sections that find a full queue are dropped
//! ([`MuxStats::eit_dropped`]).
//!
//! # SDT flags
//!
//! [`EitFlags`] gets what the multiplex really sends, per service: the flags of the feed for a
//! generated EIT, what was seen in the last [`PASS_SEEN_FOR`] for a passed one (nothing until
//! the first section, so the SDT keeps the input's flags meanwhile), and nothing for `off`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use arc_swap::ArcSwap;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::psi::{PID_EIT, TABLE_ID_EIT_PF_ACTUAL};
use gammity_ts::{SectionAssembler, SectionPacketizer, TsPacket, crc32_mpeg2};
use tokio::time::Instant;

use crate::batch::TsBatch;
use crate::mux::clock::{TICKS_PER_SECOND, Ticks, duration_from_ticks};
use crate::mux::si::SiCarry;
use crate::mux::{EitFlags, MuxServiceEit, MuxStats, MuxView, SiSource};
use crate::stream::StreamId;
use crate::stream::stages::{Carousel, EitFeed, LiveEit, PsiVersionStore, TableKey, TablePart};

/// A passed sub-table counts as sent for this long after its last section.
pub const PASS_SEEN_FOR: Duration = Duration::from_secs(60);

/// Smallest token bucket, in bits: one full 4096-byte section.
const MIN_BUCKET_BITS: u64 = 23 * 1504;

/// Granularity of the housekeeping in [`MuxEit::next_packet`] (1 ms).
const TICK: Ticks = 27_000;

/// Bits of one TS packet.
const PACKET_BITS: u64 = 1504;

/// The generator feeds of the streams that generate EIT, by stream id. The runtime keeps it
/// current; [`MuxEit`] picks changes up on its own. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct EitFeeds(Arc<ArcSwap<BTreeMap<String, LiveEit>>>);

impl EitFeeds {
    /// No feeds.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the feeds. Readers only see a change when a stream got or lost its feed, or
    /// its handle was replaced.
    pub fn set(&self, feeds: BTreeMap<String, LiveEit>) {
        let cur = self.0.load();
        let same = cur.len() == feeds.len()
            && cur
                .iter()
                .zip(&feeds)
                .all(|((ka, a), (kb, b))| ka == kb && a.same_handle(b));
        if !same {
            self.0.store(Arc::new(feeds));
        }
    }

    /// The feed of `stream`, if it generates EIT.
    #[must_use]
    pub fn get(&self, stream: &str) -> Option<LiveEit> {
        self.0.load().get(stream).cloned()
    }

    fn snapshot(&self) -> Arc<BTreeMap<String, LiveEit>> {
        self.0.load_full()
    }
}

/// Where the EIT of one service comes from, resolved.
#[derive(Debug, Clone)]
enum Mode {
    Off,
    Pass,
    Feed(LiveEit),
}

/// One service as the EIT source knows it.
#[derive(Debug)]
struct Service {
    service_id: u16,
    stream: String,
    config: MuxServiceEit,
    mode: Mode,
    /// Program number of the input (passed sections are filtered on it).
    input_program: Option<u16>,
    /// Feed last put into the carousels.
    feed_seen: Option<Arc<EitFeed>>,
    /// Ids the carousel tables were built with.
    feed_ids: Option<(u16, u16)>,
    /// Carousel tables of the feed.
    keys: Vec<TableKey>,
    asm: SectionAssembler,
    /// When a passed present/following and schedule section was last seen.
    seen_pf: Option<Ticks>,
    seen_schedule: Option<Ticks>,
}

impl Service {
    fn new(service_id: u16, stream: String, config: MuxServiceEit) -> Self {
        Self {
            service_id,
            stream,
            config,
            mode: Mode::Off,
            input_program: None,
            feed_seen: None,
            feed_ids: None,
            keys: Vec::new(),
            asm: SectionAssembler::new(),
            seen_pf: None,
            seen_schedule: None,
        }
    }
}

/// Which queue a section is taken from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Queue {
    Pf,
    Schedule,
}

/// One queue: a carousel (generated tables) and the packets waiting to go.
#[derive(Debug, Default)]
struct Lane {
    carousel: Carousel,
    packets: VecDeque<[u8; TS_PACKET_SIZE]>,
    next_due: Option<Instant>,
}

impl Lane {
    fn refill(&mut self, at: Instant, batch: &mut TsBatch) {
        if !self.packets.is_empty() || self.next_due.is_none_or(|d| at < d) {
            return;
        }
        self.carousel.emit_due(at, batch);
        self.packets.extend(batch.iter().copied());
        batch.clear();
        self.next_due = self.carousel.next_due();
    }

    fn head_starts_section(&self) -> bool {
        self.packets.front().is_some_and(|p| p[1] & 0x40 != 0)
    }
}

/// The merged EIT source. See the module docs.
#[derive(Debug)]
pub struct MuxEit {
    id: String,
    versions: PsiVersionStore,
    pf: Lane,
    schedule: Lane,
    feeds: EitFeeds,
    feeds_seen: Option<Arc<BTreeMap<String, LiveEit>>>,
    flags: EitFlags,
    stats: Arc<MuxStats>,
    services: Vec<Service>,
    tsid: u16,
    onid: u16,
    max_bps: u64,
    /// Token bucket in bit-ticks, and the time it was last filled.
    credit: u128,
    filled_at: Option<Ticks>,
    /// The queue whose section is being sent.
    current: Option<Queue>,
    /// The head section was refused by the budget (counted once).
    refused: bool,
    /// Passed sections waiting, at most this many packets per queue.
    pass_cap: usize,
    origin: Option<(Instant, Ticks)>,
    batch: TsBatch,
    cc: u8,
    tick_next: Ticks,
    flags_next: Ticks,
}

impl MuxEit {
    /// An EIT source for the multiplex `id` with its own version store, no feeds and private
    /// flags and counters.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        let versions = PsiVersionStore::new();
        let mut eit = Self {
            pf: Lane::default(),
            schedule: Lane::default(),
            versions: versions.clone(),
            id,
            feeds: EitFeeds::new(),
            feeds_seen: None,
            flags: EitFlags::new(),
            stats: Arc::new(MuxStats::default()),
            services: Vec::new(),
            tsid: 0,
            onid: 0,
            max_bps: crate::mux::DEFAULT_EIT_MAX_BPS,
            credit: 0,
            filled_at: None,
            current: None,
            refused: false,
            pass_cap: 256,
            origin: None,
            batch: TsBatch::new(),
            cc: 0,
            tick_next: 0,
            flags_next: 0,
        };
        eit.set_store(versions);
        eit
    }

    /// Remembers table versions in `store` (shared across the process; the same store as the
    /// [`MuxSi`](crate::mux::MuxSi) of the multiplex is fine, the keys differ).
    #[must_use]
    pub fn with_version_store(mut self, store: PsiVersionStore) -> Self {
        self.set_store(store);
        self
    }

    /// Takes the generator feeds from `feeds`.
    #[must_use]
    pub fn with_feeds(mut self, feeds: EitFeeds) -> Self {
        self.feeds = feeds;
        self
    }

    /// Writes the SDT EIT flags into `flags` (the handle the [`MuxSi`](crate::mux::MuxSi) of
    /// the multiplex reads).
    #[must_use]
    pub fn with_eit_flags(mut self, flags: EitFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Counts into `stats` (the [`MuxCore::stats`](crate::mux::MuxCore::stats) of the
    /// multiplex).
    #[must_use]
    pub fn with_stats(mut self, stats: Arc<MuxStats>) -> Self {
        self.stats = stats;
        self
    }

    /// The current version of an EIT sub-table (`table_id`, multiplex `service_id`) sent from
    /// a generator feed.
    #[must_use]
    pub fn version(&self, key: TableKey) -> Option<u8> {
        self.lane_of(key.table_id).carousel.version(key)
    }

    fn set_store(&mut self, store: PsiVersionStore) {
        let id = StreamId::new(&self.id);
        self.pf.carousel = Carousel::new().with_version_store(store.clone(), id.clone());
        self.schedule.carousel = Carousel::new().with_version_store(store.clone(), id);
        self.pf.next_due = None;
        self.schedule.next_due = None;
        self.versions = store;
        for s in &mut self.services {
            s.feed_seen = None;
            s.keys.clear();
        }
    }

    fn lane_of(&self, table_id: u8) -> &Lane {
        if table_id == TABLE_ID_EIT_PF_ACTUAL {
            &self.pf
        } else {
            &self.schedule
        }
    }

    fn lane_mut(&mut self, table_id: u8) -> &mut Lane {
        if table_id == TABLE_ID_EIT_PF_ACTUAL {
            &mut self.pf
        } else {
            &mut self.schedule
        }
    }

    fn instant(&mut self, now: Ticks) -> Instant {
        let (base, at) = *self.origin.get_or_insert_with(|| (Instant::now(), now));
        base + duration_from_ticks(now.saturating_sub(at))
    }

    // -- feeds -----------------------------------------------------------------------------

    /// Resolves the mode of every service against the current feeds.
    fn resolve_modes(&mut self) {
        let feeds = self.feeds.snapshot();
        for i in 0..self.services.len() {
            let Some(s) = self.services.get(i) else {
                continue;
            };
            let mode = match s.config {
                MuxServiceEit::Off => Mode::Off,
                MuxServiceEit::Pass => Mode::Pass,
                MuxServiceEit::Auto => feeds
                    .get(&s.stream)
                    .map_or(Mode::Pass, |live| Mode::Feed(live.clone())),
            };
            let same = match (&s.mode, &mode) {
                (Mode::Off, Mode::Off) | (Mode::Pass, Mode::Pass) => true,
                (Mode::Feed(a), Mode::Feed(b)) => a.same_handle(b),
                _ => false,
            };
            if !same {
                self.drop_tables(i);
                if let Some(s) = self.services.get_mut(i) {
                    s.mode = mode;
                    s.asm.reset();
                    s.seen_pf = None;
                    s.seen_schedule = None;
                }
            }
        }
        self.feeds_seen = Some(feeds);
    }

    fn drop_tables(&mut self, i: usize) {
        let Some(s) = self.services.get_mut(i) else {
            return;
        };
        let keys = std::mem::take(&mut s.keys);
        s.feed_seen = None;
        s.feed_ids = None;
        for key in keys {
            let lane = self.lane_mut(key.table_id);
            lane.carousel.remove(key);
            lane.next_due = lane.carousel.next_due();
        }
    }

    /// Puts the current feed of every generated service into the carousels when it (or the
    /// ids of the multiplex) changed.
    fn apply_feeds(&mut self, now: Ticks) {
        let at = self.instant(now);
        let (tsid, onid) = (self.tsid, self.onid);
        for i in 0..self.services.len() {
            let Some(s) = self.services.get(i) else {
                continue;
            };
            let Mode::Feed(live) = &s.mode else { continue };
            let current = s
                .feed_seen
                .as_ref()
                .is_some_and(|seen| live.is_current(seen))
                && s.feed_ids == Some((tsid, onid));
            if current {
                continue;
            }
            let feed = live.get();
            let service_id = s.service_id;
            let old = s.keys.clone();
            let id = self.id.clone();
            let mut keys = Vec::with_capacity(feed.tables.len());
            for table in &feed.tables {
                let key = TableKey {
                    table_id: table.table_id,
                    extension: service_id,
                };
                let patched: Vec<Vec<Vec<u8>>> = table
                    .parts
                    .iter()
                    .map(|p| {
                        p.sections
                            .iter()
                            .map(|sec| patch_ids(sec, service_id, tsid, onid, false))
                            .collect()
                    })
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
                let lane = self.lane_mut(table.table_id);
                match lane.carousel.set_table(key, PID_EIT, &parts, at) {
                    Ok(_) => keys.push(key),
                    Err(e) => tracing::warn!(
                        mux = %id,
                        service_id,
                        table_id = table.table_id,
                        error = %e,
                        "cannot carousel generated EIT"
                    ),
                }
                lane.next_due = lane.carousel.next_due();
            }
            for key in old.into_iter().filter(|k| !keys.contains(k)) {
                let lane = self.lane_mut(key.table_id);
                lane.carousel.remove(key);
                lane.next_due = lane.carousel.next_due();
            }
            if let Some(s) = self.services.get_mut(i) {
                s.keys = keys;
                s.feed_seen = Some(feed);
                s.feed_ids = Some((tsid, onid));
            }
        }
    }

    // -- flags -----------------------------------------------------------------------------

    fn publish_flags(&mut self, now: Ticks) {
        let recent = |t: Option<Ticks>| {
            t.is_some_and(|t| {
                now.saturating_sub(t) <= crate::mux::ticks_from_duration(PASS_SEEN_FOR)
            })
        };
        let mut flags = BTreeMap::new();
        for s in &self.services {
            match &s.mode {
                Mode::Off => {
                    flags.insert(s.service_id, (false, false));
                }
                Mode::Feed(live) => {
                    let feed = live.get();
                    flags.insert(s.service_id, (feed.schedule, feed.present_following));
                }
                Mode::Pass => {
                    if s.seen_pf.is_some() || s.seen_schedule.is_some() {
                        flags.insert(s.service_id, (recent(s.seen_schedule), recent(s.seen_pf)));
                    }
                }
            }
        }
        self.flags.set(flags);
        self.flags_next = now + TICKS_PER_SECOND / 10;
    }

    // -- housekeeping ----------------------------------------------------------------------

    fn tick(&mut self, now: Ticks) {
        if now < self.tick_next {
            return;
        }
        self.tick_next = now + TICK;
        let feeds = self.feeds.snapshot();
        if self
            .feeds_seen
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, &feeds))
        {
            self.resolve_modes();
        }
        self.apply_feeds(now);
        if now >= self.flags_next {
            self.publish_flags(now);
        }
    }

    /// Adds the budget earned since the last call. The bucket counts in bit-ticks (bits
    /// times 27 MHz ticks per second), so no fraction is lost between slots.
    fn fill_bucket(&mut self, now: Ticks) {
        let tps = u128::from(TICKS_PER_SECOND);
        let cap = u128::from((self.max_bps / 10).max(MIN_BUCKET_BITS)) * tps;
        let Some(last) = self.filled_at else {
            self.filled_at = Some(now);
            self.credit = cap;
            return;
        };
        let elapsed = u128::from(now.saturating_sub(last));
        self.filled_at = Some(now.max(last));
        self.credit = (self.credit + elapsed * u128::from(self.max_bps)).min(cap);
    }

    fn has_budget(&self) -> bool {
        self.credit >= u128::from(PACKET_BITS) * u128::from(TICKS_PER_SECOND)
    }

    /// The queue the next packet comes from, if a packet may go now.
    fn choose(&mut self, now: Ticks) -> Option<Queue> {
        if let Some(q) = self.current {
            return Some(q);
        }
        let at = self.instant(now);
        let Self {
            pf,
            schedule,
            batch,
            ..
        } = self;
        pf.refill(at, batch);
        if pf.head_starts_section() {
            return Some(Queue::Pf);
        }
        // A queue never starts mid-section, but drop anything that does (defensive).
        while pf.packets.front().is_some_and(|p| p[1] & 0x40 == 0) {
            pf.packets.pop_front();
        }
        schedule.refill(at, batch);
        while schedule.packets.front().is_some_and(|p| p[1] & 0x40 == 0) {
            schedule.packets.pop_front();
        }
        schedule.head_starts_section().then_some(Queue::Schedule)
    }

    /// Queues a passed section, packetized.
    fn queue_pass(&mut self, section: &[u8]) {
        let pf = section.first() == Some(&TABLE_ID_EIT_PF_ACTUAL);
        let cap = self.pass_cap;
        let lane = if pf { &mut self.pf } else { &mut self.schedule };
        let packets = SectionPacketizer::packet_count(section.len());
        if lane.packets.len() + packets > cap {
            self.stats.eit_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Ok(packetizer) = SectionPacketizer::new(PID_EIT) else {
            return;
        };
        let mut out = Vec::with_capacity(packets * TS_PACKET_SIZE);
        packetizer.packetize(section, 0, &mut out);
        for p in out.as_chunks::<TS_PACKET_SIZE>().0 {
            lane.packets.push_back(*p);
        }
    }
}

/// Writes the multiplex ids into a copy of an EIT section; with `crc` the CRC is recomputed
/// (the carousel recomputes it for generated sections when it patches the version).
fn patch_ids(section: &[u8], service_id: u16, tsid: u16, onid: u16, crc: bool) -> Vec<u8> {
    let mut s = section.to_vec();
    if s.len() >= 18 && s.get(1).is_some_and(|b| b & 0x80 != 0) {
        s[3..5].copy_from_slice(&service_id.to_be_bytes());
        s[8..10].copy_from_slice(&tsid.to_be_bytes());
        s[10..12].copy_from_slice(&onid.to_be_bytes());
        if crc {
            let end = s.len() - 4;
            let c = crc32_mpeg2(&s[..end]);
            s[end..].copy_from_slice(&c.to_be_bytes());
        }
    }
    s
}

/// Whether `section` is a complete EIT actual section with a valid CRC.
fn valid_eit_actual(section: &[u8]) -> bool {
    let Some(&table_id) = section.first() else {
        return false;
    };
    let actual = table_id == TABLE_ID_EIT_PF_ACTUAL || (0x50..=0x5F).contains(&table_id);
    if !actual || section.len() < 18 || section.get(1).is_none_or(|b| b & 0x80 == 0) {
        return false;
    }
    let len = gammity_ts::section::section_length(section);
    if len.is_none_or(|l| l + 3 != section.len()) {
        return false;
    }
    let end = section.len() - 4;
    crc32_mpeg2(&section[..end]).to_be_bytes() == section[end..]
}

impl SiSource for MuxEit {
    fn update(&mut self, view: &MuxView<'_>, now: Ticks) {
        let spec = view.spec;
        self.tsid = spec.tsid;
        self.onid = spec.onid;
        self.max_bps = spec.si.eit_max_bps.max(PACKET_BITS);
        // Two seconds of budget for passed sections per queue.
        self.pass_cap = usize::try_from(self.max_bps * 2 / PACKET_BITS)
            .unwrap_or(usize::MAX)
            .max(256);
        let mut old = std::mem::take(&mut self.services);
        let mut next = Vec::with_capacity(view.services.len());
        for v in &view.services {
            let sid = v.spec.service_id;
            let mut s = match old
                .iter()
                .position(|s| s.service_id == sid && s.stream == v.spec.stream)
            {
                Some(i) => old.swap_remove(i),
                None => Service::new(sid, v.spec.stream.clone(), v.spec.eit),
            };
            s.config = v.spec.eit;
            s.input_program = v.input_pmt.map(|p| p.program_number);
            next.push(s);
        }
        // Tables of services that left stop.
        self.services = old;
        for i in 0..self.services.len() {
            self.drop_tables(i);
        }
        self.services = next;
        self.resolve_modes();
        self.apply_feeds(now);
        self.publish_flags(now);
    }

    fn input_packet(&mut self, service_id: u16, packet: &[u8; TS_PACKET_SIZE], now: Ticks) {
        let Some(i) = self
            .services
            .iter()
            .position(|s| s.service_id == service_id && matches!(s.mode, Mode::Pass))
        else {
            return;
        };
        let mut found: Vec<Vec<u8>> = Vec::new();
        let (tsid, onid) = (self.tsid, self.onid);
        {
            let Some(s) = self.services.get_mut(i) else {
                return;
            };
            let Some(program) = s.input_program else {
                return;
            };
            let pkt = TsPacket::new(packet);
            s.asm.push(&pkt, |section| {
                if valid_eit_actual(section)
                    && u16::from_be_bytes([section[3], section[4]]) == program
                {
                    found.push(patch_ids(section, service_id, tsid, onid, true));
                }
            });
            for section in &found {
                if section.first() == Some(&TABLE_ID_EIT_PF_ACTUAL) {
                    s.seen_pf = Some(now);
                } else {
                    s.seen_schedule = Some(now);
                }
            }
        }
        for section in &found {
            self.queue_pass(section);
        }
    }

    fn next_packet(&mut self, now: Ticks, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        self.tick(now);
        self.fill_bucket(now);
        let Some(q) = self.choose(now) else {
            return false;
        };
        if !self.has_budget() {
            if self.current.is_none() && !self.refused {
                self.refused = true;
                self.stats.eit_deferred.fetch_add(1, Ordering::Relaxed);
            }
            return false;
        }
        let lane = match q {
            Queue::Pf => &mut self.pf,
            Queue::Schedule => &mut self.schedule,
        };
        let Some(mut p) = lane.packets.pop_front() else {
            self.current = None;
            return false;
        };
        // The section goes on while the next packet does not start a new one.
        self.current = lane
            .packets
            .front()
            .is_some_and(|n| n[1] & 0x40 == 0)
            .then_some(q);
        self.refused = false;
        self.credit -= u128::from(PACKET_BITS) * u128::from(TICKS_PER_SECOND);
        p[3] = (p[3] & 0xF0) | self.cc;
        self.cc = (self.cc + 1) & 0x0F;
        *packet = p;
        true
    }

    fn suspend(&self) -> Option<SiCarry> {
        Some(SiCarry {
            versions: self.versions.clone(),
            ccs: vec![(PID_EIT, self.cc)],
        })
    }

    fn resume(&mut self, carry: &SiCarry) {
        self.set_store(carry.versions.clone());
        if let Some((_, cc)) = carry.ccs.iter().find(|(pid, _)| *pid == PID_EIT) {
            self.cc = *cc;
        }
    }
}
