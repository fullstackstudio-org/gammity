//! Golden argument vectors of the overlays (task 13.7): every overlay type on the software
//! pipeline and on every hardware family, with the device filter present and missing.
//!
//! `UPDATE_GOLDENS=1 cargo test -p gammity-transcode --test overlay_goldens` rewrites
//! `tests/goldens/overlay.golden`; review the diff before committing it. The hardware vectors
//! are untested on real hardware (they follow the option tables of the ffmpeg 8.0 filters);
//! the software ones also run through a real ffmpeg with `scripts/transcode-overlay-e2e.sh`.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

#[path = "common/hw_matrix.rs"]
mod hw_matrix;

use std::fs;
use std::path::Path;

use gammity_transcode::overlay::plan::{OverlayError, OverlayPlan, plan};
use gammity_transcode::{
    BuildError, BuildRequest, FfmpegCommand, Pipeline, SourceAudio, SourceFacts, SourceTracks,
    build_with, select,
};
use hw_matrix::{Src, capabilities, resolved, targets};
use serde_json::{Value, json};

const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/goldens/overlay.golden");
const LOGO_DIR: &str = "/var/lib/gammity/overlays";

struct Case {
    name: String,
    transcoder: Value,
    /// Filters of this ffmpeg that are removed.
    without: &'static [&'static str],
}

fn logo(file: &str, extra: Value) -> Value {
    let mut v = json!({ "file": file, "position": "bottom_right", "offset": { "x": 12, "y": 10 } });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v
}

fn burns() -> Value {
    json!([
        { "type": "text", "name": "bug", "text": "LIVE", "position": "top_left",
          "offset": { "x": 20, "y": 16 }, "color": "#ffcc00", "size": 40,
          "box": { "color": "#000000", "opacity": 0.6, "padding": 6 } },
        { "type": "time", "name": "clock", "format": "%H:%M:%S", "timezone": "Europe/Amsterdam",
          "position": "top_right" },
        { "type": "subtitles", "name": "subs", "track": "nld", "position": "bottom", "size": 44 }
    ])
}

