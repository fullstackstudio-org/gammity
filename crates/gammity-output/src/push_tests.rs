//! Tests of HTTP push: the uploader against a fake origin (headers, authentication, retries,
//! redirects), the queue, the planner (ordering, deletion), and HLS and DASH outputs pushing
//! to a fake origin. Nothing here talks to a real server.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputFactory, OutputId, OutputStatus, StreamBusTx, StreamId, TsChunk,
};
use gammity_segment::testing::{Synth, chunks};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::fake_origin::{FakeOrigin, Reply, Seen};
use super::*;
use crate::{DashFactory, HlsFactory, PlayRegistry};

fn push_cfg(v: serde_json::Value) -> PushConfig {
    let p: HttpPush = serde_json::from_value(v).unwrap();
    PushConfig::from_push(&p).unwrap()
}

fn put(path: &str, body: &[u8]) -> Job {
    Job {
        path: path.to_owned(),
        kind: JobKind::Put {
            content_type: "video/mp2t",
            parts: vec![Bytes::copy_from_slice(body)],
        },
        playlist: false,
        queued: Instant::now(),
    }
}

async fn run_job(cfg: &PushConfig, job: &Job) -> (Result<(), String>, Arc<PushStats>) {
    let uploader = Uploader::new(cfg).unwrap();
    let stats = Arc::new(PushStats::default());
    let result = uploader
        .run(job, &CancellationToken::new(), &stats)
        .await
        .map_err(|e| e.message);
    (result, stats)
}

// ----------------------------------------------------------------------------------------
// The uploader

#[tokio::test]
async fn put_sends_body_content_type_and_headers() {
    let origin = FakeOrigin::start().await;
    let cfg = push_cfg(serde_json::json!({
        "url": format!("{}/live/tv1", origin.url()),
        "headers": { "X-Api-Key": "k1" },
    }));
    let (result, _) = run_job(&cfg, &put("seg/1.ts", b"abc")).await;
    result.unwrap();
    let seen = origin.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "PUT");
    assert_eq!(seen[0].path(), "/live/tv1/seg/1.ts");
    assert_eq!(seen[0].body, b"abc");
    assert_eq!(seen[0].header("content-type"), Some("video/mp2t"));
    assert_eq!(seen[0].header("x-api-key"), Some("k1"));
    assert_eq!(seen[0].header("user-agent"), Some(gammity_core::USER_AGENT));
}

#[tokio::test]
async fn method_post_and_query_is_kept() {
    let origin = FakeOrigin::start().await;
    let cfg = push_cfg(serde_json::json!({
        "url": format!("{}/in/?key=abc", origin.url()),
        "method": "POST",
    }));
    let (result, _) = run_job(&cfg, &put("index.m3u8", b"#EXTM3U")).await;
    result.unwrap();
    let seen = origin.seen();
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].target, "/in/index.m3u8?key=abc");
}

#[tokio::test]
async fn basic_and_bearer_authentication() {
    let origin = FakeOrigin::start().await;
    let basic = push_cfg(serde_json::json!({
        "url": origin.url(),
        "auth": { "type": "basic", "username": "u", "password": "p" },
    }));
    run_job(&basic, &put("a.ts", b"x")).await.0.unwrap();
    let bearer = push_cfg(serde_json::json!({
        "url": origin.url(),
        "auth": { "type": "bearer", "token": "tok" },
    }));
    run_job(&bearer, &put("a.ts", b"x")).await.0.unwrap();
    let seen = origin.seen();
    // base64("u:p")
    assert_eq!(seen[0].header("authorization"), Some("Basic dTpw"));
    assert_eq!(seen[1].header("authorization"), Some("Bearer tok"));
}

#[tokio::test]
async fn authentication_from_the_environment() {
    // SAFETY-free: a variable of its own that no other test reads.
    let origin = FakeOrigin::start().await;
    let cfg = push_cfg(serde_json::json!({
        "url": origin.url(),
        "auth": { "type": "bearer", "token": "${env:GAMMITY_PUSH_TEST_UNSET_TOKEN}" },
    }));
    let err = Uploader::new(&cfg).unwrap_err();
    assert!(err.contains("GAMMITY_PUSH_TEST_UNSET_TOKEN"), "{err}");
}

