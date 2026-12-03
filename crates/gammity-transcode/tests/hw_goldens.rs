//! Golden argument vectors of the hardware pipelines (task 13.5) and the pipeline selection.
//!
//! `UPDATE_GOLDENS=1 cargo test -p gammity-transcode --test hw_goldens` rewrites
//! `tests/goldens/hw.golden` (full argument vectors of the curated cases) and
//! `tests/goldens/hw_matrix.golden` (the device part of every matrix case: input options,
//! filter graph, one encoder line per rendition, hops). Review the diff before committing it.
//! None of this has run on a GPU: the vectors are untested on real hardware.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

#[path = "common/hw_matrix.rs"]
mod hw_matrix;

use std::collections::HashMap;
use std::fs;

use gammity_transcode::probe::DeviceTestKind;
use gammity_transcode::{
    BuildNote, DecodeOn, FfmpegCommand, HwDevice, HwFamily, Pipeline, SelectError, select,
};
use hw_matrix::{AMD, Case, INTEL, NVIDIA, Src, build_case, capabilities, resolved};
use serde_json::json;

const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/goldens/hw.golden");
const MATRIX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/goldens/hw_matrix.golden"
);

/// One line per option with its value (as `command_goldens.rs` writes them).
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
        if arg.contains(char::is_whitespace) {
            out.push_str(&format!("{arg:?}"));
        } else {
            out.push_str(arg);
        }
    }
    out.push('\n');
    out
}

fn summary(command: &FfmpegCommand) -> String {
    let p = &command.pipeline;
    let mut out = format!(
        "# hw={} device={} decoder={}\n",
        p.hw,
        p.device.as_deref().unwrap_or("-"),
        p.decoder
    );
    for hop in &p.sw_hops {
        out.push_str(&format!("# hop {}\n", hop.text()));
    }
    for r in &command.renditions {
        for note in &r.notes {
            out.push_str(&format!("# note {}: {note:?}\n", r.id));
        }
    }
    out
}

fn render_curated() -> String {
    let mut out = String::new();
    for case in hw_matrix::curated() {
        let (_, command) = build_case(&case);
        let command = command.unwrap_or_else(|e| panic!("{}: {e}", case.name));
        out.push_str(&format!("### {}\n", case.name));
        out.push_str(&summary(&command));
        out.push_str(&lines(&command.args));
    }
    out
}

/// The device part of a command: options before `-i`, the graph, the video encoder options.
fn compact(command: &FfmpegCommand) -> String {
    let args = &command.args;
    let mut out = String::new();
    let start = args.iter().position(|a| a == "-copyts").unwrap() + 1;
    let input = args.iter().position(|a| a == "-i").unwrap() - 2;
    out.push_str(&format!("in: {}\n", args[start..input].join(" ")));
    if let Some(i) = args.iter().position(|a| a == "-filter_complex") {
        out.push_str(&format!("graph: {}\n", args[i + 1]));
    }
    // Each `-c:v <encoder>` after the input (before it, `-c:v` names a QSV decoder) up to
    // the first audio or mapping option after it.
    let mut i = input + 2;
    while i < args.len() {
        if args[i] == "-c:v" && args[i + 1] != "copy" {
            let end = args[i..]
                .iter()
                .position(|a| a == "-map" || a.ends_with(":a") || a == "-c:a")
                .map_or(args.len(), |n| i + n);
            out.push_str(&format!("enc: {}\n", args[i + 1..end].join(" ")));
            i = end;
        } else {
            i += 1;
        }
    }
    for hop in &command.pipeline.sw_hops {
        out.push_str(&format!("hop: {}\n", hop.text()));
    }
    out
}

fn render_matrix() -> String {
    let mut out = String::new();
    for case in hw_matrix::matrix() {
        let (_, command) = build_case(&case);
        let command = command.unwrap_or_else(|e| panic!("{}: {e}", case.name));
        out.push_str(&format!("### {}\n", case.name));
        out.push_str(&compact(&command));
    }
    out
}

