//! The alert exporters end to end, up to a fake HTTP receiver on loopback: the webhook keeps
//! its exact request, Slack and Telegram send their messages, and the generic sink retries,
//! honors the cooldown and drops the oldest events of a full queue.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use gammity_config::Config;
use gammity_config::model::{Exporter, WebhookEvent};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::events::{AlertBus, AlertEvent};
use super::sink::{self, Context, Delivery, SinkConfig, SinkStats};
use super::telegram::Telegram;
use super::testing::{FakeHttp, Recorded, Reply};
use super::{Alert, deliver_test};

pub(super) fn config() -> Arc<Config> {
    Arc::new(
        serde_json::from_value(json!({
            "version": 1,
            "monitoring": { "dashboard_url": "https://gammity.example.net" },
            "streams": [{
                "id": "news", "name": "News HD",
                "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
                "outputs": [{ "id": "o", "type": "http_ts" }]
            }]
        }))
        .unwrap(),
    )
}

pub(super) fn ctx() -> Context {
    let config = config();
    Context::new(Some("edge1".to_owned()), move || Arc::clone(&config))
}

pub(super) fn exporter(value: Value) -> Exporter {
    serde_json::from_value(value).unwrap()
}

pub(super) fn switch(stream: &str) -> AlertEvent {
    let mut e = AlertEvent::new(WebhookEvent::InputSwitch, stream);
    e.at_ms = 1_795_865_696_789;
    e.input = Some("backup".into());
    e.from = Some("main".into());
    e.reason = Some("no data for 5 s".into());
    e
}

/// A running sink of `exporter` on a new bus, with a small retry delay budget.
pub(super) struct Rig {
    pub bus: AlertBus,
    pub stats: Arc<SinkStats>,
    cancel: CancellationToken,
}

impl Rig {
    pub(super) fn start(exporter: &Exporter, tweak: impl FnOnce(&mut SinkConfig)) -> Self {
        let (mut sink_config, delivery) = Alert::build(exporter, ctx()).unwrap().unwrap();
        tweak(&mut sink_config);
        Self::run(sink_config, delivery)
    }

    pub(super) fn run<D: Delivery>(sink_config: SinkConfig, delivery: D) -> Self {
        let bus = AlertBus::new();
        let stats = Arc::new(SinkStats::default());
        let cancel = CancellationToken::new();
        tokio::spawn(sink::run(
            sink_config,
            delivery,
            bus.subscribe(),
            Arc::clone(&stats),
            cancel.clone(),
        ));
        Self { bus, stats, cancel }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

// ---- webhook --------------------------------------------------------------------------

#[tokio::test]
async fn the_webhook_request_is_what_it_always_was() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/hook"),
            "headers": { "Authorization": "Bearer abc" }
        })),
        |_| {},
    );
    let event = switch("news");
    rig.bus.publish(event.clone());
    let got = &fake.wait_for(1).await[0];
    assert_eq!(got.method, "POST");
    assert_eq!(got.path, "/hook");
    assert_eq!(got.header("content-type"), Some("application/json"));
    assert_eq!(got.header("authorization"), Some("Bearer abc"));
    assert!(got.header("user-agent").unwrap().starts_with("gammity/"));
    assert_eq!(got.body, event.to_json(Some("edge1")).to_string());
    let hostless = event.to_json(None);
    assert!(hostless.get("host").is_none());
}

#[tokio::test]
async fn a_webhook_template_replaces_the_body_and_the_content_type() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/hook"),
            "template": "{\"msg\": \"{{stream_name}} ({{stream}}): {{event}} - {{reason}}\", \"link\": \"{{url}}\"}",
        })),
        |_| {},
    );
    let mut event = switch("news");
    event.reason = Some("said \"no\"\nat 5 s".into());
    rig.bus.publish(event);
    let got = &fake.wait_for(1).await[0];
    let body = got.json();
    assert_eq!(
        body["msg"],
        "News HD (news): input_switch - said \"no\"\nat 5 s"
    );
    assert_eq!(body["link"], "https://gammity.example.net/#/streams/news");

    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/"),
            "template": "{{event}}|{{stream}}|\"{{reason}}\"", "content_type": "text/plain",
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let got = &fake.wait_for(1).await[0];
    assert_eq!(got.header("content-type"), Some("text/plain"));
    assert_eq!(got.body, "input_switch|news|\"no data for 5 s\"");
    drop(rig);
}

