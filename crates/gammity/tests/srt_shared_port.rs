//! The shared SRT port end to end: several streams on one UDP port, callers pick the stream
//! with their SRT stream id, each output keeps its own passphrase, unknown names are refused,
//! and a config reload that adds a stream never disturbs the callers already connected.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gammity::engine::Engine;
use gammity_config::{ConfigStore, ReloadOutcome};
use gammity_core::{StreamId, TaskTracker};
use gammity_srt::{RejectKind, SrtConnection, SrtError, SrtOptions, SrtPassphrase};

const WAIT: Duration = Duration::from_secs(15);
const PASSPHRASE: &str = "shared-port-secret";

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

/// Streams `a` (open) and `b` (with a passphrase) on the shared port, and `c` when `with_c`.
fn config(port: u16, with_c: bool) -> String {
    let stream = |id: &str, file: &str, extra: &str| {
        format!(
            r#"{{ "id": "{id}", "inputs": [{{ "type": "file", "id": "f", "path": "{}" }}],
                 "outputs": [{{ "type": "srt", "id": "srt", "mode": "listener", "shared": true{extra} }}] }}"#,
            fixture(file)
        )
    };
    let mut streams = vec![
        stream("a", "h264_aac_spts.ts", ""),
        stream(
            "b",
            "mpeg2_mp2_spts.ts",
            &format!(r#", "passphrase": "{PASSPHRASE}", "latency_ms": 200"#),
        ),
    ];
    if with_c {
        streams.push(stream(
            "c",
            "hevc_ac3_spts.ts",
            r#", "streamid": "channel-c""#,
        ));
    }
    format!(
        r#"{{ "version": 1, "srt": {{ "port": {port}, "interface": "127.0.0.1" }}, "streams": [{}] }}"#,
        streams.join(",\n")
    )
}

fn opts(streamid: Option<&str>, passphrase: Option<&str>) -> SrtOptions {
    SrtOptions {
        latency: Duration::from_millis(120),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        streamid: streamid.map(str::to_owned),
        passphrase: passphrase.map(|p| SrtPassphrase::new(p).unwrap()),
        ..SrtOptions::default()
    }
}

