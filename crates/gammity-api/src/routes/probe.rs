//! Probes of an input and connection tests of a push output (task 18.5, B1):
//!
//! - `POST /inputs/probe` `{ "stream", "input": {..}, "seconds" }`: opens the candidate input
//!   on its own (no stream, no registry), reads for `seconds` (1 to 15, default 6), and
//!   answers what arrived: lock or connect, bit rate, the PIDs with types and codecs,
//!   scrambling, the PAT/PMT model. The source is closed again at the end.
//! - `POST /outputs/test` `{ "stream" | "multiplex", "output": {..} }`: connects a push output
//!   to its destination and closes again (RTMP handshake without publishing, the SRT
//!   handshake, a `HEAD` to an HTTP push).
//!
//! Both are admin routes under the shared rate limit ([`super::testing::Limits`]) and never
//! change state. Secrets shown as `***` are replaced by the stored secret of the entry with the
//! same id **in the named stream or multiplex** (see [`super::testing`]).
//!
//! Safety of a probe: it never touches what runs.
//! - An input that is running already is never reopened if reopening could take its data: a
//!   unicast UDP port that an input of the config listens on is refused (`409 port_in_use`; on
//!   Linux the newest socket on a unicast port gets the packets).
//! - Listener inputs (SRT listener, RTMP listener) bind a port and wait for a caller: refused
//!   (`422 not_testable`).
//! - A `dvb` input opens no frontend: the answer is the state of its adapter (locked or not,
//!   signal, services), as the adapter manager sees it. An adapter is never tuned by a probe.

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::model::{Input, Output, SrtMode, UdpInput};
use gammity_core::analyzer::{Analyzer, AnalyzerHandle};
use gammity_core::{SourceStatus, probe_source};
use serde_json::{Value, json};

use crate::ApiState;
use crate::convert;
use crate::dto::{AdapterRunState, ProbeResponse, TestResponse};
use crate::router::{fail, ok};
use crate::routes::testing::{Pick, begin, boxed, entry_of, restored, typed};

/// Default and longest probe window, in seconds.
const PROBE_DEFAULT_S: u64 = 6;
const PROBE_MAX_S: u64 = 15;

fn not_testable(message: &str) -> Response {
    fail(
        StatusCode::UNPROCESSABLE_ENTITY,
        "not_testable",
        message,
        &[],
    )
}

/// Where the candidate sits in the config, so a `***` finds the stored secret: inside the
/// stream (or multiplex) `owner` named in the body, under the list `list`.
fn wrapped_in(body: &Value, entry: &Value, collection: &str, list: &str) -> (Value, Vec<Pick>) {
    let owner = body
        .get(if collection == "multiplexes" {
            "multiplex"
        } else {
            "stream"
        })
        .and_then(Value::as_str)
        .unwrap_or_default();
    let wrapped = json!({ collection: [ { "id": owner, list: [entry.clone()] } ] });
    let key: &'static str = if collection == "multiplexes" {
        "multiplexes"
    } else {
        "streams"
    };
    let list: &'static str = if list == "inputs" {
        "inputs"
    } else {
        "outputs"
    };
    (
        wrapped,
        vec![Pick::Key(key), Pick::First, Pick::Key(list), Pick::First],
    )
}

/// The unicast UDP port that `candidate` shares with a configured input, if it does.
fn udp_clash(api: &ApiState, candidate: &UdpInput) -> Option<(String, String)> {
    if candidate.address.is_multicast() {
        // Every socket of a multicast group gets a copy; nobody loses packets.
        return None;
    }
    let config = api.config().effective();
    for stream in &config.streams {
        for input in &stream.inputs {
            let Input::Udp(other) = input else { continue };
            if other.port != candidate.port || !other.enabled || other.address.is_multicast() {
                continue;
            }
            if other.address == candidate.address
                || other.address.is_unspecified()
                || candidate.address.is_unspecified()
            {
                return Some((stream.id.clone(), other.id.clone()));
            }
        }
    }
    None
}

fn clamp_seconds(body: &Value) -> u64 {
    body.get("seconds")
        .and_then(Value::as_u64)
        .unwrap_or(PROBE_DEFAULT_S)
        .clamp(1, PROBE_MAX_S)
}

