//! gammity to gammity over RIST, through the whole server (store, engine, API): stream `src`
//! plays a looping fixture to a `rist` output (caller, main profile, PSK encryption), which
//! goes through a UDP proxy that drops data packets to stream `dst`, whose `rist` input
//! listens. `dst` sends its output to a UDP receiver on loopback.
//!
//! Checked: the stream arrives without continuity errors after the join (the losses are
//! recovered by retransmission), the status of both sides shows the link figures (peers,
//! RTT, recovered and retransmitted packets), `/metrics` has the RIST families, and the
//! passphrase shows up neither in the config the API returns nor in the log.
//!
//! A second group of tests covers SRP authentication (right and wrong credentials, with the
//! passwords redacted in the API and the log) and the publish access policy of the input
//! (an allowed and a refused network).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Server, fixture};
use serde_json::{Value, json};
use tokio::net::UdpSocket;

const TS: usize = 188;
const SECRET: &str = "rist-loopback-psk";

/// Continuity counters of what the UDP receiver saw.
#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    last_cc: HashMap<u16, u8>,
    cc_errors: u64,
}

impl Seen {
    fn packet(&mut self, p: &[u8]) {
        if p.len() != TS || p[0] != 0x47 {
            return;
        }
        self.packets += 1;
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if pid == 0x1FFF || (p[3] >> 4) & 0x1 == 0 {
            return;
        }
        let flagged = (p[3] >> 5) & 0x1 == 1 && p[4] > 0 && p[5] & 0x80 != 0;
        let cc = p[3] & 0x0F;
        if let Some(last) = self.last_cc.insert(pid, cc)
            && !flagged
            && cc != (last + 1) & 0x0F
            && cc != last
        {
            self.cc_errors += 1;
        }
    }
}

async fn udp_receiver() -> (u16, Arc<Mutex<Seen>>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok(n) = socket.recv(&mut buf).await {
            let mut seen = s.lock().unwrap();
            for p in buf[..n].chunks(TS) {
                seen.packet(p);
            }
        }
    });
    (port, seen)
}

fn free_port() -> u16 {
    let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    s.local_addr().unwrap().port()
}

/// Forwards UDP from the sender to `server` and back, dropping every `every`-th data packet
/// on the way to the server. Data packets carry at least one TS packet; keep-alives and RTCP
/// are smaller.
async fn lossy_proxy(listen: u16, server: u16, every: u64) -> Arc<AtomicU64> {
    let dropped = Arc::new(AtomicU64::new(0));
    let front = Arc::new(UdpSocket::bind(("127.0.0.1", listen)).await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let server: SocketAddr = ([127, 0, 0, 1], server).into();
    let client = Arc::new(Mutex::new(None::<SocketAddr>));
    let (f, b, c, d) = (
        Arc::clone(&front),
        Arc::clone(&back),
        Arc::clone(&client),
        Arc::clone(&dropped),
    );
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        let mut data = 0u64;
        while let Ok((n, from)) = f.recv_from(&mut buf).await {
            *c.lock().unwrap() = Some(from);
            if n > 200 {
                data += 1;
                if data.is_multiple_of(every) {
                    d.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            }
            let _ = b.send_to(&buf[..n], server).await;
        }
    });
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok((n, _)) = back.recv_from(&mut buf).await {
            let to = *client.lock().unwrap();
            if let Some(to) = to {
                let _ = front.send_to(&buf[..n], to).await;
            }
        }
    });
    dropped
}

