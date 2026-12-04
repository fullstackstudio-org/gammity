//! The multiplex side of the [`StatsHub`] (task 6.2g): the rows of the multiplex table with
//! per-second rates, the detail status of one multiplex, and the PSI/SI tree cache.
//!
//! Rates (payload, SI, EIT and null bits per second, bitrate per service) are differences of
//! the core's packet counters between two ticks. A counter that went down (the mux task was
//! restarted and its counters started again) gives a rate of zero for that tick.

use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::{Config, Multiplex as MuxConfig, PidMode, ServiceEit};
use gammity_core::mux::{MuxStats, ServiceState};
use gammity_core::{MuxInfo, OutputStatus, RuntimeRegistry, StreamId};

use super::{AnalyzerLookup, GRACE, StatsHub, count, default_play_path, now_ms};
use crate::convert;
use crate::dto::{
    MuxCounters, MuxPidsInfo, MuxRow, MuxServiceInfo, MuxServiceState, MuxSiInfo, MuxState,
    MuxStatus, OutputInfo, OutputState, PsiDetail, SessionInfo,
};

/// Bits in one transport packet.
const PACKET_BITS: f64 = 188.0 * 8.0;

/// Packet counters at the previous tick.
#[derive(Debug)]
struct Prev {
    at: Instant,
    payload: u64,
    si: u64,
    eit: u64,
    null: u64,
    services: HashMap<u16, u64>,
}

/// Bits per second of the last tick, by kind of slot.
#[derive(Debug, Clone, Copy, Default)]
struct Rates {
    payload: u64,
    si: u64,
    eit: u64,
    null: u64,
}

/// The multiplex part of the hub state.
#[derive(Debug, Default)]
pub(super) struct MuxHubState {
    /// Multiplex ids in config order, as of the last tick.
    pub(super) order: Vec<String>,
    /// The rows of the last tick.
    pub(super) rows: HashMap<String, MuxRow>,
    prev: HashMap<String, Prev>,
    /// Bits per second per `(multiplex, service_id)` over the last tick.
    service_bps: HashMap<(String, u16), u64>,
    first_seen: HashMap<String, Instant>,
}

/// What one tick changed.
#[derive(Debug)]
pub(super) struct MuxTick {
    pub(super) changed: Vec<MuxRow>,
    pub(super) removed: Vec<String>,
    pub(super) order: Option<Vec<String>>,
}

fn bps(packets: u64, seconds: f64) -> u64 {
    if seconds <= 0.0 {
        return 0;
    }
    // Rounded to a whole number of bits per second.
    (packets as f64 * PACKET_BITS / seconds).round() as u64
}

impl MuxHubState {
    /// Builds the rows of every configured multiplex and compares them with the last tick.
    pub(super) fn collect(
        &mut self,
        config: &Config,
        runtime: &RuntimeRegistry,
        sessions: &HashMap<&str, u32>,
        now: Instant,
    ) -> MuxTick {
        let order: Vec<String> = config.multiplexes.iter().map(|m| m.id.clone()).collect();
        let mut rows = Vec::with_capacity(order.len());
        for m in &config.multiplexes {
            let info = runtime.view().mux(&StreamId::new(&m.id));
            let first = *self.first_seen.entry(m.id.clone()).or_insert(now);
            let rates = match &info {
                Some(info) => self.measure(&m.id, info, now),
                None => {
                    self.prev.remove(&m.id);
                    self.service_bps.retain(|(mux, _), _| mux != &m.id);
                    Rates::default()
                }
            };
            rows.push(build_row(
                m,
                info.as_deref(),
                sessions.get(m.id.as_str()).copied().unwrap_or(0),
                now.saturating_duration_since(first),
                rates,
            ));
        }
        let changed: Vec<MuxRow> = rows
            .iter()
            .filter(|row| self.rows.get(&row.id) != Some(row))
            .cloned()
            .collect();
        let removed: Vec<String> = self
            .rows
            .keys()
            .filter(|id| !order.contains(id))
            .cloned()
            .collect();
        for id in &removed {
            self.rows.remove(id);
            self.prev.remove(id);
            self.first_seen.remove(id);
            self.service_bps.retain(|(mux, _), _| mux != id);
        }
        for row in rows {
            self.rows.insert(row.id.clone(), row);
        }
        let order_changed = self.order != order;
        self.order.clone_from(&order);
        MuxTick {
            changed,
            removed,
            order: order_changed.then_some(order),
        }
    }

