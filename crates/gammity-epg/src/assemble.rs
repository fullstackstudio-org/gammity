//! Collecting EIT and SDT sections into channels and programmes (task 4.4).
//!
//! [`EitCollector`] is fed the sections of one input ([`EitCollector::push`]) and builds the
//! [`SourceData`] of an `eit` source from them ([`EitCollector::build`]). It is pure (the
//! caller passes the time) and treats every section as untrusted: CRCs are checked, every
//! store is bounded, nothing panics.
//!
//! Per service, identified by `(original_network_id, transport_stream_id, service_id)`, it
//! keeps one sub-table per EIT `table_id` (present/following and schedule, actual and other):
//! its version, which sections arrived and the events of every section. A section that
//! arrived before (same version and number) is ignored; a new version replaces the whole
//! sub-table. The schedule of a service is complete when every section of every segment of
//! every table up to `last_table_id` is in.
//!
//! Programmes are built from the schedule and present/following together; for an event in
//! both (same `event_id`) present/following wins, as it is the more current. Texts:
//!
//! - title: the `event_name` of the short event descriptor;
//! - with extended event descriptors: the short event `text` becomes the sub-title (unless it
//!   only repeats the start of the description) and the joined extended text the description;
//! - without them: the short event `text` is the description (most broadcasters put a short
//!   synopsis there).
//!
//! Every language of the descriptors gives its own text, tagged with the two-letter code when
//! known (`nld`/`dut` become `nl`), else the three-letter code. The content descriptor gives
//! XMLTV categories with the English names of EN 300 468 table 29, the parental rating
//! descriptor an age rating (`system="dvb"`, the minimum age as value).
//!
//! Channel ids follow the default template of the exports, `{service_id}.{tsid}.{onid}`, then
//! the source's and the global `id_map`. The display name is the service name from the SDT
//! (actual or other), else `Service <service_id>`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use gammity_config::model::{EpgServices, EpgSource, EpgTables};
use gammity_ts::descriptor::{
    ContentEntry, ExtendedEventDescriptor, Language, ParentalRatingEntry, ShortEventDescriptor,
};
use gammity_ts::text::decode;
use gammity_ts::{Eit, EitEvent, KnownDescriptor, Sdt};

use crate::demand::DAY_S;
use crate::eit::two_letter;
use crate::idmap::SourceIdMap;
use crate::model::{
    Channel, ChannelSnapshot, DvbService, LangText, Programme, SystemValue, clean_overlaps,
};
use crate::store::SourceData;

/// PID of the SDT.
const SDT_PID: u16 = 0x11;
/// PID of the EIT.
const EIT_PID: u16 = 0x12;
/// Table ids.
const EIT_PF_ACTUAL: u8 = 0x4E;
const EIT_PF_OTHER: u8 = 0x4F;
const EIT_SCHEDULE_ACTUAL: u8 = 0x50;
const EIT_SCHEDULE_OTHER: u8 = 0x60;
const SDT_ACTUAL: u8 = 0x42;
const SDT_OTHER: u8 = 0x46;

/// Programmes that ended longer ago than this are left out.
pub const KEEP_PAST_S: i64 = 3 * 3600;

/// Limits of one collector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectLimits {
    /// Most programmes published; the ones furthest ahead are dropped, with a warning.
    pub max_events: usize,
    /// Most events held while collecting; sections that would go past it are ignored.
    pub max_stored_events: usize,
    /// Most services tracked.
    pub max_services: usize,
}

impl Default for CollectLimits {
    fn default() -> Self {
        Self {
            max_events: 200_000,
            max_stored_events: 400_000,
            max_services: 4096,
        }
    }
}

/// What an `eit` source collects (from its config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectSpec {
    /// Which tables.
    pub tables: EpgTables,
    /// Only these service ids; `None` for all.
    pub services: Option<BTreeSet<u16>>,
    /// Also the schedule tables.
    pub schedule: bool,
    /// Days ahead to keep.
    pub days: u32,
    /// Channel id replacement tables.
    pub id_map: SourceIdMap,
    /// Limits.
    pub limits: CollectLimits,
}

impl CollectSpec {
    /// The spec of an `eit` source, with the global `id_map`.
    #[must_use]
    pub fn from_source(source: &EpgSource, global_id_map: &crate::IdTable) -> Self {
        Self {
            tables: source.tables.unwrap_or_default(),
            services: match &source.services {
                Some(EpgServices::List(list)) => Some(list.iter().copied().collect()),
                Some(EpgServices::All(_)) | None => None,
            },
            schedule: source.schedule.unwrap_or(true),
            days: source.days.unwrap_or(7).clamp(1, 14),
            id_map: SourceIdMap {
                source: source.id_map.clone(),
                global: global_id_map.clone(),
            },
            limits: CollectLimits::default(),
        }
    }
}

/// Identity of a DVB service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServiceKey {
    /// `original_network_id`.
    pub onid: u16,
    /// `transport_stream_id`.
    pub tsid: u16,
    /// `service_id`.
    pub service_id: u16,
}

impl ServiceKey {
    /// The channel id by the default export template `{service_id}.{tsid}.{onid}`.
    #[must_use]
    pub fn default_channel_id(&self) -> String {
        format!("{}.{}.{}", self.service_id, self.tsid, self.onid)
    }
}

