//! The engine applies the effective config (task 15L.5): a derived part (an output) added to
//! or removed from a running configured stream starts or stops only that output, the stream
//! and its input keep running; a derived stream is added and removed like a configured one;
//! the config file never changes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gammity::engine::Engine;
use gammity_config::{
    ConfigStore, DerivedPart, DerivedStream, Origin, Overlay, Part, StreamChange,
};
use gammity_core::{StreamId, TaskTracker};
use tokio::net::UdpSocket;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

/// Counts the TS packets arriving on a loopback port.
async fn receiver() -> (u16, Arc<AtomicU64>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let count = Arc::new(AtomicU64::new(0));
    let c = Arc::clone(&count);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok(n) = socket.recv(&mut buf).await {
            c.fetch_add((n / 188) as u64, Ordering::Relaxed);
        }
    });
    (port, count)
}

async fn grows(count: &AtomicU64, by: u64) -> bool {
    let start = count.load(Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if count.load(Ordering::Relaxed) >= start + by {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

fn starts(engine: &Engine, id: &str) -> u64 {
    engine
        .view()
        .stream(&StreamId::new(id))
        .map_or(0, |s| s.stats.starts.get())
}

fn origin() -> Origin {
    Origin::link("a test deriver", vec!["hq".into()], None)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_derived_output_comes_and_goes_without_restarting_the_stream() {
    let dir = std::env::temp_dir().join(format!("gammity-effective-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    let (main_port, main) = receiver().await;
    let (extra_port, extra) = receiver().await;
    let (derived_port, derived) = receiver().await;
    let text = format!(
        r#"{{ "version": 1, "streams": [
            {{ "id": "a", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
              "outputs": [{{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": {main_port} }}] }}
        ] }}"#,
        fixture("h264_aac_spts.ts")
    );
    std::fs::write(&path, &text).unwrap();
    let store = ConfigStore::open(&path).unwrap();
    let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
    engine.apply(store.effective()).await;
    assert!(grows(&main, 200).await, "the stream delivers");
    assert_eq!(starts(&engine, "a"), 1);

    // A derived output is added to the running stream.
    let output = serde_json::from_str(&format!(
        r#"{{ "type": "udp", "id": "derived", "address": "127.0.0.1", "port": {extra_port} }}"#
    ))
    .unwrap();
    assert!(store.set_overlay(Overlay {
        parts: vec![DerivedPart {
            stream: "a".into(),
            part: Part::Output(output),
            origin: origin(),
        }],
        ..Overlay::default()
    }));
    let diff = engine.apply(store.effective()).await;
    assert_eq!(diff.stream("a"), Some(StreamChange::ReconcileOutputs));
    assert!(grows(&extra, 200).await, "the derived output delivers");
    assert!(
        grows(&main, 200).await,
        "the configured output keeps delivering"
    );
    assert_eq!(
        starts(&engine, "a"),
        1,
        "neither the stream nor its input restarted"
    );

    // A derived stream is added next to it.
    let stream = serde_json::from_str(&format!(
        r#"{{ "id": "d", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
             "outputs": [{{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": {derived_port} }}] }}"#,
        fixture("mpeg2_mp2_spts.ts")
    ))
    .unwrap();
    let mut overlay = (*store.overlay()).clone();
    overlay.streams.push(DerivedStream {
        stream,
        origin: origin(),
    });
    assert!(store.set_overlay(overlay));
    let diff = engine.apply(store.effective()).await;
    let changed: Vec<_> = diff
        .changed_streams()
        .map(|s| (s.id.clone(), s.change))
        .collect();
    assert_eq!(changed, vec![("d".to_owned(), StreamChange::Add)]);
    assert!(grows(&derived, 200).await, "the derived stream delivers");
    assert_eq!(starts(&engine, "a"), 1);

    // Everything derived goes away: only that stops.
    assert!(store.set_overlay(Overlay::default()));
    let diff = engine.apply(store.effective()).await;
    assert_eq!(diff.stream("a"), Some(StreamChange::ReconcileOutputs));
    assert_eq!(diff.stream("d"), Some(StreamChange::Remove));
    assert!(grows(&main, 200).await);
    assert_eq!(starts(&engine, "a"), 1);
    assert!(engine.view().stream(&StreamId::new("d")).is_none());
    // The engine applied the file config itself again.
    assert!(Arc::ptr_eq(engine.applied(), &store.config()));

    // The config file never changed.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
