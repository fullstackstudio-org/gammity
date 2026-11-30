//! The newcamd client against the in-process fake server, and both against the independent
//! MIT implementation `camd` (cross-check of the codec, task 8.5). Test accounts and keys only.

// Helpers of these tests panic on purpose when a fixture cannot be built.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use gammity_cas::newcamd::{
    CamClient, CamState, CardData, CardProvider, ClientConfig, EcmJob, EcmOutcome, EcmReply, Route,
    SessionConfig,
};
use gammity_cas::testing::{FakeMode, FakeNewcamdConfig, FakeNewcamdServer, test_ecm};
use tokio::sync::mpsc;
use tokio::time::timeout;

const DES: [u8; 14] = [
    0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x10, 0x11, 0x12, 0x13, 0x14,
];

fn card() -> CardData {
    CardData {
        caid: 0x7F01,
        au: true,
        ua: [0, 0, 0, 0, 0x11, 0x22, 0x33, 0x44],
        providers: vec![
            CardProvider {
                ident: 0x00_0001,
                sa: [0, 0, 0, 0, 0xAA, 0xBB, 0xCC, 0],
            },
            CardProvider {
                ident: 0x00_0002,
                sa: [0; 8],
            },
        ],
    }
}

fn server_cfg(delay: Duration) -> FakeNewcamdConfig {
    FakeNewcamdConfig {
        user: "tester".into(),
        password: "test-pass".into(),
        des_key: DES,
        card: card(),
        delay,
    }
}

fn client_cfg(addr: std::net::SocketAddr, password: &str) -> ClientConfig {
    ClientConfig {
        id: "cam1".into(),
        host: addr.ip().to_string(),
        port: addr.port(),
        session: SessionConfig {
            user: "tester".into(),
            password: password.into(),
            des_key: DES,
            client_id: 0,
        },
        connect_timeout: Duration::from_secs(2),
        ecm_timeout: Duration::from_millis(300),
        reconnect_delay: Duration::from_millis(100),
        keepalive: Duration::from_secs(30),
        max_ecm_per_s: 0,
    }
}

async fn wait_state(c: &CamClient, want: CamState) {
    let mut w = c.watch();
    timeout(Duration::from_secs(5), w.wait_for(|s| s.state == want))
        .await
        .unwrap_or_else(|_| panic!("state {want:?} not reached: {:?}", c.status()))
        .expect("watch");
}

fn cw_of(i: u32) -> [u8; 16] {
    core::array::from_fn(|k| (i as u8).wrapping_mul(31).wrapping_add(k as u8) | 1)
}

fn job(id: u64, tag: u64, cw: &[u8; 16]) -> EcmJob {
    EcmJob {
        id,
        tag,
        urgent: false,
        route: Route {
            sid: 0x0101,
            caid: 0x7F01,
            provider: 1,
        },
        section: test_ecm(0x80 | (id as u8 & 1), cw, id as u32),
    }
}

async fn next(rx: &mut mpsc::UnboundedReceiver<EcmReply>) -> EcmReply {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("a reply in time")
        .expect("reply channel open")
}

#[tokio::test]
async fn login_card_data_and_a_thousand_ecms() {
    let server = FakeNewcamdServer::start(server_cfg(Duration::ZERO))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let c = CamClient::spawn(7, client_cfg(server.addr(), "test-pass"), tx);
    wait_state(&c, CamState::Connected).await;
    assert_eq!(c.status().card.as_deref(), Some(&card()));
    for i in 0..1000u32 {
        let cw = cw_of(i);
        assert!(c.ecm(job(u64::from(i), 1, &cw)));
        let r = next(&mut rx).await;
        assert_eq!((r.client, r.id), (7, u64::from(i)));
        assert_eq!(r.outcome, EcmOutcome::Cw(cw), "ECM {i}");
    }
    assert_eq!(server.ecm_requests(), 1000);
    assert!(server.ecm_sids().iter().all(|&s| s == 0x0101));
    let s = c.stats().snapshot();
    assert_eq!((s.ecm_requests, s.ecm_ok, s.connects), (1000, 1000, 1));
    assert!(s.p95_ms.is_some() && s.avg_ms.is_some());
}