fn ladder(extra_first: Value) -> Value {
    let mut first = json!({ "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 3000 });
    first
        .as_object_mut()
        .unwrap()
        .extend(extra_first.as_object().unwrap().clone());
    json!([
        { "id": "hd", "video": first },
        { "id": "sd", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 800 } }
    ])
}

fn hw_field(hw: &str) -> Value {
    match hw {
        "none" => json!({ "hw": "none" }),
        "nvenc" => json!({ "hw": "nvenc", "device": "0" }),
        "qsv" => json!({ "hw": "qsv", "device": hw_matrix::INTEL }),
        "vaapi" => json!({ "hw": "vaapi", "device": hw_matrix::INTEL }),
        _ => json!({ "hw": "amf", "device": hw_matrix::AMD }),
    }
}

fn merged(hw: &str, parts: &[Value]) -> Value {
    let mut out = hw_field(hw);
    for p in parts {
        out.as_object_mut()
            .unwrap()
            .extend(p.as_object().unwrap().clone());
    }
    out
}

fn device_filter(hw: &str) -> &'static str {
    match hw {
        "nvenc" => "overlay_cuda",
        "qsv" => "overlay_qsv",
        "vaapi" | "amf" => "overlay_vaapi",
        _ => "",
    }
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for hw in ["none", "nvenc", "qsv", "vaapi", "amf"] {
        let mut add = |name: &str, fields: Value, without: &'static [&'static str]| {
            cases.push(Case {
                name: format!("{hw}-{name}"),
                transcoder: fields,
                without,
            });
        };
        add(
            "logo-after",
            merged(
                hw,
                &[
                    json!({ "logo": logo("station.png", json!({ "opacity": 0.8 })) }),
                    json!({ "renditions": ladder(json!({})) }),
                ],
            ),
            &[],
        );
        add(
            "logo-before",
            merged(
                hw,
                &[
                    json!({ "logo": logo("station.png", json!({ "when": "before_resize" })) }),
                    json!({ "renditions": ladder(json!({})) }),
                ],
            ),
            &[],
        );
        add(
            "burn",
            merged(
                hw,
                &[
                    json!({ "burn": burns() }),
                    json!({ "renditions": ladder(json!({})) }),
                ],
            ),
            &[],
        );
        add(
            "logo-and-burn-per-rendition",
            merged(
                hw,
                &[
                    json!({ "logo": logo("station.png", json!({})) }),
                    json!({ "renditions": ladder(json!({
                    "logo": logo("station-hd.png", json!({ "position": "top_left", "opacity": 0.5 })),
                    "burn": [{ "type": "text", "name": "hd", "text": "HD", "position": "center" }]
                })) }),
                ],
            ),
            &[],
        );
        if !device_filter(hw).is_empty() {
            let without: &'static [&'static str] = match hw {
                "nvenc" => &["overlay_cuda"],
                "qsv" => &["overlay_qsv"],
                _ => &["overlay_vaapi"],
            };
            add(
                "logo-and-burn-without-device-overlay",
                merged(
                    hw,
                    &[
                        json!({ "logo": logo("station.png", json!({ "when": "before_resize" })) }),
                        json!({ "burn": burns() }),
                        json!({ "renditions": ladder(json!({})) }),
                    ],
                ),
                without,
            );
        }
    }
    // Software decoding on a device pipeline: the shared logo is drawn on the CPU.
    cases.push(Case {
        name: "nvenc-logo-before-software-decode".into(),
        transcoder: merged(
            "nvenc",
            &[
                json!({ "decode": "sw", "logo": logo("station.png", json!({ "when": "before_resize" })) }),
                json!({ "renditions": ladder(json!({})) }),
            ],
        ),
        without: &[],
    });
    // A 10-bit rendition: `overlay_cuda` has no 10-bit format, so it overlays on the CPU.
    cases.push(Case {
        name: "nvenc-burn-10bit".into(),
        transcoder: merged(
            "nvenc",
            &[
                json!({ "burn": burns() }),
                json!({ "renditions": ladder(json!({ "codec": "hevc", "pix_fmt": "yuv420p10le" })) }),
            ],
        ),
        without: &[],
    });
    // A ladder that mixes the device and the CPU: the MPEG-2 rendition is encoded in software.
    cases.push(Case {
        name: "nvenc-burn-mixed-ladder".into(),
        transcoder: merged(
            "nvenc",
            &[
                json!({ "burn": burns() }),
                json!({ "renditions": [
                    { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 3000 } },
                    { "id": "legacy", "video": { "codec": "mpeg2", "width": 720, "height": 576, "bitrate_kbps": 2500 } }
                ] }),
            ],
        ),
        without: &[],
    });
    cases
}

fn facts() -> SourceFacts {
    SourceFacts {
        tracks: Some(SourceTracks {
            video_pid: Some(256),
            audio: vec![SourceAudio {
                pid: 257,
                language: Some("eng".into()),
                channels: Some(2),
            }],
            subtitles: Vec::new(),
            data: Vec::new(),
            scte35: Vec::new(),
        }),
        ..Src::Progressive.facts()
    }
}

fn caps_for(case: &Case) -> gammity_transcode::Capabilities {
    let mut caps = capabilities();
    for f in ["overlay", "overlay_cuda", "overlay_qsv", "overlay_vaapi"] {
        caps.filters.push(f.to_owned());
    }
    caps.filters.retain(|f| !case.without.contains(&f.as_str()));
    caps
}

fn build_case(case: &Case) -> (OverlayPlan, Result<FfmpegCommand, BuildError>) {
    build_case_with(case, |_| {})
}

fn build_case_with(
    case: &Case,
    adjust: fn(&mut gammity_transcode::Capabilities),
) -> (OverlayPlan, Result<FfmpegCommand, BuildError>) {
    let t = resolved(&case.transcoder);
    let mut caps = caps_for(case);
    adjust(&mut caps);
    let source = facts();
    let selection = select(&t, &caps, &source).unwrap();
    let plan = plan(&t, Path::new(LOGO_DIR), &[256, 257]).unwrap();
    let outputs = targets(&t);
    let command = build_with(
        &BuildRequest {
            transcoder: &t,
            capabilities: &caps,
            source: &source,
            outputs: &outputs,
            pipeline: selection.pipeline,
        },
        Some(&plan),
    );
    (plan, command)
}