/// One decoded event.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Event {
    event_id: u16,
    start: i64,
    stop: i64,
    titles: Box<[LangText]>,
    sub_titles: Box<[LangText]>,
    descs: Box<[LangText]>,
    categories: Box<[LangText]>,
    rating: Option<SystemValue>,
}

/// One EIT sub-table of one service.
#[derive(Debug)]
struct SubTable {
    version: u8,
    last_section: u8,
    last_table_id: u8,
    /// Sections received (bit per section number).
    received: [u64; 4],
    /// `segment_last_section_number` per segment, when a section of it arrived.
    segment_last: [Option<u8>; 32],
    events: BTreeMap<u8, Box<[Event]>>,
    event_count: usize,
}

impl SubTable {
    fn new(version: u8) -> Self {
        Self {
            version,
            last_section: 0,
            last_table_id: 0,
            received: [0; 4],
            segment_last: [None; 32],
            events: BTreeMap::new(),
            event_count: 0,
        }
    }

    fn has(&self, section: u8) -> bool {
        let (word, bit) = (usize::from(section / 64), section % 64);
        self.received
            .get(word)
            .is_some_and(|w| w & (1u64 << bit) != 0)
    }

    fn mark(&mut self, section: u8) {
        let (word, bit) = (usize::from(section / 64), section % 64);
        if let Some(w) = self.received.get_mut(word) {
            *w |= 1u64 << bit;
        }
    }

    /// Whether every section of every segment arrived.
    fn complete(&self) -> bool {
        let last_segment = self.last_section / 8;
        (0..=last_segment).all(|segment| {
            let first = segment * 8;
            let Some(last) = self
                .segment_last
                .get(usize::from(segment))
                .copied()
                .flatten()
            else {
                return false;
            };
            // A malformed `segment_last_section_number` counts as one section.
            let last = last.clamp(first, first + 7);
            (first..=last).all(|n| self.has(n))
        })
    }
}

/// Everything known about one service.
#[derive(Debug, Default)]
struct Service {
    tables: BTreeMap<u8, SubTable>,
}

impl Service {
    /// Whether this service has schedule tables and all of them are complete.
    fn schedule_complete(&self) -> Option<bool> {
        let mut any = false;
        for base in [EIT_SCHEDULE_ACTUAL, EIT_SCHEDULE_OTHER] {
            let tables: Vec<(&u8, &SubTable)> =
                self.tables.range(base..=base + 0x0F).collect::<Vec<_>>();
            if tables.is_empty() {
                continue;
            }
            any = true;
            let last = tables
                .iter()
                .map(|(_, t)| t.last_table_id)
                .max()
                .unwrap_or(base)
                .clamp(base, base + 0x0F);
            let all =
                (base..=last).all(|tid| self.tables.get(&tid).is_some_and(SubTable::complete));
            if !all {
                return Some(false);
            }
        }
        any.then_some(true)
    }
}

/// Service name and provider from the SDT.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ServiceNames {
    name: Option<String>,
    provider: Option<String>,
}

/// What [`EitCollector::push`] did with a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// New data was stored.
    Changed,
    /// Known already, or filtered out by the source's settings.
    Ignored,
    /// Malformed (bad CRC, truncated) or not an SDT/EIT section.
    Invalid,
    /// Dropped because a limit was reached.
    Limited,
}

/// Collection counters and completeness, for the source status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectStats {
    /// Services with EIT data.
    pub services: usize,
    /// Services that have schedule tables.
    pub services_with_schedule: usize,
    /// Services whose schedule is complete.
    pub schedule_complete: usize,
    /// Events held.
    pub stored_events: usize,
    /// Sections stored.
    pub sections: u64,
    /// Sections that were malformed.
    pub invalid_sections: u64,
    /// Sections dropped by a limit.
    pub limited_sections: u64,
}

/// The result of [`EitCollector::build`].
#[derive(Debug, Clone, Default)]
pub struct Built {
    /// The data to publish.
    pub data: SourceData,
    /// Notes for the status.
    pub warnings: Vec<String>,
}

/// Collects the sections of one source; see the module docs.
#[derive(Debug)]
pub struct EitCollector {
    spec: CollectSpec,
    services: BTreeMap<ServiceKey, Service>,
    names: HashMap<ServiceKey, ServiceNames>,
    /// Last SDT section (table id, tsid, onid, section number) and version seen, to skip
    /// repeats without parsing.
    sdt_seen: HashMap<(u8, u16, u16, u8), u8>,
    stored_events: usize,
    sections: u64,
    invalid: u64,
    limited: u64,
    lang_tags: HashMap<String, Arc<str>>,
}

impl EitCollector {
    /// An empty collector.
    #[must_use]
    pub fn new(spec: CollectSpec) -> Self {
        Self {
            spec,
            services: BTreeMap::new(),
            names: HashMap::new(),
            sdt_seen: HashMap::new(),
            stored_events: 0,
            sections: 0,
            invalid: 0,
            limited: 0,
            lang_tags: HashMap::new(),
        }
    }

