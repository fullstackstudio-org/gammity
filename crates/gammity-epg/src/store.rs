//! [`EpgStore`]: the shared in-memory EPG.
//!
//! The store holds, per source, the channels and their programmes, plus a status record. It
//! is the one place the dashboard, the EIT generator (task 4.2) and the XMLTV exports (task
//! 4.5) read from. Loaders (XMLTV now, EIT from the signal later) write to it through
//! [`EpgStore::publish`], [`EpgStore::mark_checked`] and [`EpgStore::fail`].
//!
//! Data is swapped per source as a whole and only on success: a failed refresh leaves the
//! previous data in place and only changes the status. Consumers that follow one channel call
//! [`EpgStore::watch`] and are woken when that channel's data actually changes.
//!
//! The lock is held only to clone `Arc`s or to swap one; no parsing or I/O happens under it.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError, RwLock};

use gammity_config::model::EpgSourceType;
use tokio::sync::watch;

use crate::model::{ChannelSnapshot, NowNext, Programme, clean_overlaps};
use crate::xmltv::Parsed;

/// A channel as seen by watchers: `None` while the source has no such channel.
pub type ChannelWatch = watch::Receiver<Option<Arc<ChannelSnapshot>>>;

/// The channels and programmes one source delivered.
#[derive(Debug, Clone, Default)]
pub struct SourceData {
    channels: HashMap<Arc<str>, Arc<ChannelSnapshot>>,
    events: usize,
}

impl SourceData {
    /// Builds source data from a parsed document: sorts the programmes of every channel and
    /// removes overlaps.
    #[must_use]
    pub fn from_parsed(parsed: Parsed) -> Self {
        let mut channels: HashMap<Arc<str>, ChannelSnapshot> = parsed
            .channels
            .into_iter()
            .map(|c| {
                let id = Arc::clone(&c.id);
                (
                    id,
                    ChannelSnapshot {
                        channel: c,
                        programmes: Arc::from(Vec::new()),
                    },
                )
            })
            .collect();
        let mut events = 0;
        for (id, mut programmes) in parsed.programmes {
            clean_overlaps(&mut programmes);
            events += programmes.len();
            channels
                .entry(Arc::clone(&id))
                .or_insert_with(|| ChannelSnapshot {
                    channel: crate::model::Channel::bare(id),
                    programmes: Arc::from(Vec::new()),
                })
                .programmes = Arc::from(programmes);
        }
        Self {
            channels: channels
                .into_iter()
                .map(|(id, snapshot)| (id, Arc::new(snapshot)))
                .collect(),
            events,
        }
    }

    /// Builds source data from finished channels (programmes sorted and without overlaps).
    #[must_use]
    pub fn from_snapshots(snapshots: Vec<ChannelSnapshot>) -> Self {
        let events = snapshots.iter().map(|s| s.programmes.len()).sum();
        Self {
            channels: snapshots
                .into_iter()
                .map(|s| (Arc::clone(&s.channel.id), Arc::new(s)))
                .collect(),
            events,
        }
    }

    /// Keeps the programmes of `old` that have already ended (before `now`, within the days
    /// `past_days` allows for the channel) in this fresh data, so a refresh of a source whose
    /// file only lists what is still to come does not forget what an archive can replay.
    ///
    /// Only channels with a past demand are touched and only programmes inside that window
    /// are carried, so the memory stays bounded by `past_days` per demanded channel. A
    /// programme of the new data wins over an old one that overlaps it.
    pub fn carry_over_past(&mut self, old: &SourceData, past_days: impl Fn(&str) -> u32, now: i64) {
        for (id, snapshot) in &mut self.channels {
            let days = past_days(id);
            if days == 0 {
                continue;
            }
            let cutoff = now - i64::from(days) * crate::demand::DAY_S;
            let Some(before) = old.channel(id) else {
                continue;
            };
            let mut merged: Vec<Programme> = before
                .programmes
                .iter()
                .filter(|p| p.stop <= now && p.stop > cutoff)
                .cloned()
                .collect();
            if merged.is_empty() {
                continue;
            }
            // Old first, new after: on a clash the stable sort leaves the new one later, and
            // the overlap cleaning cuts the old one short.
            merged.extend(
                snapshot
                    .programmes
                    .iter()
                    .filter(|p| p.stop > cutoff)
                    .cloned(),
            );
            clean_overlaps(&mut merged);
            self.events = self.events + merged.len() - snapshot.programmes.len();
            *snapshot = Arc::new(ChannelSnapshot {
                channel: snapshot.channel.clone(),
                programmes: Arc::from(merged),
            });
        }
    }

