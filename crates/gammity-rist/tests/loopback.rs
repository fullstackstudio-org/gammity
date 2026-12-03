//! RIST sender to receiver over loopback, through a UDP proxy that drops packets: every
//! payload must arrive, in order, with the losses recovered by retransmission. Also with PSK
//! encryption (and a wrong passphrase, which must deliver nothing), and with the simple and
//! advanced profiles.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gammity_rist::{
    MAX_PAYLOAD, Peer, PeerEvent, Profile, RistOptions, RistReceiver, RistSender, SrpUser,
};
use tokio::net::UdpSocket;

/// A free UDP port (even, with the next one free too, for the simple profile).
fn free_port_pair() -> u16 {
    for _ in 0..200 {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let p = s.local_addr().unwrap().port();
        if p.is_multiple_of(2)
            && p < u16::MAX
            && std::net::UdpSocket::bind(("127.0.0.1", p + 1)).is_ok()
        {
            return p;
        }
    }
    panic!("no free port pair");
}

/// Forwards UDP between a client (the sender) and `server`, dropping every data packet whose
/// running number hits the loss pattern in the client-to-server direction. One port, or with
/// `pair` the port and the next one (simple profile: RTP and RTCP).
struct LossyProxy {
    dropped: Arc<AtomicU64>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl LossyProxy {
    async fn start(listen: u16, server: u16, pair: bool, loss_every: u64) -> Self {
        let dropped = Arc::new(AtomicU64::new(0));
        let mut tasks = Vec::new();
        let offsets: &[u16] = if pair { &[0, 1] } else { &[0] };
        for &off in offsets {
            let front = Arc::new(UdpSocket::bind(("127.0.0.1", listen + off)).await.unwrap());
            let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let server: SocketAddr = ([127, 0, 0, 1], server + off).into();
            let client = Arc::new(tokio::sync::Mutex::new(None::<SocketAddr>));
            let (f, b, c, d) = (front.clone(), back.clone(), client.clone(), dropped.clone());
            tasks.push(tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let mut n_data = 0u64;
                loop {
                    let Ok((n, from)) = f.recv_from(&mut buf).await else {
                        return;
                    };
                    *c.lock().await = Some(from);
                    // Data packets carry a TS payload; RTCP and keep-alives are small.
                    if n > 600 {
                        n_data += 1;
                        if n_data.is_multiple_of(loss_every) {
                            d.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    }
                    let _ = b.send_to(&buf[..n], server).await;
                }
            }));
            tasks.push(tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                loop {
                    let Ok((n, _)) = back.recv_from(&mut buf).await else {
                        return;
                    };
                    if let Some(to) = *client.lock().await {
                        let _ = front.send_to(&buf[..n], to).await;
                    }
                }
            }));
        }
        Self { dropped, tasks }
    }
}

impl Drop for LossyProxy {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn options(profile: Profile, peer: Peer, secret: Option<&str>) -> RistOptions {
    RistOptions {
        profile,
        peers: vec![peer],
        buffer_ms: 400,
        secret: secret.map(Into::into),
        label: "test".into(),
        ..RistOptions::default()
    }
}

fn listener(port: u16) -> Peer {
    Peer {
        listen: true,
        host: Some("127.0.0.1".into()),
        port,
        interface: None,
        weight: 0,
    }
}

fn caller(port: u16) -> Peer {
    Peer {
        listen: false,
        host: Some("127.0.0.1".into()),
        port,
        interface: None,
        weight: 0,
    }
}

/// Payload `i`: 7 TS-like packets whose bytes carry `i`.
fn payload(i: u32) -> Vec<u8> {
    let mut p = vec![0u8; MAX_PAYLOAD];
    for (k, pkt) in p.chunks_mut(188).enumerate() {
        pkt[0] = 0x47;
        pkt[1..5].copy_from_slice(&i.to_be_bytes());
        pkt[5] = k as u8;
    }
    p
}

/// Sends `count` payloads at about 1 per millisecond and returns the payload numbers the
/// receiver delivered (in delivery order) within `wait` after the last one.
async fn transfer(
    tx: RistSender,
    mut rx: RistReceiver,
    count: u32,
    wait: Duration,
) -> (Vec<u32>, gammity_rist::RistStats, gammity_rist::RistStats) {
    let reader = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut buf = Vec::new();
        let deadline = tokio::time::Instant::now() + wait;
        while got.len() < count as usize {
            let batch = tokio::select! {
                b = rx.recv_batch() => b.unwrap(),
                () = tokio::time::sleep_until(deadline) => break,
            };
            buf.extend_from_slice(&batch);
            let whole = buf.len() / MAX_PAYLOAD * MAX_PAYLOAD;
            for chunk in buf[..whole].chunks(MAX_PAYLOAD) {
                assert_eq!(chunk[0], 0x47);
                got.push(u32::from_be_bytes(chunk[1..5].try_into().unwrap()));
            }
            buf.drain(..whole);
        }
        // Let one more statistics interval pass.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let stats = rx.stats();
        rx.close().await;
        (got, stats)
    });
    // librist connects within a few keep-alives.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut tick = tokio::time::interval(Duration::from_millis(1));
    for i in 0..count {
        tick.tick().await;
        assert_eq!(tx.send(&payload(i)), 0);
    }
    let (got, rx_stats) = reader.await.unwrap();
    let tx_stats = tx.stats();
    tx.close().await;
    (got, rx_stats, tx_stats)
}

