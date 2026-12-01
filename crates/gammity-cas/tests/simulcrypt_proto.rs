//! The Simulcrypt protocols over real sockets (task 8.11): [`EcmgClient`] against the in-process
//! [`FakeEcmg`] (setup, ECMs, outage and reconnect, reconfiguration) and [`EmmgServer`] against
//! [`FakeEmmgClient`] (TCP and UDP data, one channel per client id, allow list). On a machine
//! with TSDuck the same client talks to `tsecmg` and `tsemmg` talks to the same server (skipped
//! with a message without TSDuck; `E2E_REQUIRE=all` or `tsp` makes that a failure).

#![allow(clippy::unwrap_used)]

use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use gammity_cas::simulcrypt::emmg::DataType;
use gammity_cas::simulcrypt::{
    CpCw, EcmgClient, EcmgConfig, EcmgLink, EcmgStream, EmmBlock, EmmgConfig, EmmgServer,
    StreamEvent,
};
use gammity_cas::testing::{FakeEcmg, FakeEcmgConfig, FakeEmmgClient, decode_test_ecm};
use tokio::sync::broadcast;

const SUPER_CAS: u32 = 0x7F01_0000;

fn config(port: u16) -> EcmgConfig {
    EcmgConfig {
        host: "127.0.0.1".into(),
        port,
        channel_id: 3,
        super_cas_id: SUPER_CAS,
        version: 3,
        timeout: Duration::from_secs(2),
        reconnect_delay: Duration::from_millis(100),
        first_stream_id: 1,
    }
}

async fn next(stream: &mut EcmgStream) -> StreamEvent {
    tokio::time::timeout(Duration::from_secs(5), stream.event())
        .await
        .expect("event within 5 s")
        .expect("stream open")
}

fn cws(cp: u16) -> Vec<CpCw> {
    vec![
        CpCw {
            cp,
            cw: [cp as u8 + 1; 8],
        },
        CpCw {
            cp: cp + 1,
            cw: [cp as u8 + 2; 8],
        },
    ]
}

#[tokio::test]
async fn ecmg_client_sets_up_streams_gets_ecms_and_reconnects() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let client = EcmgClient::start(config(ecmg.port()));
    let mut s = client.stream(Duration::from_secs(1));
    let mut t = client.stream(Duration::from_secs(1));
    assert_eq!((s.id(), t.id()), (1, 2), "ids from first_stream_id on");
    let ss = &mut s;
    let StreamEvent::Open(status) = next(ss).await else {
        panic!("expected open");
    };
    assert_eq!(status.channel_id, 3);
    assert_eq!((status.lead_cw, status.cw_per_msg), (1, 2));
    assert!(matches!(client.link(), EcmgLink::Open(_)));

    assert!(ss.provision(4, cws(4), Some(10), Some(vec![1, 2])));
    let StreamEvent::Ecm { cp, datagram } = next(ss).await else {
        panic!("expected an ECM");
    };
    assert_eq!(cp, 4);
    let pair = decode_test_ecm(&datagram.0).expect("test ECM");
    assert_eq!(&pair[..8], &[5; 8], "even half: CW of CP 4");
    assert_eq!(&pair[8..], &[6; 8], "odd half: CW of CP 5");
    assert_eq!(datagram.0[0], 0x80, "table id of an even period");

    // Outage: the streams see Down, then Open again after the reconnect.
    ecmg.set_down(true);
    assert_eq!(next(ss).await, StreamEvent::Down);
    assert!(
        matches!(client.link(), EcmgLink::Down(_) | EcmgLink::Connecting),
        "{:?}",
        client.link()
    );
    ecmg.set_down(false);
    assert!(matches!(next(ss).await, StreamEvent::Open(_)));
    assert!(ecmg.stream_setups() >= 4, "both streams set up again");
    assert!(ss.provision(5, cws(5), None, None));
    assert!(matches!(next(ss).await, StreamEvent::Ecm { cp: 5, .. }));

    // The other stream is open too.
    let ts = &mut t;
    let mut opened = 0;
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(300), ts.event()).await {
        if matches!(ev, StreamEvent::Open(_)) {
            opened += 1;
        }
    }
    assert!(opened >= 2, "second stream opened twice: {opened}");

    // New settings reconnect without new streams.
    let mut other = config(ecmg.port());
    other.channel_id = 9;
    client.reconfigure(other);
    assert_eq!(next(ss).await, StreamEvent::Down);
    let StreamEvent::Open(status) = next(ss).await else {
        panic!("expected open");
    };
    assert_eq!(status.channel_id, 9);
    assert!(client.stats().connects.get() >= 3);
    assert!(client.stats().ecms.get() >= 2);
}

