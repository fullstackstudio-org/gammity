//! RTMP ingest end to end (task 9.2): a publisher built on `gammity-rtmp` publishes to the
//! RTMP server of a running gammity; the stream plays over HTTP-TS, `GET /rtmp` lists the
//! publisher, `DELETE /rtmp/publishers/{id}` disconnects it and a changed `rtmp` section
//! restarts only the server.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use bytes::Bytes;
use common::Server;
use gammity_rtmp::session::ClientConfig;
use gammity_rtmp::{
    AudioPacket, ClientRole, ClientSession, RtmpUrl, SessionEvent, VideoCodec, VideoFrameType,
    VideoPacket,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const KEY: &str = "e2e-stream-key";

fn free_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn config(port: u16, app: &str) -> String {
    format!(
        r#"{{ "version": 1,
          "rtmp": {{ "listeners": [{{ "bind": "127.0.0.1:{port}" }}], "app": "{app}" }},
          "streams": [
            {{ "id": "ch1",
               "inputs": [{{ "type": "rtmp", "id": "obs", "mode": "listener", "key": "{KEY}" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }} ] }}"#
    )
}

/// Connects and publishes; `Err` carries the refusal code.
async fn publish(addr: SocketAddr, path: &str) -> Result<(TcpStream, ClientSession), String> {
    let url = RtmpUrl::parse(&format!("rtmp://{addr}/{path}")).unwrap();
    let mut session =
        ClientSession::new(ClientConfig::from_url(&url, ClientRole::Publish).unwrap()).unwrap();
    let mut socket = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 16 * 1024];
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let out = session.take_output();
            if !out.is_empty() {
                socket.write_all(&out).await.map_err(|e| e.to_string())?;
            }
            while let Some(event) = session.poll_event() {
                match event {
                    SessionEvent::Publishing { .. } => return Ok(()),
                    SessionEvent::Rejected { status } => return Err(status.code),
                    _ => {}
                }
            }
            let n = socket.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                return Err("closed".to_owned());
            }
            session.push(&buf[..n]).map_err(|e| e.to_string())?;
        }
    })
    .await
    .expect("handshake in time")?;
    Ok((socket, session))
}

/// Sends media in real time from a task until the connection breaks.
fn send_media(mut socket: TcpStream, mut session: ClientSession) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let avcc = Bytes::from_static(&[
            1, 66, 0, 30, 0xFF, 0xE1, 0, 4, 0x67, 66, 0, 30, 1, 0, 2, 0x68, 0xCE,
        ]);
        let header = VideoPacket::SequenceStart {
            codec: VideoCodec::Avc,
            config: avcc,
        };
        session
            .send_video(0, &header.to_vec(false).unwrap())
            .unwrap();
        let asc = AudioPacket::AacSequenceHeader(Bytes::from_static(&[0x11, 0x90]));
        session.send_audio(0, &asc.to_vec().unwrap()).unwrap();
        let mut tick = tokio::time::interval(Duration::from_millis(40));
        for i in 0u32.. {
            tick.tick().await;
            let key = i % 25 == 0;
            let nal: Vec<u8> = if key {
                [&[0x65u8][..], &[0xAB; 2000][..]].concat()
            } else {
                [&[0x41u8][..], &[0xCD; 500][..]].concat()
            };
            let mut data = (nal.len() as u32).to_be_bytes().to_vec();
            data.extend_from_slice(&nal);
            let frame = VideoPacket::CodedFrames {
                codec: VideoCodec::Avc,
                frame_type: if key {
                    VideoFrameType::Key
                } else {
                    VideoFrameType::Inter
                },
                composition_time_ms: 0,
                data: Bytes::from(data),
            };
            session
                .send_video(i * 40, &frame.to_vec(false).unwrap())
                .unwrap();
            let aac = AudioPacket::AacRaw(Bytes::from_static(&[0x21; 100]));
            session.send_audio(i * 40, &aac.to_vec().unwrap()).unwrap();
            if socket.write_all(&session.take_output()).await.is_err() {
                return;
            }
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rtmp_publisher_plays_over_http_ts_and_is_managed_by_the_api() {
    let port = free_tcp_port();
    let server = Server::start("rtmp", &config(port, "live")).await;
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    server
        .wait_until("publish name registered", async |s| {
            s.get("/api/v1/rtmp").await.json()["data"]["names"][0]["name"] == "ch1"
        })
        .await;
    let overview = server.get("/api/v1/rtmp").await.json();
    assert_eq!(overview["data"]["running"], true);
    assert_eq!(overview["data"]["app"], "live");
    assert_eq!(overview["data"]["listeners"][0]["bound"], true);
    assert_eq!(overview["data"]["names"][0]["key_required"], true);
    // The key appears nowhere in the API.
    assert!(!overview.to_string().contains(KEY));
    let shown = server.get("/api/v1/config").await;
    assert!(!shown.text.contains(KEY), "{}", shown.text);

    assert_eq!(
        publish(addr, "live/ch1?key=wrong").await.err().as_deref(),
        Some("NetStream.Publish.Unauthorized")
    );
    let (socket, session) = publish(addr, &format!("live/ch1?key={KEY}")).await.unwrap();
    let sender = send_media(socket, session);
    let (head, _tcp) = server.open_stream("/play/ch1", 64 * 1024).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");

    let overview = server.get("/api/v1/rtmp").await.json();
    let publisher = &overview["data"]["publishers"][0];
    assert_eq!(publisher["stream"], "ch1");
    assert_eq!(publisher["input"], "obs");
    assert_eq!(publisher["video_codec"], "h264");
    assert_eq!(publisher["audio_codec"], "aac");
    let id = publisher["id"].as_u64().unwrap();
    let metrics = server.get("/metrics").await.text;
    assert!(metrics.contains("gammity_rtmp_publishers 1"), "{metrics}");

    // An operator disconnects the publisher.
    let r = server
        .call(
            Method::DELETE,
            &format!("/api/v1/rtmp/publishers/{id}"),
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    tokio::time::timeout(Duration::from_secs(10), sender)
        .await
        .expect("publisher disconnected")
        .unwrap();
    server
        .wait_until("publisher gone", async |s| {
            s.get("/api/v1/rtmp").await.json()["data"]["publishers"]
                .as_array()
                .is_some_and(Vec::is_empty)
        })
        .await;
    let r = server
        .call(
            Method::DELETE,
            "/api/v1/rtmp/publishers/999",
            "127.0.0.1",
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // A new application name restarts only the RTMP server: the old one refuses, the new one
    // admits, and the stream keeps running.
    let (socket, session) = publish(addr, &format!("live/ch1?key={KEY}")).await.unwrap();
    let sender = send_media(socket, session);
    server.write_config(&config(port, "studio"));
    tokio::time::timeout(Duration::from_secs(15), sender)
        .await
        .expect("publisher of the old server disconnected")
        .unwrap();
    server
        .wait_until("server restarted", async |s| {
            s.get("/api/v1/rtmp").await.json()["data"]["app"] == "studio"
        })
        .await;
    assert_eq!(
        publish(addr, &format!("live/ch1?key={KEY}"))
            .await
            .err()
            .as_deref(),
        Some("NetConnection.Connect.Rejected")
    );
    let (socket, session) = publish(addr, &format!("studio/ch1?key={KEY}"))
        .await
        .unwrap();
    drop((socket, session));
}
