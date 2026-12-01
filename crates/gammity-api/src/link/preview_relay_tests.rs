#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::Ordering;

use gammity_output::PreviewRelay as RelayTrait;

use super::*;
use crate::dto::LinkPreviewBlock;
use crate::link::state::testing::{
    Fake, FakeConnector, changed, descriptor, hello, test_state_with,
};

fn jpeg(tag: u8) -> Vec<u8> {
    vec![0xFF, 0xD8, tag, tag, tag, 0xFF, 0xD9]
}

async fn settle() {
    for _ in 0..30 {
        tokio::task::yield_now().await;
    }
}

/// A relay over upstreams `hq` and `hq2` for the stream `ch1`; `hq` has a preview with
/// `interval_s` and the picture `jpeg(1)` with the tag `"a"`.
async fn rig(
    interval_s: u32,
    input_extra: &str,
) -> (Arc<PreviewRelay>, LinkState, Arc<FakeConnector>) {
    let (state, connector) = test_state_with("", input_extra);
    for id in ["hq", "hq2"] {
        connector.fake(id).script.lock().unwrap().hello = Some(hello(1, 0));
    }
    give_preview(&connector.fake("hq"), "ch1", interval_s);
    connector.fake("hq").script.lock().unwrap().preview = Some(("\"a\"".into(), jpeg(1)));
    settle().await;
    let relay = Arc::new(PreviewRelay::new(state.clone(), state.inner_store()));
    (relay, state, connector)
}

fn give_preview(fake: &Fake, stream: &str, interval_s: u32) {
    let mut d = descriptor(stream, 1, true, &[]);
    d.preview = Some(LinkPreviewBlock {
        interval_s,
        width: 320,
        path: format!("/link/v1/streams/{stream}/preview.jpg"),
    });
    fake.script
        .lock()
        .unwrap()
        .descriptors
        .insert(stream.to_owned(), d);
}

fn calls(connector: &FakeConnector, upstream: &str) -> usize {
    connector
        .fake(upstream)
        .preview_calls
        .load(Ordering::Relaxed)
}

fn image(answer: RelayAnswer) -> (Arc<PreviewImage>, bool) {
    match answer {
        RelayAnswer::Image { image, stale } => (image, stale),
        other => panic!("expected a picture, got {other:?}"),
    }
}

fn ch1() -> StreamId {
    StreamId::new("ch1")
}

#[tokio::test(start_paused = true)]
async fn a_picture_is_cached_for_the_interval_and_then_revalidated() {
    let (relay, _state, connector) = rig(10, "").await;
    let (first, stale) = image(relay.fetch(&ch1()).await);
    assert!(!stale);
    assert!(is_jpeg(&first.bytes));
    assert_eq!(calls(&connector, "hq"), 1);

    // Within the interval nothing is asked, and it is the same picture.
    tokio::time::advance(Duration::from_secs(9)).await;
    let (again, _) = image(relay.fetch(&ch1()).await);
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(calls(&connector, "hq"), 1);

    // After it one conditional request; the upstream says 304: the picture is current
    // again and is still the same.
    tokio::time::advance(Duration::from_secs(2)).await;
    let (revalidated, stale) = image(relay.fetch(&ch1()).await);
    assert!(!stale);
    assert!(Arc::ptr_eq(&first, &revalidated));
    assert_eq!(calls(&connector, "hq"), 2);
    assert_eq!(
        connector.fake("hq").preview_tags.lock().unwrap()[1],
        ("ch1".to_owned(), Some("\"a\"".to_owned())),
        "the second request is conditional"
    );
    // ...and that held for another interval.
    tokio::time::advance(Duration::from_secs(9)).await;
    let _ = image(relay.fetch(&ch1()).await);
    assert_eq!(calls(&connector, "hq"), 2);
}

#[tokio::test(start_paused = true)]
async fn a_new_picture_replaces_the_old_one() {
    let (relay, _state, connector) = rig(10, "").await;
    let (first, _) = image(relay.fetch(&ch1()).await);
    connector.fake("hq").script.lock().unwrap().preview = Some(("\"b\"".into(), jpeg(2)));
    tokio::time::advance(Duration::from_secs(11)).await;
    let (second, _) = image(relay.fetch(&ch1()).await);
    assert_ne!(first.etag, second.etag);
    assert_eq!(second.bytes.as_ref(), jpeg(2).as_slice());
}

#[tokio::test(start_paused = true)]
async fn the_cache_time_is_at_least_two_seconds() {
    let (relay, _state, connector) = rig(1, "").await;
    let _ = image(relay.fetch(&ch1()).await);
    tokio::time::advance(Duration::from_millis(1500)).await;
    let _ = image(relay.fetch(&ch1()).await);
    assert_eq!(
        calls(&connector, "hq"),
        1,
        "an interval of 1 s still caches 2 s"
    );
    tokio::time::advance(Duration::from_millis(600)).await;
    let _ = image(relay.fetch(&ch1()).await);
    assert_eq!(calls(&connector, "hq"), 2);
}

