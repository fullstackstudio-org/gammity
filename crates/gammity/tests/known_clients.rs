//! Known clients end to end: real HTTP-TS and HLS clients against a running engine, the
//! `client` of the session API (with its filter), a reload that relabels open sessions
//! without restarting anything, and the session records, summary and CSV.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, SystemTime};

use axum::http::{Method, StatusCode};
use common::{Server, fixture};
use gammity_api::session_stats::record::{day_name, day_of, unix_ms};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

fn config(known_clients: &Value) -> String {
    config_with(&json!({ "known_clients": known_clients }))
}

fn config_with(settings: &Value) -> String {
    serde_json::to_string_pretty(&json!({
        "version": 1,
        "settings": settings,
        "streams": [{
            "id": "news",
            "name": "News 24",
            "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
            "outputs": [
                { "type": "http_ts", "id": "http" },
                { "type": "hls", "id": "hls", "segment_s": 1, "window": 4 }
            ]
        }]
    }))
    .unwrap()
}

fn clients(local_name: &str) -> Value {
    json!([
        { "name": local_name, "match": ["127.0.0.0/8", "::1"], "description": "this machine" },
        { "name": "HLS box", "match": ["192.0.2.64/26"] },
        // Never reached for the addresses above: the first match wins.
        { "name": "everything", "match": ["0.0.0.0/0"] }
    ])
}

