#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

use gammity_config::ConfigStore;
use gammity_core::{SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig, TaskTracker};
use gammity_srt::{RejectKind, SrtError, SrtOptions, SrtPassphrase};
use proptest::prelude::*;

use super::*;
use crate::peer::auth::{KeySlot, LINK, Secrets, SigningKeys};

const KEY: &str = "link-key-for-peer-edge-0123456789abcdef-1";
const KEY_B: &str = "link-key-for-peer-other-0123456789abcdef-2";
const PREVIOUS: &str = "link-key-before-the-rotation-0123456789ab-3";
const NOW: u64 = 1_800_000_000_000;
const ADDRESS: &str = "127.0.0.1:41000";

fn keys(secret: &str) -> SigningKeys {
    SigningKeys::single(LINK, secret.as_bytes())
}

fn nonce(n: u64) -> String {
    format!("{n:032x}")
}

/// A signed stream id of `peer` for `stream`, as the pull of the subscriber makes it.
fn id(secret: &str, audience: &str, stream: &str, peer: &str, ts: u64, n: u64) -> String {
    SrtStreamId::signed(
        &keys(secret),
        KeySlot::Current,
        audience,
        stream,
        peer,
        ts,
        &nonce(n),
    )
    .unwrap()
}

fn info<'a>(text: Option<&'a str>, from: &str) -> HandshakeInfo<'a> {
    HandshakeInfo {
        peer: Some(from.parse::<SocketAddr>().unwrap()),
        stream_id: text,
    }
}

/// A publisher `pub` with the peers `edge` (everything), `other` (only from 10.0.0.0/8),
/// `meta` (no TS share), `one` (a single pull at a time) and `off` (disabled), and the
/// streams `ch1` (offered by a `link` output) and `private` (not offered).
fn publisher(extra_link: &str) -> LinkPublisher {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gammity-link-srt-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    let input = r#"{ "type": "udp", "id": "u", "address": "239.255.0.1", "port": 1234 }"#;
    std::fs::write(
        &path,
        format!(
            r#"{{ "version": 1, "settings": {{ "data_dir": "{}" }},
                "http": {{ "listeners": [{{ "bind": "127.0.0.1:8000", "roles": ["api", "link"] }}] }},
                "link": {{ "id": "pub", "peers": [
                    {{ "id": "edge", "key": "{KEY}", "previous_key": "{PREVIOUS}" }},
                    {{ "id": "other", "key": "{KEY_B}", "allow": ["10.0.0.0/8"] }},
                    {{ "id": "meta", "key": "{KEY_B}", "share": ["meta"] }},
                    {{ "id": "one", "key": "{KEY_B}", "max_streams": 1 }},
                    {{ "id": "off", "key": "{KEY_B}", "enabled": false }} ] {extra_link} }},
                "streams": [
                    {{ "id": "ch1", "inputs": [{input}], "outputs": [{{ "type": "link", "id": "link" }}] }},
                    {{ "id": "private", "inputs": [{input}] }} ] }}"#,
            dir.join("data").display()
        ),
    )
    .unwrap();
    let store = ConfigStore::open(&path).unwrap();
    let sessions = SessionRegistry::new();
    let supervisor = Supervisor::new(
        SourceRegistry::new(TaskTracker::new()),
        SupervisorConfig::default(),
    );
    let runtime = RuntimeRegistry::new(supervisor.view(), sessions);
    LinkPublisher::new(store, runtime)
}

use gammity_core::RuntimeRegistry;

fn refused(
    link: &LinkPublisher,
    text: Option<&str>,
    from: &str,
    now: u64,
) -> (Option<&'static str>, i32) {
    match link.srt_admit(&info(text, from), now) {
        Ok(_) => panic!("{text:?} was let through"),
        Err(r) => (r.reason, r.code),
    }
}

// ---- the stream id ---------------------------------------------------------------------