// ---- generic sink ---------------------------------------------------------------------

#[tokio::test]
async fn only_the_selected_events_are_delivered() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "slack", "id": "s", "url": fake.url("/services/x"),
            "events": ["input_down"]
        })),
        |_| {},
    );
    rig.bus
        .publish(AlertEvent::new(WebhookEvent::InputUp, "news"));
    rig.bus
        .publish(AlertEvent::new(WebhookEvent::InputDown, "news"));
    let got = fake.wait_for(1).await;
    settle().await;
    assert_eq!(fake.requests().len(), 1);
    assert!(
        got[0].json()["attachments"][0]["fallback"]
            .as_str()
            .unwrap()
            .contains("input_down")
    );
}

#[tokio::test]
async fn a_failed_delivery_is_retried_with_backoff() {
    let fake = FakeHttp::start(vec![Reply::status(503, "later")]).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/"), "retries": 2
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    // The first attempt fails, the retry after the first backoff (1 s) works.
    let got = fake.wait_for(2).await;
    assert_eq!(got[0].body, got[1].body);
    settle().await;
    let snap = rig.stats.snapshot();
    assert_eq!((snap.sent, snap.failed), (1, 0));
    assert!(snap.last_ok_ms.is_some());
    assert_eq!(snap.last_error.unwrap().1, "HTTP 503 Service Unavailable");
}

#[tokio::test]
async fn an_event_is_dropped_after_its_retries() {
    let fake = FakeHttp::start(vec![
        Reply::status(500, ""),
        Reply::status(500, ""),
        Reply::status(500, ""),
    ])
    .await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/"), "retries": 1
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    fake.wait_for(2).await;
    settle().await;
    assert_eq!(fake.requests().len(), 2, "one attempt and one retry");
    let snap = rig.stats.snapshot();
    assert_eq!((snap.sent, snap.failed), (0, 1));
}

#[tokio::test]
async fn the_cooldown_limits_an_event_per_stream() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "slack", "id": "s", "url": fake.url("/services/x")
        })),
        |c| c.cooldown = Duration::from_millis(400),
    );
    rig.bus.publish(switch("news"));
    rig.bus.publish(switch("news"));
    // Another stream and another event are not held back by it.
    rig.bus.publish(switch("sport"));
    rig.bus
        .publish(AlertEvent::new(WebhookEvent::InputDown, "news"));
    fake.wait_for(3).await;
    settle().await;
    assert_eq!(fake.requests().len(), 3);
    assert_eq!(rig.stats.snapshot().suppressed, 1);
    // After the window the same event goes through again.
    tokio::time::sleep(Duration::from_millis(450)).await;
    rig.bus.publish(switch("news"));
    fake.wait_for(4).await;
}

// ---- hook contract (hooks plan, task 9) -------------------------------------------------

/// Checks `X-Gammity-Signature` of `got` over its body with `secret`.
fn assert_signed(got: &Recorded, secret: &str) {
    let header = got.header("x-gammity-signature").expect("signed");
    let t: u64 = header
        .strip_prefix("t=")
        .and_then(|r| r.split(',').next())
        .unwrap()
        .parse()
        .unwrap();
    let expected = crate::hooks::sign::signature_with(
        &crate::hooks::sign::key(secret.as_bytes()),
        t,
        got.body.as_bytes(),
    );
    assert_eq!(header, expected);
}