/// `POST /inputs/probe`.
pub(crate) async fn input(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let entry = match entry_of(&value, "input") {
        Ok(e) => e,
        Err(r) => return r,
    };
    let (wrapped, pick) = wrapped_in(&value, &entry, "streams", "inputs");
    let input: Input = match restored(&api, wrapped, &pick).and_then(|v| typed(v, "input")) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let seconds = clamp_seconds(&value);
    let kind = input.kind().to_owned();
    let started = Instant::now();
    match &input {
        Input::Dvb(i) => return ok(&api, &dvb(&api, &i.adapter, i.pnr, &kind, started)),
        Input::Srt(i) if i.mode == SrtMode::Listener => {
            return not_testable(
                "an SRT listener waits for a caller and binds its port; test it by sending to it",
            );
        }
        Input::Rist(i)
            if i.link()
                .paths()
                .any(|p| p.mode == gammity_config::model::RistMode::Listener) =>
        {
            return not_testable(
                "a RIST listener waits for a sender and binds its port; test it by sending to it",
            );
        }
        Input::Udp(i) => {
            if let Some((stream, input)) = udp_clash(&api, i) {
                return fail(
                    StatusCode::CONFLICT,
                    "port_in_use",
                    &format!(
                        "input '{input}' of stream '{stream}' listens on this unicast port; \
                         a probe would take its packets. Look at the live analysis of that \
                         stream instead"
                    ),
                    &[],
                );
            }
        }
        _ => {}
    }
    // An input with `resolve` asks its hook (reason `probe`, past the cache).
    let stream = value
        .get("stream")
        .and_then(Value::as_str)
        .unwrap_or("probe")
        .to_owned();
    let gate = gammity_core::ResolveGate::new(api.input_resolver());
    let factory = match gammity_input::probe_factory(&stream, &input, &gate) {
        Ok(f) => f,
        Err(gammity_input::InputError::Unsupported(kind)) => {
            return not_testable(&format!(
                "a `{kind}` input cannot be probed on its own (it is fed by the server itself, \
                 or waits for a publisher)"
            ));
        }
        Err(e) => return not_testable(&e.to_string()),
    };
    let handle = AnalyzerHandle::new();
    let mut analyzer = Analyzer::new(handle.clone());
    let window = Duration::from_secs(seconds);
    // The whole probe is boxed a little beyond its window: the source gets time to stop.
    let ended = tokio::time::timeout(
        window + Duration::from_secs(5),
        probe_source(&factory, window, |chunk| {
            let now = tokio::time::Instant::now();
            match chunk {
                Some(chunk) => analyzer.feed_chunk(chunk, now),
                None => analyzer.tick(now),
            }
        }),
    )
    .await;
    let Ok(end) = ended else {
        let t = TestResponse::fail("the probe did not finish in time").took(started);
        return ok(&api, &response(t, &kind, 0, None, None));
    };
    let snapshot = handle.snapshot();
    let mut info = (end.bytes > 0).then(|| convert::analyzer_info(&snapshot, true));
    let first_data_ms = end
        .first_data
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    if let (Some(info), Some(first)) = (info.as_mut(), end.first_data)
        && info.bitrate_bps == 0
    {
        // A window that never closed (a very short probe): the average since the first data.
        let secs = window.saturating_sub(first).as_secs_f64().max(0.5);
        info.bitrate_bps = (end.bytes as f64 * 8.0 / secs) as u64;
    }
    let t = match (&info, &end.error) {
        (None, error) => {
            let why = error.clone().unwrap_or_else(|| match end.status {
                SourceStatus::Running => {
                    format!("connected, but no data arrived within {seconds} s")
                }
                _ => format!("no data arrived within {seconds} s"),
            });
            TestResponse::fail(why)
        }
        (Some(info), _) => {
            let programs: std::collections::BTreeSet<u16> =
                info.pids.iter().filter_map(|p| p.program).collect();
            let mut summary = format!(
                "Receiving {:.2} Mbit/s with {} program{} and {} PIDs",
                info.bitrate_bps as f64 / 1_000_000.0,
                programs.len(),
                if programs.len() == 1 { "" } else { "s" },
                info.pids.len()
            );
            if info.scrambled {
                summary.push_str("; scrambled");
            }
            if !info.onair {
                summary.push_str("; no complete PAT and PMT yet");
            }
            // An input that ended during the window still delivered data: pass, with the note.
            if let Some(e) = &end.error {
                summary.push_str(&format!("; the source stopped: {e}"));
            }
            TestResponse::pass(summary)
        }
    }
    .with("Input type", kind.clone())
    .with("Window", format!("{seconds} s"))
    .with("Received", format!("{} bytes", end.bytes))
    .with_opt("First data", first_data_ms.map(|ms| format!("{ms} ms")))
    .with_opt(
        "Continuity errors",
        info.as_ref().map(|i| i.cc_errors.to_string()),
    )
    .with_opt(
        "Scrambled",
        info.as_ref()
            .map(|i| if i.scrambled { "yes" } else { "no" }.to_owned()),
    )
    .took(started);
    ok(&api, &response(t, &kind, end.bytes, first_data_ms, info))
}