fn check_golden(path: &str, actual: &str) {
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        fs::write(path, actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(path).expect("run with UPDATE_GOLDENS=1 to create it");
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

#[test]
fn golden_curated_vectors() {
    check_golden(GOLDEN, &render_curated());
}

#[test]
fn golden_matrix() {
    check_golden(MATRIX, &render_matrix());
}

/// Every case of both sets with its command.
fn all() -> Vec<(Case, FfmpegCommand)> {
    hw_matrix::curated()
        .into_iter()
        .chain(hw_matrix::matrix())
        .map(|case| {
            let (_, command) = build_case(&case);
            let command = command.unwrap_or_else(|e| panic!("{}: {e}", case.name));
            (case, command)
        })
        .collect()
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
fn the_matrix_covers_every_dimension() {
    let names: Vec<String> = hw_matrix::matrix().into_iter().map(|c| c.name).collect();
    // 4 families x (H.264: 3 x 3 x 1 x 2 + HEVC and AV1: 3 x 3 x 2 x 2).
    assert_eq!(names.len(), 4 * (18 + 36 + 36));
    for part in [
        "nvenc_",
        "qsv_",
        "vaapi_",
        "amf_",
        "_h264_",
        "_hevc_",
        "_av1_",
        "deint-off",
        "deint-frame",
        "deint-field",
        "_scale_",
        "_fit_",
        "_crop_",
        "_8bit",
        "_10bit",
        "_x1",
        "_x3",
    ] {
        assert!(names.iter().any(|n| n.contains(part)), "{part}");
    }
}

#[test]
fn full_device_paths_never_touch_system_memory() {
    let mut full = 0;
    for (case, command) in all() {
        let copies = command
            .args
            .iter()
            .any(|a| a.contains("hwdownload") || a.contains("hwupload"));
        if command.pipeline.sw_hops.is_empty() {
            full += 1;
            assert!(!copies, "{}: a full-device path copies frames", case.name);
            assert_ne!(command.pipeline.hw, "amf", "{}", case.name);
        }
        if copies {
            assert!(
                !command.pipeline.sw_hops.is_empty(),
                "{}: a copy that the status does not report",
                case.name
            );
        }
    }
    assert!(full > 100, "only {full} full-device cases");
}

#[test]
fn every_nvenc_qsv_and_vaapi_matrix_case_is_full_device_except_known_hops() {
    for case in hw_matrix::matrix() {
        let (_, command) = build_case(&case);
        let command = command.unwrap();
        let hops: Vec<&str> = command.pipeline.sw_hops.iter().map(|h| h.stage).collect();
        let expected: &[&str] = if case.name.starts_with("amf") {
            &["encode"]
        } else if case.name.starts_with("nvenc") && case.name.contains("_fit_10bit") {
            // `pad_cuda` has no P010.
            &["pad"]
        } else {
            &[]
        };
        assert!(
            hops.iter().all(|h| expected.contains(h)) && (expected.is_empty() == hops.is_empty()),
            "{}: {hops:?}",
            case.name
        );
    }
}

#[test]
fn graphs_are_wired_label_by_label() {
    for (case, command) in all() {
        let graph = graph_of(&command);
        let mut produced: HashMap<String, usize> = HashMap::new();
        let mut consumed: HashMap<String, usize> = HashMap::new();
        for chain in graph.split(';') {
            let mut rest = chain;
            while let Some(r) = rest.strip_prefix('[') {
                let (label, tail) = r.split_once(']').unwrap();
                *consumed.entry(label.to_owned()).or_default() += 1;
                rest = tail;
            }
            let mut tail = rest;
            while let Some(stripped) = tail.strip_suffix(']') {
                let open = stripped.rfind('[').unwrap();
                *produced.entry(stripped[open + 1..].to_owned()).or_default() += 1;
                tail = &stripped[..open];
            }
            assert!(!tail.is_empty(), "{}: empty chain in {graph}", case.name);
        }
        assert_eq!(consumed.get("0:v:0"), Some(&1), "{}: {graph}", case.name);
        for (label, n) in &produced {
            assert_eq!(*n, 1, "{}: [{label}] produced twice", case.name);
            if label.starts_with('v') {
                assert!(
                    command.args.iter().any(|a| *a == format!("[{label}]")),
                    "{}: [{label}] is not mapped",
                    case.name
                );
            } else {
                assert_eq!(
                    consumed.get(label),
                    Some(&1),
                    "{}: [{label}] is not consumed once: {graph}",
                    case.name
                );
            }
        }
        for label in consumed.keys() {
            assert!(
                label == "0:v:0" || produced.contains_key(label),
                "{}: [{label}] is never produced",
                case.name
            );
        }
    }
}

#[test]
fn graphs_hold_only_numbers_and_enums() {
    for (case, command) in all() {
        let graph = graph_of(&command);
        assert!(
            graph
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" []:;,=/*()-_+.".contains(&b)),
            "{}: {graph}",
            case.name
        );
        for arg in &command.args {
            assert!(
                !arg.contains(['\n', '\0', '`', '$', '|', '&', '\\']),
                "{}: {arg:?}",
                case.name
            );
        }
        assert_eq!(command.args.iter().filter(|a| *a == "-i").count(), 1);
    }
}

#[test]
fn device_options_come_before_the_input() {
    for (case, command) in all() {
        let input = command.args.iter().position(|a| a == "-i").unwrap();
        for option in ["-init_hw_device", "-hwaccel", "-filter_hw_device"] {
            if let Some(i) = command.args.iter().position(|a| a == option) {
                assert!(i < input, "{}: {option} after -i", case.name);
            }
        }
        if command.pipeline.hw != "none" && command.pipeline.decoder != "software" {
            assert!(
                command.args.contains(&"-hwaccel".to_owned()),
                "{}",
                case.name
            );
        }
    }
}

#[test]
fn ten_bit_renditions_get_p010_and_main10() {
    for (case, command) in all() {
        if !case.name.contains("10bit") {
            continue;
        }
        let graph = graph_of(&command);
        assert!(graph.contains("format=p010le"), "{}: {graph}", case.name);
        // AV1's main profile covers 10 bits: no main10 (and av1_nvenc takes no profile).
        let main10 = command
            .args
            .windows(2)
            .any(|w| w[0] == "-profile:v" && w[1] == "main10");
        assert_eq!(main10, !case.name.contains("_av1_"), "{}", case.name);
    }
}

#[test]
fn keyframes_are_forced_on_the_grid_with_scene_cuts_off() {
    for (case, command) in all() {
        let encoders: Vec<&str> = command
            .renditions
            .iter()
            .filter_map(|r| r.encoder)
            .filter(|e| !e.starts_with("lib") && *e != "mpeg2video")
            .collect();
        let forced = command
            .args
            .iter()
            .filter(|a| *a == "-force_key_frames:v")
            .count();
        assert!(forced >= encoders.len(), "{}", case.name);
        for e in encoders {
            let needle = match e {
                e if e.ends_with("_nvenc") => Some("-no-scenecut:v"),
                e if e.ends_with("_qsv") => Some("-adaptive_i:v"),
                _ => None,
            };
            if let Some(needle) = needle {
                assert!(command.args.iter().any(|a| a == needle), "{}", case.name);
            }
        }
    }
}

// ---- Selection and fallback decisions ----

fn src() -> gammity_transcode::SourceFacts {
    Src::Progressive.facts()
}

fn ladder(hw: &str) -> serde_json::Value {
    json!({ "hw": hw, "renditions": [
        { "id": "a", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1000 } }
    ] })
}

fn hardware(p: &Pipeline) -> &gammity_transcode::HwPipeline {
    match p {
        Pipeline::Hardware(hw) => hw,
        other => panic!("expected a hardware pipeline, got {other:?}"),
    }
}

#[test]
fn auto_tries_nvenc_qsv_vaapi_amf_then_cpu() {
    let t = resolved(&ladder("auto"));
    let mut caps = capabilities();
    let s = select(&t, &caps, &src()).unwrap();
    assert_eq!(hardware(&s.pipeline).family, HwFamily::Nvidia);
    assert_eq!(hardware(&s.pipeline).device, HwDevice::Index(0));

    caps.devices.retain(|d| d.id != NVIDIA);
    let s = select(&t, &caps, &src()).unwrap();
    assert_eq!(hardware(&s.pipeline).family, HwFamily::Qsv);

    // The QSV encoder test failed on the iGPU: VAAPI on the same node.
    for test in caps.tests.iter_mut().filter(|t| t.encoder == "h264_qsv") {
        test.ok = false;
    }
    let s = select(&t, &caps, &src()).unwrap();
    let hw = hardware(&s.pipeline);
    assert_eq!(hw.family, HwFamily::Vaapi);
    assert_eq!(hw.device, HwDevice::RenderNode(INTEL.into()));
    assert!(s.notes.iter().any(|n| n.contains("qsv")), "{:?}", s.notes);

    // Only the AMD card: VAAPI first (the default for AMD), not AMF.
    caps.devices.retain(|d| d.id == AMD);
    let s = select(&t, &caps, &src()).unwrap();
    assert_eq!(hardware(&s.pipeline).family, HwFamily::Vaapi);
    for test in caps.tests.iter_mut().filter(|t| t.encoder == "h264_vaapi") {
        test.ok = false;
    }
    let s = select(&t, &caps, &src()).unwrap();
    assert_eq!(hardware(&s.pipeline).family, HwFamily::Amf);

    caps.devices.clear();
    let s = select(&t, &caps, &src()).unwrap();
    assert_eq!(s.pipeline, Pipeline::Software);
    assert!(s.notes[0].contains("no GPU"), "{:?}", s.notes);
}

#[test]
fn none_and_open_gop_and_copy_only_stay_on_the_cpu() {
    let caps = capabilities();
    let s = select(&resolved(&ladder("none")), &caps, &src()).unwrap();
    assert_eq!(s.pipeline, Pipeline::Software);
    assert!(s.notes.is_empty());

    let mut open = ladder("auto");
    open["open_gop"] = json!(true);
    let s = select(&resolved(&open), &caps, &src()).unwrap();
    assert_eq!(s.pipeline, Pipeline::Software);
    assert!(s.notes[0].contains("open GOP"));

    let copy = json!({ "hw": "nvenc", "renditions": [{ "id": "c", "video": "copy" }] });
    let s = select(&resolved(&copy), &caps, &src()).unwrap();
    assert_eq!(s.pipeline, Pipeline::Software);
}

#[test]
fn an_explicit_family_without_a_usable_device_fails() {
    let mut caps = capabilities();
    // The device index does not exist.
    let mut t = ladder("nvenc");
    t["device"] = json!("1");
    let err = select(&resolved(&t), &caps, &src()).unwrap_err();
    assert!(matches!(err, SelectError::NoDevice { hw: "nvenc", .. }));
    assert!(err.to_string().contains("no matching device"), "{err}");

    // The encoder test failed.
    for test in caps.tests.iter_mut().filter(|t| t.device == NVIDIA) {
        test.ok = false;
    }
    let err = select(&resolved(&ladder("nvenc")), &caps, &src()).unwrap_err();
    assert!(err.to_string().contains("did not pass"), "{err}");
}

#[test]
fn ffmpeg_44_cannot_crop_on_cuda_frames_so_nvenc_is_not_chosen_for_a_shared_crop() {
    let mut caps = capabilities();
    hw_matrix::ffmpeg44(&mut caps);
    let mut t = ladder("nvenc");
    t["crop"] = json!({ "x": 0, "y": 8, "width": 1280, "height": 704 });
    let err = select(&resolved(&t), &caps, &src()).unwrap_err();
    assert!(err.to_string().contains("crops the picture"), "{err}");
    // The same transcoder runs on ffmpeg 8.
    select(&resolved(&t), &capabilities(), &src()).unwrap();
    // `auto` moves on to another family.
    t["hw"] = json!("auto");
    let s = select(&resolved(&t), &caps, &src()).unwrap();
    assert_ne!(hardware(&s.pipeline).family, HwFamily::Nvidia);
}

#[test]
fn ffmpeg_44_writes_no_option_the_build_lacks() {
    let mut caps = capabilities();
    hw_matrix::ffmpeg44(&mut caps);
    let mut t = ladder("nvenc");
    t["renditions"] = json!([{ "id": "a", "video": {
        "codec": "h264", "width": 640, "height": 360, "rc": "cbr", "bitrate_kbps": 1500
    } }]);
    let s = select(&resolved(&t), &caps, &src()).unwrap();
    let command = gammity_transcode::build(&gammity_transcode::BuildRequest {
        transcoder: &resolved(&t),
        capabilities: &caps,
        source: &src(),
        outputs: &hw_matrix::targets(&resolved(&t)),
        pipeline: s.pipeline,
    })
    .unwrap();
    let joined = command.args.join(" ");
    assert!(joined.contains("-rc:v cbr"), "{joined}");
    for lacking in ["cbr_padding", "format=nv12:", "pad_cuda", "bwdif_cuda"] {
        assert!(!joined.contains(lacking), "{lacking} in {joined}");
    }
    // ffmpeg 8 keeps all of them.
    let (_, command) = build_case(&Case {
        name: "x".into(),
        src: Src::Progressive,
        transcoder: t,
        caps: |_| {},
    });
    let joined = command.unwrap().args.join(" ");
    assert!(joined.contains("-cbr_padding:v 1"), "{joined}");
}

#[test]
fn a_filter_missing_in_the_build_skips_the_family_or_adds_a_hop() {
    let t = resolved(&ladder("auto"));
    let mut caps = capabilities();
    // No scale_cuda: NVIDIA cannot run a device chain at all, auto moves on.
    caps.filters.retain(|f| f != "scale_cuda");
    let s = select(&t, &caps, &src()).unwrap();
    assert_eq!(hardware(&s.pipeline).family, HwFamily::Qsv);
    let err = select(&resolved(&ladder("nvenc")), &caps, &src()).unwrap_err();
    assert!(err.to_string().contains("no scale_cuda"), "{err}");

    // A device scaler that failed its probe test on the device counts as missing.
    let mut caps = capabilities();
    for test in caps
        .device_tests
        .iter_mut()
        .filter(|t| t.kind == DeviceTestKind::Filter && t.name == "scale_cuda")
    {
        test.ok = false;
        test.error = Some("CUDA_ERROR_NO_DEVICE".into());
    }
    let err = select(&resolved(&ladder("nvenc")), &caps, &src()).unwrap_err();
    assert!(err.to_string().contains("CUDA_ERROR_NO_DEVICE"), "{err}");
}

#[test]
fn a_source_codec_without_a_hardware_decoder_is_decoded_in_software() {
    let t = resolved(&ladder("vaapi"));
    let mut caps = capabilities();
    // The device cannot decode H.264 (for example interlaced H.264 on some chips).
    for test in caps
        .device_tests
        .iter_mut()
        .filter(|t| t.kind == DeviceTestKind::Decode && t.name == "h264")
    {
        test.ok = false;
        test.error = Some("No support for codec h264 profile 100".into());
    }
    let s = select(&t, &caps, &src()).unwrap();
    let hw = hardware(&s.pipeline);
    assert_eq!(hw.decode, DecodeOn::Software);
    assert!(
        hw.decode_reason.as_deref().unwrap().contains("profile 100"),
        "{:?}",
        hw.decode_reason
    );
    // decode: "hw" refuses instead.
    let mut forced = ladder("vaapi");
    forced["decode"] = json!("hw");
    let err = select(&resolved(&forced), &caps, &src()).unwrap_err();
    assert!(err.to_string().contains("decode test failed"), "{err}");

    // Unknown codec: software decoding with auto, the device with decode hw.
    let unknown = Src::UnknownCodec.facts();
    let s = select(&t, &capabilities(), &unknown).unwrap();
    assert_eq!(hardware(&s.pipeline).decode, DecodeOn::Software);
    let s = select(&resolved(&forced), &capabilities(), &unknown).unwrap();
    assert_eq!(hardware(&s.pipeline).decode, DecodeOn::Device);

    // A codec without any hardware decoder.
    let mut other = src();
    other.video_codec = Some(gammity_transcode::SourceCodec::Other);
    let s = select(&t, &capabilities(), &other).unwrap();
    assert_eq!(hardware(&s.pipeline).decode, DecodeOn::Software);
    assert!(select(&resolved(&forced), &capabilities(), &other).is_err());

    // QSV without the QSV decoder for the codec.
    let mut caps = capabilities();
    caps.decoders.retain(|d| d.name != "h264_qsv");
    let s = select(&resolved(&ladder("qsv")), &caps, &src()).unwrap();
    assert_eq!(hardware(&s.pipeline).decode, DecodeOn::Software);
}

#[test]
fn renditions_the_device_cannot_encode_go_to_the_cpu() {
    let t = resolved(&json!({ "hw": "vaapi", "device": INTEL, "renditions": [
        { "id": "h", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1000 } },
        { "id": "m", "video": { "codec": "mpeg2", "width": 720, "height": 576, "bitrate_kbps": 4000 } },
        { "id": "a", "video": { "codec": "av1", "width": 640, "height": 360, "bitrate_kbps": 800 } },
        { "id": "x", "video": { "codec": "h264", "pix_fmt": "yuv420p10le", "profile": "high10", "bitrate_kbps": 2000 } },
        { "id": "i", "video": { "codec": "h264", "interlace": "tff", "bitrate_kbps": 2000 } }
    ] }));
    let s = select(&t, &capabilities(), &src()).unwrap();
    let hw = hardware(&s.pipeline);
    let cpu: Vec<&str> = hw.cpu_renditions.iter().map(|c| c.id.as_str()).collect();
    // av1_vaapi passed its test on this device: AV1 is encoded on it.
    assert_eq!(cpu, ["m", "x", "i"]);
    assert_eq!(s.notes.len(), 3);

    // An AV1 encoder test that failed (a GPU without AV1 encoding) puts AV1 on the CPU,
    // with a hint about the hardware it needs.
    let mut caps = capabilities();
    for t in caps.tests.iter_mut().filter(|t| t.encoder == "av1_vaapi") {
        t.ok = false;
        t.error =
            Some("No usable encoding entrypoint found for profile VAProfileAV1Profile0".into());
    }
    let s = select(&t, &caps, &src()).unwrap();
    let hw = hardware(&s.pipeline);
    let cpu: Vec<&str> = hw.cpu_renditions.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(cpu, ["m", "a", "x", "i"]);
    assert!(
        hw.cpu_renditions[1]
            .reason
            .contains("av1_vaapi did not pass")
            && hw.cpu_renditions[1].reason.contains("AV1 encoding needs"),
        "{}",
        hw.cpu_renditions[1].reason
    );

    // An ffmpeg without the AV1 encoder of the family.
    caps.encoders.retain(|e| e.name != "av1_vaapi");
    let s = select(&t, &caps, &src()).unwrap();
    let hw = hardware(&s.pipeline);
    assert_eq!(hw.cpu_renditions[1].reason, "this ffmpeg has no av1_vaapi");

    // Only renditions the device cannot encode: an explicit family fails, auto uses the CPU.
    let t = json!({ "hw": "nvenc", "renditions": [
        { "id": "m", "video": { "codec": "mpeg2", "bitrate_kbps": 4000 } }
    ] });
    assert!(select(&resolved(&t), &capabilities(), &src()).is_err());
    let mut auto = t;
    auto["hw"] = json!("auto");
    let s = select(&resolved(&auto), &capabilities(), &src()).unwrap();
    assert_eq!(s.pipeline, Pipeline::Software);
}

