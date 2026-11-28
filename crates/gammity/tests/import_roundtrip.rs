//! An imported Astra config runs: the converted config is written in canonical form, loaded
//! by the config store and applied to the engine; the stream (file input with a backup,
//! remap and filter options) sends a valid transport stream to its UDP output.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gammity::engine::Engine;
use gammity_config::ConfigStore;
use gammity_core::TaskTracker;
use gammity_import::{Platform, ReportSeverity};
use tokio::net::UdpSocket;

fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

#[derive(Debug, Default)]
struct Seen {
    packets: u64,
    pat: bool,
    pids: std::collections::BTreeSet<u16>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn imported_astra_config_loads_and_streams() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    {
        let seen = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            while let Ok(n) = socket.recv(&mut buf).await {
                let mut seen = seen.lock().unwrap();
                for p in buf[..n].chunks(188) {
                    if p.len() == 188 && p[0] == 0x47 {
                        seen.packets += 1;
                        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
                        seen.pat |= pid == 0;
                        seen.pids.insert(pid);
                    }
                }
            }
        });
    }

    let file = fixture("h264_aac_spts.ts");
    let astra = format!(
        r#"-- an Astra 4 style Lua script
make_channel({{
    name = "Loop",
    id = "loop",
    input = {{ "file://{file}#set_pnr=7&no_eit", "file://{file}" }},
    output = {{ "udp://127.0.0.1:{port}#ttl=1" }},
}})
"#
    );
    let result = gammity_import::import(Platform::Astra, astra.as_bytes()).expect("imports");
    assert!(
        !result
            .report
            .iter()
            .any(|r| r.severity == ReportSeverity::Unsupported),
        "{:?}",
        result.report
    );
    let stream = result.config.stream("loop").expect("stream");
    assert_eq!(stream.inputs.len(), 2);
    assert_eq!(stream.processing.set_pnr, Some(7));

    let dir = std::env::temp_dir().join(format!("gammity-import-rt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    std::fs::write(&path, result.config.to_canonical_json()).unwrap();

    let store = ConfigStore::open(&path).expect("the imported config loads");
    assert_eq!(*store.config(), result.config);
    let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
    engine.apply(store.config()).await;

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if seen.lock().unwrap().packets >= 300 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no output from the imported stream: {:?}",
            seen.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(seen.lock().unwrap().pat, "PAT arrives");
    engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