    /// Number of channels.
    #[must_use]
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Number of programmes over all channels.
    #[must_use]
    pub fn event_count(&self) -> usize {
        self.events
    }

    /// One channel.
    #[must_use]
    pub fn channel(&self, id: &str) -> Option<&Arc<ChannelSnapshot>> {
        self.channels.get(id)
    }

    /// All channels, in no particular order.
    pub fn channels(&self) -> impl Iterator<Item = &Arc<ChannelSnapshot>> {
        self.channels.values()
    }
}

/// How the last refresh of a source went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    /// No refresh has finished yet.
    Pending,
    /// The last refresh succeeded.
    Ok,
    /// The last refresh failed; the data of the last success (if any) is still served.
    Error,
}

/// Static facts about a source, set when it is registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// Source id.
    pub id: String,
    /// Source type.
    pub kind: EpgSourceType,
    /// Where the data comes from, without credentials.
    pub location: String,
    /// Refresh interval in seconds.
    pub refresh_s: u32,
}

/// The status of one source, for the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStatus {
    /// Static facts.
    pub info: SourceInfo,
    /// Outcome of the last refresh.
    pub state: SourceState,
    /// A refresh is running now.
    pub refreshing: bool,
    /// Unix time the last refresh started.
    pub last_attempt: Option<i64>,
    /// Unix time of the last refresh that succeeded (also when nothing had changed).
    pub last_success: Option<i64>,
    /// Message of the last failure; cleared by the next success.
    pub last_error: Option<String>,
    /// Unix time of the last failure.
    pub last_error_at: Option<i64>,
    /// Unix time the next refresh is planned.
    pub next_refresh: Option<i64>,
    /// Channels in the data currently served.
    pub channels: usize,
    /// Programmes in the data currently served.
    pub events: usize,
    /// Times new data was published.
    pub loads: u64,
    /// Notes about the data currently served (capped).
    pub warnings: Vec<String>,
    /// Collection state of an `eit` source.
    pub eit: Option<EitStatus>,
}

/// How an `eit` source collects its data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EitStatus {
    /// Id of the input the sections come from, while one is tapped.
    pub input: Option<String>,
    /// Services with EIT data.
    pub services: usize,
    /// Services that have schedule tables.
    pub services_with_schedule: usize,
    /// Services whose schedule is complete (every segment received).
    pub schedule_complete: usize,
    /// Events held while collecting (before the window and the event limit).
    pub stored_events: usize,
    /// New sections stored.
    pub sections: u64,
    /// Malformed sections (bad CRC, truncated).
    pub invalid_sections: u64,
    /// Sections lost because collection fell behind, or dropped by a limit.
    pub dropped_sections: u64,
    /// Unix time the last new section arrived.
    pub last_section: Option<i64>,
}

#[derive(Debug)]
struct SourceEntry {
    position: usize,
    status: SourceStatus,
    data: Arc<SourceData>,
}

type WatchKey = (String, String);

#[derive(Debug, Default)]
struct State {
    sources: BTreeMap<String, SourceEntry>,
    watchers: HashMap<WatchKey, watch::Sender<Option<Arc<ChannelSnapshot>>>>,
    next_position: usize,
}

/// One channel of one source, as listed by the API.
#[derive(Debug, Clone)]
pub struct ChannelEntry {
    /// Id of the source.
    pub source: String,
    /// The channel and its programmes.
    pub snapshot: Arc<ChannelSnapshot>,
}

/// The shared EPG. Cheap to clone; clones share the data.
#[derive(Debug, Clone)]
pub struct EpgStore {
    state: Arc<RwLock<State>>,
    changes: Arc<watch::Sender<u64>>,
}

