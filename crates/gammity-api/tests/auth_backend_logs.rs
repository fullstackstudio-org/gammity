//! Access backends never log secrets: client tokens, SRT stream id credentials, header values
//! or a key in the configured URL. A test binary of its own, because the log capture uses a
//! thread-local subscriber.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use axum::http::StatusCode;
use gammity_api::auth::backend::Backend;
use gammity_api::{LogBuffer, LogFilter};
use gammity_core::access::{AccessProtocol, AccessRequest};
use gammity_core::{OutputId, StreamId};
use tracing_subscriber::layer::SubscriberExt;

const SECRETS: [&str; 4] = [
    "tok-secret-1",
    "hdr-secret-2",
    "url-secret-3",
    "sid-secret-4",
];

fn backend(url: &str) -> Backend {
    Backend::build(
        &serde_json::from_value(serde_json::json!({
            "type": "http", "id": "php", "url": url, "cache_s": 0,
            "headers": { "X-Key": "hdr-secret-2" }
        }))
        .unwrap(),
    )
}

/// Current-thread runtime: every task runs on this thread, so the thread-local subscriber
/// sees all events.
#[tokio::test]
async fn secrets_are_never_logged() {
    let logs = LogBuffer::new(100_000);
    let subscriber = tracing_subscriber::registry().with(logs.layer());
    let _guard = tracing::subscriber::set_default(subscriber);

    // Answers with the status in `status`.
    let status = Arc::new(AtomicU16::new(500));
    let answer = Arc::clone(&status);
    let app = axum::Router::new().fallback(move || {
        let answer = Arc::clone(&answer);
        async move { StatusCode::from_u16(answer.load(Ordering::SeqCst)).unwrap() }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let b = backend(&format!("http://{addr}/auth.php?key=url-secret-3"));
    let mut r = AccessRequest::new(
        StreamId::new("news"),
        OutputId::new("out"),
        AccessProtocol::HttpTs,
    );
    r.ip = Some("192.0.2.7".parse().unwrap());
    r.token = Some("tok-secret-1".into());
    r.query = vec![("token".into(), "tok-secret-1".into())];
    assert!(
        !b.decide(&r, &[]).await.allow,
        "500 follows on_error = deny"
    );
    status.store(200, Ordering::SeqCst);
    assert!(b.decide(&r, &[]).await.allow);
    let srt = AccessRequest::new(
        StreamId::new("news"),
        OutputId::new("srt"),
        AccessProtocol::Srt,
    )
    .with_srt_streamid(Some("#!::u=ann,s=sid-secret-4".into()));
    assert!(b.decide(&srt, &[]).await.allow);
    status.store(403, Ordering::SeqCst);
    assert!(!b.decide(&srt, &[]).await.allow);

    // Unreachable: the transport error must not carry the URL.
    let port = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let dead = backend(&format!("http://127.0.0.1:{port}/a?key=url-secret-3"));
    assert!(!dead.decide(&r, &[]).await.allow);

    let lines: Vec<String> = logs
        .tail(&LogFilter::default(), 100_000)
        .iter()
        .map(|l| serde_json::to_string(&**l).unwrap())
        .collect();
    assert!(
        lines.iter().any(|l| l.contains("access backend failed")),
        "the failures are logged"
    );
    for line in &lines {
        for secret in SECRETS {
            assert!(!line.contains(secret), "{secret} leaked: {line}");
        }
    }
}
