//! SCTE-35 ad cues in the API.
//!
//! - [`Scte35Hub`] watches the analyzer of every stream's outgoing TS (five times a second)
//!   and turns every new cue into a log line and a `stream.event` of kind `scte35` (with the
//!   cue in `scte35`). It also hands every new cue to `scte35.decide`
//!   ([`Scte35Hub::subscribe_cues`]), which publishes its `ad_break_start` and `ad_break_end`
//!   events through the hub ([`Scte35Hub::publish`]).
//! - `GET /streams/{id}/scte35`: the latest cues and the counts per command.
//! - `POST /streams/{id}/scte35` (operator): inserts a cue (`processing.scte35.insert`).
//!
//! The Prometheus counter `gammity_scte35_cues_total{stream,command}` is in [`crate::metrics`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use gammity_core::scte35::{
    CueAt, CueCommand, CueRequest, CueType, InsertError, Scte35Injector, Scte35Record,
};
use gammity_core::{RuntimeRegistry, StreamId};
use gammity_ts::scte35::{self as ts, Cue, SpliceCommand};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::dto::{
    Scte35At, Scte35CueInfo, Scte35CueSource, Scte35CueType, Scte35InsertCommand,
    Scte35InsertRequest, Scte35InsertResult, Scte35InsertState, Scte35Response, Scte35Segmentation,
    StreamEventInfo,
};
use crate::router::{fail, ok, stream_not_found};

/// How often the analyzers are looked at. A cue usually arrives a few seconds before its
/// splice point; every tick of delay is time `scte35.decide` loses for its hook.
const SAMPLE_INTERVAL: Duration = Duration::from_millis(200);
/// Capacity of the event relay.
const RELAY_CAPACITY: usize = 256;
/// Capacity of the cue relay of `scte35.decide`.
const CUE_CAPACITY: usize = 256;

/// A new cue in the outgoing TS of a stream, as the hub hands it to `scte35.decide`.
#[derive(Debug, Clone)]
pub struct SeenCue {
    /// The stream (as the runtime names it).
    pub stream: String,
    /// The cue, with the stream clock when it arrived.
    pub record: Arc<Scte35Record>,
    /// Its API form.
    pub info: Arc<Scte35CueInfo>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn millis(ticks: u64) -> u64 {
    ticks / 90
}

/// Where `r` came from: inserted by `injector` (the injector of the stream, or of the part
/// in front of the transcoder of a stream transcoded inline) or the input.
#[must_use]
pub fn cue_source(r: &Scte35Record, injector: Option<&Scte35Injector>) -> Scte35CueSource {
    if injector.is_some_and(|i| i.inserted(&r.section)) {
        Scte35CueSource::Manual
    } else {
        Scte35CueSource::Input
    }
}

/// The injector whose cues reach the outgoing stream `id`: its own, else the one of the part
/// in front of the transcoder when `id` is a stream (or a rendition) transcoded inline.
fn injector_of(runtime: &RuntimeRegistry, id: &str) -> Option<Scte35Injector> {
    let own = runtime
        .get(&StreamId::new(id))
        .and_then(|rt| rt.scte35.clone());
    own.or_else(|| {
        let owner = gammity_config::inline::owner_id(id);
        let source = gammity_config::inline::part_id(owner, gammity_config::inline::SOURCE);
        runtime
            .get(&StreamId::new(&source))
            .and_then(|rt| rt.scte35.clone())
    })
}

/// The API form of a cue.
#[must_use]
pub fn cue_info(r: &Scte35Record, source: Scte35CueSource) -> Scte35CueInfo {
    let s = &r.section;
    let (kind, duration) = match s.cue() {
        Some(Cue::Out { duration }) => (Some(Scte35CueType::Out), duration),
        Some(Cue::In) => (Some(Scte35CueType::In), None),
        None => (None, None),
    };
    let (immediate, cancel) = match s.command() {
        Some(SpliceCommand::Insert(i)) => (i.immediate && !i.cancel, i.cancel),
        _ => (false, false),
    };
    Scte35CueInfo {
        seq: r.seq,
        source,
        at_ms: r.at_ms,
        pid: r.pid,
        command: r.command().to_owned(),
        event_id: s.event_id(),
        kind,
        duration_ms: duration.map(millis),
        pts: s.splice_pts(),
        pts_adjustment: s.pts_adjustment,
        immediate,
        cancel,
        encrypted: s.encrypted(),
        segmentations: s
            .segmentations()
            .map(|d| Scte35Segmentation {
                event_id: d.event_id,
                cancel: d.cancel,
                type_id: d.type_id,
                type_name: ts::segmentation_type_name(d.type_id).to_owned(),
                duration_ms: d.duration.map(millis),
                upid_type: d.upid.upid_type,
                upid_type_name: ts::upid_type_name(d.upid.upid_type).to_owned(),
                upid: d.upid.display(),
                segment_num: d.segment_num,
                segments_expected: d.segments_expected,
            })
            .collect(),
        summary: r.summary(),
        section: ts::hex(&r.raw),
    }
}

#[derive(Debug)]
struct Inner {
    runtime: RuntimeRegistry,
    relay: broadcast::Sender<Arc<StreamEventInfo>>,
    cues: broadcast::Sender<SeenCue>,
    /// Per stream: the newest sequence number handed out.
    seen: Mutex<HashMap<String, u64>>,
    started_ms: u64,
}

/// Turns new cues into log lines and `stream.event`s; see the module docs. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Scte35Hub {
    inner: Arc<Inner>,
}

