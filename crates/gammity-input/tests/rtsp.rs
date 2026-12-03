//! RTSP source against a small scripted RTSP server on loopback: a redirect, Digest
//! authentication, MPEG-TS passthrough and H.264 + AAC muxed into TS, over interleaved TCP
//! and over UDP, plus a hostile server. The elementary streams are cut from the workspace
//! fixture, so the muxer output can be compared with what went in.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::too_many_lines
)]

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{collect, fixture, registry, subscribe, wait_running};
use gammity_config::model::RtspInput;
use gammity_core::SourceStatus;
use gammity_input::RtspFactory;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Pat, PesHeader, Pmt, SectionAssembler, TsPacket};
use md5::{Digest, Md5};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;

const USER: &str = "viewer";
const PASS: &str = "s3cr3t pass";
const REALM: &str = "gammity test";
const NONCE: &str = "5ab2c3d4e5f60718";

/// The elementary streams of the fixture.
struct Elementary {
    /// Video access units: PTS (90 kHz) and NAL units.
    video: Vec<(u64, Vec<Vec<u8>>)>,
    /// AAC frames: PTS (90 kHz) and the raw access unit.
    audio: Vec<(u64, Vec<u8>)>,
    /// AudioSpecificConfig as hex.
    aac_config: String,
    sps: Vec<u8>,
    pps: Vec<u8>,
}

/// PES payloads with their PTS, per PID.
type PesMap = HashMap<u16, Vec<(u64, Vec<u8>)>>;

fn pes_by_pid(ts: &[u8]) -> (u16, u16, PesMap) {
    let mut pat_asm = SectionAssembler::new();
    let mut pmt_asm = SectionAssembler::new();
    let mut pmt_pid = None;
    let mut pmt = None;
    let mut cur: HashMap<u16, Vec<u8>> = HashMap::new();
    let mut done: HashMap<u16, Vec<Vec<u8>>> = HashMap::new();
    for raw in ts.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() == 0 {
            pat_asm.push(&p, |s| {
                let pat = Pat::parse(s).unwrap();
                pmt_pid = pat.programs().next().map(|e| e.pid);
            });
            continue;
        }
        if Some(p.pid()) == pmt_pid {
            pmt_asm.push(&p, |s| pmt = Some(Pmt::parse(s).unwrap()));
            continue;
        }
        let Some(payload) = p.payload() else { continue };
        if p.pusi() {
            if let Some(buf) = cur.remove(&p.pid()) {
                done.entry(p.pid()).or_default().push(buf);
            }
            cur.insert(p.pid(), payload.to_vec());
        } else if let Some(buf) = cur.get_mut(&p.pid()) {
            buf.extend_from_slice(payload);
        }
    }
    for (pid, buf) in cur {
        done.entry(pid).or_default().push(buf);
    }
    let pmt = pmt.unwrap();
    let video = pmt
        .streams
        .iter()
        .find(|s| s.stream_type == 0x1B)
        .unwrap()
        .pid;
    let audio = pmt
        .streams
        .iter()
        .find(|s| s.stream_type == 0x0F)
        .unwrap()
        .pid;
    let mut out = HashMap::new();
    for (pid, list) in done {
        let v: Vec<(u64, Vec<u8>)> = list
            .into_iter()
            .filter_map(|buf| {
                let h = PesHeader::parse(&buf).ok()?;
                Some((h.pts?, buf[h.payload_offset..].to_vec()))
            })
            .collect();
        out.insert(pid, v);
    }
    (video, audio, out)
}

fn split_annex_b(data: &[u8]) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            nals.push(data[s..end].to_vec());
        }
    }
    nals
}

