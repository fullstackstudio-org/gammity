//! `extra_args` with the real ffmpeg of this machine:
//!
//! - `merged_x264_params_keep_the_keyframe_grid`: a transcoder with `gop_s: 2` and an operator
//!   `-x264-params` list (more references, B-frames, a longer look-ahead). The list is merged
//!   into gammity's own parameter string, so the keyframes still come every 2 s (AD-36) and
//!   nothing else cuts.
//! - `every_cpu_option_of_the_allow_list_is_a_real_option_with_one_value`: every entry of the
//!   allow-list for a CPU encoder this ffmpeg has is run with an example value: ffmpeg must
//!   accept it, use it, and write nothing but the one output (an option with the wrong arity
//!   would turn an item into an extra output file). Options and parameter keys this ffmpeg (or
//!   its encoder libraries) does not have are skipped and reported, so the test passes on every
//!   supported ffmpeg (8.x and 9.x).
//! - `the_program_option_list_covers_this_ffmpeg`: every program option of this ffmpeg is a
//!   refused `encoder_options` key (extra entries for other versions are fine).
//!
//! Needs ffmpeg with libx264 and ffprobe; skipped otherwise unless `E2E_REQUIRE` is `all` or
//! names `ffmpeg`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::Server;
use gammity_config::extra_args::{Family, OPTIONS, ParamList, Rule};
use tokio::io::AsyncReadExt;

