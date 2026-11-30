//! Failing deliveries are logged and counted without the bot token or the Slack URL. A module
//! of its own because the log capture uses a thread-local subscriber; the runtime of
//! `#[tokio::test]` is the current-thread one, so the subscriber sees every task.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use gammity_config::Config;
use gammity_config::model::{Exporter, WebhookEvent};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt;

use super::Alert;
use super::events::{AlertBus, AlertEvent};
use super::sink::{self, Context, SinkStats};
use super::testing::{FakeHttp, Reply};
use crate::{LogBuffer, LogFilter};

fn ctx() -> Context {
    let config: Arc<Config> = Arc::new(serde_json::from_value(json!({ "version": 1 })).unwrap());
    Context::new(Some("edge1".to_owned()), move || Arc::clone(&config))
}

/// Runs the sink of `exporter` (a telegram one against `base`) and publishes one event.
async fn fail_once(exporter: Value, base: Option<String>) -> Arc<SinkStats> {
    let exporter: Exporter = serde_json::from_value(exporter).unwrap();
    let (config, delivery) = match (&exporter, base) {
        (Exporter::Telegram(cfg), Some(base)) => {
            let routing = exporter.alerts().unwrap();
            (
                sink::SinkConfig::new(exporter.id(), exporter.kind(), &routing),
                Alert::Telegram(super::telegram::Telegram::with_base(cfg, ctx(), &base).unwrap()),
            )
        }
        _ => Alert::build(&exporter, ctx()).unwrap().unwrap(),
    };
    let bus = AlertBus::new();
    let stats = Arc::new(SinkStats::default());
    let cancel = CancellationToken::new();
    tokio::spawn(sink::run(
        config,
        delivery,
        bus.subscribe(),
        Arc::clone(&stats),
        cancel.clone(),
    ));
    let mut event = AlertEvent::new(WebhookEvent::InputSwitch, "news");
    event.reason = Some("no data".into());
    bus.publish(event);
    for _ in 0..200 {
        if stats.snapshot().failed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cancel.cancel();
    stats
}

#[tokio::test]
async fn secrets_never_reach_the_log_or_the_status() {
    let logs = LogBuffer::new(10_000);
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.layer()));

    let rejected = r#"{"ok":false,"error_code":401,"description":"bad 123456:SECRET-token"}"#;
    let tg = FakeHttp::start(vec![Reply::status(401, rejected)]).await;
    let telegram = fail_once(
        json!({
            "type": "telegram", "id": "t", "bot_token": "123456:SECRET-token", "chat_id": "1"
        }),
        Some(format!("http://{}", tg.addr)),
    )
    .await;

    let slack_fake = FakeHttp::start(vec![Reply::status(
        404,
        "no such /services/T0/B0/SLACKSECRET",
    )])
    .await;
    let slack = fail_once(
        json!({
            "type": "slack", "id": "s",
            "url": slack_fake.url("/services/T0/B0/SLACKSECRET")
        }),
        None,
    )
    .await;

    let lines: Vec<String> = logs
        .tail(&LogFilter::default(), 10_000)
        .iter()
        .map(|l| serde_json::to_string(&**l).unwrap())
        .collect();
    assert!(
        lines.iter().any(|l| l.contains("event dropped")),
        "the failures are logged: {lines:?}"
    );
    for line in &lines {
        for secret in ["SECRET-token", "SLACKSECRET"] {
            assert!(!line.contains(secret), "{secret} leaked: {line}");
        }
    }
    for stats in [telegram, slack] {
        let error = stats.snapshot().last_error.unwrap().1;
        assert!(!error.contains("SECRET"), "{error}");
    }
}
