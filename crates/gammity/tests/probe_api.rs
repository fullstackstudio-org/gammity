//! The test, probe and helper endpoints of the dashboard (task 18.5, B1): "Save & test"
//! against local fake receivers, the probe of an input, the connection test of a push output,
//! the capture of a stream, the ECM view, the multicast suggestion and the interface list.
//!
//! Every test checks the same two rules: the answer never holds a secret of the entry (a `***`
//! is replaced by the stored secret of the same id, and the stored value never comes back), and
//! nothing changes (the revision of the config stays the same).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{Method, StatusCode};
use common::{Reply, Server, fixture};
use gammity_cas::newcamd::{CardData, CardProvider};
use gammity_cas::testing::{FakeNewcamdConfig, FakeNewcamdServer};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const CAM_PASSWORD: &str = "cam-password-secret";
const DES_HEX: &str = "0102030405060708091011121314";
const EPG_TOKEN: &str = "epg-token-secret";
const HEADER_SECRET: &str = "header-secret-value";
const STATIC_TOKEN: &str = "static-token-secret";
const PEER_KEY: &str = "peer-link-key-0123456789abcdef-0123456789";
const SRT_PASSPHRASE: &str = "srt-passphrase-secret";
const SECRETS: [&str; 7] = [
    CAM_PASSWORD,
    DES_HEX,
    EPG_TOKEN,
    HEADER_SECRET,
    STATIC_TOKEN,
    PEER_KEY,
    SRT_PASSPHRASE,
];

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn closed_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A local HTTP server: `handler` sees the request line (path and query) and the headers,
/// and answers `(status, content type, body)`. Every request line is kept.
async fn http_server(
    handler: impl Fn(&str, &axum::http::HeaderMap) -> (u16, &'static str, String)
    + Send
    + Sync
    + 'static,
) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&seen);
    let handler = Arc::new(handler);
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let log = Arc::clone(&log);
        let handler = Arc::clone(&handler);
        async move {
            let line = request
                .uri()
                .path_and_query()
                .map(ToString::to_string)
                .unwrap_or_default();
            log.lock().unwrap().push(line.clone());
            let (status, kind, body) = handler(&line, request.headers());
            (
                StatusCode::from_u16(status).unwrap(),
                [("content-type", kind)],
                body,
            )
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, seen)
}

fn civil(days: i64) -> (i64, i64, i64) {
    // Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn xmltv_time(unix: i64) -> String {
    let (y, m, d) = civil(unix.div_euclid(86_400));
    let s = unix.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

fn xmltv() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><tv><channel id="ch1"><display-name>One</display-name></channel><channel id="ch2"><display-name>Two</display-name></channel><programme start="{}" stop="{}" channel="ch1"><title>Show</title></programme></tv>"#,
        xmltv_time(now + 3600),
        xmltv_time(now + 7200)
    )
}