    /// Reads the counters of `info`, updates the per-service rates and returns the rates of
    /// the multiplex.
    fn measure(&mut self, id: &str, info: &MuxInfo, now: Instant) -> Rates {
        let stats = info.mux_stats();
        let services: Vec<(u16, u64)> = stats
            .services()
            .iter()
            .map(|s| (s.service_id, s.packets_out.load(Relaxed)))
            .collect();
        let cur = Prev {
            at: now,
            payload: stats.payload_packets.load(Relaxed),
            si: stats.si_packets.load(Relaxed),
            eit: stats.eit_packets.load(Relaxed),
            null: stats.null_packets.load(Relaxed),
            services: services.iter().copied().collect(),
        };
        let mut rates = Rates::default();
        if let Some(prev) = self.prev.get(id) {
            let dt = now.saturating_duration_since(prev.at).as_secs_f64();
            if cur.payload >= prev.payload
                && cur.si >= prev.si
                && cur.eit >= prev.eit
                && cur.null >= prev.null
            {
                rates = Rates {
                    payload: bps(cur.payload - prev.payload, dt),
                    si: bps(cur.si - prev.si, dt),
                    eit: bps(cur.eit - prev.eit, dt),
                    null: bps(cur.null - prev.null, dt),
                };
            }
            for (service, out) in &services {
                let was = prev.services.get(service).copied().unwrap_or(*out);
                let rate = if *out >= was { bps(*out - was, dt) } else { 0 };
                self.service_bps.insert((id.to_owned(), *service), rate);
            }
        }
        self.service_bps
            .retain(|(mux, service), _| mux != id || services.iter().any(|(s, _)| s == service));
        self.prev.insert(id.to_owned(), cur);
        rates
    }
}

/// Counts the services of `m` by state.
fn service_counts(m: &MuxConfig, stats: Option<&MuxStats>) -> (u32, u32, u32) {
    let (mut running, mut problem) = (0, 0);
    if let Some(stats) = stats {
        for service in &m.services {
            match stats.service(service.service_id).map(|s| s.state()) {
                Some(ServiceState::Running) => running += 1,
                Some(ServiceState::PidConflict | ServiceState::Overflow) => problem += 1,
                _ => {}
            }
        }
    }
    let total = count(m.services.len());
    (running, total.saturating_sub(running + problem), problem)
}

/// The overall state and, for an error, what to do about it.
fn mux_state(
    enabled: bool,
    info: Option<&MuxInfo>,
    running: u32,
    problem: u32,
    age: Duration,
) -> (MuxState, Option<String>) {
    if !enabled {
        return (MuxState::Off, None);
    }
    if running > 0 {
        return (MuxState::Onair, None);
    }
    if age < GRACE {
        return (MuxState::Starting, None);
    }
    let issue = if info.is_none() {
        "The multiplexer is not running. Check the log for the reason.".to_owned()
    } else if problem > 0 {
        "No service is on air and some have a PID conflict or overflow. Check the services."
            .to_owned()
    } else {
        "No service is on air. Check that the streams of its services are on air.".to_owned()
    };
    (MuxState::Error, Some(issue))
}

fn build_row(
    m: &MuxConfig,
    info: Option<&MuxInfo>,
    sessions: u32,
    age: Duration,
    rates: Rates,
) -> MuxRow {
    let stats = info.map(MuxInfo::mux_stats);
    let (running, waiting, problem) = service_counts(m, stats.as_deref());
    let (status, issue) = mux_state(m.enabled, info, running, problem, age);
    let analyzer = info.map(|i| i.analyzer.snapshot());
    let outputs_running = info.map_or(0, |i| {
        i.outputs
            .iter()
            .filter(|o| *o.status.borrow() == OutputStatus::Running)
            .count()
    });
    let live = info.is_some() && m.enabled;
    MuxRow {
        id: m.id.clone(),
        name: m.name.clone().unwrap_or_else(|| m.id.clone()),
        description: m.description.clone(),
        tags: m.tags.clone(),
        enabled: m.enabled,
        status,
        issue,
        tsid: m.tsid,
        onid: m.onid,
        network_id: m.network_id,
        network_name: m.network_name.clone(),
        target_bitrate_bps: u64::from(m.bitrate_kbps) * 1000,
        bitrate_bps: analyzer
            .as_ref()
            .filter(|_| live)
            .map_or(0, |s| s.bitrate_bps),
        payload_bps: rates.payload,
        si_bps: rates.si,
        eit_bps: rates.eit,
        null_bps: rates.null,
        services_total: count(m.services.len()),
        services_running: running,
        services_waiting: waiting,
        services_problem: problem,
        outputs_total: count(m.outputs.iter().filter(|o| o.enabled()).count()),
        outputs_running: count(outputs_running),
        sessions,
        cc_errors: analyzer.as_ref().map_or(0, |s| s.cc_errors),
    }
}

