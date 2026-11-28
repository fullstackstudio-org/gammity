//! One reading of everything the monitoring outputs report (`/metrics`, InfluxDB, Zabbix),
//! so they all show the same numbers.
//!
//! Streams, inputs and outputs follow the config; numbers that do not exist (an input that
//! does not run has no analyzer) are `None` and the outputs leave them out instead of
//! reporting a zero. Everything is bounded by the config: no per-PID, per-client or
//! per-user data.

use std::collections::HashMap;

use gammity_core::{SessionProtocol, StreamId};

use crate::dto::{InputHealth, OutputState, StreamState};
use crate::{ApiState, convert, sys};

/// Delivery protocols, in the order they are reported.
pub const PROTOCOLS: [SessionProtocol; 4] = [
    SessionProtocol::HttpTs,
    SessionProtocol::Hls,
    SessionProtocol::Dash,
    SessionProtocol::Srt,
];

/// Error counters of one analyzer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Errors {
    /// Continuity counter errors.
    pub cc: u64,
    /// PES header and length errors.
    pub pes: u64,
    /// PCR discontinuities and repetition errors.
    pub pcr: u64,
}

/// One input of a stream.
#[derive(Debug, Clone)]
pub struct InputSample {
    /// Input id.
    pub id: String,
    /// Data arrives on the input.
    pub up: bool,
    /// Bitrate in bits per second (0 while the input does not run).
    pub bitrate_bps: u64,
    /// Error counters; `None` while the input does not run.
    pub errors: Option<Errors>,
    /// Health according to the failover controller.
    pub health: InputHealth,
}

/// One output of a stream.
#[derive(Debug, Clone)]
pub struct OutputSample {
    /// Output id.
    pub id: String,
    /// State.
    pub state: OutputState,
    /// `(bytes, dropped chunks, failures)` while the output runs.
    pub counters: Option<(u64, u64, u64)>,
}

/// One stream.
#[derive(Debug, Clone)]
pub struct StreamSample {
    /// Stream id.
    pub id: String,
    /// Overall state.
    pub status: StreamState,
    /// Bitrate of the active input.
    pub input_bps: u64,
    /// Bitrate of the outgoing stream.
    pub output_bps: u64,
    /// Error counters of the outgoing stream.
    pub errors: Option<Errors>,
    /// The outgoing stream carries scrambled packets.
    pub scrambled: Option<bool>,
    /// Client sessions per delivery protocol (all of [`PROTOCOLS`]).
    pub sessions: Vec<(SessionProtocol, usize)>,
    /// Failover priority of the input on air.
    pub active_priority: Option<u32>,
    /// Input switches since the API started.
    pub failovers: u64,
    /// Restarts of the stream task.
    pub restarts: Option<u64>,
    /// Inputs in config order.
    pub inputs: Vec<InputSample>,
    /// Outputs in config order.
    pub outputs: Vec<OutputSample>,
}

impl StreamSample {
    /// The stream is on air.
    #[must_use]
    pub fn onair(&self) -> bool {
        self.status == StreamState::Onair
    }

    /// Total client sessions.
    #[must_use]
    pub fn session_count(&self) -> usize {
        self.sessions.iter().map(|(_, n)| n).sum()
    }
}

/// The process and the fleet.
#[derive(Debug, Clone)]
pub struct SystemSample {
    /// Seconds since the server started.
    pub uptime_s: u64,
    /// Configured streams.
    pub streams: usize,
    /// Streams on air.
    pub streams_onair: u32,
    /// Client sessions.
    pub sessions: usize,
    /// Total input bitrate.
    pub in_bps: u64,
    /// Total output bitrate.
    pub out_bps: u64,
    /// CPU time of the process in seconds.
    pub cpu_seconds: Option<f64>,
    /// Resident memory.
    pub rss_bytes: Option<u64>,
    /// OS threads.
    pub threads: Option<u32>,
    /// Open file descriptors.
    pub open_fds: Option<u64>,
}

/// Everything.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The process and the fleet.
    pub system: SystemSample,
    /// Streams in config order.
    pub streams: Vec<StreamSample>,
}

