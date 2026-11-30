//! Golden argument vectors of the command builder (task 13.2) and its error cases.
//!
//! `UPDATE_GOLDENS=1 cargo test -p gammity-transcode --test command_goldens` rewrites
//! `tests/goldens/command.golden`; review the diff before committing it. The same cases run
//! through a real ffmpeg with `scripts/transcode-golden-e2e.sh`.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

#[path = "common/matrix.rs"]
mod matrix;

use std::fs;

use gammity_transcode::{BuildError, BuildRequest, FieldOrder, Pipeline, SourceFacts, build};
use serde_json::json;

const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/goldens/command.golden");

fn render() -> String {
    let mut out = String::new();
    for case in matrix::cases() {
        let command = matrix::build_case(&case).unwrap();
        out.push_str(&format!("### {}\n", case.name));
        out.push_str(&lines(&command.args));
    }
    out
}

/// One line per option with its value; an argument with whitespace is quoted.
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

#[test]
fn golden_argument_vectors() {
    let actual = render();
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        fs::write(GOLDEN, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(GOLDEN).expect("run with UPDATE_GOLDENS=1 to create it");
    if expected != actual {
        // Name the first case that differs; the whole diff is `git diff` after UPDATE_GOLDENS=1.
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
fn every_case_is_a_clean_argv() {
    for case in matrix::cases() {
        let command = matrix::build_case(&case).unwrap();
        for (i, arg) in command.args.iter().enumerate() {
            // One option or value per item: nothing was glued together for a shell. The filter
            // graph is the one value that has `;` (it separates chains).
            assert!(!arg.is_empty(), "{}: empty argument", case.name);
            let graph = i > 0 && command.args[i - 1] == "-filter_complex";
            let banned: &[char] = if graph {
                &['\n', '\0', '`', '$', '|', '&', '\\']
            } else {
                &['\n', '\0', '`', '$', ';', '|', '&', '\\']
            };
            assert!(!arg.contains(banned), "{}: {arg:?}", case.name);
        }
        assert_eq!(command.args.iter().filter(|a| *a == "-i").count(), 1);
        assert_eq!(
            command.renditions.len(),
            case.expect.len(),
            "{}: one output per rendition",
            case.name
        );
    }
}

#[test]
fn filter_graphs_hold_only_numbers_and_enums() {
    for case in matrix::cases() {
        let command = matrix::build_case(&case).unwrap();
        let Some(i) = command.args.iter().position(|a| a == "-filter_complex") else {
            continue;
        };
        let graph = &command.args[i + 1];
        assert!(
            graph
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" []:;,=/*()-_+.".contains(&b)),
            "{}: {graph}",
            case.name
        );
    }
}

#[test]
fn ids_stay_out_of_the_filter_graph() {
    let fields = json!({ "id": "zq9tc", "renditions": [
        { "id": "zq9a", "video": { "codec": "h264", "bitrate_kbps": 1000, "width": 640, "height": 360 } },
        { "id": "zq9b", "video": { "codec": "h264", "bitrate_kbps": 500, "width": 320, "height": 180 } },
    ]});
    let command = build_with(&fields, &progressive(), |_| {}).unwrap();
    let i = command
        .args
        .iter()
        .position(|a| a == "-filter_complex")
        .unwrap();
    assert!(
        !command.args[i + 1].contains("zq9"),
        "{}",
        command.args[i + 1]
    );
}

fn build_with(
    fields: &serde_json::Value,
    facts: &SourceFacts,
    tweak: impl FnOnce(&mut gammity_transcode::OutputTarget),
) -> Result<gammity_transcode::FfmpegCommand, BuildError> {
    let t = matrix::resolved(fields);
    let caps = matrix::capabilities();
    let mut outputs = matrix::targets(&t);
    if let Some(first) = outputs.first_mut() {
        tweak(first);
    }
    build(&BuildRequest {
        transcoder: &t,
        capabilities: &caps,
        source: facts,
        outputs: &outputs,
        pipeline: Pipeline::Software,
    })
}

fn video(extra: serde_json::Value) -> serde_json::Value {
    let mut v = json!({ "codec": "h264", "bitrate_kbps": 1000 });
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({ "renditions": [{ "id": "a", "video": v }] })
}

fn progressive() -> SourceFacts {
    matrix::Src::Progressive.facts(None)
}

#[test]
fn impossible_combinations_are_typed_errors() {
    let facts = progressive();
    let err = |fields: serde_json::Value| build_with(&fields, &facts, |_| {}).unwrap_err();

    assert!(matches!(
        err(video(json!({ "codec": "av1", "interlace": "tff" }))),
        BuildError::Unsupported {
            what: "interlaced output",
            ..
        }
    ));
    assert!(matches!(
        err(video(json!({ "codec": "hevc", "interlace": "mbaff" }))),
        BuildError::Unsupported { what: "mbaff", .. }
    ));
    assert!(matches!(
        err(video(json!({ "codec": "av1", "b_frames": 2 }))),
        BuildError::Unsupported {
            what: "b_frames",
            ..
        }
    ));
    assert!(matches!(
        err(video(json!({ "codec": "mpeg2", "refs": 2 }))),
        BuildError::Unsupported { what: "refs", .. }
    ));
    assert!(matches!(
        err(video(json!({ "codec": "mpeg2", "pix_fmt": "yuv420p10le" }))),
        BuildError::Unsupported {
            what: "10-bit output",
            ..
        }
    ));
    assert!(matches!(
        err(video(
            json!({ "codec": "mpeg2", "rc": "crf", "crf": 20, "bitrate_kbps": null })
        )),
        BuildError::Unsupported { .. }
    ));
    assert!(matches!(
        err(video(json!({ "width": 640, "dar": "16:9" }))),
        BuildError::DarNeedsSize { .. }
    ));
    assert!(matches!(
        err(video(
            json!({ "width": 640, "height": 360, "background": "red" })
        )),
        BuildError::InvalidColor { .. }
    ));
    assert!(matches!(
        err(video(json!({ "sar": "16/9" }))),
        BuildError::InvalidRatio { .. }
    ));
    assert!(matches!(
        err(video(json!({ "preset": "12" }))),
        BuildError::InvalidPreset { .. }
    ));
    assert!(matches!(
        err(video(json!({ "rc": "cbr", "bitrate_kbps": null }))),
        BuildError::MissingBitrate { .. }
    ));
    assert!(matches!(
        err(video(json!({ "rc": "crf", "bitrate_kbps": null }))),
        BuildError::MissingCrf { .. }
    ));
    assert!(matches!(
        err(
            json!({ "crop": { "x": 0, "y": 0, "width": 1280, "height": 722 },
                    "renditions": [{ "id": "a", "video": "copy" }] })
        ),
        BuildError::InvalidCrop(_)
    ));
}

#[test]
fn av1_is_refused_when_ts_cannot_carry_it() {
    let t = matrix::resolved(&video(json!({ "codec": "av1" })));
    let mut caps = matrix::capabilities();
    caps.av1_ts.status = gammity_transcode::Av1TsStatus::Unsupported;
    let outputs = matrix::targets(&t);
    let err = build(&BuildRequest {
        transcoder: &t,
        capabilities: &caps,
        source: &progressive(),
        outputs: &outputs,
        pipeline: Pipeline::Software,
    })
    .unwrap_err();
    assert_eq!(err, BuildError::Av1NotCarried);
}

#[test]
fn open_gop_is_refused_in_a_ladder_only() {
    let facts = progressive();
    let ladder = json!({ "open_gop": true, "renditions": [
        { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000 } },
        { "id": "b", "video": { "codec": "h264", "bitrate_kbps": 500 } },
    ]});
    assert_eq!(
        build_with(&ladder, &facts, |_| {}).unwrap_err(),
        BuildError::OpenGopInLadder
    );
    // A copied rendition next to one encoded rendition is not a ladder of encodes.
    let single = json!({ "open_gop": true, "renditions": [
        { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000 } },
        { "id": "b", "video": "copy" },
    ]});
    build_with(&single, &facts, |_| {}).unwrap();
}