#[tokio::test]
async fn sigv4_signs_the_payload() {
    let origin = FakeOrigin::start().await;
    let cfg = push_cfg(serde_json::json!({
        "url": format!("{}/bucket/live", origin.url()),
        "headers": { "x-amz-acl": "public-read" },
        "auth": {
            "type": "sigv4", "region": "eu-west-1",
            "access_key": "AKIDEXAMPLE", "secret_key": "SECRETEXAMPLEKEY",
        },
    }));
    run_job(&cfg, &put("1.ts", b"hello")).await.0.unwrap();
    let seen = origin.seen();
    let hash = sigv4::sha256_hex([&b"hello"[..]]);
    assert_eq!(seen[0].header("x-amz-content-sha256"), Some(hash.as_str()));
    assert_eq!(seen[0].header("x-amz-acl"), Some("public-read"));
    let date = seen[0].header("x-amz-date").unwrap();
    assert_eq!(date.len(), 16);
    let auth = seen[0].header("authorization").unwrap();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"),
        "{auth}"
    );
    assert!(auth.contains("/eu-west-1/s3/aws4_request"), "{auth}");
    // The configured x-amz header is signed with the rest.
    assert!(
        auth.contains("SignedHeaders=content-type;host;x-amz-acl;x-amz-content-sha256;x-amz-date"),
        "{auth}"
    );
    assert!(!auth.contains("SECRETEXAMPLEKEY"));
}

#[tokio::test]
async fn retries_server_errors_and_stops_at_client_errors() {
    let origin = FakeOrigin::with_script(|seen, _| match seen.path() {
        "/flaky.ts" => {
            // Two failures, then the third attempt works (counted by the number of requests
            // for this path so far).
            Reply::status(503)
        }
        "/missing.ts" => Reply::status(404),
        _ => Reply::status(200),
    })
    .await;
    let cfg = push_cfg(serde_json::json!({ "url": origin.url(), "retries": 2 }));

    // Always failing: 1 attempt + 2 retries.
    let (result, stats) = run_job(&cfg, &put("flaky.ts", b"x")).await;
    let err = result.unwrap_err();
    assert!(err.contains("503"), "{err}");
    assert_eq!(origin.calls().len(), 3);
    assert_eq!(stats.snapshot().retried, 2);

    // 404 is final.
    let before = origin.calls().len();
    let (result, stats) = run_job(&cfg, &put("missing.ts", b"x")).await;
    assert!(result.unwrap_err().contains("404"));
    assert_eq!(origin.calls().len(), before + 1);
    assert_eq!(stats.snapshot().retried, 0);

    // The second attempt works.
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    origin.set_script(move |_, _| {
        let n = attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Reply::status(if n == 0 { 500 } else { 200 })
    });
    let (result, stats) = run_job(&cfg, &put("again.ts", b"x")).await;
    result.unwrap();
    assert_eq!(stats.snapshot().retried, 1);
}

#[tokio::test]
async fn connection_errors_are_retried_and_do_not_show_the_url_query() {
    // A port nobody listens on.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let cfg = push_cfg(serde_json::json!({
        "url": format!("http://127.0.0.1:{port}/x?sig=SECRETQUERY"),
        "retries": 1,
        "headers": { "X-Token": "SECRETHEADER" },
        "auth": { "type": "bearer", "token": "SECRETBEARER" },
    }));
    let (result, stats) = run_job(&cfg, &put("a.ts", b"x")).await;
    let err = result.unwrap_err();
    for secret in ["SECRETQUERY", "SECRETHEADER", "SECRETBEARER"] {
        assert!(!err.contains(secret), "{err}");
    }
    assert_eq!(stats.snapshot().retried, 1);
    let uploader = Uploader::new(&cfg).unwrap();
    let shown = format!("{uploader:?} {cfg:?}");
    for secret in ["SECRETQUERY", "SECRETHEADER", "SECRETBEARER"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}

#[tokio::test]
async fn redirects_stay_on_the_same_host() {
    let target = FakeOrigin::start().await;
    let other_host = target.url().replace("127.0.0.1", "localhost");
    let origin = FakeOrigin::with_script(move |seen, _| match seen.path() {
        "/old.ts" => Reply {
            location: Some("/new.ts".to_owned()),
            ..Reply::status(307)
        },
        "/away.ts" => Reply {
            location: Some(format!("{other_host}/away.ts")),
            ..Reply::status(307)
        },
        _ => Reply::status(200),
    })
    .await;
    let cfg = push_cfg(serde_json::json!({ "url": origin.url(), "retries": 0 }));

    run_job(&cfg, &put("old.ts", b"data")).await.0.unwrap();
    let paths: Vec<String> = origin.calls().into_iter().map(|c| c.1).collect();
    assert_eq!(paths, ["/old.ts", "/new.ts"]);
    // 307 keeps the method and the body.
    assert_eq!(origin.seen()[1].method, "PUT");
    assert_eq!(origin.seen()[1].body, b"data");

    let err = run_job(&cfg, &put("away.ts", b"data")).await.0.unwrap_err();
    assert!(err.contains("redirect"), "{err}");
    assert!(
        target.seen().is_empty(),
        "no request went to the other host"
    );
}

