//! JPEG previews with the real binary and the real `ffmpeg`.
//!
//! `ffmpeg` is started through a wrapper script (`settings.ffmpeg_path`) that logs the start
//! and the end of every process, so the tests can count how many `ffmpeg` processes gammity
//! really started and how many ran at the same time.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gammity_e2e::config::file_input;
use gammity_e2e::hls::{Reply, get};
use gammity_e2e::process::{Gammity, StartOptions, TempDir};
use gammity_e2e::require_tool;
use gammity_output::preview::{is_jpeg, jpeg_dimensions};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A script that logs `S <pid>` when it starts, runs the real `ffmpeg` and logs `E <pid>`.
struct CountingFfmpeg {
    script: PathBuf,
    log: PathBuf,
}

impl CountingFfmpeg {
    fn new(dir: &Path) -> Self {
        let real = std::process::Command::new("sh")
            .args(["-c", "command -v ffmpeg"])
            .output()
            .expect("sh");
        let real = String::from_utf8_lossy(&real.stdout).trim().to_owned();
        assert!(!real.is_empty(), "ffmpeg not found");
        let log = dir.join("ffmpeg.log");
        let script = dir.join("counting-ffmpeg");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"S $$\" >> '{log}'\n'{real}' \"$@\"\nrc=$?\necho \"E $$\" >> '{log}'\nexit $rc\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { script, log }
    }

    fn settings(&self) -> Value {
        json!({ "ffmpeg_path": self.script })
    }

    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Number of `ffmpeg` processes started so far.
    fn starts(&self) -> usize {
        self.lines().iter().filter(|l| l.starts_with("S ")).count()
    }

    /// Most processes that ran at the same time.
    fn peak(&self) -> usize {
        let (mut now, mut peak) = (0usize, 0usize);
        for l in self.lines() {
            if l.starts_with("S ") {
                now += 1;
                peak = peak.max(now);
            } else if l.starts_with("E ") {
                now = now.saturating_sub(1);
            }
        }
        peak
    }
}

fn preview_stream(id: &str, fixture: &str, preview: &Value) -> Value {
    json!({
        "id": id,
        "inputs": [file_input(fixture)],
        "outputs": [{ "type": "http_ts", "id": "http" }, preview],
    })
}