#[tokio::test]
async fn the_webhook_sends_the_hook_headers_and_signs_the_body_as_sent() {
    const SECRET: &str = "webhook-secret-0123456789";
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/hook"), "secret": SECRET
        })),
        |_| {},
    );
    let event = switch("news");
    rig.bus.publish(event.clone());
    let got = &fake.wait_for(1).await[0];
    // The body is byte for byte the one without a secret.
    assert_eq!(got.body, event.to_json(Some("edge1")).to_string());
    assert_eq!(got.header("x-gammity-hook"), Some("event.notify"));
    assert_eq!(got.header("x-gammity-hook-version"), Some("1"));
    assert_eq!(got.header("x-gammity-delivery").unwrap().len(), 32);
    assert_signed(got, SECRET);

    // A template body is signed as it is sent.
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/hook"), "secret": SECRET,
            "template": "{\"msg\": \"{{stream}}: {{event}}\"}",
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let got = &fake.wait_for(1).await[0];
    assert_eq!(got.body, r#"{"msg": "news: input_switch"}"#);
    assert_signed(got, SECRET);
}

#[tokio::test]
async fn the_delivery_id_repeats_on_a_retry_and_no_secret_means_no_signature() {
    let fake = FakeHttp::start(vec![Reply::status(503, "later")]).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/"), "retries": 2
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    rig.bus.publish(switch("sport"));
    let got = fake.wait_for(3).await;
    let first = got[0].header("x-gammity-delivery").unwrap();
    assert_eq!(got[1].header("x-gammity-delivery"), Some(first));
    assert_ne!(got[2].header("x-gammity-delivery"), Some(first));
    assert!(
        got.iter()
            .all(|r| r.header("x-gammity-signature").is_none())
    );
    assert_eq!(got[0].header("x-gammity-hook"), Some("event.notify"));
}

fn hook_event(kind: WebhookEvent, hook: &str) -> AlertEvent {
    let mut e = AlertEvent::new(kind, "");
    e.input = Some(hook.to_owned());
    e
}

#[tokio::test]
async fn hook_events_reach_a_default_exporter_and_have_a_cooldown_per_hook() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({ "type": "webhook", "id": "w", "url": fake.url("/") })),
        |c| c.cooldown = Duration::from_secs(60),
    );
    rig.bus
        .publish(hook_event(WebhookEvent::HookFailing, "policy"));
    // Another hook failing within the cooldown is not hidden by the first.
    rig.bus
        .publish(hook_event(WebhookEvent::HookFailing, "provider"));
    // The same hook again is.
    rig.bus
        .publish(hook_event(WebhookEvent::HookFailing, "policy"));
    rig.bus
        .publish(hook_event(WebhookEvent::HookRecovered, "policy"));
    // config_changed is opt-in: not for this exporter.
    rig.bus
        .publish(hook_event(WebhookEvent::ConfigChanged, "0123456789abcdef"));
    fake.wait_for(3).await;
    settle().await;
    let got = fake.requests();
    let events: Vec<(String, String)> = got
        .iter()
        .map(|r| {
            let j = r.json();
            (
                j["event"].as_str().unwrap().to_owned(),
                j["input"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        events,
        vec![
            ("hook_failing".to_owned(), "policy".to_owned()),
            ("hook_failing".to_owned(), "provider".to_owned()),
            ("hook_recovered".to_owned(), "policy".to_owned()),
        ]
    );
    assert_eq!(rig.stats.snapshot().suppressed, 1);
}

#[tokio::test]
async fn two_sources_waiting_for_review_do_not_hide_each_other() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({ "type": "webhook", "id": "w", "url": fake.url("/") })),
        |c| c.cooldown = Duration::from_secs(60),
    );
    rig.bus
        .publish(hook_event(WebhookEvent::ProvisioningPending, "cms"));
    rig.bus
        .publish(hook_event(WebhookEvent::ProvisioningPending, "epg"));
    // The same source again within the cooldown is hidden.
    rig.bus
        .publish(hook_event(WebhookEvent::ProvisioningPending, "cms"));
    fake.wait_for(2).await;
    settle().await;
    let sources: Vec<String> = fake
        .requests()
        .iter()
        .map(|r| r.json()["input"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(sources, ["cms", "epg"]);
    assert_eq!(rig.stats.snapshot().suppressed, 1);
}

#[tokio::test]
async fn config_changed_reaches_only_the_exporters_that_list_it() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "webhook", "id": "w", "url": fake.url("/"),
            "events": ["config_changed"]
        })),
        |c| c.cooldown = Duration::from_secs(60),
    );
    let mut e = hook_event(WebhookEvent::ConfigChanged, "0123456789abcdef");
    e.reason = Some("api by admin".into());
    rig.bus.publish(e);
    // Every change is announced, also within the cooldown.
    rig.bus
        .publish(hook_event(WebhookEvent::ConfigChanged, "fedcba9876543210"));
    rig.bus
        .publish(hook_event(WebhookEvent::HookFailing, "policy"));
    fake.wait_for(2).await;
    settle().await;
    let got = fake.requests();
    assert_eq!(got.len(), 2);
    let j = got[0].json();
    assert_eq!(j["event"], "config_changed");
    assert_eq!(j["input"], "0123456789abcdef");
    assert_eq!(j["reason"], "api by admin");
    assert_eq!(j["stream"], "");
}

