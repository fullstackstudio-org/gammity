//! Prometheus metrics (`/metrics`, text exposition format 0.0.4), hand-written.
//!
//! Label values are bounded by the config (stream, input and output ids, a fixed set of
//! protocols and states); there are no per-PID, per-client or per-user labels.
//!
//! Counters of a stream (`gammity_stream_*_total`) come from the analyzer of the *outgoing*
//! stream, so they only ever go up (an input switch does not reset them); the counters of an
//! input (`gammity_input_*_total`) come from that input's own analyzer and restart from zero
//! when its source is rebuilt, which Prometheus treats as an ordinary counter reset.
//!
//! The failover counter needs memory: [`Metrics`] counts the `input_switch` events of every
//! stream (not the first input a stream starts on) from the moment the API starts, per cause
//! (`gammity_input_switches_total`), and keeps the histogram of the measured output gap of
//! those switches (`gammity_input_switch_gap_seconds`).

use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::{Arc, Mutex, PoisonError};

use gammity_config::model::{Config, HookEndpoint};
use gammity_core::StreamEventKind;
use tokio::sync::broadcast::error::RecvError;

use crate::ApiState;
use crate::dto::{InputHealth, MuxServiceState, MuxState, OutputState, StreamState};
use crate::snapshot::{self, Snapshot};

/// `Content-Type` of the exposition.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Upper bounds (seconds) of the buckets of `gammity_input_switch_gap_seconds`.
pub const SWITCH_GAP_BUCKETS_S: [f64; 11] = [
    0.001, 0.005, 0.01, 0.02, 0.04, 0.1, 0.25, 0.5, 1.0, 5.0, 30.0,
];

/// Input switches of one stream since the API started.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SwitchCounts {
    /// Switches per cause (`failover`, `return`, `manual`, `recovered`).
    pub by_cause: Vec<(&'static str, u64)>,
    /// Gap histogram: switches per bucket of [`SWITCH_GAP_BUCKETS_S`] (not cumulative; the
    /// last entry counts the gaps above the last bound).
    pub gap_buckets: [u64; 12],
    /// Sum of the gaps, seconds.
    pub gap_sum_s: f64,
    /// Switches with a measured gap.
    pub gap_count: u64,
}

impl SwitchCounts {
    fn record(&mut self, cause: &'static str, gap_us: Option<u64>) {
        match self.by_cause.iter_mut().find(|(c, _)| *c == cause) {
            Some((_, n)) => *n += 1,
            None => self.by_cause.push((cause, 1)),
        }
        if let Some(us) = gap_us {
            #[allow(clippy::cast_precision_loss)]
            let s = us as f64 / 1_000_000.0;
            let k = SWITCH_GAP_BUCKETS_S
                .iter()
                .position(|&b| s <= b)
                .unwrap_or(SWITCH_GAP_BUCKETS_S.len());
            self.gap_buckets[k] += 1;
            self.gap_sum_s += s;
            self.gap_count += 1;
        }
    }

    /// All switches.
    pub fn total(&self) -> u64 {
        self.by_cause.iter().map(|(_, n)| n).sum()
    }
}

/// State the metrics need beyond the live counters.
#[derive(Debug, Clone, Default)]
pub struct Metrics {
    switches: Arc<Mutex<HashMap<String, SwitchCounts>>>,
}

