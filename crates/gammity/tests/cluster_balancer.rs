//! The balancer (task 15.9, AD-52), with real processes on loopback and a `cluster` section:
//!
//! - n0 has the `balancer` role (and no streams); n1 and n2 are edges (`deliver`) that run the
//!   stream `cam` (HTTP-TS and HLS outputs) and have a `play_url`.
//! - A request through `/lb/` on n0 is a `302` to an edge with path and query kept
//!   (`Cache-Control: no-store`, `HEAD` too), and what the location names plays.
//! - Different viewers (`X-Forwarded-For` from a trusted proxy) are spread over both edges, the
//!   same viewer always lands on the same one.
//! - With one edge over `max_load` (its session capacity used up by a viewer) every redirect
//!   goes to the other; `GET /cluster/balancer` shows the weights, counters and decisions.
//! - A stream no edge has, and a path that is no play path, are not redirected anywhere.
//! - With `cluster.balancer.redirect` a local `play_redirect` hook steers viewers: a `node`
//!   answer and an allowed `url` answer redirect with path and query intact; a foreign host, a
//!   node that is no candidate, a refusal, a timeout and no opinion give the balancer's own
//!   choice; the hook never sees the path or the viewer token.
//!
//! Nothing here sends mail or touches a customer: the nodes are local processes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::cluster::{Options, Reply, TestCluster, get, send};
use support::link::fixture;

fn looping() -> Value {
    json!({ "type": "file", "id": "main", "path": fixture("h264_aac_spts.ts"), "loop": true })
}

/// A stream only the balancer node runs, with a configured output path.
fn local() -> Value {
    json!({ "streams": [{ "id": "local1", "inputs": [looping()],
        "outputs": [
            { "type": "http_ts", "id": "ts" },
            { "type": "http_ts", "id": "custom", "path": "/live/local1.ts" }
        ] }] })
}

fn edge() -> Value {
    json!({ "streams": [{ "id": "cam", "inputs": [looping()],
        "outputs": [
            { "type": "http_ts", "id": "ts" },
            { "type": "http_ts", "id": "lbts", "path": "/lb/ch1.ts" },
            { "type": "hls", "id": "hls", "segment_s": 1, "window": 6 }
        ] }] })
}