/// Reads the current state.
#[must_use]
pub fn collect(api: &ApiState) -> Snapshot {
    let config = api.config().config();
    let runtime = api.runtime();
    let hub = api.hub();
    let rows: HashMap<String, crate::dto::StreamRow> =
        hub.rows().into_iter().map(|r| (r.id.clone(), r)).collect();
    let sessions = runtime.session_registry().snapshots();

    let streams: Vec<StreamSample> = config
        .streams
        .iter()
        .map(|stream| {
            let sid = StreamId::new(&stream.id);
            let id = stream.id.as_str();
            let row = rows.get(id);
            let rt = runtime.get(&sid);
            let info = runtime.supervised(&sid);
            let out = rt.as_ref().map(|rt| rt.output_analyzer.snapshot());
            let backup = rt.as_ref().map(|rt| rt.backup.status());

            let inputs = stream
                .inputs
                .iter()
                .map(|input| {
                    let irt = rt
                        .as_ref()
                        .and_then(|rt| rt.inputs.iter().find(|i| i.id == input.id()));
                    let state = backup
                        .as_ref()
                        .and_then(|b| b.inputs.iter().find(|i| i.id == input.id()));
                    let running = state.is_some_and(|s| s.running);
                    // A stopped input's analyzer only holds counters of an earlier run.
                    let snap = irt
                        .and_then(|i| i.analyzer.as_ref())
                        .filter(|_| running)
                        .map(gammity_core::AnalyzerHandle::snapshot);
                    InputSample {
                        id: input.id().to_owned(),
                        up: snap.as_ref().is_some_and(|s| s.onair),
                        bitrate_bps: snap.as_ref().map_or(0, |s| s.bitrate_bps),
                        errors: snap.as_ref().map(|s| Errors {
                            cc: s.cc_errors,
                            pes: s.pes_start_errors + s.pes_length_errors,
                            pcr: s.pcr_discontinuities + s.pcr_repetition_errors,
                        }),
                        health: state
                            .map_or(InputHealth::Stopped, |s| convert::input_health(s.health).0),
                    }
                })
                .collect();

            let outputs = stream
                .outputs
                .iter()
                .map(|output| {
                    let oid = output.id();
                    let running = info
                        .as_ref()
                        .and_then(|i| i.outputs.iter().find(|o| o.id.as_str() == oid));
                    let problem = rt
                        .as_ref()
                        .is_some_and(|rt| rt.output_problems.iter().any(|p| p.id.as_str() == oid));
                    let state = if !output.enabled() {
                        OutputState::Disabled
                    } else if problem {
                        OutputState::Failed
                    } else if let Some(o) = running {
                        convert::output_state(&o.status.borrow()).0
                    } else {
                        OutputState::Idle
                    };
                    OutputSample {
                        id: oid.to_owned(),
                        state,
                        counters: running.map(|o| {
                            let s = o.stats.snapshot();
                            (s.bytes, s.dropped_chunks, s.failures)
                        }),
                    }
                })
                .collect();

            StreamSample {
                id: id.to_owned(),
                status: row.map_or(StreamState::Starting, |r| r.status),
                input_bps: row.map_or(0, |r| r.input_bitrate_bps),
                output_bps: row.map_or(0, |r| r.bitrate_bps),
                errors: out.as_ref().map(|s| Errors {
                    cc: s.cc_errors,
                    pes: s.pes_start_errors + s.pes_length_errors,
                    pcr: s.pcr_discontinuities + s.pcr_repetition_errors,
                }),
                scrambled: out.as_ref().map(|s| s.scrambled),
                sessions: PROTOCOLS
                    .iter()
                    .map(|p| {
                        let n = sessions
                            .iter()
                            .filter(|s| s.stream.as_str() == id && s.protocol == *p)
                            .count();
                        (*p, n)
                    })
                    .collect(),
                active_priority: runtime.active_input(&sid).map(|i| i.priority),
                failovers: api.metrics().failovers(id),
                restarts: info.as_ref().map(|i| i.stats.restarts.get()),
                inputs,
                outputs,
            }
        })
        .collect();

    let stats = hub.system_stats();
    let gauges = sys::read_instant();
    Snapshot {
        system: SystemSample {
            uptime_s: stats.uptime_s,
            streams: config.streams.len(),
            streams_onair: stats.streams_onair,
            sessions: sessions.len(),
            in_bps: stats.in_bps,
            out_bps: stats.out_bps,
            cpu_seconds: sys::process_cpu_seconds(),
            rss_bytes: gauges.rss_bytes,
            threads: gauges.threads,
            open_fds: sys::open_fds(),
        },
        streams,
    }
}
