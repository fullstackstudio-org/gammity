//! Section taps: the SDT and EIT sections of a source, for EPG extraction (task 4.4).
//!
//! A tap is one extra subscriber of a shared source (see [`SourceRegistry`]). It runs as its
//! own task next to the stream tasks, so it never touches their packet path: the source bus
//! hands every subscriber the same refcounted chunks, and a subscriber that falls behind only
//! misses chunks itself. The tap looks at the PID of every packet, reassembles the sections of
//! PID 0x11 (SDT actual/other) and 0x12 (EIT), and passes on only the sections that are new:
//! a carousel repeats the same sections all the time, and a section whose header and CRC were
//! passed on before is dropped right there. What remains goes out on a bounded broadcast
//! channel; a receiver that cannot keep up loses the oldest sections, which is counted.
//!
//! [`SectionTaps`] shares taps: every subscription to a source with the same [`SourceKey`]
//! (several EPG sources reading the same input, or an MPTS shared by several streams) uses
//! one tap task. The task stops when the last [`SectionSubscription`] is dropped.
//!
//! Because the tap suppresses repeats, a receiver that joins late or lost sections to an
//! overflow would wait for the next version of every table. Both cases ask the tap to forget
//! what it passed on, so the next carousel cycle delivers everything again.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};
use gammity_ts::{SectionAssembler, TsPacket};
use tokio::sync::broadcast;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;

use crate::bus::RecvError;
use crate::registry::SourceRegistry;
use crate::source::{Demand, SourceFactory, SourceKey};
use crate::stats::Counter;

/// PID of the SDT (and BAT).
pub const SDT_PID: u16 = 0x11;
/// PID of the EIT.
pub const EIT_PID: u16 = 0x12;

/// Sections a receiver may fall behind before it loses the oldest.
pub const DEFAULT_CAPACITY: usize = 4096;

/// Most section headers the repeat filter remembers; past this it starts over (and passes
/// everything on once more).
const MAX_SEEN: usize = 1 << 18;

/// Wait before a tap subscribes again after its source bus closed.
const RETRY: Duration = Duration::from_millis(500);

/// One complete section from a tap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapSection {
    /// PID it arrived on ([`SDT_PID`] or [`EIT_PID`]).
    pub pid: u16,
    /// The section, from `table_id` up to and including the CRC (not verified).
    pub data: Arc<[u8]>,
}

/// Counters of one tap, shared by its subscriptions.
#[derive(Debug, Default)]
pub struct TapStats {
    /// Sections passed on.
    pub sections: Counter,
    /// Sections dropped as repeats of one passed on before.
    pub repeats: Counter,
    /// Malformed packets or sections the assemblers discarded.
    pub errors: Counter,
}

#[derive(Debug)]
struct TapShared {
    key: SourceKey,
    tx: broadcast::Sender<TapSection>,
    stats: Arc<TapStats>,
    /// Set when a receiver needs every section again (it joined late or overflowed).
    resync: Arc<AtomicBool>,
    /// Stops the task when the last subscription is gone.
    _stop: DropGuard,
}

/// Shares one tap task per source; see the module docs. Cheap to clone.
#[derive(Debug, Clone)]
pub struct SectionTaps {
    registry: SourceRegistry,
    tracker: TaskTracker,
    cancel: CancellationToken,
    capacity: usize,
    taps: Arc<Mutex<HashMap<SourceKey, Weak<TapShared>>>>,
}

impl SectionTaps {
    /// Taps that subscribe through `registry`; their tasks run on `tracker` and stop with
    /// `cancel` (or when nobody uses them any more).
    pub fn new(registry: SourceRegistry, tracker: TaskTracker, cancel: CancellationToken) -> Self {
        Self::with_capacity(registry, tracker, cancel, DEFAULT_CAPACITY)
    }

