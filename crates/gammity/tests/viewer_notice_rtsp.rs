//! `on_limit: "notice"` over RTSP play, end to end: a `signed` backend with a per-viewer limit
//! of one stream and a notice stream. An RTSP player of the viewer is the older session; a
//! newer HTTP-TS play of the same viewer makes the limit switch the RTSP connection to the
//! notice stream. Checked with a test client over interleaved TCP (the RTP of every track
//! stays one session: sequence numbers without a gap, time stamps that do not go back) and
//! with ffmpeg over UDP (it keeps decoding across the switch), plus the fallbacks: a notice
//! stream with other video ends the session as `kill_oldest`, one with other audio keeps that
//! track silent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::{Server, fixture};
use gammity_api::auth::viewer_token::{Claims, Key, Keyring};
use gammity_config::model::{SigningAlg, SigningKey};
use gammity_config::secret::Secret;
use gammity_core::Session;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const SECRET: &str = "test-secret-of-at-least-32-characters!";
const WAIT: Duration = Duration::from_secs(20);
const REPLACED: &str = "replaced_by_newer_session";
const NOTICE_S: u64 = 2;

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

/// Streams `n` (notice: `slate`, the same H.264/AAC), `v` (notice `slate265`: H.265 video)
/// and `o` (notice `slateopus`: H.264 with Opus), each with an `rtsp` and an `http_ts` output.
fn config(rtsp_port: u16, udp_min: u16) -> String {
    let input = |name: &str| {
        let file = fixture(name);
        format!(r#"[{{ "type": "file", "id": "f", "path": "{file}" }}]"#)
    };
    let main = input("h264_aac_spts.ts");
    let backend = |id: &str, notice: &str| {
        format!(
            r#"{{ "type": "signed", "id": "{id}",
                 "keys": [{{ "kid": "{id}", "secret": "{SECRET}" }}],
                 "limits": {{ "max_streams": 1, "on_limit": "notice", "notice_stream": "{notice}",
                              "notice_s": {NOTICE_S} }} }}"#
        )
    };
    let played = |id: &str, backend: &str| {
        format!(
            r#"{{ "id": "{id}", "inputs": {main}, "play": {{ "backend": "{backend}" }},
               "outputs": [{{ "type": "rtsp", "id": "rtsp" }}, {{ "type": "http_ts", "id": "http" }}] }}"#
        )
    };
    let slate = |id: &str, file: &str| {
        format!(
            r#"{{ "id": "{id}", "inputs": {}, "outputs": [{{ "type": "http_ts", "id": "http" }}] }}"#,
            input(file)
        )
    };
    format!(
        r#"{{ "version": 1,
          "rtsp": {{ "listeners": [{{ "bind": "127.0.0.1:{rtsp_port}" }}],
                     "udp_port_min": {udp_min}, "udp_port_max": {} }},
          "auth": {{ "play": {{ "backend": "same" }},
                     "backends": [{}, {}, {}] }},
          "streams": [{}, {}, {}, {}, {}, {}] }}"#,
        udp_min + 99,
        backend("same", "slate"),
        backend("video", "slate265"),
        backend("audio", "slateopus"),
        played("n", "same"),
        played("v", "video"),
        played("o", "audio"),
        slate("slate", "h264_aac_spts.ts"),
        slate("slate265", "hevc_ac3_spts.ts"),
        slate("slateopus", "h264_opus_spts.ts"),
    )
}

