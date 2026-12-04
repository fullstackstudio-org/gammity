//! Tests of the HTTP-TS push output against a fake origin: nothing here talks to a real
//! server.

use std::time::Instant;

use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{StreamBusTx, TsChunk};
use gammity_segment::testing::{Synth, chunks};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::push::fake_origin::FakeOrigin;

#[allow(clippy::needless_pass_by_value)]
fn cfg(v: serde_json::Value) -> HttpPushOutput {
    let mut base = serde_json::json!({ "id": "push", "reconnect_s": 1, "timeout_s": 2 });
    for (k, val) in v.as_object().into_iter().flatten() {
        base[k] = val.clone();
    }
    serde_json::from_value(base).unwrap()
}

struct Running {
    bus: StreamBusTx,
    play: PlayRegistry,
    stats: Arc<PushStats>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
}

impl Running {
    async fn start(output: serde_json::Value) -> Self {
        Self::start_gated(output, gammity_core::gate::SendGate::open()).await
    }

    async fn start_gated(output: serde_json::Value, gate: gammity_core::gate::SendGate) -> Self {
        let play = PlayRegistry::default();
        let factory = HttpPushFactory::new("s1", &cfg(output), &play).unwrap();
        let stats = factory.stats();
        let bus = StreamBusTx::new(1 << 16);
        let cancel = CancellationToken::new();
        let (status_tx, status) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new("s1"),
            output_id: OutputId::new("push"),
            bus: bus.subscribe(),
            status: status_tx,
            cancel: cancel.clone(),
            stats: Arc::new(OutputStats::default()),
            gate,
        };
        let task: JoinHandle<_> = tokio::spawn(factory.create().unwrap().run(ctx));
        Self {
            bus,
            play,
            stats,
            cancel,
            task,
            status,
        }
    }

    async fn send(&self, data: &[u8]) {
        for (i, c) in chunks(data).into_iter().enumerate() {
            self.bus.send(TsChunk::new_unchecked(c, Instant::now()));
            if i % 64 == 63 {
                tokio::task::yield_now().await;
            }
        }
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

fn ts(frames: usize) -> Vec<u8> {
    Synth::video(25, 25).frames(frames)
}

#[tokio::test]
async fn streams_the_ts_as_one_chunked_request() {
    let origin = FakeOrigin::start().await;
    let out = Running::start(serde_json::json!({
        "url": format!("{}/ingest/tv1?key=k", origin.url()),
        "headers": { "X-Source": "gammity" },
        "auth": { "type": "bearer", "token": "tok" },
    }))
    .await;
    let data = ts(50);
    out.send(&data).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            origin
                .seen()
                .first()
                .is_some_and(|s| s.body.len() >= data.len())
        })
        .await,
        "{:?}",
        origin.seen().first().map(|s| s.body.len())
    );
    let seen = origin.seen();
    assert_eq!(seen.len(), 1, "one long request");
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].target, "/ingest/tv1?key=k");
    assert_eq!(seen[0].header("content-type"), Some("video/mp2t"));
    assert_eq!(seen[0].header("authorization"), Some("Bearer tok"));
    assert_eq!(seen[0].header("x-source"), Some("gammity"));
    assert!(
        seen[0]
            .header("transfer-encoding")
            .is_some_and(|v| v.contains("chunked"))
    );
    assert_eq!(seen[0].body, data, "the stream arrives unchanged");
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    // The status shows in the registry: bytes and a last success.
    assert!(
        wait_until(Duration::from_secs(5), || {
            out.play
                .pushes()
                .status("s1", "push")
                .is_some_and(|s| s.bytes >= data.len() as u64 && s.last_success_ms.is_some())
        })
        .await
    );
    let play = out.play.clone();
    out.stop().await;
    assert!(play.pushes().status("s1", "push").is_none());
}

#[tokio::test]
async fn put_method_is_used_when_configured() {
    let origin = FakeOrigin::start().await;
    let out = Running::start(serde_json::json!({
        "url": format!("{}/in", origin.url()), "method": "PUT",
    }))
    .await;
    out.send(&ts(10)).await;
    assert!(wait_until(Duration::from_secs(5), || !origin.seen().is_empty()).await);
    assert_eq!(origin.seen()[0].method, "PUT");
    out.stop().await;
}