#[test]
fn a_stream_id_has_one_shape_and_reads_back() {
    let text = id(KEY, "pub", "ch1", "edge", NOW, 7);
    assert!(
        text.starts_with("#!::r=ch1,u=edge,t=1800000000000,n="),
        "{text}"
    );
    assert!(text.len() < MAX_STREAM_ID_LEN);
    let parsed = SrtStreamId::parse(&text).unwrap();
    assert_eq!(parsed.stream, "ch1");
    assert_eq!(parsed.peer, "edge");
    assert_eq!(parsed.ts_ms, NOW);
    assert_eq!(parsed.nonce, nonce(7));
    assert_eq!(parsed.encode().unwrap(), text);
}

#[test]
fn what_is_not_a_stream_id_is_refused() {
    let good = id(KEY, "pub", "ch1", "edge", NOW, 1);
    let sig = SrtStreamId::parse(&good).unwrap().signature;
    let n = nonce(1);
    let base =
        |r: &str, u: &str, t: &str, n: &str, s: &str| format!("#!::r={r},u={u},t={t},n={n},s={s}");
    assert_eq!(SrtStreamId::parse("r=ch1"), Err(CodecError::Prefix));
    assert_eq!(SrtStreamId::parse(""), Err(CodecError::Prefix));
    assert_eq!(SrtStreamId::parse("#!::"), Err(CodecError::Malformed));
    // Each field is checked.
    assert!(SrtStreamId::parse(&base("", "edge", "1", &n, &sig)).is_err());
    assert!(SrtStreamId::parse(&base("ch 1", "edge", "1", &n, &sig)).is_err());
    assert!(SrtStreamId::parse(&base("ch1", "ed/ge", "1", &n, &sig)).is_err());
    assert!(SrtStreamId::parse(&base("ch1", "edge", "", &n, &sig)).is_err());
    assert!(SrtStreamId::parse(&base("ch1", "edge", "-1", &n, &sig)).is_err());
    assert!(SrtStreamId::parse(&base("ch1", "edge", "12345678901234567", &n, &sig)).is_err());
    assert!(SrtStreamId::parse(&base("ch1", "edge", "1", &n[..31], &sig)).is_err());
    assert!(
        SrtStreamId::parse(&base(
            "ch1",
            "edge",
            "1",
            &n.to_uppercase().replace('0', "A"),
            &sig
        ))
        .is_err()
    );
    assert!(SrtStreamId::parse(&base("ch1", "edge", "1", &n, &sig[..63])).is_err());
    assert!(SrtStreamId::parse(&base("ch1", "edge", "1", &n, &sig.to_uppercase())).is_err());
    // Unknown, repeated and missing keys.
    assert_eq!(
        SrtStreamId::parse(&format!("{good},x=1")),
        Err(CodecError::Malformed)
    );
    assert_eq!(
        SrtStreamId::parse(&format!("{good},r=ch2")),
        Err(CodecError::Malformed)
    );
    assert_eq!(
        SrtStreamId::parse(&format!("#!::r=ch1,u=edge,t=1,n={n}")),
        Err(CodecError::Malformed)
    );
    assert_eq!(
        SrtStreamId::parse(&format!("{good},")),
        Err(CodecError::Malformed)
    );
    // Too long, and the limit is the one of SRT.
    let long = format!("{good}{}", "a".repeat(MAX_STREAM_ID_LEN));
    assert_eq!(SrtStreamId::parse(&long), Err(CodecError::TooLong));
    assert_eq!(
        SrtStreamId::parse(&"x".repeat(513)),
        Err(CodecError::TooLong)
    );
    // A name that would not fit cannot be encoded either.
    let parsed = SrtStreamId::parse(&good).unwrap();
    let wide = SrtStreamId {
        stream: "a".repeat(MAX_NAME_LEN + 1),
        ..parsed
    };
    assert_eq!(wide.encode(), Err(CodecError::Value("stream")));
}

