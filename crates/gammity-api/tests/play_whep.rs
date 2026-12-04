//! WHEP signalling of the play router (AD-66) with a real server on a loopback port: mock
//! source -> passthrough stream -> `webrtc` output -> WHEP over HTTP -> the str0m test viewer
//! of `gammity-output`, which then receives the media over UDP.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::model::WebRtcOutput;
use gammity_core::access::{AccessDecider, AccessProtocol, AccessRequest, Decision};
use gammity_core::mock::{MockSourceFactory, wait_until};
use gammity_core::{
    ApplyPlan, OutputId, OutputSpec, SessionProtocol, SessionRegistry, SourceRegistry, Supervisor,
    SupervisorConfig, TaskTracker,
};
use gammity_output::testing::{read_fixture, spawn_steady_feeder, stream_spec};
use gammity_output::webrtc::client::WhepClient;
use gammity_output::{PlayRegistry, WebRtcOutputFactory, WebRtcServer, WebRtcServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(15);

/// Admits `?token=good` for WebRTC, as user `alice`.
#[derive(Debug)]
struct TokenOnly;

#[async_trait::async_trait]
impl AccessDecider for TokenOnly {
    async fn decide(&self, request: &AccessRequest) -> Decision {
        if request.protocol == AccessProtocol::WebRtc && request.token.as_deref() == Some("good") {
            Decision::allow(Some("alice".into()))
        } else {
            Decision::unauthorized("token required")
        }
    }
}

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn headers(&self, name: &str) -> Vec<&str> {
        self.head
            .lines()
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
            })
            .collect()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: &str,
) -> Reply {
    request_with(addr, method, path, content_type, "", body).await
}

