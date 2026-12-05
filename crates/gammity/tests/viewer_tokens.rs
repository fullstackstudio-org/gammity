//! Signed viewer tokens end to end: a `signed` access backend in front of HTTP-TS, HLS and an
//! SRT listener, the per-viewer stream limit replacing the oldest session across streams and
//! protocols ("last one wins"), `on_limit: "refuse"`, the refusals of bad tokens, the session
//! records, and the key routes of the API (sign, rotate without breaking issued tokens, JWKS).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_api::auth::viewer_token::{Claims, Key, Keyring};
use gammity_config::model::{SigningAlg, SigningKey};
use gammity_config::secret::Secret;
use gammity_core::Session;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

const SECRET: &str = "test-secret-of-at-least-32-characters!";
const WAIT: Duration = Duration::from_secs(20);
const REPLACED: &str = "replaced_by_newer_session";

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn config(srt_port: u16) -> String {
    let file = fixture("h264_aac_spts.ts");
    let input = format!(r#"[{{ "type": "file", "id": "f", "path": "{file}" }}]"#);
    format!(
        r#"{{ "version": 1,
          "auth": {{
            "play": {{ "backend": "viewers" }},
            "backends": [
              {{ "type": "signed", "id": "viewers", "revoked": ["revoked-id"],
                 "keys": [{{ "kid": "k1", "secret": "{SECRET}" }}] }},
              {{ "type": "signed", "id": "strict",
                 "keys": [{{ "kid": "s1", "secret": "{SECRET}" }}],
                 "limits": {{ "max_streams": 1, "on_limit": "refuse" }} }},
              {{ "type": "signed", "id": "noticed",
                 "keys": [{{ "kid": "n1", "secret": "{SECRET}" }}],
                 "limits": {{ "max_streams": 1, "on_limit": "notice", "notice_stream": "slate",
                              "notice_s": 2 }} }}
            ] }},
          "streams": [
            {{ "id": "a", "inputs": {input}, "outputs": [
                {{ "type": "http_ts", "id": "http" }},
                {{ "type": "hls", "id": "hls", "segment_s": 1, "window": 4 }},
                {{ "type": "srt", "id": "srt", "mode": "listener", "host": "127.0.0.1",
                   "port": {srt_port} }} ] }},
            {{ "id": "b", "inputs": {input}, "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "r", "inputs": {input}, "play": {{ "backend": "strict" }},
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "n", "inputs": {input}, "play": {{ "backend": "noticed" }},
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "slate", "inputs": {input}, "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
          ] }}"#
    )
}

fn keyring(kid: &str, secret: &str) -> Keyring {
    Keyring::new(vec![
        Key::from_config(&SigningKey {
            kid: kid.to_owned(),
            alg: SigningAlg::Hs256,
            secret: Some(Secret::new(secret)),
            public_key: None,
            created: None,
            retire_at: None,
        })
        .unwrap(),
    ])
}

/// A token of the `viewers` backend for `viewer` with a limit of `max` streams.
fn token(viewer: &str, max: u32, jti: &str) -> String {
    sign(
        "k1",
        &Claims {
            exp: now() + 600,
            sub: Some(viewer.to_owned()),
            jti: Some(jti.to_owned()),
            max_streams: Some(max),
            ..Claims::default()
        },
    )
}

fn sign(kid: &str, claims: &Claims) -> String {
    keyring(kid, SECRET).keys()[0].sign(claims).unwrap()
}

async fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// The live session of `viewer` on `protocol`.
fn session_of(s: &Server, viewer: &str, protocol: &str) -> Option<Arc<Session>> {
    s.sessions
        .list()
        .into_iter()
        .find(|x| x.viewer() == Some(viewer) && x.protocol().as_str() == protocol && !x.is_closed())
}

/// Reads until the peer closes the connection (or `WAIT` passes).
async fn reads_to_end(tcp: &mut tokio::net::TcpStream) -> bool {
    let mut buf = [0u8; 65_536];
    tokio::time::timeout(WAIT, async {
        loop {
            match tcp.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await
    .is_ok()
}

/// Reads at least `n` more bytes.
async fn reads(tcp: &mut tokio::net::TcpStream, n: usize) {
    let mut buf = [0u8; 65_536];
    let mut got = 0;
    while got < n {
        let k = tokio::time::timeout(WAIT, tcp.read(&mut buf))
            .await
            .expect("data in time")
            .unwrap();
        assert!(k > 0, "the connection ended");
        got += k;
    }
}

/// The status of a GET of `uri`. A play that is admitted streams forever: it counts as `200`
/// once its head is there and its body does not end.
async fn status(s: &Server, uri: &str) -> StatusCode {
    tokio::time::timeout(Duration::from_secs(5), s.get(uri))
        .await
        .map_or(StatusCode::OK, |r| r.status)
}

async fn on_air(s: &Server, ids: &[&str]) {
    for id in ids {
        s.wait_until("streams on air", async |s| {
            s.row(id).await["status"] == "onair"
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_newest_session_of_a_viewer_wins_across_protocols() {
    let srt_port = free_udp_port();
    let s = Server::start("viewer-tokens", &config(srt_port)).await;
    on_air(&s, &["a", "b", "r", "n", "slate"]).await;

    // HTTP-TS on stream a, then HTTP-TS on stream b for the same viewer: a is replaced.
    let (_, mut first) = s
        .open_stream(&format!("/play/a?token={}", token("ann", 1, "a1")), 1316)
        .await;
    let older = session_of(&s, "ann", "http_ts").expect("ann's first session");
    assert_eq!(older.user(), Some("ann"));
    let (_, mut second) = s
        .open_stream(&format!("/play/b?token={}", token("ann", 1, "a2")), 1316)
        .await;
    wait("the older session is replaced", || older.is_closed()).await;
    assert_eq!(older.close_reason(), Some(REPLACED));
    assert!(
        reads_to_end(&mut first).await,
        "the replaced connection ends"
    );
    reads(&mut second, 50_000).await;
    assert_eq!(s.sessions.viewer_sessions("ann").len(), 1);

    // HLS: the playlist and segment requests of one token are one session; an HTTP-TS play of
    // the same viewer replaces it and its next request is refused.
    let hls_token = token("bob", 1, "b1");
    for _ in 0..2 {
        let r = s.get(&format!("/hls/a/index.m3u8?token={hls_token}")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert!(
            r.text.contains(&format!("token={hls_token}")),
            "segments carry the token"
        );
    }
    let hls = session_of(&s, "bob", "hls").expect("bob's HLS session");
    assert_eq!(
        s.sessions.viewer_sessions("bob").len(),
        1,
        "one session per token"
    );
    let (_, mut bob_ts) = s
        .open_stream(&format!("/play/b?token={}", token("bob", 1, "b2")), 1316)
        .await;
    wait("the HLS session is replaced", || hls.is_closed()).await;
    assert_eq!(hls.close_reason(), Some(REPLACED));
    let r = s.get(&format!("/hls/a/index.m3u8?token={hls_token}")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    reads(&mut bob_ts, 10_000).await;

    // SRT: the token travels in the `s` field of the stream id.
    let srt_token = token("cat", 1, "c1");
    let opts = gammity_srt::SrtOptions {
        latency: Duration::from_millis(120),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        streamid: Some(format!("#!::r=a,s={srt_token},m=request")),
        ..gammity_srt::SrtOptions::default()
    };
    let remote = format!("127.0.0.1:{srt_port}");
    let mut caller = tokio::time::timeout(WAIT, async {
        loop {
            match gammity_srt::connect(&remote, &opts).await {
                Ok(c) => return c,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .expect("the SRT listener accepts the caller");
    assert!(
        tokio::time::timeout(WAIT, caller.recv())
            .await
            .unwrap()
            .is_some()
    );
    let srt = session_of(&s, "cat", "srt").expect("cat's SRT session");
    let (_, mut cat_ts) = s
        .open_stream(&format!("/play/a?token={}", token("cat", 1, "c2")), 1316)
        .await;
    wait("the SRT session is replaced", || srt.is_closed()).await;
    assert_eq!(srt.close_reason(), Some(REPLACED));
    let ended = tokio::time::timeout(WAIT, async { while caller.recv().await.is_some() {} }).await;
    assert!(ended.is_ok(), "the replaced SRT caller is disconnected");
    reads(&mut cat_ts, 10_000).await;

    // A limit of 2 keeps two sessions and replaces the third's oldest.
    let (_, _d1) = s
        .open_stream(&format!("/play/a?token={}", token("dan", 2, "d1")), 1316)
        .await;
    let d1 = session_of(&s, "dan", "http_ts").unwrap();
    let (_, _d2) = s
        .open_stream(&format!("/play/b?token={}", token("dan", 2, "d2")), 1316)
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!d1.is_closed());
    let (_, _d3) = s
        .open_stream(&format!("/play/a?token={}", token("dan", 2, "d3")), 1316)
        .await;
    wait("the oldest of three is replaced", || d1.is_closed()).await;
    assert_eq!(s.sessions.viewer_sessions("dan").len(), 2);

    // `on_limit: "refuse"`: the second session of the viewer gets 429, the first plays on.
    let strict = |jti: &str| {
        sign(
            "s1",
            &Claims {
                exp: now() + 600,
                sub: Some("eve".into()),
                jti: Some(jti.into()),
                ..Claims::default()
            },
        )
    };
    let (_, mut eve) = s
        .open_stream(&format!("/play/r?token={}", strict("e1")), 1316)
        .await;
    assert_eq!(
        status(&s, &format!("/play/r?token={}", strict("e2"))).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    reads(&mut eve, 10_000).await;

    // `on_limit: "notice"`: the older HTTP-TS connection goes on with the notice stream for
    // `notice_s`, as a session of that stream, then ends.
    let noticed = |jti: &str| {
        sign(
            "n1",
            &Claims {
                exp: now() + 600,
                sub: Some("fay".into()),
                jti: Some(jti.into()),
                ..Claims::default()
            },
        )
    };
    let (_, mut fay_old) = s
        .open_stream(&format!("/play/n?token={}", noticed("f1")), 1316)
        .await;
    let fay_first = session_of(&s, "fay", "http_ts").expect("fay's session");
    let (_, mut fay_new) = s
        .open_stream(&format!("/play/n?token={}", noticed("f2")), 1316)
        .await;
    wait("the older session switches", || fay_first.is_closed()).await;
    assert_eq!(fay_first.close_reason(), Some(REPLACED));
    let slate = s
        .sessions
        .list()
        .into_iter()
        .find(|x| x.stream().as_str() == "slate" && x.user() == Some("fay"))
        .expect("a session of the notice stream on the old connection");
    assert_eq!(slate.viewer(), None, "the notice session does not count");
    reads(&mut fay_old, 20_000).await;
    assert!(
        reads_to_end(&mut fay_old).await,
        "the notice ends after notice_s"
    );
    assert_eq!(slate.close_reason(), Some("max_duration"));
    reads(&mut fay_new, 20_000).await;
    assert_eq!(s.sessions.viewer_sessions("fay").len(), 1);

    // Refusals: expired, signed with another key, outside the stream scope, revoked, none.
    let expired = sign(
        "k1",
        &Claims {
            exp: now() - 3600,
            ..Claims::default()
        },
    );
    let wrong = keyring("k1", "another-secret-of-at-least-32-chars").keys()[0]
        .sign(&Claims {
            exp: now() + 60,
            ..Claims::default()
        })
        .unwrap();
    let scoped = sign(
        "k1",
        &Claims {
            exp: now() + 60,
            streams: Some(vec!["b".into()]),
            ..Claims::default()
        },
    );
    let revoked = sign(
        "k1",
        &Claims {
            exp: now() + 60,
            jti: Some("revoked-id".into()),
            ..Claims::default()
        },
    );
    for (uri, want) in [
        (format!("/play/a?token={expired}"), StatusCode::UNAUTHORIZED),
        (format!("/play/a?token={wrong}"), StatusCode::UNAUTHORIZED),
        (format!("/play/a?token={scoped}"), StatusCode::FORBIDDEN),
        (format!("/play/a?token={revoked}"), StatusCode::UNAUTHORIZED),
        ("/play/a".to_owned(), StatusCode::UNAUTHORIZED),
        (
            format!("/hls/a/index.m3u8?token={expired}"),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        assert_eq!(status(&s, &uri).await, want, "{uri}");
    }

    // The records carry the viewer and the reason.
    drop(first);
    s.api.session_stats().flush().await;
    // A day either side, so the check holds around midnight in any time zone.
    let today = gammity_api::session_stats::record::day_of(
        gammity_api::session_stats::record::unix_ms(SystemTime::now()),
    );
    let day = gammity_api::session_stats::record::day_name;
    let r = s
        .get(&format!(
            "/api/v1/stats/sessions?from={}&to={}",
            day(today - 1),
            day(today + 1)
        ))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let records = r.json()["data"]["records"].as_array().unwrap().clone();
    let replaced: Vec<&Value> = records
        .iter()
        .filter(|x| x["end_reason"] == REPLACED)
        .collect();
    assert!(
        replaced
            .iter()
            .any(|x| x["viewer"] == "ann" && x["protocol"] == "http_ts"),
        "{records:?}"
    );
    assert!(
        replaced
            .iter()
            .any(|x| x["viewer"] == "bob" && x["protocol"] == "hls")
    );
    assert!(
        replaced
            .iter()
            .any(|x| x["viewer"] == "cat" && x["protocol"] == "srt")
    );
    // The live list shows the viewer too.
    let live = s.get("/api/v1/sessions").await.json();
    assert!(
        live["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["viewer"] == "ann"),
        "{live}"
    );
}

/// A token of the `viewers` backend bound to one session (`bind: "session"`).
fn bound_token(jti: &str) -> String {
    sign(
        "k1",
        &Claims {
            exp: now() + 600,
            jti: Some(jti.to_owned()),
            bind: Some("session".to_owned()),
            ..Claims::default()
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_bound_to_one_session_stays_with_its_client() {
    let s = Server::start("viewer-tokens-bind", &config(free_udp_port())).await;
    on_air(&s, &["a", "b"]).await;
    let get_from = |uri: String, peer: &'static str, ua: &'static str| {
        let s = &s;
        async move {
            let headers: Vec<(&str, &str)> = if ua.is_empty() {
                Vec::new()
            } else {
                vec![("user-agent", ua)]
            };
            tokio::time::timeout(
                Duration::from_secs(5),
                s.call(Method::GET, &uri, peer, &headers),
            )
            .await
            .map_or(StatusCode::OK, |r| r.status)
        }
    };

    // HTTP-TS: the first connection binds the token to its address.
    let t = bound_token("bind-1");
    let (_, mut first) = s.open_stream(&format!("/play/a?token={t}"), 1316).await;
    let ts = s
        .sessions
        .list()
        .into_iter()
        .find(|x| x.stream().as_str() == "a" && !x.is_closed())
        .expect("the bound session");
    // Another client is refused, on any stream and protocol, before a session opens.
    for uri in [
        format!("/play/a?token={t}"),
        format!("/play/b?token={t}"),
        format!("/hls/a/index.m3u8?token={t}"),
    ] {
        assert_eq!(
            get_from(uri.clone(), "192.0.2.9", "").await,
            StatusCode::FORBIDDEN,
            "{uri}"
        );
    }
    assert!(!ts.is_closed(), "the bound session plays on");
    reads(&mut first, 20_000).await;
    // The same client again (a reconnect): the new connection replaces the old one.
    let (_, mut again) = s.open_stream(&format!("/play/b?token={t}"), 1316).await;
    wait("the older session is replaced", || ts.is_closed()).await;
    assert_eq!(ts.close_reason(), Some(REPLACED));
    assert!(reads_to_end(&mut first).await, "the old connection ends");
    reads(&mut again, 20_000).await;

    // HLS: the playlist session is the token's requests from one address and User-Agent.
    let h = bound_token("bind-2");
    let playlist = format!("/hls/a/index.m3u8?token={h}");
    let deadline = tokio::time::Instant::now() + WAIT;
    while get_from(playlist.clone(), "127.0.0.1", "living-room-tv").await != StatusCode::OK {
        assert!(tokio::time::Instant::now() < deadline, "no HLS playlist");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        get_from(playlist.clone(), "127.0.0.1", "living-room-tv").await,
        StatusCode::OK,
        "the same player continues its session"
    );
    assert_eq!(
        get_from(playlist.clone(), "127.0.0.1", "someone-elses-phone").await,
        StatusCode::FORBIDDEN,
        "another player behind the same address is refused"
    );
    assert_eq!(
        get_from(playlist.clone(), "198.51.100.4", "living-room-tv").await,
        StatusCode::FORBIDDEN,
        "the same player name from another address is refused"
    );
    assert_eq!(
        s.sessions
            .list()
            .into_iter()
            .filter(|x| x.protocol().as_str() == "hls" && !x.is_closed())
            .count(),
        1
    );

    // An unknown binding is not ignored.
    let odd = sign(
        "k1",
        &Claims {
            exp: now() + 600,
            bind: Some("device".to_owned()),
            ..Claims::default()
        },
    );
    assert_eq!(
        status(&s, &format!("/play/a?token={odd}")).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_are_generated_rotated_and_exported_through_the_api() {
    let file = fixture("h264_aac_spts.ts");
    let text = format!(
        r#"{{ "version": 1,
          "streams": [{{ "id": "a", "inputs": [{{ "type": "file", "id": "f", "path": "{file}" }}],
                         "outputs": [{{ "type": "http_ts", "id": "http" }}] }}] }}"#
    );
    let s = Server::start("viewer-token-keys", &text).await;
    on_air(&s, &["a"]).await;

    // One call: a backend with a generated Ed25519 key, used by the default play policy.
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/access/signed",
            Some(&s.revision()),
            &json!({ "alg": "ed25519", "use_for_play": true }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let backend = &r.json()["data"]["backend"];
    assert_eq!(backend["id"], "viewers");
    assert_eq!(backend["used_by"], json!(["auth.play"]));
    let first_kid = backend["keys"][0]["kid"].as_str().unwrap().to_owned();
    assert_eq!(backend["keys"][0]["state"], "signing");
    assert_eq!(status(&s, "/play/a").await, StatusCode::UNAUTHORIZED);

    // The config shows the key, its secret redacted.
    let config = s.get("/api/v1/config").await.json();
    let key = &config["data"]["config"]["auth"]["backends"][0]["keys"][0];
    assert_eq!(key["secret"], "***", "{config}");

    let sign = async |viewer: &str| {
        let r = s
            .call_json(
                Method::POST,
                "/api/v1/access/signed/viewers/sign",
                None,
                &json!({ "viewer": viewer, "streams": ["a"], "ttl_s": 600 }),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.json()["data"].clone()
    };
    let issued = sign("ann").await;
    assert_eq!(issued["kid"], first_kid.as_str());
    let old_token = issued["token"].as_str().unwrap().to_owned();
    let (_, old_play) = s
        .open_stream(&format!("/play/a?token={old_token}"), 1316)
        .await;
    drop(old_play);

    // The JWKS has the public key; the secret is revealed on request.
    let jwks = s.get("/api/v1/access/signed/viewers/jwks").await.json();
    assert_eq!(jwks["keys"][0]["kid"], first_kid.as_str());
    assert_eq!(jwks["keys"][0]["crv"], "Ed25519");
    let secret = s
        .call_json(
            Method::POST,
            &format!("/api/v1/access/signed/viewers/keys/{first_kid}/secret"),
            None,
            &json!({}),
        )
        .await
        .json();
    assert!(
        secret["data"]["private_key_pem"]
            .as_str()
            .unwrap()
            .starts_with("-----BEGIN PRIVATE KEY-----")
    );

    // Rotation: a new key signs, the old token keeps working during the overlap.
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/access/signed/viewers/keys",
            Some(&s.revision()),
            &json!({ "overlap_s": 3600 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let keys = r.json()["data"]["backend"]["keys"].clone();
    assert_eq!(keys[0]["state"], "retiring");
    assert_eq!(keys[1]["state"], "signing");
    let fresh = sign("ann").await;
    assert_ne!(fresh["kid"], first_kid.as_str());
    let (_, a) = s
        .open_stream(&format!("/play/a?token={old_token}"), 1316)
        .await;
    drop(a);
    let (_, b) = s
        .open_stream(
            &format!("/play/a?token={}", fresh["token"].as_str().unwrap()),
            1316,
        )
        .await;
    drop(b);

    // Retiring the old key at once (a rotation with no overlap) ends the old token.
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/access/signed/viewers/keys",
            Some(&s.revision()),
            &json!({ "overlap_s": 0 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.wait_until("the old key is retired", async |s| {
        status(s, &format!("/play/a?token={old_token}")).await == StatusCode::UNAUTHORIZED
    })
    .await;

    // Revocation by token id.
    let victim = sign("bob").await;
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/access/signed/viewers/revoke",
            Some(&s.revision()),
            &json!({ "jti": victim["jti"] }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.wait_until("the token is revoked", async |s| {
        status(
            s,
            &format!("/play/a?token={}", victim["token"].as_str().unwrap()),
        )
        .await
            == StatusCode::UNAUTHORIZED
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revealing_a_key_held_in_the_environment_shows_the_reference_not_the_value() {
    // `PATH` is always set and long enough for an hs256 key; it stands for any variable of
    // the process environment, such as a cloud credential.
    let value = std::env::var("PATH").expect("PATH is set");
    assert!(
        value.chars().count() >= 32,
        "PATH is too short for this test"
    );
    let file = fixture("h264_aac_spts.ts");
    let text = format!(
        r#"{{ "version": 1,
          "auth": {{ "backends": [
            {{ "type": "signed", "id": "envkeys",
               "keys": [{{ "kid": "e1", "secret": "${{env:PATH}}" }}] }} ] }},
          "streams": [{{ "id": "a", "inputs": [{{ "type": "file", "id": "f", "path": "{file}" }}],
                         "outputs": [{{ "type": "http_ts", "id": "http" }}] }}] }}"#
    );
    let s = Server::start("viewer-token-env-reveal", &text).await;
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/access/signed/envkeys/keys/e1/secret",
            None,
            &json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let data = r.json()["data"].clone();
    assert_eq!(data["secret"], "${env:PATH}", "{data}");
    assert!(data.get("private_key_pem").is_none(), "{data}");
    assert!(!r.text.contains(&value), "the environment value leaked");

    // The key still signs with the resolved value: only the reveal shows the reference.
    let r = s
        .call_json(
            Method::POST,
            "/api/v1/access/signed/envkeys/sign",
            None,
            &json!({ "viewer": "ann", "streams": ["a"], "ttl_s": 600 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let issued = r.json()["data"]["token"].as_str().unwrap().to_owned();
    let claims = keyring("e1", &value)
        .verify(&issued, now(), 0, true)
        .unwrap();
    assert_eq!(claims.sub.as_deref(), Some("ann"));
}