#[test]
fn missing_encoder_and_filter_are_reported() {
    let facts = SourceFacts {
        field_order: FieldOrder::Tff,
        ..progressive()
    };
    let t = matrix::resolved(&json!({ "deinterlace": "on", "renditions": [
        { "id": "a", "video": { "codec": "hevc", "bitrate_kbps": 1000 } }
    ]}));
    let outputs = matrix::targets(&t);
    let request = |caps: &gammity_transcode::Capabilities| {
        build(&BuildRequest {
            transcoder: &t,
            capabilities: caps,
            source: &facts,
            outputs: &outputs,
            pipeline: Pipeline::Software,
        })
    };
    let mut caps = matrix::capabilities();
    caps.encoders.retain(|e| e.name != "libx265");
    assert!(matches!(
        request(&caps),
        Err(BuildError::EncoderUnavailable {
            encoder: "libx265",
            ..
        })
    ));
    let mut caps = matrix::capabilities();
    caps.filters.retain(|f| f != "bwdif" && f != "yadif");
    assert!(matches!(
        request(&caps),
        Err(BuildError::FilterUnavailable { .. })
    ));
    // Without bwdif the older yadif takes over.
    let mut caps = matrix::capabilities();
    caps.filters.retain(|f| f != "bwdif");
    let command = request(&caps).unwrap();
    assert!(
        command
            .args
            .iter()
            .any(|a| a.contains("yadif=mode=send_frame"))
    );
}

