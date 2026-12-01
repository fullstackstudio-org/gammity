//! Loopback tests for the UDP/RTP source (unicast, multicast, SSM, RTP).
//!
//! Multicast tests use 239.255.x.x groups on the loopback interface. On a machine where the
//! loopback interface has no multicast route, add one first:
//! `ip route add 239.255.0.0/16 dev lo`.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod common;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use common::{collect, fixture, free_udp_port, registry, subscribe, wait_running};
use gammity_config::model::UdpInput;
use gammity_input::UdpFactory;
use socket2::{Domain, Protocol, Socket, Type};

const TIMEOUT: Duration = Duration::from_secs(10);

fn udp_input(extra: serde_json::Value) -> UdpInput {
    let mut base = serde_json::json!({ "id": "u" });
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(base).unwrap()
}

/// Sends the fixture as 7-packet datagrams (optionally wrapped by `wrap`) to `dest`.
async fn send_fixture(
    dest: SocketAddr,
    multicast_if: Option<Ipv4Addr>,
    wrap: impl Fn(usize, &[u8]) -> Vec<u8>,
) {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
    socket
        .bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
        .unwrap();
    if let Some(iface) = multicast_if {
        socket.set_multicast_if_v4(&iface).unwrap();
        socket.set_multicast_loop_v4(true).unwrap();
        socket.set_multicast_ttl_v4(1).unwrap();
    }
    let data = fixture();
    for (i, part) in data.chunks(7 * 188).enumerate() {
        socket.send_to(&wrap(i, part), &dest.into()).unwrap();
        if i % 8 == 7 {
            // Keep the loopback queue from overflowing.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

fn plain(_: usize, part: &[u8]) -> Vec<u8> {
    part.to_vec()
}

#[tokio::test(flavor = "multi_thread")]
async fn unicast_delivers_fixture_byte_identical() {
    let port = free_udp_port();
    let factory = UdpFactory::new(&udp_input(
        serde_json::json!({ "address": "127.0.0.1", "port": port }),
    ))
    .unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    send_fixture(SocketAddr::from(([127, 0, 0, 1], port)), None, plain).await;
    let want = fixture();
    let (got, _, _) = collect(&mut sub, want.len(), TIMEOUT).await;
    assert_eq!(got.len(), want.len());
    assert!(got == want, "received TS differs from the fixture");
}

async fn multicast_roundtrip(group: &str, interface: &str) {
    let port = free_udp_port();
    let factory = UdpFactory::new(&udp_input(serde_json::json!({
        "address": group, "port": port, "interface": interface,
    })))
    .unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    let dest = SocketAddr::new(group.parse().unwrap(), port);
    send_fixture(dest, Some(Ipv4Addr::LOCALHOST), plain).await;
    let want = fixture();
    let (got, _, _) = collect(&mut sub, want.len(), TIMEOUT).await;
    assert_eq!(got.len(), want.len(), "multicast on {interface}");
    assert!(got == want, "received TS differs from the fixture");
}

#[tokio::test(flavor = "multi_thread")]
async fn multicast_by_interface_ip() {
    multicast_roundtrip("239.255.42.1", "127.0.0.1").await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn multicast_by_interface_name() {
    multicast_roundtrip("239.255.42.2", "lo").await;
}

/// Two groups on the same port must not mix: each source only sees its own group.
#[tokio::test(flavor = "multi_thread")]
async fn two_groups_on_one_port_do_not_mix() {
    let port = free_udp_port();
    let mk = |group: &str| {
        UdpFactory::new(&udp_input(serde_json::json!({
            "address": group, "port": port, "interface": "127.0.0.1",
        })))
        .unwrap()
    };
    let registry = registry();
    let mut a = subscribe(&registry, mk("239.255.42.10"));
    let mut b = subscribe(&registry, mk("239.255.42.11"));
    wait_running(&a).await;
    wait_running(&b).await;

    let want = fixture();
    send_fixture(
        SocketAddr::new("239.255.42.10".parse().unwrap(), port),
        Some(Ipv4Addr::LOCALHOST),
        plain,
    )
    .await;
    let (got_a, _, _) = collect(&mut a, want.len(), TIMEOUT).await;
    assert!(got_a == want);
    let (got_b, _, _) = collect(&mut b, 188, Duration::from_millis(500)).await;
    assert!(
        got_b.is_empty(),
        "group B received {} bytes of group A",
        got_b.len()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ssm_join_delivers() {
    let port = free_udp_port();
    let group = "232.255.42.1";
    let factory = UdpFactory::new(&udp_input(serde_json::json!({
        "address": group, "port": port, "interface": "127.0.0.1", "source": "127.0.0.1",
    })))
    .unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    let dest = SocketAddr::new(group.parse().unwrap(), port);
    send_fixture(dest, Some(Ipv4Addr::LOCALHOST), plain).await;
    let want = fixture();
    let (got, _, _) = collect(&mut sub, want.len(), TIMEOUT).await;
    assert!(got == want, "SSM delivery differs from the fixture");
}

#[tokio::test(flavor = "multi_thread")]
async fn rtp_wrapped_input_gives_the_same_ts() {
    for mode in [serde_json::json!("auto"), serde_json::json!(true)] {
        let port = free_udp_port();
        let factory = UdpFactory::new(&udp_input(serde_json::json!({
            "address": "127.0.0.1", "port": port, "rtp": mode,
        })))
        .unwrap();
        let stats = factory.stats();
        let registry = registry();
        let mut sub = subscribe(&registry, factory);
        wait_running(&sub).await;

        // Sequence number jumps by 2 once: one packet missing according to the header.
        let wrap = |i: usize, part: &[u8]| {
            let seq = if i < 10 { i } else { i + 1 } as u16;
            let mut v = vec![0x80, 33, (seq >> 8) as u8, seq as u8];
            v.extend_from_slice(&[0, 0, 0, 0, 0xDE, 0xAD, 0xBE, 0xEF]);
            v.extend_from_slice(part);
            v
        };
        send_fixture(SocketAddr::from(([127, 0, 0, 1], port)), None, wrap).await;
        let want = fixture();
        let (got, _, _) = collect(&mut sub, want.len(), TIMEOUT).await;
        assert!(
            got == want,
            "RTP payload differs from the fixture (rtp = {mode})"
        );
        assert_eq!(stats.rtp.lost.get(), 1, "rtp = {mode}");
        assert_eq!(stats.rtp.malformed.get(), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn periodic_rejoin_keeps_delivering() {
    let port = free_udp_port();
    let group = "239.255.42.20";
    let factory = UdpFactory::new(&udp_input(serde_json::json!({
        "address": group, "port": port, "interface": "127.0.0.1", "igmp_renew_s": 1,
    })))
    .unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert!(
        stats.renewals.get() >= 2,
        "renewals: {}",
        stats.renewals.get()
    );

    let dest = SocketAddr::new(group.parse().unwrap(), port);
    send_fixture(dest, Some(Ipv4Addr::LOCALHOST), plain).await;
    let want = fixture();
    let (got, _, _) = collect(&mut sub, want.len(), TIMEOUT).await;
    assert!(got == want);
}

/// Tests that change the process-wide `settings.udp_read_ms` run one at a time.
static TUNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Sets `settings.udp_read_ms` for one test and puts the default back when it ends, also
/// when it fails.
struct ReadMs(#[allow(dead_code)] tokio::sync::MutexGuard<'static, ()>);

impl ReadMs {
    async fn set(ms: u32) -> Self {
        let guard = TUNING.lock().await;
        gammity_core::tuning::set_udp_read_ms(ms);
        Self(guard)
    }
}

impl Drop for ReadMs {
    fn drop(&mut self) {
        gammity_core::tuning::set_udp_read_ms(gammity_core::tuning::DEFAULT_UDP_READ_MS);
    }
}

/// The read window (`settings.udp_read_ms`) delays the reads, but every datagram keeps its
/// kernel arrival time (on 64-bit Linux), and nothing is lost or reordered.
#[tokio::test(flavor = "multi_thread")]
async fn read_window_keeps_arrival_times_and_order() {
    let _guard = ReadMs::set(60).await;
    let port = free_udp_port();
    let factory = UdpFactory::new(&udp_input(
        serde_json::json!({ "address": "127.0.0.1", "port": port }),
    ))
    .unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;

    let data = fixture();
    let parts: Vec<&[u8]> = data.chunks(7 * 188).take(24).collect();
    let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut sent_at = Vec::new();
    for part in &parts {
        sent_at.push(std::time::Instant::now());
        tx.send_to(part, ("127.0.0.1", port)).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut got = Vec::new();
    let mut arrivals = Vec::new();
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while got.len() < parts.len() * 7 * 188 {
        let chunk = tokio::time::timeout_at(deadline, sub.rx().recv())
            .await
            .expect("all datagrams in time")
            .unwrap();
        arrivals.push(chunk.recv());
        got.extend_from_slice(chunk.data());
    }
    assert_eq!(got, parts.concat(), "every datagram once, in order");
    if cfg!(all(target_os = "linux", target_pointer_width = "64")) {
        // One chunk per datagram here (7 aligned packets each): its time is the kernel's
        // arrival time, within a few ms of the send, although reads came in 60 ms windows.
        assert_eq!(arrivals.len(), parts.len());
        for (i, (sent, got)) in sent_at.iter().zip(&arrivals).enumerate() {
            let late = got.saturating_duration_since(*sent);
            assert!(
                late < Duration::from_millis(8),
                "datagram {i}: {late:?} after the send"
            );
            // The two clocks are read one after the other: allow for that.
            assert!(
                *got + Duration::from_millis(1) >= *sent,
                "datagram {i}: before the send"
            );
        }
    }
}

/// `settings.udp_read_ms: 0`: every datagram is read and published as it arrives.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_read_window_every_datagram_goes_on_at_once() {
    let _guard = ReadMs::set(0).await;
    let port = free_udp_port();
    let factory = UdpFactory::new(&udp_input(
        serde_json::json!({ "address": "127.0.0.1", "port": port }),
    ))
    .unwrap();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;
    let data = fixture();
    let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut late = 0;
    for part in data.chunks(7 * 188).take(20) {
        let sent = std::time::Instant::now();
        tx.send_to(part, ("127.0.0.1", port)).unwrap();
        let mut got = 0;
        while got < part.len() {
            let chunk = tokio::time::timeout(TIMEOUT, sub.rx().recv())
                .await
                .expect("the datagram in time")
                .unwrap();
            got += chunk.len();
        }
        if sent.elapsed() > Duration::from_millis(4) {
            late += 1;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // With a window of 10 ms almost every datagram would wait about 5 ms.
    assert!(late <= 2, "{late} of 20 datagrams waited");
}

/// A receive buffer far too small for the window at the stream's rate: the window is
/// shortened so nothing is lost (and the input says so once).
#[tokio::test(flavor = "multi_thread")]
async fn a_small_receive_buffer_shortens_the_window_without_loss() {
    let _guard = ReadMs::set(20).await;
    let port = free_udp_port();
    let factory = UdpFactory::new(&udp_input(serde_json::json!({
        "address": "127.0.0.1", "port": port, "socket_buffer_kb": 32,
    })))
    .unwrap();
    let stats = factory.stats();
    let registry = registry();
    let mut sub = subscribe(&registry, factory);
    wait_running(&sub).await;
    let data = fixture();
    let parts: Vec<Vec<u8>> = data.chunks(7 * 188).map(<[u8]>::to_vec).collect();
    let tx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    // About 5 MB/s in bursts of 8 datagrams every 2 ms: a 20 ms window would collect
    // 100 KB, more than the 32 KiB buffer holds.
    let rounds = 25;
    let sender = tokio::spawn(async move {
        for round in 0..rounds {
            for (i, part) in parts.iter().enumerate() {
                tx.send_to(part, ("127.0.0.1", port)).unwrap();
                if i % 8 == 7 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
            let _ = round;
        }
    });
    let want = data.len() * rounds;
    let (got, _, _) = collect(&mut sub, want, TIMEOUT).await;
    sender.await.unwrap();
    assert_eq!(got.len(), want, "datagrams lost");
    if cfg!(target_os = "linux") {
        assert!(
            stats.read_window_capped.get() > 0,
            "the window was shortened"
        );
    }
}