impl Metrics {
    /// Counts the input switches of every stream until `cancel` fires.
    pub(crate) fn spawn(
        &self,
        events: &gammity_core::StreamEvents,
        cancel: tokio_util::sync::CancellationToken,
    ) {
        let counts = Arc::clone(&self.switches);
        let mut rx = events.subscribe();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = cancel.cancelled() => return,
                    e = rx.recv() => e,
                };
                match event {
                    // The first input a stream starts on is not a failover.
                    Ok(e) if e.kind == StreamEventKind::InputSwitch && e.from.is_some() => {
                        let (cause, gap) =
                            e.switch.map_or(("failover", None), |m| (m.cause, m.gap_us));
                        counts
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .entry(e.stream.to_string())
                            .or_default()
                            .record(cause, gap);
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    pub(crate) fn switches(&self, stream: &str) -> SwitchCounts {
        self.switches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(stream)
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Gauge,
    Counter,
    Histogram,
}

/// One metric family: its samples are printed together under one `HELP`/`TYPE`.
struct Family {
    name: &'static str,
    help: &'static str,
    kind: Kind,
    samples: Vec<String>,
}

impl Family {
    fn new(name: &'static str, help: &'static str, kind: Kind) -> Self {
        Self {
            name,
            help,
            kind,
            samples: Vec::new(),
        }
    }

    fn add(&mut self, labels: &[(&str, &str)], value: impl Display) {
        self.add_suffixed("", labels, value);
    }

    /// A sample of `<name><suffix>` (`_bucket`, `_sum`, `_count` of a histogram).
    fn add_suffixed(&mut self, suffix: &str, labels: &[(&str, &str)], value: impl Display) {
        let mut line = String::from(self.name);
        line.push_str(suffix);
        if !labels.is_empty() {
            line.push('{');
            for (i, (k, v)) in labels.iter().enumerate() {
                if i > 0 {
                    line.push(',');
                }
                let _ = write!(line, "{k}=\"{}\"", escape(v));
            }
            line.push('}');
        }
        let _ = write!(line, " {value}");
        self.samples.push(line);
    }

    fn render(&self, out: &mut String) {
        if self.samples.is_empty() {
            return;
        }
        let kind = match self.kind {
            Kind::Gauge => "gauge",
            Kind::Counter => "counter",
            Kind::Histogram => "histogram",
        };
        let _ = writeln!(out, "# HELP {} {}", self.name, self.help);
        let _ = writeln!(out, "# TYPE {} {kind}", self.name);
        for s in &self.samples {
            out.push_str(s);
            out.push('\n');
        }
    }
}

/// Escapes a label value: backslash, double quote and newline.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

fn flag(b: bool) -> u8 {
    u8::from(b)
}

const INPUT_STATES: [(InputHealth, &str); 4] = [
    (InputHealth::Stopped, "stopped"),
    (InputHealth::Starting, "starting"),
    (InputHealth::Healthy, "healthy"),
    (InputHealth::Unhealthy, "unhealthy"),
];

const OUTPUT_STATES: [(OutputState, &str); 7] = [
    (OutputState::Idle, "idle"),
    (OutputState::Starting, "starting"),
    (OutputState::Running, "running"),
    (OutputState::Failed, "failed"),
    (OutputState::Stopped, "stopped"),
    (OutputState::Unavailable, "unavailable"),
    (OutputState::Disabled, "disabled"),
];

const MUX_SERVICE_STATES: [(MuxServiceState, &str); 4] = [
    (MuxServiceState::Waiting, "waiting"),
    (MuxServiceState::Running, "running"),
    (MuxServiceState::PidConflict, "pid_conflict"),
    (MuxServiceState::Overflow, "overflow"),
];

fn gauge(name: &'static str, help: &'static str) -> Family {
    Family::new(name, help, Kind::Gauge)
}

fn counter(name: &'static str, help: &'static str) -> Family {
    Family::new(name, help, Kind::Counter)
}

fn histogram(name: &'static str, help: &'static str) -> Family {
    Family::new(name, help, Kind::Histogram)
}

/// Simulcrypt families. Labels: `cas`, or `publisher` (stream or multiplex id) and `service`
/// (the `service_id` in a multiplex, empty for a stream); all bounded by the config. No key
/// material is ever a value or a label.
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn render_simulcrypt(cas: &crate::CasHub, out: &mut String) {
    let status = cas
        .registry()
        .simulcrypt()
        .map(|s| s.status())
        .unwrap_or_default();
    let mut up = gauge(
        "gammity_ecmg_up",
        "1 when the ECMG channel of the CA system is open.",
    );
    let mut errors = counter(
        "gammity_ecmg_errors_total",
        "ECMG errors of the CA system, by kind (connection failures, stream_error messages).",
    );
    let mut ecms = counter("gammity_ecmg_ecms_total", "ECMs received from the ECMG.");
    let mut latency = histogram(
        "gammity_ecmg_ecm_latency_seconds",
        "Time from CW_provision to ECM_response.",
    );
    let mut emm_bytes = counter(
        "gammity_emmg_bytes_total",
        "EMM bytes received from the EMM generators of the CA system.",
    );
    let mut emm_channels = gauge(
        "gammity_emmg_channels",
        "Open EMMG channels of the CA system.",
    );
    for c in &status {
        let l = [("cas", c.id.as_str())];
        up.add(
            &l,
            flag(matches!(c.ecmg, gammity_cas::simulcrypt::EcmgLink::Open(_))),
        );
        errors.add(
            &[("cas", c.id.as_str()), ("kind", "connection")],
            c.failures,
        );
        errors.add(
            &[("cas", c.id.as_str()), ("kind", "stream")],
            c.stream_errors,
        );
        ecms.add(&l, c.ecms);
        let mut cumulative = 0u64;
        for (i, b) in gammity_cas::simulcrypt::ECM_LATENCY_BUCKETS_MS
            .iter()
            .enumerate()
        {
            cumulative += c.latency_buckets.get(i).copied().unwrap_or(0);
            let le = format!("{}", *b as f64 / 1000.0);
            latency.add_suffixed(
                "_bucket",
                &[("cas", c.id.as_str()), ("le", le.as_str())],
                cumulative,
            );
        }
        latency.add_suffixed(
            "_bucket",
            &[("cas", c.id.as_str()), ("le", "+Inf")],
            c.latency_count,
        );
        latency.add_suffixed("_sum", &l, c.latency_sum_us as f64 / 1_000_000.0);
        latency.add_suffixed("_count", &l, c.latency_count);
        emm_bytes.add(&l, c.emm_bytes);
        emm_channels.add(&l, c.emmg_channels);
    }
    let mut cp = counter(
        "gammity_scramble_cp_switches_total",
        "Crypto period (control word) changes of the scrambled stream or service.",
    );
    let mut extended = counter(
        "gammity_scramble_cp_extended_total",
        "Crypto periods extended because an ECM was missing or late.",
    );
    let mut on_air = gauge(
        "gammity_scramble_ecm_on_air",
        "1 when an ECM of at least one CA system is on air.",
    );
    let mut scrambled = counter("gammity_scramble_packets_total", "Packets scrambled.");
    let mut emm_packets = counter(
        "gammity_scramble_emm_packets_total",
        "EMM packets sent (per stream, or per multiplex with service \"\").",
    );
    let reg = cas.registry();
    let mut rows: Vec<(
        String,
        String,
        std::sync::Arc<gammity_cas::scramble::ScrambleStats>,
    )> = reg
        .scrambled_streams()
        .into_iter()
        .filter_map(|id| Some((id.clone(), String::new(), reg.scramble(&id)?.stats)))
        .collect();
    for (mux, m) in reg.mux_scrambles() {
        for (service_id, s) in m.services {
            rows.push((mux.clone(), service_id.to_string(), s.stats));
        }
        if let Some(emm) = m.emm {
            emm_packets.add(
                &[("publisher", mux.as_str()), ("service", "")],
                emm.stats.emm_packets.get(),
            );
        }
    }
    for (publisher, service, st) in &rows {
        let l = [
            ("publisher", publisher.as_str()),
            ("service", service.as_str()),
        ];
        cp.add(&l, st.cp.get());
        extended.add(&l, st.extended.get());
        on_air.add(&l, flag(st.no_ecm.get() == 0));
        scrambled.add(&l, st.scrambled.get());
        if service.is_empty() {
            emm_packets.add(&l, st.emm_packets.get());
        }
    }
    for family in [
        &up,
        &errors,
        &ecms,
        &latency,
        &emm_bytes,
        &emm_channels,
        &cp,
        &extended,
        &on_air,
        &scrambled,
        &emm_packets,
    ] {
        family.render(out);
    }
}

/// The exposition of the whole server.
#[must_use]
pub async fn render(api: &ApiState) -> String {
    let mut out = render_snapshot(&snapshot::collect(api));
    render_sessions(
        &api.session_stats().counters(),
        api.session_stats().dropped(),
        &mut out,
    );
    render_audit(&api.audit().status(), &mut out);
    if let Some(cas) = api.cas() {
        render_cas(cas, &mut out);
        render_simulcrypt(cas, &mut out);
    }
    if let Some(rtmp) = api.rtmp() {
        render_rtmp(&rtmp.snapshot(), &mut out);
    }
    if let Some(cluster) = api.cluster() {
        render_cluster(&cluster.view(), &mut out);
        render_balancer(cluster, &mut out);
        render_controller(&cluster.controller().view(), &mut out);
        render_shared(&cluster.shared().status(&api.config().config()), &mut out);
        if let Some(sb) = cluster.standby() {
            render_standby(&sb.view(), &mut out);
        }
        // Only the controller's table is the cluster's; the others hold a copy.
        if cluster.controller().controller_term().is_some() {
            render_jobs(cluster.placement(), &mut out);
        }
    }
    render_link(api, &mut out);
    if let Some(align) = api.hub().align() {
        render_align(&align.streams(), &align.clock_bounds(), &mut out);
    }
    render_hooks(api, &mut out);
    render_provisioning(api, &mut out);
    let sides: Vec<Tr101290Sides> = api
        .hub()
        .rows()
        .into_iter()
        .map(|row| {
            let sides = api
                .hub()
                .analyzer_sides(&row.id)
                .into_iter()
                .filter_map(|(input, h)| Some((input, h.tr101290()?)))
                .collect();
            (row.id, sides)
        })
        .collect();
    render_tr101290(&sides, &mut out);
    if let Some(transcoders) = api.hub().transcoders() {
        render_transcoders(
            &transcoders.list(),
            transcoders.processes(),
            &api.config().effective_state().inline,
            &mut out,
        );
        render_gpus(&transcoders.gpus().snapshot(), &mut out);
    }
    if let Some(manager) = api.dvr().and_then(gammity_dvr::DvrHandle::get) {
        let config = api.config().effective();
        render_dvr(&manager, &config.streams, &mut out);
    }
    render_dvr_sync(
        &api.link().dvr_mirrors().all(),
        &api.link().dvr_mirrors().repairs(),
        &mut out,
    );
    out
}

/// Archive mirror families (task 15L.9), one sample per mirrored stream (label `stream`).
fn render_dvr_sync(
    mirrors: &[(String, gammity_dvr::sync::MirrorStatus)],
    repairs: &[(String, gammity_dvr::sync::RepairStatus)],
    out: &mut String,
) {
    let mut lag = gauge(
        "gammity_dvr_sync_lag_seconds",
        "How far the mirrored archive is behind its upstream's newest data, in seconds.",
    );
    let mut bytes = counter(
        "gammity_dvr_sync_bytes_total",
        "Archive bytes copied from the upstream since the mirror or the repair started.",
    );
    let mut holes = gauge(
        "gammity_dvr_repair_holes",
        "Holes of a repaired archive after the last pass, by state: pending (an upstream covers them, not filled yet), unfillable (no free sequence numbers), open (no upstream covers them now).",
    );
    for (stream, s) in mirrors {
        let l = [("stream", stream.as_str())];
        if let Some(ms) = s.lag_ms {
            lag.add(&l, format!("{:.3}", ms as f64 / 1000.0));
        }
        bytes.add(&l, s.bytes_total);
    }
    for (stream, s) in repairs {
        bytes.add(&[("stream", stream.as_str())], s.bytes_total);
        holes.add(&[("stream", stream.as_str()), ("state", "open")], s.open());
        holes.add(
            &[("stream", stream.as_str()), ("state", "pending")],
            s.pending,
        );
        holes.add(
            &[("stream", stream.as_str()), ("state", "unfillable")],
            s.unfillable,
        );
    }
    for family in [&lag, &bytes, &holes] {
        family.render(out);
    }
}

/// Link families (AD-72). Labels: `peer` (the ids of `link.peers`, bounded by the config),
/// `direction` (`out` for what this publisher sends) and `reason` (a fixed set). Nothing is
/// printed while no peer is configured and nothing was ever refused.
fn render_link(api: &ApiState, out: &mut String) {
    let config = api.config().config();
    let link = api.link();
    let refusals = link.refusals();
    let (upstreams, _) = link.state().overview();
    if config.link.peers.is_empty() && refusals.iter().all(|(_, n)| *n == 0) && upstreams.is_empty()
    {
        return;
    }
    let mut sessions = gauge(
        "gammity_link_peer_sessions",
        "Running pulls of a link peer.",
    );
    let mut bytes = counter(
        "gammity_link_bytes_total",
        "Bytes sent to (out) a link peer since the start.",
    );
    let mut refused = counter(
        "gammity_link_refusals_total",
        "Refused link requests since the start, per reason.",
    );
    let running = link.sessions().list();
    let totals = link.sessions().bytes_by_peer();
    for peer in &config.link.peers {
        let labels = [("peer", peer.id.as_str())];
        sessions.add(
            &labels,
            running.iter().filter(|s| s.peer() == peer.id).count(),
        );
        bytes.add(
            &[("peer", peer.id.as_str()), ("direction", "out")],
            totals.get(&peer.id).copied().unwrap_or(0),
        );
    }
    for (reason, n) in refusals {
        refused.add(&[("reason", reason)], n);
    }
    let mut up = gauge(
        "gammity_link_upstream_up",
        "Whether a link upstream answers (1: up).",
    );
    let mut skew = gauge(
        "gammity_link_upstream_clock_skew_seconds",
        "Clock difference of a link upstream (upstream minus this server).",
    );
    let mut fetches = counter(
        "gammity_link_upstream_descriptor_fetches_total",
        "Descriptor requests made to a link upstream since the start.",
    );
    for u in &upstreams {
        let labels = [("upstream", u.id.as_str())];
        up.add(&labels, flag(u.state == "up"));
        if let Some(ms) = u.clock_skew_ms {
            #[allow(clippy::cast_precision_loss)]
            skew.add(&labels, ms as f64 / 1000.0);
        }
        fetches.add(&labels, u.descriptor_fetches);
    }
    for family in [&sessions, &bytes, &refused, &up, &skew, &fetches] {
        family.render(out);
    }
}

/// Alignment families (label `stream`, `state`, `kind` or `node`; all bounded by the config):
/// one sample per aligned stream of this server, and the clock bound of every node the plans
/// of this server name.
fn render_align(
    streams: &[(String, crate::dto::StreamAlign)],
    clock_bounds_us: &[(String, i64)],
    out: &mut String,
) {
    use gammity_core::align::AlignState;
    #[allow(clippy::cast_precision_loss)]
    fn secs(ms: i64) -> f64 {
        ms as f64 / 1000.0
    }
    const STATES: [AlignState; 11] = [
        AlignState::Aligned,
        AlignState::Converging,
        AlignState::Behind,
        AlignState::Ahead,
        AlignState::Alone,
        AlignState::NoPlan,
        AlignState::DifferentSource,
        AlignState::Unsupported,
        AlignState::FedByMember,
        AlignState::Off,
        AlignState::NoMemory,
    ];
    let mut state = gauge(
        "gammity_stream_align_state",
        "1 for the alignment state a stream is in, 0 for the others.",
    );
    let mut delay = gauge(
        "gammity_stream_align_delay_seconds",
        "How long an aligned stream holds the content now.",
    );
    let mut target = gauge(
        "gammity_stream_align_target_delay_seconds",
        "How long the plan of the group asks an aligned stream to hold the content.",
    );
    let mut error = gauge(
        "gammity_stream_align_error_seconds",
        "When an aligned stream sends against the plan (positive: later).",
    );
    let mut lag = gauge(
        "gammity_stream_align_lag_seconds",
        "How much later than the earliest member of its set an aligned stream receives the content.",
    );
    let mut buffer = gauge(
        "gammity_stream_align_buffer_bytes",
        "Bytes held by the playout buffer of an aligned stream.",
    );
    let mut steps = counter(
        "gammity_stream_align_steps_total",
        "Steps and gaps of the playout buffer of an aligned stream, by kind (wait, drop, gap).",
    );
    let mut retargets = counter(
        "gammity_stream_align_retargets_total",
        "Moves of the group target an aligned stream was told of.",
    );
    for (id, a) in streams {
        let l = [("stream", id.as_str())];
        for s in STATES {
            state.add(
                &[("stream", id.as_str()), ("state", s.as_str())],
                flag(a.state == s.as_str()),
            );
        }
        if let Some(ms) = a.delay_ms {
            delay.add(&l, secs(i64::try_from(ms).unwrap_or(i64::MAX)));
        }
        if let Some(ms) = a.target_delay_ms {
            target.add(&l, secs(i64::try_from(ms).unwrap_or(i64::MAX)));
        }
        if let Some(ms) = a.error_ms {
            error.add(&l, secs(ms));
        }
        if let Some(ms) = a.lag_ms {
            lag.add(&l, secs(ms));
        }
        buffer.add(&l, a.buffer_bytes);
        for (kind, n) in [
            ("wait", a.steps_wait),
            ("drop", a.steps_drop),
            ("gap", a.gaps),
        ] {
            steps.add(&[("stream", id.as_str()), ("kind", kind)], n);
        }
        retargets.add(&l, a.retargets);
    }
    let mut bound = gauge(
        "gammity_cluster_align_clock_bound_seconds",
        "Bound of the error of the cluster clock of a node against the alignment decider's.",
    );
    for (node, us) in clock_bounds_us {
        #[allow(clippy::cast_precision_loss)]
        bound.add(&[("node", node.as_str())], *us as f64 / 1_000_000.0);
    }
    for family in [
        &state, &delay, &target, &error, &lag, &buffer, &steps, &retargets, &bound,
    ] {
        family.render(out);
    }
}

/// Cluster families (AD-46). Label: `node`, the ids of `cluster.nodes` (bounded by the
/// config); this node itself is not listed.
fn render_cluster(view: &crate::cluster::view::ClusterView, out: &mut String) {
    let mut up = gauge(
        "gammity_cluster_node_up",
        "Whether a cluster node answers its status polls (1: up or draining).",
    );
    let mut rtt = gauge(
        "gammity_cluster_rtt_seconds",
        "Round trip of the last status poll of a cluster node.",
    );
    let mut skew = gauge(
        "gammity_cluster_clock_skew_seconds",
        "Estimated clock difference of a cluster node (node minus this node).",
    );
    for (id, peer) in view.peers() {
        let labels = [("node", id.as_str())];
        let answering = matches!(
            peer.state,
            crate::dto::NodeState::Up | crate::dto::NodeState::Draining
        );
        up.add(&labels, flag(answering));
        if let Some(d) = peer.rtt {
            rtt.add(&labels, d.as_secs_f64());
        }
        if let Some(ms) = peer.skew_ms {
            #[allow(clippy::cast_precision_loss)]
            skew.add(&labels, ms as f64 / 1000.0);
        }
    }
    for family in [&up, &rtt, &skew] {
        family.render(out);
    }
}

/// Balancer families (task 15.9), on nodes with the `balancer` role that decided something.
/// Labels: `node` (the ids of `cluster.nodes`, or `none`) and `reason` (a fixed set).
fn render_balancer(cluster: &crate::cluster::ClusterService, out: &mut String) {
    let mut redirects = counter(
        "gammity_cluster_balancer_redirects_total",
        "Play requests the balancer sent to a node (or served here), by target node and reason.",
    );
    for (node, reason, count) in cluster.balancer_stats().counters() {
        redirects.add(&[("node", node.as_str()), ("reason", reason)], count);
    }
    redirects.render(out);
    // The `play_redirect` hook: how its answers were used (`hook`: a fresh answer, `cached`: a
    // cached one, `default`: the balancer's own choice). Always the three, so a rate is
    // visible from the start.
    let mut outcomes = counter(
        "gammity_cluster_balancer_hook_decisions_total",
        "Play requests put to the play_redirect hook by outcome: hook (a fresh answer steered the viewer), cached (a cached answer did) or default (the balancer's own choice was used).",
    );
    let c = cluster.balancer_stats().redirect().counters();
    for (outcome, n) in [
        ("hook", c.hook),
        ("cached", c.cached),
        ("default", c.default),
    ] {
        outcomes.add(&[("outcome", outcome)], n);
    }
    outcomes.render(out);
}

/// Controller election families (task 15.2). Label `node`: the candidates of the config.
fn render_controller(view: &crate::dto::ControllerView, out: &mut String) {
    let mut controller = gauge(
        "gammity_cluster_controller",
        "1 for the candidate this node knows as the cluster controller, 0 for the others.",
    );
    let mut term = gauge(
        "gammity_cluster_term",
        "Highest controller term this node has seen.",
    );
    for id in &view.candidates {
        controller.add(
            &[("node", id.as_str())],
            flag(view.id.as_deref() == Some(id.as_str())),
        );
    }
    term.add(&[], view.term);
    for family in [&controller, &term] {
        family.render(out);
    }
}

/// Placement families (task 15.6), exported by the controller only, from its assignment
/// table. Label `state`: `assigned`, `moving` and the pending reasons (bounded).
fn render_jobs(placement: &crate::cluster::assignments::Placement, out: &mut String) {
    let table = placement.table();
    let mut jobs = gauge(
        "gammity_cluster_jobs",
        "Jobs of the cluster's assignment table on this node, by state.",
    );
    let assigned = table
        .entries
        .values()
        .filter(|e| e.handover_from.is_none())
        .count();
    let moving = table.entries.len() - assigned;
    jobs.add(&[("state", "assigned")], assigned as u64);
    jobs.add(&[("state", "moving")], moving as u64);
    for code in [
        crate::cluster::table::PendingCode::NoGroup,
        crate::cluster::table::PendingCode::NoCandidates,
        crate::cluster::table::PendingCode::NoCapacity,
        crate::cluster::table::PendingCode::Stopping,
        crate::cluster::table::PendingCode::Fencing,
    ] {
        let n = table.pending.values().filter(|p| p.code == code).count();
        jobs.add(&[("state", code.as_str())], n as u64);
    }
    jobs.render(out);
    let mut moves = counter(
        "gammity_cluster_job_moves_total",
        "Jobs this node moved between cluster nodes as controller.",
    );
    moves.add(&[], placement.moves_total());
    moves.render(out);
}

/// Hot-standby pair families (task 15.12). Label `state`: `init`, `active`, `passive`.
fn render_standby(view: &crate::dto::StandbyView, out: &mut String) {
    use crate::dto::StandbyRole;
    let mut active = gauge(
        "gammity_cluster_standby_active",
        "1 while this node is the active node of its hot-standby pair (its push outputs send).",
    );
    let mut state = gauge(
        "gammity_cluster_standby_state",
        "1 for the role this node of a hot-standby pair has now, 0 for the others.",
    );
    let mut peer = gauge(
        "gammity_cluster_standby_peer_up",
        "Whether the peer of the hot-standby pair answered its heartbeat within dead_after_ms.",
    );
    let mut transitions = counter(
        "gammity_cluster_standby_transitions_total",
        "Role changes of this node of a hot-standby pair since the start.",
    );
    active.add(&[], flag(view.role == StandbyRole::Active));
    for (name, role) in [
        ("init", StandbyRole::Init),
        ("active", StandbyRole::Active),
        ("passive", StandbyRole::Passive),
    ] {
        state.add(&[("state", name)], flag(view.role == role));
    }
    peer.add(&[], flag(view.peer.up));
    transitions.add(&[], view.transitions);
    for family in [&active, &state, &peer, &transitions] {
        family.render(out);
    }
}

/// Shared config families (task 15.3).
fn render_shared(status: &crate::dto::SharedSync, out: &mut String) {
    let mut out_of_sync = gauge(
        "gammity_cluster_config_out_of_sync",
        "1 while this node refuses the newest shared config of the cluster and runs its last good config.",
    );
    let mut term = gauge(
        "gammity_cluster_shared_term",
        "Term of the shared config revision this node applied last (0: none).",
    );
    let mut seq = gauge(
        "gammity_cluster_shared_seq",
        "Counter of the shared config revision this node applied last (0: none).",
    );
    out_of_sync.add(&[], flag(status.out_of_sync));
    term.add(&[], status.applied.map_or(0, |r| r.term));
    seq.add(&[], status.applied.map_or(0, |r| r.seq));
    for family in [&out_of_sync, &term, &seq] {
        family.render(out);
    }
}

/// DVR families, one sample per archive. The `stream` label is the archive name (the id of its
/// stream, also for archives of streams that are gone); no paths.
fn render_dvr(
    manager: &gammity_dvr::DvrManager,
    streams: &[gammity_config::model::Stream],
    out: &mut String,
) {
    use crate::dto::DvrState;
    let mut bytes = gauge(
        "gammity_dvr_bytes",
        "Bytes of recorded data on disk, per archive.",
    );
    let mut seconds = gauge(
        "gammity_dvr_seconds",
        "Seconds of recorded data, per archive.",
    );
    let mut dropped = counter(
        "gammity_dvr_dropped_segments_total",
        "Segments the archive lost because the writer could not keep up or the disk refused them.",
    );
    let mut state = gauge(
        "gammity_dvr_state",
        "State of the archive: 1 for the current state, 0 for the others.",
    );
    for s in manager.all_stats() {
        let name = s.name.as_str();
        let l = [("stream", name)];
        bytes.add(&l, s.bytes);
        seconds.add(&l, format!("{:.3}", s.seconds));
        dropped.add(&l, s.dropped_segments);
        let configured = streams
            .iter()
            .any(|c| c.id == name && crate::dvr::records(c));
        let now = crate::dvr::state_of(&s, configured);
        for st in DvrState::ALL {
            state.add(&[("stream", name), ("state", st.as_str())], flag(st == now));
        }
    }
    let mut free = gauge(
        "gammity_dvr_disk_free_bytes",
        "Free space on the archive disk, as the last janitor run saw it.",
    );
    if let Some(n) = manager.disk_free_bytes() {
        free.add(&[], n);
    }
    for family in [&bytes, &seconds, &dropped, &state, &free] {
        family.render(out);
    }
}

/// `labels` with the `stream` label of an inline transcoder's stream added (see
/// [`render_transcoders`]).
fn with_stream<'a>(
    mut labels: Vec<(&'a str, &'a str)>,
    parent: Option<&'a str>,
) -> Vec<(&'a str, &'a str)> {
    if let Some(parent) = parent {
        labels.push(("stream", parent));
    }
    labels
}

/// Transcoder families. Labels: `transcoder` and `rendition` (ids from the config; for a
/// stream that is transcoded inline the real internal ids, `tv~transcode`), and `stream`, the
/// stream an inline transcoder belongs to (AD-75). A standalone transcoder has no `stream`
/// label, so its series are what they always were; an inline transcoder has exactly one
/// stream, so the label adds no series.
fn render_transcoders(
    list: &[gammity_transcode::TranscoderStatus],
    processes: usize,
    inline: &gammity_config::inline::InlineMap,
    out: &mut String,
) {
    use gammity_transcode::TranscoderState;
    let mut running = gauge(
        "gammity_transcoder_processes",
        "ffmpeg worker processes running right now.",
    );
    running.add(&[], processes);
    let mut state = gauge(
        "gammity_transcoder_state",
        "State of the transcoder: 1 for the current state, 0 for the others.",
    );
    let mut restarts = counter(
        "gammity_transcoder_restarts_total",
        "Worker starts after the first one.",
    );
    let mut failures = counter(
        "gammity_transcoder_failures_total",
        "Workers that ended without being asked to (exit, crash, stall, watchdog).",
    );
    let mut speed = gauge(
        "gammity_transcoder_speed",
        "Encoding speed of the running worker relative to real time.",
    );
    let mut fps = gauge(
        "gammity_transcoder_fps",
        "Encoding frame rate of the running worker.",
    );
    let mut dropped = counter(
        "gammity_transcoder_input_dropped_chunks_total",
        "Source chunks not written to ffmpeg because it fell behind or the feeder lagged.",
    );
    let mut jumps = counter(
        "gammity_transcoder_timeline_jumps_total",
        "Jumps of the source timeline folded into a continuous one before ffmpeg.",
    );
    let mut bytes = counter(
        "gammity_transcoder_rendition_bytes_total",
        "Bytes ffmpeg delivered on a rendition.",
    );
    let mut subscribers = gauge(
        "gammity_transcoder_rendition_subscribers",
        "transcode inputs reading a rendition right now.",
    );
    for t in list {
        // The parent of an inline transcoder (`tv~transcode` -> `tv`); `None` for a
        // standalone one.
        let parent = inline.parent_of(&t.id);
        let l = with_stream(vec![("transcoder", t.id.as_str())], parent);
        for s in TranscoderState::ALL {
            state.add(
                &with_stream(
                    vec![("transcoder", t.id.as_str()), ("state", s.as_str())],
                    parent,
                ),
                flag(s == t.state),
            );
        }
        restarts.add(&l, t.restarts);
        failures.add(&l, t.stats.failures);
        dropped.add(&l, t.stats.input_dropped + t.stats.input_lagged);
        jumps.add(&l, t.stats.timeline_jumps);
        if t.state == TranscoderState::Running
            && let Some(p) = &t.progress
        {
            if let Some(v) = p.speed {
                speed.add(&l, format!("{v:.3}"));
            }
            if let Some(v) = p.fps {
                fps.add(&l, format!("{v:.2}"));
            }
        }
        for r in &t.renditions {
            let rl = with_stream(
                vec![("transcoder", t.id.as_str()), ("rendition", r.id.as_str())],
                parent,
            );
            bytes.add(&rl, r.bytes);
            subscribers.add(&rl, r.subscribers);
        }
    }
    for family in [
        &running,
        &state,
        &restarts,
        &failures,
        &speed,
        &fps,
        &dropped,
        &jumps,
        &bytes,
        &subscribers,
    ] {
        family.render(out);
    }
}

/// GPU families (task 13.6). Label `device`: `nvidia:<index>` or a render node path.
fn render_gpus(gpus: &[gammity_transcode::GpuStatus], out: &mut String) {
    let mut sessions = gauge(
        "gammity_gpu_sessions",
        "Sessions gammity reserved on the GPU (kind: decode or encode).",
    );
    let mut limit = gauge(
        "gammity_gpu_sessions_limit",
        "Most sessions gammity starts on the GPU.",
    );
    let mut memory = gauge(
        "gammity_gpu_memory_bytes",
        "Video memory: reserved (gammity's estimate), used and total (measured), limit.",
    );
    let mut util = gauge(
        "gammity_gpu_utilization",
        "Measured utilisation of the GPU (engine: gpu, encoder, decoder), 0 to 1.",
    );
    let mut degraded = gauge(
        "gammity_gpu_degraded",
        "1 while the GPU is avoided after a device error.",
    );
    let mib = |mb: u64| mb.saturating_mul(1024 * 1024);
    for g in gpus {
        let d = g.id.as_str();
        sessions.add(&[("device", d), ("kind", "decode")], g.decode_sessions);
        sessions.add(&[("device", d), ("kind", "encode")], g.encode_sessions);
        limit.add(&[("device", d)], g.max_sessions);
        memory.add(
            &[("device", d), ("kind", "reserved")],
            mib(g.memory_reserved_mb),
        );
        if let Some(m) = g.max_memory_mb {
            memory.add(&[("device", d), ("kind", "limit")], mib(m));
        }
        if let Some(u) = &g.usage {
            if let Some(v) = u.memory_used_mb {
                memory.add(&[("device", d), ("kind", "used")], mib(v));
            }
            if let Some(v) = u.memory_total_mb {
                memory.add(&[("device", d), ("kind", "total")], mib(v));
            }
            for (engine, v) in [
                ("gpu", u.utilization),
                ("encoder", u.encoder_utilization),
                ("decoder", u.decoder_utilization),
            ] {
                if let Some(v) = v {
                    util.add(
                        &[("device", d), ("engine", engine)],
                        format!("{:.3}", v / 100.0),
                    );
                }
            }
        }
        degraded.add(&[("device", d)], flag(g.degraded));
    }
    for family in [&sessions, &limit, &memory, &util, &degraded] {
        family.render(out);
    }
}

/// RTMP ingest families. Labels: `stream` and `input` (ids from the config); no client
/// addresses, names or keys.
fn render_rtmp(snapshot: &gammity_input::rtmp::RtmpSnapshot, out: &mut String) {
    let mut publishers = gauge(
        "gammity_rtmp_publishers",
        "RTMP publishers connected right now.",
    );
    publishers.add(&[], snapshot.publishers.len());
    let mut bytes = counter(
        "gammity_rtmp_publisher_bytes",
        "Media bytes received from the connected RTMP publisher of an input.",
    );
    let mut dropped = counter(
        "gammity_rtmp_publisher_dropped_frames",
        "Frames of the connected RTMP publisher dropped because it sent faster than real time.",
    );
    for p in &snapshot.publishers {
        let labels = [("stream", p.stream.as_str()), ("input", p.input.as_str())];
        bytes.add(&labels, p.stats.bytes.get());
        dropped.add(&labels, p.stats.dropped_frames.get());
    }
    for family in [&publishers, &bytes, &dropped] {
        family.render(out);
    }
}

/// The TR 101 290 reports of one stream: per side (`None` = outgoing stream) the report.
type Tr101290Sides = (
    String,
    Vec<(
        Option<String>,
        Arc<gammity_core::analyzer::tr101290::Tr101290Snapshot>,
    )>,
);

/// ETSI TR 101 290 families. To keep the number of series bounded, the per-indicator counters
/// only appear for indicators that counted an error (most streams have none), next to one
/// state gauge per priority. Labels: `stream`, `input` (input families), `priority` (1-3) and
/// `indicator` (the official name, a fixed set). The counters restart from zero when the
/// counters are reset in the dashboard, like an input's counters after a restart.
fn render_tr101290(streams: &[Tr101290Sides], out: &mut String) {
    let mut stream_errors = counter(
        "gammity_stream_tr101290_errors_total",
        "ETSI TR 101 290 errors of the outgoing stream, per indicator that counted any.",
    );
    let mut stream_state = gauge(
        "gammity_stream_tr101290_error",
        "1 when a TR 101 290 indicator of this priority is in error on the outgoing stream.",
    );
    let mut input_errors = counter(
        "gammity_input_tr101290_errors_total",
        "ETSI TR 101 290 errors of the input, per indicator that counted any.",
    );
    let mut input_state = gauge(
        "gammity_input_tr101290_error",
        "1 when a TR 101 290 indicator of this priority is in error on the input.",
    );
    const PRIORITIES: [&str; 3] = ["1", "2", "3"];
    for (stream, sides) in streams {
        for (input, report) in sides {
            let (errors, state) = match input {
                None => (&mut stream_errors, &mut stream_state),
                Some(_) => (&mut input_errors, &mut input_state),
            };
            for (p, name) in (1u8..=3).zip(PRIORITIES) {
                let error = flag(report.priority_in_error(p));
                match input {
                    None => state.add(&[("stream", stream), ("priority", name)], error),
                    Some(i) => state.add(
                        &[("stream", stream), ("input", i), ("priority", name)],
                        error,
                    ),
                }
            }
            for i in report.indicators.iter().filter(|i| i.count > 0) {
                let priority = PRIORITIES
                    .get(usize::from(i.indicator.priority().saturating_sub(1)))
                    .copied()
                    .unwrap_or("3");
                let name = i.indicator.name();
                match input {
                    None => errors.add(
                        &[
                            ("stream", stream),
                            ("priority", priority),
                            ("indicator", name),
                        ],
                        i.count,
                    ),
                    Some(input) => errors.add(
                        &[
                            ("stream", stream),
                            ("input", input),
                            ("priority", priority),
                            ("indicator", name),
                        ],
                        i.count,
                    ),
                }
            }
        }
    }
    for family in [&stream_errors, &stream_state, &input_errors, &input_state] {
        family.render(out);
    }
}

/// Counters of the ended client sessions. Labels: `stream` (an id from the config) and
/// `protocol` (a fixed set); no per-user or per-client labels.
fn render_sessions(counters: &crate::session_stats::Counters, dropped: u64, out: &mut String) {
    let mut ended = counter(
        "gammity_sessions_ended_total",
        "Client sessions that ended, by stream and protocol.",
    );
    let mut watch = counter(
        "gammity_watch_seconds_total",
        "Seconds clients spent watching, summed over the sessions that ended, by stream.",
    );
    for ((stream, protocol), n) in &counters.ended {
        ended.add(
            &[("stream", stream.as_str()), ("protocol", protocol.as_str())],
            n,
        );
    }
    for (stream, ms) in &counters.watch_ms {
        #[allow(clippy::cast_precision_loss)]
        watch.add(&[("stream", stream.as_str())], *ms as f64 / 1000.0);
    }
    let mut viewer = counter(
        "gammity_viewer_sessions_ended_total",
        "Client sessions admitted by a signed viewer token that ended, by end reason \
         (replaced_by_newer_session and viewer_limit come from the per-viewer stream limit, \
         token_bound from a token bound to one session).",
    );
    for (reason, n) in &counters.viewer_ended {
        viewer.add(&[("reason", reason.as_str())], n);
    }
    let mut lost = counter(
        "gammity_session_records_dropped_total",
        "Session records that were not written because the writer queue was full or a write failed.",
    );
    lost.add(&[], dropped);
    for family in [&ended, &watch, &viewer, &lost] {
        family.render(out);
    }
}

/// Hook families. Labels: `hook` (an id of `hooks.endpoints`), `point` (`input.resolve`,
/// `config.validate`, `epg.fetch`) and `result`; all bounded by the config. Counts start when
/// the endpoint is built and begin again when its definition changes. No URL, header value or
/// answer is ever a value or a label.
fn render_hooks(api: &ApiState, out: &mut String) {
    use crate::hooks::stats::DURATION_BUCKETS_S;
    let hooks = api.hooks().snapshot(&api.config().config());
    let config = api.config().config();
    let mut calls = counter(
        "gammity_hook_calls_total",
        "Calls to hook endpoints by hook point and result (ok, refused, error, timeout, breaker_open).",
    );
    let mut duration = histogram(
        "gammity_hook_call_duration_seconds",
        "How long calls to a hook endpoint took, calls that were not sent excluded.",
    );
    let mut cache = counter(
        "gammity_hook_cache_total",
        "Resolve answers served without a call: from the cache (hit) or an old answer because the hook failed (stale).",
    );
    let mut breaker = gauge(
        "gammity_hook_breaker_open",
        "1 while the breaker of a hook endpoint is open (calls wait before the next try).",
    );
    let mut in_flight = gauge(
        "gammity_hook_in_flight",
        "Calls to a hook endpoint running now.",
    );
    for h in &hooks {
        let point = config
            .hooks
            .endpoints
            .iter()
            .find(|e| e.id() == h.id)
            .map_or("", HookEndpoint::hook_point);
        let s = &h.stats;
        for (result, n) in [
            ("ok", s.ok),
            ("refused", s.refused),
            ("error", s.errors),
            ("timeout", s.timeouts),
            ("breaker_open", s.breaker_open),
        ] {
            calls.add(&[("hook", &h.id), ("point", point), ("result", result)], n);
        }
        let hook = [("hook", h.id.as_str())];
        let mut cumulative = 0u64;
        for (i, bound) in DURATION_BUCKETS_S.iter().enumerate() {
            cumulative += s.duration_buckets[i];
            let le = bound.to_string();
            duration.add_suffixed(
                "_bucket",
                &[("hook", h.id.as_str()), ("le", le.as_str())],
                cumulative,
            );
        }
        duration.add_suffixed(
            "_bucket",
            &[("hook", h.id.as_str()), ("le", "+Inf")],
            s.duration_count,
        );
        #[allow(clippy::cast_precision_loss)]
        duration.add_suffixed("_sum", &hook, s.duration_sum_ms as f64 / 1000.0);
        duration.add_suffixed("_count", &hook, s.duration_count);
        cache.add(&[("hook", &h.id), ("result", "hit")], s.cache_hits);
        cache.add(&[("hook", &h.id), ("result", "stale")], s.stale_served);
        breaker.add(&hook, flag(h.state == crate::hooks::HookState::Open));
        in_flight.add(&hook, s.in_flight);
    }
    for family in [&calls, &duration, &cache, &breaker, &in_flight] {
        family.render(out);
    }
    render_hook_queues(api, &hooks, out);
    render_hook_bindings(api, &config, out);
}

/// What the round 3 bindings did. Labels: `hook`, `stream` and `exporter`, all ids of the
/// config; `result` is a fixed set. `input_select`: the questions each stream asked its hook
/// and the ones without a usable answer. `alert_enrich`: what each exporter did with the
/// answers (`enriched`, `suppressed` by the hook, `failed` and sent unchanged).
fn render_hook_bindings(api: &ApiState, config: &Config, out: &mut String) {
    let mut asked = counter(
        "gammity_hook_select_questions_total",
        "Questions a stream asked its input_select hook since the task started.",
    );
    let mut failed = counter(
        "gammity_hook_select_failed_total",
        "Questions to an input_select hook that gave no usable answer.",
    );
    for s in api.hooks().select_states().snapshot() {
        let labels = [("hook", s.hook.as_str()), ("stream", s.stream.as_str())];
        asked.add(&labels, s.asked);
        failed.add(&labels, s.failed);
    }
    let mut enrich = counter(
        "gammity_alert_enrich_total",
        "Alerts of an exporter with an alert_enrich hook by result: enriched (fields added), suppressed (dropped by the hook, may_suppress) or failed (sent unchanged).",
    );
    for exporter in &config.monitoring.exporters {
        let Some(binding) = exporter.enrich() else {
            continue;
        };
        let Some(stats) = api.monitoring().get(exporter.id()).and_then(|b| b.stats) else {
            continue;
        };
        let s = stats.snapshot();
        for (result, n) in [
            ("enriched", s.enriched),
            ("suppressed", s.enrich_suppressed),
            ("failed", s.enrich_failed),
        ] {
            enrich.add(
                &[
                    ("exporter", exporter.id()),
                    ("hook", binding.hook.as_str()),
                    ("result", result),
                ],
                n,
            );
        }
    }
    for family in [&asked, &failed, &enrich] {
        family.render(out);
    }
}

/// The queues of the notify endpoints (`session_events`). Labels: `hook` and, for the drops,
/// `reason`; both bounded (an id of the config, five fixed reasons).
fn render_hook_queues(api: &ApiState, hooks: &[crate::hooks::HookSnapshot], out: &mut String) {
    let mut events = gauge(
        "gammity_hook_queue_events",
        "Events of a notify hook endpoint that are not delivered yet (memory and spool).",
    );
    let mut bytes = gauge(
        "gammity_hook_queue_bytes",
        "Bytes in the on-disk spool of a notify hook endpoint.",
    );
    let mut dropped = counter(
        "gammity_hook_dropped_total",
        "Events a notify hook endpoint lost, by reason (queue_full, spool_full, expired, refused, disk_error).",
    );
    for h in hooks {
        let Some(q) = api.hook_notify().snapshot(&h.id) else {
            continue;
        };
        let hook = [("hook", h.id.as_str())];
        events.add(&hook, q.queued);
        bytes.add(&hook, q.spooled_bytes);
        for (reason, n) in [
            ("queue_full", q.dropped.queue_full),
            ("spool_full", q.dropped.spool_full),
            ("expired", q.dropped.expired),
            ("refused", q.dropped.refused),
            ("disk_error", q.dropped.disk_error),
        ] {
            dropped.add(&[("hook", h.id.as_str()), ("reason", reason)], n);
        }
    }
    for family in [&events, &bytes, &dropped] {
        family.render(out);
    }
}

/// Provisioning families. Labels: `source` (an id of `provisioning.sources`) and `action`
/// (`add`, `update`, `enable`, `disable`, `remove`); both bounded by the config.
fn render_provisioning(api: &ApiState, out: &mut String) {
    let config = api.config().config();
    let mut pending = gauge(
        "gammity_provisioning_pending",
        "Items of the pending proposal of a provisioning source, by action.",
    );
    let mut success = gauge(
        "gammity_provisioning_last_success_timestamp_seconds",
        "Unix time of the last run of a provisioning source that worked.",
    );
    for def in &config.provisioning.sources {
        // Only what is already known: a scrape never parses, proposes or validates.
        let s = api.provisioning().cached_status(api, def);
        let id = s.id.as_str();
        for (action, n) in [
            ("add", s.pending.add),
            ("update", s.pending.update),
            ("enable", s.pending.enable),
            ("disable", s.pending.disable),
            ("remove", s.pending.remove),
        ] {
            pending.add(&[("source", id), ("action", action)], n);
        }
        if let Some(at) = s
            .last_success
            .as_deref()
            .and_then(|t| t.parse::<jiff::Timestamp>().ok())
        {
            success.add(&[("source", id)], at.as_second());
        }
    }
    for family in [&pending, &success] {
        family.render(out);
    }
}

/// The audit log's own health: lost records and whether the files are writable.
fn render_audit(status: &crate::audit::AuditStatus, out: &mut String) {
    let mut lost = counter(
        "gammity_audit_records_dropped_total",
        "Audit records that were not written because the writer queue was full or a write failed.",
    );
    lost.add(&[], status.dropped);
    let mut writable = gauge(
        "gammity_audit_writable",
        "1 while the audit log files can be written, 0 after a failed write.",
    );
    writable.add(&[], u8::from(status.writable));
    for family in [&lost, &writable] {
        family.render(out);
    }
}

/// Softcam and descrambling families. Labels: `softcam`, or `stream` and `input`; all bounded
/// by the config. Response times are gauges of the last, mean and 95th-percentile answer (the
/// client keeps the last 128 answers, not a histogram). No key material is ever a value or
/// a label.
#[allow(clippy::too_many_lines)]
fn render_cas(cas: &crate::CasHub, out: &mut String) {
    use crate::dto::SoftcamState;
    let ms = |v: Option<u32>| f64::from(v.unwrap_or(0)) / 1000.0;
    let mut up = gauge(
        "gammity_softcam_up",
        "1 when the softcam is connected and logged in.",
    );
    let mut connects = counter(
        "gammity_softcam_connects_total",
        "Successful softcam logins.",
    );
    let mut requests = counter(
        "gammity_softcam_ecm_requests_total",
        "ECM requests sent to the softcam.",
    );
    let mut ok = counter(
        "gammity_softcam_ecm_ok_total",
        "ECM answers with control words.",
    );
    let mut failures = counter(
        "gammity_softcam_ecm_failures_total",
        "ECM requests that failed, by reason (empty answer or timeout).",
    );
    let mut not_sent = counter(
        "gammity_softcam_ecm_not_sent_total",
        "ECMs not sent to the softcam, by reason: deduped (already answered, in flight or waiting), suppressed (backoff, demotion, or another ECM channel delivers), capped (waited for max_ecm_per_s).",
    );
    let mut resp = gauge(
        "gammity_softcam_ecm_response_seconds",
        "ECM response time of the softcam: last answer, mean, and 95th percentile of the last 128.",
    );
    for s in cas.softcams() {
        let l = [("softcam", s.id.as_str())];
        up.add(&l, flag(s.state == SoftcamState::Connected));
        connects.add(&l, s.connects);
        requests.add(&l, s.ecm.requests);
        ok.add(&l, s.ecm.ok);
        failures.add(
            &[("softcam", s.id.as_str()), ("reason", "empty")],
            s.ecm.empty,
        );
        failures.add(
            &[("softcam", s.id.as_str()), ("reason", "timeout")],
            s.ecm.timeouts,
        );
        for (reason, v) in [
            ("deduped", s.ecm.deduped),
            ("suppressed", s.ecm.suppressed),
            ("capped", s.ecm.capped),
        ] {
            not_sent.add(&[("softcam", s.id.as_str()), ("reason", reason)], v);
        }
        if s.ecm.last_ms.is_some() {
            resp.add(
                &[("softcam", s.id.as_str()), ("stat", "last")],
                ms(s.ecm.last_ms),
            );
            resp.add(
                &[("softcam", s.id.as_str()), ("stat", "mean")],
                ms(s.ecm.avg_ms),
            );
            resp.add(
                &[("softcam", s.id.as_str()), ("stat", "p95")],
                ms(s.ecm.p95_ms),
            );
        }
    }
    let mut state = gauge(
        "gammity_descramble_descrambling",
        "1 when the input descrambles (state descrambling).",
    );
    let mut cw = counter(
        "gammity_descramble_cw_changes_total",
        "Control word changes seen by the descrambler.",
    );
    let mut missing = counter(
        "gammity_descramble_missing_key_packets_total",
        "Scrambled packets the descrambler had no usable key for.",
    );
    let mut bad = counter(
        "gammity_descramble_bad_key_total",
        "Times a key was recognised as wrong.",
    );
    let mut ecm_failed = counter(
        "gammity_descramble_ecm_failures_total",
        "ECMs of the input that got no control words (empty, timeout, lost, or no softcam).",
    );
    for (stream, inputs) in cas.registry().all() {
        for i in inputs.iter() {
            let l = [("stream", stream.as_str()), ("input", i.input.as_str())];
            let snap = i.stats.snapshot();
            state.add(
                &l,
                flag(snap.state == gammity_cas::DescrambleState::Descrambling),
            );
            cw.add(&l, snap.cw_changes);
            missing.add(&l, snap.undescrambled);
            bad.add(&l, snap.bad_key);
            if let Some(c) = i.cam.as_ref().map(|c| c.snapshot()) {
                ecm_failed.add(&l, c.empty + c.timeouts + c.failed + c.no_cam);
            }
        }
    }
    for family in [
        &up,
        &connects,
        &requests,
        &ok,
        &failures,
        &not_sent,
        &resp,
        &state,
        &cw,
        &missing,
        &bad,
        &ecm_failed,
    ] {
        family.render(out);
    }
}

/// The exposition of one reading.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn render_snapshot(snap: &Snapshot) -> String {
    let sys = &snap.system;
    let mut build = gauge("gammity_build_info", "Version of this gammity build.");
    build.add(&[("version", env!("CARGO_PKG_VERSION"))], 1);
    let mut uptime = gauge("gammity_uptime_seconds", "Seconds since gammity started.");
    uptime.add(&[], sys.uptime_s);
    let mut streams_total = gauge("gammity_streams", "Number of configured streams.");
    streams_total.add(&[], sys.streams);
    let mut streams_onair = gauge(
        "gammity_streams_onair",
        "Number of streams that are on air.",
    );
    streams_onair.add(&[], sys.streams_onair);
    let mut sessions_total = gauge("gammity_sessions", "Number of client sessions right now.");
    sessions_total.add(&[], sys.sessions);

    let mut onair = gauge("gammity_stream_onair", "1 when the stream is on air.");
    let mut idle = gauge(
        "gammity_stream_idle",
        "1 when an on-demand stream is stopped because nobody watches.",
    );
    let mut in_bps = gauge(
        "gammity_stream_input_bitrate_bps",
        "Bitrate of the active input, bits per second.",
    );
    let mut out_bps = gauge(
        "gammity_stream_output_bitrate_bps",
        "Bitrate of the outgoing stream, bits per second.",
    );
    let mut cc = counter(
        "gammity_stream_cc_errors_total",
        "Continuity counter errors in the outgoing stream.",
    );
    let mut pes = counter(
        "gammity_stream_pes_errors_total",
        "PES header and length errors in the outgoing stream.",
    );
    let mut pcr = counter(
        "gammity_stream_pcr_errors_total",
        "PCR discontinuity and repetition errors in the outgoing stream.",
    );
    let mut scrambled = gauge(
        "gammity_stream_scrambled",
        "1 when the outgoing stream carries scrambled packets.",
    );
    let mut scte35 = counter(
        "gammity_scte35_cues_total",
        "SCTE-35 sections (repeats not counted) in the outgoing stream, per command.",
    );
    let mut stream_sessions = gauge(
        "gammity_stream_sessions",
        "Client sessions of the stream, per delivery protocol.",
    );
    let mut active_priority = gauge(
        "gammity_stream_active_input_priority",
        "Failover priority of the input on air (1 is the highest).",
    );
    let mut failovers = counter(
        "gammity_stream_failovers_total",
        "Input switches of the stream since gammity started.",
    );
    let mut switches = counter(
        "gammity_input_switches_total",
        "Input switches of the stream since gammity started, per cause (failover, return, manual, recovered, maintenance).",
    );
    let mut switch_gap = histogram(
        "gammity_input_switch_gap_seconds",
        "Time between the last packet of the old input and the first packet of the new one in the output, per input switch.",
    );
    let mut restarts = counter(
        "gammity_stream_restarts_total",
        "Restarts of the stream task after a failure.",
    );
    let mut input_up = gauge("gammity_input_up", "1 when data arrives on the input.");
    let mut input_bps = gauge(
        "gammity_input_bitrate_bps",
        "Bitrate of the input, bits per second.",
    );
    let mut input_cc = counter(
        "gammity_input_cc_errors_total",
        "Continuity counter errors on the input.",
    );
    let mut input_pes = counter(
        "gammity_input_pes_errors_total",
        "PES header and length errors on the input.",
    );
    let mut input_pcr = counter(
        "gammity_input_pcr_errors_total",
        "PCR discontinuity and repetition errors on the input.",
    );
    let mut input_health = gauge(
        "gammity_input_health",
        "Health of the input as the failover controller sees it (one series per state).",
    );
    let mut stable_buffer = gauge(
        "gammity_input_stable_buffer_seconds",
        "Media held by the delay buffer of a stable input (its current delay).",
    );
    let mut stable_target = gauge(
        "gammity_input_stable_delay_seconds",
        "Target delay of a stable input.",
    );
    let mut stable_bytes = gauge(
        "gammity_input_stable_buffer_bytes",
        "Bytes held by the delay buffer of a stable input.",
    );
    let mut stable_underruns = counter(
        "gammity_input_stable_underruns_total",
        "Times the delay buffer of a stable input ran dry.",
    );
    let mut stable_stall = counter(
        "gammity_input_stable_stall_seconds_total",
        "Seconds a stable input held its output after underruns.",
    );
    let mut stable_skips = counter(
        "gammity_input_stable_skips_total",
        "Times a stable input skipped forward to its delay after an outage.",
    );
    let mut stable_gaps = counter(
        "gammity_input_stable_gaps_total",
        "GOPs missing on every source of a stable input.",
    );
    let mut stable_won = counter(
        "gammity_input_stable_source_units_total",
        "GOPs of each source of a stable input that went to the output.",
    );
    let mut fetch_segments = counter(
        "gammity_input_fetch_segments_total",
        "Segments (HLS) or connections (HTTP) that delivered.",
    );
    let mut fetch_failures = counter(
        "gammity_input_fetch_segment_failures_total",
        "Segments given up after their retries.",
    );
    let mut fetch_retries = counter(
        "gammity_input_fetch_retries_total",
        "Requests repeated after a failure.",
    );
    let mut fetch_refetches = counter(
        "gammity_input_fetch_refetches_total",
        "Playlists fetched again out of turn (stuck playlist, expired token).",
    );
    let mut mirror_up = gauge(
        "gammity_input_mirror_up",
        "1 when a URL (the main URL or a mirror) of an input is usable.",
    );
    let mut mirror_score = gauge(
        "gammity_input_mirror_score",
        "Health score (0 to 100) of a URL of an input.",
    );
    let mut output_status = gauge(
        "gammity_output_status",
        "State of the output (one series per state).",
    );
    let mut output_bytes = counter("gammity_output_bytes_total", "Bytes the output delivered.");
    let mut output_drops = counter(
        "gammity_output_dropped_chunks_total",
        "Chunks the output dropped because it could not keep up.",
    );
    let mut output_failures = counter(
        "gammity_output_failures_total",
        "Times the output failed and was restarted.",
    );
    let mut t = TransportFamilies::new();

    let mut input_paths = BondFamilies::new(BondSide::Input);
    let mut output_paths = BondFamilies::new(BondSide::Output);

    for s in &snap.streams {
        let id = s.id.as_str();
        let l = [("stream", id)];
        onair.add(&l, flag(s.onair()));
        idle.add(&l, flag(s.status == StreamState::Idle));
        in_bps.add(&l, s.input_bps);
        out_bps.add(&l, s.output_bps);
        failovers.add(&l, s.failovers);
        for (cause, n) in &s.switches.by_cause {
            switches.add(&[("stream", id), ("reason", cause)], n);
        }
        if s.switches.gap_count > 0 {
            let mut cumulative = 0u64;
            for (k, b) in SWITCH_GAP_BUCKETS_S.iter().enumerate() {
                cumulative += s.switches.gap_buckets[k];
                let le = format!("{b}");
                switch_gap.add_suffixed(
                    "_bucket",
                    &[("stream", id), ("le", le.as_str())],
                    cumulative,
                );
            }
            switch_gap.add_suffixed(
                "_bucket",
                &[("stream", id), ("le", "+Inf")],
                s.switches.gap_count,
            );
            switch_gap.add_suffixed("_sum", &l, s.switches.gap_sum_s);
            switch_gap.add_suffixed("_count", &l, s.switches.gap_count);
        }
        if let Some(e) = s.errors {
            cc.add(&l, e.cc);
            pes.add(&l, e.pes);
            pcr.add(&l, e.pcr);
        }
        if let Some(v) = s.scrambled {
            scrambled.add(&l, flag(v));
        }
        for (command, n) in &s.scte35 {
            scte35.add(&[("stream", id), ("command", command)], n);
        }
        if let Some(v) = s.restarts {
            restarts.add(&l, v);
        }
        if let Some(v) = s.active_priority {
            active_priority.add(&l, v);
        }
        for (protocol, n) in &s.sessions {
            stream_sessions.add(&[("stream", id), ("protocol", protocol.as_str())], n);
        }
        for i in &s.inputs {
            let il = [("stream", id), ("input", i.id.as_str())];
            input_up.add(&il, flag(i.up));
            input_bps.add(&il, i.bitrate_bps);
            if let Some(e) = i.errors {
                input_cc.add(&il, e.cc);
                input_pes.add(&il, e.pes);
                input_pcr.add(&il, e.pcr);
            }
            for (state, name) in INPUT_STATES {
                input_health.add(
                    &[("stream", id), ("input", i.id.as_str()), ("state", name)],
                    flag(state == i.health),
                );
            }
            if let Some(st) = &i.stable {
                stable_buffer.add(&il, st.buffer_ms as f64 / 1000.0);
                stable_target.add(&il, st.delay_ms as f64 / 1000.0);
                stable_bytes.add(&il, st.buffer_bytes);
                stable_underruns.add(&il, st.underruns);
                stable_stall.add(&il, st.stall_s);
                stable_skips.add(&il, st.skips);
                stable_gaps.add(&il, st.gaps);
                for (k, src) in st.sources.iter().enumerate() {
                    let k = k.to_string();
                    stable_won.add(
                        &[
                            ("stream", id),
                            ("input", i.id.as_str()),
                            ("source", k.as_str()),
                        ],
                        src.won,
                    );
                }
            }
            if let Some(tr) = &i.transport {
                t.add_input(&il, tr);
            }
            if let Some(b) = &i.bonding {
                input_paths.add(id, &i.id, b);
            }
            if let Some(f) = &i.fetch {
                fetch_segments.add(&il, f.segments);
                fetch_failures.add(&il, f.segment_failures);
                fetch_retries.add(&il, f.retries);
                fetch_refetches.add(&il, f.refetches);
                if f.mirrors.len() > 1 {
                    for m in &f.mirrors {
                        let ml = [
                            ("stream", id),
                            ("input", i.id.as_str()),
                            ("host", m.host.as_str()),
                        ];
                        mirror_up.add(&ml, flag(m.up));
                        mirror_score.add(&ml, m.score);
                    }
                }
            }
        }
        for o in &s.outputs {
            let ol = [("stream", id), ("output", o.id.as_str())];
            for (state, name) in OUTPUT_STATES {
                output_status.add(
                    &[("stream", id), ("output", o.id.as_str()), ("state", name)],
                    flag(state == o.state),
                );
            }
            if let Some((bytes, dropped, failed)) = o.counters {
                output_bytes.add(&ol, bytes);
                output_drops.add(&ol, dropped);
                output_failures.add(&ol, failed);
            }
            if let Some(tr) = &o.transport {
                t.add_output(&ol, tr);
            }
            if let Some(b) = &o.bonding {
                output_paths.add(id, &o.id, b);
            }
        }
    }

    let mut m = MuxFamilies::new();
    for mux in &snap.muxes {
        m.add(mux);
    }

    // Process numbers. Missing values (no /proc) are left out rather than reported as zero.
    let mut cpu = counter(
        "process_cpu_seconds_total",
        "Total user and system CPU time spent, in seconds.",
    );
    let mut rss = gauge(
        "process_resident_memory_bytes",
        "Resident memory size in bytes.",
    );
    let mut threads = gauge("process_threads", "Number of OS threads.");
    let mut fds = gauge("process_open_fds", "Number of open file descriptors.");
    if let Some(v) = sys.cpu_seconds {
        cpu.add(&[], v);
    }
    if let Some(v) = sys.rss_bytes {
        rss.add(&[], v);
    }
    if let Some(v) = sys.threads {
        threads.add(&[], v);
    }
    if let Some(v) = sys.open_fds {
        fds.add(&[], v);
    }

    let mut quality_state = gauge(
        "gammity_quality_state",
        "1 while the quality condition `kind` holds (black, frozen, silent, loud, quiet, unavailable); only monitored streams.",
    );
    let mut loudness = gauge(
        "gammity_loudness_lufs",
        "Loudness of an audio track (EBU R128), LUFS; `type` is momentary, short or integrated.",
    );
    let mut incidents = counter(
        "gammity_quality_incidents_total",
        "Quality incidents since the monitor started; `kind` is black, freeze, silence or loudness.",
    );
    for s in &snap.streams {
        let Some(q) = &s.quality else { continue };
        for (kind, on) in &q.active {
            quality_state.add(&[("stream", &s.id), ("kind", kind)], flag(*on));
        }
        for (kind, n) in [
            ("black", q.incidents.black),
            ("freeze", q.incidents.freeze),
            ("silence", q.incidents.silence),
            ("loudness", q.incidents.loudness),
        ] {
            incidents.add(&[("stream", &s.id), ("kind", kind)], n);
        }
        for (pid, m, st, i) in &q.loudness {
            let pid = pid.to_string();
            for (kind, v) in [("momentary", m), ("short", st), ("integrated", i)] {
                if let Some(v) = v {
                    loudness.add(&[("stream", &s.id), ("pid", &pid), ("type", kind)], v);
                }
            }
        }
    }

    let mut out = String::with_capacity(16 * 1024);
    for family in [
        &build,
        &uptime,
        &streams_total,
        &streams_onair,
        &sessions_total,
        &onair,
        &idle,
        &in_bps,
        &out_bps,
        &cc,
        &pes,
        &pcr,
        &scrambled,
        &scte35,
        &stream_sessions,
        &active_priority,
        &failovers,
        &switches,
        &switch_gap,
        &restarts,
        &input_up,
        &input_bps,
        &input_cc,
        &input_pes,
        &input_pcr,
        &input_health,
        &stable_buffer,
        &stable_target,
        &stable_bytes,
        &stable_underruns,
        &stable_stall,
        &stable_skips,
        &stable_gaps,
        &stable_won,
        &fetch_segments,
        &fetch_failures,
        &fetch_retries,
        &fetch_refetches,
        &mirror_up,
        &mirror_score,
        &output_status,
        &output_bytes,
        &output_drops,
        &output_failures,
        &quality_state,
        &loudness,
        &incidents,
    ] {
        family.render(&mut out);
    }
    for family in t.all() {
        family.render(&mut out);
    }
    for family in input_paths.all().into_iter().chain(output_paths.all()) {
        family.render(&mut out);
    }
    for family in m.all() {
        family.render(&mut out);
    }
    for family in [&cpu, &rss, &threads, &fds] {
        family.render(&mut out);
    }
    out
}

/// The link figures of RIST inputs and outputs. Labels: `stream` and `input` or `output`
/// (bounded by the config).
struct TransportFamilies {
    in_peers: Family,
    in_rtt: Family,
    in_bitrate: Family,
    in_packets: Family,
    in_missing: Family,
    in_recovered: Family,
    in_lost: Family,
    in_retransmit_requests: Family,
    out_peers: Family,
    out_rtt: Family,
    out_bitrate: Family,
    out_packets: Family,
    out_retransmitted: Family,
}

impl TransportFamilies {
    fn new() -> Self {
        Self {
            in_peers: gauge(
                "gammity_input_link_peers",
                "RIST input: peers connected right now.",
            ),
            in_rtt: gauge(
                "gammity_input_link_rtt_seconds",
                "RIST input: round-trip time to the sender.",
            ),
            in_bitrate: gauge(
                "gammity_input_link_bitrate_bps",
                "RIST input: bitrate on the wire, retransmissions included.",
            ),
            in_packets: counter(
                "gammity_input_link_packets_total",
                "RIST input: data packets received.",
            ),
            in_missing: counter(
                "gammity_input_link_missing_total",
                "RIST input: packets detected missing (each later recovered or lost).",
            ),
            in_recovered: counter(
                "gammity_input_link_recovered_total",
                "RIST input: missing packets recovered by a retransmission.",
            ),
            in_lost: counter(
                "gammity_input_link_lost_total",
                "RIST input: packets lost for good (not recovered within the buffer).",
            ),
            in_retransmit_requests: counter(
                "gammity_input_link_retransmit_requests_total",
                "RIST input: retransmissions requested from the sender.",
            ),
            out_peers: gauge(
                "gammity_output_link_peers",
                "RIST output: peers connected right now.",
            ),
            out_rtt: gauge(
                "gammity_output_link_rtt_seconds",
                "RIST output: round-trip time to the receivers (average).",
            ),
            out_bitrate: gauge(
                "gammity_output_link_bitrate_bps",
                "RIST output: bitrate sent to all peers, retransmissions included.",
            ),
            out_packets: counter(
                "gammity_output_link_packets_total",
                "RIST output: data packets sent.",
            ),
            out_retransmitted: counter(
                "gammity_output_link_retransmitted_total",
                "RIST output: packets retransmitted.",
            ),
        }
    }