/// A cheap argon2id hash (tests only).
fn hash(password: &str) -> String {
    use argon2::password_hash::PasswordHasher;
    let params = argon2::Params::new(8, 1, 1, None).unwrap();
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

struct Rig {
    server: Server,
    cam: FakeNewcamdServer,
    epg_seen: Arc<Mutex<Vec<String>>>,
    hook_port: u16,
    zbx_port: u16,
    udp_port: u16,
    _keep: Vec<TcpListener>,
}

impl Rig {
    async fn start(tag: &str) -> Self {
        let cam = FakeNewcamdServer::start(FakeNewcamdConfig {
            user: "tester".into(),
            password: CAM_PASSWORD.into(),
            des_key: [1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0x12, 0x13, 0x14],
            card: CardData {
                caid: 0x7F01,
                au: true,
                ua: [0, 0, 0, 0, 1, 2, 3, 4],
                providers: vec![CardProvider {
                    ident: 0x0102,
                    sa: [0; 8],
                }],
            },
            delay: Duration::from_millis(10),
        })
        .await
        .unwrap();
        let (epg, epg_seen) = http_server(|_, _| (200, "application/xml", xmltv())).await;
        let (auth, _) = http_server(|line, headers| {
            let good = headers
                .get("x-key")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == HEADER_SECRET)
                && line.contains("token=good");
            if good {
                (
                    200,
                    "application/json",
                    r#"{"allow":true,"user":"bob"}"#.into(),
                )
            } else {
                (
                    403,
                    "application/json",
                    r#"{"allow":false,"reason":"not on the list"}"#.into(),
                )
            }
        })
        .await;
        let (hook, _) = http_server(|_, _| (200, "text/plain", "ok".into())).await;
        let zbx = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let zbx_port = zbx.local_addr().unwrap().port();
        let udp_port = free_port();
        let text = json!({
            "version": 1,
            "softcam": [{
                "id": "cam1", "type": "newcamd", "host": "127.0.0.1",
                "port": cam.addr().port(), "user": "tester",
                "password": CAM_PASSWORD, "des_key": DES_HEX
            }],
            "epg": { "sources": [{
                "id": "guide", "type": "xmltv",
                "url": format!("http://{epg}/guide.xml?token={EPG_TOKEN}")
            }] },
            "auth": { "backends": [
                { "type": "http", "id": "php", "url": format!("http://{auth}/auth"),
                  "headers": { "X-Key": HEADER_SECRET } },
                { "type": "static", "id": "list",
                  "tokens": [{ "token": STATIC_TOKEN, "user": "ann" }] }
            ] },
            "link": { "id": "origin",
                      "peers": [{ "id": "edge", "key": PEER_KEY }] },
            "http": { "listeners": [{ "bind": "127.0.0.1:18999",
                                       "roles": ["api", "ui", "play", "link"] }] },
            "monitoring": { "exporters": [
                { "type": "webhook", "id": "hook",
                  "url": format!("http://127.0.0.1:{}/hook", hook.port()) },
                { "type": "zabbix", "id": "zbx",
                  "address": format!("127.0.0.1:{zbx_port}"), "host": "gammity" }
            ] },
            "streams": [
                { "id": "a",
                  "inputs": [{ "type": "file", "id": "f", "loop": true,
                               "path": fixture("h264_aac_spts.ts") }],
                  "outputs": [
                      { "type": "http_ts", "id": "http" },
                      { "type": "srt", "id": "srt", "mode": "caller", "enabled": false,
                        "host": "127.0.0.1", "port": 9, "passphrase": SRT_PASSPHRASE }
                  ] },
                { "id": "c",
                  "inputs": [{ "type": "file", "id": "c", "loop": true,
                               "path": fixture("h264_aac_spts.ts"),
                               "descramble": { "type": "cam", "cams": ["cam1"] } }],
                  "outputs": [{ "type": "http_ts", "id": "http" }] },
                { "id": "d", "enabled": false,
                  "inputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1",
                               "port": udp_port }],
                  "outputs": [
                      { "type": "udp", "id": "o1", "address": "239.255.0.1", "port": 5000 },
                      { "type": "udp", "id": "o2", "address": "239.255.0.2", "port": 5000 }
                  ] }
            ]
        })
        .to_string();
        let server = Server::start(tag, &text).await;
        server
            .wait_until("stream a on air", async |s| {
                s.row("a").await["status"] == "onair"
            })
            .await;
        Self {
            server,
            cam,
            epg_seen,
            hook_port: hook.port(),
            zbx_port,
            udp_port,
            _keep: vec![zbx],
        }
    }

    async fn post(&self, path: &str, body: &Value) -> Reply {
        let before = self.server.revision();
        let reply = self
            .server
            .call_json(Method::POST, &format!("/api/v1{path}"), None, body)
            .await;
        assert_eq!(before, self.server.revision(), "{path} changed the config");
        for secret in SECRETS {
            assert!(
                !reply.text.contains(secret),
                "{path} leaked a secret: {}",
                reply.text
            );
        }
        reply
    }

    async fn get(&self, path: &str) -> Reply {
        self.server.get(&format!("/api/v1{path}")).await
    }
}

fn data(reply: &Reply) -> Value {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    reply.json()["data"].clone()
}

fn detail(data: &Value, label: &str) -> Option<String> {
    data["details"]
        .as_array()?
        .iter()
        .find(|d| d["label"] == label)
        .and_then(|d| d["value"].as_str().map(str::to_owned))
}

#[tokio::test]
async fn a_softcam_is_tested_with_its_stored_secrets() {
    let rig = Rig::start("b1-softcam").await;
    let candidate = |id: &str, password: &str| {
        json!({ "id": id, "softcam": {
            "id": id, "type": "newcamd", "host": "127.0.0.1", "port": rig.cam.addr().port(),
            "user": "tester", "password": password, "des_key": "***" } })
    };
    // The password and the DES key come from the stored softcam with the same id.
    let t = data(&rig.post("/softcams/test", &candidate("cam1", "***")).await);
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(detail(&t, "CAID").as_deref(), Some("7F01"));
    assert_eq!(detail(&t, "Providers").as_deref(), Some("000102"));
    assert!(t["latency_ms"].as_u64().is_some());
    // A password typed in the form is used as typed: wrong, and the answer says so.
    let t = data(
        &rig.post("/softcams/test", &candidate("cam1", "not-the-password"))
            .await,
    );
    assert_eq!(t["ok"], false, "{t}");
    assert!(!t.to_string().contains("not-the-password"));
    // A `***` of an entry that is not stored has nothing to be replaced by, never another id's.
    let r = rig.post("/softcams/test", &candidate("cam9", "***")).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "unresolved_secret");
    // A server that accepts the connection and never speaks: the test ends at the timeout.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut quiet = candidate("cam1", "***");
    quiet["softcam"]["port"] = json!(silent.local_addr().unwrap().port());
    quiet["softcam"]["timeout_s"] = json!(1);
    let started = std::time::Instant::now();
    let t = data(&rig.post("/softcams/test", &quiet).await);
    assert_eq!(t["ok"], false, "{t}");
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
    // A server that is not there.
    let mut dead = candidate("cam1", "***");
    dead["softcam"]["port"] = json!(closed_tcp_port());
    dead["softcam"]["timeout_s"] = json!(2);
    assert_eq!(data(&rig.post("/softcams/test", &dead).await)["ok"], false);
}