impl Scte35Hub {
    /// A hub over the streams of `runtime`.
    #[must_use]
    pub fn new(runtime: RuntimeRegistry) -> Self {
        Self {
            inner: Arc::new(Inner {
                runtime,
                relay: broadcast::Sender::new(RELAY_CAPACITY),
                cues: broadcast::Sender::new(CUE_CAPACITY),
                seen: Mutex::default(),
                started_ms: now_ms(),
            }),
        }
    }

    /// The `scte35` stream events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<StreamEventInfo>> {
        self.inner.relay.subscribe()
    }

    /// Every new cue of every stream, for `scte35.decide`.
    #[must_use]
    pub fn subscribe_cues(&self) -> broadcast::Receiver<SeenCue> {
        self.inner.cues.subscribe()
    }

    /// Publishes a stream event of `scte35.decide` (`ad_break_start`, `ad_break_end`) next to
    /// the `scte35` events.
    pub fn publish(&self, event: StreamEventInfo) {
        let _ = self.inner.relay.send(Arc::new(event));
    }

    /// Runs the sampling task until `cancel`.
    pub fn spawn(&self, cancel: CancellationToken) {
        let hub = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(SAMPLE_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = tick.tick() => hub.sample(),
                }
            }
        });
    }

    /// Hands out the cues that arrived since the last call.
    pub fn sample(&self) {
        let streams = self.inner.runtime.streams();
        let mut seen = self
            .inner
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        seen.retain(|id, _| streams.contains_key(&StreamId::new(id)));
        for (id, rt) in streams.iter() {
            let analyzer = &rt.output_analyzer;
            let last = analyzer.scte35_last_seq();
            let known = seen.entry(id.to_string()).or_insert(0);
            if last == *known {
                continue;
            }
            // A smaller number means a new analyzer (stream rebuilt): start over.
            let from = if last < *known { 0 } else { *known };
            let injector = injector_of(&self.inner.runtime, id.as_str());
            for record in analyzer.scte35_after(from) {
                if record.at_ms < self.inner.started_ms {
                    continue;
                }
                let info = cue_info(&record, cue_source(&record, injector.as_ref()));
                // Cues can arrive every few seconds per stream; the `scte35` event carries them.
                tracing::debug!(stream = %id, pid = record.pid, "SCTE-35 cue: {}", info.summary);
                if self.inner.cues.receiver_count() > 0 {
                    let _ = self.inner.cues.send(SeenCue {
                        stream: id.to_string(),
                        record: Arc::clone(&record),
                        info: Arc::new(info.clone()),
                    });
                }
                let _ = self.inner.relay.send(Arc::new(StreamEventInfo {
                    stream: id.to_string(),
                    part: None,
                    kind: "scte35".to_owned(),
                    input: None,
                    from: None,
                    reason: info.summary.clone(),
                    at_ms: record.at_ms,
                    scte35: Some(Box::new(info)),
                    switch: None,
                }));
            }
            *known = last;
        }
    }
}