async fn request_with(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    extra: &str,
    body: &str,
) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let ct = content_type
        .map(|c| format!("Content-Type: {c}\r\n"))
        .unwrap_or_default()
        + extra;
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nUser-Agent: whep-test/1.0\r\n{ct}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(WAIT, s.read_to_end(&mut raw))
        .await
        .expect("response")
        .unwrap();
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head,
        body: raw[end + 4..].to_vec(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whep_offer_answer_media_and_delete_over_http() {
    let sessions = SessionRegistry::new();
    sessions.access().set(Arc::new(TokenOnly));
    let play = PlayRegistry::new(sessions.clone());
    let server = WebRtcServer::start(
        WebRtcServerConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            public_ips: Vec::new(),
            stun_server: None,
            max_sessions: 8,
            max_sessions_per_ip: 8,
            tcp_listen: None,
            ice_servers: vec![gammity_output::IceServerConfig {
                urls: vec![
                    "stun:stun.example.net:3478".into(),
                    "turn:turn.example.net:3478?transport=udp".into(),
                ],
                fixed: None,
                secret: Some("shared".into()),
                ttl: Duration::from_secs(3600),
            }],
        },
        play.webrtc().clone(),
    )
    .await
    .unwrap();
    let cfg: WebRtcOutput = serde_json::from_value(serde_json::json!({ "id": "rt" })).unwrap();
    let spec = OutputSpec {
        id: OutputId::new("rt"),
        fingerprint: 1,
        factory: Arc::new(
            WebRtcOutputFactory::new("s1", &cfg, play.webrtc().clone(), sessions.clone()).unwrap(),
        ),
        gate: gammity_core::gate::SendGate::open(),
    };
    let source = MockSourceFactory::new("mock://whep");
    let mut sup = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let state = PlayState::new(play.clone(), sup.view());
    sup.apply(ApplyPlan::Add(stream_spec("s1", &source, vec![spec])))
        .await;
    let feeder = spawn_steady_feeder(source.clone(), read_fixture("h264cb_opus_spts.ts"), 211);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let http = {
        let cancel = cancel.clone();
        let app = router_with_play(Some(state.clone()));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        })
    };
    assert!(wait_until(WAIT, || play.webrtc().lookup("/webrtc/s1/whep").is_some()).await);

    // CORS preflight: no ICE servers.
    let r = request_with(
        addr,
        "OPTIONS",
        "/webrtc/s1/whep?token=good",
        None,
        "Origin: https://player.example\r\nAccess-Control-Request-Method: POST\r\n",
        "",
    )
    .await;
    assert_eq!(r.status, 204);
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert!(
        r.header("access-control-allow-methods")
            .unwrap()
            .contains("POST")
    );
    assert!(r.headers("link").is_empty());
    // OPTIONS outside a preflight: the ICE servers, for a viewer the policy admits only.
    let r = request(addr, "OPTIONS", "/webrtc/s1/whep", None, "").await;
    assert_eq!(r.status, 204);
    assert!(r.headers("link").is_empty(), "{}", r.head);
    let r = request(addr, "OPTIONS", "/webrtc/s1/whep?token=good", None, "").await;
    assert_eq!(r.status, 204);
    let links = r.headers("link");
    assert_eq!(links.len(), 2, "{}", r.head);
    assert_eq!(links[0], "<stun:stun.example.net:3478>; rel=\"ice-server\"");
    assert!(
        links[1].starts_with(
            "<turn:turn.example.net:3478?transport=udp>; rel=\"ice-server\"; username=\""
        ) && links[1].contains(":alice\"; credential=\"")
            && links[1].ends_with("credential-type=\"password\""),
        "{}",
        links[1]
    );
    assert!(sessions.snapshots().is_empty(), "OPTIONS opens no session");

    let (mut client, offer) = WhepClient::new(true, true).await.unwrap();
    // The offer must be SDP.
    let r = request(
        addr,
        "POST",
        "/webrtc/s1/whep?token=good",
        Some("text/plain"),
        &offer,
    )
    .await;
    assert_eq!(r.status, 415);
    // Without a token: the policy's refusal, before the offer is looked at.
    let r = request(
        addr,
        "POST",
        "/webrtc/s1/whep",
        Some("application/sdp"),
        &offer,
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.text());
    assert!(sessions.snapshots().is_empty());
    // Garbage with a token: 400.
    let r = request(
        addr,
        "POST",
        "/webrtc/s1/whep?token=good",
        Some("application/sdp"),
        "hello",
    )
    .await;
    assert_eq!(r.status, 400);
    // No such output.
    let r = request(
        addr,
        "POST",
        "/webrtc/none/whep",
        Some("application/sdp"),
        &offer,
    )
    .await;
    assert_eq!(r.status, 404);

    // The offer, through the short address.
    let r = request(
        addr,
        "POST",
        "/whep/s1?token=good",
        Some("application/sdp; charset=utf-8"),
        &offer,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("application/sdp"));
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert!(
        r.header("access-control-expose-headers")
            .unwrap()
            .contains("Location")
    );
    // The ICE servers in the answer too (RFC 9725 4.6).
    assert_eq!(r.headers("link").len(), 2, "{}", r.head);
    assert!(
        r.header("access-control-expose-headers")
            .unwrap()
            .contains("Link")
    );
    let location = r.header("location").unwrap().to_owned();
    assert!(location.starts_with("/webrtc/s1/whep/"), "{location}");
    let token = location.rsplit('/').next().unwrap();
    assert_eq!(r.header("etag"), Some(format!("\"{token}\"").as_str()));
    client.accept(&r.text()).unwrap();

    let listed = sessions.snapshots();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].protocol, SessionProtocol::WebRtc);
    assert_eq!(listed[0].user.as_deref(), Some("alice"));
    assert_eq!(listed[0].user_agent.as_deref(), Some("whep-test/1.0"));

    let viewed = client.watch(Duration::from_secs(3), None).await;
    let first = viewed.frames.iter().find(|f| f.video).expect("video");
    assert!(first.keyframe);
    assert!(viewed.frames.iter().any(|f| !f.video), "audio");

    // Trickle ICE is not supported; DELETE ends the session, a second DELETE finds nothing.
    let r = request(
        addr,
        "PATCH",
        &location,
        Some("application/trickle-ice-sdpfrag"),
        "a=x",
    )
    .await;
    assert_eq!(r.status, 405);
    let r = request(addr, "DELETE", &location, None, "").await;
    assert_eq!(r.status, 200);
    assert!(wait_until(WAIT, || sessions.snapshots().is_empty()).await);
    let r = request(addr, "DELETE", &location, None, "").await;
    assert_eq!(r.status, 404);

    feeder.abort();
    server.stop().await;
    cancel.cancel();
    let _ = http.await;
    sup.shutdown().await;
}