#[tokio::test]
async fn delete_treats_not_found_as_done() {
    let origin = FakeOrigin::with_script(|_, _| Reply::status(404)).await;
    let cfg = push_cfg(serde_json::json!({ "url": origin.url() }));
    let job = Job {
        path: "1.ts".into(),
        kind: JobKind::Delete,
        playlist: false,
        queued: Instant::now(),
    };
    run_job(&cfg, &job).await.0.unwrap();
    assert_eq!(origin.seen()[0].method, "DELETE");
}

#[test]
fn urls_are_built_below_the_destination() {
    let cfg = push_cfg(serde_json::json!({ "url": "http://h:9000/a/b?x=1" }));
    let uploader = Uploader::new(&cfg).unwrap();
    assert_eq!(
        uploader.url_for("c/1.ts").as_str(),
        "http://h:9000/a/b/c/1.ts?x=1"
    );
    assert_eq!(uploader.target(), "http://h:9000/a/b/");
    let cfg = push_cfg(serde_json::json!({ "url": "https://user:pw@h/" }));
    assert_eq!(Uploader::new(&cfg).unwrap().target(), "https://h/");
}

#[test]
fn config_rejects_bad_urls_and_header_names() {
    for bad in ["ftp://h/x", "http://", "not a url"] {
        let p: HttpPush = serde_json::from_value(serde_json::json!({ "url": bad })).unwrap();
        assert!(PushConfig::from_push(&p).is_err(), "{bad}");
    }
    let p: HttpPush = serde_json::from_value(
        serde_json::json!({ "url": "http://h/", "headers": { "bad name": "v" } }),
    )
    .unwrap();
    assert!(PushConfig::from_push(&p).is_err());
}

// ----------------------------------------------------------------------------------------
// The queue

fn pop_all(queue: &PushQueue) -> Vec<String> {
    std::iter::from_fn(|| queue.pop()).map(|j| j.path).collect()
}

fn playlist(path: &str) -> Job {
    Job {
        playlist: true,
        ..put(path, b"#EXTM3U")
    }
}

#[test]
fn queue_drops_the_oldest_when_full() {
    let stats = Arc::new(PushStats::default());
    let queue = PushQueue::new(3, Arc::clone(&stats));
    for name in ["a", "b", "c", "d", "e"] {
        queue.push(put(name, b"x"));
    }
    assert_eq!(pop_all(&queue), ["c", "d", "e"]);
    assert_eq!(stats.snapshot().dropped, 2);
}

#[test]
fn queue_keeps_playlists_longer_and_replaces_a_waiting_one() {
    let stats = Arc::new(PushStats::default());
    let queue = PushQueue::new(3, Arc::clone(&stats));
    queue.push(put("a", b"x"));
    queue.push(playlist("index.m3u8"));
    queue.push(put("b", b"x"));
    // Full: the oldest segment goes, not the playlist.
    queue.push(put("c", b"x"));
    assert_eq!(stats.snapshot().dropped, 1);
    // A newer playlist replaces the waiting one and goes to the back (after c).
    queue.push(playlist("index.m3u8"));
    assert_eq!(stats.snapshot().dropped, 1);
    assert_eq!(pop_all(&queue), ["b", "c", "index.m3u8"]);
    assert_eq!(stats.snapshot().queued, 0);
}

#[test]
fn queue_with_only_playlists_drops_the_oldest() {
    let stats = Arc::new(PushStats::default());
    let queue = PushQueue::new(1, Arc::clone(&stats));
    queue.push(playlist("a.m3u8"));
    queue.push(playlist("b.m3u8"));
    assert_eq!(pop_all(&queue), ["b.m3u8"]);
    assert_eq!(stats.snapshot().dropped, 1);
}

// ----------------------------------------------------------------------------------------
// The planner

#[derive(Debug)]
struct FakeSource {
    state: Mutex<(u64, Vec<PushFile>)>,
}

impl FakeSource {
    fn new() -> Self {
        Self {
            state: Mutex::new((0, Vec::new())),
        }
    }

    fn set(&self, segments: &[&str], playlist: &str) {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        let mut files: Vec<PushFile> = segments
            .iter()
            .map(|s| PushFile {
                path: (*s).to_owned(),
                content_type: "video/mp2t",
                parts: vec![Bytes::from(format!("data of {s}"))],
                playlist: false,
            })
            .collect();
        if !playlist.is_empty() {
            files.push(PushFile {
                path: playlist.to_owned(),
                content_type: "application/vnd.apple.mpegurl",
                parts: vec![Bytes::from(segments.join(","))],
                playlist: true,
            });
        }
        state.1 = files;
    }
}

impl PushSource for FakeSource {
    fn push_fingerprint(&self) -> u64 {
        self.state.lock().unwrap().0
    }

