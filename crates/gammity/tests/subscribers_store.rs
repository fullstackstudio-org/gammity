//! The engine opens the subscriber store when `subscribers.enabled` is on, keeps it across
//! applies, and closes it (writing a snapshot) when it is switched off or on shutdown.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use gammity::engine::Engine;
use gammity_api::subscribers::NewSubscriber;
use gammity_config::{Config, model::Settings};
use gammity_core::TaskTracker;

fn config(enabled: bool) -> Config {
    let mut config = Config::default();
    config.subscribers.enabled = enabled;
    config
}

#[tokio::test]
async fn the_engine_opens_and_closes_the_store_with_the_switch() {
    let data = std::env::temp_dir().join(format!("gammity-engine-subs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let mut engine = Engine::new(&Settings::default(), TaskTracker::new());

    engine.apply_subscribers(&config(false), &data).await;
    assert!(engine.subscribers().get().is_none());
    assert!(!data.join("subscribers").exists());

    engine.apply_subscribers(&config(true), &data).await;
    let store = engine.subscribers().get().expect("store open");
    store
        .create(NewSubscriber::new("alice", "pw"))
        .await
        .unwrap();
    // A second apply keeps the same store.
    engine.apply_subscribers(&config(true), &data).await;
    assert_eq!(engine.subscribers().get().unwrap().len(), 1);

    engine.apply_subscribers(&config(false), &data).await;
    assert!(engine.subscribers().get().is_none());
    assert!(data.join("subscribers/snapshot.json").exists());

    engine.apply_subscribers(&config(true), &data).await;
    let store = engine.subscribers().get().unwrap();
    assert!(store.by_username("alice").is_some());
    store.create(NewSubscriber::new("bob", "pw")).await.unwrap();
    engine.shutdown().await;
    assert!(engine.subscribers().get().is_none());
    let log = std::fs::metadata(data.join("subscribers/log.jsonl")).unwrap();
    assert_eq!(log.len(), 0, "shutdown compacts");
    let _ = std::fs::remove_dir_all(&data);
}
