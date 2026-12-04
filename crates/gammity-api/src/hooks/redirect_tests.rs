//! Tests of `play.redirect`: the answer checks, the request, the fallbacks, the cache and the
//! concurrency limit, against a scripted hook on loopback.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::sync::atomic::AtomicUsize;

use gammity_config::model::HookEndpoint;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::hooks::AlertSlot;
use crate::hooks::tests::{Reply, Server};

fn def(url: &str, extra: Value) -> PlayRedirectHook {
    let mut v = json!({ "id": "geo", "url": url });
    if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    serde_json::from_value(v).unwrap()
}

fn caller(def: &PlayRedirectHook) -> Arc<HookCaller> {
    Arc::new(HookCaller::build(
        &HookEndpoint::PlayRedirect(def.clone()),
        AlertSlot::default(),
        None,
    ))
}

fn cand(id: &str) -> RedirectCandidate {
    RedirectCandidate {
        node: id.to_owned(),
        group: None,
        zone: None,
        load: 0.25,
        play_url: Some(format!("https://{id}.example")),
    }
}

fn request(country: &str, ip: u8) -> RedirectRequest {
    RedirectRequest {
        stream: Some("cam".into()),
        key: "cam".into(),
        family: "hls",
        ip: Some(IpAddr::from([198, 51, 100, ip])),
        country: Some(country.to_owned()),
        user_agent: Some("Player/1.0".into()),
        candidates: vec![cand("e1"), cand("e2")],
        default: Some("e1".into()),
    }
}

/// `check_answer` of `answer` with `allowed_hosts`.
fn check(allowed: &[&str], answer: Value) -> Result<Checked, String> {
    let d = def("http://127.0.0.1:9/", json!({ "allowed_hosts": allowed }));
    check_answer(answer.to_string().as_bytes(), &d, &request("NL", 1))
}

fn url_of(allowed: &[&str], url: &str) -> Result<String, String> {
    match check(allowed, json!({ "url": url }))?.steer {
        Some(Steer::Url(u)) => Ok(u),
        other => panic!("{other:?}"),
    }
}

// ---- the answer -------------------------------------------------------------------------

#[test]
fn an_answer_names_a_candidate_or_an_allowed_base_url() {
    assert_eq!(
        check(&[], json!({ "node": "e2" })).unwrap(),
        Checked {
            steer: Some(Steer::Node("e2".into())),
            ttl: None
        }
    );
    assert_eq!(
        check(
            &["cdn.example.net"],
            json!({ "url": "https://cdn.example.net/live/", "ttl_s": 30 })
        )
        .unwrap(),
        Checked {
            steer: Some(Steer::Url("https://cdn.example.net/live".into())),
            ttl: Some(Duration::from_secs(30))
        }
    );
    // No opinion; extra keys are ignored; a long ttl is cut to an hour.
    assert_eq!(
        check(&[], json!({ "note": "x", "ttl_s": 999_999 })).unwrap(),
        Checked {
            steer: None,
            ttl: Some(Duration::from_secs(MAX_TTL_S))
        }
    );
    // A suffix pattern, an address, a lone star for a public host.
    assert_eq!(
        url_of(&["*.example.net"], "http://edge7.example.net:8080").unwrap(),
        "http://edge7.example.net:8080"
    );
    assert_eq!(
        url_of(&["192.0.2.10"], "https://192.0.2.10/tv").unwrap(),
        "https://192.0.2.10/tv"
    );
    assert_eq!(
        url_of(&["*"], "https://anywhere.example.org").unwrap(),
        "https://anywhere.example.org"
    );
    // A loopback address only when it is listed by itself.
    assert_eq!(
        url_of(&["127.0.0.1"], "http://127.0.0.1:8000").unwrap(),
        "http://127.0.0.1:8000"
    );
}