async fn wait_picture(port: u16, path: &str, timeout: Duration) -> Reply {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(r) = get(port, path, "gammity-e2e").await
            && r.status == 200
        {
            return r;
        }
        assert!(Instant::now() < deadline, "no picture from {path}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The status line and headers of a `HEAD` request (a play URL never ends, so no `GET`).
async fn head(port: u16, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(
        format!(
            "HEAD {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Connection: close\r\n\r\n",
            gammity_e2e::auth::header_for(path)
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_codec_gives_a_jpeg_of_the_requested_width() {
    require_tool!("ffmpeg");
    for (fixture, width) in [
        ("h264_aac_spts.ts", 176),
        ("hevc_ac3_spts.ts", 208),
        ("mpeg2_mp2_spts.ts", 320),
    ] {
        let g = Gammity::start(json!([preview_stream(
            "s1",
            fixture,
            &json!({ "type": "preview", "id": "pv", "mode": "on_demand", "width": width })
        )]));
        let r = wait_picture(g.http_port, "/preview/s1.jpg", Duration::from_secs(30)).await;
        assert_eq!(r.header("content-type"), Some("image/jpeg"), "{fixture}");
        assert!(is_jpeg(&r.body), "{fixture}: SOI/EOI");
        assert_eq!(
            jpeg_dimensions(&r.body).map(|d| d.0),
            Some(width),
            "{fixture}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enabled_requests_never_start_ffmpeg() {
    require_tool!("ffmpeg");
    let dir = TempDir::new("pv-enabled");
    let ff = CountingFfmpeg::new(dir.path());
    let g = Gammity::start_with(
        json!([preview_stream(
            "s1",
            "h264_aac_spts.ts",
            &json!({ "type": "preview", "id": "pv", "mode": "enabled", "interval_s": 120 })
        )]),
        StartOptions {
            settings: Some(ff.settings()),
            ..StartOptions::default()
        },
    );
    let port = g.http_port;
    // Requests before the first picture are refused, not turned into decodes.
    // (The listener is up a moment before the output registers its path: wait out the 404.)
    let started = Instant::now();
    let early = loop {
        let r = get(port, "/preview/s1.jpg", "gammity-e2e").await.unwrap();
        if r.status != 404 || started.elapsed() > Duration::from_secs(10) {
            break r;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(early.status, 503);
    assert!(
        String::from_utf8_lossy(&early.body).starts_with("preview_pending"),
        "{}",
        String::from_utf8_lossy(&early.body)
    );
    assert_eq!(ff.starts(), 0);

    let first = wait_picture(port, "/preview/s1.jpg", Duration::from_secs(40)).await;
    let etag = first.header("etag").unwrap().to_owned();
    assert_eq!(ff.starts(), 1);

    // 100 requests per second for three seconds.
    for _ in 0..3 {
        let second = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..100 {
            tasks.push(tokio::spawn(async move {
                get(port, "/preview/s1.jpg", "gammity-e2e").await.unwrap()
            }));
        }
        for t in tasks {
            let r = t.await.unwrap();
            assert_eq!(r.status, 200);
            assert_eq!(r.header("etag"), Some(etag.as_str()));
        }
        tokio::time::sleep(Duration::from_secs(1).saturating_sub(second.elapsed())).await;
    }
    assert_eq!(ff.starts(), 1, "300 requests started no ffmpeg");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_demand_twenty_concurrent_requests_start_one_ffmpeg() {
    require_tool!("ffmpeg");
    let dir = TempDir::new("pv-ondemand");
    let ff = CountingFfmpeg::new(dir.path());
    let g = Gammity::start_with(
        json!([preview_stream(
            "s1",
            "h264_aac_spts.ts",
            &json!({ "type": "preview", "id": "pv", "mode": "on_demand", "cache_s": 60 })
        )]),
        StartOptions {
            settings: Some(ff.settings()),
            ..StartOptions::default()
        },
    );
    let port = g.http_port;
    // Let the stream run until a keyframe fragment exists (the first request waits for it
    // as well, but then the 20 requests below all find the stream warm).
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(ff.starts(), 0, "nothing happens before the first request");
    for round in 0..2 {
        let mut tasks = Vec::new();
        for _ in 0..20 {
            tasks.push(tokio::spawn(async move {
                get(port, "/preview/s1.jpg", "gammity-e2e").await.unwrap()
            }));
        }
        let mut etags = Vec::new();
        for t in tasks {
            let r = t.await.unwrap();
            assert_eq!(r.status, 200, "round {round}");
            etags.push(r.header("etag").unwrap().to_owned());
        }
        etags.dedup();
        assert_eq!(etags.len(), 1);
        assert_eq!(
            ff.starts(),
            1,
            "round {round}: exactly one ffmpeg, then none"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_streams_never_run_more_ffmpeg_than_preview_concurrency() {
    require_tool!("ffmpeg");
    let dir = TempDir::new("pv-fifty");
    let ff = CountingFfmpeg::new(dir.path());
    let streams: Vec<Value> = (0..50)
        .map(|i| {
            preview_stream(
                &format!("s{i}"),
                "h264_aac_spts.ts",
                &json!({ "type": "preview", "id": "pv", "mode": "enabled", "interval_s": 10 }),
            )
        })
        .collect();
    let mut settings = ff.settings();
    settings["preview_concurrency"] = json!(2);
    let g = Gammity::start_with(
        Value::Array(streams),
        StartOptions {
            settings: Some(settings),
            ..StartOptions::default()
        },
    );
    let port = g.http_port;
    for i in 0..50 {
        let r = wait_picture(port, &format!("/preview/s{i}.jpg"), Duration::from_secs(60)).await;
        assert!(is_jpeg(&r.body), "s{i}");
    }
    assert!(ff.starts() >= 50, "{} ffmpeg starts", ff.starts());
    assert!(
        ff.peak() <= 2,
        "{} ffmpeg processes at the same time",
        ff.peak()
    );
    eprintln!("ffmpeg starts: {}, peak: {}", ff.starts(), ff.peak());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_ffmpeg_in_path_gammity_starts_normally_and_answers_503() {
    let dir = TempDir::new("pv-nopath");
    // A PATH without any executables: neither ffmpeg nor nice are found.
    let g = Gammity::start_with(
        json!([preview_stream(
            "s1",
            "h264_aac_spts.ts",
            &json!({ "type": "preview", "id": "pv" })
        )]),
        StartOptions {
            env: vec![("PATH".to_owned(), dir.path().as_os_str().to_owned())],
            ..StartOptions::default()
        },
    );
    let port = g.http_port;
    let r = get(port, "/preview/s1.jpg", "gammity-e2e").await.unwrap();
    assert_eq!(r.status, 503);
    assert!(
        String::from_utf8_lossy(&r.body).starts_with("preview_unavailable"),
        "{}",
        String::from_utf8_lossy(&r.body)
    );
    let r = get(port, "/api/v1/streams/s1/preview.jpg", "gammity-e2e")
        .await
        .unwrap();
    assert_eq!(r.status, 503);
    let body: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(body["error"]["code"], "preview_unavailable");
    let system = get(port, "/api/v1/system", "gammity-e2e").await.unwrap();
    let system: Value = serde_json::from_slice(&system.body).unwrap();
    assert_eq!(system["data"]["ffmpeg"], false);
    // The rest of gammity works: the stream is served.
    let (status, text) = head(port, "/play/s1").await;
    assert_eq!(status, 200, "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabled_previews_are_404() {
    let g = Gammity::start(json!([preview_stream(
        "s1",
        "h264_aac_spts.ts",
        &json!({ "type": "preview", "id": "pv", "mode": "disabled" })
    )]));
    let r = get(g.http_port, "/preview/s1.jpg", "gammity-e2e")
        .await
        .unwrap();
    assert_eq!(r.status, 404);
    assert!(
        String::from_utf8_lossy(&r.body).starts_with("preview_disabled"),
        "{}",
        String::from_utf8_lossy(&r.body)
    );
}
