//! Cluster alignment end to end: three real `gammity run` processes on loopback
//! (`support/cluster.rs`), each running the stream `news` with `align` from a synthetic
//! source that carries the same content, one lagging the others by 0, 4 and 9 seconds
//! (the source of node `i` starts `lag` seconds after the fastest one and sends the same
//! frames from the first one), and a UDP output into a receiver of the test that records when
//! every keyframe arrives. The sources never stop: a node that is killed misses what they
//! send meanwhile and picks up where they are when it is back.
//!
//! The cluster clocks of the nodes are shifted against each other (the test hook of
//! `GAMMITY_TEST_CLUSTER_CLOCK_OFFSET_MS`), so a node that took its neighbour's clock for its
//! own would be seconds off.
//!
//! What it proves:
//!
//! - all three report `aligned` within 20 s of the last source starting (the first plan needs
//!   four keyframes of every member; the fastest server then waits out the 9 s its buffer
//!   still has to fill), and their outputs then carry every keyframe within 100 ms of each
//!   other (target: 11 s after the fastest, so the nodes hold 11, 7 and 2 s);
//! - killing and restarting the slowest node moves no target;
//! - killing the controller moves no target (a new decider adopts what the members apply and
//!   still knows the lag of the node that is away), and the survivors' outputs stay together;
//! - a full restart of the cluster lands on the same target.
//!
//! One node may receive the same encode through a restamping hop (the test moves every PTS,
//! DTS and PCR of its source by a constant that makes them wrap a few seconds in): it is
//! matched on its keyframe digests alone and aligns with the others (stage 3a). The hop then
//! moves its timestamps by 1.3 s, as a relay that fails over does: the node gets its new shift
//! in a new plan, and the target and every delay stay.
//!
//! The same alignment, and a restart of the slowest node, are repeated for a radio programme
//! (audio only, PCR on the audio PID) and for a channel passed on scrambled: those are
//! identified by a grid of their PCR instead of keyframes. Their receivers know the frames by
//! a tag the sources write into the payload of every audio and video packet.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

mod support;

use std::collections::BTreeMap;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gammity_core::stable::synth::{AUDIO_PID, SynthTs, VIDEO_PID};
use gammity_ts::TsPacket;
use gammity_ts::packet::TS_PACKET_SIZE;
use serde_json::{Value, json};
use support::cluster::{Options, TestCluster, free_port, get, send, try_send};

/// Frames per second of the synthetic source.
const FPS: u64 = 25;
/// A keyframe every second.
const GOP: u64 = 25;
/// The frame the fastest source sends when the sources start.
const FIRST_FRAME: u64 = 1000;
/// The PTS of frame 0 of the synthetic source.
const PTS_BASE: u64 = 900_000;
/// 90 kHz ticks per frame.
const FRAME_TICKS: u64 = 3600;
/// Keyframes of the nodes may differ by this much at the receivers.
const TOGETHER: Duration = Duration::from_millis(100);
/// Targets are the same within this (they are measured, not given).
const SAME_TARGET_MS: i64 = 150;
/// Where the sources of radio and scrambled channels tag every packet with its frame.
const TAG_AT: usize = 180;

/// What the synthetic source carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Clear video and audio: keyed by keyframes.
    Video,
    /// A radio programme: keyed by the PCR grid.
    Audio,
    /// Video and audio passed on scrambled: keyed by the PCR grid.
    Scrambled,
}

impl Mode {
    fn synth(self) -> SynthTs {
        let ts = SynthTs::new(GOP, 6);
        match self {
            Mode::Video => ts,
            Mode::Audio => ts.audio_only(),
            Mode::Scrambled => ts.scrambled(),
        }
    }
}

/// A synthetic source: the same frames on every node, `lag_s` later than the fastest.
struct Source {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Source {
    /// Sends frame `FIRST_FRAME + k` at `epoch + lag_s + k / FPS`.
    fn start(port: u16, lag_s: u64, epoch: Instant) -> Self {
        Self::start_as(Mode::Video, port, lag_s, epoch)
    }

    /// Like [`Source::start`], carrying `mode`; radio and scrambled frames are tagged.
    fn start_as(mode: Mode, port: u16, lag_s: u64, epoch: Instant) -> Self {
        Self::start_with(mode, port, lag_s, epoch, None)
    }