#[tokio::test]
async fn a_full_queue_drops_the_oldest_events() {
    let sink_config = {
        let e = exporter(json!({
            "type": "slack", "id": "s", "url": "http://127.0.0.1:9/", "queue": 2
        }));
        Alert::build(&e, ctx()).unwrap().unwrap().0
    };
    assert_eq!(sink_config.queue, 2);
    // A delivery that waits for a release, so events pile up in the queue.
    struct Gate(
        Arc<tokio::sync::Semaphore>,
        Arc<std::sync::Mutex<Vec<String>>>,
    );
    impl Delivery for Gate {
        async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), sink::DeliveryError> {
            let _permit = self.0.acquire().await.unwrap();
            self.1
                .lock()
                .unwrap()
                .extend(batch.iter().map(|e| e.stream.clone()));
            Ok(())
        }
    }
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rig = Rig::run(sink_config, Gate(Arc::clone(&gate), Arc::clone(&seen)));
    rig.bus.publish(switch("a"));
    settle().await;
    for s in ["b", "c", "d", "e"] {
        rig.bus.publish(switch(s));
    }
    settle().await;
    gate.add_permits(100);
    settle().await;
    // "a" was already being delivered; of b..e only the newest two fit in the queue.
    assert_eq!(*seen.lock().unwrap(), ["a", "d", "e"]);
    assert_eq!(rig.stats.snapshot().dropped, 2);
}

#[tokio::test]
async fn events_in_the_batch_window_are_combined() {
    struct Collect(Arc<std::sync::Mutex<Vec<usize>>>);
    impl Delivery for Collect {
        async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), sink::DeliveryError> {
            self.0.lock().unwrap().push(batch.len());
            Ok(())
        }
    }
    let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_config = SinkConfig::new(
        "m",
        "email",
        &exporter(json!({ "type": "slack", "id": "m", "url": "http://127.0.0.1:9/" }))
            .alerts()
            .unwrap(),
    )
    .batching(Duration::from_millis(200));
    let rig = Rig::run(sink_config, Collect(Arc::clone(&sizes)));
    for s in ["a", "b", "c"] {
        rig.bus.publish(switch(s));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.bus.publish(switch("d"));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(*sizes.lock().unwrap(), [3, 1]);
}

// ---- slack ----------------------------------------------------------------------------

#[tokio::test]
async fn slack_posts_a_text_message() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "slack", "id": "s", "url": fake.url("/services/T0/B0/xyz"), "style": "plain"
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let got = &fake.wait_for(1).await[0];
    assert_eq!(got.path, "/services/T0/B0/xyz");
    assert_eq!(got.header("content-type"), Some("application/json"));
    assert_eq!(
        got.json(),
        json!({ "text": "[edge1] News HD (news): input_switch, input backup (from main) - no data for 5 s" })
    );
}

