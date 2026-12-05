//! Starting and stopping streams leaves nothing behind: the heap that is live after a cycle of
//! "six streams run with viewers, then all are disabled" does not keep growing from cycle to
//! cycle. The test process counts the bytes it holds (a counting global allocator), so allocator
//! retention (free pages the allocator keeps) cannot hide a leak or be mistaken for one.
//!
//! The streams play a fixture file (looping, paced on PCR) to HTTP-TS, HLS and UDP outputs; every
//! cycle opens viewers on the HTTP-TS outputs and drops them again.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gammity::engine::Engine;
use gammity_config::{ConfigStore, ReloadOutcome};
use gammity_core::{StreamId, TaskTracker};
use gammity_output::ClientRequest;

/// Bytes allocated and not yet freed, in the whole test process.
static LIVE: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every call is forwarded unchanged to the system allocator; the counter only observes
// the sizes.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller upholds the contract of the method; it is forwarded unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller upholds the contract of the method; it is forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller upholds the contract of the method; it is forwarded unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_add(new_size, Ordering::Relaxed);
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller upholds the contract of the method; it is forwarded unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const STREAMS: usize = 6;
const VIEWERS: usize = 4;

fn fixture() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/h264_aac_spts.ts")
        .display()
        .to_string()
}

/// The config with every stream enabled or not; `outputs` picks the output types.
fn config(enabled: bool, outputs: &str) -> String {
    let streams: Vec<String> = (0..STREAMS)
        .map(|i| {
            let mut outs = Vec::new();
            for o in outputs.split(',') {
                outs.push(match o {
                    "ts" => r#"{ "type": "http_ts", "id": "ts" }"#.to_owned(),
                    "hls" => {
                        r#"{ "type": "hls", "id": "hls", "segment_s": 2, "window": 3 }"#.to_owned()
                    }
                    "udp" => format!(
                        r#"{{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": {} }}"#,
                        40_000 + i
                    ),
                    other => panic!("unknown output {other}"),
                });
            }
            format!(
                r#"{{ "id": "s{i}", "enabled": {enabled},
                    "inputs": [{{ "type": "file", "id": "f", "path": "{}", "loop": true }}],
                    "outputs": [{}] }}"#,
                fixture(),
                outs.join(",")
            )
        })
        .collect();
    format!(
        r#"{{ "version": 1, "http": {{ "listeners": [{{ "bind": "127.0.0.1:0" }}] }},
            "streams": [{}] }}"#,
        streams.join(",")
    )
}

async fn apply(store: &ConfigStore, engine: &mut Engine, text: &str) {
    std::fs::write(store.path(), text).expect("write config");
    let store2 = store.clone();
    let outcome = tokio::task::spawn_blocking(move || store2.reload())
        .await
        .expect("reload");
    assert!(
        matches!(outcome, ReloadOutcome::Changed { .. }),
        "{outcome:?}"
    );
    engine.apply(store.config()).await;
}

/// One cycle: enable, open viewers and read a little, disable.
async fn cycle(store: &ConfigStore, engine: &mut Engine, outputs: &str) {
    apply(store, engine, &config(true, outputs)).await;
    let mut clients = Vec::new();
    if outputs.contains("ts") {
        tokio::time::sleep(Duration::from_millis(500)).await;
        for i in 0..STREAMS {
            let Some(endpoint) = engine.play().lookup(&format!("/play/s{i}")) else {
                continue;
            };
            let info = engine
                .view()
                .stream(&StreamId::new(format!("s{i}")))
                .expect("stream");
            for _ in 0..VIEWERS {
                let mut client = endpoint
                    .open_client(
                        engine.sessions(),
                        &info.bus,
                        &info.psi,
                        ClientRequest::default(),
                    )
                    .expect("client");
                let _ = std::future::poll_fn(|cx| client.poll_next_chunk(cx)).await;
                clients.push(client);
            }
        }
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    drop(clients);
    apply(store, engine, &config(false, outputs)).await;
    // The stopped tasks, their sessions and the tails of the runtime settle.
    tokio::time::sleep(Duration::from_secs(2)).await;
}

async fn measure(outputs: &str, cycles: usize) -> Vec<usize> {
    let dir = std::env::temp_dir().join(format!(
        "gammity-memory-cycles-{}-{}",
        std::process::id(),
        outputs.replace(',', "-")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("gammity.json");
    std::fs::write(&path, config(false, outputs)).expect("write");
    let store = ConfigStore::open(&path).expect("open");
    let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
    engine.apply(store.config()).await;
    let mut live = Vec::new();
    for _ in 0..cycles {
        cycle(&store, &mut engine, outputs).await;
        live.push(LIVE.load(Ordering::Relaxed));
    }
    let _ = std::fs::remove_dir_all(&dir);
    live
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabled_streams_leave_the_heap_where_it_was() {
    let outputs = std::env::var("MEMORY_CYCLES_OUTPUTS").unwrap_or_else(|_| "ts,hls,udp".into());
    let cycles: usize = std::env::var("MEMORY_CYCLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6);
    let live = measure(&outputs, cycles).await;
    eprintln!("live heap after each cycle ({outputs}): {live:?}");
    // The first cycles fill lazily created state (thread pools, caches); after that every cycle
    // must end where the one before did.
    let (warm, last) = (live[1], live[live.len() - 1]);
    let growth = last.saturating_sub(warm);
    assert!(
        growth < 2 * 1024 * 1024,
        "the live heap grew by {growth} bytes over {} cycles of stopping streams: {live:?}",
        live.len() - 2
    );
}