#[test]
fn an_answer_that_breaks_a_rule_is_refused_and_says_which() {
    let cases: &[(&[&str], Value, &str)] = &[
        (
            &[],
            json!({ "node": "elsewhere" }),
            "not one of the candidates",
        ),
        (&[], json!({ "node": 7 }), "`node` must be a string"),
        (
            &[],
            json!({ "url": "https://cdn.example.net" }),
            "needs allowed_hosts",
        ),
        (
            &["cdn.example.net"],
            json!({ "url": "https://evil.example.org/x" }),
            "not in allowed_hosts",
        ),
        (
            &["*.example.net"],
            json!({ "url": "https://example.net.evil.example.org" }),
            "not in allowed_hosts",
        ),
        (&["*"], json!({ "url": "http://127.0.0.1:8000" }), "local"),
        (&["*"], json!({ "url": "http://localhost:8000" }), "local"),
        (&["*"], json!({ "url": "http://[::1]:8000" }), "local"),
        (
            &["cdn.example.net"],
            json!({ "url": "ftp://cdn.example.net/x" }),
            "http or https",
        ),
        (
            &["cdn.example.net"],
            json!({ "url": "javascript:alert(1)" }),
            "http or https",
        ),
        (
            &["cdn.example.net"],
            json!({ "url": "https://user:pw@cdn.example.net/" }),
            "credentials",
        ),
        (
            &["cdn.example.net"],
            json!({ "url": "https://cdn.example.net/live?sig=1" }),
            "query",
        ),
        (
            &["cdn.example.net"],
            json!({ "url": "https://cdn.example.net/live#x" }),
            "fragment",
        ),
        (
            &["cdn.example.net"],
            json!({ "url": "not a url" }),
            "not a valid URL",
        ),
        (
            &["cdn.example.net"],
            json!({ "url": format!("https://cdn.example.net/{}", "a".repeat(MAX_URL_LEN)) }),
            "longer than",
        ),
        (
            &["cdn.example.net"],
            json!({ "node": "e1", "url": "https://cdn.example.net" }),
            "both",
        ),
        (&[], json!({ "node": "e1", "ttl_s": -1 }), "ttl_s"),
        (&[], json!({ "node": "e1", "ttl_s": "60" }), "ttl_s"),
    ];
    for (allowed, answer, rule) in cases {
        let err = check(allowed, answer.clone()).unwrap_err();
        assert!(err.contains(rule), "{answer}: {err}");
        // The rule never repeats a value of the answer.
        assert!(!err.contains("evil") && !err.contains("pw"), "{err}");
    }
    assert!(
        check_answer(
            b"[1]",
            &def("http://127.0.0.1:9/", json!({})),
            &request("NL", 1)
        )
        .is_err()
    );
}

#[test]
fn the_cache_key_takes_the_listed_parts_only() {
    let r = request("NL", 1);
    let key = |keys: Value| {
        cache_key(
            &def("http://127.0.0.1:9/", json!({ "cache_key": keys })),
            &r,
        )
    };
    assert_eq!(key(json!([])), "stream=cam\u{0}country=NL\u{0}");
    assert_eq!(key(json!(["stream"])), "stream=cam\u{0}");
    assert_eq!(
        key(json!(["ip", "family", "stream", "country"])),
        "stream=cam\u{0}country=NL\u{0}family=hls\u{0}ip=198.51.100.1\u{0}"
    );
    // An Xtream number is its own key, and a viewer without a country has an empty one.
    let mut x = request("NL", 1);
    x.stream = None;
    x.key = "xtream:7".into();
    x.country = None;
    assert_eq!(
        cache_key(&def("http://127.0.0.1:9/", json!({})), &x),
        "stream=xtream:7\u{0}country=\u{0}"
    );
}

#[test]
fn the_cache_is_bounded_and_keeps_recent_entries() {
    let mut cache = Cache::new(4);
    let later = Instant::now() + Duration::from_secs(60);
    for i in 0..10 {
        cache.insert(format!("k{i}"), Some(Steer::Node(format!("n{i}"))), later);
    }
    assert!(cache.len() <= 4);
    assert_eq!(
        cache.get("k9", Instant::now()),
        Some(Some(Steer::Node("n9".into())))
    );
    assert_eq!(cache.get("k0", Instant::now()), None);
    // An expired entry is gone.
    cache.insert("old".into(), None, Instant::now());
    assert_eq!(cache.get("old", Instant::now()), None);
}

#[test]
fn a_user_agent_is_cleaned_and_cut() {
    assert_eq!(
        RedirectRequest::user_agent_of("Player\u{1b}[31m/1.0\u{e9}"),
        "Player[31m/1.0"
    );
    assert_eq!(RedirectRequest::user_agent_of(&"a".repeat(2000)).len(), 512);
}

