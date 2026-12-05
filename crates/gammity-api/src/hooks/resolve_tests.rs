//! Tests of the `input.resolve` resolver against a scripted hook on loopback.
#![allow(clippy::needless_pass_by_value)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_config::ConfigStore;
use gammity_config::model::InputResolveHook;
use gammity_core::{
    InputResolver, ResolveKind, ResolveOutcome, ResolveReason, ResolveRequest, TargetOrigin,
};
use serde_json::{Value, json};

use super::HookSet;
use super::resolve::{HookResolver, check_answer};
use super::tests::{Reply, Server};

const CONFIGURED: &str = "https://origin.example.net/live/news.m3u8?token=configured-secret";

/// A config with one bound input, in a temporary file.
struct Setup {
    dir: std::path::PathBuf,
    resolver: HookResolver,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn setup(tag: &str, hook_url: &str, extra: Value) -> Setup {
    let dir = std::env::temp_dir().join(format!("gammity-resolve-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut hook = json!({ "type": "input_resolve", "id": "provider", "url": hook_url });
    if let (Some(o), Value::Object(e)) = (hook.as_object_mut(), extra) {
        o.extend(e);
    }
    let config = json!({
        "version": 1,
        "hooks": { "endpoints": [hook] },
        "streams": [ { "id": "news", "inputs": [
            { "type": "hls", "id": "main", "url": CONFIGURED,
              "resolve": { "hook": "provider", "params": { "channel": "news-hd" } } }
        ] } ]
    });
    let path = dir.join("gammity.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let store = ConfigStore::open(&path).unwrap();
    Setup {
        dir,
        resolver: HookResolver::new(store, Arc::new(HookSet::default())),
    }
}

fn request(reason: ResolveReason) -> ResolveRequest {
    ResolveRequest {
        hook: "provider".into(),
        stream: "news".into(),
        input: "main".into(),
        kind: ResolveKind::Hls,
        url: CONFIGURED.into(),
        params: BTreeMap::from([("channel".into(), "news-hd".into())]),
        reason,
        attempt: 2,
        status: (reason == ResolveReason::Rejected).then_some(403),
    }
}

fn answer(ttl: Value) -> Reply {
    Reply::new(
        200,
        json!({ "url": "https://edge7.cdn.example.net/live/news.m3u8?token=t1", "ttl_s": ttl })
            .to_string(),
    )
}

fn resolved(outcome: &ResolveOutcome) -> (String, TargetOrigin) {
    match outcome {
        ResolveOutcome::Resolved(t) => (t.url.clone(), t.origin),
        other => panic!("expected a target, got {other:?}"),
    }
}

#[tokio::test]
async fn the_request_carries_the_binding_with_the_address_redacted() {
    let srv = Server::fixed(answer(json!(0))).await;
    let s = setup("body", &srv.url(), json!({}));
    s.resolver.resolve(request(ResolveReason::Rejected)).await;
    let body = srv.seen()[0].json();
    assert_eq!(body["hook"], "input.resolve");
    assert_eq!(body["stream"], "news");
    assert_eq!(body["input"], "main");
    assert_eq!(body["type"], "hls");
    assert_eq!(
        body["url"],
        "https://origin.example.net/live/news.m3u8?token=***"
    );
    assert_eq!(body["params"], json!({ "channel": "news-hd" }));
    assert_eq!(body["reason"], "rejected");
    assert_eq!(body["attempt"], 2);
    assert_eq!(body["status"], 403);
}

#[tokio::test]
async fn answers_are_cached_for_their_ttl() {
    let srv = Server::fixed(answer(json!(1))).await;
    let s = setup("cache", &srv.url(), json!({}));
    let first = s.resolver.resolve(request(ResolveReason::Start)).await;
    assert_eq!(resolved(&first).1, TargetOrigin::Fresh);
    let ResolveOutcome::Resolved(t) = &first else {
        unreachable!()
    };
    assert!(t.valid_until.is_some());
    let second = s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    assert_eq!(resolved(&second).1, TargetOrigin::Cached);
    assert_eq!(srv.seen().len(), 1);
    // The cache does not answer a refusal of the address or a probe.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let third = s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    assert_eq!(resolved(&third).1, TargetOrigin::Fresh);
    assert_eq!(srv.seen().len(), 2);
    s.resolver.resolve(request(ResolveReason::Probe)).await;
    assert_eq!(srv.seen().len(), 3);
}

#[test]
fn ttl_is_clamped() {
    let def = def(json!({}));
    let check = |ttl: Value| {
        let body = json!({ "url": "https://a.example.net/x", "ttl_s": ttl }).to_string();
        check_answer(body.as_bytes(), &def, &request(ResolveReason::Start)).unwrap()
    };
    assert_eq!(check(json!(999_999)).1, Duration::from_secs(86_400));
    assert_eq!(check(json!(-5)).1, Duration::ZERO);
    assert!(check(json!(0)).0.valid_until.is_none());
    // Without `ttl_s` the hook's `cache_s` applies.
    let def = self::def(json!({ "cache_s": 60 }));
    let body = json!({ "url": "https://a.example.net/x" }).to_string();
    assert_eq!(
        check_answer(body.as_bytes(), &def, &request(ResolveReason::Start))
            .unwrap()
            .1,
        Duration::from_secs(60)
    );
}

#[tokio::test]
async fn one_call_per_binding_per_second() {
    let srv = Server::fixed(answer(json!(0))).await;
    let s = setup("rate", &srv.url(), json!({}));
    s.resolver.resolve(request(ResolveReason::Start)).await;
    let again = s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    assert!(matches!(again, ResolveOutcome::Resolved(_)));
    assert_eq!(srv.seen().len(), 1);
    tokio::time::sleep(Duration::from_millis(1050)).await;
    s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    assert_eq!(srv.seen().len(), 2);
}

#[tokio::test]
async fn concurrent_requests_share_one_call() {
    let srv = Server::fixed(answer(json!(0)).delayed(Duration::from_millis(300))).await;
    let s = Arc::new(setup("flight", &srv.url(), json!({})));
    let calls: Vec<_> = (0..5)
        .map(|_| {
            let s = Arc::clone(&s);
            tokio::spawn(async move { s.resolver.resolve(request(ResolveReason::Start)).await })
        })
        .collect();
    for c in calls {
        assert!(matches!(c.await.unwrap(), ResolveOutcome::Resolved(_)));
    }
    assert_eq!(srv.seen().len(), 1);
}

#[tokio::test]
async fn a_failing_hook_serves_the_old_answer_within_max_stale() {
    // One answer with a TTL of 1 s, then failures.
    let srv = Server::start(|n| {
        if n == 0 {
            answer(json!(1))
        } else {
            Reply::new(500, "")
        }
    })
    .await;
    let s = setup("stale", &srv.url(), json!({ "max_stale_s": 1 }));
    s.resolver.resolve(request(ResolveReason::Start)).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let stale = s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    assert_eq!(resolved(&stale).1, TargetOrigin::Stale);
    // Never for the address that was just refused.
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let rejected = s.resolver.resolve(request(ResolveReason::Rejected)).await;
    assert!(
        matches!(rejected, ResolveOutcome::Unavailable { .. }),
        "{rejected:?}"
    );
    // Beyond TTL + max_stale_s: the failure policy (`fail`).
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let late = s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    let ResolveOutcome::Unavailable { reason } = late else {
        panic!("expected no address, got {late:?}");
    };
    assert!(reason.contains("unexpected HTTP status 500"), "{reason}");
    assert!(!reason.contains("token"), "{reason}");
}

#[tokio::test]
async fn a_rejected_address_is_never_handed_out_again() {
    // One answer with a long TTL, then failures.
    let srv = Server::start(|n| {
        if n == 0 {
            answer(json!(3600))
        } else {
            Reply::new(500, "")
        }
    })
    .await;
    let s = setup("rejected", &srv.url(), json!({ "max_stale_s": 3600 }));
    let first = s.resolver.resolve(request(ResolveReason::Start)).await;
    assert_eq!(resolved(&first).1, TargetOrigin::Fresh);
    // Refused within the second of the rate limit: the hook is asked, the refused address is
    // not given back from the rate limit.
    let rejected = s.resolver.resolve(request(ResolveReason::Rejected)).await;
    assert_eq!(srv.seen().len(), 2);
    assert!(
        matches!(rejected, ResolveOutcome::Unavailable { .. }),
        "{rejected:?}"
    );
    // Nor from the cache or as a stale answer afterwards.
    let again = s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    assert!(
        matches!(again, ResolveOutcome::Unavailable { .. }),
        "{again:?}"
    );
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let later = s.resolver.resolve(request(ResolveReason::Reconnect)).await;
    assert_eq!(srv.seen().len(), 3);
    assert!(
        matches!(later, ResolveOutcome::Unavailable { .. }),
        "{later:?}"
    );
}

#[tokio::test]
async fn on_error_configured_opens_the_configured_address() {
    let srv = Server::fixed(Reply::new(503, "")).await;
    let s = setup(
        "configured",
        &srv.url(),
        json!({ "on_error": "configured" }),
    );
    assert!(matches!(
        s.resolver.resolve(request(ResolveReason::Start)).await,
        ResolveOutcome::Configured
    ));
}

#[tokio::test]
async fn refusal_no_opinion_and_disabled() {
    let srv = Server::fixed(Reply::new(403, r#"{"reason":"channel not licensed"}"#)).await;
    let s = setup("refused", &srv.url(), json!({}));
    let ResolveOutcome::Unavailable { reason } =
        s.resolver.resolve(request(ResolveReason::Start)).await
    else {
        panic!("expected no address");
    };
    assert!(reason.contains("channel not licensed"), "{reason}");
    let srv = Server::fixed(Reply::new(204, "")).await;
    let s = setup("noopinion", &srv.url(), json!({}));
    assert!(matches!(
        s.resolver.resolve(request(ResolveReason::Start)).await,
        ResolveOutcome::Configured
    ));
    let srv = Server::fixed(answer(json!(0))).await;
    let s = setup("disabled", &srv.url(), json!({ "enabled": false }));
    assert!(matches!(
        s.resolver.resolve(request(ResolveReason::Start)).await,
        ResolveOutcome::Configured
    ));
    assert!(srv.seen().is_empty());
}

#[tokio::test]
async fn an_unusable_answer_is_a_failure_that_names_the_rule() {
    let srv = Server::fixed(Reply::new(
        200,
        r#"{"url":"http://169.254.169.254/latest/meta-data?token=leak"}"#,
    ))
    .await;
    let s = setup("checked", &srv.url(), json!({}));
    let ResolveOutcome::Unavailable { reason } =
        s.resolver.resolve(request(ResolveReason::Start)).await
    else {
        panic!("expected no address");
    };
    assert!(reason.contains("link-local"), "{reason}");
    assert!(!reason.contains("169.254"), "{reason}");
    assert!(!reason.contains("leak"), "{reason}");
}

fn def(extra: Value) -> InputResolveHook {
    let mut v = json!({ "id": "provider", "url": "http://127.0.0.1:9/" });
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    serde_json::from_value(v).unwrap()
}

fn check(
    kind: ResolveKind,
    allowed: &[&str],
    answer: Value,
) -> Result<gammity_core::ResolvedTarget, String> {
    let def = def(json!({ "allowed_hosts": allowed }));
    let mut r = request(ResolveReason::Start);
    r.kind = kind;
    r.url = match kind {
        ResolveKind::Srt => "srt://origin.example.net:9000".into(),
        ResolveKind::Rtsp => "rtsp://origin.example.net/cam".into(),
        ResolveKind::Rtmp => "rtmp://origin.example.net/live".into(),
        _ => CONFIGURED.into(),
    };
    check_answer(answer.to_string().as_bytes(), &def, &r).map(|(t, _)| t)
}

#[test]
fn every_answer_check() {
    use ResolveKind::{Hls, Http, Rtmp, Rtsp, Srt};
    let err = |kind, allowed: &[&str], answer| check(kind, allowed, answer).unwrap_err();
    // Hosts.
    assert!(err(Hls, &[], json!({ "url": "http://169.254.169.254/" })).contains("link-local"));
    assert!(err(Hls, &[], json!({ "url": "http://localhost/x" })).contains("allowed_hosts"));
    assert!(err(Hls, &[], json!({ "url": "http://127.0.0.1:8080/x" })).contains("local"));
    assert!(err(Hls, &[], json!({ "url": "http://[::1]/x" })).contains("local"));
    assert!(err(Hls, &[], json!({ "url": "udp://239.1.1.1:1234" })).contains("http or https"));
    let listed = check(
        Hls,
        &["localhost"],
        json!({ "url": "http://localhost:8080/x" }),
    )
    .unwrap();
    assert_eq!(listed.guard, gammity_core::AddressGuard::any());
    assert!(listed.use_configured_credentials);
    let private = check(Hls, &[], json!({ "url": "http://10.1.2.3/x" })).unwrap();
    assert_eq!(private.guard, gammity_core::AddressGuard::strict());
    assert!(!private.use_configured_credentials);
    assert!(
        err(
            Hls,
            &["*.cdn.example.net"],
            json!({ "url": "https://evil.example.org/x" })
        )
        .contains("not in allowed_hosts")
    );
    let pattern = check(
        Hls,
        &["*.cdn.example.net"],
        json!({ "url": "https://e7.cdn.example.net/x" }),
    )
    .unwrap();
    assert!(pattern.use_configured_credentials);
    // A `*.suffix` pattern matches names only: their addresses keep the strict guard (no
    // loopback, link-local or metadata address); a name listed exactly may resolve anywhere.
    assert_eq!(pattern.guard, gammity_core::AddressGuard::strict());
    let exact = check(
        Hls,
        &["e7.cdn.example.net"],
        json!({ "url": "https://e7.cdn.example.net/x" }),
    )
    .unwrap();
    assert_eq!(exact.guard, gammity_core::AddressGuard::any());
    let literal = check(
        Hls,
        &["*.cdn.example.net", "10.0.0.5"],
        json!({ "url": "http://10.0.0.5/x" }),
    )
    .unwrap();
    assert_eq!(literal.guard, gammity_core::AddressGuard::any());
    // A pattern never makes a `localhost` name acceptable: only listing it exactly does.
    assert!(
        err(
            Hls,
            &["*.localhost"],
            json!({ "url": "http://cam.localhost/x" })
        )
        .contains("local")
    );
    // The same host as configured may get the configured credentials.
    assert!(
        check(
            Hls,
            &[],
            json!({ "url": "https://origin.example.net/other.m3u8" })
        )
        .unwrap()
        .use_configured_credentials
    );
    // Per address: the configured headers go to the configured host only, never to a mirror
    // on another host (without `allowed_hosts` a mirror's host is not checked otherwise).
    let mixed = check(
        Hls,
        &[],
        json!({ "url": "https://origin.example.net/other.m3u8",
                "mirrors": ["https://foreign.example.org/x.m3u8", "https://ORIGIN.example.net/b.m3u8"] }),
    )
    .unwrap();
    assert!(mixed.use_configured_credentials);
    assert_eq!(mixed.credential_hosts, ["origin.example.net"]);
    let foreign_main = check(
        Hls,
        &[],
        json!({ "url": "https://foreign.example.org/x.m3u8",
                "mirrors": ["https://origin.example.net/b.m3u8"] }),
    )
    .unwrap();
    assert!(!foreign_main.use_configured_credentials);
    assert_eq!(foreign_main.credential_hosts, ["origin.example.net"]);
    // Listed hosts may have them.
    let listed = check(
        Hls,
        &["*.cdn.example.net"],
        json!({ "url": "https://a.cdn.example.net/x", "mirrors": ["https://b.cdn.example.net/x"] }),
    )
    .unwrap();
    assert_eq!(
        listed.credential_hosts,
        ["a.cdn.example.net", "b.cdn.example.net"]
    );
    // Size and shape.
    let long = format!("https://a.example.net/{}", "x".repeat(5000));
    assert!(err(Hls, &[], json!({ "url": long })).contains("longer than"));
    assert!(err(Hls, &[], json!({ "ttl_s": 5 })).contains("`url`"));
    let mirrors: Vec<String> = (0..9)
        .map(|i| format!("https://m{i}.example.net/x"))
        .collect();
    assert!(
        err(
            Hls,
            &[],
            json!({ "url": "https://a.example.net/x", "mirrors": mirrors })
        )
        .contains("mirrors")
    );
    for header in [
        "Host",
        "content-length",
        "Transfer-Encoding",
        "Connection",
        "Upgrade",
        "Proxy-Authorization",
    ] {
        assert!(
            err(
                Http,
                &[],
                json!({ "url": "https://a.example.net/x", "headers": { header: "v" } })
            )
            .contains("may not be set"),
            "{header}"
        );
    }
    let ok = check(
        Http,
        &[],
        json!({ "url": "https://a.example.net/x", "mirrors": ["https://b.example.net/x"],
                "headers": { "Authorization": "Bearer t" } }),
    )
    .unwrap();
    assert_eq!(ok.mirrors.len(), 1);
    assert_eq!(
        ok.headers,
        vec![("Authorization".to_owned(), "Bearer t".to_owned())]
    );
    // Schemes and fields per type.
    assert!(err(Hls, &[], json!({ "url": "rtsp://cam.example.net/x" })).contains("http or https"));
    assert!(err(Rtsp, &[], json!({ "url": "https://cam.example.net/x" })).contains("rtsp"));
    let rtsp = check(
        Rtsp,
        &[],
        json!({ "url": "rtsps://cam.example.net/x", "username": "u", "password": "p",
                "mirrors": ["rtsp://ignored.example.net/x"], "headers": { "Host": "ignored" } }),
    )
    .unwrap();
    assert_eq!(rtsp.credentials.password.as_deref(), Some("p"));
    assert!(rtsp.mirrors.is_empty() && rtsp.headers.is_empty());
    let rtmp = check(
        Rtmp,
        &[],
        json!({ "url": "rtmp://in.example.net/live", "name": "s", "key": "k" }),
    )
    .unwrap();
    assert_eq!(rtmp.credentials.key.as_deref(), Some("k"));
    let srt = check(
        Srt,
        &[],
        json!({ "url": "srt://203.0.113.9:9000", "streamid": "#!::r=live", "passphrase": "0123456789abcdef" }),
    )
    .unwrap();
    assert_eq!(srt.credentials.streamid.as_deref(), Some("#!::r=live"));
    assert_eq!(
        srt.credentials.passphrase.as_deref(),
        Some("0123456789abcdef")
    );
    assert!(err(Srt, &[], json!({ "url": "srt://203.0.113.9" })).contains("srt://host:port"));
    assert!(
        err(
            Srt,
            &[],
            json!({ "url": "srt://203.0.113.9:9000", "passphrase": 5 })
        )
        .contains("passphrase")
    );
}

#[test]
fn debug_of_a_checked_target_holds_no_secret() {
    let t = check(
        ResolveKind::Hls,
        &[],
        json!({ "url": "https://a.example.net/x?token=s3cr3t", "headers": { "X-Key": "s3cr3t" } }),
    )
    .unwrap();
    let started = Instant::now();
    let text = format!("{t:?}");
    assert!(!text.contains("s3cr3t"), "{text}");
    assert!(started.elapsed() < Duration::from_secs(1));
}