fn assert_complete(got: &[u32], count: u32) {
    assert_complete_from(got, count, 200);
}

/// `max_first` is how many payloads may go out before the link is up: the SRP handshake of an
/// unoptimised build takes a few hundred milliseconds.
fn assert_complete_from(got: &[u32], count: u32, max_first: u32) {
    // The very first payloads may go out before the link is up; everything after the first
    // delivered one must arrive, in order, without gaps or duplicates.
    let first = *got.first().expect("nothing delivered");
    assert!(first < max_first, "delivery started late at {first}");
    let expected: Vec<u32> = (first..count).collect();
    assert_eq!(
        got,
        expected.as_slice(),
        "missing, reordered or duplicate payloads"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn main_profile_recovers_losses() {
    let rx_port = free_port_pair();
    let proxy_port = free_port_pair();
    let rx = RistReceiver::start(&options(Profile::Main, listener(rx_port), None)).unwrap();
    let proxy = LossyProxy::start(proxy_port, rx_port, false, 25).await;
    let tx = RistSender::start(&options(Profile::Main, caller(proxy_port), None)).unwrap();
    let (got, rx_stats, tx_stats) = transfer(tx, rx, 2000, Duration::from_secs(10)).await;
    assert_complete(&got, 2000);
    let dropped = proxy.dropped.load(Ordering::Relaxed);
    assert!(dropped >= 60, "the proxy dropped only {dropped}");
    assert!(rx_stats.missing > 0, "{rx_stats:?}");
    assert!(rx_stats.recovered > 0, "{rx_stats:?}");
    assert_eq!(rx_stats.lost, 0, "{rx_stats:?}");
    assert!(tx_stats.retransmitted > 0, "{tx_stats:?}");
    assert!(rx_stats.packets > 1500, "{rx_stats:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn encrypted_link_delivers_and_a_wrong_passphrase_does_not() {
    let rx_port = free_port_pair();
    let proxy_port = free_port_pair();
    let secret = Some("correct-horse-battery");
    let rx = RistReceiver::start(&options(Profile::Main, listener(rx_port), secret)).unwrap();
    let _proxy = LossyProxy::start(proxy_port, rx_port, false, 40).await;
    let tx = RistSender::start(&options(Profile::Main, caller(proxy_port), secret)).unwrap();
    let (got, rx_stats, _) = transfer(tx, rx, 1000, Duration::from_secs(10)).await;
    assert_complete(&got, 1000);
    assert!(rx_stats.recovered > 0, "{rx_stats:?}");

    let rx_port = free_port_pair();
    let rx = RistReceiver::start(&options(Profile::Main, listener(rx_port), secret)).unwrap();
    let tx = RistSender::start(&options(
        Profile::Main,
        caller(rx_port),
        Some("wrong passphrase!"),
    ))
    .unwrap();
    let (got, _, _) = transfer(tx, rx, 300, Duration::from_secs(2)).await;
    // Undecryptable packets must not come out as data.
    assert!(
        got.is_empty(),
        "a wrong passphrase delivered {} payloads",
        got.len()
    );

    let rx_port = free_port_pair();
    let rx = RistReceiver::start(&options(Profile::Main, listener(rx_port), secret)).unwrap();
    let tx = RistSender::start(&options(Profile::Main, caller(rx_port), None)).unwrap();
    let (got, _, _) = transfer(tx, rx, 300, Duration::from_secs(2)).await;
    assert!(
        got.is_empty(),
        "an unencrypted sender delivered {}",
        got.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simple_profile_recovers_losses() {
    let rx_port = free_port_pair();
    let proxy_port = free_port_pair();
    let rx = RistReceiver::start(&options(Profile::Simple, listener(rx_port), None)).unwrap();
    let proxy = LossyProxy::start(proxy_port, rx_port, true, 30).await;
    let tx = RistSender::start(&options(Profile::Simple, caller(proxy_port), None)).unwrap();
    let (got, rx_stats, _) = transfer(tx, rx, 1500, Duration::from_secs(10)).await;
    assert_complete(&got, 1500);
    assert!(proxy.dropped.load(Ordering::Relaxed) > 0);
    assert!(rx_stats.recovered > 0, "{rx_stats:?}");
    assert_eq!(rx_stats.lost, 0, "{rx_stats:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn advanced_profile_and_listening_sender() {
    // The sender listens and the receiver calls it (the reverse direction of the above).
    let port = free_port_pair();
    let tx = RistSender::start(&options(
        Profile::Advanced,
        listener(port),
        Some("advanced psk"),
    ))
    .unwrap();
    let rx = RistReceiver::start(&options(
        Profile::Advanced,
        caller(port),
        Some("advanced psk"),
    ))
    .unwrap();
    // The receiver must reach the sender before data flows.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (got, rx_stats, tx_stats) = transfer(tx, rx, 1000, Duration::from_secs(10)).await;
    assert_complete(&got, 1000);
    assert!(tx_stats.packets > 0, "{tx_stats:?}");
    assert!(rx_stats.peers <= 1, "{rx_stats:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redundant_paths_deliver_once() {
    // Two paths, both carrying every packet (weight 0); one of them loses 1 in 5.
    let a = free_port_pair();
    let b = free_port_pair();
    let proxy_port = free_port_pair();
    let mut rx_opts = options(Profile::Main, listener(a), None);
    rx_opts.peers.push(listener(b));
    let rx = RistReceiver::start(&rx_opts).unwrap();
    let _proxy = LossyProxy::start(proxy_port, b, false, 5).await;
    let mut tx_opts = options(Profile::Main, caller(a), None);
    tx_opts.peers.push(caller(proxy_port));
    let tx = RistSender::start(&tx_opts).unwrap();
    let (got, rx_stats, _) = transfer(tx, rx, 1500, Duration::from_secs(10)).await;
    assert_complete(&got, 1500);
    assert_eq!(rx_stats.lost, 0, "{rx_stats:?}");
}

fn user(name: &str, password: &str) -> SrpUser {
    SrpUser {
        username: name.into(),
        password: password.into(),
    }
}

/// A SRP receiver (listener) that knows `users`, and a sender (caller) that presents `as_user`.
async fn srp_transfer(
    users: &[SrpUser],
    single: Option<SrpUser>,
    as_user: Option<SrpUser>,
    secret: Option<&str>,
    count: u32,
    wait: Duration,
) -> Vec<u32> {
    let rx_port = free_port_pair();
    let mut rx_opts = options(Profile::Main, listener(rx_port), secret);
    rx_opts.srp_users = users.to_vec();
    rx_opts.srp_user = single;
    let rx = RistReceiver::start(&rx_opts).unwrap();
    let mut tx_opts = options(Profile::Main, caller(rx_port), secret);
    tx_opts.srp_user = as_user;
    let tx = RistSender::start(&tx_opts).unwrap();
    transfer(tx, rx, count, wait).await.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn srp_users_with_the_right_credentials_deliver() {
    let users = [user("ann", "ann-password"), user("bob", "bob-password")];
    for who in &users {
        let got = srp_transfer(
            &users,
            None,
            Some(who.clone()),
            None,
            1500,
            Duration::from_secs(10),
        )
        .await;
        assert_complete_from(&got, 1500, 900);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn srp_refuses_wrong_credentials() {
    let users = [user("ann", "ann-password")];
    let wait = Duration::from_secs(3);
    // Wrong password, unknown user, no credentials at all.
    for as_user in [
        Some(user("ann", "not-the-password")),
        Some(user("mallory", "ann-password")),
        None,
    ] {
        let got = srp_transfer(&users, None, as_user.clone(), None, 300, wait).await;
        assert!(
            got.is_empty(),
            "{as_user:?} delivered {} payloads",
            got.len()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn srp_single_user_listener_and_passphrase_together() {
    let ann = user("ann", "ann-password");
    // One user on the listener (librist's single-user mode), together with the PSK.
    let got = srp_transfer(
        &[],
        Some(ann.clone()),
        Some(ann.clone()),
        Some("shared psk value"),
        1500,
        Duration::from_secs(10),
    )
    .await;
    assert_complete_from(&got, 1500, 900);
    let got = srp_transfer(
        &[],
        Some(ann),
        Some(user("ann", "wrong")),
        Some("shared psk value"),
        300,
        Duration::from_secs(3),
    )
    .await;
    assert!(got.is_empty(), "delivered {}", got.len());
}

/// Receives until `wait` is over; the payload numbers delivered.
async fn drain(rx: &mut RistReceiver, wait: Duration) -> Vec<u32> {
    let mut got = Vec::new();
    let mut buf = Vec::new();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let batch = tokio::select! {
            b = rx.recv_batch() => b.unwrap(),
            () = tokio::time::sleep_until(deadline) => break,
        };
        buf.extend_from_slice(&batch);
        let whole = buf.len() / MAX_PAYLOAD * MAX_PAYLOAD;
        for chunk in buf[..whole].chunks(MAX_PAYLOAD) {
            got.push(u32::from_be_bytes(chunk[1..5].try_into().unwrap()));
        }
        buf.drain(..whole);
    }
    got
}

async fn admission_run(profile: Profile, srp: bool, admit: bool) -> (Vec<u32>, PeerEvent) {
    let rx_port = free_port_pair();
    let mut rx_opts = options(profile, listener(rx_port), None);
    rx_opts.admission = true;
    if srp {
        rx_opts.srp_users = vec![user("ann", "ann-password")];
    }
    let mut rx = RistReceiver::start(&rx_opts).unwrap();
    let access = rx.access();
    let mut events = rx.take_events().unwrap();
    let mut tx_opts = options(profile, caller(rx_port), None);
    if srp {
        tx_opts.srp_user = Some(user("ann", "ann-password"));
    }
    let tx = RistSender::start(&tx_opts).unwrap();
    let sender = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(2));
        for i in 0..1500 {
            tick.tick().await;
            tx.send(&payload(i));
        }
        tx.close().await;
    });
    // Nothing is delivered before the decision.
    let event = tokio::time::timeout(Duration::from_secs(10), events.next())
        .await
        .expect("no peer event")
        .unwrap();
    let PeerEvent::Connected { id, .. } = &event else {
        panic!("{event:?}");
    };
    let before = drain(&mut rx, Duration::from_millis(600)).await;
    assert!(
        before.is_empty(),
        "{} payloads before admission",
        before.len()
    );
    if admit {
        access.admit(*id);
    } else {
        access.deny(*id);
    }
    let got = drain(&mut rx, Duration::from_secs(4)).await;
    sender.await.unwrap();
    rx.close().await;
    (got, event)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_holds_data_back_until_the_peer_is_admitted() {
    for profile in [Profile::Main, Profile::Advanced, Profile::Simple] {
        let (got, event) = admission_run(profile, false, true).await;
        let PeerEvent::Connected {
            address, username, ..
        } = event
        else {
            panic!()
        };
        assert!(address.is_some_and(|a| a.ip().is_loopback()), "{profile}");
        assert_eq!(username, None);
        assert!(!got.is_empty(), "{profile}: nothing after admission");
        assert!(got.windows(2).all(|w| w[0] < w[1]), "{profile}: order");
    }
    let (got, _) = admission_run(Profile::Main, false, false).await;
    assert!(got.is_empty(), "a refused peer delivered {}", got.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_event_carries_the_srp_username() {
    let (got, event) = admission_run(Profile::Main, true, true).await;
    let PeerEvent::Connected { username, .. } = event else {
        panic!()
    };
    assert_eq!(username.as_deref(), Some("ann"));
    assert!(!got.is_empty());
}