    fn push_files(&self) -> Vec<PushFile> {
        self.state.lock().unwrap().1.clone()
    }
}

async fn pusher(
    origin: &FakeOrigin,
    delete_old: bool,
) -> (Pusher, PushRegistry, CancellationToken) {
    let cfg = push_cfg(serde_json::json!({
        "url": format!("{}/live", origin.url()),
        "delete_old": delete_old,
    }));
    let registry = PushRegistry::default();
    let cancel = CancellationToken::new();
    let pusher = Pusher::start(
        &cfg,
        &registry,
        "s1",
        "o1",
        Arc::default(),
        cancel.clone(),
        SendGate::open(),
    )
    .unwrap();
    (pusher, registry, cancel)
}

async fn wait_calls(origin: &FakeOrigin, n: usize) {
    assert!(
        wait_until(Duration::from_secs(5), || origin.calls().len() >= n).await,
        "only {:?}",
        origin.calls()
    );
}

fn tags(origin: &FakeOrigin) -> Vec<String> {
    origin
        .calls()
        .into_iter()
        .map(|(m, p)| format!("{m} {}", p.trim_start_matches("/live/")))
        .collect()
}

#[tokio::test]
async fn segments_go_before_the_playlist_and_old_ones_are_deleted() {
    let origin = FakeOrigin::start().await;
    let (mut pusher, registry, _cancel) = pusher(&origin, true).await;
    let source = FakeSource::new();

    source.set(&["1.ts", "2.ts"], "index.m3u8");
    pusher.sync(&source);
    // Nothing new: nothing queued.
    pusher.sync(&source);
    wait_calls(&origin, 3).await;
    assert_eq!(tags(&origin), ["PUT 1.ts", "PUT 2.ts", "PUT index.m3u8"]);

    source.set(&["2.ts", "3.ts"], "index.m3u8");
    pusher.sync(&source);
    wait_calls(&origin, 6).await;
    // The new segment, the playlist that names it, then the deletion of the one that left.
    assert_eq!(
        tags(&origin)[3..],
        ["PUT 3.ts", "PUT index.m3u8", "DELETE 1.ts"]
    );
    assert_eq!(origin.seen()[4].body, b"2.ts,3.ts");

    let status = registry.status("s1", "o1").unwrap();
    assert_eq!(status.uploaded, 5);
    assert_eq!(status.deleted, 1);
    assert_eq!(status.failed, 0);
    assert!(status.last_success_ms.is_some());
    assert!(status.last_failure_ms.is_none());
    // Three segments of 12 bytes and two playlists of 9.
    assert_eq!(status.bytes, 3 * 12 + 2 * 9);
}

#[tokio::test]
async fn nothing_is_deleted_without_delete_old() {
    let origin = FakeOrigin::start().await;
    let (mut pusher, _registry, _cancel) = pusher(&origin, false).await;
    let source = FakeSource::new();
    source.set(&["1.ts"], "index.m3u8");
    pusher.sync(&source);
    source.set(&["2.ts"], "index.m3u8");
    pusher.sync(&source);
    // The second playlist replaced the first one that still waited: three requests.
    wait_calls(&origin, 3).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(tags(&origin), ["PUT 1.ts", "PUT 2.ts", "PUT index.m3u8"]);
}

#[tokio::test]
async fn an_empty_output_removes_what_was_pushed() {
    let origin = FakeOrigin::start().await;
    let (mut pusher, _registry, _cancel) = pusher(&origin, true).await;
    let source = FakeSource::new();
    source.set(&["1.ts"], "index.m3u8");
    pusher.sync(&source);
    wait_calls(&origin, 2).await;
    // The output went idle (on demand): the playlist goes first, then the segments.
    source.set(&[], "");
    pusher.sync(&source);
    wait_calls(&origin, 4).await;
    assert_eq!(tags(&origin)[2..], ["DELETE index.m3u8", "DELETE 1.ts"]);
}

#[tokio::test]
async fn a_failing_destination_counts_failures_and_never_blocks_the_caller() {
    let origin = FakeOrigin::with_script(|_, _| Reply::status(500)).await;
    let cfg = push_cfg(serde_json::json!({
        "url": origin.url(), "retries": 0, "queue": 2,
    }));
    let registry = PushRegistry::default();
    let mut pusher = Pusher::start(
        &cfg,
        &registry,
        "s1",
        "o1",
        Arc::default(),
        CancellationToken::new(),
        SendGate::open(),
    )
    .unwrap();
    let source = FakeSource::new();
    let started = Instant::now();
    for i in 0..20 {
        let names: Vec<String> = (0..3).map(|k| format!("{i}-{k}.ts")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        source.set(&refs, "index.m3u8");
        pusher.sync(&source);
    }
    // Queueing is a matter of memory, not of the network.
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        wait_until(Duration::from_secs(5), || {
            registry.status("s1", "o1").is_some_and(|s| s.failed >= 2)
        })
        .await
    );
    let status = registry.status("s1", "o1").unwrap();
    assert!(status.dropped > 0);
    assert!(status.last_error.unwrap().contains("500"));
    assert!(status.last_failure_ms.is_some());
    assert!(status.last_success_ms.is_none());
}