    fn add_input(&mut self, labels: &[(&str, &str)], t: &crate::dto::TransportInfo) {
        self.in_peers.add(labels, t.peers);
        self.in_rtt.add(labels, t.rtt_us as f64 / 1e6);
        self.in_bitrate.add(labels, t.bitrate_bps);
        self.in_packets.add(labels, t.packets);
        self.in_missing.add(labels, t.missing);
        self.in_recovered.add(labels, t.recovered);
        self.in_lost.add(labels, t.lost);
        self.in_retransmit_requests.add(labels, t.retransmitted);
    }

    fn add_output(&mut self, labels: &[(&str, &str)], t: &crate::dto::TransportInfo) {
        self.out_peers.add(labels, t.peers);
        self.out_rtt.add(labels, t.rtt_us as f64 / 1e6);
        self.out_bitrate.add(labels, t.bitrate_bps);
        self.out_packets.add(labels, t.packets);
        self.out_retransmitted.add(labels, t.retransmitted);
    }

    fn all(&self) -> [&Family; 13] {
        [
            &self.in_peers,
            &self.in_rtt,
            &self.in_bitrate,
            &self.in_packets,
            &self.in_missing,
            &self.in_recovered,
            &self.in_lost,
            &self.in_retransmit_requests,
            &self.out_peers,
            &self.out_rtt,
            &self.out_bitrate,
            &self.out_packets,
            &self.out_retransmitted,
        ]
    }
}

/// Whether [`BondFamilies`] describe inputs or outputs.
#[derive(Clone, Copy)]
enum BondSide {
    Input,
    Output,
}

/// The metric families of the paths of bonded SRT inputs or outputs. Labels: `stream`,
/// `input` or `output`, `path` (1-based, in config order) and `state` where it applies; all
/// bounded by the config.
struct BondFamilies {
    side: BondSide,
    state: Family,
    rtt: Family,
    rate: Family,
    packets: Family,
    lost: Family,
    retransmitted: Family,
    dropped: Family,
    bytes: Family,
}

impl BondFamilies {
    fn new(side: BondSide) -> Self {
        match side {
            BondSide::Input => Self {
                side,
                state: gauge(
                    "gammity_input_srt_path_state",
                    "State of a path of a bonded SRT input (one series per state: active, standby, connecting, broken, down).",
                ),
                rtt: gauge(
                    "gammity_input_srt_path_rtt_seconds",
                    "Round-trip time of a path of a bonded SRT input.",
                ),
                rate: gauge(
                    "gammity_input_srt_path_rate_bps",
                    "Receive rate of a path of a bonded SRT input, bits per second.",
                ),
                packets: counter(
                    "gammity_input_srt_path_packets_total",
                    "Data packets received on a path of a bonded SRT input (since its link connected).",
                ),
                lost: counter(
                    "gammity_input_srt_path_lost_packets_total",
                    "Packets detected lost on a path of a bonded SRT input (since its link connected).",
                ),
                retransmitted: counter(
                    "gammity_input_srt_path_retransmitted_packets_total",
                    "Retransmitted packets received on a path of a bonded SRT input (since its link connected).",
                ),
                dropped: counter(
                    "gammity_input_srt_path_dropped_packets_total",
                    "Packets dropped as too late on a path of a bonded SRT input (since its link connected).",
                ),
                bytes: counter(
                    "gammity_input_srt_path_bytes_total",
                    "Bytes received on a path of a bonded SRT input (since its link connected).",
                ),
            },
            BondSide::Output => Self {
                side,
                state: gauge(
                    "gammity_output_srt_path_state",
                    "State of a path of a bonded SRT output (one series per state: active, standby, connecting, broken, down).",
                ),
                rtt: gauge(
                    "gammity_output_srt_path_rtt_seconds",
                    "Round-trip time of a path of a bonded SRT output.",
                ),
                rate: gauge(
                    "gammity_output_srt_path_rate_bps",
                    "Send rate of a path of a bonded SRT output, bits per second.",
                ),
                packets: counter(
                    "gammity_output_srt_path_packets_total",
                    "Data packets sent on a path of a bonded SRT output (since its link connected).",
                ),
                lost: counter(
                    "gammity_output_srt_path_lost_packets_total",
                    "Packets the peer reported lost on a path of a bonded SRT output (since its link connected).",
                ),
                retransmitted: counter(
                    "gammity_output_srt_path_retransmitted_packets_total",
                    "Packets retransmitted on a path of a bonded SRT output (since its link connected).",
                ),
                dropped: counter(
                    "gammity_output_srt_path_dropped_packets_total",
                    "Packets dropped as too late on a path of a bonded SRT output (since its link connected).",
                ),
                bytes: counter(
                    "gammity_output_srt_path_bytes_total",
                    "Bytes sent on a path of a bonded SRT output (since its link connected).",
                ),
            },
        }
    }