fn elementary() -> Elementary {
    let (vpid, apid, pes) = pes_by_pid(&fixture());
    let mut sps = Vec::new();
    let mut pps = Vec::new();
    let video = pes[&vpid]
        .iter()
        .map(|(pts, data)| {
            let nals: Vec<Vec<u8>> = split_annex_b(data)
                .into_iter()
                .filter(|n| {
                    match n[0] & 0x1F {
                        7 => sps = n.clone(),
                        8 => pps = n.clone(),
                        _ => {}
                    }
                    // Cameras rely on sprop-parameter-sets: no in-band SPS/PPS, no AUD.
                    !matches!(n[0] & 0x1F, 7..=9)
                })
                .collect();
            (*pts, nals)
        })
        .collect();
    let mut audio = Vec::new();
    let mut config = None;
    for (pts, data) in &pes[&apid] {
        let mut rest = &data[..];
        let mut n = 0u64;
        while rest.len() >= 7 && rest[0] == 0xFF && rest[1] & 0xF0 == 0xF0 {
            let header = if rest[1] & 1 == 1 { 7 } else { 9 };
            let len = (usize::from(rest[3] & 3) << 11)
                | (usize::from(rest[4]) << 3)
                | usize::from(rest[5] >> 5);
            let object = (rest[2] >> 6) + 1;
            let freq = (rest[2] >> 2) & 0x0F;
            let ch = ((rest[2] & 1) << 2) | (rest[3] >> 6);
            config.get_or_insert((object, freq, ch));
            audio.push((pts + n * 1920, rest[header..len].to_vec()));
            n += 1;
            rest = &rest[len..];
        }
    }
    let (object, freq, ch) = config.unwrap();
    let asc = (u16::from(object) << 11) | (u16::from(freq) << 7) | (u16::from(ch) << 3);
    Elementary {
        video,
        audio,
        aac_config: format!("{asc:04X}"),
        sps,
        pps,
    }
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            s.push(if i <= c.len() {
                char::from(T[((n >> (18 - 6 * i)) & 63) as usize])
            } else {
                '='
            });
        }
    }
    s
}

fn rtp(pt: u8, marker: bool, seq: u16, ts: u32, ssrc: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0x80, pt | if marker { 0x80 } else { 0 }];
    v.extend_from_slice(&seq.to_be_bytes());
    v.extend_from_slice(&ts.to_be_bytes());
    v.extend_from_slice(&ssrc.to_be_bytes());
    v.extend_from_slice(payload);
    v
}

fn sender_report(ssrc: u32, ntp: u64, ts: u32) -> Vec<u8> {
    let mut v = vec![0x80, 200, 0, 6];
    v.extend_from_slice(&ssrc.to_be_bytes());
    v.extend_from_slice(&ntp.to_be_bytes());
    v.extend_from_slice(&ts.to_be_bytes());
    v.extend_from_slice(&[0; 8]);
    v
}

/// What a scripted server serves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Media {
    /// The fixture as MPEG-TS (payload type 33).
    Ts,
    /// H.264 + AAC from the fixture.
    Es,
}

#[derive(Default)]
struct Seen {
    requests: Vec<String>,
}

struct Script {
    media: Media,
    /// Paths that answer DESCRIBE with a redirect to `/live`.
    redirect: bool,
    digest: bool,
    seen: Mutex<Seen>,
}

fn md5hex(s: &str) -> String {
    Md5::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn param<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let i = header.find(&format!("{key}="))?;
    let rest = &header[i + key.len() + 1..];
    if let Some(r) = rest.strip_prefix('"') {
        r.split('"').next()
    } else {
        rest.split(',').next().map(str::trim)
    }
}

fn authorized(head: &str, method: &str) -> bool {
    let Some(line) = head
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
    else {
        return false;
    };
    let value = line.split_once(':').unwrap().1.trim();
    let uri = param(value, "uri").unwrap_or("");
    let ha1 = md5hex(&format!("{USER}:{REALM}:{PASS}"));
    let ha2 = md5hex(&format!("{method}:{uri}"));
    let want = md5hex(&format!("{ha1}:{NONCE}:{ha2}"));
    param(value, "username") == Some(USER) && param(value, "response") == Some(want.as_str())
}

async fn read_head(stream: &mut tokio::net::tcp::OwnedReadHalf) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).await.ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    Some(String::from_utf8_lossy(&head).into_owned())
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .find(|l| {
            l.to_ascii_lowercase()
                .starts_with(&format!("{}:", name.to_ascii_lowercase()))
        })
        .map(|l| l.split_once(':').unwrap().1.trim())
}

async fn serve(listener: TcpListener, script: Arc<Script>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(connection(stream, Arc::clone(&script)));
    }
}

