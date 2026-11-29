//! Idle SRT listeners must not keep libsrt's receive workers busy (one `SRT:RcvQ:w` thread
//! per bound port). Linux only: it counts thread wake-ups in `/proc/self/task`.
//!
//! This is its own test binary (own process), so no other test's sockets share the counted
//! threads.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use gammity_srt::{Sent, SrtOptions, SrtServer, connect};

const LISTENERS: usize = 4;

/// Sum of voluntary context switches of all libsrt receive workers in this process.
fn rcvq_wakeups() -> (usize, u64) {
    let mut threads = 0;
    let mut total = 0;
    for task in std::fs::read_dir("/proc/self/task").unwrap() {
        let dir = task.unwrap().path();
        let Ok(comm) = std::fs::read_to_string(dir.join("comm")) else {
            continue;
        };
        if !comm.starts_with("SRT:RcvQ") {
            continue;
        }
        let Ok(status) = std::fs::read_to_string(dir.join("status")) else {
            continue;
        };
        if let Some(n) = status
            .lines()
            .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
        {
            threads += 1;
            total += n.trim().parse::<u64>().unwrap();
        }
    }
    (threads, total)
}

fn opts() -> SrtOptions {
    SrtOptions {
        local_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_listeners_do_not_spin_and_still_accept_at_once() {
    let mut servers = Vec::new();
    for _ in 0..LISTENERS {
        servers.push(SrtServer::bind(0, &opts(), None).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (threads, before) = rcvq_wakeups();
    assert_eq!(threads, LISTENERS, "one receive worker per bound port");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (_, after) = rcvq_wakeups();
    let per_listener = (after - before) / LISTENERS as u64;
    // Upstream libsrt wakes an idle worker every kernel tick (hundreds per second); patched
    // it only wakes on a packet, a wake-up or a 1 s safety timeout.
    assert!(
        per_listener <= 10,
        "idle receive worker woke up {per_listener} times in 1 s"
    );

    // A caller is still served without delay by a worker that was idle.
    let port = servers[0].local_addr().port();
    let started = Instant::now();
    let caller = tokio::spawn(async move {
        connect(&format!("127.0.0.1:{port}"), &opts())
            .await
            .unwrap()
    });
    let request = servers[0].next_request().await.unwrap();
    let accepted = request.accept().await.unwrap();
    let mut caller = caller.await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "handshake took {:?}",
        started.elapsed()
    );
    assert_eq!(accepted.send(&[7; 1316]).unwrap(), Sent::Queued);
    let got = tokio::time::timeout(Duration::from_secs(2), caller.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.len(), 1316);
}