    fn add(&mut self, stream: &str, id: &str, b: &gammity_core::BondSnapshot) {
        let key = match self.side {
            BondSide::Input => "input",
            BondSide::Output => "output",
        };
        for (k, p) in b.paths.iter().enumerate() {
            let path = (k + 1).to_string();
            let l = [("stream", stream), (key, id), ("path", path.as_str())];
            for state in gammity_core::BondPathState::ALL {
                self.state.add(
                    &[
                        ("stream", stream),
                        (key, id),
                        ("path", path.as_str()),
                        ("state", state.as_str()),
                    ],
                    flag(state == p.state),
                );
            }
            if let Some(us) = p.rtt_us {
                self.rtt.add(&l, us as f64 / 1_000_000.0);
            }
            self.rate.add(&l, p.rate_kbps.saturating_mul(1000));
            self.packets.add(&l, p.packets);
            self.lost.add(&l, p.lost);
            self.retransmitted.add(&l, p.retransmitted);
            self.dropped.add(&l, p.dropped);
            self.bytes.add(&l, p.bytes);
        }
    }

    fn all(&self) -> [&Family; 8] {
        [
            &self.state,
            &self.rtt,
            &self.rate,
            &self.packets,
            &self.lost,
            &self.retransmitted,
            &self.dropped,
            &self.bytes,
        ]
    }
}

/// The metric families of the multiplexes. Labels: `mux`, plus `service` (the `service_id`),
/// `output` and `state` where they apply; all bounded by the config.
struct MuxFamilies {
    onair: Family,
    target: Family,
    bitrate: Family,
    payload: Family,
    null_fill: Family,
    cc: Family,
    sessions: Family,
    slot_skips: Family,
    eit_deferred: Family,
    restarts: Family,
    service_state: Family,
    service_bps: Family,
    queue_time: Family,
    clock_offset: Family,
    late: Family,
    overflow: Family,
    resync: Family,
    lagged: Family,
    output_status: Family,
    output_bytes: Family,
    output_drops: Family,
    output_failures: Family,
}

impl MuxFamilies {
    fn new() -> Self {
        Self {
            onair: gauge(
                "gammity_mux_onair",
                "1 when at least one service of the multiplex is on air.",
            ),
            target: gauge(
                "gammity_mux_target_bitrate_bps",
                "Configured constant bitrate of the multiplex, bits per second.",
            ),
            bitrate: gauge(
                "gammity_mux_output_bitrate_bps",
                "Measured bitrate of the outgoing multiplex, bits per second.",
            ),
            payload: gauge(
                "gammity_mux_payload_bitrate_bps",
                "Bits per second of service packets in the multiplex.",
            ),
            null_fill: gauge(
                "gammity_mux_null_fill_percent",
                "Share of the multiplex slots that carried null packets, percent.",
            ),
            cc: counter(
                "gammity_mux_cc_errors_total",
                "Continuity counter errors in the outgoing multiplex.",
            ),
            sessions: gauge("gammity_mux_sessions", "Client sessions of the multiplex."),
            slot_skips: counter(
                "gammity_mux_slot_skips_total",
                "Times the multiplexer fell more than a second behind and skipped slots.",
            ),
            eit_deferred: counter(
                "gammity_mux_eit_deferred_total",
                "EIT sections that waited for the EIT bitrate budget.",
            ),
            restarts: counter(
                "gammity_mux_restarts_total",
                "Restarts of the mux task after a failure.",
            ),
            service_state: gauge(
                "gammity_mux_service_state",
                "State of the service in the multiplex (one series per state).",
            ),
            service_bps: gauge(
                "gammity_mux_service_bitrate_bps",
                "Bitrate the service sent over the last second, bits per second.",
            ),
            queue_time: gauge(
                "gammity_mux_service_queue_time_seconds",
                "Time the last PCR packet of the service waited in the multiplexer.",
            ),
            clock_offset: gauge(
                "gammity_mux_service_clock_offset_ppm",
                "Offset of the clock model of the service, parts per million.",
            ),
            late: counter(
                "gammity_mux_service_late_packets_total",
                "Packets that missed their due time and went into the next free slot.",
            ),
            overflow: counter(
                "gammity_mux_service_overflow_dropped_total",
                "Packets dropped because they were too late or the queue was full.",
            ),
            resync: counter(
                "gammity_mux_service_clock_resync_total",
                "Times the clock model of the service was re-anchored.",
            ),
            lagged: counter(
                "gammity_mux_service_input_lagged_total",
                "Packets lost on the stream bus because the multiplexer could not keep up.",
            ),
            output_status: gauge(
                "gammity_mux_output_status",
                "State of the output of the multiplex (one series per state).",
            ),
            output_bytes: counter(
                "gammity_mux_output_bytes_total",
                "Bytes the output of the multiplex delivered.",
            ),
            output_drops: counter(
                "gammity_mux_output_dropped_chunks_total",
                "Chunks the output of the multiplex dropped because it could not keep up.",
            ),
            output_failures: counter(
                "gammity_mux_output_failures_total",
                "Times the output of the multiplex failed and was restarted.",
            ),
        }
    }

