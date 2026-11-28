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
//! stream (not the first input a stream starts on) from the moment the API starts.

use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::{Arc, Mutex, PoisonError};

use gammity_core::StreamEventKind;
use tokio::sync::broadcast::error::RecvError;

use crate::ApiState;
use crate::dto::{InputHealth, OutputState, StreamState};
use crate::snapshot::{self, Snapshot};

/// `Content-Type` of the exposition.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// State the metrics need beyond the live counters.
#[derive(Debug, Clone, Default)]
pub struct Metrics {
    failovers: Arc<Mutex<HashMap<String, u64>>>,
}

impl Metrics {
    /// Counts the input switches of every stream until `cancel` fires.
    pub(crate) fn spawn(
        &self,
        events: &gammity_core::StreamEvents,
        cancel: tokio_util::sync::CancellationToken,
    ) {
        let counts = Arc::clone(&self.failovers);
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
                        *counts
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .entry(e.stream.to_string())
                            .or_default() += 1;
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    pub(crate) fn failovers(&self, stream: &str) -> u64 {
        self.failovers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(stream)
            .copied()
            .unwrap_or(0)
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Gauge,
    Counter,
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
        let mut line = String::from(self.name);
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

fn gauge(name: &'static str, help: &'static str) -> Family {
    Family::new(name, help, Kind::Gauge)
}

fn counter(name: &'static str, help: &'static str) -> Family {
    Family::new(name, help, Kind::Counter)
}

/// The exposition of the whole server.
#[must_use]
pub fn render(api: &ApiState) -> String {
    render_snapshot(&snapshot::collect(api))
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

    for s in &snap.streams {
        let id = s.id.as_str();
        let l = [("stream", id)];
        onair.add(&l, flag(s.onair()));
        idle.add(&l, flag(s.status == StreamState::Idle));
        in_bps.add(&l, s.input_bps);
        out_bps.add(&l, s.output_bps);
        failovers.add(&l, s.failovers);
        if let Some(e) = s.errors {
            cc.add(&l, e.cc);
            pes.add(&l, e.pes);
            pcr.add(&l, e.pcr);
        }
        if let Some(v) = s.scrambled {
            scrambled.add(&l, flag(v));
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
        }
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
        &stream_sessions,
        &active_priority,
        &failovers,
        &restarts,
        &input_up,
        &input_bps,
        &input_cc,
        &input_pes,
        &input_pcr,
        &input_health,
        &output_status,
        &output_bytes,
        &output_drops,
        &output_failures,
        &cpu,
        &rss,
        &threads,
        &fds,
    ] {
        family.render(&mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