#[tokio::test]
async fn an_epg_source_is_fetched_and_parsed() {
    let rig = Rig::start("b1-epg").await;
    let source = |url: &str| json!({ "id": "guide", "source": { "id": "guide", "type": "xmltv", "url": url } });
    let t = data(
        &rig.post(
            "/epg/sources/test",
            &source(&format!(
                "http://{}/guide.xml?token=***",
                rig.epg_seen_addr()
            )),
        )
        .await,
    );
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(detail(&t, "Channels").as_deref(), Some("2"));
    assert_eq!(detail(&t, "Programmes").as_deref(), Some("1"));
    assert!(detail(&t, "Document").is_some() && detail(&t, "Time span").is_some());
    // The fetch carried the stored token, and the address shown has no token.
    assert!(
        rig.epg_seen
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains(&format!("token={EPG_TOKEN}"))),
        "the stored token was not used"
    );
    assert!(!detail(&t, "Location").unwrap().contains("token=guide"));
    // Nothing at the address: a failed test, not an error.
    let dead = format!("http://127.0.0.1:{}/x.xml", closed_tcp_port());
    let t = data(&rig.post("/epg/sources/test", &source(&dead)).await);
    assert_eq!(t["ok"], false, "{t}");
    // An EIT source has no document.
    let eit = json!({ "id": "e", "source": { "id": "e", "type": "eit", "stream": "a" } });
    let r = rig.post("/epg/sources/test", &eit).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
}

impl Rig {
    fn epg_seen_addr(&self) -> String {
        // The address of the fake guide is the host of the stored URL.
        let config = self.server.store.config();
        let url = config.epg.sources[0].url.clone().unwrap();
        url.trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap()
            .to_owned()
    }
}

#[tokio::test]
async fn an_access_backend_answers_for_a_made_up_client() {
    let rig = Rig::start("b1-auth").await;
    let http = |token: &str| {
        json!({ "id": "php",
            "backend": { "type": "http", "id": "php", "url": rig.auth_url(),
                         "headers": { "X-Key": "***" } },
            "sample": { "stream": "news", "protocol": "hls", "token": token,
                        "query": [["token", token]], "ip": "192.0.2.7" } })
    };
    let t = data(&rig.post("/auth/backends/test", &http("good")).await);
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(detail(&t, "Decision").as_deref(), Some("admit"));
    assert_eq!(detail(&t, "HTTP status").as_deref(), Some("200"));
    assert_eq!(detail(&t, "User").as_deref(), Some("bob"));
    let t = data(&rig.post("/auth/backends/test", &http("bad")).await);
    assert_eq!(t["ok"], true, "a refusal is a decision: {t}");
    assert_eq!(detail(&t, "Decision").as_deref(), Some("refuse"));
    assert_eq!(detail(&t, "Reason").as_deref(), Some("not on the list"));
    // Not asked at all (no listener): failed, whatever on_error would do.
    let mut dead = http("good");
    dead["backend"]["url"] = json!(format!("http://127.0.0.1:{}/a", closed_tcp_port()));
    dead["backend"]["on_error"] = json!("allow");
    let t = data(&rig.post("/auth/backends/test", &dead).await);
    assert_eq!(t["ok"], false, "{t}");
    assert_eq!(detail(&t, "Fallback (on_error)").as_deref(), Some("admit"));
    // The header secret of a backend that is not stored cannot be filled in.
    let mut other = http("good");
    other["backend"]["id"] = json!("other");
    let r = rig.post("/auth/backends/test", &other).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    // A backend that does not answer within its timeout.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut slow = http("good");
    slow["backend"]["url"] = json!(format!("http://{}/a", silent.local_addr().unwrap()));
    slow["backend"]["timeout_ms"] = json!(300);
    let t = data(&rig.post("/auth/backends/test", &slow).await);
    assert_eq!(t["ok"], false, "{t}");
    assert!(t["summary"].as_str().unwrap().contains("in time"), "{t}");
    // A static backend decides from its list.
    let list = |token: &str| {
        json!({ "id": "list",
            "backend": { "type": "static", "id": "list",
                         "tokens": [{ "token": "***", "user": "ann" }] },
            "sample": { "token": token } })
    };
    let t = data(&rig.post("/auth/backends/test", &list(STATIC_TOKEN)).await);
    assert_eq!(detail(&t, "Decision").as_deref(), Some("admit"), "{t}");
    let t = data(&rig.post("/auth/backends/test", &list("nope")).await);
    assert_eq!(detail(&t, "Decision").as_deref(), Some("refuse"), "{t}");
}