    fn add(&mut self, mux: &snapshot::MuxSample) {
        let id = mux.id.as_str();
        let l = [("mux", id)];
        self.onair.add(&l, flag(mux.status == MuxState::Onair));
        self.target.add(&l, mux.target_bps);
        self.bitrate.add(&l, mux.bitrate_bps);
        self.payload.add(&l, mux.payload_bps);
        self.null_fill
            .add(&l, format!("{:.2}", mux.null_fill_percent));
        self.cc.add(&l, mux.cc_errors);
        self.sessions.add(&l, mux.sessions);
        self.slot_skips.add(&l, mux.slot_skips);
        self.eit_deferred.add(&l, mux.eit_deferred);
        self.restarts.add(&l, mux.restarts);
        for s in &mux.services {
            let service = s.service_id.to_string();
            let sl = [("mux", id), ("service", service.as_str())];
            for (state, name) in MUX_SERVICE_STATES {
                self.service_state.add(
                    &[("mux", id), ("service", service.as_str()), ("state", name)],
                    flag(state == s.state),
                );
            }
            self.service_bps.add(&sl, s.bitrate_bps);
            self.queue_time.add(&sl, format!("{:.6}", s.queue_time_s));
            self.clock_offset
                .add(&sl, format!("{:.3}", s.clock_offset_ppm));
            self.late.add(&sl, s.late_packets);
            self.overflow.add(&sl, s.overflow_dropped);
            self.resync.add(&sl, s.clock_resync);
            self.lagged.add(&sl, s.input_lagged);
        }
        for o in &mux.outputs {
            let ol = [("mux", id), ("output", o.id.as_str())];
            for (state, name) in OUTPUT_STATES {
                self.output_status.add(
                    &[("mux", id), ("output", o.id.as_str()), ("state", name)],
                    flag(state == o.state),
                );
            }
            if let Some((bytes, dropped, failed)) = o.counters {
                self.output_bytes.add(&ol, bytes);
                self.output_drops.add(&ol, dropped);
                self.output_failures.add(&ol, failed);
            }
        }
    }