/// A client on the active gate of a hot-standby pair (task 15.12) connects only while the
/// gate is open; it keeps its streams over a passive period and opens them again.
#[tokio::test]
async fn a_gated_ecmg_client_connects_only_while_active() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(SUPER_CAS))
        .await
        .unwrap();
    let (active, gate) = tokio::sync::watch::channel(false);
    let client = EcmgClient::start_gated(config(ecmg.port()), Some(gate));
    let mut s = client.stream(Duration::from_secs(1));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(client.link(), EcmgLink::Standby);
    assert_eq!(ecmg.connections(), 0, "a passive node does not connect");
    assert!(s.try_event().is_none());

    active.send_replace(true);
    assert!(matches!(next(&mut s).await, StreamEvent::Open(_)));
    assert!(matches!(client.link(), EcmgLink::Open(_)));
    assert!(s.provision(4, cws(4), None, None));
    assert!(matches!(next(&mut s).await, StreamEvent::Ecm { cp: 4, .. }));

    active.send_replace(false);
    assert_eq!(next(&mut s).await, StreamEvent::Down);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(client.link(), EcmgLink::Standby);
    assert_eq!(
        client.stats().failures.get(),
        0,
        "going passive is no failure"
    );
    let connections = ecmg.connections();

    active.send_replace(true);
    assert!(matches!(next(&mut s).await, StreamEvent::Open(_)));
    assert_eq!(ecmg.connections(), connections + 1);
}

#[tokio::test]
async fn a_wrong_super_cas_id_is_refused_and_retried() {
    let ecmg = FakeEcmg::start(FakeEcmgConfig::new(0x1234_0000))
        .await
        .unwrap();
    let client = EcmgClient::start(config(ecmg.port()));
    let mut w = client.watch();
    let down = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let EcmgLink::Down(why) = &*w.borrow_and_update() {
                return why.clone();
            }
            w.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(down.contains("0x0005"), "{down}");
    assert!(ecmg.connections() >= 1);
}

fn mux_config(udp: bool) -> EmmgConfig {
    EmmgConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        udp,
        allow: Vec::new(),
        max_kbps: 64,
    }
}

async fn block(rx: &mut broadcast::Receiver<Arc<EmmBlock>>) -> Arc<EmmBlock> {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("EMM within 5 s")
        .unwrap()
}

#[tokio::test]
async fn emmg_server_takes_data_over_tcp_and_udp() {
    let tx = EmmgServer::channel();
    let mut rx = tx.subscribe();
    let server = EmmgServer::start(mux_config(true), tx).await.unwrap();
    let addr = server.local_addr();
    let (mut c, granted) = FakeEmmgClient::connect(addr, 3, 0x7F01_0001, false, 500)
        .await
        .unwrap();
    assert_eq!(granted, Some(64), "bandwidth capped at max_kbps");
    let emm = vec![0x82, 0x70, 0x02, 0xAA, 0xBB];
    c.send_tcp(std::slice::from_ref(&emm)).await.unwrap();
    let b = block(&mut rx).await;
    assert_eq!(b.data.0, emm);
    assert_eq!((b.ts_packets, b.data_type), (false, DataType::Emm));
    c.send_udp(&[vec![0x83, 0x70, 0x00]]).await.unwrap();
    assert_eq!(block(&mut rx).await.data.0, vec![0x83, 0x70, 0x00]);
    assert_eq!(server.stats().channels.get(), 1);
    let answer = c.test().await.unwrap();
    assert_eq!(
        answer.kind,
        gammity_cas::simulcrypt::emmg::msg::CHANNEL_STATUS
    );

    // A second channel for the same client id is refused.
    let second = FakeEmmgClient::connect(addr, 3, 0x7F01_0001, false, 10).await;
    assert!(second.is_err());
    c.close().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.stats().channels.get(), 0);
    // Now it may.
    let (_c, _) = FakeEmmgClient::connect(addr, 2, 0x7F01_0001, true, 10)
        .await
        .unwrap();
    assert!(server.stats().datagrams.get() >= 2);
}