fn service_state(state: ServiceState) -> MuxServiceState {
    match state {
        ServiceState::Waiting => MuxServiceState::Waiting,
        ServiceState::Running => MuxServiceState::Running,
        ServiceState::PidConflict => MuxServiceState::PidConflict,
        ServiceState::Overflow => MuxServiceState::Overflow,
    }
}

fn eit_word(eit: ServiceEit) -> &'static str {
    match eit {
        ServiceEit::Auto => "auto",
        ServiceEit::Pass => "pass",
        ServiceEit::Off => "off",
    }
}

impl StatsHub {
    /// The multiplex rows as of the last tick, in config order (collects once when nothing
    /// ran yet).
    #[must_use]
    pub fn mux_rows(&self) -> Vec<MuxRow> {
        if self.seq() == 0 {
            self.collect_now();
        }
        let state = self.read();
        state
            .mux
            .order
            .iter()
            .filter_map(|id| state.mux.rows.get(id).cloned())
            .collect()
    }

    /// The row of one multiplex as of the last tick. A multiplex that was added since then
    /// (the next tick is up to a second away) gets a row made on the spot, without rates.
    #[must_use]
    pub fn mux_row(&self, id: &str) -> Option<MuxRow> {
        if self.seq() == 0 {
            self.collect_now();
        }
        if let Some(row) = self.read().mux.rows.get(id) {
            return Some(row.clone());
        }
        let config = self.inner.config.config();
        let cfg = config.multiplex(id)?;
        let info = self.inner.runtime.view().mux(&StreamId::new(id));
        Some(build_row(
            cfg,
            info.as_deref(),
            0,
            Duration::ZERO,
            Rates::default(),
        ))
    }

    /// The analyzer of the outgoing stream of multiplex `id`. `Ok(None)` while the
    /// multiplex does not run; `Err` when the config has no such multiplex.
    pub fn mux_analyzer(
        &self,
        id: &str,
    ) -> Result<Option<gammity_core::AnalyzerHandle>, AnalyzerLookup> {
        if self.inner.config.config().multiplex(id).is_none() {
            return Err(AnalyzerLookup::UnknownStream);
        }
        Ok(self
            .inner
            .runtime
            .view()
            .mux(&StreamId::new(id))
            .map(|i| i.analyzer.clone()))
    }

    /// The PSI/SI tree of the outgoing stream of multiplex `id`, decoded once per revision
    /// (the cache serves every client of the detail topic).
    #[must_use]
    pub fn mux_tree(&self, id: &str) -> Option<Arc<PsiDetail>> {
        let analyzer = self
            .inner
            .runtime
            .view()
            .mux(&StreamId::new(id))?
            .analyzer
            .clone();
        let revision = analyzer.psi_tree_revision();
        let mut cache = self
            .inner
            .mux_trees
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((rev, tree)) = cache.get(id)
            && *rev == revision
        {
            return Some(Arc::clone(tree));
        }
        let Some(raw) = analyzer.psi_tree() else {
            cache.remove(id);
            return None;
        };
        let tree = Arc::new(crate::psi_detail::psi_detail(
            &raw,
            analyzer.stream_time_unix(),
        ));
        let config = self.inner.config.config();
        cache.retain(|mux, _| config.multiplex(mux).is_some());
        cache.insert(id.to_owned(), (raw.revision, Arc::clone(&tree)));
        Some(tree)
    }