fn balancer_view(c: &TestCluster) -> Value {
    get(c.nodes[0].api(), "/api/v1/cluster/balancer", &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

fn status_of(view: &Value, node: &str) -> Option<String> {
    view["nodes"].as_array()?.iter().find(|n| n["id"] == node)?["status"]
        .as_str()
        .map(str::to_owned)
}

/// A request to the balancer as the viewer `client` (a trusted proxy names it).
fn lb(c: &TestCluster, method: &str, path: &str, client: &str) -> Reply {
    send(
        c.nodes[0].api(),
        method,
        path,
        None,
        &[("X-Forwarded-For", client)],
    )
    .expect("an answer from the balancer")
}

fn client(i: u32) -> String {
    format!("198.51.{}.{}", i / 250, i % 250 + 1)
}

/// The node (index) a `Location` names, by the `play_url`s `http://127.0.0.1:<api port>`.
fn target(c: &TestCluster, location: &str) -> usize {
    (0..c.nodes.len())
        .find(|&i| location.starts_with(&format!("http://{}/", c.nodes[i].api())))
        .unwrap_or_else(|| panic!("{location} is the play_url of no node"))
}

/// Reads at least `want` bytes of the body of a `GET` of `path` on `addr`, without following
/// anything, and returns the status line's code and the bytes read.
fn read_body(addr: SocketAddr, path: &str, want: usize) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
        .unwrap();
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n");
        if let Some(at) = split
            && raw.len() >= at + 4 + want
        {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let at = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a complete head");
    let head = String::from_utf8_lossy(&raw[..at]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, raw[at + 4..].to_vec())
}

/// `read_body` on the balancer node (n0) for a viewer behind the trusted proxy.
fn read_body_lb(c: &TestCluster, path: &str, want: usize) -> (u16, Vec<u8>) {
    read_body(c.nodes[0].api(), path, want)
}

/// The path and query of a location on a loopback `play_url`.
fn path_of(location: &str) -> &str {
    let rest = location.strip_prefix("http://").unwrap();
    &rest[rest.find('/').unwrap()..]
}

#[test]
fn the_balancer_sends_viewers_to_an_edge_and_leaves_an_overloaded_one_alone() {
    let options = Options {
        roles: vec![
            (0, json!(["controller", "balancer"])),
            (1, json!(["controller", "deliver"])),
            (2, json!(["controller", "deliver"])),
        ],
        extra: vec![(0, local()), (1, edge()), (2, edge())],
        play: vec![0, 1, 2],
        play_urls: true,
        http_extra: vec![(0, json!({ "trusted_proxies": ["127.0.0.0/8"] }))],
        // A node's load is its scarcest resource, the host's CPU among them, and all three
        // nodes share the test machine: with the default mark of 0.85 a busy machine (the
        // rest of the suite) puts the healthy edge over it too. The overloaded edge here is
        // over it by its sessions (load 2.0), so the highest mark keeps what is tested.
        cluster_extra: (0..3)
            .map(|i| (i, json!({ "balancer": { "max_load": 1.0 } })))
            .collect(),
        ..Options::default()
    };
    let c = TestCluster::start("balancer", 3, &options);
    let play_urls: Vec<String> = (0..3)
        .map(|i| format!("http://{}", c.nodes[i].api()))
        .collect();

    // n0 knows both edges and their stream.
    c.wait_until(
        "n0 sees both edges as available",
        Duration::from_secs(60),
        |c| {
            let v = balancer_view(c);
            status_of(&v, "n1").as_deref() == Some("available")
                && status_of(&v, "n2").as_deref() == Some("available")
        },
    );
    let view = balancer_view(&c);
    assert_eq!(view["enabled"], true, "{view}");
    assert_eq!(status_of(&view, "n0").as_deref(), Some("not_deliver"));
    // A node that is no balancer answers /lb/ with a 404.
    let on_edge = get(c.nodes[1].api(), "/lb/play/cam", &[("X-Test", "1")]).unwrap();
    assert_eq!(on_edge.status, 404, "{}", on_edge.body);

    // The stream is in both catalogues (the balancer only picks nodes that have it).
    c.wait_until("n0 has both catalogues", Duration::from_secs(60), |c| {
        (0..2).all(|k| {
            let id = format!("n{}", k + 1);
            c.nodes_view(0)
                .as_array()
                .and_then(|a| a.iter().find(|n| n["id"] == id.as_str()).cloned())
                .is_some_and(|n| n["catalogue_streams"].as_u64() == Some(1))
        })
    });

    // ---- a redirect with the path and query kept ----
    let r = lb(&c, "GET", "/lb/play/cam?token=ab&x=1", &client(1));
    assert_eq!(r.status, 302, "{}", r.body);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let location = r.header("location").expect("a location").to_owned();
    let first = target(&c, &location);
    assert!(first == 1 || first == 2, "{location}");
    assert_eq!(
        location,
        format!("{}/play/cam?token=ab&x=1", play_urls[first])
    );
    // HEAD is answered the same way, and the same viewer lands on the same edge.
    let head = lb(&c, "HEAD", "/lb/play/cam?token=ab&x=1", &client(1));
    assert_eq!(head.status, 302);
    assert_eq!(head.header("location"), Some(location.as_str()));
    // What the location names plays: MPEG-TS from the edge, and HLS through /lb/ too.
    let (status, body) = read_body(c.nodes[first].api(), path_of(&location), 400);
    assert_eq!(status, 200);
    // The first chunk starts after its size line (the answer is chunked).
    let body = &body[body
        .windows(2)
        .position(|w| w == b"\r\n")
        .map_or(0, |i| i + 2)..];
    assert!(
        body.len() >= 376 && body[0] == 0x47 && body[188] == 0x47,
        "not a transport stream: {:02x?}",
        &body[..body.len().min(16)]
    );
    let started = Instant::now();
    loop {
        let r = lb(&c, "GET", "/lb/hls/cam/index.m3u8", &client(1));
        assert_eq!(r.status, 302, "{}", r.body);
        let loc = r.header("location").unwrap().to_owned();
        let (status, body) = read_body(c.nodes[target(&c, &loc)].api(), path_of(&loc), 7);
        if status == 200 && String::from_utf8_lossy(&body).starts_with("#EXTM3U") {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(40),
            "no HLS playlist from {loc}: {status}"
        );
        std::thread::sleep(Duration::from_millis(500));
    }

    // ---- a stream no edge has, and what is no play path ----
    let none = lb(&c, "GET", "/lb/play/nosuch", &client(1));
    assert_eq!(none.status, 503, "{}", none.body);
    assert!(none.header("retry-after").is_some());
    // No edge has it but this node does: it serves the play path itself, also by a configured
    // output path (`/live/local1.ts`), and a POST is not served here.
    for path in ["/lb/play/local1", "/lb/live/local1.ts"] {
        let (status, body) = read_body_lb(&c, path, 400);
        assert_eq!(status, 200, "{path}");
        let body = &body[body
            .windows(2)
            .position(|w| w == b"\r\n")
            .map_or(0, |i| i + 2)..];
        assert!(
            body.len() >= 189 && body[0] == 0x47,
            "{path}: not a transport stream"
        );
    }
    // A node without the balancer role leaves /lb/ to its own outputs.
    let (status, body) = read_body(c.nodes[1].api(), "/lb/ch1.ts", 400);
    assert_eq!(status, 200, "an output below /lb/ on an edge");
    let body = &body[body
        .windows(2)
        .position(|w| w == b"\r\n")
        .map_or(0, |i| i + 2)..];
    assert!(body.len() >= 189 && body[0] == 0x47);
    assert_eq!(
        lb(&c, "POST", "/lb/hls/cam/index.m3u8", &client(1)).status,
        405
    );
    let junk = lb(&c, "GET", "/lb/api/v1/config", &client(1));
    assert_eq!(junk.status, 404, "{}", junk.body);
    let evil = lb(&c, "GET", "/lb//evil.example/x", &client(1));
    assert_eq!(evil.status, 404, "{}", evil.body);
    assert_eq!(lb(&c, "DELETE", "/lb/play/cam", &client(1)).status, 405);

    // ---- viewers are spread over both edges, each one sticks ----
    let mut seen = BTreeSet::new();
    for i in 0..40 {
        let r = lb(&c, "GET", "/lb/dash/cam/manifest.mpd", &client(i));
        assert_eq!(r.status, 302, "{}", r.body);
        let t = target(&c, r.header("location").unwrap());
        seen.insert(t);
        let again = lb(&c, "GET", "/lb/dash/cam/manifest.mpd", &client(i));
        assert_eq!(again.header("location"), r.header("location"), "client {i}");
    }
    assert_eq!(seen, BTreeSet::from([1, 2]), "both edges get viewers");

    // ---- n1 over max_load: every redirect goes to n2 ----
    // n1's session capacity is 1 and a viewer holds it.
    let path = c.nodes[1].config_path();
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for n in config["cluster"]["nodes"].as_array_mut().unwrap() {
        if n["id"] == "n1" {
            n["capacity"] = json!({ "sessions": 1 });
        }
    }
    std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    c.reload(1);
    let mut holder = TcpStream::connect(c.nodes[1].api()).unwrap();
    holder
        .write_all(b"GET /play/cam HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut first_bytes = [0u8; 1024];
    holder
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let _ = holder.read(&mut first_bytes).unwrap();
    c.wait_until("n0 sees n1 over the mark", Duration::from_secs(60), |c| {
        status_of(&balancer_view(c), "n1").as_deref() == Some("overloaded")
    });
    let view = balancer_view(&c);
    let share = |n: &str| {
        view["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == n)
            .unwrap()["share"]
            .as_f64()
            .unwrap()
    };
    assert!(
        share("n1") < f64::EPSILON && (share("n2") - 1.0).abs() < 1e-9,
        "{view}"
    );
    for i in 0..40 {
        for path in ["/lb/play/cam", "/lb/hls/cam/index.m3u8"] {
            let r = lb(&c, "GET", path, &client(i));
            assert_eq!(r.status, 302, "{}", r.body);
            assert_eq!(
                target(&c, r.header("location").unwrap()),
                2,
                "client {i} {path} went to the overloaded edge"
            );
        }
    }
    // The decisions and counters are on the API; no client address or path is in them.
    let view = balancer_view(&c);
    let counters = view["counters"].as_array().unwrap();
    assert!(
        counters.iter().any(|x| x["node"] == "n2"
            && x["reason"] == "weighted"
            && x["count"].as_u64() > Some(80)),
        "{view}"
    );
    assert!(
        counters
            .iter()
            .any(|x| x["node"] == "none" && x["reason"] == "no_candidate")
    );
    let decisions = view["decisions"].as_array().unwrap();
    assert!(!decisions.is_empty() && decisions.len() <= 32);
    let text = view.to_string();
    assert!(!text.contains("198.51."), "a client address leaked: {text}");
    assert!(!text.contains("index.m3u8"), "a path leaked: {text}");
    // The metric.
    let metrics = get(c.nodes[0].api(), "/metrics", &[]).unwrap();
    assert!(
        metrics
            .body
            .contains("gammity_cluster_balancer_redirects_total{node=\"n2\",reason=\"weighted\"}"),
        "{}",
        metrics.body
    );

    // ---- the viewer lets go: n1 takes viewers again ----
    drop(holder);
    c.wait_until("n1 has room again", Duration::from_secs(60), |c| {
        status_of(&balancer_view(c), "n1").as_deref() == Some("available")
    });
}

// ------------------------------------------------------------------ play.redirect

/// A local `play_redirect` hook. What it answers depends on the viewer's `User-Agent` (which
/// the balancer passes on): `node:<id>`, `cdn`, `foreign`, `ghost`, `refuse`, `slow`, and no
/// opinion otherwise. Returns its URL and the request bodies it received.
fn redirect_hook() -> (String, Arc<Mutex<Vec<Value>>>) {
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};

    async fn handle(State(seen): State<Arc<Mutex<Vec<Value>>>>, body: Bytes) -> Response {
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let agent = body["user_agent"].as_str().unwrap_or("").to_owned();
        seen.lock().unwrap().push(body);
        let answer = |v: Value| (StatusCode::OK, axum::Json(v)).into_response();
        match agent.as_str() {
            a if a.starts_with("node:") => answer(json!({ "node": &a[5..] })),
            "cdn" => answer(json!({ "url": "https://cdn.example.net/live/" })),
            "foreign" => answer(json!({ "url": "https://foreign.example.org/live" })),
            "ghost" => answer(json!({ "node": "n9" })),
            "refuse" => (StatusCode::FORBIDDEN, "{\"reason\":\"no\"}").into_response(),
            "slow" => {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                answer(json!({ "node": "n1" }))
            }
            "slow-ok" => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                answer(json!({ "url": "https://cdn.example.net/live" }))
            }
            _ => StatusCode::NO_CONTENT.into_response(),
        }
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let state = Arc::clone(&seen);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let app = axum::Router::new()
                .route("/hook", axum::routing::post(handle))
                .with_state(state);
            axum::serve(listener, app).await.unwrap();
        });
    });
    (url, seen)
}