#[tokio::test]
async fn the_registry_forgets_a_stopped_push() {
    let origin = FakeOrigin::start().await;
    let (pusher, registry, _cancel) = pusher(&origin, false).await;
    assert!(registry.status("s1", "o1").is_some());
    assert!(registry.status("s1", "other").is_none());
    drop(pusher);
    assert!(registry.status("s1", "o1").is_none());
}

// ----------------------------------------------------------------------------------------
// HLS and DASH outputs pushing to a fake origin

struct Live {
    bus: StreamBusTx,
    play: PlayRegistry,
    cancel: CancellationToken,
    task: JoinHandle<Result<(), gammity_core::OutputError>>,
    status: watch::Receiver<OutputStatus>,
}

impl Live {
    async fn start(factory: Arc<dyn OutputFactory>, play: PlayRegistry, output: &str) -> Self {
        let bus = StreamBusTx::new(1 << 16);
        let cancel = CancellationToken::new();
        let (status_tx, status) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new("s1"),
            output_id: OutputId::new(output),
            bus: bus.subscribe(),
            status: status_tx,
            cancel: cancel.clone(),
            stats: Arc::new(OutputStats::default()),
            gate: gammity_core::gate::SendGate::open(),
        };
        let task = tokio::spawn(factory.create().unwrap().run(ctx));
        Self {
            bus,
            play,
            cancel,
            task,
            status,
        }
    }

    async fn hls(output: serde_json::Value) -> Self {
        let mut v = serde_json::json!({ "id": "hls" });
        for (k, val) in output.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        let play = PlayRegistry::default();
        play.hls_keys()
            .set_deriver(Arc::new(gammity_segment::KeyDeriver::from_secret([5; 32])));
        let factory =
            HlsFactory::new("s1", &serde_json::from_value(v).unwrap(), play.clone()).unwrap();
        Self::start(Arc::new(factory), play, "hls").await
    }

    async fn dash(output: serde_json::Value) -> Self {
        let mut v = serde_json::json!({ "id": "dash" });
        for (k, val) in output.as_object().into_iter().flatten() {
            v[k] = val.clone();
        }
        let play = PlayRegistry::default();
        let factory =
            DashFactory::new("s1", &serde_json::from_value(v).unwrap(), play.clone()).unwrap();
        Self::start(Arc::new(factory), play, "dash").await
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

fn put_index(seen: &[Seen], name: &str) -> Vec<usize> {
    seen.iter()
        .enumerate()
        .filter(|(_, s)| s.method == "PUT" && s.path().ends_with(name))
        .map(|(i, _)| i)
        .collect()
}

/// Every segment a playlist names was uploaded before that playlist.
fn assert_segments_precede_playlists(seen: &[Seen], playlist: &str, segment_ext: &str) {
    let playlists = put_index(seen, playlist);
    assert!(!playlists.is_empty(), "no {playlist} uploaded");
    for at in playlists {
        let text = String::from_utf8(seen[at].body.clone()).unwrap();
        for line in text.lines().filter(|l| l.contains(segment_ext)) {
            let line = line.trim();
            let line = line.split('"').nth(1).unwrap_or(line);
            let sent = seen[..at]
                .iter()
                .any(|s| s.method == "PUT" && s.path().ends_with(line));
            assert!(
                sent,
                "{line} is named by {playlist} (request {at}) but not uploaded before"
            );
        }
    }
}

#[tokio::test]
async fn hls_ts_output_pushes_segments_then_playlist_and_deletes_old_ones() {
    let origin = FakeOrigin::start().await;
    let out = Live::hls(serde_json::json!({
        "segment_s": 1, "window": 3,
        "push": { "url": format!("{}/live/tv1", origin.url()), "delete_old": true },
    }))
    .await;
    let mut synth = Synth::video(25, 25);
    // Feed in steps so the pusher sees the window move.
    for step in 0..6 {
        // The first step makes the two segments a playlist needs.
        out.send(&synth.frames(25 * if step == 0 { 4 } else { 2 }))
            .await;
        let want = step + 1;
        assert!(
            wait_until(Duration::from_secs(10), || {
                put_index(&origin.seen(), "index.m3u8").len() >= want
            })
            .await,
            "step {step}: {:?}",
            origin.calls()
        );
    }
    let seen = origin.seen();
    assert!(seen.iter().all(|s| s.path().starts_with("/live/tv1/")));
    assert_segments_precede_playlists(&seen, "index.m3u8", ".ts");
    // Segment bodies are the TS data the output holds.
    let ep = out.play.hls().endpoint("/hls/s1").unwrap();
    let latest = ep.store().latest().unwrap();
    let uploaded = seen
        .iter()
        .find(|s| s.method == "PUT" && s.path().ends_with(&format!("/{}.ts", latest.sequence)))
        .expect("the latest segment was pushed");
    let expected: Vec<u8> = latest.parts().iter().flat_map(|p| p.to_vec()).collect();
    assert_eq!(uploaded.body, expected);
    assert_eq!(uploaded.header("content-type"), Some("video/mp2t"));
    // Segments that left the store were deleted, none that is still in it.
    let kept: Vec<u64> = ep.store().segments().iter().map(|s| s.sequence).collect();
    let deleted: Vec<&Seen> = seen.iter().filter(|s| s.method == "DELETE").collect();
    assert!(!deleted.is_empty(), "{:?}", origin.calls());
    for d in &deleted {
        let name = d.path().rsplit('/').next().unwrap();
        let seq: u64 = name.trim_end_matches(".ts").parse().unwrap();
        assert!(!kept.contains(&seq), "{name} is still in the window");
    }
    // The status counts what happened.
    let status = out.play.pushes().status("s1", "hls").unwrap();
    assert!(status.uploaded >= 6 && status.deleted >= 1);
    assert_eq!(status.failed, 0);
    // The output serves its own files as before.
    assert_eq!(*out.status.borrow(), OutputStatus::Running);
    out.stop().await;
}

#[tokio::test]
async fn hls_fmp4_output_pushes_init_fragments_and_playlists() {
    let origin = FakeOrigin::start().await;
    let out = Live::hls(serde_json::json!({
        "segment_s": 1, "window": 3, "container": "fmp4",
        "push": { "url": format!("{}/live", origin.url()) },
    }))
    .await;
    let data = crate::testing::read_fixture("h264_aac_spts.ts");
    for step in 0..4 {
        for _ in 0..if step == 0 { 4 } else { 2 } {
            out.send(&data).await;
        }
        assert!(
            wait_until(Duration::from_secs(10), || {
                put_index(&origin.seen(), "video.m3u8").len() > step
            })
            .await,
            "{:?}",
            origin.calls()
        );
    }
    let seen = origin.seen();
    assert_segments_precede_playlists(&seen, "video.m3u8", ".m4s");
    assert_segments_precede_playlists(&seen, "video.m3u8", "init.mp4");
    // Fragments and init segments come before the first playlist of any kind.
    let first_playlist = seen
        .iter()
        .position(|s| s.path().ends_with(".m3u8"))
        .unwrap();
    assert!(
        seen[..first_playlist]
            .iter()
            .any(|s| s.path().ends_with(".m4s"))
    );
    let init = seen
        .iter()
        .find(|s| s.path().ends_with("/init.mp4"))
        .expect("an init segment");
    assert_eq!(&init.body[4..8], b"ftyp");
    assert_eq!(init.header("content-type"), Some("video/mp4"));
    assert!(!put_index(&seen, "index.m3u8").is_empty());
    out.stop().await;
}

#[tokio::test]
async fn hls_encrypted_output_pushes_ciphertext_and_the_key() {
    let origin = FakeOrigin::start().await;
    let out = Live::hls(serde_json::json!({
        "segment_s": 1, "window": 3,
        "encryption": { "method": "aes-128" },
        "push": { "url": format!("{}/live", origin.url()) },
    }))
    .await;
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 5)).await;
    assert!(
        wait_until(Duration::from_secs(10), || {
            !put_index(&origin.seen(), "index.m3u8").is_empty()
        })
        .await
    );
    let seen = origin.seen();
    let keys: Vec<&Seen> = seen.iter().filter(|s| s.path().contains("/key/")).collect();
    assert!(!keys.is_empty(), "{:?}", origin.calls());
    assert_eq!(keys[0].body.len(), 16);
    let playlist = &seen[*put_index(&seen, "index.m3u8").last().unwrap()];
    let text = String::from_utf8(playlist.body.clone()).unwrap();
    // The key URI is relative and has no query: it resolves below the destination.
    assert!(text.contains("URI=\"key/"), "{text}");
    // The first segment is ciphertext: a whole number of AES blocks, no TS sync byte pattern.
    let segment = seen.iter().find(|s| s.path().ends_with(".ts")).unwrap();
    assert_eq!(segment.body.len() % 16, 0);
    out.stop().await;
}

