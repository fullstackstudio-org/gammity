#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Instant;

use super::*;

/// Raises the soft limit of open files of the test process to the hard limit, once, as the
/// packaged service does (`LimitNOFILE`). The tests share one process and run in parallel, and
/// every libsrt caller has a UDP socket of its own that libsrt closes a while after the caller
/// is gone: the flood test alone holds a few hundred, which together with the other tests
/// exceeds the common default of 1024 and makes their sockets fail (EMFILE: "Connection setup
/// failure", "handshake failed", or a caller that never reaches its listener).
fn raise_fd_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        let limit = getrlimit(Resource::Nofile);
        // An unlimited hard limit (macOS) is not a valid soft limit there: 65536 is plenty.
        let want = limit.maximum.unwrap_or(65_536).min(65_536);
        if limit.current.is_some_and(|current| current < want) {
            let raised = Rlimit {
                current: Some(want),
                maximum: limit.maximum,
            };
            if let Err(e) = setrlimit(Resource::Nofile, raised) {
                eprintln!("cannot raise the limit of open files to {want}: {e}");
            }
        }
    });
}

fn free_port() -> u16 {
    raise_fd_limit();
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn opts(pass: Option<&str>, keylen: u8) -> SrtOptions {
    raise_fd_limit();
    SrtOptions {
        passphrase: pass.map(|p| SrtPassphrase::new(p).unwrap()),
        pbkeylen: keylen,
        local_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    }
}

/// Runs a listener that takes one request; returns the server and what `accept` gave.
async fn serve_one(port: u16, o: SrtOptions) -> (SrtServer, Result<SrtConnection, SrtError>) {
    let mut server = SrtServer::bind(port, &o, None).await.unwrap();
    // Bounded, so a caller that never reaches the listener fails the test instead of hanging it.
    let request = tokio::time::timeout(Duration::from_secs(10), server.next_request())
        .await
        .expect("no caller reached the listener")
        .unwrap();
    let accepted = request.accept().await;
    (server, accepted)
}

#[test]
fn passphrase_is_checked_and_redacted() {
    assert!(SrtPassphrase::new("short").is_err());
    let p = SrtPassphrase::new("0123456789").unwrap();
    assert_eq!(format!("{p:?}"), "SrtPassphrase(***)");
    let o = SrtOptions {
        pbkeylen: 20,
        ..SrtOptions::default()
    };
    assert!(o.validate().is_err());
}

#[test]
fn options_from_config() {
    let input: SrtInput = serde_json::from_value(serde_json::json!({
        "id": "s", "mode": "caller", "host": "example.net", "port": 9000,
        "latency_ms": 300, "passphrase": "0123456789ab", "pbkeylen": 32,
        "streamid": "#!::r=live", "connect_timeout_s": 3
    }))
    .unwrap();
    let o = SrtOptions::from_input(&input).unwrap();
    assert_eq!(o.latency, Duration::from_millis(300));
    assert_eq!(o.pbkeylen, 32);
    assert_eq!(o.streamid.as_deref(), Some("#!::r=live"));
    assert_eq!(o.connect_timeout, Duration::from_secs(3));
    assert!(o.passphrase.is_some());
    assert!(!format!("{o:?}").contains("0123456789ab"));
}

#[test]
fn endpoint_from_config() {
    assert_eq!(
        SrtEndpoint::new(SrtMode::Caller, Some("::1"), 9)
            .unwrap()
            .remote()
            .as_deref(),
        Some("[::1]:9")
    );
    assert!(SrtEndpoint::new(SrtMode::Caller, None, 9).is_err());
    assert!(SrtEndpoint::new(SrtMode::Listener, None, 0).is_err());
}

#[test]
fn reject_codes_are_classified() {
    assert_eq!(
        RejectKind::from_code(ffi::SRT_REJ_BADSECRET),
        RejectKind::BadPassphrase
    );
    assert_eq!(
        RejectKind::from_code(ffi::SRT_REJ_UNSECURE),
        RejectKind::EncryptionMismatch
    );
    assert_eq!(
        RejectKind::from_code(ffi::SRT_REJX_OVERLOAD),
        RejectKind::Busy
    );
    assert!(matches!(
        RejectKind::from_code(ffi::SRT_REJ_VERSION),
        RejectKind::Other(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn caller_and_listener_exchange_data_encrypted() {
    let port = free_port();
    let server = tokio::spawn(serve_one(port, opts(Some("0123456789ab"), 16)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The caller uses AES-256; the listener (which sets no key length) adopts it.
    let mut caller = connect(
        &format!("127.0.0.1:{port}"),
        &opts(Some("0123456789ab"), 32),
    )
    .await
    .unwrap();
    let (_server, accepted) = server.await.unwrap();
    let listener_side = accepted.unwrap();
    for i in 0..20u8 {
        assert_eq!(listener_side.send(&[i; 1316]).unwrap(), Sent::Queued);
    }
    for i in 0..20u8 {
        let got = tokio::time::timeout(Duration::from_secs(3), caller.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.len(), 1316);
        assert_eq!(got[0], i);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn recv_batch_takes_every_ready_message_in_order() {
    let port = free_port();
    let server = tokio::spawn(serve_one(port, opts(None, 16)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut caller = connect(&format!("127.0.0.1:{port}"), &opts(None, 16))
        .await
        .unwrap();
    let (_server, accepted) = server.await.unwrap();
    let sender = accepted.unwrap();
    let total = 200usize;
    for i in 0..total {
        assert_eq!(sender.send(&[i as u8; 1316]).unwrap(), Sent::Queued);
    }
    // Let everything pass the latency buffer, then read in batches.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut got = Vec::new();
    let mut batches = 0;
    while got.len() < total * 1316 {
        let batch = tokio::time::timeout(Duration::from_secs(3), caller.recv_batch())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch.len() % 1316, 0);
        assert!(batch.len() <= MAX_BATCH_MESSAGES * 1316);
        got.extend_from_slice(&batch);
        batches += 1;
    }
    assert!(
        batches < total / 2,
        "{batches} batches for {total} messages"
    );
    for (i, message) in got.chunks(1316).enumerate() {
        assert!(message.iter().all(|&b| b == i as u8), "message {i}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_passphrase_is_reported_on_both_sides() {
    let port = free_port();
    let server = tokio::spawn(serve_one(port, opts(Some("0123456789ab"), 16)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let caller = connect(
        &format!("127.0.0.1:{port}"),
        &opts(Some("ba9876543210"), 16),
    )
    .await;
    assert!(caller.is_err(), "caller must not connect");
    let (_server, listener) = server.await.unwrap();
    assert!(
        matches!(listener, Err(SrtError::Rejected(RejectKind::BadPassphrase))),
        "{listener:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn encryption_mismatch_is_rejected_without_panic() {
    // Caller encrypted, listener not.
    let port = free_port();
    let server = tokio::spawn(serve_one(port, opts(None, 16)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let caller = connect(
        &format!("127.0.0.1:{port}"),
        &opts(Some("0123456789ab"), 16),
    )
    .await;
    assert!(caller.is_err());
    let (_server, listener) = server.await.unwrap();
    assert!(
        matches!(
            listener,
            Err(SrtError::Rejected(RejectKind::EncryptionMismatch))
        ),
        "{listener:?}"
    );

    // Listener encrypted, caller not.
    let port = free_port();
    let server = tokio::spawn(serve_one(port, opts(Some("0123456789ab"), 16)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let caller = connect(&format!("127.0.0.1:{port}"), &opts(None, 16)).await;
    assert!(caller.is_err());
    assert!(matches!(
        server.await.unwrap().1,
        Err(SrtError::Rejected(RejectKind::EncryptionMismatch))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn caller_times_out_without_listener() {
    let port = free_port();
    let o = SrtOptions {
        connect_timeout: Duration::from_millis(500),
        ..opts(None, 16)
    };
    let started = Instant::now();
    let r = connect(&format!("127.0.0.1:{port}"), &o).await;
    assert!(matches!(r, Err(SrtError::Timeout)), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn listener_refuses_callers_beyond_max_peers() {
    let mut server = SrtServer::bind(0, &opts(None, 16), Some(1)).await.unwrap();
    let remote = format!("127.0.0.1:{}", server.local_addr().port());
    let first = connect(&remote, &opts(None, 16)).await.unwrap();
    let accepted = server.next_request().await.unwrap().accept().await.unwrap();
    let second = connect(&remote, &opts(None, 16)).await;
    assert!(
        matches!(second, Err(SrtError::Rejected(RejectKind::Busy))),
        "{second:?}"
    );
    let refused = server.next_request().await.unwrap();
    assert_eq!(refused.check(), Err(RejectKind::Busy));
    // Once the first connection is gone a new caller gets in.
    drop(accepted);
    drop(first);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let third = connect(&remote, &opts(None, 16)).await;
    assert!(third.is_ok(), "{third:?}");
}

/// A listener whose hook decides by stream id: refuses with a reject code, and sets a
/// passphrase per caller (the listener itself has none).
#[tokio::test(flavor = "multi_thread")]
async fn a_handshake_hook_refuses_callers_and_sets_a_passphrase_per_caller() {
    let hook: HandshakeHook = Arc::new(|info: &HandshakeInfo<'_>| match info.stream_id {
        Some("alice") => Handshake::Accept {
            passphrase: Some(SrtPassphrase::new("alice-passphrase-0123").unwrap()),
        },
        Some("bob") => Handshake::Accept {
            passphrase: Some(SrtPassphrase::new("bob-passphrase-456789").unwrap()),
        },
        _ => Handshake::Reject(ffi::SRT_REJX_UNAUTHORIZED),
    });
    let mut server = SrtServer::bind_with_hook(0, &opts(None, 16), None, Some(hook))
        .await
        .unwrap();
    let remote = format!("127.0.0.1:{}", server.local_addr().port());
    let caller_with_len = |sid: &str, pass: &str, len: u8| SrtOptions {
        streamid: Some(sid.to_owned()),
        ..opts(Some(pass), len)
    };
    let caller = |sid: &str, pass: &str| caller_with_len(sid, pass, 32);
    // Each caller connects with its own passphrase.
    let mut alice = connect(&remote, &caller("alice", "alice-passphrase-0123"))
        .await
        .unwrap();
    let alice_side = server.next_request().await.unwrap().accept().await.unwrap();
    let bob = connect(&remote, &caller("bob", "bob-passphrase-456789"))
        .await
        .unwrap();
    let _bob_side = server.next_request().await.unwrap().accept().await.unwrap();
    alice_side.send(&[7; 1316]).unwrap();
    let got = tokio::time::timeout(Duration::from_secs(3), alice.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got[0], 7);
    drop(bob);
    // Another caller's passphrase does not work.
    let wrong = connect(&remote, &caller("alice", "bob-passphrase-456789")).await;
    assert!(
        matches!(wrong, Err(SrtError::Rejected(RejectKind::BadPassphrase))),
        "{wrong:?}"
    );
    // An unknown stream id is refused with the code of the hook.
    let refused = connect(&remote, &caller("mallory", "alice-passphrase-0123")).await;
    assert!(
        matches!(refused, Err(SrtError::Rejected(RejectKind::Unauthorized))),
        "{refused:?}"
    );
    // A caller with the right stream id and NO passphrase is refused: the hook's passphrase
    // makes encryption mandatory for that caller.
    let plain = SrtOptions {
        streamid: Some("alice".into()),
        ..opts(None, 16)
    };
    let unencrypted = connect(&remote, &plain).await;
    assert!(
        matches!(
            unencrypted,
            Err(SrtError::Rejected(RejectKind::EncryptionMismatch))
        ),
        "{unencrypted:?}"
    );
    // The key length is the caller's choice, and the connection says which one it runs with.
    assert_eq!(alice_side.key_len(), Some(32));
    let weak = connect(
        &remote,
        &caller_with_len("alice", "alice-passphrase-0123", 16),
    )
    .await
    .unwrap();
    let weak_side = loop {
        let r = server.next_request().await.unwrap();
        if r.check().is_ok() {
            break r.accept().await.unwrap();
        }
    };
    assert_eq!(weak_side.key_len(), Some(16));
    drop(weak);
    // No stream id at all is refused too.
    let none = connect(&remote, &opts(Some("alice-passphrase-0123"), 32)).await;
    assert!(matches!(none, Err(SrtError::Rejected(_))), "{none:?}");
}

/// Callers the hook refuses are not reported to the owner, so a flood of them cannot push the
/// connection of a real caller out of the queue.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_refused_callers_does_not_hide_a_real_one() {
    let hook: HandshakeHook = Arc::new(|info: &HandshakeInfo<'_>| match info.stream_id {
        Some("good") => Handshake::Accept {
            passphrase: Some(SrtPassphrase::new("good-passphrase-0123").unwrap()),
        },
        _ => Handshake::Reject(ffi::SRT_REJX_UNAUTHORIZED),
    });
    let mut server = SrtServer::bind_with_hook(0, &opts(None, 16), None, Some(hook))
        .await
        .unwrap();
    let remote = format!("127.0.0.1:{}", server.local_addr().port());
    // Far more refused callers than the queue holds (64), all while nobody reads it.
    let mut flood = Vec::new();
    for i in 0..300 {
        let remote = remote.clone();
        flood.push(tokio::spawn(async move {
            let o = SrtOptions {
                streamid: Some(format!("bad{i}")),
                connect_timeout: Duration::from_secs(5),
                ..opts(None, 16)
            };
            connect(&remote, &o).await.is_err()
        }));
    }
    for f in flood {
        assert!(f.await.unwrap(), "a refused caller got in");
    }
    let good = SrtOptions {
        streamid: Some("good".into()),
        ..opts(Some("good-passphrase-0123"), 32)
    };
    let _caller = connect(&remote, &good).await.unwrap();
    let request = tokio::time::timeout(Duration::from_secs(3), server.next_request())
        .await
        .unwrap()
        .unwrap();
    assert!(
        request.check().is_ok(),
        "the real caller is the first thing reported"
    );
    assert_eq!(request.stream_id().as_deref(), Some("good"));
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_close_ends_recv_and_closed() {
    let mut server = SrtServer::bind(0, &opts(None, 16), None).await.unwrap();
    let remote = format!("127.0.0.1:{}", server.local_addr().port());
    let caller = connect(&remote, &opts(None, 16)).await.unwrap();
    let mut accepted = server.next_request().await.unwrap().accept().await.unwrap();
    assert_eq!(accepted.stream_id(), None);
    drop(caller);
    let got = tokio::time::timeout(Duration::from_secs(3), accepted.recv())
        .await
        .unwrap();
    assert!(got.is_none());
    tokio::time::timeout(Duration::from_secs(1), accepted.closed())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_id_and_stats_are_reported() {
    let mut server = SrtServer::bind(0, &opts(None, 16), None).await.unwrap();
    let remote = format!("127.0.0.1:{}", server.local_addr().port());
    let o = SrtOptions {
        streamid: Some("#!::r=live/test".into()),
        ..opts(None, 16)
    };
    let caller = connect(&remote, &o).await.unwrap();
    let mut accepted = server.next_request().await.unwrap().accept().await.unwrap();
    assert_eq!(accepted.stream_id().as_deref(), Some("#!::r=live/test"));
    for i in 0..50u8 {
        caller.send(&[i; 1316]).unwrap();
    }
    for _ in 0..50 {
        tokio::time::timeout(Duration::from_secs(3), accepted.recv())
            .await
            .unwrap()
            .unwrap();
    }
    let rx = accepted.stats().unwrap();
    assert!(rx.rx_packets >= 50, "{rx:?}");
    assert!(rx.rx_bytes >= 50 * 1316, "{rx:?}");
    let tx = caller.stats().unwrap();
    assert!(tx.tx_packets >= 50, "{tx:?}");
    assert!(tx.rtt.is_some(), "{tx:?}");
}

#[test]
fn filter_and_bandwidth_options_are_validated() {
    let output: SrtOutput = serde_json::from_value(serde_json::json!({
        "id": "o", "mode": "caller", "host": "example.net", "port": 9000,
        "packetfilter": "fec,cols:10,rows:5", "inputbw_kbps": 8000, "oheadbw": 30,
        "statsout_s": 5
    }))
    .unwrap();
    let o = SrtOptions::from_output(&output).unwrap();
    assert_eq!(o.packetfilter.as_deref(), Some("fec,cols:10,rows:5"));
    assert_eq!(o.inputbw_kbps, Some(8000));
    assert_eq!(o.oheadbw, Some(30));
    assert_eq!(o.statsout, Some(Duration::from_secs(5)));
    assert_eq!(o.stats_label.as_deref(), Some("o"));

    let bad = |o: SrtOptions| assert!(o.validate().is_err(), "{o:?}");
    bad(SrtOptions {
        packetfilter: Some("fec,cols".into()),
        ..SrtOptions::default()
    });
    bad(SrtOptions {
        oheadbw: Some(4),
        ..SrtOptions::default()
    });
    bad(SrtOptions {
        maxbw_kbps: Some(10_000),
        oheadbw: Some(25),
        ..SrtOptions::default()
    });
    bad(SrtOptions {
        maxbw_kbps: Some(0),
        ..SrtOptions::default()
    });
}

#[test]
fn libsrt_rejects_an_unknown_filter_type() {
    let o = SrtOptions {
        packetfilter: Some("nosuchfilter,a:1".into()),
        ..SrtOptions::default()
    };
    assert!(matches!(o.socket(true), Err(SrtError::Invalid(_))));
    let o = SrtOptions {
        packetfilter: Some("fec,cols:10,rows:5".into()),
        maxbw_kbps: Some(20_000),
        ..SrtOptions::default()
    };
    assert!(o.socket(true).is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn fec_filter_connects_and_counts_filter_packets() {
    let port = free_port();
    let fec = |o: SrtOptions| SrtOptions {
        packetfilter: Some("fec,cols:4,rows:2".into()),
        statsout: Some(Duration::from_millis(1)),
        stats_label: Some("fec-test".into()),
        ..o
    };
    let server = tokio::spawn(serve_one(port, fec(opts(None, 16))));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut caller = connect(&format!("127.0.0.1:{port}"), &fec(opts(None, 16)))
        .await
        .unwrap();
    let (_server, accepted) = server.await.unwrap();
    let sender = accepted.unwrap();
    for i in 0..64u8 {
        assert_eq!(sender.send(&[i; 1316]).unwrap(), Sent::Queued);
    }
    for i in 0..64u8 {
        let got = tokio::time::timeout(Duration::from_secs(3), caller.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got[0], i);
    }
    // FEC adds control packets: 64 packets in 4x2 groups give at least 8 row packets.
    let tx = sender.stats().unwrap();
    assert!(tx.tx_filter_extra >= 8, "{tx:?}");
    let rx = caller.stats().unwrap();
    assert!(rx.rx_filter_extra >= 8, "{rx:?}");
    assert!(tx.to_json()["tx_filter_extra"].as_u64().unwrap() >= 8);
}

fn ifa(name: &str, ip: &str, index: u32) -> ifaddr::IfAddr {
    ifaddr::IfAddr {
        name: name.to_owned(),
        ip: ip.parse().unwrap(),
        index,
    }
}

fn sample_interfaces() -> Vec<ifaddr::IfAddr> {
    vec![
        ifa("eth0", "192.0.2.10", 2),
        ifa("lo", "127.0.0.1", 1),
        ifa("eth0", "192.0.2.11", 2),
        ifa("eth0", "2001:db8::10", 2),
        ifa("eth0", "fe80::1", 2),
        ifa("lo", "::1", 1),
    ]
}

#[test]
fn an_interface_resolves_to_all_its_addresses() {
    let list = sample_interfaces();
    let ips = |v, ll| select_addrs(&list, "eth0", v, ll).unwrap();
    let v4: Vec<IpAddr> = vec!["192.0.2.10".parse().unwrap(), "192.0.2.11".parse().unwrap()];
    // The default (v4) is what an interface name always did.
    assert_eq!(ips(SrtIpVersion::V4, false).ips, v4);
    assert_eq!(ips(SrtIpVersion::V4, true).ips, v4);
    // v6: global addresses only, the link-local one on request, with its scope.
    let v6 = ips(SrtIpVersion::V6, false);
    assert_eq!(v6.ips, vec!["2001:db8::10".parse::<IpAddr>().unwrap()]);
    let v6ll = ips(SrtIpVersion::V6, true);
    assert_eq!(v6ll.ips.len(), 2);
    assert_eq!(v6ll.scope, 2);
    let both = ips(SrtIpVersion::Both, true);
    assert_eq!(both.ips.len(), 4);
    assert_eq!(&both.ips[..2], &v4[..]);
    let e = select_addrs(&list, "eth9", SrtIpVersion::V4, false).unwrap_err();
    assert!(e.to_string().contains("not found or has no IPv4 address"));
    // `both` on an interface without IPv6 is just its IPv4 addresses.
    let plain = vec![ifa("eth1", "192.0.2.50", 3)];
    assert_eq!(
        select_addrs(&plain, "eth1", SrtIpVersion::Both, false)
            .unwrap()
            .ips
            .len(),
        1
    );
    let e = select_addrs(&plain, "eth1", SrtIpVersion::V6, false).unwrap_err();
    assert!(e.to_string().contains("has no global IPv6 address"));
    assert!(interface_ipv4s("no-such-if0").is_err());
}

#[test]
fn link_local_addresses_are_recognised() {
    assert!(is_link_local_v6(&"fe80::1".parse().unwrap()));
    assert!(is_link_local_v6(&"febf::1".parse().unwrap()));
    assert!(!is_link_local_v6(&"fec0::1".parse().unwrap()));
    assert!(!is_link_local_v6(&"2001:db8::1".parse().unwrap()));
    assert!(!is_link_local_v6(&"127.0.0.1".parse().unwrap()));
}

/// A listener on `::1` takes a caller on `::1`, and reports its address as `[::1]:port`.
/// Skipped where the machine has no IPv6 loopback.
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_serves_ipv6_loopback() {
    let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    if std::net::UdpSocket::bind((v6, 0)).is_err() {
        eprintln!("no IPv6 loopback, skipped");
        return;
    }
    let o = SrtOptions {
        local_ip: Some(v6),
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    };
    let mut server = SrtServer::bind(0, &o, None).await.unwrap();
    let addr = server.local_addr();
    assert!(addr.is_ipv6(), "{addr}");
    assert!(addr.to_string().starts_with("[::1]:"), "{addr}");
    let copts = o.clone();
    let caller =
        tokio::spawn(async move { connect(&format!("[::1]:{}", addr.port()), &copts).await });
    let sender = server.next_request().await.unwrap().accept().await.unwrap();
    let mut caller = caller.await.unwrap().unwrap();
    sender.send(&[7; 1316]).unwrap();
    let got = tokio::time::timeout(Duration::from_secs(3), caller.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.len(), 1316);
}

/// Two IPv6 listeners (`::1` and a second address is not available everywhere), so this
/// checks a listener list with an IPv4 and an IPv6 address on one port.
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_serves_ipv4_and_ipv6_loopback_on_one_port() {
    if std::net::UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("no IPv6 loopback, skipped");
        return;
    }
    let ips = vec![
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];
    let o = SrtOptions {
        listen_ips: ips.clone(),
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    };
    let mut server = SrtServer::bind(0, &o, None).await.unwrap();
    let port = server.local_addr().port();
    let bound: Vec<IpAddr> = server.local_addrs().iter().map(SocketAddr::ip).collect();
    assert_eq!(bound, ips);
    assert!(server.local_addrs().iter().all(|a| a.port() == port));
    for target in [format!("127.0.0.1:{port}"), format!("[::1]:{port}")] {
        let t = target.clone();
        let caller =
            tokio::spawn(
                async move { connect(&t, &SrtOptions::default()).await.map(|c| c.peer()) },
            );
        let _conn = server.next_request().await.unwrap().accept().await.unwrap();
        assert!(caller.await.unwrap().is_ok(), "caller to {target}");
    }
}

/// A listener bound to the link-local address of a real interface (with its scope id) takes
/// a caller that connects to the scoped address. Linux only: it needs an interface with an
/// `fe80::` address (skipped when there is none).
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_serves_a_link_local_address_with_its_scope() {
    let Some(found) = ifaddr::list()
        .unwrap()
        .into_iter()
        .find(|a| a.name != "lo" && is_link_local_v6(&a.ip))
    else {
        eprintln!("no interface with a link-local IPv6 address, skipped");
        return;
    };
    let addrs = interface_listen_addrs(&found.name, SrtIpVersion::V6, true).unwrap();
    assert_eq!(addrs.scope, found.index);
    assert!(addrs.ips.iter().any(is_link_local_v6));
    let o = SrtOptions {
        listen_ips: addrs.ips.clone(),
        listen_scope: addrs.scope,
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    };
    let mut server = SrtServer::bind(0, &o, None).await.unwrap();
    let port = server.local_addr().port();
    let bound = server.local_addrs().to_vec();
    assert_eq!(bound.len(), addrs.ips.len());
    let ll = bound
        .iter()
        .find(|a| is_link_local_v6(&a.ip()))
        .expect("a link-local address is bound");
    // The bound address shows its scope: `[fe80::..%index]:port`.
    let shown = ll.to_string();
    assert!(shown.starts_with("[fe80:"), "{shown}");
    assert!(
        shown.contains(&format!("%{}]:{port}", found.index)),
        "{shown}"
    );
    let target = shown.clone();
    let caller = tokio::spawn(async move { connect(&target, &SrtOptions::default()).await });
    let sender = server.next_request().await.unwrap().accept().await.unwrap();
    let mut caller = caller.await.unwrap().unwrap();
    sender.send(&[3; 1316]).unwrap();
    let got = tokio::time::timeout(Duration::from_secs(3), caller.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.len(), 1316);
}

/// One listener per address, same port: a caller reaches the server on either of them.
/// Linux only: the whole 127.0.0.0/8 answers there, macOS has just 127.0.0.1.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_serves_every_address_on_one_port() {
    let ips = vec![
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
    ];
    let o = SrtOptions {
        listen_ips: ips.clone(),
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    };
    let mut server = SrtServer::bind(0, &o, None).await.unwrap();
    let port = server.local_addr().port();
    let bound: Vec<IpAddr> = server.local_addrs().iter().map(SocketAddr::ip).collect();
    assert_eq!(bound, ips);
    assert!(server.local_addrs().iter().all(|a| a.port() == port));
    for ip in ips {
        // The caller keeps its connection until the server has taken it: a caller that hangs
        // up at once may be gone before the listener accepts it (under load), and the server
        // then sees a failed handshake instead.
        let caller =
            tokio::spawn(
                async move { connect(&format!("{ip}:{port}"), &SrtOptions::default()).await },
            );
        let request = tokio::time::timeout(Duration::from_secs(10), server.next_request())
            .await
            .unwrap_or_else(|_| panic!("no caller to {ip} reached the server"))
            .unwrap();
        let _conn = request.accept().await.unwrap();
        let called = caller.await.unwrap();
        assert!(called.is_ok(), "caller to {ip}: {called:?}");
    }
}