/// A token of backend `kid` for `viewer`.
fn token(kid: &str, viewer: &str, jti: &str) -> String {
    let keyring = Keyring::new(vec![
        Key::from_config(&SigningKey {
            kid: kid.to_owned(),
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
        tokio::time::sleep(Duration::from_millis(20)).await;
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

/// The session of stream `stream` for user `user`, live or not.
fn session_on(s: &Server, stream: &str, user: &str) -> Option<Arc<Session>> {
    s.sessions
        .list()
        .into_iter()
        .find(|x| x.stream().as_str() == stream && x.user() == Some(user))
}

async fn start(tag: &str) -> (Server, u16) {
    let rtsp_port = free_tcp_port();
    // A port pair range of its own per test (they run in parallel).
    let udp_min = 42_000
        + (u16::try_from(std::process::id() % 40).unwrap() * 200)
        + match tag {
            "rtsp-notice-tcp" => 0,
            "rtsp-notice-udp" => 100,
            _ => 50,
        };
    let s = Server::start(tag, &config(rtsp_port, udp_min)).await;
    for id in ["n", "v", "o", "slate", "slate265", "slateopus"] {
        s.wait_until("streams on air", async |s| {
            s.row(id).await["status"] == "onair"
        })
        .await;
    }
    (s, rtsp_port)
}

/// One RTP packet as the client saw it.
#[derive(Debug, Clone, Copy)]
struct Packet {
    at: Instant,
    channel: u8,
    seq: u16,
    ts: u32,
}

/// A minimal RTSP player with interleaved TCP transport.
struct Player {
    tcp: TcpStream,
    buf: Vec<u8>,
    cseq: u32,
    session: Option<String>,
}

enum Item {
    Response(u16, String, String),
    Frame(u8, Vec<u8>),
}

impl Player {
    async fn connect(port: u16) -> Self {
        Self {
            tcp: TcpStream::connect(("127.0.0.1", port)).await.unwrap(),
            buf: Vec::new(),
            cseq: 0,
            session: None,
        }
    }

    /// The next response or interleaved frame; `None` when the server closed.
    async fn next(&mut self) -> Option<Item> {
        loop {
            if self.buf.first() == Some(&b'$') && self.buf.len() >= 4 {
                let len = usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]]));
                if self.buf.len() >= 4 + len {
                    let channel = self.buf[1];
                    let data = self.buf[4..4 + len].to_vec();
                    self.buf.drain(..4 + len);
                    return Some(Item::Frame(channel, data));
                }
            } else if self.buf.starts_with(b"RTSP/")
                && let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let head = String::from_utf8_lossy(&self.buf[..end]).into_owned();
                let len: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())?
                    })
                    .unwrap_or(0);
                if self.buf.len() >= end + 4 + len {
                    let body =
                        String::from_utf8_lossy(&self.buf[end + 4..end + 4 + len]).into_owned();
                    self.buf.drain(..end + 4 + len);
                    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
                    return Some(Item::Response(status, head, body));
                }
            }
            let mut chunk = [0u8; 65_536];
            let n = match tokio::time::timeout(WAIT, self.tcp.read(&mut chunk)).await {
                Ok(Ok(n)) => n,
                Ok(Err(_)) => 0,
                Err(_) => panic!("the server sent nothing for {WAIT:?}"),
            };
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn request(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> (u16, String, String) {
        self.cseq += 1;
        let mut req = format!("{method} {uri} RTSP/1.0\r\nCSeq: {}\r\n", self.cseq);
        if let Some(s) = &self.session {
            req.push_str(&format!("Session: {s}\r\n"));
        }
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        self.tcp.write_all(req.as_bytes()).await.unwrap();
        loop {
            match self.next().await.expect("an answer") {
                Item::Response(status, head, body) => {
                    if let Some(id) = header(&head, "session") {
                        self.session = Some(id.split(';').next().unwrap().trim().to_owned());
                    }
                    return (status, head, body);
                }
                Item::Frame(..) => {}
            }
        }
    }

    /// DESCRIBE, SETUP of every track (interleaved 0-1, 2-3, ...) and PLAY of `path`; the
    /// track ids set up.
    async fn play(&mut self, port: u16, path: &str) -> Vec<u8> {
        let url = format!("rtsp://127.0.0.1:{port}/{path}");
        let (status, head, sdp) = self
            .request("DESCRIBE", &url, &[("Accept", "application/sdp")])
            .await;
        assert_eq!(status, 200, "DESCRIBE {path}: {head}");
        let base = header(&head, "content-base").unwrap().to_owned();
        let tracks: Vec<u8> = sdp
            .lines()
            .filter_map(|l| l.strip_prefix("a=control:trackID="))
            .map(|id| id.trim().parse().unwrap())
            .collect();
        for (i, id) in tracks.iter().enumerate() {
            let transport = format!("RTP/AVP/TCP;unicast;interleaved={}-{}", 2 * i, 2 * i + 1);
            let (status, head, _) = self
                .request(
                    "SETUP",
                    &format!("{base}trackID={id}"),
                    &[("Transport", &transport)],
                )
                .await;
            assert_eq!(status, 200, "SETUP: {head}");
        }
        let (status, head, _) = self.request("PLAY", &base, &[("Range", "npt=0-")]).await;
        assert_eq!(status, 200, "PLAY: {head}");
        tracks
    }

    /// Reads every RTP packet until the server ends the connection.
    async fn record(mut self) -> Vec<Packet> {
        let mut seen = Vec::new();
        while let Some(item) = self.next().await {
            if let Item::Frame(channel, p) = item
                && channel % 2 == 0
                && p.len() >= 12
            {
                seen.push(Packet {
                    at: Instant::now(),
                    channel,
                    seq: u16::from_be_bytes([p[2], p[3]]),
                    ts: u32::from_be_bytes([p[4], p[5], p[6], p[7]]),
                });
            }
        }
        seen
    }
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// Per channel: the sequence numbers go up by one with every packet.
fn assert_no_gaps(packets: &[Packet]) {
    let mut last: HashMap<u8, u16> = HashMap::new();
    for p in packets {
        if let Some(prev) = last.insert(p.channel, p.seq) {
            assert_eq!(
                p.seq,
                prev.wrapping_add(1),
                "channel {}: a gap in the sequence numbers",
                p.channel
            );
        }
    }
}

/// Per channel: the time stamps never go back (the fixtures have no B-frames) and never jump
/// ahead by more than `max_jump` seconds.
fn assert_time_goes_on(packets: &[Packet], clocks: &HashMap<u8, u32>, max_jump: f64) {
    let mut last: HashMap<u8, u32> = HashMap::new();
    for p in packets {
        if let Some(prev) = last.insert(p.channel, p.ts) {
            let step = p.ts.wrapping_sub(prev).cast_signed();
            assert!(step >= 0, "channel {}: time went back by {step}", p.channel);
            let secs = f64::from(step) / f64::from(clocks[&p.channel]);
            assert!(
                secs <= max_jump,
                "channel {}: time jumped {secs:.3} s",
                p.channel
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_rtsp_player_goes_on_with_the_notice_stream_in_the_same_rtp_session() {
    let (s, port) = start("rtsp-notice-tcp").await;
    let mut player = Player::connect(port).await;
    let path = format!("n?token={}", token("same", "fay", "f1"));
    let tracks = player.play(port, &path).await;
    assert_eq!(tracks, vec![0, 1], "video and audio offered");
    let old = session_of(&s, "fay", "rtsp").expect("fay's RTSP session");
    let recording = tokio::spawn(player.record());
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // A newer play of the same viewer: the RTSP session is over the limit.
    let (_, _newer) = s
        .open_stream(
            &format!("/play/n?token={}", token("same", "fay", "f2")),
            1316,
        )
        .await;
    wait("the RTSP session is switched", || old.is_closed()).await;
    let switched = Instant::now();
    assert_eq!(old.close_reason(), Some(REPLACED));
    let notice = session_on(&s, "slate", "fay").expect("a session of the notice stream");
    assert_eq!(notice.protocol().as_str(), "rtsp");
    assert_eq!(notice.remote(), old.remote(), "on the same RTSP connection");
    assert_eq!(notice.viewer(), None, "the notice session does not count");

    let packets = tokio::time::timeout(WAIT, recording)
        .await
        .expect("the notice ends and with it the connection")
        .unwrap();
    let ended = switched.elapsed();
    assert_eq!(notice.close_reason(), Some("max_duration"));
    assert!(
        ended >= Duration::from_secs(NOTICE_S) - Duration::from_millis(300)
            && ended < Duration::from_secs(NOTICE_S + 6),
        "the notice ends after notice_s ({ended:?})"
    );
    assert!(
        notice.bytes_sent.get() > 0,
        "the notice session delivered data"
    );

    // One RTP session per track all along: no sequence gap, time does not go back, and the
    // switch is no bigger a jump than the time it took.
    assert_no_gaps(&packets);
    let clocks = HashMap::from([(0, 90_000), (2, 48_000)]);
    assert_time_goes_on(&packets, &clocks, 1.0);
    for channel in [0u8, 2] {
        let before = packets
            .iter()
            .filter(|p| p.channel == channel && p.at < switched)
            .count();
        let after = packets
            .iter()
            .filter(|p| p.channel == channel && p.at > switched + Duration::from_millis(500))
            .count();
        assert!(
            before > 10 && after > 20,
            "channel {channel}: {before} packets before the switch, {after} after"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_notice_stream_that_does_not_fit_the_sdp_ends_the_session_or_mutes_a_track() {
    let (s, port) = start("rtsp-notice-fallbacks").await;

    // Other video (H.265 for an H.264 session): the session ends as with kill_oldest.
    let mut player = Player::connect(port).await;
    player
        .play(port, &format!("v?token={}", token("video", "gil", "g1")))
        .await;
    let old = session_of(&s, "gil", "rtsp").expect("gil's RTSP session");
    let recording = tokio::spawn(player.record());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (_, _newer) = s
        .open_stream(
            &format!("/play/v?token={}", token("video", "gil", "g2")),
            1316,
        )
        .await;
    wait("the RTSP session ends", || old.is_closed()).await;
    assert_eq!(old.close_reason(), Some(REPLACED));
    tokio::time::timeout(Duration::from_secs(5), recording)
        .await
        .expect("the connection ends")
        .unwrap();
    assert!(
        session_on(&s, "slate265", "gil").is_none(),
        "no notice session for a notice stream that does not fit"
    );

    // Other audio (Opus for an AAC session): the video goes on, the audio track is silent.
    let mut player = Player::connect(port).await;
    let tracks = player
        .play(port, &format!("o?token={}", token("audio", "hal", "h1")))
        .await;
    assert_eq!(tracks, vec![0, 1]);
    let old = session_of(&s, "hal", "rtsp").expect("hal's RTSP session");
    let recording = tokio::spawn(player.record());
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let (_, _newer) = s
        .open_stream(
            &format!("/play/o?token={}", token("audio", "hal", "h2")),
            1316,
        )
        .await;
    wait("the RTSP session is switched", || old.is_closed()).await;
    let switched = Instant::now();
    assert_eq!(old.close_reason(), Some(REPLACED));
    let notice = session_on(&s, "slateopus", "hal").expect("a session of the notice stream");
    let packets = tokio::time::timeout(WAIT, recording)
        .await
        .expect("the notice ends")
        .unwrap();
    assert_eq!(notice.close_reason(), Some("max_duration"));
    assert_no_gaps(&packets);
    let after = |channel: u8| {
        packets
            .iter()
            .filter(|p| p.channel == channel && p.at > switched + Duration::from_millis(500))
            .count()
    };
    assert!(after(0) > 20, "the video goes on: {}", after(0));
    assert_eq!(after(2), 0, "the audio track stays silent");
}

/// ffmpeg's decoded frame count, from `-progress`.
fn progress_frames(line: &str) -> Option<u64> {
    line.strip_prefix("frame=")?.trim().parse().ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ffmpeg_over_udp_keeps_decoding_across_the_switch() {
    if std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_err()
    {
        eprintln!("SKIPPED: ffmpeg not available");
        return;
    }
    let (s, port) = start("rtsp-notice-udp").await;
    let url = format!(
        "rtsp://127.0.0.1:{port}/n?token={}",
        token("same", "ivy", "i1")
    );
    let mut ffmpeg = tokio::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-nostdin", "-loglevel", "error"])
        .args(["-rtsp_transport", "udp", "-i", &url])
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "null",
            "-",
        ])
        .args(["-progress", "pipe:1", "-stats_period", "0.2"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(ffmpeg.stdout.take().unwrap()).lines();
    let mut stderr = ffmpeg.stderr.take().unwrap();
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });
    let mut frames = 0;
    let deadline = tokio::time::Instant::now() + WAIT;
    while frames < 25 {
        let line = tokio::time::timeout_at(deadline, lines.next_line())
            .await
            .expect("ffmpeg decodes")
            .unwrap()
            .expect("ffmpeg runs");
        frames = progress_frames(&line).unwrap_or(frames);
    }
    let old = session_of(&s, "ivy", "rtsp").expect("ivy's RTSP session");
    assert_eq!(old.peer_info(), Some("rtsp/udp"));
    let (_, _newer) = s
        .open_stream(
            &format!("/play/n?token={}", token("same", "ivy", "i2")),
            1316,
        )
        .await;
    wait("the RTSP session is switched", || old.is_closed()).await;
    assert_eq!(old.close_reason(), Some(REPLACED));
    let at_switch = frames;
    let notice = session_on(&s, "slate", "ivy").expect("a session of the notice stream");
    // Until ffmpeg gives up after the end of the notice (or the deadline).
    let deadline = tokio::time::Instant::now() + WAIT;
    while let Ok(Ok(Some(line))) = tokio::time::timeout_at(deadline, lines.next_line()).await {
        frames = progress_frames(&line).unwrap_or(frames);
    }
    let _ = ffmpeg.kill().await;
    let errors = errors.await.unwrap();
    eprintln!("ffmpeg: {at_switch} frames before the switch, {frames} in all; stderr: {errors}");
    wait("the notice ends", || notice.is_closed()).await;
    assert_eq!(notice.close_reason(), Some("max_duration"));
    // 25 frames/s for about `NOTICE_S` seconds of notice.
    assert!(
        frames >= at_switch + 25,
        "ffmpeg kept decoding after the switch ({at_switch} -> {frames})"
    );
}
