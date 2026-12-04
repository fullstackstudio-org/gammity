//! One reading of everything the monitoring outputs report (`/metrics`, InfluxDB, Zabbix),
//! so they all show the same numbers.
//!
//! Streams, inputs and outputs follow the config; numbers that do not exist (an input that
//! does not run has no analyzer) are `None` and the outputs leave them out instead of
//! reporting a zero. Everything is bounded by the config: no per-PID, per-client or
//! per-user data.

use std::collections::HashMap;

use gammity_core::{SessionProtocol, StreamId};

use crate::dto::{InputHealth, MuxServiceState, MuxState, OutputState, StreamState};
use crate::{ApiState, convert, sys};

/// Delivery protocols, in the order they are reported.
pub const PROTOCOLS: [SessionProtocol; 7] = [
    SessionProtocol::HttpTs,
    SessionProtocol::Hls,
    SessionProtocol::Dash,
    SessionProtocol::Srt,
    SessionProtocol::Rtmp,
    SessionProtocol::Icecast,
    SessionProtocol::Rtsp,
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
    /// Stable mode figures, for an input with `stable`.
    pub stable: Option<crate::dto::StableInfo>,
    /// Fetch figures of an HLS or HTTP input.
    pub fetch: Option<crate::dto::FetchInfo>,
    /// Link figures of a RIST input.
    pub transport: Option<crate::dto::TransportInfo>,
    /// The paths of a bonded SRT input.
    pub bonding: Option<gammity_core::BondSnapshot>,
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
    /// Link figures of a running RIST output.
    pub transport: Option<crate::dto::TransportInfo>,
    /// The paths of a bonded SRT output, while it runs.
    pub bonding: Option<gammity_core::BondSnapshot>,
}