impl Rig {
    fn auth_url(&self) -> String {
        let config = self.server.store.config();
        match &config.auth.backends[0] {
            gammity_config::model::AuthBackend::Http(h) => h.url.clone(),
            gammity_config::model::AuthBackend::Static(_)
            | gammity_config::model::AuthBackend::Signed(_) => unreachable!(),
        }
    }
}

#[tokio::test]
async fn link_peers_and_upstreams_are_tested() {
    let rig = Rig::start("b1-link").await;
    // The peer: its key and grant, no connection.
    let peer = |key: &str| json!({ "id": "edge", "peer": { "id": "edge", "key": key } });
    let t = data(&rig.post("/link/peers/test", &peer("***")).await);
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(detail(&t, "Link listener").as_deref(), Some("yes"));
    assert_eq!(
        detail(&t, "Link id of this server").as_deref(),
        Some("origin")
    );
    // A key that is too short is named by its length only.
    let t = data(&rig.post("/link/peers/test", &peer("too-short")).await);
    assert_eq!(t["ok"], false, "{t}");
    assert!(!t.to_string().contains("too-short"));

    // The upstream: this very server is the publisher (a listener with the `link` role).
    let app = rig
        .server
        .app
        .clone()
        .merge(gammity_api::link::peer_router(rig.server.api.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(gammity_api::serve_router(
        listener,
        rig.server.cancel.clone(),
        app,
    ));
    let upstream = |url: &str, key: &str, publisher: &str| {
        json!({ "id": "hq", "upstream": {
            "id": "hq", "url": url, "peer": "edge", "key": key,
            "publisher": publisher, "allow_plaintext": true } })
    };
    let t = data(
        &rig.post("/link/upstreams/test", &upstream(&base, PEER_KEY, "origin"))
            .await,
    );
    assert_eq!(t["ok"], true, "{t}");
    assert!(detail(&t, "Version").is_some() && detail(&t, "Clock skew").is_some());
    assert!(detail(&t, "Catalogue").is_some());
    // The wrong key: refused, and the answer names the cause without the key.
    let t = data(
        &rig.post(
            "/link/upstreams/test",
            &upstream(&base, "another-key-0123456789abcdef-0123456789ab", "origin"),
        )
        .await,
    );
    assert_eq!(t["ok"], false, "{t}");
    // Plain http without the switch, and a server that is not there.
    let mut plain = upstream(&base, PEER_KEY, "origin");
    plain["upstream"]["allow_plaintext"] = json!(false);
    assert_eq!(
        data(&rig.post("/link/upstreams/test", &plain).await)["ok"],
        false
    );
    let t = data(
        &rig.post(
            "/link/upstreams/test",
            &upstream(
                &format!("http://127.0.0.1:{}", closed_tcp_port()),
                PEER_KEY,
                "origin",
            ),
        )
        .await,
    );
    assert_eq!(t["ok"], false, "{t}");
}

#[tokio::test]
async fn exporters_are_tested_by_message_or_by_connect() {
    let rig = Rig::start("b1-monitoring").await;
    let t = data(
        &rig.post(
            "/monitoring/test",
            &json!({ "id": "hook", "exporter": { "type": "webhook", "id": "hook",
                "url": format!("http://127.0.0.1:{}/hook", rig.hook_port) } }),
        )
        .await,
    );
    assert_eq!(t["ok"], true, "{t}");
    // A metrics exporter has no message: the test connects to its address.
    let zbx = |port: u16| {
        json!({ "id": "zbx", "exporter": { "type": "zabbix", "id": "zbx",
            "address": format!("127.0.0.1:{port}"), "host": "gammity" } })
    };
    let t = data(&rig.post("/monitoring/test", &zbx(rig.zbx_port)).await);
    assert_eq!(t["ok"], true, "{t}");
    let t = data(&rig.post("/monitoring/test", &zbx(closed_tcp_port())).await);
    assert_eq!(t["ok"], false, "{t}");
    // A webhook to nowhere: a failed delivery is a failed test.
    let t = data(
        &rig.post(
            "/monitoring/test",
            &json!({ "id": "hook", "exporter": { "type": "webhook", "id": "hook",
                "url": format!("http://127.0.0.1:{}/hook", closed_tcp_port()) } }),
        )
        .await,
    );
    assert_eq!(t["ok"], false, "{t}");
}

#[tokio::test]
async fn an_input_is_probed_without_touching_what_runs() {
    let rig = Rig::start("b1-probe").await;
    let file = json!({ "stream": "a", "seconds": 3, "input": {
        "type": "file", "id": "probe", "path": fixture("h264_aac_spts.ts") } });
    let p = data(&rig.post("/inputs/probe", &file).await);
    assert_eq!(p["ok"], true, "{p}");
    assert_eq!(p["kind"], "file");
    assert!(p["bytes"].as_u64().unwrap() > 0 && p["first_data_ms"].is_u64());
    let pids = p["analyzer"]["pids"].as_array().unwrap();
    assert!(
        pids.iter().any(|x| x["codec"] == "H.264"),
        "the video PID is named: {p}"
    );
    assert_eq!(p["analyzer"]["scrambled"], false);
    assert!(p["analyzer"]["bitrate_bps"].as_u64().unwrap() > 0);
    // The stream itself kept running.
    assert_eq!(rig.server.row("a").await["status"], "onair");
    // A file that is not there.
    let mut missing = file.clone();
    missing["input"]["path"] = json!("/nonexistent/none.ts");
    let p = data(&rig.post("/inputs/probe", &missing).await);
    assert_eq!(p["ok"], false, "{p}");
    // No data within the window: a UDP port nobody sends to.
    let udp = json!({ "seconds": 1, "input": { "type": "udp", "id": "x",
        "address": "127.0.0.1", "port": free_port() } });
    let p = data(&rig.post("/inputs/probe", &udp).await);
    assert_eq!(p["ok"], false, "{p}");
    assert!(p["summary"].as_str().unwrap().contains("no data"), "{p}");
    // A unicast port that a configured input listens on is never opened a second time.
    let clash = json!({ "seconds": 1, "input": { "type": "udp", "id": "x",
        "address": "127.0.0.1", "port": rig.udp_port } });
    let r = rig.post("/inputs/probe", &clash).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "port_in_use");
    // Listeners wait for a caller; a DVB input opens no frontend.
    let listener =
        json!({ "input": { "type": "srt", "id": "x", "mode": "listener", "port": 9000 } });
    let r = rig.post("/inputs/probe", &listener).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    let dvb = json!({ "input": { "type": "dvb", "id": "x", "adapter": "sat1" } });
    let p = data(&rig.post("/inputs/probe", &dvb).await);
    assert_eq!(p["ok"], false, "{p}");
    assert!(p["analyzer"].is_null());
}

/// A server that plays the other end of an RTMP handshake and then closes.
async fn rtmp_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut conn, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut c0c1 = vec![0u8; 1 + 1536];
                if conn.read_exact(&mut c0c1).await.is_err() {
                    return;
                }
                // S0 (version 3), S1 and S2 (an echo of C1).
                let mut reply = vec![3u8];
                reply.extend_from_slice(&[7u8; 1536]);
                reply.extend_from_slice(&c0c1[1..]);
                let _ = conn.write_all(&reply).await;
                let _ = conn.read(&mut [0u8; 1536]).await;
            });
        }
    });
    port
}

