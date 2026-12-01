//! Crash safety of the config write-back (task 3.5, AD-11): the real binary is started,
//! hammered with config mutations over HTTP and killed with `SIGKILL` at a random moment,
//! many times over. After every kill the config file (and its `.bak`) must load and
//! validate. Linux only (the target platform); elsewhere the test returns early.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(target_os = "linux")]
#[path = "test_auth/mod.rs"]
mod test_auth;

#[cfg(target_os = "linux")]
mod linux {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{Value, json};

    /// How many kill cycles to run.
    const ROUNDS: usize = 25;
    /// Streams in the config; makes every write a few hundred KiB.
    const STREAMS: usize = 300;

    /// A minimal HTTP/1.1 request; returns the status and the JSON body.
    fn request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        if_match: Option<&str>,
        body: Option<&Value>,
    ) -> Option<(u16, Value)> {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .ok()?;
        let body = body.map(Value::to_string).unwrap_or_default();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(rev) = if_match {
            head.push_str(&format!("If-Match: {rev}\r\n"));
        }
        head.push_str(&format!("Authorization: {}\r\n", super::test_auth::BEARER));
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).ok()?;
        stream.write_all(body.as_bytes()).ok()?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).ok()?;
        let text = String::from_utf8_lossy(&response);
        let status = text.split(' ').nth(1)?.parse().ok()?;
        let json = text
            .split_once("\r\n\r\n")
            .and_then(|(_, b)| serde_json::from_str(b).ok())
            .unwrap_or(Value::Null);
        Some((status, json))
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn config(port: u16) -> String {
        let streams: Vec<Value> = (0..STREAMS)
            .map(|i| {
                json!({
                    "id": format!("s{i}"),
                    "enabled": false,
                    "description": "x".repeat(400),
                    "inputs": [{ "type": "file", "id": "f", "path": format!("/nonexistent/{i}.ts") }]
                })
            })
            .collect();
        let mut config = json!({
            "version": 1,
            "http": { "listeners": [{ "bind": format!("127.0.0.1:{port}") }] },
            "streams": streams,
        });
        super::test_auth::add_token(&mut config);
        super::test_auth::add_user(&mut config);
        serde_json::to_string_pretty(&config).unwrap()
    }

    fn pseudo_random(n: u64) -> u64 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        (u64::from(nanos) ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15)) % 1000
    }

    fn start(path: &Path) -> Child {
        Command::new(env!("CARGO_BIN_EXE_gammity"))
            .args(["run", "-c"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn gammity")
    }

    fn wait_healthy(addr: SocketAddr, child: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("gammity exited early: {status}");
            }
            if request(addr, "GET", "/api/v1/health", None, None).is_some_and(|(s, _)| s == 200) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("gammity did not become healthy");
    }

    fn assert_loads(path: &Path, what: &str) {
        if let Err(e) = gammity_config::load_file(path) {
            panic!("{what} does not load after SIGKILL: {e}");
        }
    }

    #[test]
    fn sigkill_during_writes_always_leaves_a_valid_file() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("gammity-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        let port = free_port();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        std::fs::write(&path, config(port)).unwrap();
        let writes = Arc::new(AtomicUsize::new(0));

        for round in 0..ROUNDS {
            let mut child = start(&path);
            wait_healthy(addr, &mut child);
            let stop = Arc::new(AtomicBool::new(false));
            let writer = {
                let stop = Arc::clone(&stop);
                let writes = Arc::clone(&writes);
                std::thread::spawn(move || {
                    let mut revision = request(addr, "GET", "/api/v1/config", None, None)
                        .and_then(|(_, b)| b["revision"].as_str().map(str::to_owned));
                    let mut n = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        let Some(rev) = revision.clone() else { break };
                        n += 1;
                        let stream = n % STREAMS as u64;
                        let body = json!({ "name": format!("round {round} write {n}") });
                        match request(
                            addr,
                            "PATCH",
                            &format!("/api/v1/streams/s{stream}"),
                            Some(&rev),
                            Some(&body),
                        ) {
                            Some((200, b)) => {
                                writes.fetch_add(1, Ordering::Relaxed);
                                revision = b["revision"].as_str().map(str::to_owned);
                            }
                            Some((409, b)) => revision = b["revision"].as_str().map(str::to_owned),
                            Some((status, b)) => panic!("unexpected {status}: {b}"),
                            None => break,
                        }
                    }
                })
            };
            // Let at least one write land in this round, then kill at a random moment while
            // the writer keeps going.
            let before = writes.load(Ordering::Relaxed);
            let deadline = Instant::now() + Duration::from_secs(20);
            while writes.load(Ordering::Relaxed) == before && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(Duration::from_millis(pseudo_random(round as u64) / 4));
            child.kill().unwrap(); // SIGKILL
            child.wait().unwrap();
            stop.store(true, Ordering::Relaxed);
            writer.join().unwrap();

            assert_loads(&path, "the config");
            let bak = path.with_file_name("gammity.json.bak");
            if bak.exists() {
                assert_loads(&bak, "the backup");
            }
        }
        assert!(
            writes.load(Ordering::Relaxed) >= ROUNDS,
            "too few writes happened to test anything ({})",
            writes.load(Ordering::Relaxed)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn sigkill_during_writes_always_leaves_a_valid_file() {
    eprintln!("skipped: the SIGKILL test runs on Linux only");
}
