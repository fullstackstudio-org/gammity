//! Sources of type `eit`: the EPG of a stream's signal (task 4.4) or of the transponder of a
//! DVB adapter (task 7.11).
//!
//! One task per source. It finds the source to read: for a stream, the input in the
//! [`RuntimeRegistry`] (the configured `input`, or else the input the stream has on air,
//! followed when the stream switches); for an adapter, the adapter's registry source
//! (`dvb://<id>`) from [`AdapterSources`]. It taps that shared source through [`SectionTaps`]
//! (one tap per source key, shared with other `eit` sources and streams on the same source),
//! feeds the sections to an [`EitCollector`] and publishes what it collected to the
//! [`EpgStore`]. The tap asks only for the SI PIDs (no program), so an adapter filters the EIT
//! and SDT PIDs next to what its streams need instead of taking the whole transport stream.
//! Publishing:
//!
//! - the first time two seconds after the first new section, then at most every
//!   [`PUBLISH_INTERVAL`] while new sections arrive;
//! - every [`REBUILD_INTERVAL`] without changes, so programmes that ended leave the window;
//! - right away on a manual refresh.
//!
//! All of this runs outside the packet path: the tap is its own subscriber of the source bus,
//! and sections reach this task over a bounded channel (sections lost to an overflow are
//! counted in the status). The status of the source carries the collection state
//! ([`EitStatus`]). Problems (the stream does not run, the input cannot be used, no EIT
//! arrives) are reported as the source's error; data collected before stays served.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_core::{RuntimeRegistry, SectionSubscription, SectionTaps, SourceFactory, StreamId};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::assemble::{CollectSpec, EitCollector, Pushed};
use crate::store::{EitStatus, EpgStore};

/// Most frequent publication while new sections arrive.
pub const PUBLISH_INTERVAL: Duration = Duration::from_secs(10);
/// Delay of the first publication after the first new section.
pub const FIRST_PUBLISH_AFTER: Duration = Duration::from_secs(2);
/// Publication without changes, to move the window.
pub const REBUILD_INTERVAL: Duration = Duration::from_secs(300);
/// An input that delivered no EIT for this long is reported.
pub const NO_EIT_AFTER: Duration = Duration::from_secs(30);
/// How often the input is looked up again (to follow an input switch).
const RESOLVE_INTERVAL: Duration = Duration::from_secs(1);

/// The lookup behind [`AdapterSources`].
type AdapterLookup = dyn Fn(&str) -> Option<Arc<dyn SourceFactory>> + Send + Sync;

/// Looks up the registry source of a running DVB adapter by its id (`None`: no such adapter
/// runs). The engine passes the adapter manager's factories.
#[derive(Clone)]
pub struct AdapterSources(Arc<AdapterLookup>);

impl AdapterSources {
    /// Wraps a lookup.
    pub fn new(
        lookup: impl Fn(&str) -> Option<Arc<dyn SourceFactory>> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(lookup))
    }

    /// The source factory of adapter `id`, if it runs.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<dyn SourceFactory>> {
        (self.0)(id)
    }
}

impl std::fmt::Debug for AdapterSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterSources").finish_non_exhaustive()
    }
}

/// What `eit` sources need from the engine: the running streams, the DVB adapters and the
/// section taps.
#[derive(Debug, Clone)]
pub struct EitInputs {
    /// Running streams with their inputs (and the factories of their sources).
    pub runtime: RuntimeRegistry,
    /// Shared section taps.
    pub taps: SectionTaps,
    /// The sources of the DVB adapters (`None`: this process runs none).
    pub adapters: Option<AdapterSources>,
}

/// Where an `eit` source reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EitTarget {
    /// The signal of a stream.
    Stream {
        /// Stream id.
        stream: String,
        /// Input id; `None` for the input on air.
        input: Option<String>,
    },
    /// The transponder of a DVB adapter.
    Adapter {
        /// Adapter id.
        adapter: String,
    },
}