#[tokio::test]
async fn dash_output_pushes_init_segments_then_the_manifest() {
    let origin = FakeOrigin::start().await;
    let out = Live::dash(serde_json::json!({
        "segment_s": 1, "window": 3,
        "push": { "url": format!("{}/dash/tv1", origin.url()), "delete_old": true },
    }))
    .await;
    let data = crate::testing::read_fixture("h264_aac_spts.ts");
    for step in 0..5 {
        for _ in 0..if step == 0 { 4 } else { 2 } {
            out.send(&data).await;
        }
        assert!(
            wait_until(Duration::from_secs(10), || {
                put_index(&origin.seen(), "manifest.mpd").len() > step
            })
            .await,
            "{:?}",
            origin.calls()
        );
    }
    let seen = origin.seen();
    let manifests = put_index(&seen, "manifest.mpd");
    let manifest = String::from_utf8(seen[*manifests.last().unwrap()].body.clone()).unwrap();
    assert!(manifest.contains("<MPD"), "{manifest}");
    assert_eq!(
        seen[*manifests.last().unwrap()].header("content-type"),
        Some("application/dash+xml")
    );
    // Every init segment and fragment of the files the manifest uses came before it.
    let first_manifest = manifests[0];
    assert!(
        seen[..first_manifest]
            .iter()
            .any(|s| s.path().ends_with("/init.mp4")),
        "{:?}",
        origin.calls()
    );
    assert!(
        seen[..first_manifest]
            .iter()
            .any(|s| s.path().ends_with(".m4s"))
    );
    let init = seen
        .iter()
        .find(|s| s.path().ends_with("/init.mp4"))
        .unwrap();
    assert_eq!(&init.body[4..8], b"ftyp");
    assert!(
        seen.iter().any(|s| s.method == "DELETE"),
        "{:?}",
        origin.calls()
    );
    let status = out.play.pushes().status("s1", "dash").unwrap();
    assert_eq!(status.failed, 0);
    assert!(status.uploaded > 5);
    out.stop().await;
}