#[tokio::test]
async fn reconnects_after_the_connection_is_lost() {
    let origin = FakeOrigin::start().await;
    origin.cut_after(4_000);
    let out = Running::start(serde_json::json!({ "url": format!("{}/in", origin.url()) })).await;
    let mut synth = Synth::video(25, 25);
    // The first connection is cut after 4000 bytes.
    out.send(&synth.frames(30)).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            out.stats.snapshot().failed >= 1
        })
        .await
    );
    assert!(out.stats.snapshot().last_error.is_some());
    // The server accepts again: the output makes a new request (reconnect_s = 1) and sends
    // what the stream carries from then on.
    origin.cut_after(0);
    for _ in 0..20 {
        out.send(&synth.frames(10)).await;
        if origin.seen().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(origin.seen().len() >= 2, "{}", origin.seen().len());
    assert!(
        wait_until(Duration::from_secs(5), || {
            origin.seen()[1].body.len() > 1000
        })
        .await
    );
    // Both requests carry whole TS packets from a sync byte.
    assert_eq!(origin.seen()[1].body[0], 0x47);
    out.stop().await;
}

#[tokio::test]
async fn an_unreachable_server_shows_as_failed_without_the_credentials() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let out = Running::start(serde_json::json!({
        "url": format!("http://127.0.0.1:{port}/in?secret=SECRETQUERY"),
        "headers": { "X-Token": "SECRETHEADER" },
        "auth": { "type": "basic", "username": "u", "password": "SECRETPASSWORD" },
    }))
    .await;
    let mut status = out.status.clone();
    let reason = loop {
        status.changed().await.unwrap();
        let current = status.borrow().clone();
        if let OutputStatus::Failed { reason } = current {
            break reason;
        }
    };
    for secret in ["SECRETQUERY", "SECRETHEADER", "SECRETPASSWORD"] {
        assert!(!reason.contains(secret), "{reason}");
    }
    assert!(out.stats.snapshot().failed >= 1);
    out.stop().await;
}

static GATE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

fn gate_now() -> u64 {
    GATE_NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// Task 15.7: with its gate closed the output does not connect at all; it connects and sends
/// once the gate opens; when the deadline passes nothing more leaves and the upload ends.
#[tokio::test]
async fn a_closed_gate_neither_connects_nor_sends() {
    let origin = FakeOrigin::start().await;
    let gates = gammity_core::gate::Gates::new(gate_now);
    let cell = gates.cell("s1/push");
    let out = Running::start_gated(
        serde_json::json!({ "url": format!("{}/in", origin.url()) }),
        gates.gate("s1/push"),
    )
    .await;
    out.send(&ts(20)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(origin.seen().is_empty(), "no connection while closed");
    assert_eq!(*out.status.borrow(), OutputStatus::Idle);
    cell.set_until(gate_now() + 60_000);
    let data = ts(20);
    assert!(
        wait_until(Duration::from_secs(5), || *out.status.borrow()
            == OutputStatus::Running)
        .await
    );
    out.send(&data).await;
    assert!(
        wait_until(Duration::from_secs(5), || {
            origin
                .seen()
                .first()
                .is_some_and(|s| s.body.len() >= data.len())
        })
        .await
    );
    GATE_NOW.fetch_add(120_000, std::sync::atomic::Ordering::SeqCst);
    // Within the stop budget the upload is ended and the output waits for the gate again.
    assert!(
        wait_until(Duration::from_secs(2), || *out.status.borrow()
            == OutputStatus::Idle)
        .await,
        "{:?}",
        *out.status.borrow()
    );
    let before: usize = origin.seen().iter().map(|s| s.body.len()).sum();
    out.send(&ts(20)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let after: usize = origin.seen().iter().map(|s| s.body.len()).sum();
    assert_eq!(before, after, "nothing leaves after the deadline");
    assert_eq!(origin.seen().len(), 1, "no new connection");
    out.stop().await;
}

#[test]
fn a_refreshed_answer_that_expired_is_not_used() {
    use gammity_core::{AddressGuard, OutputResolveOutcome, ResolvedPushTarget, TargetOrigin};
    let now = Instant::now();
    let answer = |valid_until: Option<Instant>| {
        OutputResolveOutcome::Resolved(Arc::new(ResolvedPushTarget {
            url: Some("https://ingest.example.net/x.ts".into()),
            key: None,
            streamid: None,
            passphrase: None,
            headers: Vec::new(),
            auth: None,
            valid_until,
            origin: TargetOrigin::Fresh,
            guard: AddressGuard::any(),
            same_host: true,
        }))
    };
    let later = now + std::time::Duration::from_secs(60);
    assert!(still_valid(&answer(Some(later)), now));
    // Expired during a long connection: the next connect asks the hook again.
    assert!(!still_valid(&answer(Some(now)), now));
    assert!(!still_valid(&answer(Some(now)), later));
    // No lifetime: asked again at every connect.
    assert!(!still_valid(&answer(None), now));
    assert!(still_valid(&OutputResolveOutcome::Configured, now));
}
