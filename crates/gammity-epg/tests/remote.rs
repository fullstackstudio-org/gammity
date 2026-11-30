//! A source with `link` set is loaded through the hook of the application: the same parser,
//! limits and demand filter as a download, conditional fetches, and failures that keep the
//! data.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use gammity_epg::xmltv::Limits;
use gammity_epg::{
    EpgManager, EpgStore, RemoteAnswer, RemoteBody, RemoteDocument, RemoteFetch, RemoteFetchers,
    SourceState,
};
use serde_json::json;
use support::{config, now, small_guide, wait_for};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// The state of the fake upstream.
#[derive(Debug, Default)]
struct Script {
    /// The document and its tag; `None` answers with an error.
    document: Option<(String, Vec<u8>)>,
    /// The `etag` argument of every fetch.
    asked: Vec<Option<String>>,
}

#[derive(Debug, Default)]
struct Fake {
    script: Mutex<Script>,
    fetches: AtomicUsize,
}

struct Chunks(std::vec::IntoIter<Bytes>);

#[async_trait]
impl RemoteBody for Chunks {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, String> {
        Ok(self.0.next())
    }
}

#[async_trait]
impl RemoteFetch for Fake {
    async fn fetch(&self, etag: Option<&str>) -> Result<RemoteAnswer, String> {
        self.fetches.fetch_add(1, Ordering::Relaxed);
        let mut script = self.script.lock().unwrap();
        script.asked.push(etag.map(str::to_owned));
        let Some((tag, bytes)) = &script.document else {
            return Err("the upstream is down".to_owned());
        };
        if etag == Some(tag.as_str()) {
            return Ok(RemoteAnswer::NotModified);
        }
        // Small chunks, as a network would deliver them.
        let chunks: Vec<Bytes> = bytes.chunks(7).map(Bytes::copy_from_slice).collect();
        Ok(RemoteAnswer::Document(RemoteDocument {
            etag: Some(tag.clone()),
            length: Some(bytes.len() as u64),
            body: Box::new(Chunks(chunks.into_iter())),
        }))
    }
}

#[derive(Debug)]
struct Fetchers(Arc<Fake>);

impl RemoteFetchers for Fetchers {
    fn fetcher(&self, upstream: &str) -> Option<Arc<dyn RemoteFetch>> {
        (upstream == "hq").then(|| Arc::clone(&self.0) as Arc<dyn RemoteFetch>)
    }
}

fn gz(text: &str) -> Vec<u8> {
    let mut e = GzEncoder::new(Vec::new(), Compression::fast());
    e.write_all(text.as_bytes()).unwrap();
    e.finish().unwrap()
}

fn manager(limits: Limits) -> (EpgManager, EpgStore, CancellationToken, Arc<Fake>) {
    let store = EpgStore::new();
    let cancel = CancellationToken::new();
    let manager =
        EpgManager::with_limits(store.clone(), TaskTracker::new(), cancel.clone(), limits);
    let fake = Arc::new(Fake::default());
    manager.set_fetchers(Arc::new(Fetchers(Arc::clone(&fake))));
    (manager, store, cancel, fake)
}

fn linked() -> gammity_config::Config {
    config(
        json!([{ "id": "_link_hq", "url": "https://hq.example.net/link/v1/epg.xml.gz?token=x", "link": "hq" }]),
        Some(("_link_hq", "a")),
    )
}

#[tokio::test]
async fn the_document_comes_through_the_hook_and_the_demand_filter_applies() {
    let (manager, store, cancel, fake) = manager(Limits::default());
    fake.script.lock().unwrap().document = Some(("\"e1\"".into(), gz(&small_guide())));
    manager.apply(&linked());
    let status = wait_for(&store, "_link_hq", "the first load", |s| s.loads == 1).await;
    assert_eq!(status.state, SourceState::Ok);
    // What is shown of the location: the url without its query.
    assert_eq!(
        status.info.location,
        "https://hq.example.net/link/v1/epg.xml.gz"
    );
    // Both channels are declared; only the one a stream uses keeps its programmes.
    assert_eq!(status.channels, 2);
    assert_eq!(status.events, 2);
    let nn = store.now_next("_link_hq", "a", now()).unwrap();
    assert_eq!(nn.now.unwrap().primary_title(), Some("News"));

    // A refresh asks with the tag and an unchanged document is not parsed again.
    assert!(manager.refresh("_link_hq"));
    let status = wait_for(&store, "_link_hq", "the check", |s| {
        !s.refreshing && fake.fetches.load(Ordering::Relaxed) == 2
    })
    .await;
    assert_eq!(status.loads, 1);
    assert_eq!(
        fake.script.lock().unwrap().asked,
        vec![None, Some("\"e1\"".to_owned())]
    );

    // A new document is loaded.
    let changed = small_guide().replace("News", "Weather");
    fake.script.lock().unwrap().document = Some(("\"e2\"".into(), gz(&changed)));
    assert!(manager.refresh("_link_hq"));
    wait_for(&store, "_link_hq", "the second load", |s| s.loads == 2).await;
    let nn = store.now_next("_link_hq", "a", now()).unwrap();
    assert_eq!(nn.now.unwrap().primary_title(), Some("Weather"));
    cancel.cancel();
}

#[tokio::test]
async fn a_failing_upstream_keeps_the_data_and_says_why() {
    let (manager, store, cancel, fake) = manager(Limits::default());
    fake.script.lock().unwrap().document = Some(("\"e1\"".into(), gz(&small_guide())));
    manager.apply(&linked());
    wait_for(&store, "_link_hq", "the first load", |s| s.loads == 1).await;
    fake.script.lock().unwrap().document = None;
    assert!(manager.refresh("_link_hq"));
    let status = wait_for(&store, "_link_hq", "the failure", |s| {
        s.last_error.is_some()
    })
    .await;
    assert_eq!(status.state, SourceState::Error);
    assert!(
        status
            .last_error
            .as_deref()
            .unwrap()
            .contains("the upstream is down"),
        "{status:?}"
    );
    // The earlier data is still there.
    assert!(
        store
            .now_next("_link_hq", "a", now())
            .unwrap()
            .now
            .is_some()
    );
    cancel.cancel();
}

#[tokio::test]
async fn the_size_limits_of_a_download_apply() {
    // A document larger than the limit is refused, from the length the answer states.
    let limits = Limits {
        max_download_bytes: 64,
        ..Limits::default()
    };
    let (manager, store, cancel, fake) = manager(limits);
    fake.script.lock().unwrap().document = Some(("\"e1\"".into(), gz(&small_guide())));
    manager.apply(&linked());
    let status = wait_for(&store, "_link_hq", "the refusal", |s| {
        s.last_error.is_some()
    })
    .await;
    assert!(
        status
            .last_error
            .as_deref()
            .unwrap()
            .contains("larger than"),
        "{status:?}"
    );
    assert_eq!(status.loads, 0);
    cancel.cancel();
}

#[tokio::test]
async fn a_source_without_a_hook_says_so() {
    let store = EpgStore::new();
    let cancel = CancellationToken::new();
    let manager = EpgManager::new(store.clone(), TaskTracker::new(), cancel.clone());
    manager.apply(&linked());
    let status = store.source("_link_hq").unwrap();
    assert_eq!(status.state, SourceState::Error);
    assert!(
        status
            .last_error
            .as_deref()
            .unwrap()
            .contains("gammity upstream"),
        "{status:?}"
    );
    cancel.cancel();
}