/// A request to the balancer as viewer `client` with `User-Agent: agent`.
fn lb_as(c: &TestCluster, path: &str, client: &str, agent: &str) -> Reply {
    send(
        c.nodes[0].api(),
        "GET",
        path,
        None,
        &[("X-Forwarded-For", client), ("User-Agent", agent)],
    )
    .expect("an answer from the balancer")
}

#[test]
fn a_play_redirect_hook_steers_viewers_and_falls_back_to_the_balancer() {
    let (hook_url, seen) = redirect_hook();
    let mut balancer = local();
    balancer["hooks"] = json!({ "endpoints": [{
        "type": "play_redirect", "id": "geo", "url": hook_url,
        "timeout_ms": 400, "allowed_hosts": ["cdn.example.net"]
    }] });
    let options = Options {
        roles: vec![
            (0, json!(["controller", "balancer"])),
            (1, json!(["controller", "deliver"])),
            (2, json!(["controller", "deliver"])),
        ],
        extra: vec![(0, balancer), (1, edge()), (2, edge())],
        cluster_extra: vec![(0, json!({ "balancer": { "redirect": { "hook": "geo" } } }))],
        play: vec![0, 1, 2],
        play_urls: true,
        http_extra: vec![(0, json!({ "trusted_proxies": ["127.0.0.0/8"] }))],
        ..Options::default()
    };
    let c = TestCluster::start("balancer-hook", 3, &options);
    c.wait_until(
        "n0 sees both edges as available",
        Duration::from_secs(60),
        |c| {
            let v = balancer_view(c);
            status_of(&v, "n1").as_deref() == Some("available")
                && status_of(&v, "n2").as_deref() == Some("available")
        },
    );
    c.wait_until("n0 has both catalogues", Duration::from_secs(60), |c| {
        (0..2).all(|k| {
            let id = format!("n{}", k + 1);
            c.nodes_view(0)
                .as_array()
                .and_then(|a| a.iter().find(|n| n["id"] == id.as_str()).cloned())
                .is_some_and(|n| n["catalogue_streams"].as_u64() == Some(1))
        })
    });
    let path = "/lb/hls/cam/index.m3u8?token=tok-5e1f9a&x=1";
    let rest = "/hls/cam/index.m3u8?token=tok-5e1f9a&x=1";
    let play_url = |i: usize| format!("http://{}", c.nodes[i].api());

    // The balancer's own choice for this viewer (the hook has no opinion).
    let own = lb_as(&c, path, &client(3), "plain");
    assert_eq!(own.status, 302, "{}", own.body);
    let own = own.header("location").unwrap().to_owned();
    let own_node = target(&c, &own);
    let other = 3 - own_node;

    // ---- a node answer: that node, with path and query ----
    let r = lb_as(&c, path, &client(3), &format!("node:n{other}"));
    assert_eq!(r.status, 302, "{}", r.body);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(
        r.header("location"),
        Some(format!("{}{rest}", play_url(other)).as_str())
    );

    // ---- a url answer on an allowed host: that base, with path and query ----
    let r = lb_as(&c, path, &client(3), "cdn");
    assert_eq!(r.status, 302, "{}", r.body);
    assert_eq!(
        r.header("location"),
        Some(format!("https://cdn.example.net/live{rest}").as_str())
    );

    // ---- everything else: the balancer's own choice ----
    for agent in ["foreign", "ghost", "refuse", "slow", "plain"] {
        let started = Instant::now();
        let r = lb_as(&c, path, &client(3), agent);
        assert_eq!(r.status, 302, "{agent}: {}", r.body);
        assert_eq!(r.header("location"), Some(own.as_str()), "{agent}");
        assert!(
            started.elapsed() < Duration::from_millis(1400),
            "{agent} took {:?}",
            started.elapsed()
        );
    }

    // ---- many viewers at once: every one gets a redirect ----
    let handles: Vec<_> = (0..40)
        .map(|i| {
            let addr = c.nodes[0].api();
            std::thread::spawn(move || {
                send(
                    addr,
                    "GET",
                    "/lb/play/cam?token=tok-5e1f9a",
                    None,
                    &[
                        ("X-Forwarded-For", &client(100 + i)),
                        ("User-Agent", "slow-ok"),
                    ],
                )
                .map(|r| r.status)
            })
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), Some(302));
    }

    // ---- what the hook saw: no path, no query, no token ----
    let seen = seen.lock().unwrap().clone();
    assert!(seen.len() >= 8, "{seen:?}");
    let first = &seen[0];
    assert_eq!(first["hook"], "play.redirect");
    assert_eq!(first["stream"], "cam");
    assert_eq!(first["family"], "hls");
    assert_eq!(first["ip"], client(3));
    assert_eq!(first["default"], format!("n{own_node}"));
    let nodes: BTreeSet<String> = first["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["node"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(nodes, BTreeSet::from(["n1".to_owned(), "n2".to_owned()]));
    for body in &seen {
        let text = body.to_string();
        assert!(
            !text.contains("tok-5e1f9a"),
            "the token reached the hook: {text}"
        );
        assert!(
            !text.contains("index.m3u8"),
            "the path reached the hook: {text}"
        );
    }

    // ---- the decisions say the hook chose ----
    let view = balancer_view(&c);
    assert!(
        view["counters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["reason"] == "hook" && x["node"] == format!("n{other}").as_str()),
        "{view}"
    );
    assert!(!view.to_string().contains("tok-5e1f9a"));
    // ... and the view counts the outcomes: the node and url answers were fresh, the viewers
    // the hook had no use for took the balancer's own choice.
    let redirect = &view["redirect"];
    assert_eq!(redirect["endpoint"], "geo", "{view}");
    assert!(redirect["hook"].as_u64().unwrap() >= 2, "{view}");
    assert!(redirect["default"].as_u64().unwrap() >= 1, "{view}");
    assert!(redirect["cached"].is_u64(), "{view}");
    let metrics = get(c.nodes[0].api(), "/metrics", &[]).unwrap();
    for outcome in ["hook", "cached", "default"] {
        let line =
            format!("gammity_cluster_balancer_hook_decisions_total{{outcome=\"{outcome}\"}} ");
        assert!(metrics.body.contains(&line), "{outcome}: {}", metrics.body);
    }
    assert!(!metrics.body.contains("tok-5e1f9a"));
}