impl Default for EpgStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EpgStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::default(),
            changes: Arc::new(watch::channel(0).0),
        }
    }

    /// A receiver that is notified whenever the data or the outcome of a refresh of any source
    /// changes (new data, a source removed, a refresh that failed or found nothing new). The
    /// value is a counter without meaning of its own. XMLTV exports use it to know when to
    /// build again.
    #[must_use]
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn bump(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a source, or updates its static facts; data and status of an existing source stay.
    pub fn register(&self, info: SourceInfo) {
        let mut state = self.write();
        let position = state.next_position;
        match state.sources.get_mut(&info.id) {
            Some(entry) => entry.status.info = info,
            None => {
                state.next_position += 1;
                state.sources.insert(
                    info.id.clone(),
                    SourceEntry {
                        position,
                        status: SourceStatus {
                            info,
                            state: SourceState::Pending,
                            refreshing: false,
                            last_attempt: None,
                            last_success: None,
                            last_error: None,
                            last_error_at: None,
                            next_refresh: None,
                            channels: 0,
                            events: 0,
                            loads: 0,
                            warnings: Vec::new(),
                            eit: None,
                        },
                        data: Arc::new(SourceData::default()),
                    },
                );
            }
        }
        self.bump();
    }

    /// Removes a source and its data; watchers of its channels see `None`.
    pub fn remove_source(&self, id: &str) {
        let mut state = self.write();
        if state.sources.remove(id).is_some() {
            for ((source, _), tx) in &state.watchers {
                if source == id {
                    tx.send_if_modified(|v| v.take().is_some());
                }
            }
            state.watchers.retain(|_, tx| tx.receiver_count() > 0);
            self.bump();
        }
    }

    /// Marks a refresh as started or finished.
    pub fn set_refreshing(&self, id: &str, refreshing: bool, now: i64) {
        if let Some(entry) = self.write().sources.get_mut(id) {
            entry.status.refreshing = refreshing;
            if refreshing {
                entry.status.last_attempt = Some(now);
            }
        }
    }

    /// Records when the next refresh is planned.
    pub fn set_next_refresh(&self, id: &str, at: Option<i64>) {
        if let Some(entry) = self.write().sources.get_mut(id) {
            entry.status.next_refresh = at;
        }
    }

    /// Replaces the data of a source after a successful refresh and wakes the watchers of the
    /// channels whose data changed.
    pub fn publish(&self, id: &str, data: SourceData, warnings: Vec<String>, now: i64) {
        let data = Arc::new(data);
        let mut state = self.write();
        let Some(entry) = state.sources.get_mut(id) else {
            return;
        };
        self.bump();
        entry.data = Arc::clone(&data);
        let status = &mut entry.status;
        status.state = SourceState::Ok;
        status.refreshing = false;
        status.last_success = Some(now);
        status.last_error = None;
        status.channels = data.channel_count();
        status.events = data.event_count();
        status.loads += 1;
        status.warnings = warnings;
        state.watchers.retain(|_, tx| tx.receiver_count() > 0);
        for ((source, channel), tx) in &state.watchers {
            if source != id {
                continue;
            }
            let new = data.channel(channel).cloned();
            tx.send_if_modified(|old| {
                if same_snapshot(old.as_ref(), new.as_ref()) {
                    false
                } else {
                    *old = new;
                    true
                }
            });
        }
    }

    /// Replaces the collection state of an `eit` source.
    pub fn set_eit_status(&self, id: &str, eit: EitStatus) {
        if let Some(entry) = self.write().sources.get_mut(id) {
            entry.status.eit = Some(eit);
        }
    }

    /// Records a successful refresh that found the document unchanged.
    pub fn mark_checked(&self, id: &str, now: i64) {
        let mut changed = false;
        if let Some(entry) = self.write().sources.get_mut(id) {
            let status = &mut entry.status;
            changed = status.state != SourceState::Ok;
            status.state = SourceState::Ok;
            status.refreshing = false;
            status.last_success = Some(now);
            status.last_error = None;
        }
        if changed {
            self.bump();
        }
    }

    /// Records a failed refresh. The data of the last success stays.
    pub fn fail(&self, id: &str, error: String, now: i64) {
        let mut changed = false;
        if let Some(entry) = self.write().sources.get_mut(id) {
            let status = &mut entry.status;
            changed = status.state != SourceState::Error;
            status.state = SourceState::Error;
            status.refreshing = false;
            status.last_error = Some(error);
            status.last_error_at = Some(now);
        }
        if changed {
            self.bump();
        }
    }

    /// The status of every source, in the order they were registered.
    #[must_use]
    pub fn sources(&self) -> Vec<SourceStatus> {
        let state = self.read();
        let mut all: Vec<_> = state.sources.values().collect();
        all.sort_by_key(|e| e.position);
        all.into_iter().map(|e| e.status.clone()).collect()
    }

    /// The status of one source.
    #[must_use]
    pub fn source(&self, id: &str) -> Option<SourceStatus> {
        self.read().sources.get(id).map(|e| e.status.clone())
    }

    /// All channels of one source, or of every source (in registration order) when `source`
    /// is `None`; sorted by id inside a source. `None` when the named source does not exist.
    #[must_use]
    pub fn channels(&self, source: Option<&str>) -> Option<Vec<ChannelEntry>> {
        let state = self.read();
        let mut selected: Vec<(&String, &SourceEntry)> = match source {
            Some(id) => vec![state.sources.get_key_value(id)?],
            None => state.sources.iter().collect(),
        };
        selected.sort_by_key(|(_, e)| e.position);
        let mut out = Vec::new();
        for (id, entry) in selected {
            let mut snapshots: Vec<_> = entry.data.channels().cloned().collect();
            snapshots.sort_by(|a, b| a.channel.id.cmp(&b.channel.id));
            out.extend(snapshots.into_iter().map(|snapshot| ChannelEntry {
                source: id.clone(),
                snapshot,
            }));
        }
        Some(out)
    }

    /// One channel of a source.
    #[must_use]
    pub fn channel(&self, source: &str, channel: &str) -> Option<Arc<ChannelSnapshot>> {
        self.read()
            .sources
            .get(source)?
            .data
            .channel(channel)
            .cloned()
    }

    /// The first source (in registration order) that has `channel`.
    #[must_use]
    pub fn find_channel(&self, channel: &str) -> Option<(String, Arc<ChannelSnapshot>)> {
        let state = self.read();
        let mut all: Vec<_> = state.sources.iter().collect();
        all.sort_by_key(|(_, e)| e.position);
        all.into_iter().find_map(|(id, e)| {
            e.data
                .channel(channel)
                .map(|snapshot| (id.clone(), Arc::clone(snapshot)))
        })
    }

    /// The programme on air at `at` and the one after it, for a channel of a source.
    #[must_use]
    pub fn now_next(&self, source: &str, channel: &str, at: i64) -> Option<NowNext> {
        Some(self.channel(source, channel)?.now_next(at))
    }

    /// The data of a source as it is now.
    #[must_use]
    pub fn data(&self, id: &str) -> Option<Arc<SourceData>> {
        self.read().sources.get(id).map(|e| Arc::clone(&e.data))
    }

    /// The programmes of a channel that overlap `[from, to)` (Unix seconds), in start order, or
    /// `None` when the source or channel does not exist (yet). Reads the current snapshot; the
    /// lock is held only to clone it.
    #[must_use]
    pub fn programmes_between(
        &self,
        source: &str,
        channel: &str,
        from: i64,
        to: i64,
    ) -> Option<Vec<crate::model::Programme>> {
        Some(
            self.channel(source, channel)?
                .overlapping(from, to)
                .to_vec(),
        )
    }

    /// Follows one channel of one source: the receiver holds the channel as it is now (`None`
    /// when the source or channel does not exist yet) and is notified when its data changes.
    ///
    /// The channel does not have to exist yet, so consumers can subscribe before the first
    /// load.
    #[must_use]
    pub fn watch(&self, source: &str, channel: &str) -> ChannelWatch {
        let mut state = self.write();
        state.watchers.retain(|_, tx| tx.receiver_count() > 0);
        let key = (source.to_owned(), channel.to_owned());
        if let Some(tx) = state.watchers.get(&key) {
            return tx.subscribe();
        }
        let current = state
            .sources
            .get(source)
            .and_then(|e| e.data.channel(channel).cloned());
        let (tx, rx) = watch::channel(current);
        state.watchers.insert(key, tx);
        rx
    }
}