#[tokio::test]
async fn wrong_password_reports_login_failed() {
    let server = FakeNewcamdServer::start(server_cfg(Duration::ZERO))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let c = CamClient::spawn(1, client_cfg(server.addr(), "not-the-password"), tx);
    wait_state(&c, CamState::LoginFailed).await;
    let st = c.status();
    assert_eq!(st.last_error.as_deref(), Some("login failed"));
    assert!(st.card.is_none());
    assert!(server.logins().1 >= 1);
    // Jobs are answered at once while it is not connected.
    assert!(c.ecm(job(1, 1, &cw_of(1))));
    assert_eq!(next(&mut rx).await.outcome, EcmOutcome::Down);
}

#[tokio::test]
async fn timeout_empty_wrong_and_recovery() {
    let server = FakeNewcamdServer::start(server_cfg(Duration::ZERO))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let c = CamClient::spawn(1, client_cfg(server.addr(), "test-pass"), tx);
    wait_state(&c, CamState::Connected).await;

    server.set_mode(FakeMode::Silent);
    assert!(c.ecm(job(1, 1, &cw_of(1))));
    let r = next(&mut rx).await;
    assert_eq!(r.outcome, EcmOutcome::Timeout);
    assert!(r.elapsed >= Duration::from_millis(300));

    server.set_mode(FakeMode::Empty);
    assert!(c.ecm(job(2, 1, &cw_of(2))));
    assert_eq!(next(&mut rx).await.outcome, EcmOutcome::Empty);

    server.set_mode(FakeMode::WrongCw);
    assert!(c.ecm(job(3, 1, &cw_of(3))));
    let wrong: [u8; 16] = cw_of(3).map(|b| !b);
    assert_eq!(next(&mut rx).await.outcome, EcmOutcome::Cw(wrong));

    // The connection survived all of it.
    server.set_mode(FakeMode::Normal);
    assert!(c.ecm(job(4, 1, &cw_of(4))));
    assert_eq!(next(&mut rx).await.outcome, EcmOutcome::Cw(cw_of(4)));
    let s = c.stats().snapshot();
    assert_eq!((s.connects, s.ecm_timeouts, s.ecm_empty), (1, 1, 1));
}

#[tokio::test]
async fn a_newer_job_for_the_same_slot_replaces_the_queued_one() {
    let server = FakeNewcamdServer::start(server_cfg(Duration::from_millis(150)))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let c = CamClient::spawn(1, client_cfg(server.addr(), "test-pass"), tx);
    wait_state(&c, CamState::Connected).await;
    assert!(c.ecm(job(1, 1, &cw_of(1)))); // in flight
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(c.ecm(job(2, 2, &cw_of(2)))); // queued
    assert!(c.ecm(job(3, 2, &cw_of(3)))); // replaces 2
    let mut got = Vec::new();
    for _ in 0..3 {
        let r = next(&mut rx).await;
        got.push((r.id, r.outcome));
    }
    got.sort_by_key(|(id, _)| *id);
    assert_eq!(
        got,
        vec![
            (1, EcmOutcome::Cw(cw_of(1))),
            (2, EcmOutcome::Superseded),
            (3, EcmOutcome::Cw(cw_of(3))),
        ]
    );
    assert_eq!(server.ecm_requests(), 2);
}

#[tokio::test]
async fn server_restart_reconnects() {
    let server = FakeNewcamdServer::start(server_cfg(Duration::ZERO))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let c = CamClient::spawn(1, client_cfg(server.addr(), "test-pass"), tx);
    wait_state(&c, CamState::Connected).await;
    let addr = server.stop();
    wait_state(&c, CamState::Down).await;
    assert!(c.ecm(job(1, 1, &cw_of(1))));
    assert_eq!(next(&mut rx).await.outcome, EcmOutcome::Down);

    let server = FakeNewcamdServer::start_on(addr, server_cfg(Duration::ZERO))
        .await
        .unwrap();
    wait_state(&c, CamState::Connected).await;
    assert!(c.ecm(job(2, 1, &cw_of(2))));
    assert_eq!(next(&mut rx).await.outcome, EcmOutcome::Cw(cw_of(2)));
    assert_eq!(c.stats().snapshot().connects, 2);
    assert_eq!(server.logins().0, 1);

    // An explicit reconnect makes a new connection right away.
    c.reconnect();
    tokio::time::sleep(Duration::from_millis(50)).await;
    wait_state(&c, CamState::Connected).await;
    assert_eq!(c.stats().snapshot().connects, 3);
}