/// Quality monitoring of one stream.
#[derive(Debug, Clone)]
pub struct QualitySample {
    /// Overall state.
    pub state: crate::dto::QualityState,
    /// The conditions that hold now: `black`, `frozen`, `silent`, `loud`, `quiet`,
    /// `unavailable` (all of [`QUALITY_KINDS`], `true` when it holds).
    pub active: Vec<(&'static str, bool)>,
    /// Incidents per kind since the monitor was first started.
    pub incidents: crate::dto::QualityCounts,
    /// Per audio track: PID, momentary, short-term and integrated loudness (LUFS).
    pub loudness: Vec<TrackLoudness>,
}

/// PID, momentary, short-term and integrated loudness (LUFS) of one audio track.
pub type TrackLoudness = (u16, Option<f64>, Option<f64>, Option<f64>);

/// The conditions of [`QualitySample::active`], in order.
pub const QUALITY_KINDS: [&str; 6] = ["black", "frozen", "silent", "loud", "quiet", "unavailable"];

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
    /// SCTE-35 sections seen in the outgoing stream, per command name.
    pub scte35: Vec<(&'static str, u64)>,
    /// Client sessions per delivery protocol (all of [`PROTOCOLS`]).
    pub sessions: Vec<(SessionProtocol, usize)>,
    /// Failover priority of the input on air.
    pub active_priority: Option<u32>,
    /// Input switches since the API started.
    pub failovers: u64,
    /// Input switches per cause and their gaps, since the API started.
    pub switches: crate::metrics::SwitchCounts,
    /// Restarts of the stream task.
    pub restarts: Option<u64>,
    /// Inputs in config order.
    pub inputs: Vec<InputSample>,
    /// Outputs in config order.
    pub outputs: Vec<OutputSample>,
    /// Quality monitoring, when the stream is monitored.
    pub quality: Option<QualitySample>,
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

/// One service of a multiplex.
#[derive(Debug, Clone)]
pub struct MuxServiceSample {
    /// `service_id` in the multiplex.
    pub service_id: u16,
    /// Stream that supplies it.
    pub stream: String,
    /// State.
    pub state: MuxServiceState,
    /// Bits per second sent over the last second.
    pub bitrate_bps: u64,
    /// Time the last PCR packet waited in the multiplexer, seconds.
    pub queue_time_s: f64,
    /// Offset of the service's clock model, parts per million.
    pub clock_offset_ppm: f64,
    /// Packets that missed their due time.
    pub late_packets: u64,
    /// Packets dropped (too late or queue full).
    pub overflow_dropped: u64,
    /// Re-anchors of the clock model.
    pub clock_resync: u64,
    /// Packets lost on the stream bus.
    pub input_lagged: u64,
}

/// One multiplex.
#[derive(Debug, Clone)]
pub struct MuxSample {
    /// Multiplex id.
    pub id: String,
    /// Overall state.
    pub status: MuxState,
    /// Configured constant bitrate, bits per second.
    pub target_bps: u64,
    /// Measured bitrate of the outgoing stream.
    pub bitrate_bps: u64,
    /// Bits per second of service packets.
    pub payload_bps: u64,
    /// Bits per second of null packets.
    pub null_bps: u64,
    /// Share of the slots that carried null packets, percent.
    pub null_fill_percent: f64,
    /// Continuity errors in the outgoing stream.
    pub cc_errors: u64,
    /// Client sessions.
    pub sessions: usize,
    /// Times the multiplexer skipped slots.
    pub slot_skips: u64,
    /// EIT sections delayed by the EIT budget.
    pub eit_deferred: u64,
    /// Restarts of the mux task after a failure.
    pub restarts: u64,
    /// Services in config order.
    pub services: Vec<MuxServiceSample>,
    /// Outputs in config order.
    pub outputs: Vec<OutputSample>,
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
    /// Multiplexes in config order.
    pub muxes: Vec<MuxSample>,
}

fn quality_sample(q: &gammity_output::quality::QualitySnapshot) -> QualitySample {
    use gammity_output::quality::{LoudnessState, QualityLevel};
    let info = crate::quality::info(q);
    let loud = |want: LoudnessState| q.tracks.iter().any(|t| t.loudness == want);
    let active = [
        q.black_since_ms.is_some(),
        q.frozen_since_ms.is_some(),
        q.silent_since_ms.is_some(),
        loud(LoudnessState::Loud),
        loud(LoudnessState::Quiet),
        q.level == QualityLevel::Unavailable,
    ];
    QualitySample {
        state: info.state,
        active: QUALITY_KINDS.iter().copied().zip(active).collect(),
        incidents: info.incidents_total,
        loudness: info
            .tracks
            .iter()
            .map(|t| {
                (
                    t.pid,
                    t.momentary_lufs,
                    t.short_term_lufs,
                    t.integrated_lufs,
                )
            })
            .collect(),
    }
}

/// Reads the current state.
#[must_use]
pub fn collect(api: &ApiState) -> Snapshot {
    let config = api.config().effective();
    let runtime = api.runtime();
    let hub = api.hub();
    // Every lowered stream with its own row, the hidden parts of streams that are transcoded
    // inline included: metrics keep the real (internal) ids as label values (AD-75).
    let rows: HashMap<String, crate::dto::StreamRow> = hub
        .rows_with_parts()
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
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
                        stable: irt
                            .and_then(|i| i.factory.as_ref())
                            .and_then(|f| f.stable_report())
                            .map(|r| convert::stable_info(&r)),
                        fetch: irt
                            .and_then(|i| i.factory.as_ref())
                            .and_then(|f| f.fetch_report())
                            .map(|r| convert::fetch_info(&r)),
                        transport: irt
                            .and_then(|i| i.factory.as_ref())
                            .and_then(|f| f.transport_stats())
                            .map(|t| convert::transport_info(&t)),
                        bonding: irt
                            .and_then(|i| i.factory.as_ref())
                            .and_then(|f| f.bond_report())
                            .and_then(|r| r.get()),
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
                        transport: running
                            .and_then(|o| o.stats.transport.get())
                            .map(|t| convert::transport_info(t)),
                        bonding: running.and_then(|o| o.stats.bond.get()),
                    }
                })
                .collect();

            let switches = api.metrics().switches(id);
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
                scte35: rt
                    .as_ref()
                    .map(|rt| rt.output_analyzer.scte35_counts())
                    .unwrap_or_default(),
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
                failovers: switches.total(),
                switches,
                restarts: info.as_ref().map(|i| i.stats.restarts.get()),
                inputs,
                outputs,
                quality: hub
                    .quality()
                    .and_then(|q| q.snapshot(&sid))
                    .map(|q| quality_sample(&q)),
            }
        })
        .collect();

    let muxes: Vec<MuxSample> = config
        .multiplexes
        .iter()
        .filter_map(|m| hub.mux_status(&m.id))
        .map(|status| mux_sample(&status))
        .collect();

    let stats = hub.system_stats();
    let gauges = sys::read_instant();
    Snapshot {
        system: SystemSample {
            uptime_s: stats.uptime_s,
            // What the operator has: the hidden parts of an inline stream are not streams.
            streams: stats.streams_total as usize,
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
        muxes,
    }
}

fn mux_sample(status: &crate::dto::MuxStatus) -> MuxSample {
    let row = &status.summary;
    let busy = row.payload_bps + row.si_bps + row.eit_bps + row.null_bps;
    MuxSample {
        id: row.id.clone(),
        status: row.status,
        target_bps: row.target_bitrate_bps,
        bitrate_bps: row.bitrate_bps,
        payload_bps: row.payload_bps,
        null_bps: row.null_bps,
        null_fill_percent: if busy == 0 {
            0.0
        } else {
            row.null_bps as f64 * 100.0 / busy as f64
        },
        cc_errors: row.cc_errors,
        sessions: row.sessions as usize,
        slot_skips: status.counters.slot_skips,
        eit_deferred: status.counters.eit_deferred,
        restarts: status.counters.restarts,
        services: status
            .services
            .iter()
            .map(|s| MuxServiceSample {
                service_id: s.service_id,
                stream: s.stream.clone(),
                state: s.state,
                bitrate_bps: s.bitrate_bps,
                queue_time_s: s.queue_time_ms / 1000.0,
                clock_offset_ppm: s.clock_offset_ppm,
                late_packets: s.late_packets,
                overflow_dropped: s.overflow_dropped,
                clock_resync: s.clock_resync,
                input_lagged: s.input_lagged,
            })
            .collect(),
        outputs: status
            .outputs
            .iter()
            .map(|o| OutputSample {
                id: o.id.clone(),
                state: o.state,
                counters: (o.state != OutputState::Disabled && o.state != OutputState::Idle)
                    .then_some((o.bytes, o.dropped_chunks, o.failures)),
                transport: o.transport.clone(),
                bonding: None,
            })
            .collect(),
    }
}
