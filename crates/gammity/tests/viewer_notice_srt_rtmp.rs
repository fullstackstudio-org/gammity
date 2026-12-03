//! `on_limit: "notice"` of the per-viewer limit on an SRT listener and on RTMP play: the
//! older connection of a viewer over its limit goes on with the notice stream for `notice_s`
//! (as a session of that stream, on the same connection, as one continuous stream), then ends.
//!
//! SRT: a caller built on `gammity_srt`; the test checks the continuity counters and the PCR
//! timeline of everything the caller received across the switch. RTMP: ffprobe plays and
//! decodes (skipped with a note when ffprobe is missing); the test checks that it decoded on
//! past the switch with time stamps that never go back.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{Server, fixture};
use gammity_api::auth::viewer_token::{Claims, Key, Keyring};
use gammity_config::model::{SigningAlg, SigningKey};
use gammity_config::secret::Secret;
use gammity_core::Session;

const SECRET: &str = "test-secret-of-at-least-32-characters!";
const WAIT: Duration = Duration::from_secs(20);
const REPLACED: &str = "replaced_by_newer_session";
/// `notice_s` of the config.
const NOTICE_S: u64 = 3;

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn config(srt_port: u16, rtmp_port: u16) -> String {
    let file = fixture("h264_aac_spts.ts");
    let input = format!(r#"[{{ "type": "file", "id": "f", "path": "{file}" }}]"#);
    format!(
        r#"{{ "version": 1,
          "rtmp": {{ "listeners": [{{ "bind": "127.0.0.1:{rtmp_port}" }}], "app": "live" }},
          "auth": {{
            "play": {{ "backend": "noticed" }},
            "backends": [
              {{ "type": "signed", "id": "noticed",
                 "keys": [{{ "kid": "n1", "secret": "{SECRET}" }}],
                 "limits": {{ "max_streams": 1, "on_limit": "notice", "notice_stream": "slate",
                              "notice_s": {NOTICE_S} }} }}
            ] }},
          "streams": [
            {{ "id": "n", "inputs": {input}, "outputs": [
                {{ "type": "http_ts", "id": "http" }},
                {{ "type": "srt", "id": "srt", "mode": "listener", "host": "127.0.0.1",
                   "port": {srt_port} }},
                {{ "type": "rtmp", "id": "play", "mode": "listener" }} ] }},
            {{ "id": "slate", "inputs": {input}, "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
          ] }}"#
    )
}

fn token(viewer: &str, jti: &str) -> String {
    let keyring = Keyring::new(vec![
        Key::from_config(&SigningKey {
            kid: "n1".to_owned(),
            alg: SigningAlg::Hs256,
            secret: Some(Secret::new(SECRET)),
            public_key: None,
            created: None,
            retire_at: None,
        })
        .unwrap(),
    ]);
    keyring.keys()[0]
        .sign(&Claims {
            exp: now() + 600,
            sub: Some(viewer.to_owned()),
            jti: Some(jti.to_owned()),
            ..Claims::default()
        })
        .unwrap()
}

async fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// The live session of `viewer` on `protocol`.
fn session_of(s: &Server, viewer: &str, protocol: &str) -> Option<Arc<Session>> {
    s.sessions
        .list()
        .into_iter()
        .find(|x| x.viewer() == Some(viewer) && x.protocol().as_str() == protocol && !x.is_closed())
}

/// The session of the notice stream that took over a connection of `user` on `protocol`.
fn notice_session(s: &Server, user: &str, protocol: &str) -> Option<Arc<Session>> {
    s.sessions.list().into_iter().find(|x| {
        x.stream().as_str() == "slate"
            && x.user() == Some(user)
            && x.protocol().as_str() == protocol
    })
}

async fn on_air(s: &Server, ids: &[&str]) {
    for id in ids {
        s.wait_until("streams on air", async |s| {
            s.row(id).await["status"] == "onair"
        })
        .await;
    }
}

/// What the transport stream a client received says about its continuity.
#[derive(Debug, Default)]
struct Continuity {
    packets: usize,
    /// Packets whose continuity counter does not follow the previous one of their PID
    /// (a repeated counter without payload change is allowed by the standard; it is counted
    /// as fine).
    cc_errors: usize,
    /// PCRs that went back, or jumped forward by more than a second.
    pcr_jumps: usize,
    pcrs: usize,
}

fn continuity(ts: &[u8]) -> Continuity {
    let mut c = Continuity::default();
    let mut last_cc: HashMap<u16, u8> = HashMap::new();
    let mut last_pcr: Option<u64> = None;
    for p in ts.as_chunks::<188>().0 {
        if p[0] != 0x47 {
            continue;
        }
        c.packets += 1;
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        if pid == 0x1FFF {
            continue;
        }
        let afc = (p[3] >> 4) & 0x3;
        let cc = p[3] & 0x0F;
        let has_payload = afc & 0x1 != 0;
        let discontinuity = afc & 0x2 != 0 && p[4] > 0 && p[5] & 0x80 != 0;
        if has_payload {
            if let Some(prev) = last_cc.get(&pid)
                && !discontinuity
                && cc != (prev + 1) & 0x0F
                && cc != *prev
            {
                c.cc_errors += 1;
            }
            last_cc.insert(pid, cc);
        }
        if afc & 0x2 != 0 && p[4] >= 7 && p[5] & 0x10 != 0 {
            let base = (u64::from(p[6]) << 25)
                | (u64::from(p[7]) << 17)
                | (u64::from(p[8]) << 9)
                | (u64::from(p[9]) << 1)
                | (u64::from(p[10]) >> 7);
            c.pcrs += 1;
            if let Some(prev) = last_pcr {
                let delta = base.wrapping_sub(prev) & ((1 << 33) - 1);
                // Back, or more than one second (90 kHz) ahead.
                if delta > 90_000 {
                    c.pcr_jumps += 1;
                }
            }
            last_pcr = Some(base);
        }
    }
    c
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_srt_caller_over_the_limit_plays_the_notice_on_the_same_connection() {
    let srt_port = free_udp_port();
    let s = Server::start("viewer-notice-srt", &config(srt_port, free_tcp_port())).await;
    on_air(&s, &["n", "slate"]).await;

    let opts = gammity_srt::SrtOptions {
        latency: Duration::from_millis(120),
        connect_timeout: Duration::from_secs(2),
        local_ip: Some("127.0.0.1".parse().unwrap()),
        streamid: Some(format!("#!::r=n,s={},m=request", token("hal", "h1"))),
        ..gammity_srt::SrtOptions::default()
    };
    let remote = format!("127.0.0.1:{srt_port}");
    let mut caller = tokio::time::timeout(WAIT, async {
        loop {
            match gammity_srt::connect(&remote, &opts).await {
                Ok(c) => return c,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .expect("the SRT listener accepts the caller");

    // Everything the caller receives, from the first message to the end of the notice.
    let reader = tokio::spawn(async move {
        let mut data = Vec::new();
        let mut arrivals = Vec::new();
        while let Ok(Some(msg)) = tokio::time::timeout(WAIT, caller.recv()).await {
            arrivals.push(Instant::now());
            data.extend_from_slice(&msg);
        }
        (data, arrivals)
    });

    wait("hal's SRT session", || {
        session_of(&s, "hal", "srt").is_some()
    })
    .await;
    let srt = session_of(&s, "hal", "srt").unwrap();
    wait("the SRT caller gets data", || srt.bytes_sent.get() > 60_000).await;

    // The same viewer plays over HTTP-TS: the SRT connection switches to the notice stream.
    let (_, _newer) = s
        .open_stream(&format!("/play/n?token={}", token("hal", "h2")), 1316)
        .await;
    wait("the SRT session is replaced", || srt.is_closed()).await;
    let switched_at = Instant::now();
    assert_eq!(srt.close_reason(), Some(REPLACED));
    let slate = notice_session(&s, "hal", "srt").expect("a notice session on the SRT connection");
    assert_eq!(slate.viewer(), None, "the notice session does not count");
    assert_eq!(slate.remote(), srt.remote(), "the same connection");
    wait("the notice session sends data", || {
        slate.bytes_sent.get() > 20_000
    })
    .await;

    let (data, arrivals) = tokio::time::timeout(WAIT * 2, reader)
        .await
        .expect("the caller is disconnected after the notice")
        .unwrap();
    assert_eq!(slate.close_reason(), Some("max_duration"));
    let last = *arrivals.last().unwrap();
    assert!(
        last >= switched_at + Duration::from_secs(NOTICE_S) - Duration::from_millis(800),
        "the notice played for about notice_s ({:?})",
        last.saturating_duration_since(switched_at)
    );
    let after = arrivals.iter().filter(|t| **t > switched_at).count();
    assert!(
        after > 50,
        "the connection kept delivering after the switch ({after} messages)"
    );
    // The fixture is a small stream (about 24 kB/s): some 6 s of it.
    let c = continuity(&data);
    eprintln!("SRT capture: {c:?}, {after} messages after the switch");
    assert!(c.packets > 600, "{c:?}");
    assert!(c.pcrs > 20, "{c:?}");
    assert_eq!(
        c.cc_errors, 0,
        "continuity counters run on across the switch"
    );
    assert_eq!(c.pcr_jumps, 0, "the PCR timeline runs on across the switch");
    assert!(session_of(&s, "hal", "srt").is_none());
    assert_eq!(s.sessions.viewer_sessions("hal").len(), 1);
}

/// ffprobe as an RTMP player of `url` until the stream ends: every decoded frame as (stream
/// index, pts in milliseconds), and its stderr. `None` without ffprobe.
fn ffprobe_play(url: &str) -> Option<(Vec<(u32, i64)>, String)> {
    let out = Command::new("ffprobe")
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-rw_timeout",
            "15000000",
            "-show_entries",
            "frame=stream_index,pts_time",
            "-of",
            "csv=p=0",
            url,
        ])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let frames = stdout
        .lines()
        .filter_map(|l| {
            let mut parts = l.split(',').map(str::trim);
            let stream: u32 = parts.next()?.parse().ok()?;
            let pts: f64 = parts.next()?.parse().ok()?;
            #[allow(clippy::cast_possible_truncation)]
            Some((stream, (pts * 1000.0).round() as i64))
        })
        .collect();
    Some((frames, String::from_utf8_lossy(&out.stderr).into_owned()))
}

fn have_ffprobe() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_rtmp_player_over_the_limit_plays_the_notice_on_the_same_connection() {
    if !have_ffprobe() {
        eprintln!("SKIPPED RTMP notice: ffprobe not available");
        return;
    }
    let rtmp_port = free_tcp_port();
    let s = Server::start("viewer-notice-rtmp", &config(free_udp_port(), rtmp_port)).await;
    on_air(&s, &["n", "slate"]).await;

    let url = format!(
        "rtmp://127.0.0.1:{rtmp_port}/live/n?token={}",
        token("ivy", "i1")
    );
    let started = Instant::now();
    let player = tokio::task::spawn_blocking(move || ffprobe_play(&url));

    wait("ivy's RTMP session", || {
        session_of(&s, "ivy", "rtmp").is_some()
    })
    .await;
    let rtmp = session_of(&s, "ivy", "rtmp").unwrap();
    wait("the RTMP player gets data", || {
        rtmp.bytes_sent.get() > 60_000
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    let (_, _newer) = s
        .open_stream(&format!("/play/n?token={}", token("ivy", "i2")), 1316)
        .await;
    wait("the RTMP session is replaced", || rtmp.is_closed()).await;
    let switch_ms = i64::try_from(started.elapsed().as_millis()).unwrap();
    assert_eq!(rtmp.close_reason(), Some(REPLACED));
    let slate = notice_session(&s, "ivy", "rtmp").expect("a notice session on the RTMP connection");
    assert_eq!(slate.viewer(), None, "the notice session does not count");
    assert_eq!(slate.remote(), rtmp.remote(), "the same connection");
    wait("the notice session sends data", || {
        slate.bytes_sent.get() > 20_000
    })
    .await;

    let (frames, stderr) = tokio::time::timeout(WAIT * 2, player)
        .await
        .expect("ffprobe ends after the notice")
        .unwrap()
        .expect("ffprobe ran");
    let ended_ms = i64::try_from(started.elapsed().as_millis()).unwrap();
    eprintln!("ffprobe stderr: {stderr}");
    assert_eq!(slate.close_reason(), Some("max_duration"));
    assert!(
        ended_ms >= switch_ms + i64::try_from(NOTICE_S * 1000).unwrap() - 800,
        "the notice played for about notice_s ({switch_ms} ms, {ended_ms} ms)"
    );

    // FLV over RTMP: stream 0 is the video, 1 the audio.
    let video: Vec<i64> = frames.iter().filter(|f| f.0 == 0).map(|f| f.1).collect();
    let audio: Vec<i64> = frames.iter().filter(|f| f.0 == 1).map(|f| f.1).collect();
    eprintln!(
        "decoded {} video and {} audio frames",
        video.len(),
        audio.len()
    );
    assert!(!video.is_empty() && !audio.is_empty(), "{stderr}");
    for (name, pts) in [("video", &video), ("audio", &audio)] {
        let backwards = pts.windows(2).filter(|w| w[1] < w[0]).count();
        assert_eq!(backwards, 0, "{name} time stamps never go back: {pts:?}");
    }
    // Decoding went on past the switch, for about the notice's length: the play lasted from
    // its first frame to the end of the notice, minus the time before the first keyframe.
    let first = *video.first().unwrap();
    let span_ms = *video.last().unwrap() - first;
    let before_switch_ms = switch_ms - 1500;
    assert!(
        span_ms >= before_switch_ms + i64::try_from(NOTICE_S * 1000).unwrap() - 1500,
        "decoded {span_ms} ms of video, the switch came after {switch_ms} ms"
    );
    assert_eq!(s.sessions.viewer_sessions("ivy").len(), 1);
}
