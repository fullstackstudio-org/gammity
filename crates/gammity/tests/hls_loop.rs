//! HLS loop end to end: stream `a` (looping fixture) -> HLS output -> HTTP -> stream `b` with
//! an HLS input -> UDP. The UDP receiver must see a valid, continuous transport stream:
//! counters that never jump (nothing signals a discontinuity in this loop) and a PAT, PMT
//! and PCR on arrival.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gammity::engine::Engine;
use gammity_api::{PlayState, router_with_play, serve_router};
use gammity_config::ConfigStore;
use gammity_core::{StreamId, TaskTracker};
use tokio::net::{TcpListener, UdpSocket};
use tokio_util::sync::CancellationToken;

const TS: usize = 188;

#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    pcrs: u64,
    pat: bool,
    last_cc: HashMap<u16, u8>,
    cc_errors: u64,
    /// Jumps that carry the discontinuity indicator.
    signalled: u64,
}

impl Seen {
    fn packet(&mut self, p: &[u8]) {
        if p.len() != TS || p[0] != 0x47 {
            return;
        }
        self.packets += 1;
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if pid == 0 {
            self.pat = true;
        }
        let afc = (p[3] >> 4) & 0x3;
        let has_af = afc & 0x2 != 0 && p[4] > 0;
        if has_af && p[5] & 0x10 != 0 {
            self.pcrs += 1;
        }
        if pid == 0x1FFF || afc & 0x1 == 0 {
            return;
        }
        let cc = p[3] & 0x0F;
        if let Some(last) = self.last_cc.insert(pid, cc)
            && cc != (last + 1) & 0x0F
            && cc != last
        {
            if has_af && p[5] & 0x80 != 0 {
                self.signalled += 1;
            } else {
                self.cc_errors += 1;
            }
        }
    }
}

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hls_output_into_hls_input_gives_a_continuous_ts() {
    // The UDP receiver.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_port = socket.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    {
        let seen = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            while let Ok(n) = socket.recv(&mut buf).await {
                let mut seen = seen.lock().unwrap();
                for p in buf[..n].chunks(TS) {
                    seen.packet(p);
                }
            }
        });
    }

    // The play server (HLS output) on a loopback port known before the config is written.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = listener.local_addr().unwrap().port();

    let dir = std::env::temp_dir().join(format!("gammity-hls-loop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    std::fs::write(
        &path,
        format!(
            r#"{{
  "version": 1,
  "streams": [
    {{ "id": "a",
       "inputs": [{{ "type": "file", "id": "f", "path": "{file}" }}],
       "outputs": [{{ "type": "hls", "id": "h", "segment_s": 1, "window": 4 }}] }},
    {{ "id": "b",
       "inputs": [{{ "type": "hls", "id": "i", "url": "http://127.0.0.1:{http_port}/hls/a/index.m3u8",
                     "live_edge_segments": 2 }}],
       "outputs": [{{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": {udp_port} }}] }}
  ]
}}
"#,
            file = fixture("h264_aac_spts.ts"),
        ),
    )
    .unwrap();

    let store = ConfigStore::open(&path).expect("open config");
    let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
    engine.apply(store.config()).await;
    let cancel = CancellationToken::new();
    let play = PlayState::new(engine.play().clone(), engine.view());
    let server = {
        let cancel = cancel.clone();
        let app = router_with_play(Some(play));
        tokio::spawn(async move {
            let _ = serve_router(listener, cancel, app).await;
        })
    };

    // Wait for a few seconds of loop output (the fixture is about 128 packets per second).
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if seen.lock().unwrap().packets >= 1500 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no continuous data from the HLS loop: {:?}",
            seen.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    {
        let seen = seen.lock().unwrap();
        assert!(seen.pat, "PAT arrives: {seen:?}");
        assert!(seen.pcrs > 50, "PCRs arrive: {seen:?}");
        assert_eq!(
            (seen.cc_errors, seen.signalled),
            (0, 0),
            "continuous TS, no discontinuity: {seen:?}"
        );
    }
    let b = engine.view().stream(&StreamId::new("b")).expect("stream b");
    assert!(b.stats.starts.get() >= 1);

    cancel.cancel();
    let _ = server.await;
    engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
