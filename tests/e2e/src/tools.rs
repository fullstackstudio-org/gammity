//! External tools (ffmpeg, ffprobe, TSDuck, srt-live-transmit): detection, skip rules and
//! wrappers that turn their output into assertions.
//!
//! A missing tool normally skips the scenario that needs it, with a visible message. Set
//! `E2E_REQUIRE` to a comma-separated list of tool names (or `all`) to turn a missing tool
//! into a failure instead: CI requires `ffmpeg,ffprobe`, the Linux test VM requires `all`.
//! Tool names: `ffmpeg`, `ffprobe`, `ffmpeg-srt`, `tsp`, `srt-live-transmit`, `xmllint`,
//! `mediamtx` (an RTSP server for the RTSP input; see [`mediamtx_path`]), `ocr-models` (the OCR
//! models in the directory `GAMMITY_OCR_MODELS`, as written by `gammity models fetch`).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

/// Whether `tool` can be started at all (any exit status counts).
fn runs(tool: &str, arg: &str) -> bool {
    Command::new(tool)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

fn ffmpeg_has_srt() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-protocols"])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.trim() == "srt")
        })
}

/// Where MediaMTX is: `$MEDIAMTX`, `mediamtx` in `PATH`, or `/opt/mediamtx/mediamtx`.
pub fn mediamtx_path() -> Option<std::path::PathBuf> {
    let candidates = [
        std::env::var_os("MEDIAMTX").map(std::path::PathBuf::from),
        Some("mediamtx".into()),
        Some("/opt/mediamtx/mediamtx".into()),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|p| runs(&p.to_string_lossy(), "--version"))
}

fn available(tool: &str) -> bool {
    match tool {
        "mediamtx" => mediamtx_path().is_some(),
        "ffmpeg" => runs("ffmpeg", "-version"),
        "ffprobe" => runs("ffprobe", "-version"),
        "ffmpeg-srt" => runs("ffmpeg", "-version") && ffmpeg_has_srt(),
        "tsp" => runs("tsp", "--version"),
        "srt-live-transmit" => runs("srt-live-transmit", "-version"),
        "xmllint" => runs("xmllint", "--version"),
        "ocr-models" => std::env::var_os("GAMMITY_OCR_MODELS")
            .is_some_and(|d| gammity_ocr::models::present(Path::new(&d))),
        other => panic!("unknown tool name {other:?}"),
    }
}