/// The video part of the argument vector: input options, graph and encoders, one per line.
fn lines(args: &[String]) -> String {
    let mut out = String::new();
    for arg in args {
        if arg.starts_with('-')
            && arg.len() > 1
            && !arg[1..].starts_with(|c: char| c.is_ascii_digit())
        {
            if !out.is_empty() {
                out.push('\n');
            }
        } else {
            out.push(' ');
        }
        out.push_str(arg);
    }
    out.push('\n');
    out
}

fn render() -> String {
    let mut out = String::new();
    for case in cases() {
        let (_, command) = build_case(&case);
        let command = command.unwrap_or_else(|e| panic!("{}: {e}", case.name));
        out.push_str(&format!("### {}\n", case.name));
        // Only the part up to the first output: the overlays change nothing after it.
        let end = command
            .args
            .iter()
            .position(|a| a == "-map" || a == "-c:v")
            .unwrap_or(command.args.len());
        out.push_str(&lines(&command.args[..end]));
        for hop in &command.pipeline.sw_hops {
            if hop.stage == "overlay" {
                out.push_str(&format!("# hop: {}\n", hop.text()));
            }
        }
    }
    out
}

#[test]
fn golden_overlay_vectors() {
    let actual = render();
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        fs::write(GOLDEN, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(GOLDEN).expect("run with UPDATE_GOLDENS=1 to create it");
    if expected != actual {
        let first = expected
            .split("### ")
            .zip(actual.split("### "))
            .find(|(e, a)| e != a)
            .map_or("a case was added or removed", |(_, a)| {
                a.lines().next().unwrap_or("")
            });
        panic!("golden vectors differ, first at case {first:?}; UPDATE_GOLDENS=1 to rewrite");
    }
}

fn graph_of(command: &FfmpegCommand) -> &str {
    let i = command
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .unwrap();
    &command.args[i + 1]
}

#[test]
fn graphs_hold_only_numbers_enums_and_pids() {
    for case in cases() {
        let (_, command) = build_case(&case);
        let command = command.unwrap();
        let graph = graph_of(&command);
        assert!(
            graph
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" []:;,=/*()-_+.#".contains(&b)),
            "{}: {graph}",
            case.name
        );
    }
}

#[test]
fn every_overlay_ends_in_the_label_the_encoder_maps() {
    for case in cases() {
        let (plan, command) = build_case(&case);
        let command = command.unwrap();
        let graph = graph_of(&command);
        for (i, r) in command.renditions.iter().enumerate() {
            assert!(
                graph.contains(&format!("[v{i}]")),
                "{} {}: {graph}",
                case.name,
                r.id
            );
        }
        // Every plane stream is read exactly once, every logo input is used once.
        for (_, p) in plan.planes() {
            assert_eq!(
                graph.matches(&format!("[0:#{}]", p.pid)).count(),
                1,
                "{}",
                case.name
            );
        }
        let inputs = command.args.iter().filter(|a| *a == "-i").count();
        let logos = usize::from(plan.shared_logo.is_some())
            + plan.renditions.iter().filter(|r| r.logo.is_some()).count();
        assert_eq!(inputs, 1 + logos, "{}", case.name);
        for n in 1..=logos {
            assert_eq!(
                graph.matches(&format!("[{n}:v]")).count(),
                1,
                "{} input {n}",
                case.name
            );
        }
    }
}

