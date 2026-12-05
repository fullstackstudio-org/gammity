//! The exchange route (signature, sender, term, body size, paging), the conversions between
//! the clocks, and the client over a real loopback connection.

#![allow(clippy::unwrap_used, clippy::too_many_lines)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::ConfigStore;
use gammity_core::align::{
    AlignState, AlignStatus, Anchor as CoreAnchor, Facts, LiveEdge, Sample as CoreSample,
    SampleKind, Schedule,
};
use gammity_core::{
    RuntimeRegistry, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker,
};
use gammity_dvr::testing::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use super::*;
use crate::cluster::align::LocalStream;
use crate::cluster::align::plan::{Anchor, MemberRow, Plan, Policy};
use crate::cluster::align::testing::FakeStreams;
use crate::peer::auth::{
    NODE_HEADER, NONCE_HEADER, RequestFacts, SIGNATURE_HEADER, TIMESTAMP_HEADER, body_hash,
    new_nonce, now_ms,
};
use crate::{ApiState, LogBuffer};

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const PATH: &str = "/cluster/v1/align/exchange";

/// The config of node `own` in a cluster of n0, n1, n2 (n1 at `n1_url`).
fn config(dir: &std::path::Path, own: &str, n1_url: &str) -> ConfigStore {
    let path = dir.join(format!("{own}.json"));
    std::fs::write(
        &path,
        format!(
            r#"{{ "version": 1, "settings": {{ "data_dir": "{}" }},
                "http": {{ "listeners": [ {{ "bind": "127.0.0.1:8000" }},
                                          {{ "bind": "127.0.0.1:9000", "roles": ["cluster"] }} ] }},
                "cluster": {{ "id": "{own}", "secret": "{SECRET}", "allow_plaintext": true,
                    "nodes": [ {{ "id": "n0", "url": "http://127.0.0.1:7", "roles": ["controller", "ingest"] }},
                               {{ "id": "n1", "url": "{n1_url}", "roles": ["controller", "ingest"] }},
                               {{ "id": "n2", "url": "http://127.0.0.1:8", "roles": ["controller", "ingest"] }} ] }} }}"#,
            dir.join(format!("data-{own}")).display()
        ),
    )
    .unwrap();
    ConfigStore::open(&path).unwrap()
}

/// An API state of node `own` with its cluster service.
fn node(dir: &std::path::Path, own: &str, n1_url: &str) -> (ApiState, ClusterService) {
    let store = config(dir, own, n1_url);
    let cluster = store.config().cluster.clone().unwrap();
    let svc = ClusterService::new(&store, &cluster).unwrap();
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let runtime = RuntimeRegistry::new(sup.view(), SessionRegistry::new());
    let (api, _commands) = ApiState::new(
        runtime,
        store,
        LogBuffer::new(100),
        CancellationToken::new(),
    );
    api.set_cluster(svc.clone());
    (api, svc)
}

/// A stream with key `key` and some facts.
fn stream(key: &str, now: &Now) -> LocalStream {
    let t = now.instant;
    let facts = Facts {
        state: AlignState::Aligned,
        samples: (0..8u64)
            .map(|i| CoreSample {
                kind: SampleKind::Keyframe,
                pts: 90_000 * i,
                digest: 0xfeed_0000 + i,
                arrival: t + Duration::from_secs(i),
            })
            .collect(),
        edge: Some(LiveEdge {
            pts: 90_000 * 7,
            at: t + Duration::from_secs(7),
        }),
        floor: Duration::from_secs(2),
        max: Duration::from_secs(30),
        delay: Some(Duration::from_millis(4_500)),
        target_delay: Some(Duration::from_millis(4_500)),
        error_ns: Some(-1_500),
        buffer_bytes: 1234,
        ..Facts::default()
    };
    LocalStream {
        key: key.to_owned(),
        stream: format!("s-{key}"),
        status: Arc::new(AlignStatus {
            facts,
            input: Some("a".to_owned()),
            ..AlignStatus::default()
        }),
        schedule: None,
        policy: Policy::default(),
    }
}