#[tokio::test]
async fn emmg_server_refuses_addresses_outside_the_allow_list() {
    let tx = EmmgServer::channel();
    let mut cfg = mux_config(false);
    cfg.allow = vec!["10.0.0.0/8".parse().unwrap()];
    let server = EmmgServer::start(cfg, tx).await.unwrap();
    let r = FakeEmmgClient::connect(server.local_addr(), 2, 1, false, 10).await;
    assert!(r.is_err(), "loopback is not in the allow list");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(server.stats().refused.get(), 1);
}

fn tsduck_available() -> bool {
    if Command::new("tsp").arg("--version").output().is_ok() {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !required
            .split(',')
            .map(str::trim)
            .any(|r| r == "all" || r == "tsp"),
        "required tool tsp (TSDuck) is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: TSDuck (tsecmg, tsemmg) is not available on this machine");
    false
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Kill(std::process::Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn ecmg_client_talks_to_tsduck_tsecmg() {
    if !tsduck_available() {
        return;
    }
    for version in [2u8, 3] {
        let port = free_port();
        let _ecmg = Kill(
            Command::new("tsecmg")
                .args(["--port", &format!("127.0.0.1:{port}")])
                .args(["--ecmg-scs-version", &version.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut cfg = config(port);
        cfg.version = version;
        let client = EcmgClient::start(cfg);
        let mut s = client.stream(Duration::from_secs(10));
        let ss = &mut s;
        let StreamEvent::Open(status) = next(ss).await else {
            panic!("expected open (version {version})");
        };
        // tsecmg defaults: TS packets, delay_start 200 ms, 2 CWs per ECM.
        assert!(status.ts_packets);
        assert_eq!((status.delay_start, status.cw_per_msg), (200, 2));
        assert!(ss.provision(0, cws(0), Some(100), None));
        let StreamEvent::Ecm { cp, datagram } = next(ss).await else {
            panic!("expected an ECM (version {version})");
        };
        assert_eq!(cp, 0);
        assert!(!datagram.0.is_empty() && datagram.0.len() % 188 == 0);
        assert_eq!(datagram.0[0], 0x47);
        client.stop();
    }
}

#[tokio::test]
async fn tsduck_tsemmg_feeds_the_emmg_server() {
    if !tsduck_available() {
        return;
    }
    for (udp, version) in [(false, 2u8), (true, 3), (false, 5)] {
        let tx = EmmgServer::channel();
        let mut rx = tx.subscribe();
        let server = EmmgServer::start(mux_config(udp), tx).await.unwrap();
        let addr: SocketAddr = server.local_addr();
        let mut cmd = Command::new("tsemmg");
        cmd.args(["--mux", &addr.to_string()])
            .args(["--client-id", "0x7F010000"])
            .args(["--emmg-mux-version", &version.to_string()])
            .args(["--bandwidth", "50", "--max-bytes", "4000"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if udp {
            cmd.args(["--udp", &addr.to_string()]);
        }
        let child = tokio::task::spawn_blocking(move || cmd.status());
        let b = block(&mut rx).await;
        assert!(b.ts_packets, "tsemmg sends TS packets by default");
        assert_eq!(b.data.0.len() % 188, 0);
        let status = tokio::time::timeout(Duration::from_secs(30), child)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            status.success(),
            "tsemmg (udp {udp}, version {version}): {status}"
        );
        assert!(server.stats().bytes.get() >= 1000, "udp {udp}");
    }
}
