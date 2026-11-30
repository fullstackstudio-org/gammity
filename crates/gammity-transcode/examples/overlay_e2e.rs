//! Runs one overlay case through a real ffmpeg, the way the transcoder does (task 13.7):
//! the command of the builder, the overlay runtime and the feed in front of ffmpeg's stdin,
//! and the rendition written to a file. `scripts/transcode-overlay-e2e.sh` checks the result.
//!
//! ```text
//! overlay_e2e <source.ts> <out.ts> <work dir> <case>
//! ```
//!
//! The work directory holds `overlays/logo.png` (written by the script). The source is fed in
//! real time (paced by the PTS of its video), because the clock and the text changes follow the
//! wall clock. Cases: `teletext` (logo, clock and the subtitles of the source), `dvb` (the same
//! with a source that has DVB bitmap subtitles only), `text` (a text that changes after 4 s,
//! as `PUT /transcoders/{id}/burn/{name}` does), `logo_br` (a half-transparent logo at the
//! bottom right), `plain` (no overlay at all: the baseline the script compares with).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gammity_config::{model::Config, parse_value};
use gammity_transcode::overlay::{OverlayState, Runtime, plan};
use gammity_transcode::{
    BuildRequest, OutputTarget, Pipeline, ProbeOptions, SourceFacts, build_with, probe, resolve,
};
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{PesHeader, TsPacket};
use serde_json::{Value, json};

const VIDEO_PID: u16 = 0x100;

fn transcoder(case: &str) -> Value {
    let logo_tl =
        json!({ "file": "logo.png", "position": "top_left", "offset": { "x": 16, "y": 12 } });
    let logo_br = json!({ "file": "logo.png", "position": "bottom_right",
        "offset": { "x": 10, "y": 8 }, "opacity": 0.5 });
    let clock = json!({ "type": "time", "name": "clock", "format": "%H:%M:%S", "timezone": "utc",
        "position": "top_right", "offset": { "x": 12, "y": 10 }, "color": "#ffff00", "size": 60 });
    let subs = json!({ "type": "subtitles", "name": "subs", "track": "auto", "size": 60,
        "position": "bottom", "offset": { "x": 0, "y": 24 } });
    let (logo, burn) = match case {
        "teletext" | "dvb" => (logo_tl, json!([clock, subs])),
        "text" => (
            logo_tl,
            json!([{ "type": "text", "name": "bug", "text": "LIVE", "position": "top_left",
                "offset": { "x": 100, "y": 12 }, "color": "#00ffff", "size": 60 }]),
        ),
        "logo_br" => (logo_br, json!([])),
        "plain" => {
            let mut v = transcoder("logo_br");
            v.as_object_mut().unwrap().remove("logo");
            return v;
        }
        other => panic!("unknown case {other}"),
    };
    json!({
        "id": "tc", "source": "src", "hw": "none",
        "logo": logo, "burn": burn,
        "renditions": [{ "id": "a", "video": {
            "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 900,
            "preset": "ultrafast" } }]
    })
}

fn video_pts(raw: &[u8; TS_PACKET_SIZE]) -> Option<u64> {
    let p = TsPacket::new(raw);
    (p.pid() == VIDEO_PID && p.pusi())
        .then(|| PesHeader::parse(p.payload()?).ok()?.pts)
        .flatten()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, source, out, work, case] = args.as_slice() else {
        eprintln!("usage: overlay_e2e <source.ts> <out.ts> <work dir> <case>");
        std::process::exit(2);
    };
    let work = PathBuf::from(work);
    let config: Config = parse_value(&json!({
        "version": 1,
        "streams": [{ "id": "src", "inputs": [{ "id": "i", "type": "udp",
            "address": "239.1.1.1", "port": 5000 }], "outputs": [{ "id": "o", "type": "http_ts" }] }],
        "transcoders": [transcoder(case)]
    }))
    .expect("config");
    let t = resolve(&config, &config.transcoders[0]).expect("resolve");
    let caps = probe(&ProbeOptions::detect(None));
    let ffmpeg = caps.ffmpeg.path.clone().expect("ffmpeg");
    let facts = SourceFacts::default();
    let overlay_plan = plan(
        &t,
        &work.join("overlays"),
        &[VIDEO_PID, 0x101, 0x102, 0x103],
    )
    .expect("plan");
    // The socket is only a placeholder: the rendition goes to a file.
    let url = "unix:/run/overlay-e2e.sock".to_owned();
    let command = build_with(
        &BuildRequest {
            transcoder: &t,
            capabilities: &caps,
            source: &facts,
            outputs: &[OutputTarget {
                rendition: "a".into(),
                path: "/run/overlay-e2e.sock".into(),
                service_name: None,
                service_provider: None,
            }],
            pipeline: Pipeline::Software,
        },
        Some(&overlay_plan),
    )
    .expect("build");
    let args: Vec<String> = command
        .args
        .iter()
        .map(|a| if *a == url { out.clone() } else { a.clone() })
        .collect();
    // The `-progress pipe:2` of the builder is noise here: keep ffmpeg's messages only.
    let log = std::fs::File::create(work.join("ffmpeg.log")).unwrap();
    let mut child = Command::new(ffmpeg)
        .args(["-y"])
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("ffmpeg");
    let mut stdin = child.stdin.take().unwrap();

    let state = OverlayState::new();
    state.configure(gammity_transcode::overlay::plan::text_defaults(&t));
    let runtime = Runtime::start(&overlay_plan, work.join("fonts"), &state);
    let mut feed = runtime.as_ref().map(Runtime::feed);
    if *case == "text" {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            state.set_text("bug", "NEWS").unwrap();
            eprintln!("text changed at 4.0 s of wall time");
        });
    }

    let data = std::fs::read(source).expect("source");
    let started = Instant::now();
    let mut first: Option<u64> = None;
    let mut out_buf = Vec::new();
    for chunk in data.chunks(TS_PACKET_SIZE * 7) {
        let whole = chunk.len() / TS_PACKET_SIZE * TS_PACKET_SIZE;
        for raw in chunk[..whole].as_chunks::<TS_PACKET_SIZE>().0 {
            if let Some(pts) = video_pts(raw) {
                let base = *first.get_or_insert(pts);
                let due = Duration::from_micros(pts.saturating_sub(base) * 1_000_000 / 90_000);
                if let Some(wait) = due.checked_sub(started.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
        }
        out_buf.clear();
        match feed.as_mut() {
            Some(feed) => feed.push(&chunk[..whole], &mut out_buf),
            None => out_buf.extend_from_slice(&chunk[..whole]),
        }
        if stdin.write_all(&out_buf).is_err() {
            break;
        }
    }
    // Let the held second out of the feed, then finish.
    out_buf.clear();
    if let Some(feed) = feed.as_mut() {
        feed.flush(&mut out_buf);
    }
    let _ = stdin.write_all(&out_buf);
    drop(stdin);
    let status = child.wait().expect("wait");
    eprintln!("ffmpeg: {status}");
    if let Some(why) = runtime.as_ref().and_then(Runtime::failure) {
        eprintln!("overlay failure: {why}");
        std::process::exit(1);
    }
    std::process::exit(i32::from(!status.success()));
}