#[test]
fn mixed_ladders_share_one_download_or_split_before_the_upload() {
    let case = hw_matrix::curated()
        .into_iter()
        .find(|c| c.name == "nvenc_mixed_ladder_device_decode")
        .unwrap();
    let (_, command) = build_case(&case);
    let command = command.unwrap();
    let graph = graph_of(&command);
    assert_eq!(graph.matches("hwdownload").count(), 1, "{graph}");
    assert!(!graph.contains("hwupload"), "{graph}");
    let notes: Vec<&BuildNote> = command
        .renditions
        .iter()
        .flat_map(|r| r.notes.iter())
        .collect();
    assert_eq!(
        notes
            .iter()
            .filter(|n| matches!(n, BuildNote::OnCpu { .. }))
            .count(),
        2
    );

    let case = hw_matrix::curated()
        .into_iter()
        .find(|c| c.name == "nvenc_mixed_ladder_software_decode")
        .unwrap();
    let (_, command) = build_case(&case);
    let command = command.unwrap();
    let graph = graph_of(&command);
    assert!(!graph.contains("hwdownload"), "{graph}");
    assert_eq!(graph.matches("hwupload").count(), 1, "{graph}");
    // The crop runs once, before the split; each side deinterlaces on its own.
    assert_eq!(graph.matches("crop=").count(), 1, "{graph}");
    assert!(
        graph.contains("bwdif_cuda") && graph.contains("bwdif="),
        "{graph}"
    );
}

