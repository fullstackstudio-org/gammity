//! A process that used SRT must exit cleanly. libsrt keeps its state in a C++ function-local
//! static that is destroyed by `exit()`; the `gammity-srt` epoll thread must be out of libsrt
//! by then, or it walks freed memory in `srt_epoll_uwait` and the process dies with SIGSEGV
//! on its way out (seen as rare crashes of SRT test binaries under load, and possible on
//! every gammity shutdown).
//!
//! The test runs itself again as child processes: each child opens a listener with live
//! connections and calls `exit()` while they are still open. Before its first SRT call the
//! child registers an `atexit` handler that keeps the process alive for a moment; handlers
//! run in reverse order of registration, so it runs *after* libsrt's destructor and stands
//! for the rest of the exit work (other destructors, a loaded machine). Without the fix the
//! epoll thread polls the destroyed epoll map during that time. Freed memory is scribbled
//! (`MallocScribble` on macOS; `MALLOC_PERTURB_` with glibc, whose thread cache is turned
//! off because it skips the scribbling) so the use after free faults instead of reading
//! stale but plausible values. The parent checks that every child exits
//! with status 0 and not by a signal.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr};
use std::process::{Command, Stdio};
use std::time::Duration;

use gammity_srt::{SrtOptions, SrtServer, connect};

const CHILD_ENV: &str = "GAMMITY_SRT_EXIT_RACE_CHILD";
const CHILD_TEST: &str = "child_exits_with_live_sockets";
/// Children in total, and how many run at once (the load widens the race window).
const CHILDREN: usize = 24;
const PARALLEL: usize = 8;
/// Connections each child leaves open at exit.
const CONNECTIONS: usize = 8;

fn opts() -> SrtOptions {
    SrtOptions {
        local_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(5),
        ..SrtOptions::default()
    }
}

/// Runs after libsrt's static destructor (registered before it), like slow exit work.
extern "C" fn linger_after_libsrt() {
    std::thread::sleep(Duration::from_millis(100));
}

/// Only does something as a child of `exiting_with_live_sockets_never_crashes`.
#[test]
#[allow(unsafe_code)] // `atexit`, see the SAFETY comment.
fn child_exits_with_live_sockets() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    // SAFETY: registers a plain `extern "C"` function without arguments that lives for the
    // whole process and does not unwind.
    assert_eq!(unsafe { libc::atexit(linger_after_libsrt) }, 0);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut server = SrtServer::bind(0, &opts(), None).await.unwrap();
        let port = server.local_addr().port();
        let mut keep = Vec::new();
        for _ in 0..CONNECTIONS {
            let caller =
                tokio::spawn(async move { connect(&format!("127.0.0.1:{port}"), &opts()).await });
            let accepted = server.next_request().await.unwrap().accept().await.unwrap();
            keep.push((caller.await.unwrap().unwrap(), accepted));
        }
        // Leave everything open: libsrt's destructor closes it during `exit()`.
        std::mem::forget(keep);
        std::mem::forget(server);
    });
    std::mem::forget(rt);
    // `exit()` runs the C++ static destructors right away, without unwinding the test harness.
    std::process::exit(0);
}

#[test]
fn exiting_with_live_sockets_never_crashes() {
    if std::env::var_os(CHILD_ENV).is_some() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let mut failures = Vec::new();
    let mut started = 0;
    while started < CHILDREN {
        let batch: Vec<_> = (0..PARALLEL.min(CHILDREN - started))
            .map(|_| {
                Command::new(&exe)
                    .args(["--exact", CHILD_TEST, "--nocapture", "--test-threads=1"])
                    .env(CHILD_ENV, "1")
                    .env("MallocScribble", "1")
                    .env("MALLOC_PERTURB_", "85")
                    // glibc skips the perturbation for blocks freed into the thread cache.
                    .env("GLIBC_TUNABLES", "glibc.malloc.tcache_count=0")
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        started += batch.len();
        for child in batch {
            let out = child.wait_with_output().unwrap();
            if !out.status.success() {
                failures.push(format!(
                    "{:?}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {CHILDREN} children did not exit cleanly:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