    /// Like [`Source::start_as`]; with `restamp`, every frame is tagged (so every keyframe has
    /// its own digest, as real pictures do) and its PTS, DTS and PCR are moved by that many
    /// 90 kHz ticks (zero: none), read for every frame: the same encode behind a hop that
    /// restamps it, and may move its offset (a relay that fails over).
    fn start_with(
        mode: Mode,
        port: u16,
        lag_s: u64,
        epoch: Instant,
        restamp: Option<Arc<AtomicU64>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut ts = mode.synth();
            ts.seek(FIRST_FRAME);
            let begin = epoch + Duration::from_secs(lag_s);
            let mut j = 0u64;
            while !flag.load(Ordering::Relaxed) {
                let due = begin + Duration::from_millis(j * 1000 / FPS);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                let mut bytes = ts.frames(1);
                if mode != Mode::Video || restamp.is_some() {
                    tag_frame(&mut bytes, FIRST_FRAME + j);
                }
                if let Some(offset) = &restamp {
                    restamp_packets(&mut bytes, offset.load(Ordering::Relaxed));
                }
                for chunk in bytes.chunks(7 * 188) {
                    let _ = sock.send_to(chunk, ("127.0.0.1", port));
                }
                j += 1;
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Where the keyframes of one output arrive.
struct Receiver {
    port: u16,
    frames: Arc<Mutex<BTreeMap<u64, Instant>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Receiver {
    /// A receiver of `mode`: it records the keyframes, or for radio and scrambled channels the
    /// first packet of every frame a keyframe would be on (one a second).
    fn start_as(mode: Mode) -> Self {
        let frame_of = match mode {
            Mode::Video => keyframe_of,
            Mode::Audio | Mode::Scrambled => tagged_second_of,
        };
        Self::start_with(frame_of)
    }

    fn start_with(frame_of: impl Fn(&[u8]) -> Option<u64> + Send + 'static) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let port = sock.local_addr().unwrap().port();
        let frames = Arc::new(Mutex::new(BTreeMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, flag) = (Arc::clone(&frames), Arc::clone(&stop));
        let handle = std::thread::spawn(move || {
            let mut buf = vec![0u8; 2048];
            while !flag.load(Ordering::Relaxed) {
                let Ok(n) = sock.recv(&mut buf) else {
                    continue;
                };
                let at = Instant::now();
                for packet in buf[..n].as_chunks::<188>().0 {
                    if let Some(frame) = frame_of(packet) {
                        seen.lock().unwrap().entry(frame).or_insert(at);
                    }
                }
            }
        });
        Self {
            port,
            frames,
            stop,
            handle: Some(handle),
        }
    }

    fn frames(&self) -> BTreeMap<u64, Instant> {
        self.frames.lock().unwrap().clone()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// The frame number of the video PES that starts in `packet` when it is a keyframe.
fn keyframe_of(packet: &[u8]) -> Option<u64> {
    if packet[0] != 0x47 || packet[1] & 0x40 == 0 {
        return None;
    }
    let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
    if pid != 0x100 {
        return None;
    }
    let mut at = 4;
    if packet[3] & 0x20 != 0 {
        at += 1 + usize::from(packet[4]);
    }
    let pes = packet.get(at..at + 14)?;
    if pes[..3] != [0, 0, 1] || pes[7] & 0x80 == 0 {
        return None;
    }
    let b = &pes[9..14];
    let pts = (u64::from(b[0] >> 1) & 7) << 30
        | u64::from(b[1]) << 22
        | u64::from(b[2] >> 1) << 15
        | u64::from(b[3]) << 7
        | u64::from(b[4] >> 1);
    let frame = pts.checked_sub(PTS_BASE)? / FRAME_TICKS;
    frame.is_multiple_of(GOP).then_some(frame)
}

/// The 33-bit mask of PTS and PCR bases.
const MASK33: u64 = (1 << 33) - 1;

/// Moves every PCR, PTS and DTS in `bytes` by `offset` 90 kHz ticks, around the 33-bit wrap:
/// what a hop that restamps a stream does.
fn restamp_packets(bytes: &mut [u8], offset: u64) {
    fn read_ts(b: &[u8]) -> u64 {
        (u64::from(b[0] >> 1) & 7) << 30
            | u64::from(b[1]) << 22
            | u64::from(b[2] >> 1) << 15
            | u64::from(b[3]) << 7
            | u64::from(b[4] >> 1)
    }
    fn write_ts(b: &mut [u8], v: u64) {
        b[0] = (b[0] & 0xF0) | (((v >> 30) & 7) as u8) << 1 | 1;
        b[1] = (v >> 22) as u8;
        b[2] = (((v >> 15) & 0x7F) as u8) << 1 | 1;
        b[3] = (v >> 7) as u8;
        b[4] = ((v & 0x7F) as u8) << 1 | 1;
    }
    for p in bytes.as_chunks_mut::<TS_PACKET_SIZE>().0 {
        let mut at = 4;
        if p[3] & 0x20 != 0 {
            let len = usize::from(p[4]);
            if len >= 7 && p[5] & 0x10 != 0 {
                let base = u64::from(p[6]) << 25
                    | u64::from(p[7]) << 17
                    | u64::from(p[8]) << 9
                    | u64::from(p[9]) << 1
                    | u64::from(p[10] >> 7);
                let base = base.wrapping_add(offset) & MASK33;
                p[6] = (base >> 25) as u8;
                p[7] = (base >> 17) as u8;
                p[8] = (base >> 9) as u8;
                p[9] = (base >> 1) as u8;
                p[10] = (p[10] & 0x7F) | (((base & 1) as u8) << 7);
            }
            at += 1 + len;
        }
        if p[1] & 0x40 == 0 || at + 14 > TS_PACKET_SIZE {
            continue;
        }
        let pes = &mut p[at..];
        if pes[..3] != [0, 0, 1] {
            continue;
        }
        let flags = pes[7] >> 6;
        if flags & 2 != 0 {
            let v = read_ts(&pes[9..14]).wrapping_add(offset) & MASK33;
            write_ts(&mut pes[9..14], v);
        }
        if flags == 3 && pes.len() >= 19 {
            let v = read_ts(&pes[14..19]).wrapping_add(offset) & MASK33;
            write_ts(&mut pes[14..19], v);
        }
    }
}

/// Writes frame number `frame` into every audio packet and every video packet that does not
/// start a PES (the payload of a scrambled one is garbled anyway).
fn tag_frame(bytes: &mut [u8], frame: u64) {
    for p in bytes.as_chunks_mut::<TS_PACKET_SIZE>().0 {
        let t = TsPacket::new(p);
        if (t.pid() == VIDEO_PID && !t.pusi()) || t.pid() == AUDIO_PID {
            p[TAG_AT..TAG_AT + 4].copy_from_slice(&u32::try_from(frame).unwrap().to_be_bytes());
        }
    }
}

/// The frame of a tagged packet, when it is on a whole second of the source.
fn tagged_second_of(packet: &[u8]) -> Option<u64> {
    let t = TsPacket::from_slice(packet)?;
    if !((t.pid() == VIDEO_PID && !t.pusi()) || t.pid() == AUDIO_PID) {
        return None;
    }
    let frame = u64::from(u32::from_be_bytes(
        packet[TAG_AT..TAG_AT + 4].try_into().ok()?,
    ));
    (frame >= FIRST_FRAME && frame.is_multiple_of(GOP)).then_some(frame)
}

/// The cluster of the test: three nodes with the same stream, one input port and one
/// receiver each.
struct Rig {
    cluster: TestCluster,
    inputs: Vec<u16>,
    receivers: Vec<Receiver>,
}

/// An operator and an observer token, to try the roles of the alignment routes.
const OPERATOR: &str = "gmt_test_operator_token_0123456789abcdef";
const OBSERVER: &str = "gmt_test_observer_token_0123456789abcdef";

fn token_entry(name: &str, role: &str, token: &str) -> Value {
    json!({
        "name": name,
        "role": role,
        "token_hash": gammity_api::auth::crypto::sha256_hex(token.as_bytes()),
    })
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// `GET path` of node `i` with `token` (`None`: the admin token of the harness): status and
/// body.
fn api_get(c: &TestCluster, i: usize, path: &str, token: Option<&str>) -> (u16, Value) {
    let header = token.map(bearer);
    let headers: Vec<(&str, &str)> = header
        .as_deref()
        .map(|h| vec![("Authorization", h)])
        .unwrap_or_default();
    let r = try_send(c.nodes[i].api(), "GET", path, None, &headers)
        .unwrap_or_else(|e| panic!("the API answers: {e}"));
    let json = serde_json::from_str(&r.body).unwrap_or(Value::Null);
    (r.status, json)
}

fn api_post(
    c: &TestCluster,
    i: usize,
    path: &str,
    body: &Value,
    token: Option<&str>,
) -> (u16, Value) {
    let header = token.map(bearer);
    let headers: Vec<(&str, &str)> = header
        .as_deref()
        .map(|h| vec![("Authorization", h)])
        .unwrap_or_default();
    let r = try_send(c.nodes[i].api(), "POST", path, Some(body), &headers)
        .unwrap_or_else(|e| panic!("the API answers: {e}"));
    let json = serde_json::from_str(&r.body).unwrap_or(Value::Null);
    (r.status, json)
}

/// What the API of alignment says once all three servers are aligned: the block of the
/// stream, the set, the filter, the roles of the retarget routes, the metrics and the audit.
fn check_api(c: &TestCluster, controller: usize, other: usize) {
    let controller_id = format!("n{controller}");
    // The block in the stream status, on a server that is not the decider.
    let (status, body) = api_get(c, other, "/api/v1/streams/news/status", None);
    assert_eq!(status, 200, "{body}");
    let block = &body["data"]["align"];
    assert_eq!(block["state"], "aligned", "{block}");
    assert_eq!(block["key"], "news");
    assert_eq!(block["decider"], controller_id.as_str(), "{block}");
    assert!(block["plan_age_ms"].as_u64().unwrap() < 5_000, "{block}");
    assert_eq!(block["floor_ms"], 2000);
    assert!(
        block["target_delay_ms"].as_u64().unwrap() >= 2000,
        "{block}"
    );
    assert!(block["lag_ms"].is_i64(), "{block}");
    assert!(block["clock_uncertain_ms"].is_i64(), "{block}");
    assert!(block["last_change"].is_u64(), "{block}");
    assert_eq!(block["retargets"], 0);
    // The set, with every member.
    for i in 0..3 {
        let (status, body) = api_get(c, i, "/api/v1/streams/news/align", Some(OBSERVER));
        assert_eq!(status, 200, "n{i}: {body}");
        assert_eq!(body["data"]["stream"], "news");
        let set = &body["data"]["set"];
        assert_eq!(set["key"], "news", "n{i}: {set}");
        assert_eq!(set["members"].as_array().unwrap().len(), 3, "n{i}: {set}");
        assert_eq!(
            (set["aligned"].as_u64(), set["present"].as_u64()),
            (Some(3), Some(3))
        );
        assert!(
            set["spread_ms"].as_i64().unwrap().abs() < 500,
            "n{i}: {set}"
        );
        assert!(set["worst_error_ms"].as_i64().unwrap() < 500, "n{i}: {set}");
    }
    assert_eq!(
        api_get(c, other, "/api/v1/streams/nope/align", None).0,
        404,
        "a stream without alignment"
    );
    // The filter.
    let (_, aligned) = api_get(c, other, "/api/v1/cluster/align?state=aligned", None);
    assert_eq!(aligned["data"]["streams"].as_array().unwrap().len(), 1);
    assert_eq!(aligned["data"]["node"], format!("n{other}").as_str());
    let (_, behind) = api_get(c, other, "/api/v1/cluster/align?state=behind", None);
    assert!(behind["data"]["streams"].as_array().unwrap().is_empty());
    assert!(behind["data"]["sets"].as_array().unwrap().is_empty());
    assert_eq!(
        api_get(c, other, "/api/v1/cluster/align?state=bogus", None).0,
        400
    );
    // The roles: an observer reads and may not ask; an operator may.
    let fit = json!({ "ids": ["news"], "action": "fit" });
    let (status, _) = api_post(
        c,
        other,
        "/api/v1/cluster/align/retarget",
        &fit,
        Some(OBSERVER),
    );
    assert_eq!(status, 403);
    let (status, _) = api_post(
        c,
        other,
        "/api/v1/streams/news/align/retarget",
        &json!({ "action": "fit" }),
        Some(OBSERVER),
    );
    assert_eq!(status, 403);
    let (status, body) = api_post(
        c,
        other,
        "/api/v1/cluster/align/retarget",
        &fit,
        Some(OPERATOR),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["keys"], json!(["news"]));
    assert_eq!(body["data"]["action"], "fit");
    // Forwarded by a member and asked of the decider itself: both are carried out.
    let (status, body) = api_post(
        c,
        other,
        "/api/v1/streams/news/align/retarget",
        &json!({ "action": "fit" }),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _) = api_post(
        c,
        controller,
        "/api/v1/streams/news/align/retarget",
        &json!({ "action": "tighten" }),
        Some(OPERATOR),
    );
    assert_eq!(status, 200);
    // What is wrong with the request.
    let unknown = json!({ "ids": ["ghost"], "action": "fit" });
    assert_eq!(
        api_post(c, other, "/api/v1/cluster/align/retarget", &unknown, None).0,
        404
    );
    let empty = json!({ "ids": [], "action": "fit" });
    assert_eq!(
        api_post(c, other, "/api/v1/cluster/align/retarget", &empty, None).0,
        400
    );
    let bad = json!({ "ids": ["news"], "action": "rise" });
    assert_eq!(
        api_post(c, other, "/api/v1/cluster/align/retarget", &bad, None).0,
        400
    );
    // The metrics.
    // The retargets above move the group target, so the stream may be converging again for a
    // moment: wait until it is back in step before reading the state gauge.
    c.wait_until(
        "the stream aligned in the metrics",
        Duration::from_secs(60),
        |c| {
            get(c.nodes[other].api(), "/metrics", &[]).is_some_and(|r| {
                r.body
                    .contains("gammity_stream_align_state{stream=\"news\",state=\"aligned\"} 1")
            })
        },
    );
    let r = get(c.nodes[other].api(), "/metrics", &[]).unwrap();
    for line in [
        "gammity_stream_align_steps_total{stream=\"news\",kind=\"wait\"}",
        "gammity_stream_align_retargets_total{stream=\"news\"}",
        "gammity_cluster_align_clock_bound_seconds{node=",
    ] {
        assert!(r.body.contains(line), "metrics miss {line}");
    }
    for name in ["delay", "target_delay", "error", "lag"] {
        assert!(
            r.body.contains(&format!(
                "gammity_stream_align_{name}_seconds{{stream=\"news\"}}"
            )),
            "metrics miss {name}"
        );
    }
    assert!(
        r.body
            .contains("gammity_stream_align_buffer_bytes{stream=\"news\"}")
    );
    // The audit log of the server that was asked.
    std::thread::sleep(Duration::from_millis(500));
    let (status, audit) = api_get(c, other, "/api/v1/audit?action=align", None);
    assert_eq!(status, 200, "{audit}");
    let text = audit.to_string();
    assert!(text.contains("align.retarget"), "{text}");
    assert!(text.contains("\"op\""), "the operator is named: {text}");
}

fn stream(input: u16, output: u16) -> Value {
    json!({
        "id": "news",
        "inputs": [ { "type": "udp", "id": "in", "address": "127.0.0.1", "port": input } ],
        "outputs": [ { "type": "udp", "id": "out", "address": "127.0.0.1", "port": output } ],
        "align": { "min_s": 2, "max_s": 30 },
    })
}

fn start_rig(tag: &str) -> Rig {
    start_rig_as(Mode::Video, tag)
}

fn start_rig_as(mode: Mode, tag: &str) -> Rig {
    start_rig_with(mode, tag, false)
}

/// Like [`start_rig_as`]; with `tagged`, the receivers find keyframes by the tags of the
/// sources instead of their PTS (which a restamping hop moves).
fn start_rig_with(mode: Mode, tag: &str, tagged: bool) -> Rig {
    let receivers: Vec<Receiver> = (0..3)
        .map(|_| {
            if tagged {
                Receiver::start_with(tagged_second_of)
            } else {
                Receiver::start_as(mode)
            }
        })
        .collect();
    let inputs: Vec<u16> = (0..3).map(|_| free_port()).collect();
    let mut options = Options::default();
    for (i, offset_ms) in [0i64, 1500, -2500].into_iter().enumerate() {
        let mut extra = json!({
            "streams": [stream(inputs[i], receivers[i].port)],
            "api_tokens": [
                token_entry("op", "operator", OPERATOR),
                token_entry("obs", "observer", OBSERVER),
            ],
        });
        // The extra config replaces `api_tokens`: keep the harness token in it.
        support::test_auth::add_token(&mut extra);
        options.extra.push((i, extra));
        options.env.push((
            i,
            "GAMMITY_TEST_CLUSTER_CLOCK_OFFSET_MS".to_owned(),
            offset_ms.to_string(),
        ));
    }
    let cluster = TestCluster::start(tag, 3, &options);
    Rig {
        cluster,
        inputs,
        receivers,
    }
}

/// `GET /api/v1/cluster/align` of node `i`.
fn align_view(c: &TestCluster, i: usize) -> Value {
    get(c.nodes[i].api(), "/api/v1/cluster/align", &[])
        .map(|r| r.json()["data"].clone())
        .unwrap_or(Value::Null)
}

/// The stream `news` of node `i` as its align view has it.
fn news(c: &TestCluster, i: usize) -> Value {
    align_view(c, i)["streams"]
        .as_array()
        .and_then(|l| l.iter().find(|s| s["stream"] == "news").cloned())
        .unwrap_or(Value::Null)
}

fn state(c: &TestCluster, i: usize) -> String {
    news(c, i)["state"].as_str().unwrap_or("").to_owned()
}

/// Waits until every node of `nodes` is aligned; on a timeout the panic shows the align view
/// of every node.
fn wait_aligned(c: &TestCluster, nodes: &[usize], what: &str, timeout: Duration) -> Duration {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if all_aligned(c, nodes) {
            return started.elapsed();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let views: Vec<String> = nodes
        .iter()
        .map(|&i| format!("n{i}: {}", align_view(c, i)))
        .collect();
    panic!("timed out waiting for {what}:\n{}", views.join("\n"));
}

fn all_aligned(c: &TestCluster, nodes: &[usize]) -> bool {
    nodes.iter().all(|&i| state(c, i) == "aligned")
}

/// The buffer node `i`'s plan asks, milliseconds.
fn target_delay(c: &TestCluster, i: usize) -> i64 {
    news(c, i)["target_delay_ms"].as_i64().unwrap_or(-1)
}

/// The set `news` as node `i` has it.
fn set(c: &TestCluster, i: usize) -> Value {
    align_view(c, i)["sets"]
        .as_array()
        .and_then(|l| l.iter().find(|s| s["key"] == "news").cloned())
        .unwrap_or(Value::Null)
}

/// The generation and target of the plan on `i` once they have not changed for 3 s (three
/// rounds of the decider) and all three members are aligned on it.
fn settled_plan(c: &TestCluster, i: usize) -> (u64, i64) {
    let read = |c: &TestCluster| {
        let s = set(c, i);
        let plan = (s["generation"].as_u64()?, s["target_ms"].as_i64()?);
        (s["aligned"].as_u64() == Some(3)).then_some(plan)
    };
    c.wait_for_value("a settled plan", Duration::from_secs(60), |c| {
        let before = read(c)?;
        std::thread::sleep(Duration::from_secs(3));
        read(c).filter(|now| *now == before)
    })
}

fn member(set: &Value, node: &str) -> Value {
    set["members"]
        .as_array()
        .and_then(|l| l.iter().find(|m| m["node"] == node).cloned())
        .unwrap_or(Value::Null)
}

/// The controller node `observers` agree on.
fn controller_of(c: &TestCluster, observers: &[usize]) -> Option<usize> {
    let ids: Vec<String> = observers
        .iter()
        .map(|&i| {
            get(c.nodes[i].api(), "/api/v1/cluster/controller", &[])
                .and_then(|r| r.json()["data"]["id"].as_str().map(str::to_owned))
                .unwrap_or_default()
        })
        .collect();
    let first = ids.first()?.clone();
    if first.is_empty() || ids.iter().any(|i| *i != first) {
        return None;
    }
    first.strip_prefix('n')?.parse().ok()
}

/// How far apart the nodes' outputs carry the keyframes both have of the frames from
/// `from_frame` on: the largest spread over those frames, and how many frames were compared.
fn spread(receivers: &[&Receiver], from_frame: u64) -> (Duration, usize) {
    let maps: Vec<BTreeMap<u64, Instant>> = receivers.iter().map(|r| r.frames()).collect();
    let mut worst = Duration::ZERO;
    let mut compared = 0;
    for frame in maps[0].keys().filter(|f| **f >= from_frame) {
        let times: Vec<Instant> = maps.iter().filter_map(|m| m.get(frame).copied()).collect();
        if times.len() != maps.len() {
            continue;
        }
        compared += 1;
        let (lo, hi) = (times.iter().min().unwrap(), times.iter().max().unwrap());
        worst = worst.max(*hi - *lo);
    }
    (worst, compared)
}

/// The newest frame every receiver has.
fn newest_common(receivers: &[&Receiver]) -> u64 {
    receivers
        .iter()
        .filter_map(|r| r.frames().keys().next_back().copied())
        .min()
        .unwrap_or(0)
}

fn assert_together(receivers: &[&Receiver], from_frame: u64, what: &str) {
    let (worst, compared) = spread(receivers, from_frame);
    assert!(
        compared >= 5,
        "{what}: only {compared} keyframes to compare"
    );
    if worst > TOGETHER {
        let maps: Vec<BTreeMap<u64, Instant>> = receivers.iter().map(|r| r.frames()).collect();
        let t0 = maps.iter().filter_map(|m| m.values().min().copied()).min();
        for (i, m) in maps.iter().enumerate() {
            let line: Vec<String> = m
                .range(from_frame..)
                .take(16)
                .map(|(f, t)| format!("{f}@{}ms", t.duration_since(t0.unwrap()).as_millis()))
                .collect();
            eprintln!("receiver {i}: {}", line.join(" "));
        }
    }
    assert!(
        worst <= TOGETHER,
        "{what}: keyframes {worst:?} apart over {compared} frames (limit {TOGETHER:?})"
    );
}

/// Waits until every node has switched to its planned delay (a node that held less before
/// stalls its output once, for as long as the difference, and the longest delay is 11 s), then
/// checks that the keyframes of the following seconds arrive together.
fn assert_settled(receivers: &[&Receiver], what: &str) {
    let from = newest_common(receivers) + 12 * FPS;
    std::thread::sleep(Duration::from_secs(21));
    assert_together(receivers, from, what);
}

fn near(a: i64, b: i64, what: &str) {
    assert!(
        (a - b).abs() <= SAME_TARGET_MS,
        "{what}: {a} ms against {b} ms"
    );
}

#[test]
fn three_servers_with_lags_of_0_4_and_9_seconds_align_and_stay_aligned() {
    let mut rig = start_rig("align");
    let nodes = [0usize, 1, 2];
    let controller = rig.cluster.stable_controller();
    // The controller is the fastest server, another the slowest: the kills below then are
    // two separate events.
    let slowest = (controller + 1) % 3;
    let middle = (controller + 2) % 3;
    let mut lags = [0u64; 3];
    lags[controller] = 0;
    lags[middle] = 4;
    lags[slowest] = 9;
    let epoch = Instant::now();
    let _sources: Vec<Source> = (0..3)
        .map(|i| Source::start(rig.inputs[i], lags[i], epoch))
        .collect();
    // The slowest source starts 9 s from now.
    std::thread::sleep(Duration::from_secs(9));

    // 1. Aligned within 20 s, and the outputs carry every keyframe together.
    let took = wait_aligned(
        &rig.cluster,
        &nodes,
        "all three aligned",
        Duration::from_secs(20),
    );
    eprintln!("aligned after {took:?}");
    let all: Vec<&Receiver> = rig.receivers.iter().collect();
    assert_settled(&all, "after the first alignment");
    // The group sends 11 s after the fastest server receives: it holds 11 s, the middle one
    // 7 s and the slowest 2 s.
    let delays: Vec<i64> = nodes
        .iter()
        .map(|&i| target_delay(&rig.cluster, i))
        .collect();
    near(delays[controller], 11_000, "the fastest holds 11 s");
    near(delays[middle], 7_000, "the middle one holds 7 s");
    near(delays[slowest], 2_000, "the slowest holds 2 s");
    check_api(&rig.cluster, controller, slowest);
    // `check_api` asks for Fit and Tighten. Tighten takes the target from the latest keyframe
    // of the slowest server, so it may move the target by a millisecond or two (a new
    // generation), and the decider handles a request on its next round (once a second): read
    // the plan only once it has stayed the same over a few rounds.
    let (generation, target) = settled_plan(&rig.cluster, controller);
    near(target, 11_000, "the group target");

    // 2. The slowest node is killed and comes back: no target moves anywhere.
    let node_id = |i: usize| format!("n{i}");
    rig.cluster.stop(slowest);
    std::thread::sleep(Duration::from_secs(6));
    rig.cluster.restart(slowest);
    wait_aligned(
        &rig.cluster,
        &nodes,
        "all three aligned again",
        Duration::from_secs(60),
    );
    for &i in &nodes {
        near(
            target_delay(&rig.cluster, i),
            delays[i],
            &format!("target of n{i} after the slowest came back"),
        );
    }
    let again = set(&rig.cluster, controller);
    assert_eq!(again["generation"].as_u64().unwrap(), generation);
    near(again["target_ms"].as_i64().unwrap(), target, "group target");
    assert_settled(&all, "after the slowest came back");

    // 3. The controller is killed: the others keep their targets and stay together; the new
    // decider adopts the plan and still knows the lag of the node that is away.
    let alive: Vec<usize> = nodes.iter().copied().filter(|&i| i != controller).collect();
    let killed_at = newest_common(&all);
    rig.cluster.stop(controller);
    let new_controller =
        rig.cluster
            .wait_for_value("a new controller", Duration::from_secs(40), |c| {
                controller_of(c, &alive).filter(|&n| n != controller)
            });
    assert_ne!(new_controller, controller);
    // A decider that takes over waits for the clocks (up to a minute) before it sends.
    rig.cluster.wait_until(
        "the new decider has taken over the plan",
        Duration::from_secs(120),
        |c| {
            let view = align_view(c, new_controller);
            view["decider"] == true
                && member(&set(c, new_controller), &node_id(controller))["present"] == false
        },
    );
    for &i in &alive {
        assert_eq!(state(&rig.cluster, i), "aligned", "n{i} after the change");
        near(
            target_delay(&rig.cluster, i),
            delays[i],
            &format!("target of n{i} after the controller changed"),
        );
    }
    let table = set(&rig.cluster, new_controller);
    assert_eq!(table["generation"].as_u64().unwrap(), generation);
    near(table["target_ms"].as_i64().unwrap(), target, "group target");
    // The lags are those of the whole set, the fastest (away) node included.
    let gone = member(&table, &node_id(controller));
    near(
        gone["lag_ms"].as_i64().unwrap(),
        0,
        "lag of the node that is away",
    );
    near(
        member(&table, &node_id(middle))["lag_ms"].as_i64().unwrap(),
        4_000,
        "lag of the middle node",
    );
    near(
        member(&table, &node_id(slowest))["lag_ms"]
            .as_i64()
            .unwrap(),
        9_000,
        "lag of the slowest node",
    );
    let survivors: Vec<&Receiver> = alive.iter().map(|&i| &rig.receivers[i]).collect();
    std::thread::sleep(Duration::from_secs(8));
    assert_together(&survivors, killed_at, "through the change of controller");

    // 4. The old controller returns: aligned again on its old target.
    rig.cluster.restart(controller);
    wait_aligned(
        &rig.cluster,
        &nodes,
        "all three aligned after the return",
        Duration::from_secs(90),
    );
    for &i in &nodes {
        near(
            target_delay(&rig.cluster, i),
            delays[i],
            &format!("target of n{i} after the controller came back"),
        );
    }
    assert_settled(&all, "after the controller came back");

    // 5. Everything restarts (the plans are in `plans.json` on every node by now, written at
    // most once a minute): the same target again.
    std::thread::sleep(Duration::from_secs(65));
    for &i in &nodes {
        rig.cluster.stop(i);
    }
    for &i in &nodes {
        rig.cluster.restart(i);
    }
    wait_aligned(
        &rig.cluster,
        &nodes,
        "all three aligned after a full restart",
        Duration::from_secs(90),
    );
    for &i in &nodes {
        near(
            target_delay(&rig.cluster, i),
            delays[i],
            &format!("target of n{i} after a full restart"),
        );
    }
    assert_settled(&all, "after a full restart");
}

/// Three servers with lags of 0, 4 and 9 s align a channel of `mode` (keyed by its PCR grid)
/// and hold 11, 7 and 2 s; the slowest is killed and comes back without moving a target.
fn three_servers_align_by_the_pcr_grid(mode: Mode, tag: &str) {
    let mut rig = start_rig_as(mode, tag);
    let nodes = [0usize, 1, 2];
    let controller = rig.cluster.stable_controller();
    let slowest = (controller + 1) % 3;
    let middle = (controller + 2) % 3;
    let mut lags = [0u64; 3];
    lags[middle] = 4;
    lags[slowest] = 9;
    let epoch = Instant::now();
    let _sources: Vec<Source> = (0..3)
        .map(|i| Source::start_as(mode, rig.inputs[i], lags[i], epoch))
        .collect();
    std::thread::sleep(Duration::from_secs(9));

    let took = wait_aligned(
        &rig.cluster,
        &nodes,
        "all three aligned",
        Duration::from_secs(20),
    );
    eprintln!("{mode:?}: aligned after {took:?}");
    let all: Vec<&Receiver> = rig.receivers.iter().collect();
    assert_settled(&all, "after the first alignment");
    let delays: Vec<i64> = nodes
        .iter()
        .map(|&i| target_delay(&rig.cluster, i))
        .collect();
    near(delays[controller], 11_000, "the fastest holds 11 s");
    near(delays[middle], 7_000, "the middle one holds 7 s");
    near(delays[slowest], 2_000, "the slowest holds 2 s");
    let generation = set(&rig.cluster, controller)["generation"]
        .as_u64()
        .unwrap();
    let target = set(&rig.cluster, controller)["target_ms"].as_i64().unwrap();
    near(target, 11_000, "the group target");

    rig.cluster.stop(slowest);
    std::thread::sleep(Duration::from_secs(6));
    rig.cluster.restart(slowest);
    wait_aligned(
        &rig.cluster,
        &nodes,
        "all three aligned again",
        Duration::from_secs(60),
    );
    for &i in &nodes {
        near(
            target_delay(&rig.cluster, i),
            delays[i],
            &format!("target of n{i} after the slowest came back"),
        );
    }
    let again = set(&rig.cluster, controller);
    assert_eq!(again["generation"].as_u64().unwrap(), generation);
    near(again["target_ms"].as_i64().unwrap(), target, "group target");
    assert_settled(&all, "after the slowest came back");
}

#[test]
fn three_servers_align_a_radio_programme_by_its_pcr() {
    three_servers_align_by_the_pcr_grid(Mode::Audio, "align-radio");
}

#[test]
fn three_servers_align_a_scrambled_channel_by_its_pcr() {
    three_servers_align_by_the_pcr_grid(Mode::Scrambled, "align-scrambled");
}

// ---- the hot-standby pair (Task 13) ------------------------------------------------------

/// Every keyframe and every datagram that reaches the one receiver both nodes of a pair send
/// to, with the source port it came from (which node sent it).
struct PairReceiver {
    port: u16,
    /// `(frame, arrival, source port)` of every keyframe, in arrival order.
    keyframes: Arc<Mutex<Vec<(u64, Instant, u16)>>>,
    /// `(arrival, source port)` of every datagram.
    datagrams: Arc<Mutex<Vec<(Instant, u16)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PairReceiver {
    fn start() -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let port = sock.local_addr().unwrap().port();
        let keyframes = Arc::new(Mutex::new(Vec::new()));
        let datagrams = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (k, d, flag) = (
            Arc::clone(&keyframes),
            Arc::clone(&datagrams),
            Arc::clone(&stop),
        );
        let handle = std::thread::spawn(move || {
            let mut buf = vec![0u8; 2048];
            while !flag.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    continue;
                };
                let at = Instant::now();
                d.lock().unwrap().push((at, from.port()));
                for packet in buf[..n].as_chunks::<188>().0 {
                    if let Some(frame) = keyframe_of(packet) {
                        k.lock().unwrap().push((frame, at, from.port()));
                    }
                }
            }
        });
        Self {
            port,
            keyframes,
            datagrams,
            stop,
            handle: Some(handle),
        }
    }

    fn keyframes(&self) -> Vec<(u64, Instant, u16)> {
        self.keyframes.lock().unwrap().clone()
    }

    /// The source port of the last datagram that came before `at`.
    fn sender_before(&self, at: Instant) -> Option<u16> {
        self.datagrams
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(t, _)| *t < at)
            .map(|(_, p)| *p)
    }

    /// The last datagram of `old` before the first of another port after `since`, that first
    /// one, and its port.
    fn handover(&self, since: Instant, old: u16) -> Option<(Instant, Instant, u16)> {
        let log = self.datagrams.lock().unwrap();
        let (first, new) = log
            .iter()
            .find(|(t, p)| *t >= since && *p != old)
            .copied()?;
        let last = log
            .iter()
            .rev()
            .find(|(t, p)| *p == old && *t <= first)
            .map(|(t, _)| *t)?;
        Some((last, first, new))
    }
}

impl Drop for PairReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Where a keyframe arrived against where the content puts it: milliseconds after `epoch`
/// minus the frame's place in the source. The same picture sent at the same moment by either
/// node gives the same value; a node that runs a second behind gives a second more.
#[allow(clippy::cast_precision_loss)]
fn content_offset_ms(epoch: Instant, frame: u64, at: Instant) -> f64 {
    let since = at.duration_since(epoch).as_secs_f64() * 1000.0;
    let place = (frame - FIRST_FRAME) as f64 * 1000.0 / FPS as f64;
    since - place
}

fn median(mut v: Vec<f64>) -> f64 {
    assert!(!v.is_empty());
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// What one switch did to the output, measured at the receiver.
#[derive(Debug)]
#[allow(dead_code)] // `silence` is only printed.
struct SwitchGap {
    /// How the content position of the new node's output differs from the old node's
    /// (median over the keyframes of each side), milliseconds; positive: the new node is
    /// later.
    content_ms: f64,
    /// The same for the first keyframe of the new node alone.
    first_ms: f64,
    /// Time without datagrams between the old node's last and the new node's first.
    silence: Duration,
}

/// A switch of the pair from `old` to the other node: asks the old node to switch, waits for
/// the roles, collects 12 s of the new node's output and compares it with the last 8 s of the
/// old node's.
fn measure_switch(
    c: &TestCluster,
    receiver: &PairReceiver,
    epoch: Instant,
    old: usize,
) -> SwitchGap {
    let new = 1 - old;
    let asked = Instant::now();
    let old_port = receiver
        .sender_before(asked)
        .expect("the old node sends before the switch");
    let r = send(
        c.nodes[old].api(),
        "POST",
        "/api/v1/cluster/standby/switch",
        Some(&json!({})),
        &[],
    )
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    c.wait_until("the roles swapped", Duration::from_secs(10), |c| {
        pair_role(c, new) == "active" && pair_role(c, old) == "passive"
    });
    std::thread::sleep(Duration::from_secs(12));
    let (last_old, first_new, new_port) = receiver
        .handover(asked, old_port)
        .expect("the new node sends after the switch");
    let keyframes = receiver.keyframes();
    let before: Vec<f64> = keyframes
        .iter()
        .filter(|(_, t, p)| {
            *p == old_port && *t <= last_old && last_old - *t < Duration::from_secs(8)
        })
        .map(|(f, t, _)| content_offset_ms(epoch, *f, *t))
        .collect();
    let after: Vec<(u64, f64)> = keyframes
        .iter()
        .filter(|(_, t, p)| *p == new_port && *t >= first_new)
        .map(|(f, t, _)| (*f, content_offset_ms(epoch, *f, *t)))
        .collect();
    assert!(before.len() >= 5, "old node: {} keyframes", before.len());
    assert!(after.len() >= 8, "new node: {} keyframes", after.len());
    let old_median = median(before);
    let gap = SwitchGap {
        content_ms: median(after.iter().map(|(_, o)| *o).collect()) - old_median,
        first_ms: after[0].1 - old_median,
        silence: first_new - last_old,
    };
    eprintln!(
        "switch n{old} -> n{new}: content gap {:.1} ms (first keyframe {} at {:.1} ms), {:?} without datagrams",
        gap.content_ms, after[0].0, gap.first_ms, gap.silence
    );
    gap
}

fn pair_role(c: &TestCluster, i: usize) -> String {
    get(c.nodes[i].api(), "/api/v1/cluster/standby", &[])
        .and_then(|r| r.json()["data"]["role"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The `align` block of stream `news` in the status of node `i`.
fn news_block(c: &TestCluster, i: usize) -> Value {
    get(c.nodes[i].api(), "/api/v1/streams/news/status", &[])
        .map(|r| r.json()["data"]["align"].clone())
        .unwrap_or(Value::Null)
}

/// A hot-standby pair aligns its channel, decided by the active node: the two nodes receive
/// the same content 3 s apart (`n0` later), both report `aligned`, and the passive node names
/// the active one as its decider. A switch by hand, and one back, hand the decider over
/// without moving the target (same generation, no retarget), and the output at the one
/// receiver both nodes send to continues within `tolerance_ms` (100) of the content position
/// of the old node. Without alignment the new node's output would be 3 s off.
#[test]
fn a_standby_pair_hands_over_the_decider_and_the_output_continues_in_step() {
    let receiver = PairReceiver::start();
    let witness = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let witness_url = format!("tcp://127.0.0.1:{}", witness.local_addr().unwrap().port());
    let inputs: Vec<u16> = (0..2).map(|_| free_port()).collect();
    let mut options = Options {
        roles: vec![(0, json!(["ingest"])), (1, json!(["ingest"]))],
        ..Options::default()
    };
    for (i, (peer, priority, offset_ms)) in [("n1", 100, 1500i64), ("n0", 200, -2500)]
        .into_iter()
        .enumerate()
    {
        let mut news = stream(inputs[i], receiver.port);
        news["align"] = json!({ "min_s": 2, "max_s": 30, "tolerance_ms": 100 });
        options.extra.push((i, json!({ "streams": [news] })));
        options.cluster_extra.push((
            i,
            json!({ "standby": {
                "peer": peer,
                "priority": priority,
                "dead_after_ms": 2000,
                "witness": [witness_url],
            } }),
        ));
        options.env.push((
            i,
            "GAMMITY_TEST_CLUSTER_CLOCK_OFFSET_MS".to_owned(),
            offset_ms.to_string(),
        ));
    }
    let cluster = TestCluster::start("align-standby", 2, &options);
    let c = &cluster;
    let active = c.wait_for_value("one node active", Duration::from_secs(30), |c| {
        match (pair_role(c, 0).as_str(), pair_role(c, 1).as_str()) {
            ("active", "passive") => Some(0),
            ("passive", "active") => Some(1),
            _ => None,
        }
    });
    let passive = 1 - active;
    let epoch = Instant::now();
    let lags = [3u64, 0];
    let _sources: Vec<Source> = (0..2)
        .map(|i| Source::start(inputs[i], lags[i], epoch))
        .collect();
    std::thread::sleep(Duration::from_secs(3));

    // Aligned, decided by the active node; n1 (lag 0) holds 5 s, n0 (lag 3 s) 2 s.
    let took = wait_aligned(c, &[0, 1], "the pair aligned", Duration::from_secs(40));
    eprintln!("the pair aligned after {took:?}");
    let plan = |c: &TestCluster, i: usize| {
        let s = set(c, i);
        let plan = (s["generation"].as_u64()?, s["target_ms"].as_i64()?);
        (s["aligned"].as_u64() == Some(2)).then_some(plan)
    };
    let (generation, target) = c.wait_for_value("a settled plan", Duration::from_secs(60), |c| {
        let before = plan(c, active)?;
        std::thread::sleep(Duration::from_secs(3));
        plan(c, active).filter(|now| *now == before)
    });
    near(target, 5_000, "the group target");
    near(target_delay(c, 1), 5_000, "n1 holds 5 s");
    near(target_delay(c, 0), 2_000, "n0 holds 2 s");
    assert_eq!(align_view(c, active)["decider"], true);
    assert_eq!(align_view(c, passive)["decider"], false);
    assert_eq!(
        news_block(c, passive)["decider"],
        format!("n{active}").as_str()
    );
    // Let the active node's output run in step for a while before the switch.
    std::thread::sleep(Duration::from_secs(10));

    // A switch by hand and one back: each time the output continues in step and nothing moves.
    let mut gaps = Vec::new();
    for old in [active, passive] {
        let new = 1 - old;
        let gap = measure_switch(c, &receiver, epoch, old);
        c.wait_until(
            "the new active node decides",
            Duration::from_secs(10),
            |c| align_view(c, new)["decider"] == true && align_view(c, old)["decider"] == false,
        );
        c.wait_until(
            "the old active node follows the new one",
            Duration::from_secs(10),
            |c| news_block(c, old)["decider"] == format!("n{new}").as_str(),
        );
        for i in [0, 1] {
            assert_eq!(state(c, i), "aligned", "n{i} after the switch");
            assert_eq!(news_block(c, i)["retargets"], 0, "n{i}: no retarget");
        }
        let table = set(c, new);
        assert_eq!(table["generation"].as_u64().unwrap(), generation);
        near(table["target_ms"].as_i64().unwrap(), target, "group target");
        near(target_delay(c, 1), 5_000, "n1 still holds 5 s");
        near(target_delay(c, 0), 2_000, "n0 still holds 2 s");
        assert!(
            gap.content_ms.abs() <= 100.0 && gap.first_ms.abs() <= 100.0,
            "the output continues within tolerance_ms of the old node: {gap:?}"
        );
        gaps.push(gap);
    }
    drop(witness);
    eprintln!("gaps: {gaps:?}");
}

/// The PTS offset of the restamping hop: the restamped source wraps 15 s after it starts.
const RESTAMP: u64 = (1 << 33) - (PTS_BASE + FIRST_FRAME * FRAME_TICKS) - 15 * 90_000;
/// Where the original encode's timestamps are: half the PTS space away from the hop's (a
/// difference of a few minutes or less is taken for content that repeats, not a restamp).
const ORIGINAL: u64 = 1 << 32;

#[test]
fn a_server_behind_a_restamping_hop_aligns_with_the_others() {
    let offsets: Vec<Arc<AtomicU64>> = (0..3).map(|_| Arc::new(AtomicU64::new(ORIGINAL))).collect();
    let rig = start_rig_with(Mode::Video, "align-restamp", true);
    let controller = rig.cluster.stable_controller();
    // The node behind the hop is not the controller: the middle one, 4 s behind.
    let slowest = (controller + 1) % 3;
    let middle = (controller + 2) % 3;
    let mut lags = [0u64; 3];
    lags[middle] = 4;
    lags[slowest] = 9;
    offsets[middle].store(RESTAMP, Ordering::Relaxed);
    let nodes = [0usize, 1, 2];
    let epoch = Instant::now();
    let _sources: Vec<Source> = (0..3)
        .map(|i| {
            // Every source tags its frames (so all carry the same pictures); the middle one
            // has other timestamps.
            let offset = Arc::clone(&offsets[i]);
            Source::start_with(Mode::Video, rig.inputs[i], lags[i], epoch, Some(offset))
        })
        .collect();
    std::thread::sleep(Duration::from_secs(9));
    let took = wait_aligned(
        &rig.cluster,
        &nodes,
        "all three aligned, one behind a restamping hop",
        Duration::from_secs(30),
    );
    eprintln!("restamped: aligned after {took:?} (controller n{controller}, hop on n{middle})");
    let all: Vec<&Receiver> = rig.receivers.iter().collect();
    // The hop's PTS wrap while the outputs are compared.
    assert_settled(&all, "with one server behind a restamping hop");
    let from = newest_common(&all);
    std::thread::sleep(Duration::from_secs(10));
    let (worst, compared) = spread(&all, from);
    eprintln!("restamped: keyframes within {worst:?} over {compared} frames");
    assert_together(&all, from, "after the restamped PTS wrapped");
    let delays: Vec<i64> = nodes
        .iter()
        .map(|&i| target_delay(&rig.cluster, i))
        .collect();
    near(delays[controller], 11_000, "the fastest holds 11 s");
    near(delays[middle], 7_000, "the restamped one holds 7 s");
    near(delays[slowest], 2_000, "the slowest holds 2 s");
    assert!(
        all_aligned(&rig.cluster, &nodes),
        "still aligned after the wrap"
    );

    // The hop fails over and back: its timestamps move 1.3 s (not a whole GOP), far less than
    // the five minutes below which a new difference needs evidence.
    let (generation, target) = settled_plan(&rig.cluster, controller);
    offsets[middle].fetch_add(117_000, Ordering::Relaxed);
    let moved = Instant::now();
    let (new_generation, new_target) = rig.cluster.wait_for_value(
        "a new plan for the moved hop",
        Duration::from_secs(60),
        |c| {
            let s = set(c, controller);
            let g = s["generation"].as_u64()?;
            (g > generation && s["aligned"].as_u64() == Some(3))
                .then(|| (g, s["target_ms"].as_i64()))
        },
    );
    eprintln!(
        "restamped: the moved hop aligned again after {:?} (generation {generation} -> {new_generation})",
        moved.elapsed()
    );
    near(
        new_target.unwrap_or(-1),
        target,
        "the target stays when the hop moves",
    );
    assert_settled(&all, "after the hop moved its timestamps");
    let delays: Vec<i64> = nodes
        .iter()
        .map(|&i| target_delay(&rig.cluster, i))
        .collect();
    near(delays[controller], 11_000, "the fastest still holds 11 s");
    near(delays[middle], 7_000, "the moved one still holds 7 s");
    near(delays[slowest], 2_000, "the slowest still holds 2 s");
    assert!(
        all_aligned(&rig.cluster, &nodes),
        "still aligned after the hop moved"
    );
}