async fn connection(stream: TcpStream, script: Arc<Script>) {
    let port = stream.local_addr().unwrap().port();
    let (mut rd, mut wr) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(4096);
    tokio::spawn(async move {
        while let Some(data) = rx.recv().await {
            if wr.write_all(&data).await.is_err() {
                return;
            }
        }
    });
    let mut udp_targets: Vec<(u16, u16)> = Vec::new();
    while let Some(head) = read_head(&mut rd).await {
        let mut words = head.split_whitespace();
        let method = words.next().unwrap_or("").to_owned();
        let uri = words.next().unwrap_or("").to_owned();
        let cseq = header(&head, "CSeq").unwrap_or("0").to_owned();
        script.seen.lock().unwrap().requests.push(head.clone());
        let reply = |status: &str, extra: &str, body: &str| {
            let mut r = format!("RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{extra}");
            if !body.is_empty() {
                r.push_str(&format!(
                    "Content-Type: application/sdp\r\nContent-Length: {}\r\n",
                    body.len()
                ));
            }
            r.push_str("\r\n");
            r.push_str(body);
            r.into_bytes()
        };
        if script.digest && !authorized(&head, &method) {
            let challenge = format!(
                "WWW-Authenticate: Digest realm=\"{REALM}\", nonce=\"{NONCE}\"\r\nWWW-Authenticate: Basic realm=\"{REALM}\"\r\n"
            );
            tx.send(reply("401 Unauthorized", &challenge, ""))
                .await
                .unwrap();
            continue;
        }
        match method.as_str() {
            "OPTIONS" | "GET_PARAMETER" => {
                tx.send(reply(
                    "200 OK",
                    "Public: OPTIONS, DESCRIBE, SETUP, PLAY, GET_PARAMETER, TEARDOWN\r\n",
                    "",
                ))
                .await
                .unwrap();
            }
            "DESCRIBE" => {
                if script.redirect && !uri.ends_with("/live") {
                    let loc = format!("Location: rtsp://127.0.0.1:{port}/live\r\n");
                    tx.send(reply("302 Moved", &loc, "")).await.unwrap();
                    continue;
                }
                let sdp = match script.media {
                    Media::Ts => "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=t\r\nt=0 0\r\nm=video 0 RTP/AVP 33\r\na=control:track0\r\n".to_owned(),
                    Media::Es => {
                        let es = elementary();
                        format!(
                            "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=t\r\nt=0 0\r\na=control:*\r\n\
                             m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
                             a=fmtp:96 packetization-mode=1;sprop-parameter-sets={},{}\r\na=control:trackID=0\r\n\
                             m=audio 0 RTP/AVP 97\r\na=rtpmap:97 MPEG4-GENERIC/48000/1\r\n\
                             a=fmtp:97 streamtype=5;mode=AAC-hbr;config={};sizeLength=13;indexLength=3;indexDeltaLength=3\r\na=control:trackID=1\r\n\
                             m=audio 0 RTP/AVP 8\r\na=control:trackID=2\r\n",
                            b64(&es.sps),
                            b64(&es.pps),
                            es.aac_config
                        )
                    }
                };
                let base = format!("Content-Base: rtsp://127.0.0.1:{port}/live/\r\n");
                tx.send(reply("200 OK", &base, &sdp)).await.unwrap();
            }
            "SETUP" => {
                let transport = header(&head, "Transport").unwrap_or("").to_owned();
                let answer = if let Some(cp) = transport
                    .split(';')
                    .find_map(|p| p.strip_prefix("client_port="))
                {
                    let (a, b) = cp.split_once('-').unwrap();
                    udp_targets.push((a.parse().unwrap(), b.parse().unwrap()));
                    format!("RTP/AVP;unicast;client_port={cp};server_port=40000-40001")
                } else {
                    transport.clone()
                };
                tx.send(reply(
                    "200 OK",
                    &format!("Transport: {answer}\r\nSession: 4F2A99;timeout=30\r\n"),
                    "",
                ))
                .await
                .unwrap();
            }
            "PLAY" => {
                tx.send(reply(
                    "200 OK",
                    "Session: 4F2A99\r\nRTP-Info: url=trackID=0\r\n",
                    "",
                ))
                .await
                .unwrap();
                let media = script.media;
                let tx = tx.clone();
                let targets = udp_targets.clone();
                tokio::spawn(stream_media(media, tx, targets));
            }
            "TEARDOWN" => {
                tx.send(reply("200 OK", "", "")).await.unwrap();
                return;
            }
            _ => {
                tx.send(reply("501 Not Implemented", "", "")).await.unwrap();
            }
        }
    }
}

