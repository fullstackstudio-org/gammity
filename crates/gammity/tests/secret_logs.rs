//! Credentials in input URLs never reach the log ring (and so neither `GET /api/v1/logs` nor
//! the WebSocket `log` messages, which serve the same [`LogLine`]s).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_api::dto::LogLine;
use gammity_api::{LogBuffer, LogFilter};
use gammity_config::Secret;
use gammity_config::model::HttpInput;
use gammity_core::mock::MockSourceFactory;
use gammity_core::{Demand, SourceFactory, SourceRegistry, TaskTracker};
use gammity_input::HttpFactory;
use tracing_subscriber::layer::SubscriberExt;

const USER: &str = "streamuser";
const PASSWORD: &str = "pa55w0rd-x";
const TOKEN: &str = "t0ken-y";

fn all_lines(logs: &LogBuffer) -> Vec<Arc<LogLine>> {
    logs.tail(&LogFilter::default(), 1000)
}

fn assert_clean(logs: &LogBuffer) {
    for line in all_lines(logs) {
        let json = serde_json::to_string(&*line).unwrap();
        for secret in [USER, PASSWORD, TOKEN, "Bearer"] {
            assert!(!json.contains(secret), "{secret} leaked: {json}");
        }
    }
}

async fn wait_for(logs: &LogBuffer, needle: &str) -> Arc<LogLine> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(line) = all_lines(logs)
            .into_iter()
            .find(|l| l.message.contains(needle))
        {
            return line;
        }
        assert!(Instant::now() < deadline, "no log line with {needle}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Current-thread runtime: every task runs on this thread, so the thread-local subscriber
/// sees all events.
#[tokio::test]
async fn input_url_credentials_never_reach_the_log_ring() {
    let logs = LogBuffer::new(1000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);

    // A port nothing listens on: the HTTP input fails and logs a warning with its key.
    let port = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let mut input: HttpInput = serde_json::from_value(serde_json::json!({
        "id": "h",
        "url": format!("http://{USER}:{PASSWORD}@127.0.0.1:{port}/live.ts?token={TOKEN}"),
        "reconnect_delay_s": 0,
    }))
    .unwrap();
    input.headers.insert(
        "Authorization".into(),
        Secret::new(format!("Bearer {PASSWORD}")),
    );
    let http: Arc<dyn SourceFactory> = Arc::new(HttpFactory::new(&input).unwrap());
    let key = http.key();
    for shown in [key.to_string(), format!("{key:?}")] {
        assert!(
            !shown.contains(PASSWORD) && !shown.contains(TOKEN),
            "{shown}"
        );
        assert!(!shown.contains(USER), "{shown}");
    }

    // A source that fails on every start: the registry logs its restart with the key.
    let failing = MockSourceFactory::new(&format!(
        "http://{USER}:{PASSWORD}@example.test/x.ts?token={TOKEN}"
    ));
    failing.set_fail_on_start(true);

    let registry = SourceRegistry::new(TaskTracker::new());
    // Only sources that are on air log their trouble above debug level.
    let mut http_sub = registry.subscribe(&http, Demand::all()).unwrap();
    http_sub.set_on_air(true);
    let mut failing_sub = registry
        .subscribe(&failing.as_factory(), Demand::all())
        .unwrap();
    failing_sub.set_on_air(true);

    let lost = wait_for(&logs, "HTTP input lost").await;
    assert!(
        lost.message.contains(&format!("127.0.0.1:{port}/live.ts")),
        "{}",
        lost.message
    );
    let restart = wait_for(&logs, "source stopped, restarting").await;
    assert!(
        restart.message.contains("example.test/x.ts"),
        "{}",
        restart.message
    );
    assert_clean(&logs);
}
