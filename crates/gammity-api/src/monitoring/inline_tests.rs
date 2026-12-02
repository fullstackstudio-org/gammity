//! Alert events of streams that are transcoded inline (AD-75, package 13.13b.4): the engine
//! talks of the parts it runs (`tv~source`, `tv~sd`, the transcoder `tv~transcode`), the alerts
//! talk of the stream `tv` and say which part it is about.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::time::Duration;

use gammity_config::ConfigStore;
use gammity_config::model::WebhookEvent;
use gammity_core::{
    RuntimeRegistry, SessionRegistry, SourceRegistry, StreamEvent, StreamEventKind, StreamId,
    Supervisor, SupervisorConfig, TaskTracker,
};
use gammity_dvr::testing::TempDir;
use tokio_util::sync::CancellationToken;

use super::events::{self, AlertBus, AlertEvent, failing_part_of, onair_event};
use crate::dto::StreamState;
use crate::{ApiState, LogBuffer};

const CONFIG: &str = r#"{
  "version": 1,
  "streams": [
    { "id": "tv",
      "inputs": [{ "id": "f", "type": "udp", "address": "239.255.0.1", "port": 5000 }],
      "transcode": { "renditions": [
        { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
        { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800 } } ] },
      "outputs": [{ "id": "hls", "type": "hls" }] },
    { "id": "plain",
      "inputs": [{ "id": "f", "type": "udp", "address": "239.255.0.2", "port": 5000 }] }
  ]
}"#;

fn api(tmp: &TempDir) -> ApiState {
    let path = tmp.path().join("gammity.json");
    std::fs::write(&path, CONFIG).unwrap();
    let store = ConfigStore::open(&path).unwrap();
    let sessions = SessionRegistry::new();
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let runtime = RuntimeRegistry::new(sup.view(), sessions);
    let (api, _commands) = ApiState::new(
        runtime,
        store,
        LogBuffer::new(100),
        CancellationToken::new(),
    );
    api
}

fn event(stream: &str, kind: StreamEventKind, input: Option<&str>) -> StreamEvent {
    StreamEvent {
        stream: StreamId::new(stream),
        kind,
        input: input.map(str::to_owned),
        from: None,
        reason: "why".to_owned(),
        at_ms: 1_795_865_696_789,
        switch: None,
    }
}

/// The next alert event, within a few seconds.
async fn next(rx: &mut tokio::sync::broadcast::Receiver<std::sync::Arc<AlertEvent>>) -> AlertEvent {
    let e = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("an alert event")
        .unwrap();
    (*e).clone()
}