#[tokio::test]
async fn emms_are_forwarded() {
    let server = FakeNewcamdServer::start(server_cfg(Duration::ZERO))
        .await
        .unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let c = CamClient::spawn(1, client_cfg(server.addr(), "test-pass"), tx);
    wait_state(&c, CamState::Connected).await;
    let emm = vec![0x82, 0x70, 0x04, 1, 2, 3, 4];
    assert!(c.emm(Route::default(), emm.clone()));
    for _ in 0..50 {
        if !server.emms().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(server.emms(), vec![emm]);
    assert_eq!(c.stats().snapshot().emm_sent, 1);
}

/// `camd` (MIT, independent implementation) logs into our fake server, reads the card and
/// gets control words for a test ECM.
#[tokio::test]
async fn camd_client_against_our_server() {
    let server = FakeNewcamdServer::start(server_cfg(Duration::ZERO))
        .await
        .unwrap();
    let (client, conn) = camd::newcamd::Client::connect(camd::newcamd::Config {
        addr: server.addr(),
        username: "tester".into(),
        password: "test-pass".into(),
        des_key: DES,
        ..Default::default()
    })
    .await
    .expect("camd logs in");
    assert_eq!(conn.card_data.caid, 0x7F01);
    assert!(conn.card_data.au);
    assert_eq!(conn.card_data.ua, card().ua);
    assert_eq!(conn.card_data.providers.len(), 2);
    assert_eq!(conn.card_data.providers[0].ident, [0, 0, 1]);
    let task = tokio::spawn(conn.run());
    let cw = cw_of(9);
    let got = client
        .send_ecm(
            camd::RawRequest {
                sid: 1,
                caid: 0x7F01,
                provider: 1,
            },
            &test_ecm(0x81, &cw, 9),
        )
        .await
        .expect("ECM answer");
    assert_eq!(got, Some(cw));
    drop(client);
    let _ = timeout(Duration::from_secs(2), task).await;

    // A wrong password is refused.
    let refused = camd::newcamd::Client::connect(camd::newcamd::Config {
        addr: server.addr(),
        username: "tester".into(),
        password: "nope".into(),
        des_key: DES,
        ..Default::default()
    })
    .await;
    assert!(matches!(
        refused.err(),
        Some(camd::Error::AuthenticationFailed)
    ));
}

/// Our client logs into the test server of `camd` and reads its card.
#[tokio::test]
async fn our_client_against_camd_server() {
    let server = camd::newcamd::TestServer::start(camd::newcamd::TestCard {
        username: "tester".into(),
        password: "test-pass".into(),
        des_key: DES,
        card: camd::CardData {
            caid: 0x7F02,
            au: false,
            ua: [9, 8, 7, 6, 5, 4, 3, 2],
            providers: vec![camd::CardProvider {
                ident: [0, 0x12, 0x34],
                sa: [1; 8],
            }],
        },
    })
    .await
    .unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let c = CamClient::spawn(1, client_cfg(server.addr(), "test-pass"), tx);
    wait_state(&c, CamState::Connected).await;
    let st = c.status();
    let card = st.card.as_deref().expect("card");
    assert_eq!(card.caid, 0x7F02);
    assert!(!card.au);
    assert_eq!(card.ua, [9, 8, 7, 6, 5, 4, 3, 2]);
    assert_eq!(
        card.providers,
        vec![CardProvider {
            ident: 0x1234,
            sa: [1; 8]
        }]
    );
}
