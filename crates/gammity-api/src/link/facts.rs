//! The tick that feeds the generation registry (AD-72 point 5): once a second it reads the
//! runtime state of every enabled stream, by name, into [`StreamFacts`] and hands the batch
//! to [`super::generation::Generations`]. Nothing here runs on a request path.
//!
//! Bounded work per tick, whatever the number of streams:
//!
//! - the config part ([`FixedFacts`]) is rebuilt only when the config changed;
//! - the service and tracks come from the analyzer's PSI tree and are re-read only when its
//!   revision moved, at most [`MAX_PSI_PER_TICK`] streams per tick;
//! - the recorded ranges are read at most once per
//!   [`super::generation::RANGES_EVERY`] per stream and at most [`MAX_RANGES_PER_TICK`]
//!   streams per tick (an index read can touch the disk, on the blocking pool);
//! - the guide revision of a channel is recomputed only when the guide store changed.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_config::model::Config;
use tokio_util::sync::CancellationToken;

use super::LinkPublisher;
use super::descriptor::{
    DynamicFacts, FixedFacts, MAX_TRACKS, ServiceFacts, StreamFacts, TrackFacts, clip, codec_id,
};
use super::generation::{Observation, RANGES_EVERY};
use crate::ApiState;
use crate::dto::{PidKind, PsiDetail, StreamRow, StreamState};

/// Time between two ticks.
const TICK: Duration = Duration::from_secs(1);

/// Most PSI trees converted per tick.
const MAX_PSI_PER_TICK: usize = 200;

/// Most archive indexes read per tick.
const MAX_RANGES_PER_TICK: usize = 64;

/// What the ticks remember between two runs.
#[derive(Debug, Default)]
pub(crate) struct Collector {
    config: Option<Arc<Config>>,
    /// The SRT port the fixed facts announce.
    srt_port: Option<u16>,
    fixed: HashMap<String, Arc<FixedFacts>>,
    /// Per stream: the PSI revision the service facts are from.
    service: HashMap<String, (u64, Option<Arc<ServiceFacts>>)>,
    /// Per stream: when its recorded ranges were last read.
    ranges_read: HashMap<String, Instant>,
    /// The guide store counter the revisions are from.
    epg_counter: Option<u64>,
    epg_revisions: HashMap<String, String>,
}

fn kind_name(kind: PidKind) -> Option<&'static str> {
    match kind {
        PidKind::Video => Some("video"),
        PidKind::Audio => Some("audio"),
        PidKind::Subtitle => Some("subtitle"),
        PidKind::Teletext => Some("teletext"),
        _ => None,
    }
}

/// The service of the first program of a PSI/SI tree (names from the stream are plain text,
/// bounded).
#[must_use]
pub(crate) fn service_of(detail: &PsiDetail) -> Option<ServiceFacts> {
    let pmt = detail.pmts.first()?;
    let pnr = pmt.program_number;
    let sdt = detail.sdt_actual.as_ref();
    let svc = sdt.and_then(|s| s.services.iter().find(|x| x.service_id == pnr));
    Some(ServiceFacts {
        pnr: Some(pnr),
        name: svc.and_then(|s| s.name.as_deref()).map(clip),
        provider: svc.and_then(|s| s.provider.as_deref()).map(clip),
        tsid: detail
            .pat
            .as_ref()
            .map(|p| p.transport_stream_id)
            .or_else(|| sdt.map(|s| s.transport_stream_id)),
        onid: sdt.map(|s| s.original_network_id),
        tracks: pmt
            .streams
            .iter()
            .filter_map(|s| {
                Some(TrackFacts {
                    kind: kind_name(s.kind)?,
                    codec: codec_id(&s.codec),
                    language: s.language.as_deref().map(clip),
                })
            })
            .take(MAX_TRACKS)
            .collect(),
        tot_in_ts: detail.tot.is_some(),
        eit_in_ts: detail
            .eit_pf
            .iter()
            .any(|e| e.actual && e.service_id == pnr),
    })
}

/// A short revision of the programmes of a channel (times and first titles).
fn channel_revision(snapshot: &gammity_epg::model::ChannelSnapshot) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    snapshot.programmes.len().hash(&mut h);
    for p in snapshot.programmes.iter() {
        p.start.hash(&mut h);
        p.stop.hash(&mut h);
        p.titles.first().map(|t| &t.text).hash(&mut h);
    }
    format!("{:x}", h.finish())
}