/// Whether two channel states are the same data (cheap pointer check first).
fn same_snapshot(a: Option<&Arc<ChannelSnapshot>>, b: Option<&Arc<ChannelSnapshot>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::model::{Channel, LangText, Programme};

    fn programme(channel: &Arc<str>, start: i64, stop: i64, title: &str) -> Programme {
        Programme {
            channel: Arc::clone(channel),
            start,
            stop,
            titles: Box::new([LangText {
                lang: None,
                text: title.into(),
            }]),
            sub_titles: Box::default(),
            descs: Box::default(),
            categories: Box::default(),
            rating: None,
            episode_nums: Box::default(),
        }
    }

    fn data(id: &str, programmes: Vec<Programme>) -> SourceData {
        let id: Arc<str> = Arc::from(id);
        SourceData::from_parsed(Parsed {
            channels: vec![Channel::bare(Arc::clone(&id))],
            programmes: HashMap::from([(id, programmes)]),
            ..Parsed::default()
        })
    }

    fn info(id: &str) -> SourceInfo {
        SourceInfo {
            id: id.to_owned(),
            kind: EpgSourceType::Xmltv,
            location: "/x".to_owned(),
            refresh_s: 600,
        }
    }

    #[test]
    fn failed_refresh_keeps_the_previous_data() {
        let store = EpgStore::new();
        store.register(info("a"));
        let c: Arc<str> = Arc::from("c");
        store.publish("a", data("c", vec![programme(&c, 0, 10, "x")]), vec![], 100);
        store.fail("a", "boom".to_owned(), 200);
        let status = store.source("a").unwrap();
        assert_eq!(status.state, SourceState::Error);
        assert_eq!(status.last_error.as_deref(), Some("boom"));
        assert_eq!(status.last_success, Some(100));
        assert_eq!((status.channels, status.events), (1, 1));
        assert!(store.channel("a", "c").is_some());
        // The next success clears the error.
        store.mark_checked("a", 300);
        let status = store.source("a").unwrap();
        assert_eq!(status.state, SourceState::Ok);
        assert_eq!(status.last_error, None);
    }

    #[test]
    fn watchers_wake_only_for_changed_channels() {
        let store = EpgStore::new();
        store.register(info("a"));
        let c: Arc<str> = Arc::from("c");
        let mut rx = store.watch("a", "c");
        assert!(rx.borrow().is_none());
        store.publish("a", data("c", vec![programme(&c, 0, 10, "x")]), vec![], 1);
        assert!(rx.has_changed().unwrap());
        assert_eq!(rx.borrow_and_update().as_ref().unwrap().programmes.len(), 1);
        // The same content again: no wake-up.
        store.publish("a", data("c", vec![programme(&c, 0, 10, "x")]), vec![], 2);
        assert!(!rx.has_changed().unwrap());
        // Different content: woken.
        store.publish("a", data("c", vec![programme(&c, 0, 10, "y")]), vec![], 3);
        assert!(rx.has_changed().unwrap());
        // Removing the source empties the channel.
        rx.borrow_and_update();
        store.remove_source("a");
        assert!(rx.has_changed().unwrap());
        assert!(rx.borrow_and_update().is_none());
    }

    #[test]
    fn channels_are_listed_per_source_in_registration_order() {
        let store = EpgStore::new();
        store.register(info("b"));
        store.register(info("a"));
        store.publish("b", data("z", vec![]), vec![], 1);
        store.publish("a", data("y", vec![]), vec![], 1);
        let all = store.channels(None).unwrap();
        let ids: Vec<_> = all
            .iter()
            .map(|e| (e.source.as_str(), &*e.snapshot.channel.id))
            .collect();
        assert_eq!(ids, vec![("b", "z"), ("a", "y")]);
        assert!(store.channels(Some("nope")).is_none());
        assert_eq!(store.find_channel("y").unwrap().0, "a");
        assert_eq!(
            store
                .sources()
                .iter()
                .map(|s| s.info.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "a"]
        );
    }

    fn titles(list: &[crate::model::Programme]) -> Vec<&str> {
        list.iter().filter_map(|p| p.primary_title()).collect()
    }

    #[test]
    fn a_refresh_keeps_the_ended_programmes_inside_the_past_window() {
        let store = EpgStore::new();
        store.register(info("a"));
        let c: Arc<str> = Arc::from("c");
        let now = 10 * 86_400;
        let day = 86_400;
        store.publish(
            "a",
            data(
                "c",
                vec![
                    programme(&c, now - 4 * day, now - 4 * day + 100, "four days ago"),
                    programme(&c, now - 2 * day, now - 2 * day + 100, "two days ago"),
                    programme(&c, now - 100, now + 100, "running"),
                ],
            ),
            vec![],
            now - 50,
        );
        // The next file only lists what is still to come.
        let mut fresh = data(
            "c",
            vec![
                programme(&c, now - 100, now + 100, "running"),
                programme(&c, now + 100, now + 200, "next"),
            ],
        );
        let old = store.data("a").unwrap();
        fresh.carry_over_past(&old, |_| 3, now);
        assert_eq!(fresh.event_count(), 3);
        store.publish("a", fresh, vec![], now);
        let kept = store.programmes_between("a", "c", 0, now + 1000).unwrap();
        assert_eq!(titles(&kept), ["two days ago", "running", "next"]);
        assert_eq!(store.source("a").unwrap().events, 3);

        // Without a past demand nothing is carried over; carrying is repeatable and the
        // window moves on (the programme of two days ago has left).
        let mut again = data("c", vec![programme(&c, now + 100, now + 200, "next")]);
        again.carry_over_past(&store.data("a").unwrap(), |_| 0, now);
        assert_eq!(again.event_count(), 1);
        let mut later = data(
            "c",
            vec![programme(&c, now + day + 100, now + day + 200, "next day")],
        );
        later.carry_over_past(&store.data("a").unwrap(), |_| 3, now + 2 * day);
        let list = later.channel("c").unwrap();
        assert_eq!(
            list.programmes
                .iter()
                .filter_map(|p| p.primary_title())
                .collect::<Vec<_>>(),
            ["running", "next", "next day"],
            "{list:?}"
        );
    }

    #[test]
    fn a_new_programme_wins_over_a_carried_one_that_overlaps_it() {
        let c: Arc<str> = Arc::from("c");
        let old = data("c", vec![programme(&c, 100, 300, "old")]);
        let mut fresh = data("c", vec![programme(&c, 200, 600, "new")]);
        fresh.carry_over_past(&old, |_| 1, 400);
        let list = fresh.channel("c").unwrap();
        let got: Vec<_> = list
            .programmes
            .iter()
            .map(|p| (p.primary_title().unwrap(), p.start, p.stop))
            .collect();
        assert_eq!(got, [("old", 100, 200), ("new", 200, 600)]);
    }

    #[test]
    fn range_query_returns_the_programmes_that_overlap() {
        let store = EpgStore::new();
        store.register(info("a"));
        let c: Arc<str> = Arc::from("c");
        store.publish(
            "a",
            data(
                "c",
                vec![
                    programme(&c, 100, 200, "one"),
                    programme(&c, 200, 300, "two"),
                    programme(&c, 400, 500, "three"),
                ],
            ),
            vec![],
            1,
        );
        let q = |from, to| store.programmes_between("a", "c", from, to).unwrap();
        assert_eq!(titles(&q(0, 1000)), ["one", "two", "three"]);
        // Inside one programme.
        assert_eq!(titles(&q(150, 160)), ["one"]);
        // Touching ends do not overlap: [200, 300) is exactly "two".
        assert_eq!(titles(&q(200, 300)), ["two"]);
        assert_eq!(titles(&q(100, 200)), ["one"]);
        // A gap between programmes, and before or after everything.
        assert!(q(300, 400).is_empty());
        assert!(q(0, 100).is_empty());
        assert!(q(500, 900).is_empty());
        // One second into the next programme.
        assert_eq!(titles(&q(199, 201)), ["one", "two"]);
        // Empty and inverted ranges give nothing.
        assert!(q(150, 150).is_empty());
        assert!(q(300, 100).is_empty());
        // An unknown source or channel is `None`, not an empty list.
        assert!(store.programmes_between("a", "nope", 0, 10).is_none());
        assert!(store.programmes_between("nope", "c", 0, 10).is_none());
    }
}