#[tokio::test]
async fn an_unreachable_destination_does_not_slow_the_segmenter_and_is_reported() {
    // Every request takes forever; a queue of 4 overflows while the segmenter keeps cutting.
    let origin = FakeOrigin::with_script(|_, _| Reply {
        delay: Duration::from_secs(30),
        ..Reply::status(200)
    })
    .await;
    let out = Live::hls(serde_json::json!({
        "segment_s": 1, "window": 3,
        "push": { "url": origin.url(), "queue": 4, "timeout_s": 1, "retries": 0 },
    }))
    .await;
    let mut synth = Synth::video(25, 25);
    let started = Instant::now();
    for _ in 0..8 {
        out.send(&synth.frames(25 * 2)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let ep = out.play.hls().endpoint("/hls/s1").unwrap();
    assert!(ep.store().len() >= 4, "the segmenter kept cutting");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        wait_until(Duration::from_secs(10), || {
            out.play
                .pushes()
                .status("s1", "hls")
                .is_some_and(|s| s.dropped > 0 && s.failed > 0)
        })
        .await,
        "{:?}",
        out.play.pushes().status("s1", "hls")
    );
    let status = out.play.pushes().status("s1", "hls").unwrap();
    assert!(status.queued <= 4);
    assert!(status.last_error.is_some());
    out.stop().await;
}

#[tokio::test]
async fn a_push_with_an_unset_secret_fails_the_output_with_the_reason() {
    let play = PlayRegistry::default();
    let cfg: gammity_config::model::HlsOutput = serde_json::from_value(serde_json::json!({
        "id": "hls",
        "push": {
            "url": "http://127.0.0.1:1/x",
            "auth": { "type": "bearer", "token": "${env:GAMMITY_PUSH_TEST_UNSET_TOKEN_2}" },
        },
    }))
    .unwrap();
    let factory = HlsFactory::new("s1", &cfg, play.clone()).unwrap();
    let out = Live::start(Arc::new(factory), play, "hls").await;
    let result = out.task.await.unwrap();
    let err = result.unwrap_err().to_string();
    assert!(err.contains("GAMMITY_PUSH_TEST_UNSET_TOKEN_2"), "{err}");
}

#[tokio::test]
async fn low_latency_output_pushes_plain_playlists_and_no_parts() {
    let origin = FakeOrigin::start().await;
    let out = Live::hls(serde_json::json!({
        "segment_s": 2, "window": 3, "low_latency": { "part_ms": 500 },
        "push": { "url": format!("{}/live", origin.url()) },
    }))
    .await;
    let mut synth = Synth::video(25, 25);
    out.send(&synth.frames(25 * 10)).await;
    assert!(
        wait_until(Duration::from_secs(10), || {
            !put_index(&origin.seen(), "index.m3u8").is_empty()
        })
        .await,
        "{:?}",
        origin.calls()
    );
    let seen = origin.seen();
    let playlist = &seen[*put_index(&seen, "index.m3u8").last().unwrap()];
    let text = String::from_utf8(playlist.body.clone()).unwrap();
    assert!(
        !text.contains("EXT-X-PART") && !text.contains("PRELOAD-HINT"),
        "{text}"
    );
    assert!(!text.contains("EXT-X-SERVER-CONTROL"), "{text}");
    // Only whole segments: no `{sequence}.{part}.ts`.
    assert!(seen.iter().all(|s| {
        let name = s.path().rsplit('/').next().unwrap();
        name.matches('.').count() == 1
    }));
    assert_segments_precede_playlists(&seen, "index.m3u8", ".ts");
    out.stop().await;
}

static PUSH_GATE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

fn push_gate_now() -> u64 {
    PUSH_GATE_NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// Task 15.7: an HLS/DASH upload of a placed stream sends nothing while its cluster gate is
/// closed, uploads once it opens, and stops when the gate's deadline passes.
#[tokio::test]
async fn a_closed_gate_uploads_nothing() {
    let origin = FakeOrigin::start().await;
    let cfg = push_cfg(serde_json::json!({ "url": format!("{}/live", origin.url()) }));
    let registry = PushRegistry::default();
    let gates = gammity_core::gate::Gates::new(push_gate_now);
    let cell = gates.cell("s1/o1");
    let mut pusher = Pusher::start(
        &cfg,
        &registry,
        "s1",
        "o1",
        Arc::default(),
        CancellationToken::new(),
        gates.gate("s1/o1"),
    )
    .unwrap();
    let source = FakeSource::new();
    source.set(&["1.ts"], "#EXTM3U 1");
    pusher.sync(&source);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(origin.calls().is_empty(), "closed: {:?}", origin.calls());
    cell.set_until(push_gate_now() + 60_000);
    source.set(&["1.ts", "2.ts"], "#EXTM3U 2");
    pusher.sync(&source);
    // Both segments and the playlist: the playlist goes last, so `before` holds every upload
    // of the open gate.
    wait_calls(&origin, 3).await;
    let before = origin.calls().len();
    PUSH_GATE_NOW.fetch_add(120_000, std::sync::atomic::Ordering::SeqCst);
    source.set(&["2.ts", "3.ts"], "#EXTM3U 3");
    pusher.sync(&source);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(origin.calls().len(), before, "lapsed: {:?}", origin.calls());
}

/// Task 15.7: an upload dropped at the gate is queued again once the gate opens: the init
/// segment that was being uploaded when the gate closed and the segment behind it arrive
/// anyway.
#[tokio::test]
async fn uploads_dropped_at_the_gate_arrive_after_it_opens() {
    static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);
    fn now() -> u64 {
        NOW.load(std::sync::atomic::Ordering::SeqCst)
    }
    // The first request is answered slowly: the gate closes while it is under way.
    let origin = FakeOrigin::with_script(|_, n| {
        let mut r = Reply::status(200);
        if n == 0 {
            r.delay = Duration::from_millis(500);
        }
        r
    })
    .await;
    let cfg = push_cfg(serde_json::json!({ "url": format!("{}/live", origin.url()) }));
    let registry = PushRegistry::default();
    let gates = gammity_core::gate::Gates::new(now);
    let cell = gates.cell("s1/o1");
    cell.set_until(now() + 60_000);
    let mut pusher = Pusher::start(
        &cfg,
        &registry,
        "s1",
        "o1",
        Arc::default(),
        CancellationToken::new(),
        gates.gate("s1/o1"),
    )
    .unwrap();
    let source = FakeSource::new();
    source.set(&["init.mp4", "1.m4s"], "#EXTM3U 1");
    pusher.sync(&source);
    tokio::time::sleep(Duration::from_millis(150)).await;
    cell.set_until(gammity_core::gate::CLOSED);
    tokio::time::sleep(Duration::from_millis(800)).await;
    pusher.sync(&source);
    let count = |file: &str| {
        origin
            .seen()
            .iter()
            .filter(|s| s.path().ends_with(file))
            .count()
    };
    assert_eq!(count("1.m4s"), 0, "nothing more while closed");
    // Open again: what was dropped and is still served is uploaded.
    cell.set_until(now() + 60_000);
    pusher.sync(&source);
    assert!(
        wait_until(Duration::from_secs(10), || count("init.mp4") >= 2
            && count("1.m4s") >= 1)
        .await,
        "{:?}",
        origin.calls()
    );
}