proptest! {
    /// Whatever bytes arrive as the stream id: no panic, and what is accepted is exactly
    /// what [`SrtStreamId::encode`] writes back.
    #[test]
    fn arbitrary_bytes_never_panic_and_accepted_ids_read_back(bytes in proptest::collection::vec(any::<u8>(), 0..700)) {
        let text = String::from_utf8_lossy(&bytes);
        if let Ok(parsed) = SrtStreamId::parse(&text) {
            prop_assert!(text.len() <= MAX_STREAM_ID_LEN);
            prop_assert_eq!(parsed.encode().unwrap(), text.into_owned());
        }
    }

    /// Fields built from arbitrary text: the parser accepts a field only when the encoder
    /// would have written it.
    #[test]
    fn arbitrary_fields_are_accepted_only_when_they_read_back(
        stream in "[ -~]{0,40}", peer in "[ -~]{0,40}", t in "[0-9a-z]{0,20}",
        n in "[0-9a-f]{28,34}", s in "[0-9a-f]{60,68}",
    ) {
        let text = format!("#!::r={stream},u={peer},t={t},n={n},s={s}");
        if let Ok(parsed) = SrtStreamId::parse(&text) {
            prop_assert_eq!(parsed.encode().unwrap(), text);
        }
    }
}

#[test]
fn the_passphrase_comes_from_the_key_and_is_not_the_key() {
    let a = keys(KEY);
    let b = keys(KEY_B);
    let pa = a.srt_passphrase(KeySlot::Current);
    assert_eq!(pa.len(), 64);
    assert!(pa.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
    assert_ne!(pa, KEY);
    assert_ne!(pa, b.srt_passphrase(KeySlot::Current));
    assert_eq!(
        pa,
        keys(KEY).srt_passphrase(KeySlot::Current),
        "deterministic"
    );
    // The passphrase is not a signature of anything: another derivation.
    assert_ne!(pa, a.sign_message(KeySlot::Current, "srt"));
    // Rotation: every slot has its own.
    let rotating = SigningKeys::derive(
        LINK,
        Secrets {
            current: KEY.as_bytes(),
            previous: Some(PREVIOUS.as_bytes()),
            next: None,
        },
    );
    assert_eq!(rotating.srt_passphrase(KeySlot::Current), pa);
    assert_ne!(rotating.srt_passphrase(KeySlot::Previous), pa);
    // Both fit what SRT accepts as a passphrase.
    assert!(SrtPassphrase::new(pa).is_ok());
}

// ---- the decision of the hook ----------------------------------------------------------

#[test]
fn a_signed_stream_id_of_a_peer_inside_its_grant_is_let_through() {
    let link = publisher("");
    let text = id(KEY, "pub", "ch1", "edge", NOW, 1);
    let (passed, _) = link.srt_admit(&info(Some(&text), ADDRESS), NOW).unwrap();
    assert_eq!(
        passed.passphrase.as_str(),
        keys(KEY).srt_passphrase(KeySlot::Current),
        "the passphrase of the verified peer's key"
    );
    // The session is booked at once, so `max_streams` counts handshakes in flight too.
    assert_eq!(link.sessions().count("edge"), 1);
    let session = &link.sessions().list()[0];
    assert_eq!(session.transport(), "srt");
    assert_eq!(session.stream(), "ch1");
    assert!(link.inner.srt.take(&text).is_some());
    assert_eq!(link.sessions().count("edge"), 0, "released with the ticket");
}

#[test]
fn the_previous_key_still_works_during_a_rotation_with_its_own_passphrase() {
    let link = publisher("");
    let text = id(PREVIOUS, "pub", "ch1", "edge", NOW, 2);
    let (passed, _) = link.srt_admit(&info(Some(&text), ADDRESS), NOW).unwrap();
    assert_eq!(
        passed.passphrase.as_str(),
        keys(PREVIOUS).srt_passphrase(KeySlot::Current),
        "the caller that signs with the old key has the old key's passphrase"
    );
}

#[test]
fn a_replayed_stream_id_is_refused() {
    let link = publisher("");
    let text = id(KEY, "pub", "ch1", "edge", NOW, 3);
    link.srt_admit(&info(Some(&text), ADDRESS), NOW).unwrap();
    assert_eq!(
        refused(&link, Some(&text), ADDRESS, NOW + 1000),
        (Some("replay"), REJECT_UNAUTHORIZED)
    );
    // Even from another address.
    assert_eq!(
        refused(&link, Some(&text), "127.0.0.2:5", NOW + 2000),
        (Some("replay"), REJECT_UNAUTHORIZED)
    );
    // A fresh nonce is fine.
    let fresh = id(KEY, "pub", "ch1", "edge", NOW + 3000, 4);
    assert!(
        link.srt_admit(&info(Some(&fresh), ADDRESS), NOW + 3000)
            .is_ok()
    );
}

#[test]
fn an_expired_or_future_stream_id_is_refused() {
    let link = publisher("");
    let old = id(KEY, "pub", "ch1", "edge", NOW - 31_000, 5);
    assert_eq!(
        refused(&link, Some(&old), ADDRESS, NOW),
        (Some("stale"), REJECT_UNAUTHORIZED)
    );
    let future = id(KEY, "pub", "ch1", "edge", NOW + 31_000, 6);
    assert_eq!(
        refused(&link, Some(&future), ADDRESS, NOW),
        (Some("stale"), REJECT_UNAUTHORIZED)
    );
    // Inside the window it passes, at both edges.
    let edge = id(KEY, "pub", "ch1", "edge", NOW - 30_000, 7);
    assert!(link.srt_admit(&info(Some(&edge), ADDRESS), NOW).is_ok());
}

#[test]
fn a_wrong_signature_peer_audience_or_key_is_refused_the_same_way() {
    let link = publisher("");
    let cases = [
        // Signed with the key of another peer.
        (
            "wrong key",
            id(KEY_B, "pub", "ch1", "edge", NOW, 10),
            "bad_signature",
        ),
        // Signed for another publisher.
        (
            "wrong audience",
            id(KEY, "someone-else", "ch1", "edge", NOW, 11),
            "bad_signature",
        ),
        // Claims to be another peer (with the first one's key).
        (
            "wrong peer",
            id(KEY, "pub", "ch1", "one", NOW, 12),
            "bad_signature",
        ),
        // Not a peer at all.
        (
            "unknown peer",
            id(KEY, "pub", "ch1", "nobody", NOW, 13),
            "unknown_peer",
        ),
        // A peer that is disabled counts as unknown.
        (
            "disabled peer",
            id(KEY_B, "pub", "ch1", "off", NOW, 14),
            "unknown_peer",
        ),
    ];
    for (what, text, reason) in cases {
        assert_eq!(
            refused(&link, Some(&text), ADDRESS, NOW),
            (Some(reason), REJECT_UNAUTHORIZED),
            "{what}"
        );
    }
    // A signature of the right peer over another stream.
    let text = id(KEY, "pub", "ch1", "edge", NOW, 15);
    let swapped = text.replace("r=ch1", "r=private");
    assert_eq!(
        refused(&link, Some(&swapped), ADDRESS, NOW),
        (Some("bad_signature"), REJECT_UNAUTHORIZED),
        "the stream is part of what is signed"
    );
    // A changed timestamp (still inside the window) breaks it too.
    let moved = text.replace(&format!("t={NOW}"), &format!("t={}", NOW + 1));
    assert_eq!(
        refused(&link, Some(&moved), ADDRESS, NOW),
        (Some("bad_signature"), REJECT_UNAUTHORIZED)
    );
    // A signature of another use of the key (the HTTP request canonical) is not one of this.
    let other = SrtStreamId {
        stream: "ch1".into(),
        peer: "edge".into(),
        ts_ms: NOW,
        nonce: nonce(16),
        signature: keys(KEY).sign_message(
            KeySlot::Current,
            &format!(
                "gammity/link/v1/request\npub\nch1\nedge\n{NOW}\n{}",
                nonce(16)
            ),
        ),
    }
    .encode()
    .unwrap();
    assert_eq!(
        refused(&link, Some(&other), ADDRESS, NOW),
        (Some("bad_signature"), REJECT_UNAUTHORIZED)
    );
    // Nothing sent, rubbish and no stream id at all.
    assert_eq!(
        refused(&link, None, ADDRESS, NOW),
        (Some("malformed"), REJECT_UNAUTHORIZED)
    );
    assert_eq!(
        refused(&link, Some("live/ch1"), ADDRESS, NOW),
        (Some("malformed"), REJECT_UNAUTHORIZED)
    );
    // None of it left a session behind.
    assert_eq!(link.sessions().list().len(), 0);
}

#[test]
fn a_stream_outside_the_grant_is_forbidden_and_a_missing_one_looks_the_same() {
    let link = publisher("");
    // `private` has no link output, `ghost` does not exist, `meta` has no TS share.
    for (n, (peer, secret, stream)) in [
        ("edge", KEY, "private"),
        ("edge", KEY, "ghost"),
        ("meta", KEY_B, "ch1"),
    ]
    .into_iter()
    .enumerate()
    {
        let text = id(secret, "pub", stream, peer, NOW, 20 + n as u64);
        assert_eq!(
            refused(&link, Some(&text), ADDRESS, NOW),
            (None, REJECT_FORBIDDEN),
            "{peer} {stream}"
        );
        // A forbidden request burnt its nonce, like any request that verified.
    }
    assert_eq!(link.sessions().list().len(), 0);
}

#[test]
fn the_allow_list_of_a_peer_is_checked_against_the_udp_address() {
    let link = publisher("");
    let text = id(KEY_B, "pub", "ch1", "other", NOW, 30);
    assert_eq!(
        refused(&link, Some(&text), "192.0.2.9:4000", NOW),
        (Some("address"), REJECT_UNAUTHORIZED)
    );
    let again = id(KEY_B, "pub", "ch1", "other", NOW, 31);
    assert!(
        link.srt_admit(&info(Some(&again), "10.1.2.3:4000"), NOW)
            .is_ok()
    );
}

#[test]
fn max_streams_counts_the_handshakes_in_flight() {
    let link = publisher("");
    let first = id(KEY_B, "pub", "ch1", "one", NOW, 40);
    let (_p, _) = link.srt_admit(&info(Some(&first), ADDRESS), NOW).unwrap();
    let second = id(KEY_B, "pub", "ch1", "one", NOW, 41);
    assert_eq!(
        refused(&link, Some(&second), ADDRESS, NOW),
        (Some("max_streams"), REJECT_OVERLOAD)
    );
    // The slot is free again when the first one is gone.
    drop(link.inner.srt.take(&first));
    let third = id(KEY_B, "pub", "ch1", "one", NOW, 42);
    assert!(link.srt_admit(&info(Some(&third), ADDRESS), NOW).is_ok());
}

#[test]
fn refusals_are_counted_by_reason() {
    let link = publisher("");
    let hook = link.srt_hook();
    let wrong = id(KEY_B, "pub", "ch1", "edge", now_ms(), 50);
    let text = id(KEY, "pub", "ch1", "edge", now_ms(), 51);
    let from: SocketAddr = ADDRESS.parse().unwrap();
    let call = |s: Option<&str>| {
        hook(&HandshakeInfo {
            peer: Some(from),
            stream_id: s,
        })
    };
    assert_eq!(call(Some(&wrong)), Handshake::Reject(REJECT_UNAUTHORIZED));
    assert!(matches!(call(Some(&text)), Handshake::Accept { .. }));
    assert_eq!(call(Some(&text)), Handshake::Reject(REJECT_UNAUTHORIZED));
    assert_eq!(call(None), Handshake::Reject(REJECT_UNAUTHORIZED));
    let counts: std::collections::HashMap<_, _> = link.refusals().into_iter().collect();
    assert_eq!(counts["bad_signature"], 1);
    assert_eq!(counts["replay"], 1);
    assert_eq!(counts["malformed"], 1);
    assert_eq!(counts["unknown_peer"], 0);
}

// ---- a real handshake ------------------------------------------------------------------

/// The options of a pull as the subscriber makes them.
fn pull(secret: &str, stream_id: String) -> SrtOptions {
    SrtOptions {
        passphrase: Some(
            SrtPassphrase::new(keys(secret).srt_passphrase(KeySlot::Current)).unwrap(),
        ),
        pbkeylen: 32,
        streamid: Some(stream_id),
        connect_timeout: Duration::from_secs(2),
        ..SrtOptions::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_handshake_authorises_with_the_link_key_and_refuses_before_any_data() {
    let link = publisher("");
    let mut server = link.bind_srt(0).await.unwrap();
    let remote = format!("127.0.0.1:{}", server.local_addr().port());
    let now = now_ms();

    // A good caller connects, encrypted with the passphrase of its key, and gets its session.
    let text = id(KEY, "pub", "ch1", "edge", now, 60);
    let _caller = gammity_srt::connect(&remote, &pull(KEY, text.clone()))
        .await
        .unwrap();
    let request = server.next_request().await.unwrap();
    assert_eq!(request.stream_id().as_deref(), Some(text.as_str()));
    assert!(request.check().is_ok());
    let admitted = link
        .inner
        .srt
        .take(&text)
        .expect("the hook kept the admission");
    assert_eq!(admitted.stream, "ch1");
    assert_eq!(link.sessions().count("edge"), 1);
    drop(admitted);

    let rejected = |result: Result<_, SrtError>| match result {
        Err(SrtError::Rejected(kind)) => kind,
        other => panic!("expected a refusal, got {other:?}"),
    };
    // The key of another peer: refused in the handshake.
    let bad = id(KEY_B, "pub", "ch1", "edge", now, 61);
    assert_eq!(
        rejected(gammity_srt::connect(&remote, &pull(KEY_B, bad)).await),
        RejectKind::Unauthorized
    );
    // The right signature but a passphrase that is not the key's: the signature passes, the
    // encryption does not.
    let ok_sig = id(KEY, "pub", "ch1", "edge", now, 62);
    let wrong_pass = SrtOptions {
        passphrase: Some(SrtPassphrase::new("an-unrelated-passphrase-0123").unwrap()),
        ..pull(KEY, ok_sig)
    };
    assert_eq!(
        rejected(gammity_srt::connect(&remote, &wrong_pass).await),
        RejectKind::BadPassphrase
    );
    // A replay of the stream id that connected.
    assert_eq!(
        rejected(gammity_srt::connect(&remote, &pull(KEY, text)).await),
        RejectKind::Unauthorized
    );
    // The key property: a valid signed stream id WITHOUT the passphrase gets no connection
    // (the signature alone is not enough, and a stream id recorded on the path is not either).
    let no_pass = SrtOptions {
        passphrase: None,
        ..pull(KEY, id(KEY, "pub", "ch1", "edge", now, 66))
    };
    assert_eq!(
        rejected(gammity_srt::connect(&remote, &no_pass).await),
        RejectKind::EncryptionMismatch
    );
    // AES-128 passes libsrt (a listener takes the caller's key length) but is not served:
    // the loop closes it before a byte is sent.
    let weak = SrtOptions {
        pbkeylen: 16,
        ..pull(KEY, id(KEY, "pub", "ch1", "edge", now, 67))
    };
    let weak_caller = gammity_srt::connect(&remote, &weak).await.unwrap();
    // The listener loop sees the failed handshakes of before first, then the connection.
    loop {
        let request = server.next_request().await.unwrap();
        let connected = request.check().is_ok();
        link.srt_connected(request).await;
        if connected {
            break;
        }
    }
    tokio::time::timeout(Duration::from_secs(3), weak_caller.closed())
        .await
        .expect("a caller that is not on AES-256 is closed");
    // No stream id; an expired one.
    let anonymous = SrtOptions {
        streamid: None,
        ..pull(KEY, String::new())
    };
    assert_eq!(
        rejected(gammity_srt::connect(&remote, &anonymous).await),
        RejectKind::Unauthorized
    );
    let old = id(KEY, "pub", "ch1", "edge", now - 60_000, 63);
    assert_eq!(
        rejected(gammity_srt::connect(&remote, &pull(KEY, old)).await),
        RejectKind::Unauthorized
    );
    // A stream outside the grant: forbidden.
    let private = id(KEY, "pub", "private", "edge", now, 64);
    assert_eq!(
        rejected(gammity_srt::connect(&remote, &pull(KEY, private)).await),
        RejectKind::Forbidden
    );
    // The listener loop sees what failed, as it does at run time: the wrong passphrase had
    // passed the hook (its session was booked), and the loop releases it.
    while let Ok(Some(request)) =
        tokio::time::timeout(Duration::from_millis(500), server.next_request()).await
    {
        link.srt_connected(request).await;
    }
    assert_eq!(
        link.sessions().list().len(),
        0,
        "nothing of the refused callers is left"
    );
}

// ---- the port of the listener ----------------------------------------------------------

fn parsed(link: &str, streams: &str, cluster: &str) -> Config {
    serde_json::from_str(&format!(
        r#"{{ "version": 1, "link": {link}, "streams": {streams} {cluster} }}"#
    ))
    .unwrap()
}

#[test]
fn the_listener_wants_a_port_only_while_somebody_may_call() {
    let peers = format!(r#""peers": [{{ "id": "edge", "key": "{KEY}" }}]"#);
    let want = |link: &str, cluster: &str| srt_port_wanted(&parsed(link, "[]", cluster));
    assert_eq!(want(&format!("{{ {peers} }}"), ""), Some(SrtPort::Auto));
    assert_eq!(
        want(&format!(r#"{{ {peers}, "srt_port": 9100 }}"#), ""),
        Some(SrtPort::Fixed(9100))
    );
    assert_eq!(want(&format!(r#"{{ {peers}, "srt_port": 0 }}"#), ""), None);
    assert_eq!(want(r#"{ "srt_port": 9100 }"#, ""), None, "nobody may call");
    assert_eq!(want("{}", ""), None);
    let cluster = r#", "cluster": { "id": "n1", "secret": "0123456789abcdef0123456789abcdef",
        "nodes": [{ "id": "n1", "url": "https://n1.example.net:8443" }] }"#;
    assert_eq!(want("{}", cluster), Some(SrtPort::Auto));
}

#[test]
fn the_ports_of_configured_srt_listeners_are_known() {
    let streams = r#"[{ "id": "ch1",
        "inputs": [{ "type": "srt", "id": "in", "mode": "listener", "port": 8890 },
                   { "type": "srt", "id": "far", "mode": "caller", "host": "192.0.2.1", "port": 7000 }],
        "outputs": [{ "type": "srt", "id": "out", "mode": "listener", "port": 9001 }] }]"#;
    let ports = configured_srt_ports(&parsed("{}", streams, ""));
    assert_eq!(ports, HashSet::from([8890, 9001]));
}

/// Without `link.srt_port` the listener starts on a port of its own and the descriptors
/// announce exactly that port; `0` turns it off and the announcement goes with it.
#[tokio::test(flavor = "multi_thread")]
async fn an_automatic_port_is_bound_and_announced() {
    let link = publisher("");
    let config = link.inner.store.config();
    assert_eq!(srt_port_wanted(&config), Some(SrtPort::Auto));
    assert_eq!(link.announced_srt_port(&config), None, "not bound yet");
    let cancel = CancellationToken::new();
    link.spawn_srt(cancel.clone());
    let port = wait_for(|| link.srt_status().port).await;
    assert_eq!(link.announced_srt_port(&config), Some(port));
    let overview = link.overview();
    let srt = overview.srt.unwrap();
    assert!(srt.automatic && srt.listening, "{srt:?}");
    assert_eq!(srt.port, Some(port));
    // The descriptor of the offered stream names the port.
    let fixed =
        crate::link::descriptor::FixedFacts::with_srt_port(&config, &config.streams[0], Some(port));
    let facts = crate::link::descriptor::StreamFacts {
        fixed: Arc::new(fixed),
        dynamic: crate::link::descriptor::DynamicFacts::default(),
    };
    let d = crate::link::descriptor::build(
        &facts,
        1,
        1,
        crate::link::grants::ShareSet::of(&gammity_config::model::LinkShare::ALL),
        "inst",
    );
    let offer = d.transports.iter().find(|t| t.kind == "srt").unwrap();
    assert_eq!(offer.port, Some(port));
    // Something listens there: a caller with a bad stream id is refused by the hook, not
    // timed out.
    let caller = SrtOptions {
        streamid: Some("#!::r=ch1".to_owned()),
        local_ip: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(3),
        ..SrtOptions::default()
    };
    let outcome = gammity_srt::connect(&format!("127.0.0.1:{port}"), &caller).await;
    assert!(
        matches!(outcome, Err(SrtError::Rejected(RejectKind::Unauthorized))),
        "{outcome:?}"
    );
    cancel.cancel();
}

async fn wait_for(f: impl Fn() -> Option<u16>) -> u16 {
    for _ in 0..100 {
        if let Some(v) = f() {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the listener did not come up");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_of_zero_turns_the_listener_off() {
    let link = publisher(r#", "srt_port": 0"#);
    let config = link.inner.store.config();
    assert_eq!(srt_port_wanted(&config), None);
    let cancel = CancellationToken::new();
    link.spawn_srt(cancel.clone());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(link.srt_status().port, None);
    assert_eq!(link.announced_srt_port(&config), None);
    assert!(link.overview().srt.is_none());
    cancel.cancel();
}

#[test]
fn the_link_passphrase_is_mixed_into_the_key_of_every_connection() {
    let derived = keys(KEY).srt_passphrase(KeySlot::Current).to_owned();
    // Without a link passphrase: the key-derived one, unchanged.
    assert_eq!(mix_passphrase(&derived, None).as_str(), derived);
    let mixed = mix_passphrase(&derived, Some("cluster-srt-passphrase-1"));
    assert_eq!(mixed.len(), 64);
    assert_ne!(mixed.as_str(), derived);
    assert!(!mixed.contains("cluster-srt-passphrase-1"));
    // The same inputs give the same key on both sides; another passphrase or key does not.
    assert_eq!(
        mix_passphrase(&derived, Some("cluster-srt-passphrase-1")),
        mixed
    );
    assert_ne!(
        mix_passphrase(&derived, Some("cluster-srt-passphrase-2")),
        mixed
    );
    let other = keys(KEY_B).srt_passphrase(KeySlot::Current).to_owned();
    assert_ne!(
        mix_passphrase(&other, Some("cluster-srt-passphrase-1")),
        mixed
    );
    // Only `auto` runs the listener of the link.
    let peers = format!(r#"{{ "peers": [{{ "id": "edge", "key": "{KEY}" }}], "srt": "outputs" }}"#);
    assert_eq!(srt_port_wanted(&parsed(&peers, "[]", "")), None);
}