async fn status(server: &Server, stream: &str) -> Value {
    server
        .get(&format!("/api/v1/streams/{stream}/status"))
        .await
        .json()["data"]
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gammity_to_gammity_over_a_lossy_encrypted_rist_link() {
    let (out_port, seen) = udp_receiver().await;
    let rist_port = free_port();
    let proxy_port = free_port();
    let dropped = lossy_proxy(proxy_port, rist_port, 40).await;
    let config = json!({
        "version": 1,
        "streams": [
            {
                "id": "src",
                "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
                "outputs": [{
                    "type": "rist", "id": "r", "mode": "caller", "host": "127.0.0.1",
                    "port": proxy_port, "secret": SECRET, "buffer_ms": 500
                }]
            },
            {
                "id": "dst",
                "inputs": [{
                    "type": "rist", "id": "in", "mode": "listener", "host": "127.0.0.1",
                    "port": rist_port, "secret": SECRET, "buffer_ms": 500
                }],
                "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": out_port }]
            }
        ]
    });
    let server = Server::start("rist-loopback", &config.to_string()).await;

    server
        .wait_until("dst delivers", async |_| {
            seen.lock().unwrap().packets > 2000
        })
        .await;
    // The join may count a few continuity errors; after it, the losses must all be repaired.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let joined = seen.lock().unwrap().cc_errors;
    // The proxy drops one data packet in 40: about one a second for this fixture, so the 20
    // drops the checks need take some 20 s, and longer on a busy machine (a fixed 25 s wait
    // after the join was just enough alone). The wait follows the proxy rather than a fixed
    // time: first until it dropped enough, then until the receiver has settled every drop it
    // saw (a missing packet is recovered or lost within the 500 ms buffer; the status follows
    // within a stats interval).
    let drops = Instant::now() + Duration::from_secs(120);
    while dropped.load(Ordering::Relaxed) < 21 {
        assert!(
            Instant::now() < drops,
            "the proxy dropped only {} packets in 120 s",
            dropped.load(Ordering::Relaxed)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let input = loop {
        let st = status(&server, "dst").await;
        let input = st["inputs"][0].clone();
        let t = &input["transport"];
        let settled = t["recovered"].as_u64().unwrap_or(0) + t["lost"].as_u64().unwrap_or(0);
        if settled >= 20 || Instant::now() > deadline {
            break input;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let t = &input["transport"];
    assert_eq!(t["protocol"], "rist", "{input:#}");
    assert!(t["recovered"].as_u64().unwrap() >= 20, "{input:#}");
    assert_eq!(t["lost"], 0, "{input:#}");
    assert!(t["peers"].as_u64().unwrap() >= 1, "{input:#}");
    assert!(t["rtt_us"].as_u64().unwrap() > 0, "{input:#}");
    assert!(t["packets"].as_u64().unwrap() > 200, "{input:#}");
    assert_eq!(
        input["listening"][0],
        format!("127.0.0.1:{rist_port}"),
        "{input:#}"
    );
    assert_eq!(
        seen.lock().unwrap().cc_errors,
        joined,
        "continuity errors after the join: losses were not repaired"
    );

    let src = status(&server, "src").await;
    let out = &src["outputs"][0];
    assert_eq!(out["kind"], "rist", "{out:#}");
    assert!(
        out["transport"]["retransmitted"].as_u64().unwrap() >= 20,
        "{out:#}"
    );
    assert!(
        out["transport"]["packets"].as_u64().unwrap() > 200,
        "{out:#}"
    );

    let metrics = server.get("/metrics").await.text;
    for family in [
        "gammity_input_link_recovered_total{stream=\"dst\",input=\"in\"}",
        "gammity_input_link_lost_total{stream=\"dst\",input=\"in\"} 0",
        "gammity_output_link_retransmitted_total{stream=\"src\",output=\"r\"}",
    ] {
        assert!(metrics.contains(family), "{family} missing");
    }

    // The passphrase is never shown.
    let shown = server.get("/api/v1/config").await.text;
    assert!(!shown.contains(SECRET), "the API returned the passphrase");
    assert!(shown.contains("\"secret\""), "{shown}");
    let logs = server.get("/api/v1/logs?limit=1000").await.text;
    assert!(!logs.contains(SECRET), "the log holds the passphrase");
}

const PASSWORD: &str = "srp-loopback-pass-word";

/// `src` sends over RIST to `dst` (no proxy) with the extra settings; returns the server and
/// what the UDP receiver of `dst` sees.
async fn srp_pair(tag: &str, src: Value, dst: Value) -> (Server, Arc<Mutex<Seen>>) {
    let (out_port, seen) = udp_receiver().await;
    let rist_port = free_port();
    let mut output = json!({
        "type": "rist", "id": "r", "mode": "caller", "host": "127.0.0.1",
        "port": rist_port, "buffer_ms": 300
    });
    output
        .as_object_mut()
        .unwrap()
        .extend(src.as_object().unwrap().clone());
    let mut input = json!({
        "type": "rist", "id": "in", "mode": "listener", "host": "127.0.0.1",
        "port": rist_port, "buffer_ms": 300
    });
    input
        .as_object_mut()
        .unwrap()
        .extend(dst.as_object().unwrap().clone());
    let config = json!({
        "version": 1,
        "streams": [
            {
                "id": "src",
                "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
                "outputs": [output]
            },
            {
                "id": "dst",
                "inputs": [input],
                "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": out_port }]
            }
        ]
    });
    (Server::start(tag, &config.to_string()).await, seen)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn srp_credentials_and_the_publish_allow_list_let_the_sender_in() {
    let (server, seen) = srp_pair(
        "rist-srp-ok",
        json!({ "username": "studio1", "password": PASSWORD, "secret": SECRET }),
        json!({
            "users": [
                { "username": "studio1", "password": PASSWORD },
                { "username": "studio2", "password": "another-password-1" }
            ],
            "secret": SECRET,
            "publish": { "allow": ["127.0.0.0/8"] }
        }),
    )
    .await;
    server
        .wait_until("dst delivers", async |_| {
            seen.lock().unwrap().packets > 1000
        })
        .await;
    let st = status(&server, "dst").await;
    assert_eq!(st["inputs"][0]["running"], true, "{st:#}");
    // Neither password shows up, in the config the API returns or in the log.
    let shown = server.get("/api/v1/config").await.text;
    for secret in [PASSWORD, "another-password-1"] {
        assert!(!shown.contains(secret), "the API returned a password");
    }
    assert!(shown.contains("studio1"), "{shown}");
    let logs = server.get("/api/v1/logs?limit=1000").await.text;
    for secret in [PASSWORD, "another-password-1"] {
        assert!(!logs.contains(secret), "the log holds a password");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_srp_password_delivers_nothing() {
    let (server, seen) = srp_pair(
        "rist-srp-wrong",
        json!({ "username": "studio1", "password": "not-the-password" }),
        json!({ "users": [{ "username": "studio1", "password": PASSWORD }] }),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(
        seen.lock().unwrap().packets,
        0,
        "data without authentication"
    );
    let st = status(&server, "dst").await;
    assert_ne!(st["inputs"][0]["signal"], true, "{st:#}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sender_outside_the_publish_allow_list_is_refused() {
    let (server, seen) = srp_pair(
        "rist-publish-refused",
        json!({}),
        json!({ "publish": { "allow": ["10.99.0.0/16"] } }),
    )
    .await;
    // The sender connects at protocol level, the gate refuses it and its data is dropped.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let st = status(&server, "dst").await;
    assert_eq!(st["inputs"][0]["signal"], false, "{st:#}");
    assert_eq!(
        seen.lock().unwrap().packets,
        0,
        "a refused sender delivered"
    );
}
