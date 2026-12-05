//! `alert.enrich` on the Teams, PagerDuty and Opsgenie exporters: the fields of the hook arrive
//! natively in the payload (card facts, `custom_details`, `details`), a value cannot break the
//! receiver's markup or overwrite gammity's own details, and `suppress` drops the alert only
//! with `may_suppress`. The hook and the receiver are local fake servers; nothing here
//! reaches a real service.

#![allow(clippy::unwrap_used)]

use gammity_config::model::WebhookEvent;
use serde_json::{Value, json};

use super::enrich_tests::{answer, config_with, start};
use super::events::AlertEvent;
use super::pipeline_tests::settle;
use super::testing::{FakeHttp, Reply};

/// An alert every incident exporter takes by default.
fn offair(stream: &str) -> AlertEvent {
    let mut e = AlertEvent::new(WebhookEvent::StreamOffair, stream);
    e.at_ms = 1_795_865_696_789;
    e.reason = Some("no data for 5 s".into());
    e
}

/// The three exporters as JSON against the fake receiver, with `enrich` set.
fn exporter_json(kind: &str, receiver: &FakeHttp, enrich: &Value) -> Value {
    match kind {
        "teams" => json!({
            "type": "teams", "id": "x", "url": receiver.url("/workflows/abc/triggers"),
            "events": ["stream_offair"], "enrich": enrich
        }),
        "pagerduty" => json!({
            "type": "pagerduty", "id": "x", "routing_key": "R0123456789ABCDEFGHIJKLMNOPQRSTU",
            "api_url": receiver.url("/v2/enqueue"), "enrich": enrich
        }),
        _ => json!({
            "type": "opsgenie", "id": "x", "api_key": "og-key-1234",
            "api_url": receiver.url(""), "enrich": enrich
        }),
    }
}

/// The map in the payload of `kind` that carries the fields.
fn details<'a>(kind: &str, body: &'a Value) -> &'a Value {
    match kind {
        "teams" => &body["attachments"][0]["content"]["body"],
        "pagerduty" => &body["payload"]["custom_details"],
        _ => &body["details"],
    }
}

/// The value of the Teams fact titled `title`.
fn fact<'a>(body: &'a Value, title: &str) -> Option<&'a str> {
    details("teams", body)
        .as_array()?
        .iter()
        .filter_map(|b| b["facts"].as_array())
        .flatten()
        .find(|f| f["title"] == title)
        .and_then(|f| f["value"].as_str())
}