impl Collector {
    fn fixed_for(&mut self, config: &Arc<Config>, srt_port: Option<u16>) {
        if self.config.as_ref().is_some_and(|c| Arc::ptr_eq(c, config)) && self.srt_port == srt_port
        {
            return;
        }
        self.fixed = config
            .streams
            .iter()
            .filter(|s| s.enabled)
            .map(|s| {
                (
                    s.id.clone(),
                    Arc::new(FixedFacts::with_srt_port(config, s, srt_port)),
                )
            })
            .collect();
        self.srt_port = srt_port;
        self.service.retain(|id, _| self.fixed.contains_key(id));
        self.ranges_read.retain(|id, _| self.fixed.contains_key(id));
        self.config = Some(Arc::clone(config));
        // The channel behind a stream may have changed.
        self.epg_counter = None;
    }

    fn epg_revisions(&mut self, api: &ApiState) {
        let Some(epg) = api.epg() else {
            self.epg_revisions.clear();
            return;
        };
        let counter = *epg.store().subscribe_changes().borrow();
        if self.epg_counter == Some(counter) {
            return;
        }
        self.epg_counter = Some(counter);
        self.epg_revisions = self
            .fixed
            .values()
            .filter_map(|f| {
                let e = f.epg.as_ref()?;
                let channel = epg.store().channel(&e.source, &e.channel)?;
                Some((f.id.clone(), channel_revision(&channel)))
            })
            .collect();
    }
}

fn dvr_state(api: &ApiState, stream: &gammity_config::model::Stream) -> Option<&'static str> {
    crate::dvr::badge(api.dvr(), stream).map(|b| b.state.as_str())
}

fn dynamic_from(row: Option<&StreamRow>) -> DynamicFacts {
    let Some(row) = row else {
        return DynamicFacts::default();
    };
    DynamicFacts {
        on_air: row.status == StreamState::Onair,
        scrambled: row.scrambled,
        since_s: row.online_since_ms.map(|ms| ms / 1000),
        bitrate_kbps: u32::try_from(row.bitrate_bps / 1000).unwrap_or(u32::MAX),
        ..DynamicFacts::default()
    }
}

impl LinkPublisher {
    /// Reads the runtime state once and records it in the generation registry. A no-op while
    /// the server neither publishes over the link nor is a cluster node.
    pub(crate) async fn tick(&self, api: &ApiState) {
        let file = api.config().config();
        if !file.link.publishes() && file.cluster.is_none() {
            return;
        }
        let now = Instant::now();
        // The parts of streams transcoded inline too (AD-75): the other nodes of a cluster
        // pull them by their internal ids for their stages; the grants keep them from every
        // other peer.
        let rows: HashMap<String, StreamRow> = api
            .hub()
            .rows_with_parts()
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();
        let mut collector = self.inner.collector.lock().await;
        let c = &mut *collector;
        let config = self.served(&file);
        c.fixed_for(&config, self.announced_srt_port(&file));
        c.epg_revisions(api);

        let mut psi_budget = MAX_PSI_PER_TICK;
        let mut ranges_budget = MAX_RANGES_PER_TICK;
        let mut observations = Vec::with_capacity(c.fixed.len());
        for stream in config.streams.iter().filter(|s| s.enabled) {
            let Some(fixed) = c.fixed.get(&stream.id).cloned() else {
                continue;
            };
            let mut dynamic = dynamic_from(rows.get(&stream.id));
            // The service: re-read when the analyzer published a new tree.
            if let Ok(Some(analyzer)) = api.hub().analyzer(&stream.id, None) {
                let revision = analyzer.psi_tree_revision();
                let known = c.service.get(&stream.id);
                if known.is_none_or(|(r, _)| *r != revision) && psi_budget > 0 {
                    psi_budget -= 1;
                    let service = analyzer
                        .psi_tree()
                        .and_then(|t| service_of(&crate::psi_detail::psi_detail(&t, None)))
                        .map(Arc::new);
                    c.service.insert(stream.id.clone(), (revision, service));
                }
            } else {
                c.service.remove(&stream.id);
            }
            dynamic.service = c.service.get(&stream.id).and_then(|(_, s)| s.clone());
            dynamic.epg_revision = c.epg_revisions.get(&stream.id).cloned();
            // The servers the stream passed through before this one: what the `gammity`
            // input on air received (the next server uses it to refuse a loop).
            if let Some(active) = self
                .runtime()
                .active_input(&gammity_core::StreamId::new(&stream.id))
                && active.kind == "gammity"
            {
                dynamic.via = self.inner.state.via_of(&stream.id, &active.id);
            }
            let mut ranges = None;
            if fixed.dvr.is_some() {
                dynamic.dvr_state = dvr_state(api, stream);
                // A stream that relays catch-up offers what its upstreams have as well, so a
                // server further down can relay through it (task 15L.8).
                let remote = stream
                    .dvr
                    .as_ref()
                    .filter(|d| d.proxies())
                    .map(|_| self.dvr_proxy().remote(&stream.id));
                if let Some(remote) = &remote
                    && !stream.dvr.as_ref().is_some_and(|d| d.enabled)
                {
                    dynamic.dvr_state = remote.state.as_deref().and_then(known_state);
                }
                let due = c
                    .ranges_read
                    .get(&stream.id)
                    .is_none_or(|t| now.saturating_duration_since(*t) >= RANGES_EVERY);
                if due && ranges_budget > 0 {
                    ranges_budget -= 1;
                    c.ranges_read.insert(stream.id.clone(), now);
                    ranges = read_ranges(api, &stream.id).await;
                    if let Some(remote) = remote {
                        ranges = Some(merged_seconds(ranges.unwrap_or_default(), &remote.ranges));
                    }
                }
            }
            observations.push(Observation {
                id: stream.id.clone(),
                facts: StreamFacts { fixed, dynamic },
                ranges,
            });
        }
        drop(collector);
        self.inner.generations.apply(&config, observations, now);
    }

