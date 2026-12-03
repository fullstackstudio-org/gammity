//! SRT bonding over two loopback paths, each through a UDP proxy that can be cut (100 % loss
//! in both directions): `broadcast` must deliver every message across the cut, `backup` must
//! fail over to the standby path.

#![allow(clippy::unwrap_used)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gammity_srt::{
    BondMode, BondPath, PathState, Sent, SrtConnection, SrtOptions, SrtServer, connect_bonded,
};
use tokio::net::UdpSocket;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn opts() -> SrtOptions {
    SrtOptions {
        latency: Duration::from_millis(200),
        connect_timeout: Duration::from_secs(2),
        peer_idle_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    }
}

/// A UDP proxy for one path: forwards datagrams between one client and `target`; `cut`
/// drops everything in both directions.
struct Proxy {
    port: u16,
    cut: Arc<AtomicBool>,
}

async fn proxy(target: SocketAddr) -> Proxy {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    back.connect(target).await.unwrap();
    let port = front.local_addr().unwrap().port();
    let cut = Arc::new(AtomicBool::new(false));
    let client: Arc<std::sync::Mutex<Option<SocketAddr>>> = Arc::default();
    {
        let (front, back, cut, client) = (
            Arc::clone(&front),
            Arc::clone(&back),
            Arc::clone(&cut),
            Arc::clone(&client),
        );
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                let Ok((n, from)) = front.recv_from(&mut buf).await else {
                    continue;
                };
                *client.lock().unwrap() = Some(from);
                if !cut.load(Ordering::Relaxed) {
                    let _ = back.send(&buf[..n]).await;
                }
            }
        });
    }
    {
        let cut = Arc::clone(&cut);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                // A datagram sent before the target listens draws an ICMP "port unreachable",
                // which a connected UDP socket reports on its next receive: not fatal.
                let Ok(n) = back.recv(&mut buf).await else {
                    continue;
                };
                let to = *client.lock().unwrap();
                if let Some(to) = to
                    && !cut.load(Ordering::Relaxed)
                {
                    let _ = front.send_to(&buf[..n], to).await;
                }
            }
        });
    }
    Proxy { port, cut }
}