    /// Takes one section of PID `pid`.
    pub fn push(&mut self, pid: u16, section: &[u8]) -> Pushed {
        let outcome = match (pid, section.first().copied()) {
            (EIT_PID, Some(EIT_PF_ACTUAL..=0x6F)) => self.push_eit(section),
            (SDT_PID, Some(SDT_ACTUAL | SDT_OTHER)) => self.push_sdt(section),
            _ => Pushed::Invalid,
        };
        match outcome {
            Pushed::Changed => self.sections += 1,
            Pushed::Invalid => self.invalid += 1,
            Pushed::Limited => self.limited += 1,
            Pushed::Ignored => {}
        }
        outcome
    }

    fn table_wanted(&self, table_id: u8) -> bool {
        let actual = table_id == EIT_PF_ACTUAL
            || (EIT_SCHEDULE_ACTUAL..EIT_SCHEDULE_OTHER).contains(&table_id);
        let kind_ok = match self.spec.tables {
            EpgTables::Actual => actual,
            EpgTables::Other => !actual,
            EpgTables::Both => true,
        };
        kind_ok && (self.spec.schedule || table_id < EIT_SCHEDULE_ACTUAL)
    }

    fn service_wanted(&self, service_id: u16) -> bool {
        self.spec
            .services
            .as_ref()
            .is_none_or(|s| s.contains(&service_id))
    }

    fn push_sdt(&mut self, section: &[u8]) -> Pushed {
        // Names are wanted for every service whose EIT is collected, so only the service
        // filter applies, not `tables` (an "other" EIT may be named by an "actual" SDT).
        let header = |i: usize| section.get(i).copied();
        let (Some(t), Some(e0), Some(e1), Some(v), Some(n), Some(o0), Some(o1)) = (
            header(0),
            header(3),
            header(4),
            header(5),
            header(6),
            header(8),
            header(9),
        ) else {
            return Pushed::Invalid;
        };
        let key = (
            t,
            u16::from_be_bytes([e0, e1]),
            u16::from_be_bytes([o0, o1]),
            n,
        );
        let version = (v >> 1) & 0x1F;
        if self.sdt_seen.get(&key) == Some(&version) {
            return Pushed::Ignored;
        }
        let Ok(sdt) = Sdt::parse(section) else {
            return Pushed::Invalid;
        };
        if !sdt.current_next {
            return Pushed::Ignored;
        }
        if self.sdt_seen.len() >= self.spec.limits.max_services.saturating_mul(4) {
            self.sdt_seen.clear();
        }
        self.sdt_seen.insert(key, version);
        let mut changed = false;
        for s in &sdt.services {
            if !self.service_wanted(s.service_id) {
                continue;
            }
            let service = ServiceKey {
                onid: sdt.original_network_id,
                tsid: sdt.transport_stream_id,
                service_id: s.service_id,
            };
            let names = ServiceNames {
                name: s
                    .name()
                    .map(|n| n.trim().to_owned())
                    .filter(|n| !n.is_empty()),
                provider: s
                    .provider()
                    .map(|n| n.trim().to_owned())
                    .filter(|n| !n.is_empty()),
            };
            if !self.names.contains_key(&service)
                && self.names.len() >= self.spec.limits.max_services.saturating_mul(4)
            {
                continue;
            }
            if self.names.get(&service) != Some(&names) {
                self.names.insert(service, names);
                changed = true;
            }
        }
        if changed {
            Pushed::Changed
        } else {
            Pushed::Ignored
        }
    }

    fn push_eit(&mut self, section: &[u8]) -> Pushed {
        let Ok(eit) = Eit::parse(section) else {
            return Pushed::Invalid;
        };
        if !eit.current_next
            || !self.table_wanted(eit.table_id)
            || !self.service_wanted(eit.service_id)
        {
            return Pushed::Ignored;
        }
        let key = ServiceKey {
            onid: eit.original_network_id,
            tsid: eit.transport_stream_id,
            service_id: eit.service_id,
        };
        if !self.services.contains_key(&key) && self.services.len() >= self.spec.limits.max_services
        {
            return Pushed::Limited;
        }
        if let Some(table) = self
            .services
            .get(&key)
            .and_then(|s| s.tables.get(&eit.table_id))
            && table.version == eit.version
            && table.has(eit.section_number)
        {
            return Pushed::Ignored;
        }
        let events: Box<[Event]> = eit.events.iter().filter_map(|e| self.event(e)).collect();
        let service = self.services.entry(key).or_default();
        let table = service
            .tables
            .entry(eit.table_id)
            .or_insert_with(|| SubTable::new(eit.version));
        let mut freed = 0;
        if table.version != eit.version {
            freed = table.event_count;
            *table = SubTable::new(eit.version);
        }
        let replaced = table.events.get(&eit.section_number).map_or(0, |e| e.len());
        let after = self
            .stored_events
            .saturating_sub(freed)
            .saturating_sub(replaced)
            .saturating_add(events.len());
        if after > self.spec.limits.max_stored_events {
            self.stored_events = self.stored_events.saturating_sub(freed);
            return Pushed::Limited;
        }
        self.stored_events = after;
        table.event_count = table.event_count - replaced + events.len();
        table.last_section = eit.last_section_number;
        table.last_table_id = eit.last_table_id;
        if let Some(slot) = table
            .segment_last
            .get_mut(usize::from(eit.section_number / 8))
        {
            *slot = Some(eit.segment_last_section_number);
        }
        table.mark(eit.section_number);
        table.events.insert(eit.section_number, events);
        Pushed::Changed
    }