/// `GET /streams/{id}/scte35`.
pub(crate) async fn get(State(api): State<ApiState>, Path(id): Path<String>) -> Response {
    let config = api.config().effective();
    if config.stream(&id).is_none() {
        return stream_not_found(&id);
    }
    let rt = api.runtime().get(&StreamId::new(&id));
    let injector = injector_of(api.runtime(), &id);
    let (cues, counts) = rt.as_ref().map_or_else(Default::default, |rt| {
        let mut cues: Vec<Scte35CueInfo> = rt
            .output_analyzer
            .scte35_recent()
            .iter()
            .map(|r| cue_info(r, cue_source(r, injector.as_ref())))
            .collect();
        cues.reverse();
        let counts = rt
            .output_analyzer
            .scte35_counts()
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        (cues, counts)
    });
    // Without `settings.manual_ad_breaks` the controls do not exist: no insertion state is
    // reported, so the dashboard shows nothing.
    let allowed = api.config().config().settings.manual_ad_breaks;
    let insert = rt
        .as_ref()
        .filter(|_| allowed)
        .and_then(|rt| rt.scte35.as_ref())
        .map(|i| Scte35InsertState {
            pid: i.pid(),
            ready: i.ready(),
        });
    ok(
        &api,
        &Scte35Response {
            stream: id,
            insert,
            cues,
            counts,
        },
    )
}

/// The core request of an API request, or why it is invalid.
pub(crate) fn cue_request(body: &Scte35InsertRequest) -> Result<CueRequest, String> {
    let duration_90k = match body.duration_s {
        None => None,
        Some(d) if d.is_finite() && d > 0.0 && d <= 86_400.0 => Some((d * 90_000.0).round() as u64),
        Some(_) => return Err("duration_s must be between 0 and 86400 seconds".to_owned()),
    };
    if body.kind == Scte35CueType::In && duration_90k.is_some() {
        return Err("duration_s only applies to out cues".to_owned());
    }
    let at = match body.at {
        None | Some(Scte35At::Keyword(_)) => CueAt::Now,
        Some(Scte35At::Pts(p)) if p <= ts::PTS_MASK => CueAt::Pts(p),
        Some(Scte35At::Pts(_)) => return Err("at: a PTS has 33 bits".to_owned()),
    };
    Ok(CueRequest {
        kind: match body.kind {
            Scte35CueType::Out => CueType::Out,
            Scte35CueType::In => CueType::In,
        },
        duration_90k,
        event_id: body.event_id,
        at,
        command: match body.command.unwrap_or_default() {
            Scte35InsertCommand::SpliceInsert => CueCommand::SpliceInsert,
            Scte35InsertCommand::TimeSignal => CueCommand::TimeSignal,
        },
    })
}