/// Returns `true` if the tool is present. If not: panics when the tool is listed in
/// `E2E_REQUIRE`, otherwise prints why the scenario is skipped and returns `false`.
pub fn have(tool: &str) -> bool {
    if available(tool) {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    if required
        .split(',')
        .map(str::trim)
        .any(|r| r == "all" || r == tool)
    {
        panic!("required tool {tool:?} is not available (E2E_REQUIRE={required})");
    }
    eprintln!("SKIPPED: {tool} is not available on this machine");
    false
}

/// Skips the rest of a test (with a message) when a tool is missing.
#[macro_export]
macro_rules! require_tool {
    ($tool:expr) => {
        if !$crate::tools::have($tool) {
            return;
        }
    };
}

/// Streams of one program as ffprobe sees them: PID -> (codec type, codec name).
pub type ProbeStreams = BTreeMap<u16, (String, String)>;

/// ffprobe's view of a file: program number -> its streams.
pub type Probe = BTreeMap<u16, ProbeStreams>;

/// Runs `ffprobe -show_programs` on a file.
pub fn ffprobe(path: &Path) -> Probe {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_programs",
            "-show_streams",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(
        out.status.success(),
        "ffprobe failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("ffprobe json");
    let mut probe = Probe::new();
    for program in json["programs"].as_array().into_iter().flatten() {
        let id = program["program_id"]
            .as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .expect("program_id");
        let streams = probe.entry(id).or_default();
        for s in program["streams"].as_array().into_iter().flatten() {
            let pid = s["id"]
                .as_str()
                .and_then(|v| u16::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                .expect("stream id");
            streams.insert(
                pid,
                (
                    s["codec_type"].as_str().unwrap_or("?").to_owned(),
                    s["codec_name"].as_str().unwrap_or("?").to_owned(),
                ),
            );
        }
    }
    probe
}

/// The service name ffprobe reports per program (from the SDT).
pub fn ffprobe_service_names(path: &Path) -> BTreeMap<u16, String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_programs", "-of", "json"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("ffprobe json");
    json["programs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = u16::try_from(p["program_id"].as_u64()?).ok()?;
            let name = p["tags"]["service_name"].as_str()?;
            Some((id, name.to_owned()))
        })
        .collect()
}

/// Runs `tsp -P analyze` over a capture and returns its report (stdout and stderr).
pub fn tsp_analyze(path: &Path) -> String {
    let out = Command::new("tsp")
        .args(["-I", "file"])
        .arg(path)
        .args(["-P", "analyze", "-O", "drop"])
        .output()
        .expect("run tsp");
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The tables on `pid` of a capture as TSDuck prints them (`tsp -P tables`). `--fill-eit`
/// completes segmented EIT schedules, whose section numbers have gaps (EN 300 468).
pub fn tsp_tables(path: &Path, pid: u16) -> String {
    let out = Command::new("tsp")
        .args(["-I", "file"])
        .arg(path)
        .args(["-P", "tables", "--fill-eit", "--pid"])
        .arg(pid.to_string())
        .args(["-O", "drop"])
        .output()
        .expect("run tsp");
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A counter of a `tsp -P analyze` report, e.g. `"With transport error"` in
/// `|     With transport error: ....... 0  |`. `None` when the label is missing.
pub fn tsp_counter(report: &str, label: &str) -> Option<u64> {
    report.lines().find_map(|line| {
        let (_, rest) = line.split_once(&format!("{label}:"))?;
        let digits: String = rest
            .trim_start_matches([' ', '.'])
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ',')
            .filter(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    })
}

/// Runs TSDuck's continuity checker over a capture and returns what it complained about.
///
/// `tsp` exits 0 whatever it finds, so the report lines are the verdict. `pcrverify` is left
/// out on purpose: on a file it compares PCRs to the (non-constant) read timing and reports
/// jitter for any VBR stream; PCR ordering and spacing are checked on the capture instead.
pub fn tsp_continuity(path: &Path) -> Vec<String> {
    let out = Command::new("tsp")
        .args(["-I", "file"])
        .arg(path)
        .args(["-P", "continuity", "-O", "drop"])
        .output()
        .expect("run tsp");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    text.lines()
        .filter(|l| {
            let l = l.to_ascii_lowercase();
            l.contains("continuity:") || l.contains("error")
        })
        .map(str::to_owned)
        .collect()
}

/// Runs `tsp -P pcrverify` over a capture with the constant `bitrate` (bit/s) and a jitter
/// limit of `max_ticks` (27 MHz) and returns the PCRs it reported as out of bounds. With a
/// given bitrate pcrverify compares every PCR with the one the byte position predicts, which
/// is exact for a CBR multiplex; PCRs with the discontinuity indicator start over.
pub fn tsp_pcrverify(path: &Path, bitrate: u64, max_ticks: u64) -> Vec<String> {
    let out = Command::new("tsp")
        .args(["-I", "file"])
        .arg(path)
        .args(["-P", "pcrverify", "--absolute", "--jitter-max"])
        .arg(max_ticks.to_string())
        .args(["--bitrate"])
        .arg(bitrate.to_string())
        .args(["-O", "drop"])
        .output()
        .expect("run tsp");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let reports: Vec<&str> = text
        .lines()
        .filter(|l| {
            let l = l.to_ascii_lowercase();
            l.contains("pcrverify:") && l.contains("jitter") && !l.contains(", 0 with jitter")
        })
        .collect();
    let jumps = reports.iter().filter(|l| is_signalled_jump(l)).count();
    reports
        .into_iter()
        .filter(|l| !is_signalled_jump(l))
        // The summary ("N PCR OK, M with jitter > ...") counts the left-out jumps too; it only
        // matters when it reports more than those.
        .filter(|l| summary_jitter_count(l).is_none_or(|m| m > jumps))
        .map(str::to_owned)
        .collect()
}

/// The `M` of a pcrverify summary line `N PCR OK, M with jitter > ...`.
fn summary_jitter_count(line: &str) -> Option<usize> {
    let (_, rest) = line.split_once("PCR OK, ")?;
    rest.split(" with jitter")
        .next()?
        .replace(',', "")
        .trim()
        .parse()
        .ok()
}

/// Whether a pcrverify line reports a jump of 100 ms or more. TSDuck's pcrverify compares
/// every PCR with the position-based expectation and does not honour the
/// `discontinuity_indicator`, so the looped test fixtures show up as jumps of about the loop
/// length at every wrap. Those PCRs are flagged (the harness's own analyzer checks that), so
/// they are left out here; real jitter is orders of magnitude below 100 ms.
fn is_signalled_jump(line: &str) -> bool {
    line.split("= ")
        .nth(1)
        .and_then(|rest| rest.split(" micro-seconds").next())
        .and_then(|us| us.replace(',', "").trim().parse::<i64>().ok())
        .is_some_and(|us| us.abs() >= 100_000)
}