#[tokio::test(start_paused = true)]
async fn fifty_concurrent_requests_cost_one_fetch() {
    let (relay, _state, connector) = rig(10, "").await;
    connector.fake("hq").script.lock().unwrap().preview_delay = Duration::from_millis(300);
    let tasks: Vec<_> = (0..50)
        .map(|_| {
            let relay = Arc::clone(&relay);
            tokio::spawn(async move { relay.fetch(&ch1()).await })
        })
        .collect();
    let mut pictures = Vec::new();
    for t in tasks {
        pictures.push(image(t.await.unwrap()).0);
    }
    assert_eq!(calls(&connector, "hq"), 1, "one flight for everybody");
    assert!(pictures.iter().all(|p| Arc::ptr_eq(p, &pictures[0])));
}

#[tokio::test(start_paused = true)]
async fn a_failing_upstream_is_not_hammered_and_the_picture_goes_stale_then_unavailable() {
    let (relay, _state, connector) = rig(10, "").await;
    let (first, _) = image(relay.fetch(&ch1()).await);
    {
        let hq = connector.fake("hq");
        let mut s = hq.script.lock().unwrap();
        s.preview_error = Some(FetchError::Unreachable("connection refused".into()));
        s.preview_delay = Duration::from_millis(200);
    }
    tokio::time::advance(Duration::from_secs(11)).await;
    // 20 viewers at once while the upstream fails: one attempt, all get the old picture.
    let tasks: Vec<_> = (0..20)
        .map(|_| {
            let relay = Arc::clone(&relay);
            tokio::spawn(async move { relay.fetch(&ch1()).await })
        })
        .collect();
    for t in tasks {
        let (shown, stale) = image(t.await.unwrap());
        assert!(stale, "marked stale");
        assert!(Arc::ptr_eq(&first, &shown));
    }
    assert_eq!(calls(&connector, "hq"), 2, "the failure is asked once");
    // Still inside 5 intervals (50 s) of the last time the picture was current.
    tokio::time::advance(Duration::from_secs(30)).await;
    let (_, stale) = image(relay.fetch(&ch1()).await);
    assert!(stale);
    // After them the answer is "unavailable", with the reason.
    tokio::time::advance(Duration::from_secs(10)).await;
    match relay.fetch(&ch1()).await {
        RelayAnswer::Unavailable(why) => assert!(why.contains("connection refused"), "{why}"),
        other => panic!("expected unavailable, got {other:?}"),
    }
    // The upstream is back: the next request has a picture again.
    {
        let hq = connector.fake("hq");
        let mut s = hq.script.lock().unwrap();
        s.preview_error = None;
        s.preview_delay = Duration::ZERO;
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    let (_, stale) = image(relay.fetch(&ch1()).await);
    assert!(!stale);
}

#[tokio::test(start_paused = true)]
async fn a_body_that_is_not_a_jpeg_is_refused_and_never_cached() {
    let (relay, _state, connector) = rig(10, "").await;
    connector.fake("hq").script.lock().unwrap().preview =
        Some(("\"x\"".into(), b"<html>not a picture</html>".to_vec()));
    match relay.fetch(&ch1()).await {
        RelayAnswer::Unavailable(why) => assert!(why.contains("not a JPEG"), "{why}"),
        other => panic!("expected unavailable, got {other:?}"),
    }
    // A truncated JPEG (no end marker) is not one either.
    connector.fake("hq").script.lock().unwrap().preview =
        Some(("\"y\"".into(), vec![0xFF, 0xD8, 1, 2, 3, 4]));
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(matches!(
        relay.fetch(&ch1()).await,
        RelayAnswer::Unavailable(_)
    ));
    // A real one is taken as soon as the upstream sends it.
    connector.fake("hq").script.lock().unwrap().preview = Some(("\"a\"".into(), jpeg(1)));
    tokio::time::advance(Duration::from_secs(2)).await;
    let (good, _) = image(relay.fetch(&ch1()).await);
    // A later bad body does not replace it: the good one is served (stale).
    connector.fake("hq").script.lock().unwrap().preview =
        Some(("\"z\"".into(), b"garbage".to_vec()));
    tokio::time::advance(Duration::from_secs(11)).await;
    let (kept, stale) = image(relay.fetch(&ch1()).await);
    assert!(stale);
    assert!(Arc::ptr_eq(&good, &kept));
}

#[tokio::test(start_paused = true)]
async fn a_picture_over_the_limit_is_refused() {
    let (relay, _state, connector) = rig(10, "").await;
    let mut big = jpeg(1);
    big.splice(2..2, vec![7u8; PREVIEW_LIMIT]);
    connector.fake("hq").script.lock().unwrap().preview = Some(("\"big\"".into(), big));
    assert!(matches!(
        relay.fetch(&ch1()).await,
        RelayAnswer::Unavailable(_)
    ));
}

#[tokio::test(start_paused = true)]
async fn an_upstream_without_a_preview_answers_disabled_and_drops_the_picture() {
    let (relay, _state, connector) = rig(10, "").await;
    let _ = image(relay.fetch(&ch1()).await);
    // The upstream refuses the picture (its preview output is gone, the descriptor has
    // not caught up yet): disabled at once, and not served from the cache any more.
    connector.fake("hq").script.lock().unwrap().preview = None;
    tokio::time::advance(Duration::from_secs(11)).await;
    assert!(matches!(relay.fetch(&ch1()).await, RelayAnswer::Disabled));
    assert!(matches!(relay.fetch(&ch1()).await, RelayAnswer::Disabled));

    // The descriptor loses its `preview` block: disabled without any request.
    let before = calls(&connector, "hq");
    {
        let hq = connector.fake("hq");
        let mut s = hq.script.lock().unwrap();
        s.descriptors
            .insert("ch1".into(), descriptor("ch1", 2, true, &[]));
        s.watches.push_back(Ok(changed(9, &[("ch1", Some(2))])));
    }
    tokio::time::advance(Duration::from_secs(26)).await;
    settle().await;
    assert!(matches!(relay.fetch(&ch1()).await, RelayAnswer::Disabled));
    assert_eq!(calls(&connector, "hq"), before);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_known_yet_is_unavailable_and_asks_nobody() {
    let (state, connector) = test_state_with("", "");
    settle().await;
    let relay = PreviewRelay::new(state.clone(), state.inner_store());
    match relay.fetch(&ch1()).await {
        RelayAnswer::Unavailable(why) => assert!(why.contains("told"), "{why}"),
        other => panic!("expected unavailable, got {other:?}"),
    }
    match relay.fetch(&StreamId::new("nope")).await {
        RelayAnswer::Unavailable(why) => assert!(why.contains("not configured"), "{why}"),
        other => panic!("expected unavailable, got {other:?}"),
    }
    assert_eq!(calls(&connector, "hq") + calls(&connector, "hq2"), 0);
    assert!(relay.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_active_upstream_is_asked_before_the_first_one_with_a_picture() {
    let (state, connector) = test_state_with("", "");
    for id in ["hq", "hq2"] {
        connector.fake(id).script.lock().unwrap().hello = Some(hello(1, 0));
        give_preview(&connector.fake(id), "ch1", 10);
    }
    connector.fake("hq").script.lock().unwrap().preview = Some(("\"a\"".into(), jpeg(1)));
    connector.fake("hq2").script.lock().unwrap().preview = Some(("\"h2\"".into(), jpeg(9)));
    settle().await;
    let relay = Arc::new(PreviewRelay::new(state.clone(), state.inner_store()));
    // No input pulls yet: the first upstream with a picture, `hq`.
    let (shown, _) = image(relay.fetch(&ch1()).await);
    assert_eq!(shown.bytes.as_ref(), jpeg(1).as_slice());
    assert_eq!(calls(&connector, "hq2"), 0);

    // The input fails over to `hq2`: from now on its picture is the one shown.
    let stats = state.input_stats(
        "ch1",
        "g",
        "ch1",
        &["hq".to_owned(), "hq2".to_owned()],
        &["hq".to_owned(), "hq2".to_owned()],
        None,
    );
    stats.set_provider("hq2", None);
    tokio::time::advance(Duration::from_secs(11)).await;
    let (shown, _) = image(relay.fetch(&ch1()).await);
    assert_eq!(shown.bytes.as_ref(), jpeg(9).as_slice());
    assert_eq!(calls(&connector, "hq2"), 1);
    // The pictures of the two upstreams are kept apart.
    assert_eq!(relay.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_stream_id_at_the_upstream_is_the_one_asked_for() {
    let (state, connector) = test_state_with("", r#", "stream": "news""#);
    for id in ["hq", "hq2"] {
        connector.fake(id).script.lock().unwrap().hello = Some(hello(1, 0));
    }
    give_preview(&connector.fake("hq"), "news", 10);
    connector.fake("hq").script.lock().unwrap().preview = Some(("\"n\"".into(), jpeg(5)));
    settle().await;
    let relay = PreviewRelay::new(state.clone(), state.inner_store());
    let _ = image(relay.fetch(&ch1()).await);
    assert_eq!(
        connector.fake("hq").preview_tags.lock().unwrap()[0].0,
        "news"
    );
}