// ---- against a hook ---------------------------------------------------------------------

#[tokio::test]
async fn node_and_url_answers_steer_and_everything_else_is_the_default() {
    let replies = [
        Reply::new(200, json!({ "node": "e2" }).to_string()),
        Reply::new(
            200,
            json!({ "url": "https://cdn.example.net/live" }).to_string(),
        ),
        Reply::new(
            200,
            json!({ "url": "https://evil.example.org/live" }).to_string(),
        ),
        Reply::new(200, json!({ "node": "e9" }).to_string()),
        Reply::new(403, json!({ "reason": "no" }).to_string()),
        Reply::new(204, ""),
        Reply::new(500, ""),
        Reply::new(200, json!({ "node": "e2" }).to_string()).delayed(Duration::from_millis(400)),
    ];
    let srv = Server::start(move |n| replies[n.min(replies.len() - 1)].clone()).await;
    let d = def(
        &srv.url(),
        json!({ "allowed_hosts": ["cdn.example.net"], "timeout_ms": 150 }),
    );
    let c = caller(&d);
    let r = Redirector::default();
    let req = request("NL", 1);
    let ask = || r.decide(&c, &d, &req);
    assert_eq!(ask().await, Verdict::Hook(Steer::Node("e2".into())));
    assert_eq!(
        ask().await,
        Verdict::Hook(Steer::Url("https://cdn.example.net/live".into()))
    );
    // A host outside allowed_hosts, a node that is no candidate, a refusal, no opinion, an
    // error and a timeout: the balancer's own choice.
    for what in [
        "foreign host",
        "no candidate",
        "4xx",
        "204",
        "5xx",
        "timeout",
    ] {
        assert_eq!(ask().await, Verdict::Default, "{what}");
    }
    // Nothing was cached (cache_s 0).
    assert_eq!(r.cached_len(), 0);
    // What the hook was sent: no path, no query, no token.
    let seen = srv.seen();
    let body = seen[0].json();
    assert_eq!(body["hook"], "play.redirect");
    assert_eq!(body["stream"], "cam");
    assert_eq!(body["family"], "hls");
    assert_eq!(body["ip"], "198.51.100.1");
    assert_eq!(body["country"], "NL");
    assert_eq!(body["user_agent"], "Player/1.0");
    assert_eq!(body["default"], "e1");
    assert_eq!(body["candidates"][1]["node"], "e2");
    for key in ["path", "query", "token", "url"] {
        assert!(body.get(key).is_none(), "{key} in {body}");
    }
}

#[tokio::test]
async fn a_disabled_hook_is_not_asked() {
    let srv = Server::fixed(Reply::new(200, json!({ "node": "e2" }).to_string())).await;
    let d = def(&srv.url(), json!({ "enabled": false }));
    let r = Redirector::default();
    assert_eq!(
        r.decide(&caller(&d), &d, &request("NL", 1)).await,
        Verdict::Default
    );
    assert!(srv.seen().is_empty());
}