/// A signed exchange from `from` with `body`.
fn signed(svc: &ClusterService, from: &str, body: &[u8]) -> Request {
    let nonce = new_nonce().unwrap();
    let h = svc.keys().sign_request(
        from,
        &RequestFacts {
            method: "POST",
            path_and_query: PATH,
            body_hash: &body_hash(body),
            audience: "n1",
            range: "",
            if_none_match: "",
        },
        now_ms(),
        &nonce,
    );
    Request::builder()
        .method("POST")
        .uri(PATH)
        .header("content-type", "application/json")
        .header(NODE_HEADER, h.node)
        .header(TIMESTAMP_HEADER, h.timestamp)
        .header(NONCE_HEADER, h.nonce)
        .header(SIGNATURE_HEADER, h.signature)
        .body(Body::from(body.to_vec()))
        .unwrap()
}

async fn run(api: &ApiState, req: Request) -> Response {
    crate::cluster::peer_router(api.clone())
        .oneshot(req)
        .await
        .unwrap()
}

async fn json(r: Response) -> serde_json::Value {
    serde_json::from_slice(&to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap()
}

fn request(term: u64, page: u32, plans: Vec<WirePlan>) -> Vec<u8> {
    paged(term, page, None, plans)
}

fn paged(term: u64, page: u32, after: Option<String>, plans: Vec<WirePlan>) -> Vec<u8> {
    serde_json::to_vec(&ExchangeRequest {
        term,
        page,
        clock_us: 1,
        after,
        plans,
    })
    .unwrap()
}

fn plan_for(key: &str, at_us: i64) -> WirePlan {
    WirePlan {
        key: key.to_owned(),
        generation: 3,
        anchor: Some(WireAnchor {
            pts: 900_000,
            at_us,
            rate_ppb: 120,
        }),
        next: Some(WireNext {
            from_pts: 1_800_000,
            anchor: WireAnchor {
                pts: 900_000,
                at_us: at_us + 2_000_000,
                rate_ppb: 120,
            },
        }),
        pts_shift: 0,
        state: "aligned".to_owned(),
        reason: None,
        reason_ms: None,
        target_us: Some(12_000_000),
        members: Vec::new(),
    }
}

/// The member n1 with fake streams, believing n0 is controller in term 5.
fn member(tmp: &TempDir, keys: &[&str]) -> (ApiState, ClusterService, Arc<FakeStreams>) {
    let (api, svc) = node(tmp.path(), "n1", "http://127.0.0.1:19");
    let fake = Arc::new(FakeStreams::default());
    let now = Now::take();
    *fake.streams.lock().unwrap() = keys.iter().map(|k| stream(k, &now)).collect();
    svc.align().set_streams(Some(fake.clone()));
    svc.controller().believe("n0", 5);
    (api, svc, fake)
}

#[tokio::test]
async fn the_controller_hands_over_plans_and_gets_the_facts() {
    let tmp = TempDir::new("align-exchange-ok");
    let (api, svc, fake) = member(&tmp, &["news", "sport"]);
    let (_, n0) = node(tmp.path(), "n0", "http://127.0.0.1:19");
    let before = Now::take();
    let at_us = before.us + 10_000_000;
    let body = request(
        5,
        0,
        vec![plan_for("news", at_us), plan_for("other", at_us)],
    );
    let r = run(&api, signed(&n0, "n0", &body)).await;
    assert_eq!(r.status(), StatusCode::OK);
    let answer: ExchangeAnswer = serde_json::from_value(json(r).await).unwrap();
    let after = Now::take();
    assert!(before.us <= answer.clock_us && answer.clock_us <= after.us);
    assert!(!answer.more);
    // The plan went to the stream with its moments as instants; the unknown key was
    // handed on too (the streams ignore keys they do not run).
    let applied = fake.applied.lock().unwrap().clone();
    assert_eq!(applied.len(), 2);
    let (key, schedule) = &applied[0];
    assert_eq!(key, "news");
    let s = schedule.unwrap();
    assert_eq!(s.generation, 3);
    assert_eq!(s.anchor.pts, 900_000);
    assert_eq!(s.anchor.rate_ppb, 120);
    let expected = before.instant + Duration::from_secs(10);
    let off = if s.anchor.at > expected {
        s.anchor.at - expected
    } else {
        expected - s.anchor.at
    };
    assert!(off < Duration::from_millis(5), "{off:?}");
    let (from, next) = s.next.unwrap();
    assert_eq!(from, 1_800_000);
    assert_eq!(next.at - s.anchor.at, Duration::from_secs(2));
    // Facts of both streams, ordered by key, moments in the member's clock.
    assert_eq!(answer.facts.len(), 2);
    let f = &answer.facts[0];
    assert_eq!((f.key.as_str(), f.stream.as_str()), ("news", "s-news"));
    assert_eq!(f.state, "aligned");
    assert_eq!(f.input.as_deref(), Some("a"));
    assert_eq!(f.samples.len(), MAX_SAMPLES);
    assert_eq!(f.samples[0].pts, 90_000 * 2);
    assert_eq!(f.samples[0].digest, 0xfeed_0002);
    // The streams were made a moment before `before`.
    let arrival = f.samples[0].arrival_us - before.us;
    assert!((1_900_000..2_005_000).contains(&arrival), "{arrival}");
    assert_eq!(f.floor_us, 2_000_000);
    assert_eq!(f.delay_us, Some(4_500_000));
    assert_eq!(f.error_us, Some(-1));
    let applied = f.applied.unwrap();
    assert_eq!(applied.generation, 3);
    assert!((applied.anchor.at_us - at_us).abs() < 5_000);
    assert_eq!(answer.facts[1].key, "sport");
    assert!(answer.facts[1].applied.is_none());
    // The member knows whom it heard.
    let heard = svc.align().heard().unwrap();
    assert_eq!((heard.from.as_str(), heard.term), ("n0", 5));
}

#[tokio::test]
async fn an_unchanged_plan_keeps_its_schedule() {
    let tmp = TempDir::new("align-exchange-same");
    let (api, _svc, fake) = member(&tmp, &["news"]);
    let (_, n0) = node(tmp.path(), "n0", "http://127.0.0.1:19");
    let at_us = Now::take().us + 10_000_000;
    for _ in 0..2 {
        let body = request(5, 0, vec![plan_for("news", at_us)]);
        let r = run(&api, signed(&n0, "n0", &body)).await;
        assert_eq!(r.status(), StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    let applied = fake.applied.lock().unwrap().clone();
    assert_eq!(applied.len(), 2);
    assert_eq!(applied[0].1, applied[1].1, "the same instants both times");
    // A changed plan is converted again.
    let body = request(5, 0, vec![plan_for("news", at_us + 1_000)]);
    run(&api, signed(&n0, "n0", &body)).await;
    let applied = fake.applied.lock().unwrap().clone();
    assert_ne!(applied[1].1, applied[2].1);
}

#[tokio::test]
async fn only_the_controller_in_its_term_is_heard() {
    let tmp = TempDir::new("align-exchange-refused");
    let (api, _svc, fake) = member(&tmp, &["news"]);
    let (_, n0) = node(tmp.path(), "n0", "http://127.0.0.1:19");
    let at_us = Now::take().us;
    // Another node of the cluster, correctly signed, is not the controller.
    let body = request(5, 0, vec![plan_for("news", at_us)]);
    let r = run(&api, signed(&n0, "n2", &body)).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(json(r).await["error"]["code"], "not_controller");
    // The controller with an older term.
    let body = request(4, 0, vec![plan_for("news", at_us)]);
    let r = run(&api, signed(&n0, "n0", &body)).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(json(r).await["error"]["code"], "stale_term");
    assert!(fake.applied.lock().unwrap().is_empty(), "nothing applied");
    // A newer term of the same controller is taken (and fences the older one).
    let body = request(6, 0, vec![plan_for("news", at_us)]);
    let r = run(&api, signed(&n0, "n0", &body)).await;
    assert_eq!(r.status(), StatusCode::OK);
    let body = request(5, 0, vec![plan_for("news", at_us)]);
    let r = run(&api, signed(&n0, "n0", &body)).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(fake.applied.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_bad_signature_or_a_large_body_is_refused_before_the_route() {
    let tmp = TempDir::new("align-exchange-guard");
    let (api, _svc, fake) = member(&tmp, &["news"]);
    let (_, n0) = node(tmp.path(), "n0", "http://127.0.0.1:19");
    let body = request(5, 0, vec![plan_for("news", 1)]);
    // Unsigned.
    let r = run(
        &api,
        Request::builder()
            .method("POST")
            .uri(PATH)
            .body(Body::from(body.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // Signed over another body.
    let mut req = signed(&n0, "n0", b"{}");
    *req.body_mut() = Body::from(body.clone());
    let r = run(&api, req).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // Larger than the control limit.
    let big = vec![b' '; crate::peer::CONTROL_BODY_LIMIT + 1];
    let r = run(&api, signed(&n0, "n0", &big)).await;
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    // Not an exchange.
    let r = run(&api, signed(&n0, "n0", b"{\"plans\": 7}")).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert!(fake.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn facts_come_in_pages_within_the_body_limit() {
    let tmp = TempDir::new("align-exchange-pages");
    let keys: Vec<String> = (0..600)
        .map(|i| format!("channel-with-a-rather-long-name-{i:04}"))
        .collect();
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let (api, _svc, _fake) = member(&tmp, &refs);
    let (_, n0) = node(tmp.path(), "n0", "http://127.0.0.1:19");
    let mut seen: Vec<String> = Vec::new();
    let mut page = 0;
    loop {
        let body = paged(5, page, seen.last().cloned(), Vec::new());
        let r = run(&api, signed(&n0, "n0", &body)).await;
        assert_eq!(r.status(), StatusCode::OK);
        let bytes = to_bytes(r.into_body(), usize::MAX).await.unwrap();
        assert!(
            bytes.len() <= crate::peer::CONTROL_BODY_LIMIT,
            "{} bytes",
            bytes.len()
        );
        let a: ExchangeAnswer = serde_json::from_slice(&bytes).unwrap();
        seen.extend(a.facts.into_iter().map(|f| f.key));
        page += 1;
        if !a.more {
            break;
        }
    }
    assert!(page > 2, "{page} pages");
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(seen, sorted, "every channel once, in key order");
    // A page past the end is empty.
    let body = paged(5, 99, Some("zzz".to_owned()), Vec::new());
    let r = run(&api, signed(&n0, "n0", &body)).await;
    let a: ExchangeAnswer = serde_json::from_value(json(r).await).unwrap();
    assert!(a.facts.is_empty() && !a.more);
}

#[test]
fn plan_pages_stay_within_the_body_limit() {
    let plans: Vec<WirePlan> = (0..500)
        .map(|i| {
            let mut p = plan_for(&format!("key-{i}"), 1);
            p.members = (0..8)
                .map(|n| WireMember {
                    node: format!("node-{n}"),
                    state: "aligned".to_owned(),
                    reason: None,
                    lag_us: Some(1_000_000),
                    delay_us: Some(2_000_000),
                    error_us: Some(-3),
                    floor_us: None,
                    max_us: None,
                    present: true,
                    clock_bound_us: None,
                })
                .collect();
            p
        })
        .collect();
    let pages = pages(plans);
    assert!(pages.len() > 2);
    for p in &pages {
        let body = serde_json::to_vec(&ExchangeRequest {
            term: u64::MAX,
            page: MAX_PAGES,
            clock_us: i64::MIN,
            after: Some("k".repeat(256)),
            plans: p.clone(),
        })
        .unwrap();
        assert!(
            body.len() <= crate::peer::CONTROL_BODY_LIMIT,
            "{}",
            body.len()
        );
    }
    assert_eq!(pages.iter().map(Vec::len).sum::<usize>(), 500);
}

#[test]
fn plans_and_facts_convert_between_the_clocks() {
    // The member's clock is 7 s ahead and runs 100 ppm faster.
    let clock = Estimate {
        at_us: 1_000_000_000,
        offset_us: 7_000_000,
        bound_us: 200,
        drift_ppb: 100_000,
        drift_err_ppb: 2_000,
        best_rtt_us: 400,
    };
    let plan = Plan {
        key: "k".to_owned(),
        generation: 9,
        anchor: Some(Anchor {
            pts: 42,
            at_us: 1_010_000_000,
            rate_ppb: -50_000,
        }),
        next: None,
        pts_shift: 0,
        state: AlignState::Behind,
        reason: Some(gammity_core::align::AlignReason::TooFarBehind),
        reason_ms: Some(1500),
        target_us: Some(33_000_000),
        members: vec![MemberRow {
            node: "n2".to_owned(),
            state: AlignState::Aligned,
            reason: None,
            lag_us: Some(12_000_000),
            delay_us: Some(21_000_000),
            error_us: None,
            floor_us: None,
            max_us: None,
            present: true,
            clock_bound_us: None,
        }],
    };
    let wire = wire_plan(&clock, &plan);
    let a = wire.anchor.unwrap();
    // 10 s after the estimate: 1 ms of drift on top of the offset.
    assert_eq!(a.at_us, 1_010_000_000 + 7_000_000 + 1_000);
    assert_eq!(a.rate_ppb, 49_995);
    assert_eq!(wire.state, "behind");
    assert_eq!(wire.reason.as_deref(), Some("too_far_behind"));
    // And the member reports it back as applied: the decider sees its own anchor.
    let facts = WireFacts {
        key: "k".to_owned(),
        stream: "k".to_owned(),
        state: "behind".to_owned(),
        reason: None,
        reason_ms: None,
        input: None,
        fed_from: vec!["ingest".to_owned()],
        samples: vec![WireSample {
            pts: 1,
            digest: 2,
            arrival_us: a.at_us,
        }],
        pcr_samples: vec![WireSample {
            pts: 3,
            digest: 4,
            arrival_us: a.at_us - 500_000,
        }],
        edge: None,
        floor_us: 1,
        max_us: 2,
        delay_us: None,
        target_delay_us: None,
        error_us: None,
        buffer_bytes: 0,
        applied: Some(WireApplied {
            generation: 9,
            anchor: a,
            next: None,
            pts_shift: -77,
        }),
        policy: WirePolicy {
            retarget: RetargetWire::Manual,
            raise_after_s: 61,
            tolerance_ms: 100,
        },
        counters: WireCounters::default(),
        applies_pts_shift: true,
    };
    let m = member_facts("n1", &clock, &facts);
    // The shift it applies and that it applies shifts at all come through (stage 3a).
    assert_eq!(m.applied.unwrap().pts_shift, -77);
    assert!(m.applies_pts_shift);
    let back = m.applied.unwrap().anchor;
    assert!((back.at_us - 1_010_000_000).abs() <= 1, "{back:?}");
    assert!((back.rate_ppb + 50_000).abs() <= 1, "{back:?}");
    // The two lists become one, oldest first, each sample with its kind.
    assert_eq!(m.samples.len(), 2);
    assert_eq!((m.samples[0].kind, m.samples[0].pts), (SampleKind::Pcr, 3));
    assert_eq!(
        (m.samples[1].kind, m.samples[1].pts),
        (SampleKind::Keyframe, 1)
    );
    assert!((m.samples[1].arrival_us - 1_010_000_000).abs() <= 1);
    assert!(m.fed());
    assert!(!m.policy.auto);
    assert_eq!(m.clock_bound_us, 200);
    assert_eq!(m.clock_drift_err_ppb, 2_000);
}

#[test]
fn unknown_fields_are_ignored_both_ways() {
    let r: ExchangeRequest = serde_json::from_str(
        r#"{ "term": 1, "clock_us": 5, "later": true,
             "plans": [ { "key": "k", "generation": 1, "stage": 3, "state": "aligned" } ] }"#,
    )
    .unwrap();
    assert_eq!(r.plans[0].key, "k");
    assert_eq!(r.page, 0);
    let a: ExchangeAnswer = serde_json::from_str(
        r#"{ "clock_us": 5, "new": [1], "facts": [ { "key": "k", "stream": "k", "state": "x",
             "floor_us": 1, "max_us": 2, "extra": {},
             "policy": { "retarget": "auto", "raise_after_s": 60, "tolerance_ms": 250, "more": 1 } } ] }"#,
    )
    .unwrap();
    assert!(!a.more);
    assert_eq!(a.facts[0].policy.raise_after_s, 60);
    // Facts of stage 1 have no PCR samples.
    assert!(a.facts[0].pcr_samples.is_empty());
}

#[test]
fn pcr_samples_travel_apart_from_keyframes() {
    // A channel sampled on its PCR grid: its samples never land in `samples`, the list a
    // decider of stage 1 reads as keyframes.
    let now = Now::take();
    let mut s = stream("radio", &now);
    let mut status = (*s.status).clone();
    for (i, sample) in status.facts.samples.iter_mut().enumerate() {
        if i >= 3 {
            sample.kind = SampleKind::Pcr;
        }
    }
    s.status = Arc::new(status);
    let wire = wire_facts(&now, &s);
    assert_eq!(
        wire.samples.iter().map(|w| w.pts).collect::<Vec<_>>(),
        vec![0, 90_000, 180_000]
    );
    // At most six of each kind, the newest.
    assert_eq!(wire.pcr_samples.len(), 5);
    assert_eq!(wire.pcr_samples[0].pts, 270_000);
    let json = serde_json::to_value(&wire).unwrap();
    assert_eq!(json["pcr_samples"].as_array().unwrap().len(), 5);
    // A stage 1 decider reads the same JSON: it sees the keyframes only.
    #[derive(serde::Deserialize)]
    struct Stage1 {
        samples: Vec<WireSample>,
    }
    let old: Stage1 = serde_json::from_value(json).unwrap();
    assert_eq!(old.samples.len(), 3);
    // Keyframes only: no `pcr_samples` field at all.
    let video = wire_facts(&now, &stream("video", &now));
    assert!(video.pcr_samples.is_empty());
    assert!(
        serde_json::to_value(&video)
            .unwrap()
            .get("pcr_samples")
            .is_none()
    );
}

/// A decider over a real loopback connection: the first page carries no plans (no clock
/// yet), then the plans follow in pages; the facts come back in the decider's clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_decider_exchanges_with_a_member_over_the_network() {
    let tmp = TempDir::new("align-exchange-net");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (api1, svc1) = node(tmp.path(), "n1", &url);
    let fake = Arc::new(FakeStreams::default());
    let now = Now::take();
    *fake.streams.lock().unwrap() = (0..300)
        .map(|i| stream(&format!("k{i:03}"), &now))
        .collect();
    svc1.align().set_streams(Some(fake.clone()));
    svc1.controller().believe("n0", 5);
    let router: Router = crate::cluster::peer_router(api1);
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let (_, n0) = node(tmp.path(), "n0", &url);
    let at_us = clock::now_us() + 20_000_000;
    let plans: Vec<Plan> = (0..300)
        .map(|i| Plan {
            key: format!("k{i:03}"),
            generation: 1,
            anchor: Some(Anchor {
                pts: 0,
                at_us,
                rate_ppb: 0,
            }),
            next: None,
            pts_shift: 0,
            state: AlignState::Aligned,
            reason: None,
            reason_ms: None,
            target_us: None,
            members: (0..8)
                .map(|n| MemberRow {
                    node: format!("node-{n}"),
                    state: AlignState::Aligned,
                    reason: None,
                    lag_us: Some(1),
                    delay_us: Some(2),
                    error_us: Some(3),
                    floor_us: None,
                    max_us: None,
                    present: true,
                    clock_bound_us: None,
                })
                .collect(),
        })
        .collect();
    let done = n0.align().exchange(&n0, "n1", 5, &plans).await.unwrap();
    assert!(done.pages >= 3, "{} pages", done.pages);
    assert_eq!(done.facts.len(), 300);
    assert!(done.facts.iter().all(|f| f.node == "n1"));
    // Same machine, same clock: the offset is about zero, within the bound.
    assert!(done.clock.offset_us.abs() <= done.clock.bound_us);
    let applied = fake.applied.lock().unwrap().clone();
    assert_eq!(applied.len(), 300);
    // The plans were converted with the clock of the first page: off by at most its bound
    // (half a loopback round trip of a debug build).
    let expected = Now::take();
    let want = expected.instant_of(at_us);
    for (_, s) in &applied {
        let at = s.unwrap().anchor.at;
        let off = if at > want { at - want } else { want - at };
        assert!(off < Duration::from_millis(100), "{off:?}");
    }
    // The facts' sample moments are in the decider's clock: off by at most the clock bound of
    // the exchange, plus 10 ms for the two readings of the clocks (a loaded machine can preempt
    // a thread between its monotonic and its wall-clock reading).
    let f = &done.facts[0];
    let first = f.samples[0].arrival_us - now.us;
    let bound = done.clock.bound_us + 10_000;
    assert!(
        (first - 2_000_000).abs() <= bound,
        "{first} us, allowed 2 s +- {bound} us"
    );
    // A second exchange while one is in flight is refused at once.
    n0.align()
        .links()
        .entry("n1".to_owned())
        .or_default()
        .in_flight = true;
    assert_eq!(
        n0.align().exchange(&n0, "n1", 5, &plans).await.unwrap_err(),
        ExchangeError::InFlight
    );
    n0.align().links().get_mut("n1").unwrap().in_flight = false;
    // A node that is not in the config.
    assert_eq!(
        n0.align().exchange(&n0, "n9", 5, &plans).await.unwrap_err(),
        ExchangeError::UnknownNode
    );
}

/// A node of an older version answers the route with a signed 404: it is unsupported and not
/// asked again for a while.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_without_the_route_is_unsupported() {
    let tmp = TempDir::new("align-exchange-404");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (api1, _svc1) = node(tmp.path(), "n1", &url);
    // The cluster routes of a node without alignment: everything is "unknown path".
    let routes: Router<ApiState> = Router::new()
        .fallback(|| async {
            crate::peer::refuse(StatusCode::NOT_FOUND, "not_found", "unknown path")
        })
        .layer(axum::middleware::from_fn_with_state(
            api1.clone(),
            crate::cluster::guard,
        ));
    let router = Router::new().nest(crate::cluster::PREFIX, routes.with_state(api1));
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = {
        let hits = Arc::clone(&hits);
        router.layer(axum::middleware::from_fn(
            move |req: Request, next: axum::middleware::Next| {
                let hits = Arc::clone(&hits);
                async move {
                    if req.uri().path() == PATH {
                        hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    next.run(req).await
                }
            },
        ))
    };
    tokio::spawn(async move {
        axum::serve(
            listener,
            counted.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let (_, n0) = node(tmp.path(), "n0", &url);
    assert_eq!(
        n0.align().exchange(&n0, "n1", 5, &[]).await.unwrap_err(),
        ExchangeError::Unsupported
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 1);
    // Not asked again within the retry time.
    assert_eq!(
        n0.align().exchange(&n0, "n1", 5, &[]).await.unwrap_err(),
        ExchangeError::Unsupported
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 1);
    // Once the retry time is over it is asked again.
    n0.align().links().get_mut("n1").unwrap().unsupported_until = Some(Instant::now());
    assert_eq!(
        n0.align().exchange(&n0, "n1", 5, &[]).await.unwrap_err(),
        ExchangeError::Unsupported
    );
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[test]
fn a_schedule_round_trips_through_the_wire() {
    let now = Now::take();
    let s = Schedule {
        generation: 4,
        anchor: CoreAnchor {
            pts: 7,
            at: now.instant + Duration::from_millis(1500),
            rate_ppb: -3,
        },
        pts_shift: 0,
        next: Some((
            99,
            CoreAnchor {
                pts: 7,
                at: now.instant + Duration::from_millis(2500),
                rate_ppb: -3,
            },
        )),
    };
    let wire = WirePlan {
        key: "k".to_owned(),
        generation: 4,
        anchor: Some(wire_of_core(&now, &s.anchor)),
        next: s.next.map(|(from, a)| WireNext {
            from_pts: from,
            anchor: wire_of_core(&now, &a),
        }),
        pts_shift: 0,
        state: String::new(),
        reason: None,
        reason_ms: None,
        target_us: None,
        members: Vec::new(),
    };
    assert_eq!(wire.anchor.unwrap().at_us, now.us + 1_500_000);
    assert_eq!(schedule_of(&now, &wire), Some(s));
}

/// The config of node `own` of a hot-standby pair of n0 and n1 (no controller).
fn pair_config(dir: &std::path::Path, own: &str) -> ConfigStore {
    let peer = if own == "n0" { "n1" } else { "n0" };
    let path = dir.join(format!("pair-{own}.json"));
    std::fs::write(
        &path,
        format!(
            r#"{{ "version": 1, "settings": {{ "data_dir": "{}" }},
                "http": {{ "listeners": [ {{ "bind": "127.0.0.1:8000" }},
                                          {{ "bind": "127.0.0.1:9000", "roles": ["cluster"] }} ] }},
                "cluster": {{ "id": "{own}", "secret": "{SECRET}", "allow_plaintext": true,
                    "standby": {{ "peer": "{peer}" }},
                    "nodes": [ {{ "id": "n0", "url": "http://127.0.0.1:7", "roles": ["ingest"] }},
                               {{ "id": "n1", "url": "http://127.0.0.1:19", "roles": ["ingest"] }} ] }} }}"#,
            dir.join(format!("pair-data-{own}")).display()
        ),
    )
    .unwrap();
    ConfigStore::open(&path).unwrap()
}

/// An API state of node `own` of the pair with its cluster service.
fn pair_node(dir: &std::path::Path, own: &str) -> (ApiState, ClusterService) {
    let store = pair_config(dir, own);
    let cluster = store.config().cluster.clone().unwrap();
    let svc = ClusterService::new(&store, &cluster).unwrap();
    let sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let runtime = RuntimeRegistry::new(sup.view(), SessionRegistry::new());
    let (api, _commands) = ApiState::new(
        runtime,
        store,
        LogBuffer::new(100),
        CancellationToken::new(),
    );
    api.set_cluster(svc.clone());
    (api, svc)
}

/// A heartbeat report of n0 with `role` (sequence `seq` of one incarnation); a passive n0
/// handed the role over by hand (a switch).
fn n0_report(role: StandbyRole, seq: u64) -> StandbyReport {
    StandbyReport {
        id: "n0".to_owned(),
        role,
        priority: 100,
        yielded: role == StandbyRole::Passive,
        wants_preempt: false,
        incarnation: 1,
        seq,
        settled: true,
    }
}

use crate::cluster::align::runtime::Who;
use crate::cluster::standby_machine::{Report as StandbyReport, Role as StandbyRole};

#[tokio::test]
async fn a_standby_pair_hears_only_its_active_peer_while_passive_itself() {
    let tmp = TempDir::new("align-exchange-pair");
    let (api, svc) = pair_node(tmp.path(), "n1");
    let (_, n0) = pair_node(tmp.path(), "n0");
    let fake = Arc::new(FakeStreams::default());
    let now = Now::take();
    *fake.streams.lock().unwrap() = vec![stream("news", &now)];
    svc.align().set_streams(Some(fake.clone()));
    let sb = svc.standby().unwrap().clone();
    let at_us = Now::take().us;
    let body = request(1, 0, vec![plan_for("news", at_us)]);

    // Not heard yet: the peer is not known to be active.
    let r = run(&api, signed(&n0, "n0", &body)).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(json(r).await["error"]["code"], "not_decider");
    assert_eq!(Who::of(&svc), None, "a starting node does not decide");

    // n0 says it is active: n1 becomes passive and takes n0's plans (a pair has no
    // controller to ask).
    sb.on_heartbeat(n0_report(StandbyRole::Active, 1), None);
    assert_eq!(sb.role(), StandbyRole::Passive);
    assert_eq!(Who::of(&svc), None, "a passive node does not decide");
    let r = run(&api, signed(&n0, "n0", &body)).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(fake.applied.lock().unwrap().len(), 1);
    assert_eq!(svc.align().heard().unwrap().from, "n0");

    // n0 is passive now (a switch): n1 takes the role and decides, and refuses n0's plans
    // (an exchange that was under way during the switch).
    sb.on_heartbeat(n0_report(StandbyRole::Passive, 2), None);
    assert_eq!(sb.role(), StandbyRole::Active);
    let Some(Who::PairActive(stint)) = Who::of(&svc) else {
        panic!("the active node of a pair decides");
    };
    let r = run(&api, signed(&n0, "n0", &body)).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(json(r).await["error"]["code"], "not_decider");
    assert_eq!(
        fake.applied.lock().unwrap().len(),
        1,
        "nothing more applied"
    );
    // The stint names this time of being active: the same until the role changes.
    assert_eq!(Who::of(&svc), Some(Who::PairActive(stint)));
}