/// `POST /streams/{id}/scte35`.
pub(crate) async fn insert(
    State(api): State<ApiState>,
    Path(id): Path<String>,
    body: Result<Json<Scte35InsertRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected { \"type\": \"out\" | \"in\", \"duration_s\"?, \"event_id\"?, \"at\"?: \"now\" | <pts>, \"command\"?: \"splice_insert\" | \"time_signal\" }",
            &[],
        );
    };
    let req = match cue_request(&body) {
        Ok(r) => r,
        Err(message) => return fail(StatusCode::BAD_REQUEST, "bad_request", &message, &[]),
    };
    let facade = crate::inline_facade::Facade::of(&api);
    if let Some(r) = facade.managed_conflict(&id) {
        return r;
    }
    let config = facade.config();
    if config.stream(&id).is_none() {
        return stream_not_found(&id);
    }
    if !config.settings.manual_ad_breaks {
        return fail(
            StatusCode::FORBIDDEN,
            "manual_ad_breaks_disabled",
            "manual ad breaks are turned off on this server (settings.manual_ad_breaks)",
            &[],
        );
    }
    // A stream that is transcoded inline takes the cue in front of the transcoder, so every
    // rendition carries it.
    let target = facade.facet(&id, crate::inline_facade::Facet::Scte35);
    let rt = api.runtime().get(&StreamId::new(&target));
    let Some(injector) = rt.as_ref().and_then(|rt| rt.scte35.clone()) else {
        return fail(
            StatusCode::CONFLICT,
            "scte35_insert_disabled",
            "cue insertion is not enabled for this stream (processing.scte35.insert)",
            &[],
        );
    };
    match injector.insert(&req) {
        Ok(cue) => {
            tracing::info!(
                stream = %id,
                event_id = cue.event_id,
                pts = ?cue.pts,
                "SCTE-35 {} {} requested",
                cue.command,
                if req.kind == CueType::Out { "out" } else { "in" }
            );
            ok(
                &api,
                &Scte35InsertResult {
                    event_id: cue.event_id,
                    pts: cue.pts,
                    command: cue.command.to_owned(),
                    pid: cue.pid,
                    section: ts::hex(&cue.section),
                },
            )
        }
        Err(e @ InsertError::NotReady(_)) => fail(
            StatusCode::CONFLICT,
            "scte35_not_ready",
            &e.to_string(),
            &[],
        ),
        Err(e @ InsertError::Busy) => fail(
            StatusCode::TOO_MANY_REQUESTS,
            "scte35_busy",
            &e.to_string(),
            &[],
        ),
        Err(e @ InsertError::Encode(_)) => {
            fail(StatusCode::BAD_REQUEST, "bad_request", &e.to_string(), &[])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::Scte35Now;

    fn body(json: serde_json::Value) -> Scte35InsertRequest {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn requests_map_to_core_cues() {
        let r = cue_request(&body(
            serde_json::json!({ "type": "out", "duration_s": 30 }),
        ))
        .unwrap();
        assert_eq!(r.kind, CueType::Out);
        assert_eq!(r.duration_90k, Some(2_700_000));
        assert_eq!(r.at, CueAt::Now);
        assert_eq!(r.command, CueCommand::SpliceInsert);
        let r = cue_request(&body(serde_json::json!({
            "type": "in", "at": 123456, "event_id": 9, "command": "time_signal"
        })))
        .unwrap();
        assert_eq!(
            (r.kind, r.at, r.event_id, r.command),
            (
                CueType::In,
                CueAt::Pts(123_456),
                Some(9),
                CueCommand::TimeSignal
            )
        );
        assert_eq!(
            body(serde_json::json!({ "type": "out", "at": "now" })).at,
            Some(Scte35At::Keyword(Scte35Now::Now))
        );
        for bad in [
            serde_json::json!({ "type": "in", "duration_s": 5 }),
            serde_json::json!({ "type": "out", "duration_s": -1 }),
            serde_json::json!({ "type": "out", "at": 9_000_000_000u64 }),
        ] {
            assert!(cue_request(&body(bad.clone())).is_err(), "{bad}");
        }
        assert!(
            serde_json::from_value::<Scte35InsertRequest>(serde_json::json!({ "type": "x" }))
                .is_err()
        );
        assert!(
            serde_json::from_value::<Scte35InsertRequest>(
                serde_json::json!({ "type": "out", "at": "later" })
            )
            .is_err()
        );
    }
}
