//! RTSP input against a real RTSP server: MediaMTX (MIT licensed, a test tool only) with ffmpeg
//! publishing the fixtures as elementary RTP streams. gammity pulls them over interleaved TCP
//! and over UDP (with Digest authentication), muxes them into TS and serves HTTP-TS; the
//! capture is checked with the own analyzer (clean CCs, PSI, PCR) and ffprobe (codecs, A/V,
//! monotonic timestamps).
//!
//! MediaMTX is looked up as `$MEDIAMTX`, `mediamtx` in `PATH` or `/opt/mediamtx/mediamtx`.
//! Without it (or ffmpeg/ffprobe) the scenarios are skipped with a message; `E2E_REQUIRE`
//! (`all` or `mediamtx`) makes that a failure.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use gammity_e2e::analyze::analyze;
use gammity_e2e::capture::play;
use gammity_e2e::hls::{get, wait_playlist};
use gammity_e2e::process::{ChildGuard, Gammity, TempDir, fixture_path, tcp_port};
use gammity_e2e::require_tool;
use gammity_e2e::tools::{ffprobe, mediamtx_path};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{PesHeader, TsPacket};
use serde_json::json;

const VIEWER: &str = "viewer";
const VIEWER_PASS: &str = "e2e-secret";

/// A MediaMTX instance on free ports with RTSP only.
struct Mediamtx {
    _child: ChildGuard,
    _dir: TempDir,
    port: u16,
    log: std::path::PathBuf,
}