    /// As [`SectionTaps::new`] with another channel capacity (tests).
    pub fn with_capacity(
        registry: SourceRegistry,
        tracker: TaskTracker,
        cancel: CancellationToken,
        capacity: usize,
    ) -> Self {
        Self {
            registry,
            tracker,
            cancel,
            capacity: capacity.max(1),
            taps: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Subscribes to the sections of `factory`'s source, starting a tap when none runs for
    /// its key. Must be called inside the runtime.
    pub fn subscribe(&self, factory: &Arc<dyn SourceFactory>) -> SectionSubscription {
        let key = factory.key();
        let mut taps = self.taps.lock().unwrap_or_else(PoisonError::into_inner);
        taps.retain(|_, tap| tap.strong_count() > 0);
        if let Some(shared) = taps.get(&key).and_then(Weak::upgrade) {
            let rx = shared.tx.subscribe();
            shared.resync.store(true, Ordering::Relaxed);
            return SectionSubscription {
                shared,
                rx,
                dropped: 0,
            };
        }
        let (tx, rx) = broadcast::channel(self.capacity);
        let stop = self.cancel.child_token();
        let stats = Arc::new(TapStats::default());
        let resync = Arc::new(AtomicBool::new(false));
        let task = TapTask {
            registry: self.registry.clone(),
            factory: Arc::clone(factory),
            tx: tx.clone(),
            stats: Arc::clone(&stats),
            resync: Arc::clone(&resync),
            cancel: stop.clone(),
        };
        self.tracker.spawn(task.run());
        let shared = Arc::new(TapShared {
            key: key.clone(),
            tx,
            stats,
            resync,
            _stop: stop.drop_guard(),
        });
        taps.insert(key, Arc::downgrade(&shared));
        SectionSubscription {
            shared,
            rx,
            dropped: 0,
        }
    }

    /// Number of running taps.
    pub fn len(&self) -> usize {
        self.taps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|t| t.strong_count() > 0)
            .count()
    }

    /// Whether no tap runs.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A receiver of one tap. Dropping the last one of a source stops its tap.
#[derive(Debug)]
pub struct SectionSubscription {
    shared: Arc<TapShared>,
    rx: broadcast::Receiver<TapSection>,
    dropped: u64,
}

impl SectionSubscription {
    /// The next section; `None` when the tap stopped (shutdown).
    pub async fn recv(&mut self) -> Option<TapSection> {
        loop {
            match self.rx.recv().await {
                Ok(section) => return Some(section),
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    self.dropped = self.dropped.saturating_add(n);
                    // The lost sections will not be repeated (they are known to the
                    // repeat filter): have them passed on again.
                    self.shared.resync.store(true, Ordering::Relaxed);
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// Key of the tapped source.
    pub fn key(&self) -> &SourceKey {
        &self.shared.key
    }

    /// Sections this receiver lost because it fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Counters of the tap (shared with the other receivers of the same source).
    pub fn stats(&self) -> &Arc<TapStats> {
        &self.shared.stats
    }
}

/// Identity of a section for the repeat filter: PID, table id, table id extension, the
/// next four bytes (transport stream and network id in an EIT; network id in an SDT),
/// version and section number.
type SeenKey = (u16, u8, u16, u32, u8, u8);

/// The per-packet part: two assemblers and the repeat filter. Pure, so it is tested
/// without a runtime.
#[derive(Debug, Default)]
pub struct SectionFilter {
    sdt: SectionAssembler,
    eit: SectionAssembler,
    /// Last CRC passed on per section identity.
    seen: HashMap<SeenKey, u32>,
    errors_seen: u64,
}

impl SectionFilter {
    /// An empty filter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets which sections were passed on, so every section is passed on once more.
    pub fn forget(&mut self) {
        self.seen.clear();
    }

    /// Forgets partial sections and continuity (the source restarted).
    pub fn reset(&mut self) {
        self.sdt.reset();
        self.eit.reset();
    }

    /// Malformed packets or sections discarded so far.
    pub fn errors(&self) -> u64 {
        self.sdt.errors().saturating_add(self.eit.errors())
    }

    /// Feeds packets; calls `emit` with every new SDT or EIT section. Returns how many
    /// complete sections were dropped as repeats.
    pub fn push<'a, F>(
        &mut self,
        packets: impl Iterator<Item = &'a [u8; TS_PACKET_SIZE]>,
        mut emit: F,
    ) -> u64
    where
        F: FnMut(u16, &[u8]),
    {
        let mut repeats = 0u64;
        for raw in packets {
            if raw[0] != SYNC_BYTE {
                continue;
            }
            let pid = (u16::from(raw[1] & 0x1F) << 8) | u16::from(raw[2]);
            let (assembler, wanted): (&mut SectionAssembler, fn(u8) -> bool) = match pid {
                SDT_PID => (&mut self.sdt, |t| t == 0x42 || t == 0x46),
                EIT_PID => (&mut self.eit, |t| (0x4E..=0x6F).contains(&t)),
                _ => continue,
            };
            let seen = &mut self.seen;
            assembler.push(&TsPacket::new(raw), |section| {
                let Some(&table_id) = section.first() else {
                    return;
                };
                if !wanted(table_id) {
                    return;
                }
                let Some(key) = seen_key(pid, section) else {
                    return;
                };
                let crc = section
                    .len()
                    .checked_sub(4)
                    .and_then(|i| section.get(i..))
                    .and_then(|b| <[u8; 4]>::try_from(b).ok())
                    .map_or(0, u32::from_be_bytes);
                if seen.get(&key) == Some(&crc) {
                    repeats += 1;
                    return;
                }
                if seen.len() >= MAX_SEEN {
                    seen.clear();
                }
                seen.insert(key, crc);
                emit(pid, section);
            });
        }
        repeats
    }

    /// New discarded packets/sections since the last call.
    fn take_errors(&mut self) -> u64 {
        let now = self.errors();
        let new = now.saturating_sub(self.errors_seen);
        self.errors_seen = now;
        new
    }
}

/// The repeat-filter identity of a long section, or `None` when it is too short to be one.
fn seen_key(pid: u16, s: &[u8]) -> Option<SeenKey> {
    let b = |i: usize| s.get(i).copied();
    let ext = u16::from_be_bytes([b(3)?, b(4)?]);
    let version = (b(5)? >> 1) & 0x1F;
    let section_number = b(6)?;
    let extra = u32::from_be_bytes([b(8)?, b(9)?, b(10)?, b(11)?]);
    Some((pid, b(0)?, ext, extra, version, section_number))
}

struct TapTask {
    registry: SourceRegistry,
    factory: Arc<dyn SourceFactory>,
    tx: broadcast::Sender<TapSection>,
    stats: Arc<TapStats>,
    resync: Arc<AtomicBool>,
    cancel: CancellationToken,
}

impl TapTask {
    async fn run(self) {
        // Only the SI PIDs; no program of its own, so a DVB source tunes nothing extra.
        let demand = Demand {
            programs: Some(std::collections::BTreeSet::new()),
            pids: Some([SDT_PID, EIT_PID].into_iter().collect()),
            ..Demand::default()
        };
        let mut filter = SectionFilter::new();
        while !self.cancel.is_cancelled() {
            let mut sub = match self.registry.subscribe(&self.factory, demand.clone()) {
                Ok(sub) => sub,
                Err(e) => {
                    tracing::debug!(source = %self.factory.key(), "section tap cannot subscribe: {e}");
                    tokio::select! {
                        () = self.cancel.cancelled() => break,
                        () = tokio::time::sleep(RETRY) => continue,
                    }
                }
            };
            loop {
                let chunk = tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => break,
                    received = sub.rx().recv() => match received {
                        Ok(chunk) => chunk,
                        Err(RecvError::Lagged(_)) => {
                            // Packets were lost: partial sections are broken.
                            filter.reset();
                            continue;
                        }
                        Err(RecvError::Closed) => break,
                    },
                };
                if self.resync.swap(false, Ordering::Relaxed) {
                    filter.forget();
                }
                let tx = &self.tx;
                let stats = &self.stats;
                let repeats = filter.push(chunk.packets(), |pid, section| {
                    stats.sections.inc();
                    // No receiver is not an error: the last one may just be going away.
                    let _ = tx.send(TapSection {
                        pid,
                        data: Arc::from(section),
                    });
                });
                if repeats > 0 {
                    self.stats.repeats.add(repeats);
                }
                let errors = filter.take_errors();
                if errors > 0 {
                    self.stats.errors.add(errors);
                }
            }
            filter.reset();
            filter.forget();
            tokio::select! {
                () = self.cancel.cancelled() => break,
                () = tokio::time::sleep(RETRY) => {}
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::chunk::TsChunk;
    use crate::mock::MockSourceFactory;
    use bytes::Bytes;
    use gammity_ts::{Eit, EitService, SectionPacketizer};

    fn eit_section(service_id: u16, version: u8) -> Vec<u8> {
        let service = EitService {
            service_id,
            transport_stream_id: 1,
            original_network_id: 2,
        };
        let [present, _] = Eit::present_following(service, true, version, None, None);
        present.to_section().unwrap()
    }

    fn packets(pid: u16, sections: &[Vec<u8>], cc: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let p = SectionPacketizer::new(pid).unwrap();
        let mut cc = cc;
        for s in sections {
            cc = p.packetize(s, cc, &mut out);
        }
        out
    }

    fn feed(filter: &mut SectionFilter, data: &[u8]) -> (Vec<(u16, Vec<u8>)>, u64) {
        let mut out = Vec::new();
        let repeats = filter.push(data.as_chunks::<TS_PACKET_SIZE>().0.iter(), |pid, s| {
            out.push((pid, s.to_vec()));
        });
        (out, repeats)
    }

    #[test]
    fn repeats_are_dropped_until_the_content_changes() {
        let mut f = SectionFilter::new();
        let s1 = eit_section(10, 0);
        let s2 = eit_section(11, 0);
        let (out, repeats) = feed(&mut f, &packets(EIT_PID, &[s1.clone(), s2.clone()], 0));
        assert_eq!(out.len(), 2);
        assert_eq!(repeats, 0);
        // The carousel sends both again: nothing new.
        let (out, repeats) = feed(&mut f, &packets(EIT_PID, &[s1.clone(), s2], 2));
        assert!(out.is_empty());
        assert_eq!(repeats, 2);
        // A new version is passed on.
        let v1 = eit_section(10, 1);
        let (out, _) = feed(&mut f, &packets(EIT_PID, std::slice::from_ref(&v1), 4));
        assert_eq!(out, vec![(EIT_PID, v1)]);
        // After `forget` everything comes again.
        f.forget();
        let (out, _) = feed(&mut f, &packets(EIT_PID, &[s1], 5));
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn only_sdt_and_eit_tables_pass() {
        let mut f = SectionFilter::new();
        // A BAT (0x4A) on PID 0x11 and an EIT on another PID are ignored.
        let mut bat = eit_section(1, 0);
        bat[0] = 0x4A;
        let (out, _) = feed(&mut f, &packets(SDT_PID, &[bat], 0));
        assert!(out.is_empty());
        let (out, _) = feed(&mut f, &packets(0x100, &[eit_section(1, 0)], 0));
        assert!(out.is_empty());
        // Garbage does not panic.
        let mut junk = vec![0u8; TS_PACKET_SIZE * 3];
        for (i, b) in junk.iter_mut().enumerate() {
            *b = (i * 37 % 251) as u8;
        }
        for p in junk.chunks_mut(TS_PACKET_SIZE) {
            p[0] = SYNC_BYTE;
            p[1] = 0x40;
            p[2] = 0x12;
        }
        let _ = feed(&mut f, &junk);
    }

    #[tokio::test]
    async fn one_tap_per_source_and_late_receivers_get_everything() {
        let tracker = TaskTracker::new();
        let cancel = CancellationToken::new();
        let registry = SourceRegistry::new(tracker.clone());
        let taps = SectionTaps::new(registry.clone(), tracker.clone(), cancel.clone());
        let mock = MockSourceFactory::new("mock://mpts");
        let factory = mock.as_factory();
        let mut a = taps.subscribe(&factory);
        let mut b = taps.subscribe(&factory);
        assert_eq!(taps.len(), 1, "shared by key");

        let data = packets(EIT_PID, &[eit_section(10, 0)], 0);
        let send = |data: &[u8]| {
            let chunk =
                TsChunk::new(Bytes::copy_from_slice(data), std::time::Instant::now()).unwrap();
            mock.feed(chunk)
        };
        // Wait for the source to run, then feed.
        for _ in 0..100 {
            if mock.is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(send(&data));
        let got = tokio::time::timeout(Duration::from_secs(2), a.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.pid, EIT_PID);
        assert!(b.recv().await.is_some());

        // A receiver that joins now gets the (repeated) section too.
        let mut c = taps.subscribe(&factory);
        let data = packets(EIT_PID, &[eit_section(10, 0)], 1);
        assert!(send(&data));
        let got = tokio::time::timeout(Duration::from_secs(2), c.recv())
            .await
            .unwrap();
        assert!(got.is_some());

        drop((a, b, c));
        // The tap stops with the last receiver.
        assert_eq!(taps.len(), 0);
        cancel.cancel();
        registry.shutdown().await;
        tracker.close();
        tracker.wait().await;
    }
}
