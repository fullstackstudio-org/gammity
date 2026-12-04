//! Tests of the `output.resolve` resolver against a scripted hook on loopback.
#![allow(clippy::needless_pass_by_value)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::ConfigStore;
use gammity_config::model::OutputResolveHook;
use gammity_core::{
    AddressGuard, OutputResolveKind, OutputResolveOutcome, OutputResolveReason,
    OutputResolveRequest, OutputResolver, ResolvedPushAuth, ResolvedPushTarget, TargetOrigin,
};
use serde_json::{Value, json};

use super::HookSet;
use super::output_resolve::{HookOutputResolver, check_answer};
use super::tests::{Reply, Server};

const RTMP: &str = "rtmp://live.example.net/app";
const SRT: &str = "srt://push.example.net:9000";
const HTTP_PUSH: &str = "https://ingest.example.net/x.ts?sig=configured-secret";
const HLS: &str = "https://origin.example.net/h/";

/// A config with one bound output of every push type, in a temporary file.
struct Setup {
    dir: std::path::PathBuf,
    resolver: HookOutputResolver,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn setup(tag: &str, hook_url: &str, extra: Value) -> Setup {
    let dir = std::env::temp_dir().join(format!(
        "gammity-output-resolve-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut hook = json!({ "type": "output_resolve", "id": "vault", "url": hook_url });
    if let (Some(o), Value::Object(e)) = (hook.as_object_mut(), extra) {
        o.extend(e);
    }
    let bind = json!({ "hook": "vault", "params": { "channel": "news-hd" } });
    let config = json!({
        "version": 1,
        "hooks": { "endpoints": [hook] },
        "streams": [ { "id": "news",
            "inputs": [ { "type": "http", "id": "main", "url": "http://src.example.net/x.ts" } ],
            "outputs": [
                { "id": "yt", "type": "rtmp", "url": RTMP, "key": "configured-key", "resolve": bind },
                { "id": "srt", "type": "srt", "mode": "caller", "host": "push.example.net",
                  "port": 9000, "resolve": bind },
                { "id": "ts", "type": "http_push", "url": HTTP_PUSH, "resolve": bind },
                { "id": "hls", "type": "hls", "push": { "url": HLS, "resolve": bind } }
            ] } ]
    });
    let path = dir.join("gammity.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let store = ConfigStore::open(&path).unwrap();
    Setup {
        dir,
        resolver: HookOutputResolver::new(store, Arc::new(HookSet::default())),
    }
}

fn request_for(kind: OutputResolveKind, reason: OutputResolveReason) -> OutputResolveRequest {
    let (output, url) = match kind {
        OutputResolveKind::Rtmp => ("yt", RTMP),
        OutputResolveKind::Srt => ("srt", SRT),
        OutputResolveKind::HttpPush => ("ts", HTTP_PUSH),
        OutputResolveKind::Hls | OutputResolveKind::Dash => ("hls", HLS),
    };
    OutputResolveRequest {
        hook: "vault".into(),
        stream: "news".into(),
        output: output.into(),
        kind,
        url: url.into(),
        params: BTreeMap::from([("channel".into(), "news-hd".into())]),
        reason,
        attempt: 3,
        status: (reason == OutputResolveReason::Rejected).then_some(401),
    }
}

fn request(reason: OutputResolveReason) -> OutputResolveRequest {
    request_for(OutputResolveKind::Rtmp, reason)
}

fn key_answer(ttl: Value) -> Reply {
    Reply::new(
        200,
        json!({ "key": "vault-key-1", "ttl_s": ttl }).to_string(),
    )
}

fn resolved(outcome: &OutputResolveOutcome) -> (Arc<ResolvedPushTarget>, TargetOrigin) {
    match outcome {
        OutputResolveOutcome::Resolved(t) => (Arc::clone(t), t.origin),
        other => panic!("expected a target, got {other:?}"),
    }
}

fn def(extra: Value) -> OutputResolveHook {
    let mut v = json!({ "id": "vault", "url": "http://127.0.0.1:9/" });
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    serde_json::from_value(v).unwrap()
}

/// `check_answer` of `answer` for a `kind` output, with `allowed_hosts`.
fn check(
    kind: OutputResolveKind,
    allowed: &[&str],
    answer: Value,
) -> Result<Option<(ResolvedPushTarget, Duration)>, String> {
    let def = def(json!({ "allowed_hosts": allowed }));
    let r = request_for(kind, OutputResolveReason::Start);
    check_answer(answer.to_string().as_bytes(), &def, &r)
}

fn target(kind: OutputResolveKind, allowed: &[&str], answer: Value) -> ResolvedPushTarget {
    check(kind, allowed, answer).unwrap().expect("an opinion").0
}

fn err(kind: OutputResolveKind, allowed: &[&str], answer: Value) -> String {
    check(kind, allowed, answer).unwrap_err()
}

// ---- the engine -------------------------------------------------------------------------

#[tokio::test]
async fn the_request_carries_the_binding_with_the_address_redacted() {
    let srv = Server::fixed(key_answer(json!(0))).await;
    let s = setup("body", &srv.url(), json!({}));
    s.resolver
        .resolve(request_for(
            OutputResolveKind::HttpPush,
            OutputResolveReason::Rejected,
        ))
        .await;
    let body = srv.seen()[0].json();
    assert_eq!(body["hook"], "output.resolve");
    assert_eq!(body["stream"], "news");
    assert_eq!(body["output"], "ts");
    assert_eq!(body["type"], "http_push");
    assert_eq!(body["url"], "https://ingest.example.net/x.ts?sig=***");
    assert_eq!(body["params"], json!({ "channel": "news-hd" }));
    assert_eq!(body["reason"], "rejected");
    assert_eq!(body["attempt"], 3);
    assert_eq!(body["status"], 401);
    assert!(!body.to_string().contains("configured-secret"));
}

#[tokio::test]
async fn answers_are_cached_for_their_ttl() {
    let srv = Server::fixed(key_answer(json!(1))).await;
    let s = setup("cache", &srv.url(), json!({}));
    let first = s
        .resolver
        .resolve(request(OutputResolveReason::Start))
        .await;
    let (t, origin) = resolved(&first);
    assert_eq!(origin, TargetOrigin::Fresh);
    assert!(t.valid_until.is_some());
    assert_eq!(t.key.as_deref(), Some("vault-key-1"));
    let second = s
        .resolver
        .resolve(request(OutputResolveReason::Reconnect))
        .await;
    assert_eq!(resolved(&second).1, TargetOrigin::Cached);
    assert_eq!(srv.seen().len(), 1);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let third = s
        .resolver
        .resolve(request(OutputResolveReason::Reconnect))
        .await;
    assert_eq!(resolved(&third).1, TargetOrigin::Fresh);
    assert_eq!(srv.seen().len(), 2);
    // A test call skips the cache and the rate limit.
    s.resolver.resolve(request(OutputResolveReason::Test)).await;
    assert_eq!(srv.seen().len(), 3);
}

#[tokio::test]
async fn concurrent_requests_share_one_call() {
    let srv = Server::fixed(key_answer(json!(0)).delayed(Duration::from_millis(300))).await;
    let s = Arc::new(setup("flight", &srv.url(), json!({})));
    let calls: Vec<_> = (0..5)
        .map(|_| {
            let s = Arc::clone(&s);
            tokio::spawn(async move {
                s.resolver
                    .resolve(request(OutputResolveReason::Start))
                    .await
            })
        })
        .collect();
    for c in calls {
        assert!(matches!(
            c.await.unwrap(),
            OutputResolveOutcome::Resolved(_)
        ));
    }
    assert_eq!(srv.seen().len(), 1);
}

#[tokio::test]
async fn a_failing_hook_serves_stale_but_never_after_rejected() {
    // One answer with a TTL of 1 s, then failures.
    let srv = Server::start(|n| {
        if n == 0 {
            key_answer(json!(1))
        } else {
            Reply::new(500, "")
        }
    })
    .await;
    let s = setup("stale", &srv.url(), json!({ "max_stale_s": 3600 }));
    s.resolver
        .resolve(request(OutputResolveReason::Start))
        .await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let stale = s
        .resolver
        .resolve(request(OutputResolveReason::Reconnect))
        .await;
    assert_eq!(resolved(&stale).1, TargetOrigin::Stale);
    // The destination refused the key: the hook is asked, the refused key is not handed out
    // again (not stale, not from the rate limit, not later).
    let rejected = s
        .resolver
        .resolve(request(OutputResolveReason::Rejected))
        .await;
    assert!(
        matches!(rejected, OutputResolveOutcome::Unavailable { .. }),
        "{rejected:?}"
    );
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let later = s
        .resolver
        .resolve(request(OutputResolveReason::Reconnect))
        .await;
    let OutputResolveOutcome::Unavailable { reason } = later else {
        panic!("expected no destination, got {later:?}");
    };
    assert!(reason.contains("unexpected HTTP status 500"), "{reason}");
    assert!(!reason.contains("vault-key"), "{reason}");
}

#[tokio::test]
async fn both_on_error_values() {
    let srv = Server::fixed(Reply::new(503, "")).await;
    let s = setup("fail", &srv.url(), json!({}));
    assert!(matches!(
        s.resolver
            .resolve(request(OutputResolveReason::Start))
            .await,
        OutputResolveOutcome::Unavailable { .. }
    ));
    let s = setup(
        "configured",
        &srv.url(),
        json!({ "on_error": "configured" }),
    );
    assert!(matches!(
        s.resolver
            .resolve(request(OutputResolveReason::Start))
            .await,
        OutputResolveOutcome::Configured
    ));
}

#[tokio::test]
async fn refusal_no_opinion_and_disabled() {
    let srv = Server::fixed(Reply::new(403, r#"{"reason":"channel not licensed"}"#)).await;
    let s = setup("refused", &srv.url(), json!({ "on_error": "configured" }));
    // A 4xx is a refusal: no destination, whatever `on_error` says.
    let OutputResolveOutcome::Unavailable { reason } = s
        .resolver
        .resolve(request(OutputResolveReason::Start))
        .await
    else {
        panic!("expected no destination");
    };
    assert!(reason.contains("channel not licensed"), "{reason}");
    let srv = Server::fixed(Reply::new(204, "")).await;
    let s = setup("noopinion", &srv.url(), json!({}));
    assert!(matches!(
        s.resolver
            .resolve(request(OutputResolveReason::Start))
            .await,
        OutputResolveOutcome::Configured
    ));
    // An answer without a field of the output type is no opinion too.
    let srv = Server::fixed(Reply::new(200, r#"{"streamid":"x","ttl_s":60}"#)).await;
    let s = setup("nofield", &srv.url(), json!({}));
    assert!(matches!(
        s.resolver
            .resolve(request(OutputResolveReason::Start))
            .await,
        OutputResolveOutcome::Configured
    ));
    let srv = Server::fixed(key_answer(json!(0))).await;
    let s = setup("disabled", &srv.url(), json!({ "enabled": false }));
    assert!(matches!(
        s.resolver
            .resolve(request(OutputResolveReason::Start))
            .await,
        OutputResolveOutcome::Configured
    ));
    assert!(srv.seen().is_empty());
}

#[tokio::test]
async fn an_answer_for_another_host_is_a_failure_that_names_the_rule() {
    let srv = Server::fixed(Reply::new(
        200,
        r#"{"url":"rtmp://evil.example.org/app","key":"leak-key"}"#,
    ))
    .await;
    let s = setup("otherhost", &srv.url(), json!({}));
    let OutputResolveOutcome::Unavailable { reason } = s
        .resolver
        .resolve(request(OutputResolveReason::Start))
        .await
    else {
        panic!("expected no destination");
    };
    assert!(reason.contains("configured host"), "{reason}");
    assert!(!reason.contains("evil"), "{reason}");
    assert!(!reason.contains("leak-key"), "{reason}");
}

#[tokio::test]
async fn an_unknown_or_wrong_hook_fails_closed() {
    let srv = Server::fixed(key_answer(json!(0))).await;
    let s = setup("unknown", &srv.url(), json!({}));
    let mut r = request(OutputResolveReason::Start);
    r.hook = "nope".into();
    assert!(matches!(
        s.resolver.resolve(r).await,
        OutputResolveOutcome::Unavailable { .. }
    ));
}

// ---- the answer checks ------------------------------------------------------------------

#[test]
fn every_answer_shape_per_kind() {
    use OutputResolveKind::{Dash, Hls, HttpPush, Rtmp, Srt};
    // RTMP: url and key; other fields ignored.
    let t = target(
        Rtmp,
        &[],
        json!({ "url": "rtmps://live.example.net/app2", "key": "k",
                "streamid": "ignored", "headers": { "Host": "ignored" }, "auth": 5 }),
    );
    assert_eq!(t.url.as_deref(), Some("rtmps://live.example.net/app2"));
    assert_eq!(t.key.as_deref(), Some("k"));
    assert!(t.streamid.is_none() && t.headers.is_empty() && t.auth.is_none());
    assert!(t.same_host);
    // SRT: url, streamid and passphrase.
    let t = target(
        Srt,
        &[],
        json!({ "url": "srt://push.example.net:9001", "streamid": "#!::r=live,m=publish",
                "passphrase": "0123456789abcdef", "key": "ignored" }),
    );
    assert_eq!(t.url.as_deref(), Some("srt://push.example.net:9001"));
    assert_eq!(t.streamid.as_deref(), Some("#!::r=live,m=publish"));
    assert_eq!(t.passphrase.as_deref(), Some("0123456789abcdef"));
    assert!(t.key.is_none());
    // The HTTP push family: url, headers and auth.
    for kind in [HttpPush, Hls, Dash] {
        let t = target(
            kind,
            &[],
            json!({ "url": format!("https://{}/other/", host_of(kind)),
                    "headers": { "X-Tenant": "a" },
                    "auth": { "type": "bearer", "token": "t" }, "key": "ignored" }),
        );
        assert!(t.url.is_some(), "{kind:?}");
        assert_eq!(t.headers, vec![("X-Tenant".to_owned(), "a".to_owned())]);
        assert_eq!(t.auth, Some(ResolvedPushAuth::Bearer { token: "t".into() }));
        assert!(t.key.is_none());
    }
    let basic = target(
        HttpPush,
        &[],
        json!({ "auth": { "type": "basic", "username": "u", "password": "p" } }),
    );
    assert_eq!(
        basic.auth,
        Some(ResolvedPushAuth::Basic {
            username: "u".into(),
            password: "p".into()
        })
    );
    let sigv4 = target(
        Hls,
        &[],
        json!({ "auth": { "type": "sigv4", "access_key": "AK", "secret_key": "SK",
                          "session_token": "ST", "region": "eu-west-1" } }),
    );
    assert_eq!(
        sigv4.auth,
        Some(ResolvedPushAuth::Sigv4 {
            access_key: "AK".into(),
            secret_key: "SK".into(),
            session_token: Some("ST".into()),
            region: Some("eu-west-1".into()),
            service: None,
        })
    );
}

fn host_of(kind: OutputResolveKind) -> &'static str {
    match kind {
        OutputResolveKind::HttpPush => "ingest.example.net",
        _ => "origin.example.net",
    }
}

#[test]
fn partial_answers_keep_the_configured_rest() {
    // `key` only: the configured address.
    let t = target(OutputResolveKind::Rtmp, &[], json!({ "key": "k2" }));
    assert!(t.url.is_none());
    assert!(t.same_host);
    assert_eq!(t.guard, AddressGuard::any());
    assert_eq!(t.host_label(RTMP), "live.example.net");
    // `auth` only, with an expiry (an STS hook).
    let at = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(600);
    let (t, ttl) = check(
        OutputResolveKind::Dash,
        &[],
        json!({ "auth": { "type": "sigv4", "access_key": "AK", "secret_key": "SK",
                          "session_token": "ST" },
                "expires_at": at.to_string() }),
    )
    .unwrap()
    .unwrap();
    assert!(t.url.is_none() && t.headers.is_empty());
    assert!(matches!(t.auth, Some(ResolvedPushAuth::Sigv4 { .. })));
    assert!(
        ttl > Duration::from_secs(590) && ttl <= Duration::from_secs(600),
        "{ttl:?}"
    );
    assert!(t.valid_until.is_some());
}

#[test]
fn ttl_from_ttl_s_and_expires_at() {
    use OutputResolveKind::Rtmp;
    let ttl = |answer: Value| check(Rtmp, &[], answer).unwrap().unwrap().1;
    let in_s = |s: i64| (jiff::Timestamp::now() + jiff::SignedDuration::from_secs(s)).to_string();
    // The earlier of the two counts.
    let t = ttl(json!({ "key": "k", "ttl_s": 30, "expires_at": in_s(600) }));
    assert_eq!(t, Duration::from_secs(30));
    let t = ttl(json!({ "key": "k", "ttl_s": 3600, "expires_at": in_s(120) }));
    assert!(
        t > Duration::from_secs(110) && t <= Duration::from_secs(120),
        "{t:?}"
    );
    // Clamped to 0..=86400.
    assert_eq!(
        ttl(json!({ "key": "k", "ttl_s": 999_999 })),
        Duration::from_secs(86_400)
    );
    assert_eq!(ttl(json!({ "key": "k", "ttl_s": -5 })), Duration::ZERO);
    assert_eq!(
        ttl(json!({ "key": "k", "expires_at": in_s(10 * 86_400) })),
        Duration::from_secs(86_400)
    );
    // In the past: not cached.
    let (t, d) = check(Rtmp, &[], json!({ "key": "k", "expires_at": in_s(-60) }))
        .unwrap()
        .unwrap();
    assert_eq!(d, Duration::ZERO);
    assert!(t.valid_until.is_none());
    // Neither: the hook's `cache_s`.
    let def = def(json!({ "cache_s": 60 }));
    let r = request_for(Rtmp, OutputResolveReason::Start);
    let (_, d) = check_answer(br#"{"key":"k"}"#, &def, &r).unwrap().unwrap();
    assert_eq!(d, Duration::from_secs(60));
    assert!(err(Rtmp, &[], json!({ "key": "k", "expires_at": "tomorrow" })).contains("RFC 3339"));
    assert!(err(Rtmp, &[], json!({ "key": "k", "ttl_s": "60" })).contains("ttl_s"));
}

#[test]
fn the_host_rule() {
    use OutputResolveKind::{HttpPush, Rtmp, Srt};
    // Another host is refused without `allowed_hosts`.
    assert!(
        err(Rtmp, &[], json!({ "url": "rtmp://other.example.net/app" }))
            .contains("not the configured host")
    );
    assert!(
        err(Srt, &[], json!({ "url": "srt://203.0.113.9:9000" }))
            .contains("not the configured host")
    );
    // The configured host may change port, path and query, and keep or add TLS.
    let t = target(
        HttpPush,
        &[],
        json!({ "url": "https://INGEST.example.net:8080/y.ts?sig=new" }),
    );
    assert!(t.same_host);
    assert_eq!(t.guard, AddressGuard::any());
    let mut r = request_for(Rtmp, OutputResolveReason::Start);
    r.url = "rtmp://live.example.net/app".into();
    let (t, _) = check_answer(
        br#"{"url":"rtmps://live.example.net/app"}"#,
        &def(json!({})),
        &r,
    )
    .unwrap()
    .unwrap();
    assert!(t.same_host);
    // Dropping TLS on the configured host is refused: the configured credentials would go
    // in the clear.
    assert!(
        err(
            HttpPush,
            &[],
            json!({ "url": "http://ingest.example.net/y.ts" })
        )
        .contains("drops the TLS")
    );
    let mut r = request_for(Rtmp, OutputResolveReason::Start);
    r.url = "rtmps://live.example.net/app".into();
    let refused = check_answer(
        br#"{"url":"rtmp://live.example.net/app","key":"k"}"#,
        &def(json!({})),
        &r,
    )
    .unwrap_err();
    assert!(refused.contains("drops the TLS"), "{refused}");
    // Listed in allowed_hosts it is allowed, as another host: without the configured
    // credentials.
    let t = target(
        HttpPush,
        &["ingest.example.net"],
        json!({ "url": "http://ingest.example.net/y.ts" }),
    );
    assert!(!t.same_host);
    // Accepted with a matching entry; a named entry may resolve anywhere, a pattern match
    // gets the strict guard.
    let t = target(
        Rtmp,
        &["*.cdn.example.net"],
        json!({ "url": "rtmp://e7.cdn.example.net/app" }),
    );
    assert!(!t.same_host);
    assert_eq!(t.guard, AddressGuard::strict());
    let t = target(
        Rtmp,
        &["edge.example.net"],
        json!({ "url": "rtmp://edge.example.net/app" }),
    );
    assert_eq!(t.guard, AddressGuard::any());
    assert!(
        err(
            Rtmp,
            &["*.cdn.example.net"],
            json!({ "url": "rtmp://evil.example.org/app" })
        )
        .contains("not in allowed_hosts")
    );
    // Metadata and local addresses are refused, also under a lone `*`.
    for allowed in [&[][..], &["*"][..], &["*.cdn.example.net"][..]] {
        for url in [
            "http://169.254.169.254/latest/",
            "http://localhost/x",
            "http://127.0.0.1:8080/x",
            "http://[::1]/x",
        ] {
            assert!(
                err(HttpPush, allowed, json!({ "url": url })).contains("allowed_hosts"),
                "{url} {allowed:?}"
            );
        }
    }
    // `*` lets any other host through (the config check warns about it).
    let t = target(Rtmp, &["*"], json!({ "url": "rtmp://any.example.org/app" }));
    assert!(!t.same_host);
    assert_eq!(t.guard, AddressGuard::strict());
    // Listed explicitly, a local address is fine.
    let t = target(
        HttpPush,
        &["localhost", "169.254.169.254"],
        json!({ "url": "http://localhost:8080/x" }),
    );
    assert_eq!(t.guard, AddressGuard::any());
    assert!(
        target(
            HttpPush,
            &["169.254.169.254"],
            json!({ "url": "http://169.254.169.254/x" })
        )
        .guard
            == AddressGuard::any()
    );
}

#[test]
fn a_configured_local_destination_keeps_working() {
    // Loopback test servers and the like: the configured host is the operator's choice.
    let def = def(json!({}));
    let mut r = request_for(OutputResolveKind::Rtmp, OutputResolveReason::Start);
    r.url = "rtmp://127.0.0.1:1935/live".into();
    let (t, _) = check_answer(
        br#"{"url":"rtmp://127.0.0.1:1936/live","key":"k"}"#,
        &def,
        &r,
    )
    .unwrap()
    .unwrap();
    assert!(t.same_host);
    assert_eq!(t.guard, AddressGuard::any());
}

#[test]
fn schemes_sizes_and_shapes() {
    use OutputResolveKind::{Dash, Hls, HttpPush, Rtmp, Srt};
    assert!(
        err(Rtmp, &[], json!({ "url": "https://live.example.net/app" })).contains("rtmp or rtmps")
    );
    assert!(err(Srt, &[], json!({ "url": "udp://push.example.net:9000" })).contains("srt"));
    assert!(err(Srt, &[], json!({ "url": "srt://push.example.net" })).contains("srt://host:port"));
    assert!(
        err(Hls, &[], json!({ "url": "rtmp://origin.example.net/h/" })).contains("http or https")
    );
    let long = format!("https://ingest.example.net/{}", "x".repeat(5000));
    assert!(err(HttpPush, &[], json!({ "url": long })).contains("longer than 4096"));
    assert!(err(Rtmp, &[], json!({ "url": 5 })).contains("`url`"));
    assert!(err(Rtmp, &[], json!([1, 2])).contains("JSON object"));
    assert!(err(Rtmp, &[], json!({ "key": 5 })).contains("`key`"));
    assert!(err(Srt, &[], json!({ "passphrase": "short" })).contains("10 to 79"));
    assert!(err(Srt, &[], json!({ "streamid": "x".repeat(513) })).contains("streamid"));
    // Headers: limit, deny list, and `Authorization` only without `auth`.
    let many: serde_json::Map<String, Value> =
        (0..17).map(|i| (format!("X-H{i}"), json!("v"))).collect();
    assert!(err(Dash, &[], json!({ "headers": many })).contains("more than 16 headers"));
    for header in [
        "Host",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Upgrade",
        "Proxy-Authorization",
    ] {
        assert!(
            err(HttpPush, &[], json!({ "headers": { header: "v" } })).contains("may not be set"),
            "{header}"
        );
    }
    assert!(err(HttpPush, &[], json!({ "headers": { "X-A": "a\r\nb" } })).contains("not valid"));
    let ok = target(
        HttpPush,
        &[],
        json!({ "headers": { "Authorization": "Bearer t" } }),
    );
    assert_eq!(ok.headers.len(), 1);
    assert!(
        err(
            HttpPush,
            &[],
            json!({ "headers": { "authorization": "Bearer t" },
                    "auth": { "type": "bearer", "token": "t" } })
        )
        .contains("together with `auth`")
    );
    // `auth` shapes.
    for (auth, rule) in [
        (json!("bearer"), "must be an object"),
        (json!({ "type": "digest" }), "bearer, basic or sigv4"),
        (json!({ "token": "t" }), "bearer, basic or sigv4"),
        (json!({ "type": "bearer" }), "auth.token"),
        (json!({ "type": "bearer", "token": "" }), "auth.token"),
        (json!({ "type": "bearer", "token": "a\nb" }), "auth.token"),
        (
            json!({ "type": "bearer", "token": "t", "password": "p" }),
            "no field `password`",
        ),
        (json!({ "type": "basic", "username": "u" }), "auth.password"),
        (
            json!({ "type": "basic", "username": "u:x", "password": "p" }),
            "`:`",
        ),
        (
            json!({ "type": "sigv4", "access_key": "AK" }),
            "auth.secret_key",
        ),
        (
            json!({ "type": "sigv4", "access_key": "AK", "secret_key": "SK", "sessionToken": "x" }),
            "no field `sessionToken`",
        ),
        (
            json!({ "type": "sigv4", "access_key": "AK", "secret_key": "SK", "region": "eu west" }),
            "auth.region",
        ),
    ] {
        let e = err(HttpPush, &[], json!({ "auth": auth }));
        assert!(e.contains(rule), "{auth}: {e}");
    }
}

#[test]
fn rule_messages_and_debug_hold_no_secret() {
    use OutputResolveKind::{HttpPush, Rtmp};
    for (kind, answer) in [
        (
            Rtmp,
            json!({ "url": "rtmp://s3cr3t.example.org/app", "key": "s3cr3t" }),
        ),
        (HttpPush, json!({ "headers": { "X-A": "s3cr3t\n" } })),
        (
            HttpPush,
            json!({ "auth": { "type": "bearer", "token": "s3cr3t", "x": "s3cr3t" } }),
        ),
    ] {
        let e = err(kind, &[], answer);
        assert!(!e.contains("s3cr3t"), "{e}");
    }
    let t = target(
        HttpPush,
        &[],
        json!({ "url": "https://ingest.example.net/x.ts?sig=s3cr3t",
                "headers": { "X-Key": "s3cr3t" },
                "auth": { "type": "sigv4", "access_key": "s3cr3t", "secret_key": "s3cr3t",
                          "session_token": "s3cr3t" } }),
    );
    let text = format!("{t:?}");
    assert!(!text.contains("s3cr3t"), "{text}");
    assert!(text.contains("ingest.example.net"), "{text}");
    let text = format!("{:?}", OutputResolveOutcome::Resolved(Arc::new(t)));
    assert!(!text.contains("s3cr3t"), "{text}");
}