fn response(
    test: TestResponse,
    kind: &str,
    bytes: u64,
    first_data_ms: Option<u64>,
    analyzer: Option<crate::dto::AnalyzerInfo>,
) -> ProbeResponse {
    ProbeResponse {
        test,
        kind: kind.to_owned(),
        bytes,
        first_data_ms,
        analyzer,
    }
}

/// A DVB input: the state of its adapter, never a new tuning.
fn dvb(
    api: &ApiState,
    adapter: &str,
    pnr: Option<u16>,
    kind: &str,
    started: Instant,
) -> ProbeResponse {
    let Some(hub) = api.adapters() else {
        let t = TestResponse::fail("this server runs no DVB adapters").took(started);
        return response(t, kind, 0, None, None);
    };
    let Some(row) = hub.row(adapter) else {
        let t = TestResponse::fail(format!("the config has no adapter '{adapter}'")).took(started);
        return response(t, kind, 0, None, None);
    };
    let status = &row.status;
    let locked = status.state == AdapterRunState::Locked;
    let state = serde_json::to_value(status.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let services = hub
        .services(adapter)
        .map(|s| s.services)
        .unwrap_or_default();
    let service = pnr.and_then(|n| services.iter().find(|s| s.pnr == n));
    let mut t = if locked && pnr.is_some() && service.is_none() && !services.is_empty() {
        TestResponse::fail(format!(
            "The adapter is locked, but service {} is not on the transponder",
            pnr.unwrap_or_default()
        ))
    } else if locked {
        TestResponse::pass(format!(
            "The adapter is locked ({}) at {:.1} Mbit/s with {} service{}",
            row.tune,
            status.bitrate_bps as f64 / 1_000_000.0,
            services.len(),
            if services.len() == 1 { "" } else { "s" }
        ))
    } else {
        TestResponse::fail(format!(
            "The adapter is not locked (state {state}{}); a probe never retunes an adapter",
            status
                .error
                .as_deref()
                .map(|e| format!(": {e}"))
                .unwrap_or_default()
        ))
    };
    t = t
        .with("Adapter", adapter)
        .with("State", state)
        .with("Transponder", row.tune.clone())
        .with("Bit rate", format!("{} bit/s", status.bitrate_bps))
        .with("Services", services.len().to_string());
    if let Some(s) = status.signal.as_ref() {
        t = t
            .with_opt("Signal", s.signal_pct.map(|v| format!("{v:.0} %")))
            .with_opt("SNR", s.snr_db.map(|v| format!("{v:.1} dB")))
            .with_opt("Uncorrected blocks", s.unc.map(|v| v.to_string()));
    }
    if let Some(s) = service {
        t = t
            .with_opt("Service", s.name.clone())
            .with("Scrambled", if s.scrambled { "yes" } else { "no" });
    }
    response(t.took(started), kind, 0, None, None)
}

/// `POST /outputs/test`.
pub(crate) async fn output(State(api): State<ApiState>, body: Bytes) -> Response {
    let (_permit, value) = match begin(&api, &body) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let entry = match entry_of(&value, "output") {
        Ok(e) => e,
        Err(r) => return r,
    };
    let collection = if value.get("multiplex").is_some() && value.get("stream").is_none() {
        "multiplexes"
    } else {
        "streams"
    };
    let (wrapped, pick) = wrapped_in(&value, &entry, collection, "outputs");
    let output: Output = match restored(&api, wrapped, &pick).and_then(|v| typed(v, "output")) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let started = Instant::now();
    let kind = output.kind();
    // Only a push has a destination; the rest has nothing to connect to.
    let testable = match &output {
        Output::Rtmp(o) => o.mode == gammity_config::model::RtmpOutputMode::Push,
        Output::Srt(o) => o.mode == SrtMode::Caller,
        Output::HttpPush(_) => true,
        _ => false,
    };
    if !testable {
        return not_testable(&format!(
            "a `{kind}` output has no destination to connect to; only an RTMP push, an SRT \
             caller and an HTTP push can be tested"
        ));
    }
    let result = boxed(25, started, async {
        match gammity_output::connect_test::test_connect(&output).await {
            Some(found) => {
                let mut t = if found.ok {
                    TestResponse::pass(found.summary)
                } else {
                    TestResponse::fail(found.summary)
                };
                for (label, value) in found.details {
                    t = t.with(&label, value);
                }
                t.took(started)
            }
            None => TestResponse::fail("nothing to connect to").took(started),
        }
    })
    .await;
    ok(&api, &result)
}