    fn lang(&mut self, language: Language) -> Option<Arc<str>> {
        let code = language.as_str()?.to_ascii_lowercase();
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_lowercase()) {
            return None;
        }
        let tag = two_letter(&code).map_or(code, str::to_owned);
        if let Some(t) = self.lang_tags.get(&tag) {
            return Some(Arc::clone(t));
        }
        let t: Arc<str> = Arc::from(tag.as_str());
        if self.lang_tags.len() < 512 {
            self.lang_tags.insert(tag, Arc::clone(&t));
        }
        Some(t)
    }

    fn text(&mut self, language: Language, text: &str) -> Option<LangText> {
        let text = text.trim();
        (!text.is_empty()).then(|| LangText {
            lang: self.lang(language),
            text: text.into(),
        })
    }

    /// Decodes one event; `None` without a usable start time.
    fn event(&mut self, e: &EitEvent) -> Option<Event> {
        let start = e.start_unix()?;
        let stop = start + i64::from(e.duration.to_secs().unwrap_or(0));
        let mut shorts: Vec<ShortEventDescriptor> = Vec::new();
        let mut extended: Vec<ExtendedEventDescriptor> = Vec::new();
        let mut content: Vec<ContentEntry> = Vec::new();
        let mut ratings: Vec<ParentalRatingEntry> = Vec::new();
        for d in &e.descriptors {
            match d.known() {
                Ok(Some(KnownDescriptor::ShortEvent(s))) => shorts.push(s),
                Ok(Some(KnownDescriptor::ExtendedEvent(x))) => extended.push(x),
                Ok(Some(KnownDescriptor::Content(c))) => content.extend(c),
                Ok(Some(KnownDescriptor::ParentalRating(r))) => ratings.extend(r),
                _ => {}
            }
        }
        let mut titles = Vec::new();
        let mut short_texts = Vec::new();
        let mut seen = HashSet::new();
        for s in &shorts {
            if !seen.insert(s.language.0) {
                continue;
            }
            titles.extend(self.text(s.language, &s.event_name.decode()));
            short_texts.extend(self.text(s.language, &s.text.decode()));
        }
        let mut descs = Vec::new();
        for (language, text) in join_extended(&extended) {
            descs.extend(self.text(language, &text));
        }
        let mut sub_titles = Vec::new();
        if descs.is_empty() {
            descs = short_texts;
        } else {
            for s in short_texts {
                let repeats = descs
                    .iter()
                    .any(|d| d.lang == s.lang && d.text.starts_with(&*s.text));
                if !repeats {
                    sub_titles.push(s);
                }
            }
        }
        let mut categories: Vec<LangText> = Vec::new();
        for c in content {
            if let Some(name) = genre_name(c.level1, c.level2)
                && !categories.iter().any(|x| &*x.text == name)
                && categories.len() < 8
            {
                categories.push(LangText {
                    lang: self.lang(Language(*b"eng")),
                    text: name.into(),
                });
            }
        }
        let rating = ratings
            .iter()
            .find_map(ParentalRatingEntry::minimum_age)
            .map(|age| SystemValue {
                system: Some("dvb".into()),
                value: age.to_string().into(),
            });
        Some(Event {
            event_id: e.event_id,
            start,
            stop,
            titles: titles.into(),
            sub_titles: sub_titles.into(),
            descs: descs.into(),
            categories: categories.into(),
            rating,
        })
    }

    /// Counters and completeness.
    #[must_use]
    pub fn stats(&self) -> CollectStats {
        let mut with_schedule = 0;
        let mut complete = 0;
        for s in self.services.values() {
            match s.schedule_complete() {
                Some(true) => {
                    with_schedule += 1;
                    complete += 1;
                }
                Some(false) => with_schedule += 1,
                None => {}
            }
        }
        CollectStats {
            services: self.services.len(),
            services_with_schedule: with_schedule,
            schedule_complete: complete,
            stored_events: self.stored_events,
            sections: self.sections,
            invalid_sections: self.invalid,
            limited_sections: self.limited,
        }
    }

    /// The channels and programmes at `now` (Unix seconds).
    #[must_use]
    pub fn build(&self, now: i64) -> Built {
        let from = now.saturating_sub(KEEP_PAST_S);
        let until = now.saturating_add(i64::from(self.spec.days).saturating_mul(DAY_S));
        let mut warnings = Vec::new();
        let mut per_channel: Vec<(Channel, Vec<Programme>)> = Vec::new();
        let mut ids: HashMap<Arc<str>, ServiceKey> = HashMap::new();
        for (key, service) in &self.services {
            let names = self.names.get(key).cloned().unwrap_or_default();
            let id: Arc<str> = Arc::from(self.spec.id_map.map(&key.default_channel_id()).as_ref());
            if let Some(other) = ids.insert(Arc::clone(&id), *key) {
                warnings.push(format!(
                    "services {} and {} both map to channel id {id:?}; only one is kept",
                    other.default_channel_id(),
                    key.default_channel_id()
                ));
            }
            // Schedule first, then present/following over it.
            let mut events: HashMap<u16, &Event> = HashMap::new();
            let order = service
                .tables
                .iter()
                .filter(|(tid, _)| **tid >= EIT_SCHEDULE_ACTUAL)
                .chain(
                    service
                        .tables
                        .iter()
                        .filter(|(tid, _)| matches!(**tid, EIT_PF_ACTUAL | EIT_PF_OTHER)),
                );
            for (_, table) in order {
                for e in table.events.values().flat_map(|s| s.iter()) {
                    events.insert(e.event_id, e);
                }
            }
            let mut programmes: Vec<Programme> = events
                .values()
                .filter(|e| e.stop.max(e.start) > from && e.start < until)
                .map(|e| Programme {
                    channel: Arc::clone(&id),
                    start: e.start,
                    stop: e.stop,
                    titles: e.titles.clone(),
                    sub_titles: e.sub_titles.clone(),
                    descs: e.descs.clone(),
                    categories: e.categories.clone(),
                    rating: e.rating.clone(),
                    episode_nums: Box::default(),
                })
                .collect();
            // Equal starts: keep the result independent of hash order.
            programmes.sort_by(|a, b| {
                a.start
                    .cmp(&b.start)
                    .then_with(|| a.primary_title().cmp(&b.primary_title()))
            });
            clean_overlaps(&mut programmes);
            let display = names
                .name
                .clone()
                .unwrap_or_else(|| format!("Service {}", key.service_id));
            per_channel.push((
                Channel {
                    id,
                    display_names: Box::new([LangText {
                        lang: None,
                        text: display.into(),
                    }]),
                    icon: None,
                    service: Some(Arc::new(DvbService {
                        onid: key.onid,
                        tsid: key.tsid,
                        service_id: key.service_id,
                        name: names.name.map(String::into_boxed_str),
                        provider: names.provider.map(String::into_boxed_str),
                    })),
                },
                programmes,
            ));
        }

        // Event limit: drop the programmes furthest ahead.
        let total: usize = per_channel.iter().map(|(_, p)| p.len()).sum();
        let max = self.spec.limits.max_events;
        if total > max {
            let mut starts: Vec<i64> = per_channel
                .iter()
                .flat_map(|(_, p)| p.iter().map(|p| p.start))
                .collect();
            starts.sort_unstable();
            // Ties at the cutoff are left out too, so the result never exceeds the limit.
            let cutoff = starts.get(max).copied().unwrap_or(i64::MAX);
            for (_, programmes) in &mut per_channel {
                programmes.retain(|p| p.start < cutoff);
            }
            warnings.push(format!(
                "{total} events exceed the limit of {max}; the {} furthest ahead are left out",
                total - per_channel.iter().map(|(_, p)| p.len()).sum::<usize>()
            ));
        }
        if self.limited > 0 {
            warnings.push(format!(
                "{} sections were dropped because a collection limit was reached ({} services, {} events)",
                self.limited,
                self.spec.limits.max_services,
                self.spec.limits.max_stored_events
            ));
        }

        let snapshots = per_channel
            .into_iter()
            .map(|(channel, programmes)| ChannelSnapshot {
                channel,
                programmes: Arc::from(programmes),
            })
            .collect();
        Built {
            data: SourceData::from_snapshots(snapshots),
            warnings,
        }
    }
}

