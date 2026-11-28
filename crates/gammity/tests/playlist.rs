//! M3U playlists: the entries follow the access policy of the requester, carry the stream
//! attributes, pass the token on, and never start an on-demand stream.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::{Method, StatusCode, header};
use common::{Server, fixture};

const PASSWORD: &str = "correct horse battery staple";
const SECRET: &str = "play-token-secret-for-tests";

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn config(enabled: bool) -> String {
    let input = format!(
        r#"[{{ "type": "file", "id": "f", "path": "{}" }}]"#,
        fixture("h264_aac_spts.ts")
    );
    format!(
        r#"{{ "version": 1,
          "http": {{ "playlist": {{ "enabled": {enabled} }} }},
          "users": [{{ "name": "ann", "role": "observer", "password_hash": "{}" }}],
          "streams": [
            {{ "id": "news", "name": "News One", "category": "News",
               "logo": "https://img.example.net/news.png", "tvg_id": "news.nl", "inputs": {input},
               "outputs": [ {{ "type": "hls", "id": "hls" }}, {{ "type": "http_ts", "id": "ts" }} ] }},
            {{ "id": "od", "on_demand": {{ "idle_timeout_s": 1 }}, "inputs": {input},
               "outputs": [ {{ "type": "http_ts", "id": "ts" }} ] }},
            {{ "id": "lan", "inputs": {input}, "play": {{ "allow": ["10.0.0.0/8"] }},
               "outputs": [ {{ "type": "http_ts", "id": "ts" }} ] }},
            {{ "id": "tok", "inputs": {input},
               "play": {{ "require": "token", "token_secret": "{SECRET}" }},
               "outputs": [ {{ "type": "http_ts", "id": "ts" }} ] }},
            {{ "id": "usr", "inputs": {input}, "play": {{ "require": "user" }},
               "outputs": [ {{ "type": "http_ts", "id": "ts" }} ] }},
            {{ "id": "off", "enabled": false, "inputs": {input},
               "outputs": [ {{ "type": "http_ts", "id": "ts" }} ] }}
          ] }}"#,
        hash(PASSWORD)
    )
}

/// The `#EXTINF` names and URLs of a playlist, as `(id of the stream, url)`.
fn entries(text: &str) -> Vec<(String, String)> {
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("#EXTM3U"), "{text}");
    let mut out = Vec::new();
    while let Some(info) = lines.next() {
        assert!(info.starts_with("#EXTINF:-1 "), "{info}");
        let id = info
            .split("tvg-id=\"")
            .nth(1)
            .and_then(|r| r.split('"').next())
            .unwrap()
            .to_owned();
        out.push((id, lines.next().unwrap().to_owned()));
    }
    out
}

fn ids(text: &str) -> Vec<String> {
    entries(text).into_iter().map(|(id, _)| id).collect()
}

#[tokio::test]
async fn the_playlist_lists_what_the_requester_may_play() {
    let s = Server::start("playlist", &config(true)).await;
    let host = [("host", "tv.example.net")];

    // An anonymous client outside the LAN: open streams only. The disabled stream is not
    // listed, the on-demand stream is (and stays idle).
    let r = s
        .call(Method::GET, "/playlist.m3u8", "192.0.2.10", &host)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.headers[header::CONTENT_TYPE],
        "application/vnd.apple.mpegurl"
    );
    assert_eq!(r.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(ids(&r.text), ["news.nl", "od"], "{}", r.text);
    let first = r.text.lines().nth(1).unwrap();
    assert_eq!(
        first,
        "#EXTINF:-1 tvg-id=\"news.nl\" tvg-name=\"News One\" \
         tvg-logo=\"https://img.example.net/news.png\" group-title=\"News\",News One"
    );
    // HLS is the default; a stream without HLS output points to its HTTP-TS output.
    let urls: Vec<String> = entries(&r.text).into_iter().map(|(_, u)| u).collect();
    assert_eq!(
        urls,
        [
            "http://tv.example.net/hls/news/index.m3u8",
            "http://tv.example.net/play/od"
        ]
    );

    // `?type=ts` and the `.m3u` name.
    let r = s
        .call(Method::GET, "/playlist.m3u?type=ts", "192.0.2.10", &host)
        .await;
    assert_eq!(r.headers[header::CONTENT_TYPE], "audio/x-mpegurl");
    assert_eq!(entries(&r.text)[0].1, "http://tv.example.net/play/news");

    // Without a Host header the URLs are relative.
    let r = s
        .call(Method::GET, "/playlist.m3u8", "192.0.2.10", &[])
        .await;
    assert_eq!(entries(&r.text)[0].1, "/hls/news/index.m3u8");

    // From the LAN the CIDR-restricted stream appears.
    let r = s
        .call(Method::GET, "/playlist.m3u8", "10.1.2.3", &host)
        .await;
    assert_eq!(ids(&r.text), ["news.nl", "od", "lan"]);

    // A signed token opens its stream and travels on to the URLs.
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let token = gammity_api::auth::sign_play_token(SECRET.as_bytes(), "tok", exp, None);
    let uri = format!("/playlist.m3u8?token={token}&expires={exp}");
    let r = s.call(Method::GET, &uri, "192.0.2.10", &host).await;
    assert_eq!(ids(&r.text), ["news.nl", "od", "tok"], "{}", r.text);
    for (_, url) in entries(&r.text) {
        assert!(
            url.ends_with(&format!("?token={token}&expires={exp}")),
            "{url}"
        );
    }
    // A wrong token does not.
    let r = s
        .call(
            Method::GET,
            "/playlist.m3u8?token=deadbeef&expires=99999999999",
            "192.0.2.10",
            &host,
        )
        .await;
    assert_eq!(ids(&r.text), ["news.nl", "od"]);

    // A logged-in user sees the streams that need a user.
    let login = s.login("192.0.2.10", "ann", PASSWORD).await;
    assert_eq!(login.status, StatusCode::OK, "{}", login.text);
    let cookie = login.headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let r = s
        .call(
            Method::GET,
            "/playlist.m3u8",
            "192.0.2.10",
            &[("host", "tv.example.net"), ("cookie", &cookie)],
        )
        .await;
    assert_eq!(ids(&r.text), ["news.nl", "od", "usr"], "{}", r.text);

    // Building playlists never started the on-demand stream.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rows = s
        .call(
            Method::GET,
            "/api/v1/streams",
            "192.0.2.10",
            &[("cookie", &cookie)],
        )
        .await
        .json();
    let od = rows["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "od")
        .unwrap();
    assert_eq!(od["status"], "idle", "{od}");
}

#[tokio::test]
async fn the_playlist_is_off_by_default() {
    let s = Server::start("playlist-off", &config(false)).await;
    let r = s
        .call(Method::GET, "/playlist.m3u8", "192.0.2.10", &[])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    let r = s
        .call(Method::POST, "/playlist.m3u8", "192.0.2.10", &[])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