/// Connects, retrying while the listener or the output is not there yet.
async fn connect(port: u16, streamid: &str, passphrase: Option<&str>) -> SrtConnection {
    let remote = format!("127.0.0.1:{port}");
    tokio::time::timeout(WAIT, async {
        loop {
            match gammity_srt::connect(&remote, &opts(Some(streamid), passphrase)).await {
                Ok(c) => return c,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the shared port never accepted {streamid}"))
}

/// One try; the error of a refused caller.
async fn refused(port: u16, streamid: Option<&str>, passphrase: Option<&str>) -> SrtError {
    let remote = format!("127.0.0.1:{port}");
    match gammity_srt::connect(&remote, &opts(streamid, passphrase)).await {
        Ok(_) => panic!("{streamid:?} was accepted"),
        Err(e) => e,
    }
}

/// What a caller receives, recorded by a task of its own.
struct Reader {
    bytes: Arc<AtomicU64>,
    /// The longest time between two messages since the last [`Reader::reset_gap`].
    max_gap: Arc<Mutex<Duration>>,
    closed: Arc<AtomicBool>,
}

impl Reader {
    fn start(mut conn: SrtConnection) -> Self {
        let bytes = Arc::new(AtomicU64::new(0));
        let max_gap = Arc::new(Mutex::new(Duration::ZERO));
        let closed = Arc::new(AtomicBool::new(false));
        let (b, g, c) = (
            Arc::clone(&bytes),
            Arc::clone(&max_gap),
            Arc::clone(&closed),
        );
        tokio::spawn(async move {
            let mut last = Instant::now();
            while let Some(msg) = conn.recv().await {
                let now = Instant::now();
                let mut gap = g.lock().unwrap();
                *gap = (*gap).max(now - last);
                last = now;
                b.fetch_add(msg.len() as u64, Ordering::Relaxed);
            }
            c.store(true, Ordering::Relaxed);
        });
        Self {
            bytes,
            max_gap,
            closed,
        }
    }

    fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    fn reset_gap(&self) {
        *self.max_gap.lock().unwrap() = Duration::ZERO;
    }

    fn max_gap(&self) -> Duration {
        *self.max_gap.lock().unwrap()
    }

    async fn wait_for(&self, bytes: u64) -> bool {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if self.bytes() >= bytes {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

fn starts(engine: &Engine, id: &str) -> u64 {
    engine
        .view()
        .stream(&StreamId::new(id))
        .map_or(0, |s| s.stats.starts.get())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_share_one_srt_port_by_stream_id() {
    let dir = std::env::temp_dir().join(format!("gammity-srt-shared-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    let port = free_udp_port();
    std::fs::write(&path, config(port, false)).unwrap();
    let store = ConfigStore::open(&path).expect("open");
    let tracker = TaskTracker::new();
    let mut engine = Engine::new(store.boot_settings(), tracker.clone());
    engine.apply(store.config()).await;

    // Two streams on one port: the access-control form and the plain name.
    let a = Reader::start(connect(port, "#!::r=a,u=viewer", None).await);
    let b = Reader::start(connect(port, "b", Some(PASSPHRASE)).await);
    assert!(a.wait_for(50_000).await, "a delivers");
    assert!(b.wait_for(50_000).await, "b delivers");

    // b keeps its passphrase on the shared port; a has none.
    assert!(matches!(
        refused(port, Some("b"), None).await,
        SrtError::Rejected(RejectKind::EncryptionMismatch | RejectKind::BadPassphrase)
    ));
    assert!(matches!(
        refused(port, Some("b"), Some("not-the-passphrase")).await,
        SrtError::Rejected(RejectKind::BadPassphrase | RejectKind::EncryptionMismatch)
    ));
    assert!(matches!(
        refused(port, Some("a"), Some(PASSPHRASE)).await,
        SrtError::Rejected(RejectKind::EncryptionMismatch | RejectKind::BadPassphrase)
    ));
    // Unknown and missing names are refused with "not found"; a bad selection with 1400.
    assert!(matches!(
        refused(port, Some("#!::r=nope"), None).await,
        SrtError::Rejected(RejectKind::NotFound)
    ));
    assert!(matches!(
        refused(port, None, None).await,
        SrtError::Rejected(RejectKind::NotFound)
    ));
    assert!(matches!(
        refused(port, Some("#!::r=a,tracks=x9"), None).await,
        SrtError::Rejected(RejectKind::BadRequest)
    ));
    let status = engine.play().srt_shared().status();
    assert!(status.running, "{status:?}");
    assert_eq!(status.addresses, vec![format!("127.0.0.1:{port}")]);
    assert_eq!(
        status
            .routes
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(status.not_found >= 2);

    // Add a stream through a config reload: the listener stays, the callers of a and b keep
    // receiving without a gap, and the new stream answers to its own name.
    a.reset_gap();
    b.reset_gap();
    let before = (a.bytes(), b.bytes());
    std::fs::write(&path, config(port, true)).unwrap();
    let s2 = store.clone();
    let outcome = tokio::task::spawn_blocking(move || s2.reload())
        .await
        .unwrap();
    assert!(
        matches!(outcome, ReloadOutcome::Changed { .. }),
        "{outcome:?}"
    );
    engine.apply(store.config()).await;
    let c = Reader::start(connect(port, "#!::r=channel-c", None).await);
    assert!(c.wait_for(50_000).await, "c delivers");
    assert!(a.wait_for(before.0 + 100_000).await, "a keeps delivering");
    assert!(b.wait_for(before.1 + 100_000).await, "b keeps delivering");
    assert!(!a.closed.load(Ordering::Relaxed) && !b.closed.load(Ordering::Relaxed));
    let gap = Duration::from_millis(500);
    assert!(a.max_gap() < gap, "a paused for {:?}", a.max_gap());
    assert!(b.max_gap() < gap, "b paused for {:?}", b.max_gap());
    assert_eq!((starts(&engine, "a"), starts(&engine, "b")), (1, 1));
    // The stream id of c is its `streamid`, not its id.
    assert!(matches!(
        refused(port, Some("c"), None).await,
        SrtError::Rejected(RejectKind::NotFound)
    ));

    // Removing every shared output closes the port.
    std::fs::write(
        &path,
        r#"{ "version": 1, "srt": { "interface": "127.0.0.1" } }"#,
    )
    .unwrap();
    let s3 = store.clone();
    tokio::task::spawn_blocking(move || s3.reload())
        .await
        .unwrap();
    engine.apply(store.config()).await;
    assert!(!engine.play().srt_shared().status().running);
    engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