/// Length of the character table selector at the start of a DVB text field.
fn selector_len(text: &[u8]) -> usize {
    match text.first() {
        None | Some(0x20..=0xFF) => 0,
        Some(0x10) => 3,
        Some(0x1F) => 2,
        Some(_) => 1,
    }
}

/// The extended event texts per language, in `descriptor_number` order, with their items as
/// `description: item` lines after the text.
///
/// The parts of one language are joined as bytes before decoding, so a character split over
/// two descriptors survives. A part without a selector continues in the table of the part
/// before it; a part with the same selector as the first has it removed.
fn join_extended(descriptors: &[ExtendedEventDescriptor]) -> Vec<(Language, String)> {
    let mut by_lang: Vec<(Language, Vec<&ExtendedEventDescriptor>)> = Vec::new();
    for d in descriptors {
        match by_lang.iter_mut().find(|(l, _)| *l == d.language) {
            Some((_, parts)) => parts.push(d),
            None => by_lang.push((d.language, vec![d])),
        }
    }
    let mut out = Vec::new();
    for (language, mut parts) in by_lang {
        parts.sort_by_key(|d| d.descriptor_number);
        parts.dedup_by_key(|d| d.descriptor_number);
        let mut text = String::new();
        let mut run: Vec<u8> = Vec::new();
        let mut selector: Vec<u8> = Vec::new();
        for part in &parts {
            let bytes = part.text.as_bytes();
            let own = bytes.get(..selector_len(bytes)).unwrap_or_default();
            if run.is_empty() {
                selector = own.to_vec();
                run.extend_from_slice(bytes);
            } else if own.is_empty() || own == selector.as_slice() {
                run.extend_from_slice(bytes.get(own.len()..).unwrap_or_default());
            } else {
                text.push_str(&decode(&run));
                run.clear();
                selector = own.to_vec();
                run.extend_from_slice(bytes);
            }
        }
        text.push_str(&decode(&run));
        for part in &parts {
            for item in &part.items {
                let (d, i) = (item.description.decode(), item.item.decode());
                let (d, i) = (d.trim(), i.trim());
                if d.is_empty() && i.is_empty() {
                    continue;
                }
                if !text.is_empty() {
                    text.push('\n');
                }
                if d.is_empty() {
                    text.push_str(i);
                } else {
                    text.push_str(d);
                    text.push_str(": ");
                    text.push_str(i);
                }
            }
        }
        out.push((language, text));
    }
    out
}

