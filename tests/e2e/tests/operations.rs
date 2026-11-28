//! Operations features with the real binary: on-demand streams, `/metrics`, the M3U playlist,
//! and the JSON log file plus syslog output.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use gammity_e2e::config::file_input;
use gammity_e2e::hls::get;
use gammity_e2e::process::{Gammity, StartOptions, TempDir};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn wait_for<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The value of a metric line `series`, from `/metrics`.
async fn metric(port: u16, series: &str) -> Option<f64> {
    let r = get(port, "/metrics", "gammity-e2e").await.ok()?;
    if r.status != 200 {
        return None;
    }
    String::from_utf8_lossy(&r.body)
        .lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
}

/// Opens `path` and reads at least `bytes` of the body; dropping the stream ends the session.
async fn watch(port: u16, path: &str, bytes: usize) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut got = 0usize;
    let mut buf = [0u8; 8192];
    while got < bytes {
        let n = tokio::time::timeout(Duration::from_secs(20), s.read(&mut buf))
            .await
            .expect("data in time")
            .unwrap();
        assert!(n > 0, "closed early");
        got += n;
    }
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_demand_metrics_playlist_and_logging_in_the_real_binary() {
    let dir = TempDir::new("operations");
    let log_path = dir.path().join("logs/gammity.log");
    let syslog = UdpSocket::bind("127.0.0.1:0").unwrap();
    syslog
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let syslog_port = syslog.local_addr().unwrap().port();

    let streams = json!([
        {
            "id": "od", "name": "On demand", "category": "Test",
            "on_demand": { "idle_timeout_s": 2 },
            "inputs": [file_input("h264_aac_spts.ts")],
            "outputs": [{ "type": "http_ts", "id": "http" }]
        },
        {
            "id": "live",
            "inputs": [file_input("h264_aac_spts.ts")],
            "outputs": [{ "type": "http_ts", "id": "http" }]
        }
    ]);
    let g = Gammity::start_with(
        streams,
        StartOptions {
            extra: Some(json!({
                "logging": {
                    "format": "json",
                    "file": { "path": log_path, "max_size_mb": 1, "keep": 2 },
                    "syslog": { "address": format!("udp://127.0.0.1:{syslog_port}"),
                                "facility": "local4" }
                }
            })),
            ..StartOptions::default()
        },
    );
    let port = g.http_port;

    // Logging: JSON lines in the file, RFC 5424 datagrams on the socket, standard output too.
    let line = {
        let mut found = None;
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&log_path)
                && let Some(l) = text.lines().find(|l| l.contains("starting gammity"))
            {
                found = Some(l.to_owned());
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        found.expect("the start is in the log file")
    };
    let value: serde_json::Value = serde_json::from_str(&line).expect("a JSON log line");
    assert_eq!(value["level"], "INFO");
    assert_eq!(value["message"], "starting gammity");
    let mut buf = [0u8; 4096];
    let n = syslog.recv(&mut buf).expect("a syslog datagram");
    let datagram = String::from_utf8_lossy(&buf[..n]).into_owned();
    assert!(
        datagram.starts_with("<166>1 "),
        "local4.info = 20*8+6: {datagram}"
    );
    assert!(
        g.log().contains("starting gammity"),
        "standard output still logs"
    );

    // The playlist is off until the config turns it on (live, no restart).
    assert_eq!(
        get(port, "/playlist.m3u8", "gammity-e2e")
            .await
            .unwrap()
            .status,
        404
    );
    g.rewrite_section(
        "http",
        json!({
            "listeners": [{ "bind": format!("127.0.0.1:{port}") }],
            "playlist": { "enabled": true, "default_output": "ts" }
        }),
    );
    let playlist = wait_for("the playlist", async || {
        let r = get(port, "/playlist.m3u8", "gammity-e2e").await.ok()?;
        (r.status == 200).then(|| String::from_utf8_lossy(&r.body).into_owned())
    })
    .await;
    assert!(playlist.starts_with("#EXTM3U\n"), "{playlist}");
    assert!(
        playlist.contains(
            "#EXTINF:-1 tvg-id=\"od\" tvg-name=\"On demand\" group-title=\"Test\",On demand\n\
             http://127.0.0.1/play/od\n"
        ),
        "{playlist}"
    );
    assert!(playlist.contains("/play/live"), "{playlist}");

    // On demand: idle (and its source unused) until somebody watches.
    wait_for("the live stream on air", async || {
        (metric(port, "gammity_stream_onair{stream=\"live\"}").await == Some(1.0)).then_some(())
    })
    .await;
    assert_eq!(
        metric(port, "gammity_stream_idle{stream=\"od\"}").await,
        Some(1.0)
    );
    assert_eq!(
        metric(port, "gammity_stream_onair{stream=\"od\"}").await,
        Some(0.0)
    );
    assert_eq!(
        metric(port, "gammity_input_up{stream=\"od\",input=\"in\"}").await,
        Some(0.0)
    );
    // Fetching the playlist did not start it.
    assert!(!g.log().contains("on-demand stream started"), "{}", g.log());

    let conn = watch(port, "/play/od", 1316 * 3).await;
    // (The analyzer needs a window of data before it calls the stream on air.)
    wait_for("the on-demand stream on air", async || {
        (metric(port, "gammity_stream_onair{stream=\"od\"}").await == Some(1.0)).then_some(())
    })
    .await;
    assert_eq!(
        metric(port, "gammity_stream_idle{stream=\"od\"}").await,
        Some(0.0)
    );
    assert_eq!(
        metric(
            port,
            "gammity_stream_sessions{stream=\"od\",protocol=\"http_ts\"}"
        )
        .await,
        Some(1.0)
    );
    assert!(g.log().contains("on-demand stream started"));

    // The viewer leaves; after the idle timeout the stream stops again.
    drop(conn);
    wait_for("the stream idle again", async || {
        (metric(port, "gammity_stream_idle{stream=\"od\"}").await == Some(1.0)).then_some(())
    })
    .await;
    assert!(g.log().contains("on-demand stream stopped"), "{}", g.log());
}
