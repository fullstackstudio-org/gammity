#![allow(clippy::unwrap_used)]

use super::*;

fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn opts(pass: Option<&str>, keylen: u8) -> SrtOptions {
    SrtOptions {
        passphrase: pass.map(|p| SrtPassphrase::new(p).unwrap()),
        pbkeylen: keylen,
        local_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    }
}

/// Runs a listener that accepts one request; returns the server (accepted connections live
/// only as long as their listener) and what `accept` gave.
async fn serve_one(port: u16, o: SrtOptions) -> (SrtServer, Result<SrtConnection, SrtError>) {
    let mut server = SrtServer::bind(port, &o).await.unwrap();
    let request = server.next_request().await.unwrap();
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
fn reject_messages_are_classified() {
    assert_eq!(
        RejectKind::from_message("Rejected: wrong password"),
        RejectKind::BadPassphrase
    );
    assert_eq!(
        RejectKind::from_message("Password required or unexpected"),
        RejectKind::BadPassphrase
    );
    assert_eq!(
        RejectKind::from_message(
            "Remote rejected connection: The server is too heavily loaded, or you have \
             exceeded credits for accessing the service and the resource"
        ),
        RejectKind::Busy
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn caller_and_listener_exchange_data_encrypted() {
    let port = free_port();
    let server = tokio::spawn(serve_one(port, opts(Some("0123456789ab"), 16)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The caller uses AES-256; the listener adopts it (a mismatch used to panic srt-tokio).
    let mut caller = connect(
        &format!("127.0.0.1:{port}"),
        &opts(Some("0123456789ab"), 32),
    )
    .await
    .unwrap();
    let (_server, accepted) = server.await.unwrap();
    let mut listener_side = accepted.unwrap();
    for i in 0..20u8 {
        listener_side
            .send(Bytes::from(vec![i; 1316]))
            .await
            .unwrap();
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
    // Caller encrypted, listener not: srt-tokio's handshake would hit `unimplemented!`.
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
        Err(SrtError::Rejected(RejectKind::NoKeyLength))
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