/// Sends the media: interleaved on channels 0/1 (video/TS) and 2/3 (audio), or to the UDP
/// client ports when SETUP asked for UDP.
async fn stream_media(media: Media, tx: mpsc::Sender<Vec<u8>>, udp: Vec<(u16, u16)>) {
    let sock = if udp.is_empty() {
        None
    } else {
        Some(UdpSocket::bind("127.0.0.1:0").await.unwrap())
    };
    let send = |channel: u8, data: Vec<u8>| {
        let tx = tx.clone();
        let sock = &sock;
        let udp = &udp;
        async move {
            if let Some(sock) = sock {
                let track = usize::from(channel / 2);
                let port = if channel.is_multiple_of(2) {
                    udp[track].0
                } else {
                    udp[track].1
                };
                let _ = sock.send_to(&data, ("127.0.0.1", port)).await;
            } else {
                let mut frame = vec![b'$', channel];
                frame.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
                frame.extend_from_slice(&data);
                let _ = tx.send(frame).await;
            }
        }
    };
    match media {
        Media::Ts => {
            let ts = fixture();
            for (seq, chunk) in ts.chunks(7 * TS_PACKET_SIZE).enumerate() {
                send(0, rtp(33, false, seq as u16, 0, 0x5151, chunk)).await;
                if seq % 20 == 0 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }
        Media::Es => {
            let es = elementary();
            let (vssrc, assrc) = (0x1111_1111u32, 0x2222_2222u32);
            let v0 = es.video[0].0;
            // The camera's timestamps start at arbitrary values (video near the 32-bit wrap).
            let vts = |pts: u64| (pts - v0).wrapping_add(0xFFFF_0000) as u32;
            let rel = |pts: u64| pts as i64 - v0 as i64;
            let ats = |pts: u64| (rel(pts) * 48_000 / 90_000 + 100_000) as u32;
            let ntp = |pts: u64| (((rel(pts) + 90_000 * 100) as u64) << 32) / 90_000;
            let (mut vseq, mut aseq) = (100u16, 9000u16);
            let mut ai = 0;
            for (i, (pts, nals)) in es.video.iter().enumerate() {
                if i % 10 == 2 {
                    send(1, sender_report(vssrc, ntp(*pts), vts(*pts))).await;
                    send(3, sender_report(assrc, ntp(*pts), ats(*pts))).await;
                }
                for (k, nal) in nals.iter().enumerate() {
                    let last = k + 1 == nals.len();
                    if nal.len() <= 1000 {
                        send(0, rtp(96, last, vseq, vts(*pts), vssrc, nal)).await;
                        vseq = vseq.wrapping_add(1);
                    } else {
                        let ind = (nal[0] & 0xE0) | 28;
                        let body = &nal[1..];
                        let pieces: Vec<&[u8]> = body.chunks(1000).collect();
                        for (j, piece) in pieces.iter().enumerate() {
                            let mut fu = nal[0] & 0x1F;
                            if j == 0 {
                                fu |= 0x80;
                            }
                            if j + 1 == pieces.len() {
                                fu |= 0x40;
                            }
                            let mut p = vec![ind, fu];
                            p.extend_from_slice(piece);
                            send(
                                0,
                                rtp(
                                    96,
                                    last && j + 1 == pieces.len(),
                                    vseq,
                                    vts(*pts),
                                    vssrc,
                                    &p,
                                ),
                            )
                            .await;
                            vseq = vseq.wrapping_add(1);
                        }
                    }
                }
                // Audio up to this video frame; it starts 5 frames late, so only the sender
                // reports can put it in sync.
                while i >= 5 && ai < es.audio.len() && es.audio[ai].0 <= *pts + 3600 {
                    let (apts, au) = &es.audio[ai];
                    let mut p = vec![0, 16];
                    p.extend_from_slice(&(u16::try_from(au.len()).unwrap() << 3).to_be_bytes());
                    p.extend_from_slice(au);
                    send(2, rtp(97, true, aseq, ats(*apts), assrc, &p)).await;
                    aseq = aseq.wrapping_add(1);
                    ai += 1;
                }
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
        }
    }
    // Keep the session open (the client may still be collecting).
    tokio::time::sleep(Duration::from_secs(30)).await;
}

async fn start(script: Script) -> (u16, Arc<Script>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = Arc::new(script);
    tokio::spawn(serve(listener, Arc::clone(&script)));
    (port, script)
}

fn input(json: serde_json::Value) -> RtspInput {
    serde_json::from_value(json).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mp2t_passthrough_with_redirect_and_digest() {
    let (port, script) = start(Script {
        media: Media::Ts,
        redirect: true,
        digest: true,
        seen: Mutex::default(),
    })
    .await;
    let factory = RtspFactory::new(&input(serde_json::json!({
        "id": "cam",
        "url": format!("rtsp://{USER}:{}@127.0.0.1:{port}/start", PASS.replace(' ', "%20")),
        "user_agent": "gammity-test/1"
    })))
    .unwrap();
    let stats = factory.stats();
    // A short linger, so dropping the subscription stops the source right away.
    let reg = gammity_core::SourceRegistry::with_config(
        gammity_core::TaskTracker::new(),
        gammity_core::RegistryConfig {
            linger: Duration::from_millis(100),
            ..Default::default()
        },
    );
    let mut sub = subscribe(&reg, factory);
    let want = fixture();
    let (data, _, _) = collect(&mut sub, want.len(), Duration::from_secs(10)).await;
    assert_eq!(data.len(), want.len());
    assert!(data == want, "MPEG-TS payloads pass through unchanged");
    assert_eq!(stats.redirects.get(), 1);
    assert_eq!(stats.sessions.get(), 1);
    // Stopping the source tears the session down.
    drop(sub);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !script
        .seen
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|r| r.starts_with("TEARDOWN "))
    {
        assert!(std::time::Instant::now() < deadline, "no TEARDOWN");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let seen = script.seen.lock().unwrap();
    let methods: Vec<&str> = seen
        .requests
        .iter()
        .map(|r| r.split(' ').next().unwrap())
        .collect();
    assert!(
        methods.contains(&"SETUP") && methods.contains(&"PLAY"),
        "{methods:?}"
    );
    for r in &seen.requests {
        assert!(
            !r.contains(PASS) && !r.contains("viewer:"),
            "credentials leaked: {r}"
        );
        assert!(r.contains("User-Agent: gammity-test/1"), "{r}");
    }
    // The track URL is the control attribute below the Content-Base.
    assert!(
        seen.requests
            .iter()
            .any(|r| r.starts_with(&format!("SETUP rtsp://127.0.0.1:{port}/live/track0 "))),
        "{:?}",
        seen.requests
    );
}

/// PES packets of `pid`: (pts, dts, payload, random access).
fn pes_of(data: &[u8], pid: u16) -> Vec<(u64, Option<u64>, Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut cur: Option<(Vec<u8>, bool)> = None;
    let finish = |(buf, rai): (Vec<u8>, bool), out: &mut Vec<(u64, Option<u64>, Vec<u8>, bool)>| {
        let h = PesHeader::parse(&buf).unwrap();
        out.push((h.pts.unwrap(), h.dts, buf[h.payload_offset..].to_vec(), rai));
    };
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        if p.pid() != pid {
            continue;
        }
        let Some(payload) = p.payload() else { continue };
        if p.pusi() {
            if let Some(c) = cur.take() {
                finish(c, &mut out);
            }
            let rai = p.adaptation_field().is_some_and(|a| a.random_access());
            cur = Some((payload.to_vec(), rai));
        } else if let Some((buf, _)) = cur.as_mut() {
            buf.extend_from_slice(payload);
        }
    }
    out
}

async fn es_session(transport: &str) {
    let (port, _script) = start(Script {
        media: Media::Es,
        redirect: false,
        digest: false,
        seen: Mutex::default(),
    })
    .await;
    let factory = RtspFactory::new(&input(serde_json::json!({
        "id": "cam",
        "url": format!("rtsp://127.0.0.1:{port}/live"),
        "transport": transport,
    })))
    .unwrap();
    let stats = factory.stats();
    let reg = registry();
    let mut sub = subscribe(&reg, factory);
    wait_running(&sub).await;
    // The whole clip (2 s of media, sent in about 0.4 s) and some PCR-only packets after it.
    let (data, _, _) = collect(&mut sub, 4 << 20, Duration::from_millis(2500)).await;
    assert!(data.len() >= 200 * TS_PACKET_SIZE, "{} bytes", data.len());
    assert_eq!(stats.skipped_tracks.get(), 1, "the PCMA track is skipped");

    // Structure: PAT, PMT with H.264 + ADTS AAC, clean CCs, monotonic PCR on the video PID.
    let mut pat = None;
    let mut pmt = None;
    let mut pat_asm = SectionAssembler::new();
    let mut pmt_asm = SectionAssembler::new();
    let mut cc: BTreeMap<u16, u8> = BTreeMap::new();
    let mut last_pcr = None;
    for raw in data.as_chunks::<TS_PACKET_SIZE>().0 {
        let p = TsPacket::new(raw);
        assert!(p.has_sync());
        match p.pid() {
            0 => pat_asm.push(&p, |s| pat = Some(Pat::parse(s).unwrap())),
            0x1000 => pmt_asm.push(&p, |s| pmt = Some(Pmt::parse(s).unwrap())),
            _ => {}
        }
        if p.has_payload()
            && let Some(prev) = cc.insert(p.pid(), p.cc())
        {
            assert_eq!(p.cc(), (prev + 1) & 0x0F, "CC error on PID {:#x}", p.pid());
        }
        if let Some(pcr) = p.pcr() {
            assert_eq!(p.pid(), 0x100);
            let v = pcr.to_27mhz();
            assert!(last_pcr.is_none_or(|l| v > l), "PCR went backwards");
            last_pcr = Some(v);
        }
    }
    assert!(pat.is_some());
    let pmt = pmt.expect("PMT");
    assert_eq!(
        pmt.streams
            .iter()
            .map(|s| (s.pid, s.stream_type))
            .collect::<Vec<_>>(),
        [(0x100, 0x1B), (0x101, 0x0F)]
    );

    let es = elementary();
    let video = pes_of(&data, 0x100);
    let audio = pes_of(&data, 0x101);
    assert!(
        video.len() >= 10 && audio.len() >= 10,
        "{} video, {} audio",
        video.len(),
        audio.len()
    );
    // The first picture is the IDR, with AUD, SPS and PPS (from the SDP) in front.
    let (v0_pts, _, first, rai) = &video[0];
    assert!(rai, "random_access_indicator on the keyframe");
    let types: Vec<u8> = split_annex_b(first).iter().map(|n| n[0] & 0x1F).collect();
    assert_eq!(&types[..3], &[9, 7, 8], "{types:?}");
    assert_eq!(types.last(), Some(&5), "{types:?}");
    assert_eq!(split_annex_b(first)[1], es.sps);
    // Presentation times follow the RTP timestamps (through the 32-bit wrap).
    for (i, w) in video.windows(2).enumerate() {
        assert_eq!(
            w[1].0.wrapping_sub(w[0].0) & ((1 << 33) - 1),
            es.video[i + 1].0 - es.video[i].0,
            "PTS step of frame {i}"
        );
        assert!(
            w[1].1.unwrap_or(w[1].0) > w[0].1.unwrap_or(w[0].0),
            "DTS monotonic"
        );
    }
    // Audio: ADTS frames carrying the original access units; lip sync after the sender
    // reports: the audio/video offset equals the original one.
    let original: HashMap<&[u8], u64> =
        es.audio.iter().map(|(p, au)| (au.as_slice(), *p)).collect();
    let last = audio.last().unwrap();
    assert_eq!(&last.2[..2], &[0xFF, 0xF1]);
    let orig_pts = original[&last.2[7..]];
    let orig_offset = orig_pts as i64 - es.video[0].0 as i64;
    let out_offset = last.0 as i64 - *v0_pts as i64;
    assert!(
        (out_offset - orig_offset).abs() <= 90,
        "A/V offset {out_offset} vs {orig_offset} (90 kHz)"
    );
    assert!(stats.keyframes.get() >= 1);
    assert!(stats.video.rtp.packets.get() > 50);
    assert_eq!(stats.video.rtp.lost.get(), 0);
    assert!(stats.lipsync.get() >= 1, "sender reports moved the audio");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h264_aac_muxed_over_interleaved_tcp() {
    es_session("tcp").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h264_aac_muxed_over_udp() {
    es_session("udp").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_password_and_hostile_servers_fail_cleanly() {
    let (port, _script) = start(Script {
        media: Media::Ts,
        redirect: false,
        digest: true,
        seen: Mutex::default(),
    })
    .await;
    let factory = RtspFactory::new(&input(serde_json::json!({
        "id": "cam", "url": format!("rtsp://127.0.0.1:{port}/live"),
        "username": USER, "password": "wrong", "reconnect_delay_s": 30
    })))
    .unwrap();
    let reg = registry();
    let sub = subscribe(&reg, factory);
    let reason = wait_failed(&sub).await;
    assert!(reason.contains("authentication failed"), "{reason}");

    // A server that answers with an endless header and one that sends binary garbage.
    for garbage in [
        {
            let mut v = b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n".to_vec();
            v.extend(std::iter::repeat_n(b'x', 100_000));
            v
        },
        (0..50_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect(),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let g = garbage.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(&g).await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                });
            }
        });
        let factory = RtspFactory::new(&input(serde_json::json!({
            "id": "cam", "url": format!("rtsp://127.0.0.1:{port}/x"), "timeout_s": 2, "reconnect_delay_s": 30
        })))
        .unwrap();
        let sub = subscribe(&reg, factory);
        let reason = wait_failed(&sub).await;
        assert!(!reason.is_empty());
    }
}

async fn wait_failed(sub: &gammity_core::SourceSubscription) -> String {
    let mut status = sub.status();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let SourceStatus::Failed { reason } = &*status.borrow_and_update() {
                return reason.clone();
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("source did not fail")
}

fn bound_input(extra: serde_json::Value) -> gammity_config::model::Input {
    let mut v = serde_json::json!({
        "type": "rtsp", "id": "cam",
        // Never contacted: the hook gives the address.
        "url": "rtsp://192.0.2.1:9/configured",
        "resolve": { "hook": "provider" }
    });
    if let (Some(o), serde_json::Value::Object(e)) = (v.as_object_mut(), extra) {
        o.extend(e);
    }
    serde_json::from_value(v).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolve_gives_address_and_credentials_and_a_refusal_asks_again() {
    let (port, script) = start(Script {
        media: Media::Ts,
        redirect: false,
        digest: true,
        seen: Mutex::default(),
    })
    .await;
    let url = format!("rtsp://127.0.0.1:{port}/live");
    // The first answer carries a password the server no longer takes.
    let resolver = common::Scripted::new(move |n| {
        common::target(
            &url,
            gammity_core::ResolvedCredentials {
                username: Some(USER.into()),
                password: Some(if n == 0 { "rotated-away" } else { PASS }.into()),
                ..Default::default()
            },
            true,
        )
    });
    let factory = common::bound(&bound_input(serde_json::json!({})), Arc::clone(&resolver));
    let reg = registry();
    let mut sub = common::subscribe_arc(&reg, &factory);
    let (data, _, _) = collect(&mut sub, 188 * 200, Duration::from_secs(15)).await;
    assert!(
        data.len() >= 188 * 200,
        "no media through the resolved address"
    );
    let seen = resolver.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        [
            (gammity_core::ResolveReason::Start, None),
            (gammity_core::ResolveReason::Rejected, Some(401))
        ]
    );
    for r in &script.seen.lock().unwrap().requests {
        assert!(!r.contains(PASS), "credentials leaked: {r}");
    }
    assert!(!format!("{factory:?}").contains(PASS));
    assert!(!factory.key().as_str().contains(PASS));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resolved_address_the_guard_refuses_is_never_connected() {
    let (port, script) = start(Script {
        media: Media::Ts,
        redirect: false,
        digest: false,
        seen: Mutex::default(),
    })
    .await;
    let url = format!("rtsp://localhost:{port}/live");
    let resolver = common::Scripted::new(move |_| {
        common::target(&url, gammity_core::ResolvedCredentials::default(), false)
    });
    let factory = common::bound(
        &bound_input(serde_json::json!({ "reconnect_delay_s": 30 })),
        resolver,
    );
    let reg = registry();
    let sub = common::subscribe_arc(&reg, &factory);
    let reason = common::failed_reason(&sub).await;
    assert!(reason.contains("address not allowed"), "{reason}");
    assert!(script.seen.lock().unwrap().requests.is_empty());
}