impl EitTarget {
    /// The location shown in the source status.
    #[must_use]
    pub fn display(&self) -> String {
        match self {
            Self::Stream {
                stream,
                input: Some(input),
            } => format!("stream {stream}, input {input}"),
            Self::Stream {
                stream,
                input: None,
            } => format!("stream {stream}"),
            Self::Adapter { adapter } => format!("adapter {adapter}"),
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// The loop of one `eit` source; see the module docs.
#[derive(Debug)]
pub(crate) struct EitSourceTask {
    pub id: String,
    pub target: EitTarget,
    pub spec: CollectSpec,
    pub store: EpgStore,
    pub inputs: EitInputs,
    pub cancel: CancellationToken,
    pub wake: Arc<Notify>,
}

/// The tap in use.
struct Tapped {
    input: String,
    sub: SectionSubscription,
    since: Instant,
}

async fn next_section(tapped: &mut Option<Tapped>) -> Option<gammity_core::TapSection> {
    match tapped {
        Some(t) => t.sub.recv().await,
        None => std::future::pending().await,
    }
}

impl EitSourceTask {
    /// The input to read (for an adapter: its source key) and its source factory, or why
    /// there is none.
    fn resolve(&self) -> Result<(String, Arc<dyn SourceFactory>), String> {
        let (stream, input) = match &self.target {
            EitTarget::Stream { stream, input } => (stream, input),
            EitTarget::Adapter { adapter } => {
                let factory = self
                    .inputs
                    .adapters
                    .as_ref()
                    .and_then(|a| a.get(adapter))
                    .ok_or_else(|| format!("adapter {adapter:?} is not running"))?;
                return Ok((factory.key().to_string(), factory));
            }
        };
        let sid = StreamId::new(stream);
        let runtime = &self.inputs.runtime;
        let rt = runtime
            .get(&sid)
            .ok_or_else(|| format!("stream {stream:?} is not running"))?;
        let input = match input {
            Some(id) => rt
                .inputs
                .iter()
                .find(|i| &i.id == id)
                .cloned()
                .ok_or_else(|| format!("stream {stream:?} has no input {id:?}"))?,
            None => runtime
                .active_input(&sid)
                .or_else(|| rt.inputs.iter().find(|i| i.factory.is_some()).cloned())
                .ok_or_else(|| format!("stream {stream:?} has no usable input"))?,
        };
        if !input.enabled {
            return Err(format!("input {:?} is disabled", input.id));
        }
        match input.factory {
            Some(factory) => Ok((input.id, factory)),
            None => Err(match input.error {
                Some(e) => format!("input {:?} cannot be used: {e}", input.id),
                None => format!("input {:?} cannot be used", input.id),
            }),
        }
    }

    pub(crate) async fn run(self) {
        let mut collector = EitCollector::new(self.spec.clone());
        let mut tapped: Option<Tapped> = None;
        // Sections lost to overflows of earlier taps.
        let mut dropped_before: u64 = 0;
        let mut changed = false;
        let mut first_change: Option<Instant> = None;
        let mut last_publish: Option<Instant> = None;
        let mut last_section: Option<i64> = None;
        let mut last_section_at: Option<Instant> = None;
        let mut problem: Option<String> = None;
        let mut tick = tokio::time::interval(RESOLVE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let mut force = false;
            tokio::select! {
                () = self.cancel.cancelled() => return,
                section = next_section(&mut tapped) => {
                    match section {
                        Some(s) => {
                            if collector.push(s.pid, &s.data) == Pushed::Changed {
                                changed = true;
                                let now = Instant::now();
                                first_change.get_or_insert(now);
                                last_section_at = Some(now);
                                last_section = Some(unix_now());
                            }
                            continue;
                        }
                        // The tap stopped (shutdown); look again at the next tick.
                        None => {
                            if let Some(t) = tapped.take() {
                                dropped_before = dropped_before.saturating_add(t.sub.dropped());
                            }
                        }
                    }
                }
                () = self.wake.notified() => force = true,
                _ = tick.tick() => {}
            }

            // Follow the input.
            let now = Instant::now();
            let mut new_problem = None;
            match self.resolve() {
                Ok((input, factory)) => {
                    let same = tapped
                        .as_ref()
                        .is_some_and(|t| t.input == input && t.sub.key() == &factory.key());
                    if !same {
                        if let Some(t) = tapped.take() {
                            dropped_before = dropped_before.saturating_add(t.sub.dropped());
                        }
                        tracing::info!(source = %self.id, target = %self.target.display(), %input, "reading EIT");
                        tapped = Some(Tapped {
                            input,
                            sub: self.inputs.taps.subscribe(&factory),
                            since: now,
                        });
                    }
                }
                Err(e) => {
                    if let Some(t) = tapped.take() {
                        dropped_before = dropped_before.saturating_add(t.sub.dropped());
                    }
                    new_problem = Some(e);
                }
            }
            if let Some(t) = &tapped {
                // Repeats are filtered out, so only "nothing ever" can be told apart.
                if last_section_at.is_none() && now.duration_since(t.since) >= NO_EIT_AFTER {
                    new_problem = Some(format!("no EIT received from input {:?}", t.input));
                }
            }

            // Publish.
            let due = match last_publish {
                None => first_change.is_some_and(|f| now.duration_since(f) >= FIRST_PUBLISH_AFTER),
                Some(at) => {
                    let since = now.duration_since(at);
                    (changed && since >= PUBLISH_INTERVAL) || since >= REBUILD_INTERVAL
                }
            };
            if (due || force) && first_change.is_some() {
                let unix = unix_now();
                let built = collector.build(unix);
                tracing::debug!(
                    source = %self.id,
                    channels = built.data.channel_count(),
                    events = built.data.event_count(),
                    "EIT source published"
                );
                self.store
                    .publish(&self.id, built.data, built.warnings, unix);
                last_publish = Some(now);
                changed = false;
                // A publish clears the error; report a lasting problem again.
                problem = None;
            }
            if new_problem != problem {
                match &new_problem {
                    Some(e) => {
                        tracing::warn!(source = %self.id, "EIT source: {e}");
                        self.store.fail(&self.id, e.clone(), unix_now());
                    }
                    None if last_publish.is_some() => {
                        self.store.mark_checked(&self.id, unix_now());
                    }
                    None => {}
                }
                problem = new_problem;
            }

            let stats = collector.stats();
            let dropped = dropped_before
                .saturating_add(tapped.as_ref().map_or(0, |t| t.sub.dropped()))
                .saturating_add(stats.limited_sections);
            self.store.set_eit_status(
                &self.id,
                EitStatus {
                    input: tapped.as_ref().map(|t| t.input.clone()),
                    services: stats.services,
                    services_with_schedule: stats.services_with_schedule,
                    schedule_complete: stats.schedule_complete,
                    stored_events: stats.stored_events,
                    sections: stats.sections,
                    invalid_sections: stats.invalid_sections,
                    dropped_sections: dropped,
                    last_section,
                },
            );
        }
    }
}