#[tokio::test]
async fn the_cache_honours_cache_key_and_ttl() {
    let srv = Server::fixed(Reply::new(200, json!({ "node": "e2" }).to_string())).await;
    let calls = || srv.seen().len();

    // Default key (stream, country), cache_s 60.
    let d = def(&srv.url(), json!({ "cache_s": 60 }));
    let c = caller(&d);
    let r = Redirector::default();
    let node = Verdict::Hook(Steer::Node("e2".into()));
    let cached = Verdict::Cached(Steer::Node("e2".into()));
    assert_eq!(r.decide(&c, &d, &request("NL", 1)).await, node);
    // Another viewer of the same country: the cached answer.
    assert_eq!(r.decide(&c, &d, &request("NL", 2)).await, cached);
    assert_eq!(calls(), 1);
    // Another country: asked.
    assert_eq!(r.decide(&c, &d, &request("BE", 1)).await, node);
    assert_eq!(calls(), 2);
    // Another stream: asked.
    let mut other = request("NL", 1);
    other.key = "news".into();
    assert_eq!(r.decide(&c, &d, &other).await, node);
    assert_eq!(calls(), 3);
    // The cached node is no candidate any more: asked again (and answered with a node that is).
    let mut gone = request("NL", 1);
    gone.candidates = vec![cand("e1")];
    assert_eq!(r.decide(&c, &d, &gone).await, Verdict::Default);
    assert_eq!(calls(), 4);

    // cache_key ip: per viewer, whatever the country.
    let d = def(&srv.url(), json!({ "cache_s": 60, "cache_key": ["ip"] }));
    let c = caller(&d);
    let r = Redirector::default();
    assert_eq!(r.decide(&c, &d, &request("NL", 1)).await, node);
    assert_eq!(r.decide(&c, &d, &request("BE", 1)).await, cached);
    assert_eq!(calls(), 5);
    assert_eq!(r.decide(&c, &d, &request("NL", 2)).await, node);
    assert_eq!(calls(), 6);

    // A rebuilt caller (a changed definition) starts empty.
    let c2 = caller(&d);
    assert_eq!(r.decide(&c2, &d, &request("NL", 1)).await, node);
    assert_eq!(calls(), 7);

    // An answer's ttl_s wins over cache_s; no opinion is cached too.
    let srv = Server::start(|n| match n {
        0 => Reply::new(200, json!({ "node": "e2", "ttl_s": 0 }).to_string()),
        _ => Reply::new(204, ""),
    })
    .await;
    let d = def(&srv.url(), json!({ "cache_s": 60 }));
    let c = caller(&d);
    let r = Redirector::default();
    assert_eq!(r.decide(&c, &d, &request("NL", 1)).await, node);
    assert_eq!(r.decide(&c, &d, &request("NL", 1)).await, Verdict::Default);
    assert_eq!(r.decide(&c, &d, &request("NL", 1)).await, Verdict::Default);
    assert_eq!(srv.seen().len(), 2);
    assert_eq!(r.cached_len(), 1);
}

/// A hook that answers `{ "node": "e2" }` after `delay`, counting the requests gammity has
/// open at once.
async fn slow_hook(delay: Duration) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (max_out, calls_out) = (Arc::clone(&max), Arc::clone(&calls));
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (in_flight, max, calls) =
                (Arc::clone(&in_flight), Arc::clone(&max), Arc::clone(&calls));
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(now, Ordering::SeqCst);
                calls.fetch_add(1, Ordering::SeqCst);
                // A request gammity gave up on (its connection closed) is no longer in
                // flight: what counts is how many gammity has open at once.
                let gave_up = tokio::select! {
                    () = tokio::time::sleep(delay) => false,
                    _ = socket.read(&mut chunk) => true,
                };
                if gave_up {
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    return;
                }
                let body = json!({ "node": "e2" }).to_string();
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
                in_flight.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    (url, max_out, calls_out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_hundred_viewers_at_once_stay_within_the_concurrency_limit_and_all_get_an_answer() {
    let (url, max, calls) = slow_hook(Duration::from_millis(300)).await;
    // The defaults: 8 calls at a time, 500 ms (the slot wait included).
    let d = def(&url, json!({}));
    let c = caller(&d);
    let r = Arc::new(Redirector::default());
    let started = std::time::Instant::now();
    let mut tasks = Vec::new();
    for i in 0..500u32 {
        let (c, d, r) = (Arc::clone(&c), d.clone(), Arc::clone(&r));
        tasks.push(tokio::spawn(async move {
            let mut req = request("NL", u8::try_from(i % 250).unwrap());
            req.key = format!("s{i}");
            r.decide(&c, &d, &req).await
        }));
    }
    let mut steered = 0;
    for t in tasks {
        match t.await.unwrap() {
            Verdict::Hook(Steer::Node(n)) => {
                assert_eq!(n, "e2");
                steered += 1;
            }
            Verdict::Default => {}
            other => panic!("{other:?}"),
        }
    }
    let took = started.elapsed();
    assert!(
        max.load(Ordering::SeqCst) <= 8,
        "{} calls in flight",
        max.load(Ordering::SeqCst)
    );
    // Every viewer got an answer within the timeout (plus scheduling slack); those that got a
    // slot in time were steered, the others got the balancer's choice.
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert!((1..=8).contains(&steered), "{steered}");
    // Calls that got a slot late went out but ran past their deadline.
    assert!(calls.load(Ordering::SeqCst) >= steered);
}