#[tokio::test]
async fn events_of_the_parts_are_events_of_the_stream_with_the_part() {
    let tmp = TempDir::new("alerts-inline");
    let api = api(&tmp);
    let bus = AlertBus::new();
    let mut rx = bus.subscribe();
    let cancel = CancellationToken::new();
    tokio::spawn(events::produce(api.clone(), bus, cancel.clone()));
    // Let the producer subscribe before the events are sent.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let events = api.runtime().events();

    // What the transcoder manager sends when the worker dies: the transcoder's source part
    // as the stream, the transcoder in `input`.
    events.send(event(
        "tv~source",
        StreamEventKind::TranscoderDown,
        Some("tv~transcode"),
    ));
    let e = next(&mut rx).await;
    assert_eq!(e.kind, WebhookEvent::TranscoderDown);
    assert_eq!(
        (e.stream.as_str(), e.part.as_deref()),
        ("tv", Some("transcode"))
    );
    assert_eq!(
        e.input, None,
        "the internal id of the transcoder is not told"
    );
    let json = e.to_json(None);
    assert_eq!(json["stream"], "tv");
    assert_eq!(json["part"], "transcode");
    assert!(json.get("input").is_none());
    assert!(!json.to_string().contains('~'), "{json}");

    // A failover on the inputs of the source part.
    events.send(event("tv~source", StreamEventKind::InputDown, Some("f")));
    let e = next(&mut rx).await;
    assert_eq!(
        (e.stream.as_str(), e.part.as_deref()),
        ("tv", Some("source"))
    );
    assert_eq!(e.input.as_deref(), Some("f"));

    // The primary rendition is a part named after its rendition id; the other renditions too.
    events.send(event("tv", StreamEventKind::BlackStart, None));
    let e = next(&mut rx).await;
    assert_eq!((e.stream.as_str(), e.part.as_deref()), ("tv", Some("hd")));
    events.send(event("tv~sd", StreamEventKind::FreezeStart, None));
    let e = next(&mut rx).await;
    assert_eq!((e.stream.as_str(), e.part.as_deref()), ("tv", Some("sd")));

    // The generated input of a rendition is nobody's to be alerted about: the events about it
    // are not told, the next one is.
    events.send(event("tv", StreamEventKind::InputSwitch, Some("transcode")));
    events.send(event(
        "tv~sd",
        StreamEventKind::AllFailed,
        Some("transcode"),
    ));
    events.send(event("tv~source", StreamEventKind::InputUp, Some("f")));
    let e = next(&mut rx).await;
    assert_eq!(e.kind, WebhookEvent::InputUp);
    assert_eq!(
        (e.stream.as_str(), e.part.as_deref()),
        ("tv", Some("source"))
    );

    // A GPU error of the inline transcoder is told like its other events.
    events.send(event(
        "tv~source",
        StreamEventKind::GpuDegraded,
        Some("tv~transcode"),
    ));
    let e = next(&mut rx).await;
    assert_eq!(e.kind, WebhookEvent::GpuDegraded);
    assert_eq!(
        (e.stream.as_str(), e.part.as_deref()),
        ("tv", Some("transcode"))
    );

    // Nothing changes for a stream without parts, nor for a standalone transcoder.
    events.send(event("plain", StreamEventKind::InputDown, Some("f")));
    let e = next(&mut rx).await;
    assert_eq!((e.stream.as_str(), e.part.as_deref()), ("plain", None));
    events.send(event(
        "plain",
        StreamEventKind::TranscoderDown,
        Some("ladder"),
    ));
    let e = next(&mut rx).await;
    assert_eq!((e.stream.as_str(), e.part.as_deref()), ("plain", None));
    assert_eq!(e.input.as_deref(), Some("ladder"));
    assert!(e.to_json(None).get("part").is_none());
    cancel.cancel();
}

#[tokio::test]
async fn a_stream_that_goes_off_air_raises_one_alert_naming_the_stream() {
    let tmp = TempDir::new("alerts-offair");
    let api = api(&tmp);
    // The row the operator sees: one row for the stream, the parts are not rows.
    let rows = api.hub().rows();
    assert_eq!(
        rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["tv", "plain"]
    );
    let mut row = rows[0].clone();
    let mut known: HashMap<String, bool> = HashMap::new();
    row.status = StreamState::Onair;
    assert!(
        onair_event(&api, &mut known, &row).is_none(),
        "the first look only records"
    );
    row.status = StreamState::Error;
    row.issue = Some("no input".to_owned());
    let e = onair_event(&api, &mut known, &row).expect("the stream went off air");
    assert_eq!(e.kind, WebhookEvent::StreamOffair);
    assert_eq!(e.stream, "tv");
    // Nothing runs here, so the source part is the one without data.
    assert_eq!(e.part.as_deref(), Some("source"));
    assert_eq!(e.reason.as_deref(), Some("no input"));
    // Once: the same state is no new event.
    assert!(onair_event(&api, &mut known, &row).is_none());
    // And back on air.
    row.status = StreamState::Onair;
    let e = onair_event(&api, &mut known, &row).unwrap();
    assert_eq!(e.kind, WebhookEvent::StreamOnair);
    assert_eq!(e.part, None);

    // A stream without parts has no part.
    let mut plain = rows[1].clone();
    plain.status = StreamState::Onair;
    assert!(onair_event(&api, &mut known, &plain).is_none());
    plain.status = StreamState::Error;
    let e = onair_event(&api, &mut known, &plain).unwrap();
    assert_eq!((e.stream.as_str(), e.part), ("plain", None));
}

#[test]
fn the_failing_part_is_the_source_or_the_transcoder() {
    // No data in front of the transcoder: the source part, whatever the transcoder does.
    assert_eq!(
        failing_part_of(false, Some("running")).as_deref(),
        Some("source")
    );
    assert_eq!(failing_part_of(false, None).as_deref(), Some("source"));
    // The source delivers and the transcoder does not.
    for state in ["backoff", "failed", "unavailable", "queued"] {
        assert_eq!(
            failing_part_of(true, Some(state)).as_deref(),
            Some("transcode"),
            "{state}"
        );
    }
    // Both deliver: not a part to blame.
    assert_eq!(failing_part_of(true, Some("running")), None);
    assert_eq!(failing_part_of(true, None), None);
}