fn encoders() -> Option<String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn tools_or_skip() -> bool {
    let x264 = encoders().is_some_and(|e| e.contains("libx264"));
    let probe = Command::new("ffprobe")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if x264 && probe {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !(required == "all" || required.split(',').any(|t| t == "ffmpeg")),
        "required tool ffmpeg (with libx264) and ffprobe is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: ffmpeg with libx264 and ffprobe are not available");
    false
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("run a tool");
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn temp_dir(what: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("gammity-extra-args-{what}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A 25 fps source whose own keyframes (every 1.48 s) are off the 2 s grid.
fn make_source(dir: &Path) -> String {
    let path = dir.join("source.ts");
    run(Command::new("ffmpeg").args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=25:duration=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=30",
        "-c:v",
        "libx264",
        "-g",
        "37",
        "-c:a",
        "mp2",
        "-f",
        "mpegts",
        path.to_str().unwrap(),
    ]));
    path.display().to_string()
}

async fn capture(server: &Server, id: &str, secs: u64, to: &Path) {
    let (_head, mut conn) = server.open_stream(&format!("/play/{id}.ts"), 188).await;
    let mut body = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut chunk = vec![0u8; 64 * 1024];
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(5), conn.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => body.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    let start = (0..body.len())
        .find(|&i| (0..4).all(|k| body.get(i + 188 * k) == Some(&0x47)))
        .expect("TS packets in the body");
    std::fs::write(to, &body[start..]).unwrap();
}

async fn wait_on_air(server: &Server, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let row = server.row(id).await;
        if row["bitrate_bps"].as_u64().unwrap_or(0) > 0 {
            return;
        }
        assert!(Instant::now() < deadline, "{id} is not on air: {row}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The presentation times of the video keyframes of a capture.
fn keyframe_times(file: &Path) -> Vec<f64> {
    run(Command::new("ffprobe").args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "packet=pts_time,flags",
        "-of",
        "csv=p=0",
        file.to_str().unwrap(),
    ]))
    .lines()
    .filter_map(|l| {
        let (pts, flags) = l.split_once(',')?;
        flags
            .contains('K')
            .then(|| pts.parse::<f64>().ok())
            .flatten()
    })
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn merged_x264_params_keep_the_keyframe_grid() {
    if !tools_or_skip() {
        return;
    }
    let dir = temp_dir("grid");
    let source = make_source(&dir);
    let config = format!(
        r#"{{ "version": 1,
          "transcoders": [
            {{ "id": "tx", "source": "src", "hw": "none", "gop_s": 2,
               "renditions": [{{ "id": "v",
                 "video": {{ "codec": "h264", "height": 90, "bitrate_kbps": 200,
                            "extra_args": ["-x264-params", "ref=3:me=umh:bframes=3:rc-lookahead=40",
                                           "-tune", "film"] }},
                 "audio": {{ "codec": "copy" }} }}] }}
          ],
          "streams": [
            {{ "id": "src", "inputs": [{{ "type": "file", "id": "f", "path": "{source}", "loop": true }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }},
            {{ "id": "out", "inputs": [{{ "type": "transcode", "id": "tc", "transcoder": "tx", "rendition": "v" }}],
               "outputs": [{{ "type": "http_ts", "id": "http" }}] }}
          ] }}"#
    );
    let server = Server::start("tc-extra-args", &config).await;
    wait_on_air(&server, "out").await;

    // One parameter list: gammity's keys kept, the operator's appended.
    let tx = server.get("/api/v1/transcoders/tx").await.json()["data"].clone();
    let cmd: Vec<String> = tx["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    let lists: Vec<&String> = cmd
        .windows(2)
        .filter(|w| w[0] == "-x264-params:v")
        .map(|w| &w[1])
        .collect();
    assert_eq!(lists.len(), 1, "{cmd:?}");
    assert!(lists[0].starts_with("open-gop=0:"), "{cmd:?}");
    assert!(
        lists[0].ends_with(":ref=3:me=umh:bframes=3:rc-lookahead=40"),
        "{cmd:?}"
    );
    assert!(
        cmd.windows(2).any(|w| w == ["-sc_threshold:v", "0"]),
        "{cmd:?}"
    );

    // Under load the first seconds can still be the start of the encoder: capture again until
    // the stream has a few keyframes.
    let cap = dir.join("out.ts");
    let mut keys = Vec::new();
    for _ in 0..3 {
        capture(&server, "out", 10, &cap).await;
        keys = keyframe_times(&cap);
        if keys.len() >= 4 {
            break;
        }
    }
    let size = std::fs::metadata(&cap).map(|m| m.len()).unwrap_or(0);
    assert!(
        keys.len() >= 4,
        "too few keyframes in {size} bytes: {keys:?}"
    );
    // The keyframes keep the 2 s grid (the source's own every 1.48 s are gone) and no keyframe
    // was added between two grid points. (The output timeline starts where the capture does,
    // so the phase is not compared.)
    for pair in keys.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(
            (gap - 2.0).abs() < 0.05,
            "keyframes {pair:?} are not 2 s apart: {keys:?}"
        );
    }

    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An example value for a rule (a middle value, so slow presets and edge cases stay away).
fn example(rule: Rule) -> String {
    match rule {
        Rule::Int { min, max } => ((min + max) / 2).to_string(),
        Rule::Real { min, max } => format!("{}", ((min + max) / 2.0).round()),
        Rule::Bool => "1".to_owned(),
        Rule::Bitrate => "300k".to_owned(),
        Rule::Enum { values } => values[0].to_owned(),
        Rule::Pair { .. } => "1:0".to_owned(),
        Rule::Flags { add, .. } => format!("+{}", add[1]),
        Rule::Params { list } => {
            let keys = list.keys();
            keys.iter()
                .take(6)
                .map(|k| format!("{}={}", k.name, example(k.rule).replace(':', ",")))
                .collect::<Vec<_>>()
                .join(":")
        }
    }
}

fn encoder_of(family: Family) -> &'static str {
    match family {
        Family::X264 => "libx264",
        Family::X265 => "libx265",
        Family::Svtav1 => "libsvtav1",
        Family::Aom => "libaom-av1",
        Family::Mpeg2 => "mpeg2video",
        Family::Aac => "aac",
        Family::Opus => "libopus",
        Family::Ac3 => "ac3",
        _ => "",
    }
}

/// The help text of `ffmpeg -h <topic>`.
fn help(topic: &str) -> String {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-h", topic])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Whether a help text lists the option `-name`.
fn lists(text: &str, name: &str) -> bool {
    text.lines().any(|l| {
        l.trim_start()
            .strip_prefix('-')
            .and_then(|rest| rest.strip_prefix(name))
            .is_some_and(|after| after.starts_with([' ', '[', ':', '\t']))
    })
}

/// The ffmpeg program options and the generic codec options of this ffmpeg.
fn generic_options() -> (String, String) {
    let full = help("full");
    let (program, rest) = full
        .split_once("AVCodecContext AVOptions")
        .unwrap_or((full.as_str(), ""));
    // The generic codec options end where the first codec's own options start.
    let codec = rest.split("\n\n").next().unwrap_or_default().to_owned();
    (program.to_owned(), codec)
}

#[test]
fn every_cpu_option_of_the_allow_list_is_a_real_option_with_one_value() {
    if !tools_or_skip() {
        return;
    }
    let available = encoders().unwrap();
    let (program, generic) = generic_options();
    let mut private: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut skipped = Vec::new();
    let dir = temp_dir("table");
    let mut checked = 0;
    for spec in OPTIONS {
        let families: Vec<Family> = if spec.families.is_empty() {
            vec![Family::X264]
        } else {
            spec.families.to_vec()
        };
        for family in families {
            let encoder = encoder_of(family);
            if encoder.is_empty() || !available.contains(&format!(" {encoder} ")) {
                continue;
            }
            // Options differ between ffmpeg versions: one this ffmpeg does not have is skipped
            // (and reported), not failed.
            let own = private
                .entry(encoder)
                .or_insert_with(|| help(&format!("encoder={encoder}")));
            if !(lists(own, spec.name) || lists(&generic, spec.name) || lists(&program, spec.name))
            {
                skipped.push(format!("-{} ({encoder})", spec.name));
                continue;
            }
            let value = example(spec.value.expect("every listed option takes a value"));
            let video = family.track() == gammity_config::extra_args::Track::Video;
            let scope = if video { ":v" } else { ":a" };
            let work = dir.join(format!("{}-{}", spec.name, encoder));
            std::fs::create_dir_all(&work).unwrap();
            let mut cmd = Command::new("ffmpeg");
            cmd.current_dir(&work)
                .args(["-hide_banner", "-nostdin", "-y", "-f", "lavfi", "-i"]);
            if video {
                cmd.args(["testsrc2=size=320x180:rate=25:duration=1", "-c:v", encoder]);
                if family == Family::Mpeg2 {
                    cmd.args(["-b:v", "1000k"]);
                }
            } else {
                cmd.args([
                    "sine=frequency=440:sample_rate=48000:duration=1",
                    "-ac",
                    "2",
                    "-c:a",
                    encoder,
                ]);
            }
            cmd.arg(format!("-{}{scope}", spec.name))
                .arg(&value)
                .args(["-f", "mpegts", "out.ts"]);
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success(),
                "-{} {value} on {encoder}: {stderr}",
                spec.name
            );
            // Parameter-list keys are checked one by one below, where a key this library version
            // lacks is skipped.
            let params = matches!(spec.value, Some(Rule::Params { .. }));
            for bad in ["has not been used", "Unrecognized option", "Error parsing"] {
                if params && bad == "Error parsing" {
                    continue;
                }
                assert!(
                    !stderr.contains(bad),
                    "-{} {value} on {encoder}: {stderr}",
                    spec.name
                );
            }
            let files: Vec<String> = std::fs::read_dir(&work)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(files, ["out.ts"], "-{} {value} on {encoder}", spec.name);
            checked += 1;
        }
    }
    // The parameter-list keys are checked by the example of each list above (six keys each);
    // check the rest key by key.
    for list in [ParamList::X264, ParamList::X265, ParamList::Svtav1] {
        let (encoder, codec_flag) = match list {
            ParamList::X264 => ("libx264", "x264-params"),
            ParamList::X265 => ("libx265", "x265-params"),
            ParamList::Svtav1 => ("libsvtav1", "svtav1-params"),
        };
        if !available.contains(&format!(" {encoder} ")) {
            continue;
        }
        for key in list.keys() {
            let item = format!("{}={}", key.name, example(key.rule).replace(':', ","));
            let work = dir.join(format!("{codec_flag}-{}", key.name));
            std::fs::create_dir_all(&work).unwrap();
            let out = Command::new("ffmpeg")
                .current_dir(&work)
                .args([
                    "-hide_banner",
                    "-nostdin",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=25:duration=1",
                    "-c:v",
                    encoder,
                    &format!("-{codec_flag}:v"),
                    &item,
                    "-f",
                    "mpegts",
                    "out.ts",
                ])
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{codec_flag} {item}: {stderr}");
            // A key this version of the library does not know is reported by name and ignored
            // (SVT-AV1 2.3 has no `sharpness`): skipped, not failed.
            if stderr.contains(&format!("Error parsing option {}:", key.name)) {
                skipped.push(format!("{codec_flag} {}", key.name));
                continue;
            }
            // libsvtav1 always warns that it could not raise its thread priority when it runs
            // unprivileged; that line is benign and holds the word "Invalid". Drop exactly it.
            let stderr: String = stderr
                .lines()
                .filter(|l| {
                    !l.contains("Svt[warn]: Failed to set thread priority: Invalid argument")
                })
                .collect::<Vec<_>>()
                .join("\n");
            for bad in ["Error parsing", "unknown", "Unknown", "invalid", "Invalid"] {
                assert!(!stderr.contains(bad), "{codec_flag} {item}: {stderr}");
            }
            checked += 1;
        }
    }
    if !skipped.is_empty() {
        eprintln!(
            "WARNING: this ffmpeg lacks {} options or parameter keys of the allow-list, not checked: {}",
            skipped.len(),
            skipped.join(", ")
        );
    }
    assert!(checked > 40, "only {checked} options were checked");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The ffmpeg major versions TOOL_OPTIONS is checked against (8.0.1 on Ubuntu, 9.0.1).
const MAINTAINED_MAJORS: &[u32] = &[8, 9];

/// The version of this ffmpeg (`8.0.1-3ubuntu2`), or `unknown`.
fn help_version() -> String {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .nth(2)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

#[test]
fn the_program_option_list_covers_this_ffmpeg() {
    use gammity_config::extra_args::{TOOL_OPTIONS, encoder_option_refused};
    if !tools_or_skip() {
        return;
    }
    // Every option of the program (the part of `ffmpeg -h full` before the codec options) must be
    // a refused `encoder_options` key, or one of the few kept ones.
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-h", "full"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let head = text.split("AVCodecContext AVOptions").next().unwrap();
    let mut missing = Vec::new();
    for line in head.lines().filter(|l| l.starts_with('-')) {
        let name = line[1..]
            .split(|c: char| c.is_whitespace() || c == '[' || c == ':')
            .next()
            .unwrap();
        if name.is_empty() || name.starts_with('-') || name == "?" {
            continue;
        }
        if !TOOL_OPTIONS.contains(&name) {
            missing.push(name.to_owned());
        }
    }
    // Our list may hold options this ffmpeg does not have (older or newer ones): that is fine.
    // An option of this ffmpeg missing from the list would pass as an `encoder_options` key:
    // for the versions the list is maintained against that fails, for other versions it is
    // reported, as it may be an option newer than the list.
    if !missing.is_empty() {
        let version = help_version();
        let message = format!(
            "ffmpeg {version} has program options that TOOL_OPTIONS \
             (crates/gammity-config/src/extra_args.rs) does not list, so they would pass as \
             encoder_options keys; add them: {missing:?}"
        );
        let major: Option<u32> = version
            .split(['.', '-'])
            .next()
            .and_then(|m| m.parse().ok());
        if major.is_some_and(|m| MAINTAINED_MAJORS.contains(&m)) {
            panic!("{message}");
        }
        eprintln!("WARNING: {message}");
    }
    assert!(encoder_option_refused("vstats").is_some());
}