#[test]
fn outputs_are_checked() {
    let facts = progressive();
    let fields = video(json!({}));
    assert!(matches!(
        build_with(&fields, &facts, |o| o.rendition = "other".into()).unwrap_err(),
        BuildError::MissingOutput { .. }
    ));
    assert!(matches!(
        build_with(&fields, &facts, |o| o.path = "x".repeat(108)).unwrap_err(),
        BuildError::InvalidOutput { .. }
    ));
    assert!(matches!(
        build_with(&fields, &facts, |o| o.path = String::new()).unwrap_err(),
        BuildError::InvalidOutput { .. }
    ));
    assert!(matches!(
        build_with(&fields, &facts, |o| o.service_name = Some("a\nb".into())).unwrap_err(),
        BuildError::InvalidOutput { .. }
    ));
    // A path of exactly the limit is fine and used as given.
    let command = build_with(&fields, &facts, |o| {
        o.path = format!("/{}", "x".repeat(106))
    })
    .unwrap();
    assert!(command.renditions[0].url.starts_with("unix:/xxx"));
    assert_eq!(
        build_with(&json!({ "renditions": [] }), &facts, |_| {}).unwrap_err(),
        BuildError::NoRenditions
    );
}

#[test]
fn service_metadata_is_one_argument_each() {
    let facts = progressive();
    let command = build_with(&video(json!({})), &facts, |o| {
        o.service_name = Some("News HD & Co".into());
        o.service_provider = Some("Provider; x".into());
    })
    .unwrap();
    assert!(
        command
            .args
            .contains(&"service_name=News HD & Co".to_owned())
    );
    assert!(
        command
            .args
            .contains(&"service_provider=Provider; x".to_owned())
    );
}

#[test]
fn sar_dar_and_aspect_handling() {
    let anamorphic = matrix::Src::Interlaced.facts(None);
    let square = matrix::Src::Progressive.facts(None);
    let graph = |fields: serde_json::Value, facts: &SourceFacts| {
        let command = build_with(&fields, facts, |_| {}).unwrap();
        let i = command
            .args
            .iter()
            .position(|a| a == "-filter_complex")
            .unwrap();
        command.args[i + 1].clone()
    };
    // Square pixels by default: an anamorphic source gets its width stretched first.
    let g = graph(
        video(json!({ "width": 1024, "height": 576, "resize": "scale" })),
        &anamorphic,
    );
    assert!(g.contains("scale=w=trunc(iw*sar/2)*2:h=ih"), "{g}");
    assert!(g.contains("setsar=sar=1/1"), "{g}");
    // A square source needs no such stage.
    let g = graph(
        video(json!({ "width": 640, "height": 360, "resize": "scale" })),
        &square,
    );
    assert!(!g.contains("iw*sar"), "{g}");
    // dar becomes a sar for the output size: 16:9 in 720x576 is 64:45.
    let g = graph(
        video(json!({ "width": 720, "height": 576, "dar": "16:9" })),
        &anamorphic,
    );
    assert!(g.contains("setsar=sar=64/45"), "{g}");
    // A source of unknown aspect still gets the stage; ffmpeg reads `sar` per frame.
    let unknown = SourceFacts::default();
    let g = graph(video(json!({ "width": 640, "height": 360 })), &unknown);
    assert!(g.contains("iw*sar"), "{g}");
}