#[tokio::test]
async fn a_slack_template_is_the_whole_body() {
    let fake = FakeHttp::start(Vec::new()).await;
    let rig = Rig::start(
        &exporter(json!({
            "type": "slack", "id": "s", "url": fake.url("/services/x"),
            "template": "{\"text\": \"*{{event}}* on {{stream}}\", \"username\": \"gammity@{{host}}\"}"
        })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    let got = &fake.wait_for(1).await[0];
    assert_eq!(
        got.json(),
        json!({ "text": "*input_switch* on news", "username": "gammity@edge1" })
    );
}

#[tokio::test]
async fn slack_waits_for_retry_after_and_gives_up_on_a_rejected_url() {
    let fake = FakeHttp::start(vec![
        Reply::status(429, "slow down").header("Retry-After", "1"),
    ])
    .await;
    let rig = Rig::start(
        &exporter(json!({ "type": "slack", "id": "s", "url": fake.url("/services/x") })),
        |_| {},
    );
    let started = std::time::Instant::now();
    rig.bus.publish(switch("news"));
    fake.wait_for(2).await;
    assert!(started.elapsed() >= Duration::from_millis(900));

    // A 404 means the webhook is gone: no retry.
    let fake = FakeHttp::start(vec![Reply::status(404, "no_service")]).await;
    let rig = Rig::start(
        &exporter(json!({ "type": "slack", "id": "s", "url": fake.url("/services/x") })),
        |_| {},
    );
    rig.bus.publish(switch("news"));
    fake.wait_for(1).await;
    settle().await;
    assert_eq!(fake.requests().len(), 1);
    let snap = rig.stats.snapshot();
    assert_eq!(snap.failed, 1);
    assert!(snap.last_error.unwrap().1.contains("no_service"));
}

// ---- telegram -------------------------------------------------------------------------

fn telegram(fake: &FakeHttp, extra: &Value) -> Telegram {
    let mut value = json!({
        "type": "telegram", "id": "t", "bot_token": "123456:SECRET-token", "chat_id": "-100123"
    });
    for (k, v) in extra.as_object().unwrap() {
        value[k] = v.clone();
    }
    let Exporter::Telegram(cfg) = exporter(value) else {
        panic!("not a telegram exporter");
    };
    Telegram::with_base(&cfg, ctx(), &format!("http://{}", fake.addr)).unwrap()
}

#[tokio::test]
async fn telegram_sends_a_message_to_the_chat() {
    let fake = FakeHttp::start(vec![Reply::status(200, r#"{"ok":true,"result":{}}"#)]).await;
    let sink_config = SinkConfig::new(
        "t",
        "telegram",
        &exporter(json!({ "type": "telegram", "id": "t", "bot_token": "1:a", "chat_id": "1" }))
            .alerts()
            .unwrap(),
    );
    let rig = Rig::run(sink_config, telegram(&fake, &json!({})));
    rig.bus.publish(switch("news"));
    let got = &fake.wait_for(1).await[0];
    assert_eq!(got.method, "POST");
    assert_eq!(got.path, "/bot123456:SECRET-token/sendMessage");
    assert_eq!(got.header("content-type"), Some("application/json"));
    assert_eq!(
        got.json(),
        json!({
            "chat_id": -100_123,
            "text": "[edge1] News HD (news): input_switch, input backup (from main) - no data for 5 s",
            "disable_web_page_preview": true,
        })
    );
}

#[tokio::test]
async fn telegram_honors_retry_after_of_a_429() {
    let limited = r#"{"ok":false,"error_code":429,"description":"Too Many Requests: retry after 1","parameters":{"retry_after":1}}"#;
    let fake = FakeHttp::start(vec![Reply::status(429, limited)]).await;
    let sink_config = SinkConfig::new(
        "t",
        "telegram",
        &exporter(json!({ "type": "telegram", "id": "t", "bot_token": "1:a", "chat_id": "1" }))
            .alerts()
            .unwrap(),
    );
    let rig = Rig::run(sink_config, telegram(&fake, &json!({})));
    let started = std::time::Instant::now();
    rig.bus.publish(switch("news"));
    let got = fake.wait_for(2).await;
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert_eq!(got[0].body, got[1].body);
    settle().await;
    assert_eq!(rig.stats.snapshot().sent, 1);
}

#[tokio::test]
async fn telegram_does_not_retry_a_rejected_request_and_masks_the_token() {
    let rejected = r#"{"ok":false,"error_code":401,"description":"Unauthorized: bot 123456:SECRET-token is wrong"}"#;
    let fake = FakeHttp::start(vec![Reply::status(401, rejected)]).await;
    let delivery = telegram(&fake, &json!({}));
    let outcome = deliver_test(&delivery, 5).await;
    assert!(!outcome.ok);
    let error = outcome.error.unwrap();
    assert!(error.contains("401"), "{error}");
    assert!(!error.contains("SECRET"), "the token leaked: {error}");
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test]
async fn a_connection_error_does_not_leak_the_token() {
    // A closed port: the request fails to connect and the error must not name the URL.
    let dead = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    };
    let Exporter::Telegram(cfg) = exporter(json!({
        "type": "telegram", "id": "t", "bot_token": "123456:SECRET-token", "chat_id": "1"
    })) else {
        panic!();
    };
    let delivery = Telegram::with_base(&cfg, ctx(), &format!("http://{dead}")).unwrap();
    let outcome = deliver_test(&delivery, 2).await;
    assert!(!outcome.ok);
    assert!(!outcome.error.unwrap().contains("SECRET"));
}

#[tokio::test]
async fn telegram_templates_are_plain_text_and_long_messages_are_clipped() {
    let fake = FakeHttp::start(Vec::new()).await;
    let delivery = telegram(
        &fake,
        &json!({ "template": "{{stream}} \"{{reason}}\"\n{{url}}", "chat_id": "@alerts_channel" }),
    );
    let mut event = switch("news");
    event.reason = Some("x".repeat(5000));
    delivery.deliver(&[event]).await.unwrap();
    let body: Recorded = fake.requests().remove(0);
    let json = body.json();
    assert_eq!(json["chat_id"], "@alerts_channel");
    let text = json["text"].as_str().unwrap();
    assert_eq!(text.chars().count(), 4096);
    assert!(text.starts_with("news \"xxx"));
}

// ---- the test message -----------------------------------------------------------------

#[tokio::test]
async fn the_test_message_is_clearly_marked_and_reports_the_result() {
    let fake = FakeHttp::start(vec![Reply::ok(), Reply::status(500, "boom")]).await;
    let Alert::Webhook(delivery) = Alert::build(
        &exporter(json!({ "type": "webhook", "id": "w", "url": fake.url("/") })),
        ctx(),
    )
    .unwrap()
    .unwrap()
    .1
    else {
        panic!();
    };
    let outcome = deliver_test(&delivery, 5).await;
    assert!(outcome.ok, "{outcome:?}");
    let sent = fake.requests().remove(0).json();
    assert_eq!(sent["event"], "test");
    assert_eq!(sent["test"], true);
    assert!(
        sent["reason"].as_str().unwrap().contains("test message"),
        "{sent}"
    );
    // A failing receiver is reported, once, without retries.
    let outcome = deliver_test(&delivery, 5).await;
    assert!(!outcome.ok);
    assert_eq!(
        outcome.error.as_deref(),
        Some("HTTP 500 Internal Server Error")
    );
    assert_eq!(fake.requests().len(), 2);
}

#[tokio::test]
async fn exporters_that_push_metrics_have_no_alert_delivery() {
    let zabbix = exporter(json!({
        "type": "zabbix", "id": "z", "address": "127.0.0.1:1", "host": "gammity"
    }));
    assert!(Alert::build(&zabbix, ctx()).unwrap().is_none());
}

#[tokio::test]
async fn an_exporter_with_an_unresolvable_secret_does_not_build() {
    let e = exporter(json!({
        "type": "slack", "id": "s", "url": "${env:GAMMITY_TEST_NOT_SET_5f1}"
    }));
    let err = Alert::build(&e, ctx()).unwrap_err();
    assert!(err.contains("GAMMITY_TEST_NOT_SET_5f1"), "{err}");
}