    /// Everything about one multiplex, or `None` when the config does not have it.
    #[must_use]
    pub fn mux_status(&self, id: &str) -> Option<MuxStatus> {
        let summary = self.mux_row(id)?;
        let config = self.inner.config.config();
        let cfg = config.multiplex(id)?;
        let runtime = &self.inner.runtime;
        let sid = StreamId::new(id);
        let info = runtime.view().mux(&sid);
        let stats = info.as_ref().map(|i| i.mux_stats());
        let sessions: Vec<SessionInfo> = self.session_infos(&runtime.sessions(&sid));
        let tree = self.mux_tree(id);
        let sdt_names: HashMap<u16, String> = tree
            .as_ref()
            .and_then(|t| t.sdt_actual.as_ref())
            .map(|sdt| {
                sdt.services
                    .iter()
                    .filter_map(|s| s.name.clone().map(|n| (s.service_id, n)))
                    .collect()
            })
            .unwrap_or_default();
        let block = cfg.pids.block;
        let stream_rows: HashMap<String, crate::dto::StreamRow> =
            self.rows().into_iter().map(|r| (r.id.clone(), r)).collect();
        let live_services = summary.enabled && info.is_some();
        let scrambles = self
            .inner
            .cas
            .get()
            .map(|c| c.mux_scrambles(id))
            .unwrap_or_default();

        let services = cfg
            .services
            .iter()
            .map(|svc| {
                let row = stream_rows.get(&svc.stream);
                let stream_name = config
                    .stream(&svc.stream)
                    .and_then(|s| s.name.clone())
                    .unwrap_or_else(|| svc.stream.clone());
                let s = stats
                    .as_ref()
                    .filter(|_| live_services)
                    .and_then(|st| st.service(svc.service_id));
                let base = s.as_ref().and_then(|s| s.block_base());
                let name = svc
                    .name
                    .clone()
                    .or_else(|| sdt_names.get(&svc.service_id).cloned())
                    .unwrap_or_else(|| stream_name.clone());
                MuxServiceInfo {
                    service_id: svc.service_id,
                    stream: svc.stream.clone(),
                    stream_name,
                    stream_status: row.map(|r| r.status),
                    pnr: svc.pnr,
                    name,
                    lcn: svc.lcn,
                    visible: svc.visible,
                    service_type: svc.service_type,
                    eit: eit_word(svc.eit).to_owned(),
                    state: s
                        .as_ref()
                        .map_or(MuxServiceState::Waiting, |s| service_state(s.state())),
                    pid_base: base,
                    pid_end: base.map(|b| b.saturating_add(block.saturating_sub(1))),
                    bitrate_bps: self.mux_service_bps(id, svc.service_id),
                    clock_offset_ppm: s
                        .as_ref()
                        .map_or(0.0, |s| s.eps_ppb.load(Relaxed) as f64 / 1000.0),
                    queue_time_ms: s
                        .as_ref()
                        .map_or(0.0, |s| s.queue_time_us.load(Relaxed) as f64 / 1000.0),
                    queue_packets: s.as_ref().map_or(0, |s| s.queue_packets.load(Relaxed)),
                    late_packets: s.as_ref().map_or(0, |s| s.late_packets.load(Relaxed)),
                    overflow_dropped: s.as_ref().map_or(0, |s| s.overflow_dropped.load(Relaxed)),
                    clock_resync: s.as_ref().map_or(0, |s| s.clock_resync.load(Relaxed)),
                    input_lagged: s.as_ref().map_or(0, |s| s.input_lagged.load(Relaxed)),
                    pid_block_exhausted: s
                        .as_ref()
                        .map_or(0, |s| s.pid_block_exhausted.load(Relaxed)),
                    scramble: scrambles.get(&svc.service_id).cloned(),
                }
            })
            .collect();

        let outputs = cfg
            .outputs
            .iter()
            .map(|output| {
                let oid = output.id();
                let running = info
                    .as_ref()
                    .and_then(|i| i.outputs.iter().find(|o| o.id.as_str() == oid));
                let problem = info.as_ref().and_then(|i| {
                    i.output_problems
                        .iter()
                        .find(|p| p.id.as_str() == oid)
                        .map(|p| p.reason.clone())
                });
                let (state, reason) = if !output.enabled() {
                    (OutputState::Disabled, None)
                } else if let Some(reason) = problem {
                    (OutputState::Failed, Some(reason))
                } else if let Some(o) = running {
                    convert::output_state(&o.status.borrow())
                } else {
                    (OutputState::Idle, None)
                };
                let stats = running.map(|o| o.stats.snapshot());
                OutputInfo {
                    id: oid.to_owned(),
                    rendition: None,
                    kind: output.kind().to_owned(),
                    target: serde_json::to_value(output)
                        .ok()
                        .and_then(|v| convert::target_of(&v).or_else(|| default_play_path(&v, id))),
                    state,
                    reason,
                    bytes: stats.map_or(0, |s| s.bytes),
                    dropped_chunks: stats.map_or(0, |s| s.dropped_chunks),
                    failures: stats.map_or(0, |s| s.failures),
                    sessions: count(sessions.iter().filter(|s| s.output == oid).count()),
                    encryption: None,
                    push: None,
                    resolve: None,
                    low_latency: None,
                    gate_open: running
                        .filter(|o| o.gate.is_gated())
                        .map(|o| o.gate.is_open()),
                    listening: running
                        .map(|o| {
                            o.stats
                                .listening
                                .get()
                                .iter()
                                .map(ToString::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    transport: running
                        .and_then(|o| o.stats.transport.get())
                        .map(|t| convert::transport_info(t)),
                    bonding: running
                        .and_then(|o| o.stats.bond.get())
                        .map(|b| convert::bonding_info(&b)),
                }
            })
            .collect();

        let analyzer = info.as_ref().map_or_else(
            || convert::analyzer_info(&gammity_core::AnalyzerHandle::new().snapshot(), false),
            |i| convert::analyzer_info(&i.analyzer.snapshot(), false),
        );
        let time_ms = info
            .as_ref()
            .and_then(|i| i.analyzer.stream_time_unix())
            .map(|s| s.saturating_mul(1000));
        let si = MuxSiInfo {
            pat_version: tree
                .as_ref()
                .and_then(|t| t.pat.as_ref())
                .map(|p| p.version),
            pat_programs: tree
                .as_ref()
                .and_then(|t| t.pat.as_ref())
                .map_or(0, |p| count(p.programs.len())),
            sdt_version: tree
                .as_ref()
                .and_then(|t| t.sdt_actual.as_ref())
                .map(|s| s.version),
            sdt_services: tree
                .as_ref()
                .and_then(|t| t.sdt_actual.as_ref())
                .map_or(0, |s| count(s.services.len())),
            nit_version: tree
                .as_ref()
                .and_then(|t| t.nit_actual.as_ref())
                .map(|n| n.version),
            nit_transport_streams: tree
                .as_ref()
                .and_then(|t| t.nit_actual.as_ref())
                .map_or(0, |n| count(n.transport_streams.len())),
            eit_services: tree
                .as_ref()
                .map_or(0, |t| count(t.eit_pf.iter().filter(|e| e.actual).count())),
            tot: tree.as_ref().is_some_and(|t| t.tot.is_some()),
            time_ms,
        };
        let counters = match (&info, &stats) {
            (Some(info), Some(stats)) => MuxCounters {
                slots: stats.slots.load(Relaxed),
                payload_packets: stats.payload_packets.load(Relaxed),
                si_packets: stats.si_packets.load(Relaxed),
                eit_packets: stats.eit_packets.load(Relaxed),
                null_packets: stats.null_packets.load(Relaxed),
                slot_skips: stats.slot_skips.load(Relaxed),
                eit_deferred: stats.eit_deferred.load(Relaxed),
                eit_dropped: stats.eit_dropped.load(Relaxed),
                starts: info.task.starts.get(),
                restarts: info.task.restarts.get(),
                planned_restarts: info.task.planned_restarts.get(),
                panics: info.task.panics.get(),
                ingest_panics: info.task.ingest_panics.get(),
            },
            _ => MuxCounters {
                slots: 0,
                payload_packets: 0,
                si_packets: 0,
                eit_packets: 0,
                null_packets: 0,
                slot_skips: 0,
                eit_deferred: 0,
                eit_dropped: 0,
                starts: 0,
                restarts: 0,
                planned_restarts: 0,
                panics: 0,
                ingest_panics: 0,
            },
        };
        let mut warnings = info
            .as_ref()
            .map(|i| i.warnings.clone())
            .unwrap_or_default();
        if let Some(info) = &info {
            warnings.extend(
                info.output_problems
                    .iter()
                    .map(|p| format!("output '{}': {}", p.id, p.reason)),
            );
        }
        Some(MuxStatus {
            summary,
            warnings,
            delay_ms: cfg.delay_ms,
            pids: MuxPidsInfo {
                mode: match cfg.pids.mode {
                    PidMode::Auto => "auto",
                    PidMode::Preserve => "preserve",
                }
                .to_owned(),
                start: cfg.pids.start,
                block: cfg.pids.block,
            },
            services,
            outputs,
            analyzer,
            si,
            counters,
            sessions,
            cluster: None,
        })
    }

    fn mux_service_bps(&self, mux: &str, service_id: u16) -> u64 {
        self.read()
            .mux
            .service_bps
            .get(&(mux.to_owned(), service_id))
            .copied()
            .unwrap_or(0)
    }

    /// `multiplex.detail` for one multiplex; `None` when the config does not have it.
    #[must_use]
    pub fn mux_detail(&self, id: &str) -> Option<crate::dto::MuxDetail> {
        Some(crate::dto::MuxDetail {
            multiplex: id.to_owned(),
            time_ms: now_ms(),
            status: self.mux_status(id)?,
        })
    }
}