#[tokio::test]
async fn the_fields_arrive_in_the_payload_of_each_exporter() {
    for kind in ["teams", "pagerduty", "opsgenie"] {
        let hook = FakeHttp::start(vec![answer(&json!({
            "fields": { "customer": "ACME", "tier": 2, "paid": true }
        }))])
        .await;
        let receiver = FakeHttp::start(Vec::new()).await;
        let config = config_with(&hook.url("/e"), json!({}));
        let rig = start(
            exporter_json(kind, &receiver, &json!({ "hook": "cmdb" })),
            &config,
            |_| {},
        );
        rig.bus.publish(offair("news"));
        let body = receiver.wait_for(1).await[0].json();
        if kind == "teams" {
            assert_eq!(fact(&body, "customer"), Some("ACME"), "{body}");
            assert_eq!(fact(&body, "tier"), Some("2"), "{body}");
            assert_eq!(fact(&body, "paid"), Some("true"), "{body}");
            // The event's own facts are still there.
            assert!(fact(&body, "Severity").is_some(), "{body}");
        } else {
            let d = details(kind, &body);
            assert_eq!(d["customer"], "ACME", "{kind}: {body}");
            assert_eq!(d["tier"], "2", "{kind}: {body}");
            assert_eq!(d["paid"], "true", "{kind}: {body}");
            assert_eq!(d["stream"], "news", "{kind}: {body}");
        }
        // The hook was asked once, for this exporter.
        let asked = hook.wait_for(1).await[0].json();
        assert_eq!(asked["exporter"], "x");
        assert_eq!(asked["event"]["event"], "stream_offair");
        settle().await;
        let snap = rig.stats.snapshot();
        assert_eq!(
            (snap.enriched, snap.enrich_failed, snap.enrich_suppressed),
            (1, 0, 0),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_hook_field_never_overwrites_the_details_of_the_event() {
    for kind in ["pagerduty", "opsgenie"] {
        let hook = FakeHttp::start(vec![answer(&json!({
            "fields": { "stream": "evil", "event": "forged" }
        }))])
        .await;
        let receiver = FakeHttp::start(Vec::new()).await;
        let config = config_with(&hook.url("/e"), json!({}));
        let rig = start(
            exporter_json(kind, &receiver, &json!({ "hook": "cmdb" })),
            &config,
            |_| {},
        );
        rig.bus.publish(offair("news"));
        let body = receiver.wait_for(1).await[0].json();
        let d = details(kind, &body);
        assert_eq!(d["stream"], "news", "{kind}: {body}");
        assert_eq!(d["extra_stream"], "evil", "{kind}: {body}");
        assert_eq!(d["extra_event"], "forged", "{kind}: {body}");
        drop(rig);
    }
}

#[tokio::test]
async fn values_are_escaped_and_capped_for_the_receiver() {
    // Teams reads facts as Markdown: a link or emphasis in a value shows as written, and a
    // long value is cut.
    let long = "x".repeat(2000);
    let hook = FakeHttp::start(vec![answer(&json!({
        "fields": { "note": "[click](https://evil.example/) *now* <b>", "long": long }
    }))])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        exporter_json("teams", &receiver, &json!({ "hook": "cmdb" })),
        &config,
        |_| {},
    );
    rig.bus.publish(offair("news"));
    let body = receiver.wait_for(1).await[0].json();
    assert_eq!(
        fact(&body, "note"),
        Some("\\[click\\]\\(https://evil.example/\\) \\*now\\* \\<b\\>"),
        "{body}"
    );
    let cut = fact(&body, "long").unwrap();
    assert_eq!(cut.chars().count(), 512);
    assert!(cut.ends_with('\u{2026}'));
    drop(rig);

    // Opsgenie accepts at most 512 characters per detail.
    let hook = FakeHttp::start(vec![answer(
        &json!({ "fields": { "long": "y".repeat(2000) } }),
    )])
    .await;
    let receiver = FakeHttp::start(Vec::new()).await;
    let config = config_with(&hook.url("/e"), json!({}));
    let rig = start(
        exporter_json("opsgenie", &receiver, &json!({ "hook": "cmdb" })),
        &config,
        |_| {},
    );
    rig.bus.publish(offair("news"));
    let body = receiver.wait_for(1).await[0].json();
    assert_eq!(
        body["details"]["long"].as_str().unwrap().chars().count(),
        512
    );
    drop(rig);
}

#[tokio::test]
async fn suppress_is_honoured_only_with_the_flag() {
    for kind in ["teams", "pagerduty", "opsgenie"] {
        // Without `may_suppress` the alert goes out with the fields.
        let hook = FakeHttp::start(vec![answer(&json!({
            "fields": { "customer": "ACME" }, "suppress": true
        }))])
        .await;
        let receiver = FakeHttp::start(Vec::new()).await;
        let config = config_with(&hook.url("/e"), json!({}));
        let rig = start(
            exporter_json(kind, &receiver, &json!({ "hook": "cmdb" })),
            &config,
            |_| {},
        );
        rig.bus.publish(offair("news"));
        receiver.wait_for(1).await;
        assert_eq!(rig.stats.snapshot().enrich_suppressed, 0, "{kind}");
        drop(rig);

        // With it the first alert is dropped and counted; the next one is delivered.
        let hook = FakeHttp::start(vec![
            answer(&json!({ "suppress": true })),
            answer(&json!({ "fields": { "customer": "ACME" } })),
        ])
        .await;
        let receiver = FakeHttp::start(Vec::new()).await;
        let config = config_with(&hook.url("/e"), json!({}));
        let rig = start(
            exporter_json(
                kind,
                &receiver,
                &json!({ "hook": "cmdb", "may_suppress": true }),
            ),
            &config,
            |_| {},
        );
        rig.bus.publish(offair("news"));
        settle().await;
        assert!(receiver.requests().is_empty(), "{kind}");
        assert_eq!(rig.stats.snapshot().enrich_suppressed, 1, "{kind}");
        rig.bus.publish(offair("sport"));
        receiver.wait_for(1).await;
        let snap = rig.stats.snapshot();
        assert_eq!(
            (snap.enrich_suppressed, snap.enriched, snap.sent),
            (1, 1, 1),
            "{kind}"
        );
        drop(rig);
    }
}

#[tokio::test]
async fn a_failing_hook_sends_the_alert_unchanged() {
    for kind in ["teams", "pagerduty", "opsgenie"] {
        let hook = FakeHttp::start(vec![Reply::status(500, "down")]).await;
        let receiver = FakeHttp::start(Vec::new()).await;
        let config = config_with(&hook.url("/e"), json!({}));
        let rig = start(
            exporter_json(kind, &receiver, &json!({ "hook": "cmdb" })),
            &config,
            |_| {},
        );
        rig.bus.publish(offair("news"));
        let body = receiver.wait_for(1).await[0].json();
        if kind == "teams" {
            assert!(fact(&body, "customer").is_none(), "{body}");
        } else {
            assert!(details(kind, &body).get("customer").is_none(), "{body}");
        }
        settle().await;
        let snap = rig.stats.snapshot();
        assert_eq!((snap.enrich_failed, snap.enriched), (1, 0), "{kind}");
    }
}