    fn all(&self) -> [&Family; 22] {
        [
            &self.onair,
            &self.target,
            &self.bitrate,
            &self.payload,
            &self.null_fill,
            &self.cc,
            &self.sessions,
            &self.slot_skips,
            &self.eit_deferred,
            &self.restarts,
            &self.service_state,
            &self.service_bps,
            &self.queue_time,
            &self.clock_offset,
            &self.late,
            &self.overflow,
            &self.resync,
            &self.lagged,
            &self.output_status,
            &self.output_bytes,
            &self.output_drops,
            &self.output_failures,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tr101290_series_are_bounded() {
        use gammity_core::analyzer::tr101290::{
            Indicator, IndicatorSnapshot, IndicatorStatus, Tr101290Snapshot,
        };
        let report = |cc: u64| {
            Arc::new(Tr101290Snapshot {
                indicators: Indicator::ALL
                    .iter()
                    .map(|&indicator| IndicatorSnapshot {
                        indicator,
                        status: if indicator == Indicator::ContinuityCountError && cc > 0 {
                            IndicatorStatus::Error
                        } else {
                            IndicatorStatus::Ok
                        },
                        count: if indicator == Indicator::ContinuityCountError {
                            cc
                        } else {
                            0
                        },
                        first_unix_ms: None,
                        last_unix_ms: None,
                        last_1m: 0,
                        last_15m: 0,
                        last_1h: 0,
                    })
                    .collect(),
                ..Tr101290Snapshot::default()
            })
        };
        let streams = vec![(
            "news".to_owned(),
            vec![(None, report(4)), (Some("main".to_owned()), report(0))],
        )];
        let mut out = String::new();
        render_tr101290(&streams, &mut out);
        assert!(out.contains(
            "gammity_stream_tr101290_errors_total{stream=\"news\",priority=\"1\",indicator=\"Continuity_count_error\"} 4"
        ));
        assert!(out.contains("gammity_stream_tr101290_error{stream=\"news\",priority=\"1\"} 1"));
        assert!(out.contains(
            "gammity_input_tr101290_error{stream=\"news\",input=\"main\",priority=\"2\"} 0"
        ));
        // Indicators without errors add no series: 1 counter + 3 + 3 state gauges.
        let samples = out.lines().filter(|l| !l.starts_with('#')).count();
        assert_eq!(samples, 7);
        assert!(!out.contains("gammity_input_tr101290_errors_total"));
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
        let mut f = Family::new("m", "help", Kind::Gauge);
        f.add(&[("x", "a\"b")], 1);
        f.add(&[], 2);
        let mut out = String::new();
        f.render(&mut out);
        assert_eq!(
            out,
            "# HELP m help\n# TYPE m gauge\nm{x=\"a\\\"b\"} 1\nm 2\n"
        );
    }

    #[test]
    fn a_family_without_samples_prints_nothing() {
        let f = Family::new("m", "help", Kind::Counter);
        let mut out = String::new();
        f.render(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn switch_counts_per_cause_and_gap_buckets() {
        let mut c = SwitchCounts::default();
        c.record("failover", Some(2_000_000));
        c.record("return", Some(300));
        c.record("return", Some(15_000));
        c.record("manual", None);
        assert_eq!(c.total(), 4);
        assert_eq!(
            c.by_cause,
            vec![("failover", 1), ("return", 2), ("manual", 1)]
        );
        assert_eq!(c.gap_count, 3);
        // 0.3 ms <= 1 ms, 15 ms <= 20 ms, 2 s <= 5 s.
        assert_eq!(c.gap_buckets[0], 1);
        assert_eq!(c.gap_buckets[3], 1);
        assert_eq!(c.gap_buckets[9], 1);
        assert!((c.gap_sum_s - 2.0153).abs() < 1e-9);
    }
}

#[cfg(test)]
mod align_tests {
    use super::*;
    use crate::dto::StreamAlign;

    fn block(state: &str) -> StreamAlign {
        StreamAlign {
            key: "news".to_owned(),
            state: state.to_owned(),
            reason: None,
            reason_ms: None,
            generation: Some(3),
            delay_ms: Some(11_000),
            target_delay_ms: Some(11_000),
            error_ms: Some(-40),
            floor_ms: 2000,
            cover_ms: None,
            max_ms: 30_000,
            lag_ms: Some(4000),
            buffer_bytes: 1_000_000,
            clock_uncertain_ms: Some(2),
            decider: Some("n0".to_owned()),
            plan_age_ms: Some(300),
            steps_wait: 5,
            steps_drop: 2,
            gaps: 1,
            retargets: 3,
            last_change: None,
        }
    }

    #[test]
    fn the_alignment_families_have_the_specified_names_and_labels() {
        let mut out = String::new();
        render_align(
            &[("news".to_owned(), block("converging"))],
            &[("n1".to_owned(), 2500)],
            &mut out,
        );
        for line in [
            "gammity_stream_align_state{stream=\"news\",state=\"converging\"} 1",
            "gammity_stream_align_state{stream=\"news\",state=\"aligned\"} 0",
            "gammity_stream_align_state{stream=\"news\",state=\"fed_by_member\"} 0",
            "gammity_stream_align_delay_seconds{stream=\"news\"} 11",
            "gammity_stream_align_target_delay_seconds{stream=\"news\"} 11",
            "gammity_stream_align_error_seconds{stream=\"news\"} -0.04",
            "gammity_stream_align_lag_seconds{stream=\"news\"} 4",
            "gammity_stream_align_buffer_bytes{stream=\"news\"} 1000000",
            "gammity_stream_align_steps_total{stream=\"news\",kind=\"wait\"} 5",
            "gammity_stream_align_steps_total{stream=\"news\",kind=\"drop\"} 2",
            "gammity_stream_align_steps_total{stream=\"news\",kind=\"gap\"} 1",
            "gammity_stream_align_retargets_total{stream=\"news\"} 3",
            "gammity_cluster_align_clock_bound_seconds{node=\"n1\"} 0.0025",
        ] {
            assert!(
                out.lines().any(|l| l == line),
                "missing {line:?} in:\n{out}"
            );
        }
        for kind in [
            ("gammity_stream_align_state", "gauge"),
            ("gammity_stream_align_steps_total", "counter"),
            ("gammity_stream_align_retargets_total", "counter"),
            ("gammity_cluster_align_clock_bound_seconds", "gauge"),
        ] {
            assert!(
                out.contains(&format!("# TYPE {} {}", kind.0, kind.1)),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_stream_without_a_plan_prints_no_value_it_does_not_have() {
        let mut a = block("no_plan");
        a.delay_ms = None;
        a.target_delay_ms = None;
        a.error_ms = None;
        a.lag_ms = None;
        let mut out = String::new();
        render_align(&[("news".to_owned(), a)], &[], &mut out);
        assert!(out.contains("gammity_stream_align_state{stream=\"news\",state=\"no_plan\"} 1"));
        for name in [
            "delay_seconds",
            "target_delay_seconds",
            "error_seconds",
            "lag_seconds",
        ] {
            assert!(
                !out.contains(&format!("gammity_stream_align_{name}")),
                "{name}"
            );
        }
        assert!(!out.contains("clock_bound"));
        let mut none = String::new();
        render_align(&[], &[], &mut none);
        assert!(none.is_empty());
    }
}