#[test]
fn a_device_without_its_overlay_filter_goes_through_the_cpu_and_says_so() {
    for case in cases()
        .into_iter()
        .filter(|c| c.name.ends_with("without-device-overlay"))
    {
        let (_, command) = build_case(&case);
        let command = command.unwrap();
        let hops: Vec<_> = command
            .pipeline
            .sw_hops
            .iter()
            .filter(|h| h.stage == "overlay")
            .collect();
        // The shared logo, and one hop per rendition with the plane.
        assert_eq!(hops.len(), 3, "{}: {hops:?}", case.name);
        let graph = graph_of(&command);
        assert!(graph.contains("hwdownload"), "{}: {graph}", case.name);
        assert!(
            !graph.contains("overlay_cuda")
                && !graph.contains("overlay_qsv")
                && !graph.contains("overlay_vaapi")
        );
    }
    // With the filter there is no hop and no download.
    let case = cases()
        .into_iter()
        .find(|c| c.name == "nvenc-logo-and-burn-per-rendition")
        .unwrap();
    let (_, command) = build_case(&case);
    let command = command.unwrap();
    assert!(
        command.pipeline.sw_hops.is_empty(),
        "{:?}",
        command.pipeline.sw_hops
    );
    assert!(!graph_of(&command).contains("hwdownload"));
    assert!(graph_of(&command).contains("overlay_cuda"));
}

#[test]
fn software_decoding_and_cpu_renditions_overlay_on_the_cpu() {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "nvenc-logo-before-software-decode")
        .unwrap();
    let (_, command) = build_case(&case);
    let graph = graph_of(&command.unwrap()).to_owned();
    assert!(graph.starts_with("[0:v:0]null[lga]"), "{graph}");
    assert!(graph.contains("overlay=x=main_w-overlay_w-12:y=main_h-overlay_h-10:format=auto"));
    let mixed = cases()
        .into_iter()
        .find(|c| c.name == "nvenc-burn-mixed-ladder")
        .unwrap();
    let (_, command) = build_case(&mixed);
    let graph = graph_of(&command.unwrap()).to_owned();
    // The device rendition uses the device overlay, the MPEG-2 one the CPU overlay.
    assert!(graph.contains("overlay_cuda"), "{graph}");
    assert!(graph.contains("overlay=x=0:y=0:format=auto"), "{graph}");
}

#[test]
fn hostile_strings_never_reach_the_arguments() {
    let hostile = "a'b\"c:d;e,f[g]h\\i%{localtime}%j=k,[0:v]overlay";
    let t = resolved(&json!({
        "hw": "none",
        "burn": [
            { "type": "text", "name": "t", "text": hostile, "font": "my font.ttf" },
            { "type": "time", "format": "%H:%M", "timezone": "Europe/Amsterdam" },
            { "type": "subtitles", "track": "nld" }
        ],
        "renditions": ladder(json!({}))
    }));
    let caps = caps_for(&Case {
        name: String::new(),
        transcoder: json!({}),
        without: &[],
    });
    let source = facts();
    let plan = plan(&t, Path::new(LOGO_DIR), &[256, 257]).unwrap();
    // The text is in the plan for the renderer ...
    let in_plan = plan.planes().any(|(_, p)| {
        p.items
            .iter()
            .any(|i| format!("{i:?}").contains("localtime"))
    });
    assert!(in_plan);
    let outputs = targets(&t);
    let command = build_with(
        &BuildRequest {
            transcoder: &t,
            capabilities: &caps,
            source: &source,
            outputs: &outputs,
            pipeline: Pipeline::Software,
        },
        Some(&plan),
    )
    .unwrap();
    // ... and nowhere in what ffmpeg is given.
    for arg in &command.args {
        for needle in ["localtime", "overlay,", "my font", "Europe", "nld", "%H"] {
            assert!(!arg.contains(needle), "{needle} in {arg}");
        }
    }
}

#[test]
fn what_cannot_be_planned_is_an_error() {
    // A burn-in without the output size.
    let t = resolved(&json!({
        "hw": "none",
        "burn": [{ "type": "text", "text": "x" }],
        "renditions": [{ "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000 } }]
    }));
    assert!(matches!(
        plan(&t, Path::new(LOGO_DIR), &[]),
        Err(OverlayError::NeedsSize { .. })
    ));
    // A shared before_resize logo cannot be replaced by a rendition.
    let t = resolved(&json!({
        "hw": "none",
        "logo": { "file": "a.png", "when": "before_resize" },
        "renditions": [{ "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000,
            "logo": { "file": "b.png" } } }]
    }));
    assert!(matches!(
        plan(&t, Path::new(LOGO_DIR), &[]),
        Err(OverlayError::BeforeResizeConflict { .. })
    ));
    // A rendition may not set before_resize itself.
    let t = resolved(&json!({
        "hw": "none",
        "renditions": [{ "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000,
            "logo": { "file": "b.png", "when": "before_resize" } } }]
    }));
    assert!(matches!(
        plan(&t, Path::new(LOGO_DIR), &[]),
        Err(OverlayError::BeforeResizeConflict { .. })
    ));
}