/// XMLTV category for DVB content nibbles (EN 300 468 table 29), in English. Unknown
/// sub-genres fall back to the genre; user-defined (0xF), undefined (0x0) and the "special
/// characteristics" group (0xB) give none.
#[must_use]
pub fn genre_name(level1: u8, level2: u8) -> Option<&'static str> {
    let names: &[&str] = match level1 {
        0x1 => &[
            "Movie/Drama",
            "Detective/Thriller",
            "Adventure/Western/War",
            "Science fiction/Fantasy/Horror",
            "Comedy",
            "Soap/Melodrama/Folkloric",
            "Romance",
            "Serious/Classical/Religious/Historical movie/Drama",
            "Adult movie/Drama",
        ],
        0x2 => &[
            "News/Current affairs",
            "News/Weather report",
            "News magazine",
            "Documentary",
            "Discussion/Interview/Debate",
        ],
        0x3 => &[
            "Show/Game show",
            "Game show/Quiz/Contest",
            "Variety show",
            "Talk show",
        ],
        0x4 => &[
            "Sports",
            "Special events",
            "Sports magazines",
            "Football/Soccer",
            "Tennis/Squash",
            "Team sports",
            "Athletics",
            "Motor sport",
            "Water sport",
            "Winter sports",
            "Equestrian",
            "Martial sports",
        ],
        0x5 => &[
            "Children's/Youth programmes",
            "Pre-school children's programmes",
            "Entertainment programmes for 6 to 14",
            "Entertainment programmes for 10 to 16",
            "Informational/Educational/School programmes",
            "Cartoons/Puppets",
        ],
        0x6 => &[
            "Music/Ballet/Dance",
            "Rock/Pop",
            "Serious music/Classical music",
            "Folk/Traditional music",
            "Jazz",
            "Musical/Opera",
            "Ballet",
        ],
        0x7 => &[
            "Arts/Culture",
            "Performing arts",
            "Fine arts",
            "Religion",
            "Popular culture/Traditional arts",
            "Literature",
            "Film/Cinema",
            "Experimental film/Video",
            "Broadcasting/Press",
            "New media",
            "Arts/Culture magazines",
            "Fashion",
        ],
        0x8 => &[
            "Social/Political issues/Economics",
            "Magazines/Reports/Documentary",
            "Economics/Social advisory",
            "Remarkable people",
        ],
        0x9 => &[
            "Education/Science/Factual topics",
            "Nature/Animals/Environment",
            "Technology/Natural sciences",
            "Medicine/Physiology/Psychology",
            "Foreign countries/Expeditions",
            "Social/Spiritual sciences",
            "Further education",
            "Languages",
        ],
        0xA => &[
            "Leisure hobbies",
            "Tourism/Travel",
            "Handicraft",
            "Motoring",
            "Fitness and health",
            "Cooking",
            "Advertisement/Shopping",
            "Gardening",
        ],
        _ => return None,
    };
    names
        .get(usize::from(level2))
        .or_else(|| names.first())
        .copied()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_ts::descriptor::{ExtendedEventItem, ServiceDescriptor};
    use gammity_ts::text::Charset;
    use gammity_ts::{DvbString, SdtService};

    // 2026-01-31 00:00:00 UTC.
    const T0: i64 = 1_769_817_600;

    fn spec() -> CollectSpec {
        CollectSpec {
            tables: EpgTables::Both,
            services: None,
            schedule: true,
            days: 7,
            id_map: SourceIdMap::default(),
            limits: CollectLimits::default(),
        }
    }

    fn short(lang: &[u8; 3], name: &str, text: &str) -> gammity_ts::Descriptor {
        KnownDescriptor::ShortEvent(ShortEventDescriptor::new(
            Language(*lang),
            name,
            text,
            Charset::Utf8,
        ))
        .to_descriptor()
        .unwrap()
    }

    fn event(start: i64, secs: u32, title: &str) -> EitEvent {
        EitEvent::new(start, secs, vec![short(b"nld", title, "")])
    }

    #[allow(clippy::too_many_arguments)]
    fn eit(
        table_id: u8,
        service_id: u16,
        version: u8,
        section: u8,
        last: u8,
        segment_last: u8,
        last_table_id: u8,
        events: Vec<EitEvent>,
    ) -> Vec<u8> {
        Eit {
            table_id,
            service_id,
            version,
            current_next: true,
            section_number: section,
            last_section_number: last,
            transport_stream_id: 2,
            original_network_id: 1,
            segment_last_section_number: segment_last,
            last_table_id,
            events,
        }
        .to_section()
        .unwrap()
    }

    fn titles(built: &Built, id: &str) -> Vec<(i64, String)> {
        built
            .data
            .channel(id)
            .unwrap()
            .programmes
            .iter()
            .map(|p| (p.start - T0, p.primary_title().unwrap_or("").to_owned()))
            .collect()
    }

    #[test]
    fn present_following_and_schedule_merge_and_duplicates_are_ignored() {
        let mut c = EitCollector::new(spec());
        let pf = eit(
            EIT_PF_ACTUAL,
            10,
            0,
            0,
            1,
            1,
            EIT_PF_ACTUAL,
            vec![event(T0, 1800, "Journaal (live)")],
        );
        let sched = eit(
            EIT_SCHEDULE_ACTUAL,
            10,
            3,
            0,
            0,
            0,
            EIT_SCHEDULE_ACTUAL,
            vec![
                event(T0, 1800, "Journaal"),
                event(T0 + 1800, 3600, "Één tegen allen"),
            ],
        );
        assert_eq!(c.push(EIT_PID, &pf), Pushed::Changed);
        assert_eq!(c.push(EIT_PID, &sched), Pushed::Changed);
        assert_eq!(c.push(EIT_PID, &sched), Pushed::Ignored);
        let built = c.build(T0 + 60);
        // Same event id: present/following wins. Non-ASCII survives.
        assert_eq!(
            titles(&built, "10.2.1"),
            vec![
                (0, "Journaal (live)".into()),
                (1800, "Één tegen allen".into())
            ]
        );
        assert_eq!(
            built.data.channel("10.2.1").unwrap().channel.primary_name(),
            Some("Service 10")
        );
        let stats = c.stats();
        assert_eq!((stats.services, stats.schedule_complete), (1, 1));

        // A new version replaces the sub-table.
        let v4 = eit(
            EIT_SCHEDULE_ACTUAL,
            10,
            4,
            0,
            0,
            0,
            EIT_SCHEDULE_ACTUAL,
            vec![event(T0 + 7200, 600, "Nieuw")],
        );
        assert_eq!(c.push(EIT_PID, &v4), Pushed::Changed);
        let built = c.build(T0 + 60);
        assert_eq!(
            titles(&built, "10.2.1"),
            vec![(0, "Journaal (live)".into()), (7200, "Nieuw".into())]
        );
        assert_eq!(c.stats().stored_events, 2);
    }

    #[test]
    fn schedule_is_complete_only_when_every_segment_is_in() {
        let mut c = EitCollector::new(spec());
        // Two tables (0x50, 0x51); 0x50 has segments 0 (sections 0..=1) and 1 (section 8).
        let s = |tid, n, last, seg_last| {
            eit(
                tid,
                7,
                0,
                n,
                last,
                seg_last,
                0x51,
                vec![event(T0 + i64::from(n) * 60, 60, "x")],
            )
        };
        c.push(EIT_PID, &s(0x50, 0, 8, 1));
        assert_eq!(c.stats().schedule_complete, 0);
        c.push(EIT_PID, &s(0x50, 8, 8, 8));
        c.push(EIT_PID, &s(0x51, 0, 0, 0));
        assert_eq!(c.stats().schedule_complete, 0, "section 1 missing");
        c.push(EIT_PID, &s(0x50, 1, 8, 1));
        let stats = c.stats();
        assert_eq!(
            (stats.services_with_schedule, stats.schedule_complete),
            (1, 1)
        );
    }

    #[test]
    fn filters_tables_services_and_the_window() {
        let mut only_actual = spec();
        only_actual.tables = EpgTables::Actual;
        only_actual.services = Some([10].into_iter().collect());
        only_actual.days = 1;
        only_actual.schedule = false;
        let mut c = EitCollector::new(only_actual);
        let other = eit(
            EIT_PF_OTHER,
            10,
            0,
            0,
            1,
            1,
            EIT_PF_OTHER,
            vec![event(T0, 60, "o")],
        );
        assert_eq!(c.push(EIT_PID, &other), Pushed::Ignored);
        let wrong_service = eit(EIT_PF_ACTUAL, 11, 0, 0, 1, 1, EIT_PF_ACTUAL, vec![]);
        assert_eq!(c.push(EIT_PID, &wrong_service), Pushed::Ignored);
        let sched = eit(0x50, 10, 0, 0, 0, 0, 0x50, vec![event(T0, 60, "s")]);
        assert_eq!(c.push(EIT_PID, &sched), Pushed::Ignored, "schedule: false");
        let pf = eit(
            EIT_PF_ACTUAL,
            10,
            0,
            0,
            1,
            1,
            EIT_PF_ACTUAL,
            vec![
                event(T0 - 5 * 3600, 60, "old"),
                event(T0 + 2 * DAY_S, 60, "far"),
            ],
        );
        assert_eq!(c.push(EIT_PID, &pf), Pushed::Changed);
        let built = c.build(T0);
        assert!(titles(&built, "10.2.1").is_empty(), "outside the window");
    }

    #[test]
    fn texts_genres_ratings_and_names() {
        let mut c = EitCollector::new(spec());
        let ext = ExtendedEventDescriptor::split(
            Language(*b"dut"),
            &"Een lange beschrijving met ë. ".repeat(20),
            Charset::Utf8,
        );
        assert!(ext.len() > 1);
        let mut descriptors = vec![short(b"dut", "Titel", "Aflevering 3")];
        descriptors.extend(ext.iter().map(|x| {
            KnownDescriptor::ExtendedEvent(x.clone())
                .to_descriptor()
                .unwrap()
        }));
        descriptors.push(
            KnownDescriptor::Content(vec![
                ContentEntry {
                    level1: 0x2,
                    level2: 0x0,
                    user_byte: 0,
                },
                ContentEntry {
                    level1: 0xF,
                    level2: 0x1,
                    user_byte: 0,
                },
            ])
            .to_descriptor()
            .unwrap(),
        );
        descriptors.push(
            KnownDescriptor::ParentalRating(vec![ParentalRatingEntry {
                country: *b"NLD",
                rating: 9,
            }])
            .to_descriptor()
            .unwrap(),
        );
        let e = EitEvent::new(T0, 1800, descriptors);
        c.push(
            EIT_PID,
            &eit(EIT_PF_ACTUAL, 5, 0, 0, 1, 1, EIT_PF_ACTUAL, vec![e]),
        );
        let sdt = Sdt {
            actual: true,
            transport_stream_id: 2,
            original_network_id: 1,
            version: 0,
            current_next: true,
            section_number: 0,
            last_section_number: 0,
            services: vec![SdtService {
                service_id: 5,
                eit_schedule: true,
                eit_present_following: true,
                running_status: 4,
                free_ca_mode: false,
                descriptors: vec![
                    KnownDescriptor::Service(ServiceDescriptor::new(
                        1,
                        "NPO",
                        "NPO 1 HD",
                        Charset::Utf8,
                    ))
                    .to_descriptor()
                    .unwrap(),
                ],
            }],
        }
        .to_section()
        .unwrap();
        assert_eq!(c.push(SDT_PID, &sdt), Pushed::Changed);
        assert_eq!(c.push(SDT_PID, &sdt), Pushed::Ignored);
        let built = c.build(T0);
        let ch = built.data.channel("5.2.1").unwrap();
        assert_eq!(ch.channel.primary_name(), Some("NPO 1 HD"));
        assert_eq!(
            ch.channel
                .service
                .as_ref()
                .and_then(|s| s.provider.as_deref()),
            Some("NPO")
        );
        let p = &ch.programmes[0];
        assert_eq!(p.titles[0].lang.as_deref(), Some("nl"));
        assert_eq!(&*p.sub_titles[0].text, "Aflevering 3");
        assert_eq!(
            &*p.descs[0].text,
            "Een lange beschrijving met ë. ".repeat(20).trim()
        );
        assert_eq!(
            p.categories.iter().map(|c| &*c.text).collect::<Vec<_>>(),
            vec!["News/Current affairs"]
        );
        assert_eq!(p.rating.as_ref().map(|r| &*r.value), Some("12"));
    }

    #[test]
    fn extended_parts_without_selector_continue_the_first_table() {
        let mk = |n: u8, text: Vec<u8>| ExtendedEventDescriptor {
            descriptor_number: n,
            last_descriptor_number: 1,
            language: Language(*b"eng"),
            items: if n == 1 {
                vec![ExtendedEventItem {
                    description: DvbString(b"Director".to_vec()),
                    item: DvbString(b"Someone".to_vec()),
                }]
            } else {
                Vec::new()
            },
            text: DvbString(text),
        };
        // UTF-8 "é" split over two descriptors; the second has no selector.
        let a = mk(0, vec![0x15, b'C', b'a', b'f', 0xC3]);
        let b = mk(1, vec![0xA9, b'!']);
        let joined = join_extended(&[b, a]);
        assert_eq!(joined[0].1, "Café!\nDirector: Someone");
    }

    #[test]
    fn limits_and_garbage() {
        let mut s = spec();
        s.limits.max_services = 1;
        s.limits.max_events = 1;
        let mut c = EitCollector::new(s);
        let pf = |sid| {
            eit(
                EIT_PF_ACTUAL,
                sid,
                0,
                0,
                1,
                1,
                EIT_PF_ACTUAL,
                vec![event(T0, 60, "a"), event(T0 + 60, 60, "b")],
            )
        };
        assert_eq!(c.push(EIT_PID, &pf(1)), Pushed::Changed);
        assert_eq!(c.push(EIT_PID, &pf(2)), Pushed::Limited);
        let built = c.build(T0);
        assert_eq!(built.data.event_count(), 1);
        assert_eq!(built.warnings.len(), 2, "{:?}", built.warnings);
        // Bad CRC, truncated sections and wrong tables are invalid, not panics.
        let mut bad = pf(1);
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        assert_eq!(c.push(EIT_PID, &bad), Pushed::Invalid);
        for n in 0..bad.len() {
            let _ = c.push(EIT_PID, &bad[..n]);
            let _ = c.push(SDT_PID, &bad[..n]);
        }
        assert_eq!(c.push(0x100, &pf(1)), Pushed::Invalid);
    }

    #[test]
    fn id_maps_apply_to_the_default_template() {
        let mut s = spec();
        s.id_map.source.insert("10.2.1".into(), "npo1".into());
        s.id_map.global.insert("npo1".into(), "npo1.nl".into());
        let mut c = EitCollector::new(s);
        c.push(
            EIT_PID,
            &eit(
                EIT_PF_ACTUAL,
                10,
                0,
                0,
                1,
                1,
                EIT_PF_ACTUAL,
                vec![event(T0, 60, "a")],
            ),
        );
        let built = c.build(T0);
        let ch = built.data.channel("npo1.nl").unwrap();
        assert_eq!(ch.channel.service.as_ref().map(|s| s.service_id), Some(10));
    }

    #[test]
    fn genre_names() {
        assert_eq!(genre_name(0x1, 0x4), Some("Comedy"));
        assert_eq!(genre_name(0x4, 0xE), Some("Sports"), "unknown sub-genre");
        assert_eq!(genre_name(0x0, 0x0), None);
        assert_eq!(genre_name(0xF, 0x0), None);
    }
}