#[test]
fn settings_the_family_cannot_do_are_typed_errors_or_notes() {
    let caps = capabilities();
    let facts = src();
    let build = |fields: serde_json::Value| {
        let t = resolved(&fields);
        let s = select(&t, &caps, &facts).unwrap();
        let outputs = hw_matrix::targets(&t);
        gammity_transcode::build(&gammity_transcode::BuildRequest {
            transcoder: &t,
            capabilities: &caps,
            source: &facts,
            outputs: &outputs,
            pipeline: s.pipeline,
        })
    };
    // crf with a peak rate on VAAPI and AMF.
    for hw in ["vaapi", "amf"] {
        let err = build(json!({ "hw": hw, "renditions": [{ "id": "a", "video": {
            "codec": "h264", "rc": "crf", "crf": 23, "max_bitrate_kbps": 2000 } }] }))
        .unwrap_err();
        assert!(err.to_string().contains("max_bitrate_kbps"), "{hw}: {err}");
    }
    // B-frames on the AMF HEVC encoder.
    let err = build(json!({ "hw": "amf", "renditions": [{ "id": "a", "video": {
        "codec": "hevc", "bitrate_kbps": 2000, "b_frames": 2 } }] }))
    .unwrap_err();
    assert!(err.to_string().contains("b_frames"), "{err}");
    // refs on VAAPI is a note.
    let command = build(
        json!({ "hw": "vaapi", "renditions": [{ "id": "a", "video": {
        "codec": "h264", "bitrate_kbps": 2000, "refs": 4 } }] }),
    )
    .unwrap();
    assert!(command.renditions[0].notes.iter().any(|n| matches!(
        n,
        BuildNote::Ignored {
            setting: "refs",
            ..
        }
    )));
    assert!(!command.args.iter().any(|a| a == "-refs:v"));
}