#[test]
fn plane_streams_are_not_copied_by_the_wildcard_subtitle_map() {
    // With the source tracks unknown the builder maps `0:s?`; the planes are subtitle streams
    // of the input and must be left out of it.
    let t = resolved(&json!({
        "hw": "none",
        "burn": [{ "type": "text", "text": "x" }],
        "renditions": ladder(json!({}))
    }));
    let caps = caps_for(&Case {
        name: String::new(),
        transcoder: json!({}),
        without: &[],
    });
    let source = Src::Progressive.facts();
    assert!(source.tracks.is_none());
    let plan = plan(&t, Path::new(LOGO_DIR), &[]).unwrap();
    let outputs = targets(&t);
    let command = build_with(
        &BuildRequest {
            transcoder: &t,
            capabilities: &caps,
            source: &source,
            outputs: &outputs,
            pipeline: Pipeline::Software,
        },
        Some(&plan),
    )
    .unwrap();
    let args = command.args.join(" ");
    assert!(
        args.contains("-map 0:s? -c:s copy -map -0:i:8000 -map -0:i:8001"),
        "{args}"
    );
    // And the display of the plane streams is announced as an input option.
    assert!(
        args.contains("-canvas_size 1280x720 -f mpegts -i pipe:0"),
        "{args}"
    );
}

#[test]
fn plane_pids_avoid_the_source_pids() {
    let t = resolved(&json!({
        "hw": "none",
        "burn": [{ "type": "text", "text": "x" }],
        "renditions": ladder(json!({}))
    }));
    let used = [0x1F40, 0x1F42];
    let p = plan(&t, Path::new(LOGO_DIR), &used).unwrap();
    let pids: Vec<u16> = p.planes().map(|(_, pl)| pl.pid).collect();
    assert_eq!(pids, vec![0x1F41, 0x1F43]);
}

#[test]
fn without_a_plan_nothing_changes() {
    let case = &cases()[0];
    let t = resolved(&case.transcoder);
    let caps = caps_for(case);
    let source = facts();
    let outputs = targets(&t);
    let request = BuildRequest {
        transcoder: &t,
        capabilities: &caps,
        source: &source,
        outputs: &outputs,
        pipeline: Pipeline::Software,
    };
    let plain = gammity_transcode::build(&request).unwrap();
    let with_empty = build_with(&request, Some(&OverlayPlan::default())).unwrap();
    assert_eq!(plain.args, with_empty.args);
    assert!(!graph_of(&plain).contains("overlay"));
}

/// The chains of a graph as `(inputs, filters, outputs)`.
fn chains(graph: &str) -> Vec<(Vec<String>, String, Vec<String>)> {
    graph
        .split(';')
        .map(|c| {
            let mut rest = c;
            let mut inputs = Vec::new();
            while let Some(r) = rest.strip_prefix('[') {
                let (label, tail) = r.split_once(']').unwrap();
                inputs.push(label.to_owned());
                rest = tail;
            }
            let mut outputs = Vec::new();
            while rest.ends_with(']') {
                let open = rest.rfind('[').unwrap();
                outputs.insert(0, rest[open + 1..rest.len() - 1].to_owned());
                rest = &rest[..open];
            }
            (inputs, rest.to_owned(), outputs)
        })
        .collect()
}