async fn sessions(s: &Server, query: &str) -> Vec<Value> {
    let r = s.get(&format!("/api/v1/sessions{query}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.json()["data"].as_array().unwrap().clone()
}

async fn one_session(s: &Server, ip: &str) -> Value {
    sessions(s, "")
        .await
        .into_iter()
        .find(|x| x["ip"] == ip)
        .unwrap_or_else(|| panic!("no session of {ip}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_carry_the_known_client_and_a_reload_relabels_them() {
    let s = Server::start("knownclients", &config(&clients("workstation"))).await;
    s.wait_until("the stream is on air", async |s| {
        s.row("news").await["status"] == "onair"
    })
    .await;

    // An HTTP-TS client from loopback, and an HLS client from another address.
    let (_, mut conn) = s.open_stream("/play/news", 20_000).await;
    let playlist = s
        .call(Method::GET, "/hls/news/index.m3u8", "192.0.2.77", &[])
        .await;
    assert_eq!(playlist.status, StatusCode::OK, "{}", playlist.text);
    s.wait_until("both sessions are listed", async |s| {
        sessions(s, "").await.len() == 2
    })
    .await;

    let local = one_session(&s, "127.0.0.1").await;
    assert_eq!(local["client"], "workstation");
    assert_eq!(one_session(&s, "192.0.2.77").await["client"], "HLS box");
    let id = local["id"].clone();

    // The filter on the list: one name, several names, an unknown name.
    let only = sessions(&s, "?client=workstation").await;
    assert_eq!(only.len(), 1);
    assert_eq!(only[0]["protocol"], "http_ts");
    assert_eq!(sessions(&s, "?client=workstation,HLS%20box").await.len(), 2);
    assert!(sessions(&s, "?client=nobody").await.is_empty());

    // A reload that only renames the client: the same session, still connected, new label.
    s.write_config(&config(&clients("desk")));
    s.wait_until("the session is relabelled", async |s| {
        let list = sessions(s, "?client=desk").await;
        list.len() == 1 && list[0]["id"] == id
    })
    .await;
    assert_eq!(s.row("news").await["status"], "onair");
    let mut more = [0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(10), conn.read(&mut more))
        .await
        .expect("the connection stayed open")
        .unwrap();
    assert!(n > 0, "the HTTP-TS client lost its stream by the relabel");

    // Taking the list away unlabels the open sessions, again without a restart.
    s.write_config(&config(&json!([])));
    s.wait_until("the label is gone", async |s| {
        let s = one_session(s, "127.0.0.1").await;
        s.get("client").is_none() && s["id"] == id
    })
    .await;
    s.write_config(&config(&clients("workstation")));
    s.wait_until("the label is back", async |s| {
        one_session(s, "127.0.0.1").await["client"] == "workstation"
    })
    .await;
    drop(conn);

    // The ended session is a record with the client, in the summary and in the CSV (last column).
    s.wait_until("the HTTP-TS session ended", async |s| {
        sessions(s, "?client=workstation").await.is_empty()
    })
    .await;
    s.api.session_stats().flush().await;
    let today = day_of(unix_ms(SystemTime::now()));
    let range = format!("from={}&to={}", day_name(today - 1), day_name(today + 1));
    let records = s
        .get(&format!(
            "/api/v1/stats/sessions?{range}&client=workstation"
        ))
        .await
        .json();
    let records = records["data"]["records"].as_array().unwrap();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["client"], "workstation");
    assert_eq!(records[0]["protocol"], "http_ts");
    let none = s
        .get(&format!("/api/v1/stats/sessions?{range}&client=nobody"))
        .await
        .json();
    assert!(none["data"]["records"].as_array().unwrap().is_empty());

    let summary = s
        .get(&format!("/api/v1/stats/summary?{range}&group_by=client"))
        .await
        .json();
    let row = summary["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["client"] == "workstation")
        .unwrap();
    assert_eq!(row["sessions"], 1);
    assert_eq!(row["streams"], 1);
    assert!(row["bytes"].as_u64().unwrap() >= 20_000);
    assert_eq!(summary["data"]["group_by"], json!(["client"]));

    let csv = s
        .get(&format!(
            "/api/v1/stats/export.csv?{range}&client=workstation"
        ))
        .await;
    assert_eq!(csv.status, StatusCode::OK);
    let mut lines = csv.text.lines();
    assert!(
        lines
            .next()
            .unwrap()
            .ends_with(",rendition,client,client_claimed,client_app,country,viewer")
    );
    assert!(
        lines
            .next()
            .unwrap()
            .ends_with(",client_closed,,workstation,,,,")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clients_and_players_match_on_user_agent_and_address() {
    let settings = json!({
        "known_clients": [
            { "name": "Box", "match": ["198.51.100.0/24"], "user_agents": ["exo"], "combine": "all" },
            { "name": "Flussonic", "user_agents": ["Flussonic"] },
            { "name": "Office", "match": ["192.0.2.0/24"] }
        ],
        "known_players": [
            { "name": "Set-top", "user_agent": ["ExoPlayer"], "addresses": ["198.51.100.0/24"], "combine": "all" },
            { "name": "Lab net", "addresses": ["192.0.2.0/24"] }
        ]
    });
    let s = Server::start("knownclients-ua", &config_with(&settings)).await;
    s.wait_until("the stream is on air", async |s| {
        s.row("news").await["status"] == "onair"
    })
    .await;
    for (ip, ua) in [
        ("198.51.100.5", "ExoPlayerLib/2.19"),
        ("198.51.100.6", "curl/8.0"),
        ("192.0.2.90", "Flussonic/26.11"),
        ("192.0.2.91", "curl/8.0"),
    ] {
        let r = s
            .call(
                Method::GET,
                "/hls/news/index.m3u8",
                ip,
                &[("user-agent", ua)],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }
    s.wait_until("all sessions are listed", async |s| {
        sessions(s, "").await.len() == 4
    })
    .await;
    // Both listed (all): the address and the user agent are both needed.
    let both = one_session(&s, "198.51.100.5").await;
    assert_eq!(both["client"], "Box");
    assert_eq!(both["player"], "Set-top");
    let wrong_agent = one_session(&s, "198.51.100.6").await;
    assert!(wrong_agent.get("client").is_none(), "{wrong_agent}");
    assert!(wrong_agent.get("player").is_none(), "{wrong_agent}");
    // User agent alone names a client from any address, and the first entry wins over the network.
    assert_eq!(one_session(&s, "192.0.2.90").await["client"], "Flussonic");
    assert_eq!(one_session(&s, "192.0.2.91").await["client"], "Office");
    // An address-only player.
    assert_eq!(one_session(&s, "192.0.2.91").await["player"], "Lab net");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_list_is_refused_and_leaves_the_names_alone() {
    let s = Server::start("knownclients-bad", &config(&clients("workstation"))).await;
    s.wait_until("the stream is on air", async |s| {
        s.row("news").await["status"] == "onair"
    })
    .await;
    let (_, conn) = s.open_stream("/play/news", 1_000).await;
    s.wait_until("the session is listed", async |s| {
        sessions(s, "").await.len() == 1
    })
    .await;

    // Two clients with one name: the reload is rejected, the old names stay.
    let dup = json!([
        { "name": "twin", "match": ["127.0.0.1"] },
        { "name": "twin", "match": ["10.0.0.1"] }
    ]);
    s.write_config(&config(&dup));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(one_session(&s, "127.0.0.1").await["client"], "workstation");
    drop(conn);
}

/// A config with an SRT listener too, and an IP allow list for playback when `allow` is given.
fn claim_config(srt_port: u16, known: &Value, allow: Option<&str>) -> String {
    let mut c: Value = serde_json::from_str(&config(known)).unwrap();
    c["streams"][0]["outputs"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "type": "srt", "id": "srt", "mode": "listener", "host": "127.0.0.1", "port": srt_port }));
    if let Some(net) = allow {
        c["auth"] = json!({ "play": { "allow": [net] } });
    }
    serde_json::to_string_pretty(&c).unwrap()
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claimed_client_name_shows_for_http_and_srt_callers() {
    let srt_port = free_udp_port();
    let s = Server::start(
        "claimed",
        &claim_config(
            srt_port,
            &json!([{ "name": "known box", "match": ["192.0.2.64/26"] }]),
            None,
        ),
    )
    .await;
    s.wait_until("the stream is on air", async |s| {
        s.row("news").await["status"] == "onair"
    })
    .await;

    // HTTP-TS: the `client` parameter names the caller; the address matches no known client.
    let (_, _http) = s.open_stream("/play/news?client=transcoder99", 1_000).await;
    // HLS from a known address that also claims a name: both are kept, the known name leads.
    let playlist = s
        .call(
            Method::GET,
            "/hls/news/index.m3u8?client=transcoder77",
            "192.0.2.77",
            &[],
        )
        .await;
    assert_eq!(playlist.status, StatusCode::OK, "{}", playlist.text);

    // SRT: the `u` field of the access control stream id.
    let opts = gammity_srt::SrtOptions {
        latency: Duration::from_millis(200),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        streamid: Some("#!::r=news,a=v26.11-0-release,u=transcoder55,m=request".to_owned()),
        ..gammity_srt::SrtOptions::default()
    };
    let remote = format!("127.0.0.1:{srt_port}");
    let _srt = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match gammity_srt::connect(&remote, &opts).await {
                Ok(c) => return c,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .expect("the SRT output accepted a caller");

    s.wait_until("three sessions are listed", async |s| {
        sessions(s, "").await.len() == 3
    })
    .await;
    let all = sessions(&s, "").await;
    let of = |protocol: &str| {
        all.iter()
            .find(|x| x["protocol"] == protocol)
            .unwrap()
            .clone()
    };
    let http = of("http_ts");
    assert_eq!(http["client_claimed"], "transcoder99");
    assert!(http.get("client").is_none());
    let hls = of("hls");
    assert_eq!(hls["client"], "known box");
    assert_eq!(hls["client_claimed"], "transcoder77");
    let srt = of("srt");
    assert_eq!(srt["client_claimed"], "transcoder55");
    assert_eq!(srt["client_app"], "v26.11-0-release");
    assert!(http.get("client_app").is_none());
    assert!(srt.get("client").is_none());

    // The filter finds a claimed name like a known one.
    let found = sessions(&s, "?client=transcoder99").await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["protocol"], "http_ts");
    assert_eq!(
        sessions(&s, "?client=known%20box,transcoder55").await.len(),
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claimed_name_never_admits_or_refuses_anybody() {
    // Playback is open to 192.0.2.0/24 only.
    let s = Server::start(
        "claimed-access",
        &claim_config(free_udp_port(), &json!([]), Some("192.0.2.0/24")),
    )
    .await;
    s.wait_until("the stream is on air", async |s| {
        s.row("news").await["status"] == "onair"
    })
    .await;
    // A caller outside the list claims to be anybody: still refused, and no session exists.
    for name in ["admin", "known%20box", "192.0.2.10", "transcoder99"] {
        let r = s
            .call(
                Method::GET,
                &format!("/hls/news/index.m3u8?client={name}"),
                "203.0.113.5",
                &[],
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{name}: {}", r.text);
    }
    assert!(sessions(&s, "").await.is_empty());
    // A caller inside the list is admitted with or without a claim, whatever the name is.
    for uri in [
        "/hls/news/index.m3u8",
        "/hls/news/index.m3u8?client=%C2%A0",
        "/hls/news/index.m3u8?client=not-a-real-machine",
    ] {
        let r = s.call(Method::GET, uri, "192.0.2.20", &[]).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text);
    }
}