/// A bonded listener on two ports, and a bonded caller reaching each port through a proxy.
async fn setup(mode: BondMode) -> (SrtConnection, SrtConnection, Vec<Proxy>) {
    let ports = [free_port(), free_port()];
    let listen: Vec<BondPath> = ports
        .iter()
        .map(|p| BondPath {
            host: None,
            port: *p,
            local_ips: vec![LOCALHOST],
            local_scope: 0,
            weight: 0,
        })
        .collect();
    let mut server = SrtServer::bind_bonded(mode, &listen, &opts(), Some(1), None, None)
        .await
        .unwrap();
    let mut proxies = Vec::new();
    for p in ports {
        proxies.push(proxy(SocketAddr::new(LOCALHOST, p)).await);
    }
    let call: Vec<BondPath> = proxies
        .iter()
        .enumerate()
        .map(|(i, p)| BondPath {
            host: Some("127.0.0.1".into()),
            port: p.port,
            local_ips: Vec::new(),
            local_scope: 0,
            // Path 0 is the main path in backup mode.
            weight: if i == 0 { 10 } else { 5 },
        })
        .collect();
    let caller = tokio::spawn(async move { connect_bonded(mode, &call, &opts()).await });
    let request = tokio::time::timeout(Duration::from_secs(5), server.next_request())
        .await
        .unwrap()
        .unwrap();
    let receiver = request.accept().await.unwrap();
    let sender = caller.await.unwrap().unwrap();
    // Wait until both links are up on both sides.
    for _ in 0..100 {
        let up = |c: &SrtConnection| {
            c.paths()
                .iter()
                .filter(|p| matches!(p.state, PathState::Active | PathState::Standby))
                .count()
        };
        if up(&sender) == 2 && up(&receiver) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The group is handed out once, however its links arrived.
    let extra = tokio::time::timeout(Duration::from_millis(500), server.next_request()).await;
    assert!(extra.is_err(), "the group was handed out twice");
    std::mem::forget(server);
    (sender, receiver, proxies)
}

/// Sends numbered messages every 2 ms for `total`, cutting `proxies[cut]` after `cut_at`.
/// Returns the sequence numbers received, in order.
async fn run(
    sender: SrtConnection,
    mut receiver: SrtConnection,
    proxies: &[Proxy],
    cut: usize,
    cut_at: Duration,
    total: Duration,
) -> (Vec<u32>, u32, SrtConnection) {
    let start = tokio::time::Instant::now();
    let cut_flag = Arc::clone(&proxies[cut].cut);
    let send = tokio::spawn(async move {
        let mut seq = 0u32;
        let mut tick = tokio::time::interval(Duration::from_millis(2));
        while start.elapsed() < total {
            tick.tick().await;
            if start.elapsed() >= cut_at {
                cut_flag.store(true, Ordering::Relaxed);
            }
            let mut msg = vec![0u8; 1316];
            msg[..4].copy_from_slice(&seq.to_be_bytes());
            assert_eq!(sender.send(&msg).unwrap(), Sent::Queued);
            seq += 1;
        }
        (seq, sender)
    });
    let mut got = Vec::new();
    let deadline = start + total + Duration::from_secs(1);
    loop {
        let msg = tokio::select! {
            m = receiver.recv() => m,
            () = tokio::time::sleep_until(deadline) => break,
        };
        let Some(msg) = msg else { break };
        got.push(u32::from_be_bytes(msg[..4].try_into().unwrap()));
    }
    let (sent, sender) = send.await.unwrap();
    // The receiver stays connected (and keeps reading) for the rest of the test.
    tokio::spawn(async move { while receiver.recv().await.is_some() {} });
    (got, sent, sender)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broadcast_survives_a_cut_path_without_a_gap() {
    let (sender, receiver, proxies) = setup(BondMode::Broadcast).await;
    assert_eq!(sender.bonding(), Some(BondMode::Broadcast));
    let paths = receiver.paths();
    assert_eq!(paths.len(), 2, "{paths:?}");
    let mut seen: Vec<usize> = paths.iter().filter_map(|p| p.path).collect();
    seen.sort_unstable();
    assert_eq!(seen, vec![0, 1], "{paths:?}");

    // Path 0 dies after 1 s; the run lasts long enough for its link to break (idle timeout).
    let (got, sent, sender) = run(
        sender,
        receiver,
        &proxies,
        0,
        Duration::from_secs(1),
        Duration::from_secs(5),
    )
    .await;
    let expected: Vec<u32> = (0..sent).collect();
    let missing = sent as usize - got.len();
    assert!(got.len() > 1500, "only {} of {sent} messages", got.len());
    assert_eq!(
        &got[..],
        &expected[..got.len()],
        "a gap or reordering ({missing} missing)"
    );
    // The receiver stopped at the deadline: the tail may still be in flight, nothing more.
    assert!(
        missing < 150,
        "{missing} of {sent} messages missing at the end"
    );
    // The sender's view: path 1 still carrying; libsrt gives path 0 up once it has been
    // silent for the idle timeout and 16 timer expirations (some seconds).
    let state_of = |c: &SrtConnection, path: usize| {
        c.paths()
            .iter()
            .find(|p| p.path == Some(path))
            .map(|p| p.state)
    };
    assert_eq!(state_of(&sender, 1), Some(PathState::Active));
    let mut gone = false;
    for _ in 0..300 {
        if !matches!(state_of(&sender, 0), Some(PathState::Active)) {
            gone = true;
            break;
        }
        let _ = sender.send(&[0x47; 188]);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        gone,
        "path 0 never left the active state: {:?}",
        sender.paths()
    );
    // The path comes back: the caller connects its link again.
    proxies[0].cut.store(false, Ordering::Relaxed);
    let mut back = false;
    for _ in 0..200 {
        if state_of(&sender, 0) == Some(PathState::Active) {
            back = true;
            break;
        }
        let _ = sender.send(&[0x47; 188]);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(back, "path 0 did not come back: {:?}", sender.paths());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_fails_over_to_the_standby_path() {
    let (sender, receiver, proxies) = setup(BondMode::Backup).await;
    // Before the cut: path 0 (weight 10) carries, path 1 stands by.
    for _ in 0..50 {
        if sender
            .paths()
            .iter()
            .any(|p| p.path == Some(0) && p.state == PathState::Active)
        {
            break;
        }
        // Backup links only become active once data flows.
        let _ = sender.send(&[0x47; 188]);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut receiver = receiver;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(300), receiver.recv()).await
    {
    }
    let before = sender.paths();
    assert!(
        before
            .iter()
            .any(|p| p.path == Some(0) && p.state == PathState::Active),
        "{before:?}"
    );
    assert!(
        before
            .iter()
            .any(|p| p.path == Some(1) && p.state == PathState::Standby),
        "{before:?}"
    );

    let (got, sent, sender) = run(
        sender,
        receiver,
        &proxies,
        0,
        Duration::from_secs(1),
        Duration::from_secs(5),
    )
    .await;
    let after = sender.paths();
    assert!(
        after
            .iter()
            .any(|p| p.path == Some(1) && p.state == PathState::Active),
        "{after:?}"
    );
    // Data keeps arriving after the cut (1 s = message 500) over the backup path, in order.
    assert!(
        got.iter().filter(|s| **s > 1000).count() > 500,
        "no failover: {} messages of {sent}, last {:?}",
        got.len(),
        got.last()
    );
    assert!(got.windows(2).all(|w| w[0] < w[1]), "out of order");
    let missing = sent as usize - got.len();
    eprintln!("backup failover: {missing} of {sent} messages missing");
}

/// A bonded listener on two IPv6 loopback paths and a caller reaching both over IPv6.
/// Skipped where the machine has no IPv6 loopback.
#[tokio::test(flavor = "multi_thread")]
async fn bonding_works_over_ipv6_paths() {
    if std::net::UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("no IPv6 loopback, skipped");
        return;
    }
    let v6: IpAddr = "::1".parse().unwrap();
    let ports = [free_port(), free_port()];
    let listen: Vec<BondPath> = ports
        .iter()
        .map(|p| BondPath {
            host: None,
            port: *p,
            local_ips: vec![v6],
            local_scope: 0,
            weight: 0,
        })
        .collect();
    let mut server =
        SrtServer::bind_bonded(BondMode::Broadcast, &listen, &opts(), Some(1), None, None)
            .await
            .unwrap();
    assert!(server.local_addrs().iter().all(SocketAddr::is_ipv6));
    let call: Vec<BondPath> = ports
        .iter()
        .map(|p| BondPath {
            host: Some("::1".into()),
            port: *p,
            local_ips: Vec::new(),
            local_scope: 0,
            weight: 0,
        })
        .collect();
    let caller =
        tokio::spawn(async move { connect_bonded(BondMode::Broadcast, &call, &opts()).await });
    let request = tokio::time::timeout(Duration::from_secs(5), server.next_request())
        .await
        .unwrap()
        .unwrap();
    let mut receiver = request.accept().await.unwrap();
    let sender = caller.await.unwrap().unwrap();
    assert_eq!(sender.send(&[9; 1316]).unwrap(), Sent::Queued);
    let got = tokio::time::timeout(Duration::from_secs(3), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.len(), 1316);
    std::mem::forget(server);
}