/// `overlay_cuda` blends only onto `yuv420p` (ffmpeg's `vf_overlay_cuda.c` rejects `nv12`
/// with "Can't overlay yuva420p on nv12"): every main input must leave a `yuv420p` converter
/// or another `overlay_cuda`, and the picture returns to `nv12` before the encoder.
#[test]
fn cuda_overlays_blend_onto_yuv420p_and_return_to_nv12() {
    let mut checked = 0;
    for case in cases().into_iter().filter(|c| c.name.starts_with("nvenc-")) {
        let (_, command) = build_case(&case);
        let command = command.unwrap();
        let graph = graph_of(&command).to_owned();
        let all = chains(&graph);
        let producer = |label: &str| {
            all.iter()
                .find(|(_, _, outs)| outs.iter().any(|o| o == label))
                .unwrap_or_else(|| panic!("{}: no chain makes [{label}]: {graph}", case.name))
        };
        for (inputs, filters, outputs) in &all {
            if !filters.starts_with("overlay_cuda=") {
                continue;
            }
            checked += 1;
            let (_, main, _) = producer(&inputs[0]);
            assert!(
                main.ends_with("scale_cuda=format=yuv420p") || main.starts_with("overlay_cuda="),
                "{}: [{}] feeds overlay_cuda as {main:?}: {graph}",
                case.name,
                inputs[0]
            );
            let (_, overlay, _) = producer(&inputs[1]);
            assert!(
                overlay.ends_with("format=yuva420p,hwupload"),
                "{}: {overlay:?}",
                case.name
            );
            let consumer = all
                .iter()
                .find(|(ins, _, _)| ins.first() == Some(&outputs[0]))
                .unwrap();
            assert!(
                consumer.1.starts_with("overlay_cuda=")
                    || consumer.1.starts_with("scale_cuda=format=nv12"),
                "{}: overlay_cuda output goes to {:?}: {graph}",
                case.name,
                consumer.1
            );
        }
    }
    assert!(checked >= 8, "only {checked} overlay_cuda stages checked");
    // Without overlays the device chain keeps its own format: no extra conversion.
    let plain = resolved(&merged(
        "nvenc",
        &[json!({ "renditions": ladder(json!({})) })],
    ));
    let caps = caps_for(&Case {
        name: String::new(),
        transcoder: json!({}),
        without: &[],
    });
    let source = facts();
    let outputs = targets(&plain);
    let command = build_with(
        &BuildRequest {
            transcoder: &plain,
            capabilities: &caps,
            source: &source,
            outputs: &outputs,
            pipeline: select(&plain, &caps, &source).unwrap().pipeline,
        },
        None,
    )
    .unwrap();
    let graph = graph_of(&command);
    assert!(!graph.contains("yuv420p"), "{graph}");
    assert!(graph.contains("format=nv12"), "{graph}");
}

#[test]
fn cuda_overlays_without_a_yuv420p_path_go_through_the_cpu() {
    // 10-bit: overlay_cuda has no 10-bit format.
    let case = cases()
        .into_iter()
        .find(|c| c.name == "nvenc-burn-10bit")
        .unwrap();
    let (_, command) = build_case(&case);
    let command = command.unwrap();
    let graph = graph_of(&command);
    let hops: Vec<String> = command
        .pipeline
        .sw_hops
        .iter()
        .filter(|h| h.stage == "overlay" && h.rendition.as_deref() == Some("hd"))
        .map(|h| h.detail.clone())
        .collect();
    assert_eq!(hops.len(), 1, "{hops:?}");
    assert!(hops[0].contains("no 10-bit format"), "{hops:?}");
    assert!(graph.contains("hwdownload,format=p010le[oa0]"), "{graph}");
    // The 8-bit rendition of the same ladder stays on the device.
    assert!(graph.contains("[oa1][pl1]overlay_cuda"), "{graph}");
    // ffmpeg 4.4: its scale_cuda cannot convert to yuv420p.
    let case = cases()
        .into_iter()
        .find(|c| c.name == "nvenc-logo-and-burn-per-rendition")
        .unwrap();
    let (_, command) = build_case_with(&case, hw_matrix::ffmpeg44);
    let command = command.unwrap();
    let graph = graph_of(&command);
    assert!(!graph.contains("overlay_cuda"), "{graph}");
    assert!(!graph.contains("scale_cuda=format=yuv420p"), "{graph}");
    assert!(
        command
            .pipeline
            .sw_hops
            .iter()
            .any(|h| h.stage == "overlay" && h.detail.contains("scale_cuda cannot")),
        "{:?}",
        command.pipeline.sw_hops
    );
}