    /// Runs [`LinkPublisher::tick`] once a second and at once on every config change, until
    /// `cancel`.
    pub fn spawn_tick(&self, api: ApiState, cancel: CancellationToken) {
        let this = self.clone();
        let mut events = this.inner.store.subscribe();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(TICK);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = every.tick() => {}
                    event = events.recv() => {
                        if matches!(event, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                            return;
                        }
                    }
                }
                this.tick(&api).await;
            }
        });
    }

    /// The revision of the guide data of this server (changes whenever any guide source
    /// changed). It carries a per-run salt: the counter of the store restarts with the
    /// process.
    pub(crate) fn epg_revision(&self, api: &ApiState) -> String {
        let n = api
            .epg()
            .map_or(0, |e| *e.store().subscribe_changes().borrow());
        format!("{:x}.{:x}", self.inner.boot_s, n)
    }
}

/// The name of an archive state another server reported, when it is one this server knows.
fn known_state(state: &str) -> Option<&'static str> {
    crate::dto::DvrState::ALL
        .iter()
        .map(|s| s.as_str())
        .find(|s| *s == state)
}

/// `local` (Unix seconds) merged with `remote` (Unix milliseconds), in Unix seconds.
fn merged_seconds(local: Vec<(u64, u64)>, remote: &[(i64, i64)]) -> Vec<(u64, u64)> {
    let to_ms = |s: u64| i64::try_from(s).unwrap_or(i64::MAX / 1000) * 1000;
    let all = local
        .into_iter()
        .map(|(a, b)| (to_ms(a), to_ms(b)))
        .chain(remote.iter().copied())
        .collect();
    super::dvr_proxy::merge(all)
        .into_iter()
        .map(|(a, b)| {
            (
                u64::try_from(a.max(0) / 1000).unwrap_or(0),
                u64::try_from(b.max(0) / 1000).unwrap_or(0),
            )
        })
        .collect()
}

/// The recorded ranges of the archive of `id`, in Unix seconds; `None` when there is no
/// archive or the index cannot be read.
async fn read_ranges(api: &ApiState, id: &str) -> Option<Vec<(u64, u64)>> {
    let manager = api.dvr().and_then(gammity_dvr::DvrHandle::get)?;
    let reader = manager.reader(id)?;
    let ranges = reader.ranges_async().await.ok()?;
    Some(
        ranges
            .iter()
            .filter(|r| r.end_ms > r.start_ms)
            .map(|r| {
                (
                    u64::try_from(r.start_ms.max(0) / 1000).unwrap_or(0),
                    u64::try_from(r.end_ms.max(0) / 1000).unwrap_or(0),
                )
            })
            .collect(),
    )
}