#[tokio::test]
async fn push_outputs_are_connected_and_closed_again() {
    let rig = Rig::start("b1-outputs").await;
    // RTMP: handshake only, the stream key is not sent.
    let port = rtmp_server().await;
    let rtmp = |port: u16| {
        json!({ "stream": "a", "output": { "type": "rtmp", "id": "yt", "mode": "push",
            "url": format!("rtmp://127.0.0.1:{port}/live"), "key": "live-key-1234" } })
    };
    let t = data(&rig.post("/outputs/test", &rtmp(port)).await);
    assert_eq!(t["ok"], true, "{t}");
    assert!(!t.to_string().contains("live-key-1234"));
    let t = data(&rig.post("/outputs/test", &rtmp(closed_tcp_port())).await);
    assert_eq!(t["ok"], false, "{t}");
    // HTTP push: a HEAD, no credentials, nothing uploaded.
    let (addr, seen) = http_server(|_, _| (200, "text/plain", String::new())).await;
    let push = json!({ "stream": "a", "output": { "type": "http_push", "id": "p",
        "url": format!("http://{addr}/ingest/a.ts") } });
    let t = data(&rig.post("/outputs/test", &push).await);
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(seen.lock().unwrap().as_slice(), ["/ingest/a.ts"]);
    // SRT: the real handshake, with the passphrase of the stored output (id `srt` of stream a).
    let mut opts = gammity_srt::SrtOptions {
        latency: Duration::from_millis(120),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        ..gammity_srt::SrtOptions::default()
    };
    opts.passphrase = Some(gammity_srt::SrtPassphrase::new(SRT_PASSPHRASE).unwrap());
    let mut srt = gammity_srt::SrtServer::bind(0, &opts, None).await.unwrap();
    let srt_port = srt.local_addr().port();
    tokio::spawn(async move {
        while let Some(request) = srt.next_request().await {
            if let Ok(conn) = request.accept().await {
                tokio::spawn(async move {
                    conn.closed().await;
                });
            }
        }
    });
    let srt_out = |passphrase: &str| {
        json!({ "stream": "a", "output": { "type": "srt", "id": "srt", "mode": "caller",
            "host": "127.0.0.1", "port": srt_port, "connect_timeout_s": 3,
            "passphrase": passphrase } })
    };
    let t = data(&rig.post("/outputs/test", &srt_out("***")).await);
    assert_eq!(t["ok"], true, "the stored passphrase was used: {t}");
    let t = data(
        &rig.post("/outputs/test", &srt_out("a-wrong-passphrase"))
            .await,
    );
    assert_eq!(t["ok"], false, "{t}");
    // A `***` in another stream's entry of the same id has no stored value.
    let mut other = srt_out("***");
    other["stream"] = json!("d");
    assert_eq!(
        rig.post("/outputs/test", &other).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // An output without a destination.
    let udp = json!({ "stream": "a", "output": { "type": "udp", "id": "x",
        "address": "127.0.0.1", "port": 5000 } });
    let r = rig.post("/outputs/test", &udp).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
}

#[tokio::test]
async fn the_tests_are_rate_limited_and_validate_their_body() {
    let rig = Rig::start("b1-limit").await;
    let static_test = json!({ "id": "list", "backend": { "type": "static", "id": "list" } });
    let mut limited = None;
    for n in 0..40 {
        let r = rig
            .server
            .call_json(
                Method::POST,
                "/api/v1/auth/backends/test",
                None,
                &static_test,
            )
            .await;
        if r.status == StatusCode::TOO_MANY_REQUESTS {
            limited = Some((n, r));
            break;
        }
    }
    let (n, r) = limited.expect("the 31st test in a minute is refused");
    assert_eq!(n, 30, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "rate_limited");
    assert!(r.headers.contains_key("retry-after"));
    // A body without the entry or without an id is a plain 400 (a fresh rig, a fresh limit).
    let rig = Rig::start("b1-body").await;
    for body in [
        json!({}),
        json!({ "softcam": {} }),
        json!({ "softcam": "x" }),
    ] {
        let r = rig.post("/softcams/test", &body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text);
    }
    let r = rig
        .server
        .call_bytes(Method::POST, "/api/v1/softcams/test", b"{nope".to_vec())
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // The endpoints exist for the dashboard's OPTIONS probe: not a 404.
    for path in [
        "/softcams/test",
        "/inputs/probe",
        "/outputs/test",
        "/monitoring/test",
    ] {
        let r = rig
            .server
            .call(Method::OPTIONS, &format!("/api/v1{path}"), "127.0.0.1", &[])
            .await;
        assert_ne!(r.status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn a_stream_is_captured_within_its_limits() {
    let rig = Rig::start("b1-capture").await;
    let out = rig.get("/streams/a/capture?seconds=2").await;
    assert_eq!(out.status, StatusCode::OK, "{}", out.text);
    assert_eq!(out.headers["content-type"], "video/mp2t");
    assert!(
        out.headers["content-disposition"]
            .to_str()
            .unwrap()
            .contains("a-output-")
    );
    // The body is read as text by the helper; the length of the lossy text is not the file's,
    // so read the file through the router again as bytes.
    let bytes = capture_bytes(
        &rig,
        "/api/v1/streams/a/capture?seconds=1&side=input&input=f",
    )
    .await;
    assert!(
        !bytes.is_empty() && bytes.len() % 188 == 0,
        "{}",
        bytes.len()
    );
    assert!(bytes.chunks(188).all(|p| p[0] == 0x47), "sync bytes");
    // Limits and mistakes.
    for (path, status, code) in [
        ("/streams/a/capture?seconds=61", 400, "bad_request"),
        ("/streams/a/capture?seconds=0", 400, "bad_request"),
        ("/streams/a/capture?side=nope", 400, "bad_request"),
        ("/streams/a/capture?side=input", 400, "bad_request"),
        (
            "/streams/a/capture?side=input&input=zzz",
            404,
            "input_not_found",
        ),
        ("/streams/nope/capture", 404, "stream_not_found"),
        ("/streams/d/capture", 409, "stream_not_running"),
    ] {
        let r = rig.get(path).await;
        assert_eq!(r.status.as_u16(), status, "{path}: {}", r.text);
        assert_eq!(r.json()["error"]["code"], code, "{path}");
    }
    // One at a time per stream: the second one is refused while the first runs.
    let app = rig.server.app.clone();
    let first = tokio::spawn(async move {
        let mut request = axum::http::Request::builder()
            .uri("/api/v1/streams/a/capture?seconds=3")
            .header("authorization", common::test_auth::BEARER)
            .body(axum::body::Body::empty())
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
        ));
        let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
        http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes()
            .len()
    });
    tokio::time::sleep(Duration::from_millis(600)).await;
    let r = rig.get("/streams/a/capture?seconds=1").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.json()["error"]["code"], "capture_running");
    assert!(first.await.unwrap() > 0);
    // The slot is free again.
    assert_eq!(
        rig.get("/streams/a/capture?seconds=1").await.status,
        StatusCode::OK
    );
}

async fn capture_bytes(rig: &Rig, uri: &str) -> Vec<u8> {
    let mut request = axum::http::Request::builder()
        .uri(uri)
        .header("authorization", common::test_auth::BEARER)
        .body(axum::body::Body::empty())
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
    ));
    let response = tower::ServiceExt::oneshot(rig.server.app.clone(), request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

#[tokio::test]
async fn the_ecm_view_shows_the_descrambling_of_a_stream() {
    let rig = Rig::start("b1-ecm").await;
    // A stream without descrambling has nothing to show, but it is a known stream.
    let e = data(&rig.get("/streams/a/ecm").await);
    assert_eq!(e["stream"], "a");
    assert!(e["inputs"].as_array().unwrap().is_empty());
    assert!(e["events"].as_array().unwrap().is_empty());
    assert_eq!(
        rig.get("/streams/nope/ecm").await.status,
        StatusCode::NOT_FOUND
    );
    // A stream that descrambles with the softcam: the input, the softcam it names and its
    // numbers; never a control word.
    let e = data(&rig.get("/streams/c/ecm").await);
    let inputs = e["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 1, "{e}");
    assert_eq!(inputs[0]["input"], "c");
    assert_eq!(inputs[0]["descramble"]["mode"], "cam");
    assert_eq!(inputs[0]["descramble"]["cams"][0], "cam1");
    let softcams = e["softcams"].as_array().unwrap();
    assert_eq!(softcams.len(), 1);
    assert_eq!(softcams[0]["id"], "cam1");
    assert_eq!(softcams[0]["users"][0]["stream"], "c");
    for secret in SECRETS {
        assert!(!e.to_string().contains(secret), "leaked {secret}");
    }
    // A softcam failover (raised on the stream event bus by the softcam service) is listed
    // with the descrambling events.
    rig.server
        .api
        .runtime()
        .events()
        .send(gammity_core::StreamEvent {
            stream: gammity_core::StreamId::new("c"),
            kind: gammity_core::StreamEventKind::SoftcamFailover,
            input: Some("c".into()),
            from: Some("cam1".into()),
            reason: "Softcam cam2 took over: cam1 gave no answer".into(),
            at_ms: 1,
            switch: None,
        });
    let mut found = false;
    for _ in 0..100 {
        let e = data(&rig.get("/streams/c/ecm").await);
        if e["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|ev| ev["kind"] == "softcam_failover" && ev["from"] == "cam1")
        {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(found, "the failover is in the ECM events");
}

#[tokio::test]
async fn the_next_free_multicast_group_skips_what_the_config_uses() {
    let rig = Rig::start("b1-multicast").await;
    let s = data(
        &rig.get("/suggest/multicast?range=239.255.0.0/29&port=5000")
            .await,
    );
    // 239.255.0.1 and .2 are used by stream d (on port 5000); .0 is free.
    assert_eq!(s["next"]["address"], "239.255.0.0");
    let free: Vec<&str> = s["free"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["address"].as_str().unwrap())
        .collect();
    assert_eq!(
        free,
        [
            "239.255.0.0",
            "239.255.0.3",
            "239.255.0.4",
            "239.255.0.5",
            "239.255.0.6",
            "239.255.0.7"
        ]
    );
    let used: Vec<&str> = s["used"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["address"].as_str().unwrap())
        .collect();
    assert_eq!(used, ["239.255.0.1", "239.255.0.2"]);
    assert_eq!(s["used"][0]["stream"], "d");
    assert_eq!(s["used"][0]["role"], "output");
    // A group is used on any port; the check names who has exactly that group:port.
    let s = data(
        &rig.get("/suggest/multicast?range=239.255.0.0/30&port=6000&check=239.255.0.2:5000")
            .await,
    );
    assert_eq!(s["clashes"][0]["entry"], "o2");
    let s = data(
        &rig.get("/suggest/multicast?range=239.255.0.0/30&check=239.255.0.2:5001")
            .await,
    );
    assert!(s["clashes"].as_array().unwrap().is_empty());
    // A full range has no next.
    let s = data(
        &rig.get("/suggest/multicast?range=239.255.0.1/32&port=5000")
            .await,
    );
    assert!(s["next"].is_null() && s["free"].as_array().unwrap().is_empty());
    for bad in [
        "range=10.0.0.0/24",
        "range=239.0.0.0/8",
        "range=x",
        "port=0",
        "check=nope",
    ] {
        assert_eq!(
            rig.get(&format!("/suggest/multicast?{bad}")).await.status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn the_network_interfaces_are_listed() {
    let rig = Rig::start("b1-interfaces").await;
    let list = data(&rig.get("/system/interfaces").await);
    let interfaces = list["interfaces"].as_array().unwrap();
    let lo = interfaces
        .iter()
        .find(|i| i["loopback"] == true)
        .expect("a loopback interface");
    assert!(
        lo["ipv4"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "127.0.0.1")
    );
}

#[tokio::test]
async fn the_routes_follow_the_roles() {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let text = json!({
        "version": 1,
        // A user switches the API from "localhost only" to "logged in only".
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash("not-used-here") }],
        "api_tokens": [
            { "name": "root", "role": "admin", "token_hash": admin_hash },
            { "name": "ops", "role": "operator", "token_hash": operator_hash },
            { "name": "look", "role": "observer", "token_hash": observer_hash },
        ],
        "streams": [{ "id": "a",
            "inputs": [{ "type": "file", "id": "f", "loop": true,
                         "path": fixture("h264_aac_spts.ts") }],
            "outputs": [{ "type": "http_ts", "id": "http" }] }]
    })
    .to_string();
    let server = Server::start("b1-roles", &text).await;
    let bearer = format!("Bearer {admin}");
    server
        .wait_until("stream a on air", async |s| {
            let rows = s
                .call(
                    Method::GET,
                    "/api/v1/streams",
                    "198.51.100.7",
                    &[("authorization", bearer.as_str())],
                )
                .await
                .json();
            rows["data"][0]["status"] == "onair"
        })
        .await;
    let call = async |token: &str, method: Method, uri: &str, body: Option<&Value>| {
        let auth = format!("Bearer {token}");
        let headers = [
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
        ];
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        for (n, v) in headers {
            request = request.header(n, v);
        }
        let mut request = request
            .body(axum::body::Body::from(
                body.map(ToString::to_string).unwrap_or_default(),
            ))
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            "198.51.100.7:50000".parse::<SocketAddr>().unwrap(),
        ));
        tower::ServiceExt::oneshot(server.app.clone(), request)
            .await
            .unwrap()
            .status()
    };
    let test = json!({ "id": "x", "backend": { "type": "static", "id": "x" } });
    let probe =
        json!({ "input": { "type": "file", "id": "p", "path": fixture("h264_aac_spts.ts") } });
    for path in ["/api/v1/auth/backends/test", "/api/v1/inputs/probe"] {
        let body = if path.contains("probe") {
            &probe
        } else {
            &test
        };
        assert_eq!(
            call(&observer, Method::POST, path, Some(body)).await,
            StatusCode::FORBIDDEN,
            "{path}"
        );
        assert_eq!(
            call(&operator, Method::POST, path, Some(body)).await,
            StatusCode::FORBIDDEN,
            "{path}"
        );
        assert_eq!(
            call(&admin, Method::POST, path, Some(body)).await,
            StatusCode::OK,
            "{path}"
        );
    }
    let capture = "/api/v1/streams/a/capture?seconds=1";
    assert_eq!(
        call(&observer, Method::GET, capture, None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&operator, Method::GET, capture, None).await,
        StatusCode::OK
    );
    assert_eq!(
        call(&admin, Method::GET, capture, None).await,
        StatusCode::OK
    );
    // No token at all: no capture.
    assert_eq!(
        call("", Method::GET, capture, None).await,
        StatusCode::UNAUTHORIZED
    );
    // Reading the ECM view and the suggestion is for every dashboard role.
    for uri in ["/api/v1/streams/a/ecm", "/api/v1/suggest/multicast"] {
        assert_eq!(
            call(&observer, Method::GET, uri, None).await,
            StatusCode::OK,
            "{uri}"
        );
    }
    assert_eq!(
        call(&observer, Method::GET, "/api/v1/system/interfaces", None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&operator, Method::GET, "/api/v1/system/interfaces", None).await,
        StatusCode::OK
    );
}