impl Mediamtx {
    fn start(digest: bool) -> Self {
        let dir = TempDir::new("mediamtx");
        let port = tcp_port();
        // An even RTP port with RTCP right above it (UDP transport).
        let rtp = loop {
            let p = gammity_e2e::process::udp_port();
            if p.is_multiple_of(2) && std::net::UdpSocket::bind(("127.0.0.1", p + 1)).is_ok() {
                break p;
            }
        };
        let auth = if digest {
            format!(
                "rtspAuthMethods: [digest]\nauthMethod: internal\nauthInternalUsers:\n\
                 - user: {VIEWER}\n  pass: {VIEWER_PASS}\n  ips: []\n  permissions:\n  - action: read\n\
                 - user: publisher\n  pass: publisher\n  ips: []\n  permissions:\n  - action: publish\n"
            )
        } else {
            String::new()
        };
        let config = format!(
            "logLevel: info\nrtspAddress: 127.0.0.1:{port}\nrtpAddress: :{rtp}\nrtcpAddress: :{}\n\
             rtmp: no\nhls: no\nwebrtc: no\nsrt: no\nmoq: no\napi: no\nmetrics: no\npprof: no\nplayback: no\n\
             {auth}paths:\n  all_others:\n",
            rtp + 1
        );
        let path = dir.path().join("mediamtx.yml");
        std::fs::write(&path, config).unwrap();
        let log = dir.path().join("mediamtx.log");
        let child = Command::new(mediamtx_path().unwrap())
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mediamtx");
        let me = Self {
            _child: ChildGuard(child),
            _dir: dir,
            port,
            log,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "mediamtx did not start:\n{}",
                me.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        me
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// ffmpeg publishing a fixture (looped, in real time) to `url` as elementary RTP streams.
fn publish(fixture: &str, url: &str, args: &[&str]) -> ChildGuard {
    let child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-stream_loop",
            "-1",
            "-i",
        ])
        .arg(fixture_path(fixture))
        .args(args)
        .args(["-f", "rtsp", "-rtsp_transport", "tcp"])
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ffmpeg");
    ChildGuard(child)
}

/// The PTS of every PES that starts on `pid`.
fn pts_of(data: &[u8], pid: u16) -> Vec<u64> {
    data.as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .map(TsPacket::new)
        .filter(|p| p.pid() == pid && p.pusi())
        .filter_map(|p| PesHeader::parse(p.payload()?).ok()?.pts)
        .collect()
}

/// ffprobe's packet timestamps of the video stream (decode order) must increase.
fn ffprobe_video_dts_monotonic(path: &Path) {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=dts",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let dts: Vec<i64> = text
        .lines()
        .filter_map(|l| l.trim().trim_end_matches(',').parse().ok())
        .collect();
    assert!(dts.len() > 20, "ffprobe saw {} video packets", dts.len());
    for w in dts.windows(2) {
        assert!(
            w[1] > w[0],
            "video DTS not increasing: {} then {}",
            w[0],
            w[1]
        );
    }
}

async fn scenario(
    fixture: &str,
    publish_args: &[&str],
    transport: &str,
    digest: bool,
    want_audio: bool,
    video_codec: &str,
) {
    let mtx = Mediamtx::start(digest);
    let publisher_auth = if digest { "publisher:publisher@" } else { "" };
    let _ffmpeg = publish(
        fixture,
        &format!("rtsp://{publisher_auth}127.0.0.1:{}/cam", mtx.port),
        publish_args,
    );
    let mut input = json!({
        "type": "rtsp", "id": "cam",
        "url": format!("rtsp://127.0.0.1:{}/cam#{transport}", mtx.port),
    });
    if digest {
        input["username"] = json!(VIEWER);
        input["password"] = json!(VIEWER_PASS);
    }
    let mut g = Gammity::start(json!([{
        "id": "cam",
        "inputs": [input],
        "outputs": [
            { "type": "http_ts", "id": "http" },
            { "type": "hls", "id": "hls", "segment_s": 1, "window": 3 }
        ]
    }]));
    // About 5 s of the low-bitrate fixtures.
    let cap = play(&mut g, "cam", 64 * 1024).await;
    g.assert_alive();
    let what = format!("rtsp {fixture} {transport} digest={digest}");
    let a = analyze(&cap.data);
    a.assert_clean(&what);
    let pmt = a.pmts.values().next().unwrap();
    let video_pid = pmt.streams[0].pid;
    let pts = pts_of(&cap.data, video_pid);
    assert!(pts.len() > 50, "{what}: {} video PES", pts.len());

    let path = cap.path();
    let probe = ffprobe(&path);
    let codecs: Vec<&str> = probe
        .values()
        .flat_map(|s| s.values().map(|(_, c)| c.as_str()))
        .collect();
    assert!(codecs.contains(&video_codec), "{what}: {codecs:?}");
    if want_audio {
        assert!(codecs.contains(&"aac"), "{what}: {codecs:?}");
        let audio_pid = pmt.streams[1].pid;
        let apts = pts_of(&cap.data, audio_pid);
        assert!(apts.len() > 50, "{what}: {} audio PES", apts.len());
        for w in apts.windows(2) {
            assert!(w[1] > w[0], "{what}: audio PTS not increasing");
        }
        // Audio and video cover the same stretch of time. The exact lip sync is checked
        // against known timestamps in crates/gammity-input/tests/rtsp.rs; here the ends of
        // the capture only differ by the interleaving of the two tracks.
        let span = |v: &[u64]| (v[0], *v.last().unwrap());
        let (v0, v1) = span(&pts);
        let (a0, a1) = span(&apts);
        assert!(
            (v1 as i64 - a1 as i64).abs() < 54_000 && (v0 as i64 - a0 as i64).abs() < 90_000,
            "{what}: video {v0}..{v1}, audio {a0}..{a1}\n{}",
            g.log()
        );
    }
    ffprobe_video_dts_monotonic(&path);
    // The stream plays: ffprobe decodes frames from the capture.
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=nb_read_frames",
            "-of",
            "csv=p=0",
        ])
        .arg(&path)
        .output()
        .unwrap();
    // One line per program and per stream; take the largest count.
    let frames: u64 = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().trim_end_matches(',').parse().ok())
        .max()
        .unwrap_or(0);
    assert!(
        frames > 50,
        "{what}: {frames} decodable frames\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // TSDuck agrees on the continuity counters.
    if gammity_e2e::tools::have("tsp") {
        let issues = gammity_e2e::tools::tsp_continuity(&path);
        assert!(issues.is_empty(), "{what}: {issues:?}");
    }
    // The same input feeds the HLS output: segments are cut on the keyframes.
    let (_, pl) = wait_playlist(
        g.http_port,
        "/hls/cam/index.m3u8",
        2,
        Duration::from_secs(30),
    )
    .await;
    let seg = get(
        g.http_port,
        &format!("/hls/cam/{}", pl.segments[0].uri),
        "gammity-e2e",
    )
    .await
    .unwrap();
    assert!(
        seg.status == 200 && !seg.body.is_empty() && seg.body.len() % TS_PACKET_SIZE == 0,
        "{what}: segment {} answered {}",
        pl.segments[0].uri,
        seg.status
    );
    let log = g.log();
    assert!(log.contains("RTSP session playing"), "{what}: {log}");
    assert!(
        !log.contains(VIEWER_PASS),
        "{what}: the password leaked into the log"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtsp_h264_aac_interleaved_tcp() {
    require_tool!("ffmpeg");
    require_tool!("ffprobe");
    require_tool!("mediamtx");
    scenario(
        "h264_aac_spts.ts",
        &["-c:v", "copy", "-c:a", "aac", "-b:a", "32k"],
        "tcp",
        false,
        true,
        "h264",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtsp_h264_aac_udp_with_digest_auth() {
    require_tool!("ffmpeg");
    require_tool!("ffprobe");
    require_tool!("mediamtx");
    scenario(
        "h264_aac_spts.ts",
        &["-c:v", "copy", "-c:a", "aac", "-b:a", "32k"],
        "udp",
        true,
        true,
        "h264",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtsp_hevc_video_only() {
    require_tool!("ffmpeg");
    require_tool!("ffprobe");
    require_tool!("mediamtx");
    scenario(
        "hevc_ac3_spts.ts",
        &["-map", "0:v", "-c:v", "copy"],
        "tcp",
        false,
        false,
        "hevc",
    )
    .await;
}
