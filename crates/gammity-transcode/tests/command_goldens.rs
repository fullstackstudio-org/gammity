//! Golden argument vectors of the command builder (task 13.2) and its error cases.
//!
//! `UPDATE_GOLDENS=1 cargo test -p gammity-transcode --test command_goldens` rewrites
//! `tests/goldens/command.golden`; review the diff before committing it. The same cases run
//! through a real ffmpeg with `scripts/transcode-golden-e2e.sh`.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

#[path = "common/matrix.rs"]
mod matrix;

use std::fs;

use gammity_transcode::{
    BuildError, BuildNote, BuildRequest, FieldOrder, Pipeline, SourceFacts, build,
};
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

/// The video arguments of a software build of `fields` with changed capabilities.
fn video_args_with_caps(
    fields: &serde_json::Value,
    tweak: impl FnOnce(&mut gammity_transcode::probe::Capabilities),
) -> Result<(Vec<String>, Vec<BuildNote>), BuildError> {
    let t = matrix::resolved(fields);
    let mut caps = matrix::capabilities();
    tweak(&mut caps);
    let outputs = matrix::targets(&t);
    let command = build(&BuildRequest {
        transcoder: &t,
        capabilities: &caps,
        source: &progressive(),
        outputs: &outputs,
        pipeline: Pipeline::Software,
    })?;
    let start = command.args.iter().position(|a| a == "-c:v").unwrap();
    let end = command.args[start..]
        .iter()
        .position(|a| a == "-c:d" || a == "-c:a" || a == "-c:s" || a == "-map")
        .map_or(command.args.len(), |n| start + n);
    let notes = command
        .renditions
        .iter()
        .flat_map(|r| r.notes.clone())
        .collect();
    Ok((command.args[start..end].to_vec(), notes))
}

fn without_svt(caps: &mut gammity_transcode::probe::Capabilities) {
    caps.encoders.retain(|e| e.name != "libsvtav1");
    caps.encoders.push(gammity_transcode::probe::CodecEntry {
        name: "libaom-av1".into(),
        kind: gammity_transcode::probe::CodecKind::Video,
        description: String::new(),
    });
}

#[test]
fn av1_falls_back_to_libaom_without_libsvtav1() {
    // Constant quality: crf with -b:v 0; the preset through the SVT-AV1 scale.
    let (args, _) = video_args_with_caps(
        &video(json!({ "codec": "av1", "rc": "crf", "crf": 30, "preset": "12" })),
        without_svt,
    )
    .unwrap();
    assert_eq!(
        args.join(" "),
        "-c:v libaom-av1 -usage:v realtime -cpu-used:v 8 -row-mt:v 1 -crf:v 30 -b:v 0 \
         -g:v 51 -force_key_frames:v \
         expr:if(isnan(prev_forced_t),1,gte(t,(floor(prev_forced_t/2)+1)*2))"
    );

    // CBR: equal b, minrate and maxrate (libaom's CBR), the default preset (veryfast, 7);
    // a level is noted as not applied.
    let (args, notes) = video_args_with_caps(
        &video(json!({ "codec": "av1", "rc": "cbr", "bitrate_kbps": 2000, "level": "4.0" })),
        without_svt,
    )
    .unwrap();
    let joined = args.join(" ");
    assert!(
        joined.starts_with(
            "-c:v libaom-av1 -usage:v realtime -cpu-used:v 7 -row-mt:v 1 -b:v 2000k \
             -minrate:v 2000k -maxrate:v 2000k -bufsize:v 4000k"
        ),
        "{joined}"
    );
    assert!(!joined.contains("svtav1-params"), "{joined}");
    assert!(notes.iter().any(|n| matches!(
        n,
        BuildNote::Ignored {
            setting: "level",
            ..
        }
    )));

    // Capped constant quality: crf with the peak as the bitrate (constrained quality).
    let (args, _) = video_args_with_caps(
        &video(json!({ "codec": "av1", "rc": "crf", "crf": 40, "max_bitrate_kbps": 1500 })),
        without_svt,
    )
    .unwrap();
    assert!(
        args.join(" ")
            .contains("-crf:v 40 -b:v 1500k -bufsize:v 3000k"),
        "{args:?}"
    );

    // libaom options from encoder_options and extra_args apply; SVT-AV1 ones are skipped.
    let (args, notes) = video_args_with_caps(
        &video(json!({ "codec": "av1", "bitrate_kbps": 1000,
            "encoder_options": { "svtav1-params": "tune=0" },
            "extra_args": ["-tile-columns", "2", "-preset", "8"] })),
        without_svt,
    )
    .unwrap();
    let joined = args.join(" ");
    assert!(joined.ends_with("-tile-columns:v 2"), "{joined}");
    assert!(!joined.contains("tune=0"), "{joined}");
    assert!(
        notes
            .iter()
            .filter(|n| matches!(n, BuildNote::ExtraArgSkipped { .. }))
            .count()
            == 2,
        "{notes:?}"
    );
}

#[test]
fn av1_prefers_libsvtav1_unless_its_test_failed() {
    let fields = video(json!({ "codec": "av1", "bitrate_kbps": 1000 }));
    let both = |caps: &mut gammity_transcode::probe::Capabilities| {
        caps.encoders.push(gammity_transcode::probe::CodecEntry {
            name: "libaom-av1".into(),
            kind: gammity_transcode::probe::CodecKind::Video,
            description: String::new(),
        });
    };
    let (args, _) = video_args_with_caps(&fields, both).unwrap();
    assert_eq!(args[1], "libsvtav1");

    let failed = |caps: &mut gammity_transcode::probe::Capabilities| {
        both(caps);
        caps.tests.push(gammity_transcode::probe::EncodeTest {
            device: "cpu".into(),
            family: gammity_transcode::probe::EncoderFamily::Software,
            codec: "av1".into(),
            encoder: "libsvtav1".into(),
            ok: false,
            error: Some("Svt[error]: instance init failed".into()),
            took_ms: 3,
        });
    };
    let (args, _) = video_args_with_caps(&fields, failed).unwrap();
    assert_eq!(args[1], "libaom-av1");

    // Neither encoder: the preferred one is reported missing.
    let err = video_args_with_caps(&fields, |caps| {
        caps.encoders.retain(|e| e.name != "libsvtav1");
    })
    .unwrap_err();
    assert_eq!(
        err,
        BuildError::EncoderUnavailable {
            rendition: "a".into(),
            encoder: "libsvtav1"
        }
    );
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

// ---- Audio, track mapping, ancillary tracks and identity (task 13.3) ----

fn multi() -> SourceFacts {
    matrix::Src::Multi.facts(None)
}

/// The renditions of one H.264 encode, plus `extra` transcoder fields.
fn with_audio(extra: serde_json::Value) -> serde_json::Value {
    let mut t = json!({ "renditions": [
        { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000 } }
    ]});
    t.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    t
}

fn args_of(fields: serde_json::Value, facts: &SourceFacts) -> Vec<String> {
    build_with(&fields, facts, |_| {}).unwrap().args
}

/// The values of every occurrence of `option`.
fn values(args: &[String], option: &str) -> Vec<String> {
    args.windows(2)
        .filter(|w| w[0] == option)
        .map(|w| w[1].clone())
        .collect()
}

#[test]
fn every_filter_graph_holds_only_numbers_and_enums() {
    for case in matrix::cases() {
        let command = matrix::build_case(&case).unwrap();
        for (i, arg) in command.args.iter().enumerate() {
            if i == 0 || command.args[i - 1] != "-filter_complex" {
                continue;
            }
            assert!(
                arg.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" []:;,=/*()-_+.".contains(&b)),
                "{}: {arg}",
                case.name
            );
        }
    }
}

#[test]
fn audio_streams_follow_the_entries_in_order() {
    let args = args_of(
        with_audio(json!({ "audio_tracks": [
            { "index": 0, "audio": { "codec": "aac", "layout": "stereo" } },
            { "index": 0, "audio": { "codec": "copy" } },
            { "index": 1, "audio": { "codec": "opus", "bitrate_kbps": 64 } },
        ]})),
        &multi(),
    );
    let maps = values(&args, "-map");
    // video, the filtered AAC, the copy, the Opus (straight from the source), the ancillary.
    assert_eq!(
        maps,
        [
            "[v0]", "[a0]", "0:i:257", "0:i:258", "0:i:259", "0:i:260", "0:i:261"
        ]
    );
    assert_eq!(values(&args, "-c:a:0"), ["aac"]);
    assert_eq!(values(&args, "-c:a:1"), ["copy"]);
    assert_eq!(values(&args, "-c:a:2"), ["libopus"]);
    // Stereo gets 128 kbit/s unless set; the layout names a downmix that is explicit.
    assert_eq!(values(&args, "-b:a:0"), ["128k"]);
    assert_eq!(values(&args, "-b:a:2"), ["64k"]);
    // A copy has no encoder options.
    assert!(values(&args, "-ar:a:1").is_empty());
    let graph = values(&args, "-filter_complex");
    assert_eq!(
        graph.last().unwrap(),
        "[0:i:257]aformat=channel_layouts=stereo[a0]"
    );
}

#[test]
fn the_default_is_every_track_with_the_default_profile() {
    let args = args_of(with_audio(json!({})), &multi());
    assert_eq!(values(&args, "-map")[..3], ["[v0]", "0:i:257", "0:i:258"]);
    assert_eq!(values(&args, "-c:a:0"), ["aac"]);
    assert_eq!(values(&args, "-c:a:1"), ["aac"]);
    // 5.1 has no default bitrate (the encoder's own), stereo has 128.
    assert!(values(&args, "-b:a:0").is_empty());
    assert_eq!(values(&args, "-b:a:1"), ["128k"]);
    assert_eq!(values(&args, "-ar:a:0"), ["48000"]);
    // The language of the source track is written on the encoded track.
    assert_eq!(values(&args, "-metadata:s:a:0"), ["language=eng"]);
    assert_eq!(values(&args, "-metadata:s:a:1"), ["language=deu"]);
}

#[test]
fn unknown_source_tracks_map_everything_with_wildcards() {
    let args = args_of(
        with_audio(json!({ "audio": { "codec": "aac", "layout": "stereo", "volume_db": -3.0 } })),
        &progressive(),
    );
    assert!(args.windows(2).any(|w| w == ["-map", "0:a?"]));
    assert_eq!(values(&args, "-c:a"), ["aac"]);
    assert_eq!(
        values(&args, "-filter:a"),
        ["aformat=channel_layouts=stereo,volume=-3dB"]
    );
    assert!(values(&args, "-streamid").is_empty());
    assert!(args.windows(2).any(|w| w == ["-map", "0:s?"]));
    assert!(args.windows(2).any(|w| w == ["-map", "0:d?"]));
    assert!(args.contains(&"-copy_unknown".to_owned()));
    // One graph only: the video one.
    assert_eq!(values(&args, "-filter_complex").len(), 1);
}

#[test]
fn selecting_tracks_needs_the_source_tracks() {
    let unknown = progressive();
    for fields in [
        json!({ "audio_tracks": [{ "index": 0 }] }),
        json!({ "audio_tracks": [{ "language": "eng" }] }),
        json!({ "audio_tracks": [{ "pid": 257 }] }),
    ] {
        assert!(matches!(
            build_with(&with_audio(fields), &unknown, |_| {}).unwrap_err(),
            BuildError::SourceTracksUnknown { .. }
        ));
    }
    assert!(matches!(
        build_with(
            &with_audio(json!({ "audio": { "split_channels": true } })),
            &unknown,
            |_| {}
        )
        .unwrap_err(),
        BuildError::SourceTracksUnknown {
            what: "split_channels"
        }
    ));
    let facts = multi();
    for (fields, wanted) in [
        (json!({ "audio_tracks": [{ "index": 2 }] }), "index 2"),
        (
            json!({ "audio_tracks": [{ "language": "fre" }] }),
            "language fre",
        ),
        (json!({ "audio_tracks": [{ "pid": 999 }] }), "pid 999"),
    ] {
        match build_with(&with_audio(fields), &facts, |_| {}).unwrap_err() {
            BuildError::AudioTrackNotFound { entry: 0, selector } => assert_eq!(selector, wanted),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn audio_codec_limits_are_typed_errors() {
    let facts = multi();
    let err = |audio: serde_json::Value, index: u32| {
        build_with(
            &with_audio(json!({ "audio_tracks": [{ "index": index, "audio": audio }] })),
            &facts,
            |_| {},
        )
        .unwrap_err()
    };
    // MP2 takes two channels, AC-3 six.
    assert!(matches!(
        err(json!({ "codec": "mp2" }), 0),
        BuildError::AudioUnsupported {
            what: "this number of channels",
            ..
        }
    ));
    assert!(matches!(
        err(json!({ "codec": "ac3", "layout": "7.1" }), 0),
        BuildError::AudioUnsupported { .. }
    ));
    // Opus has its own sample rates, MP2 its own bitrates.
    assert!(matches!(
        err(json!({ "codec": "opus", "sample_rate": 44100 }), 1),
        BuildError::AudioUnsupported {
            what: "this sample rate",
            ..
        }
    ));
    assert!(matches!(
        err(json!({ "codec": "mp2", "bitrate_kbps": 512 }), 1),
        BuildError::AudioUnsupported {
            what: "this bitrate",
            ..
        }
    ));
    // G.711 is mono.
    assert!(matches!(
        err(json!({ "codec": "alaw", "layout": "stereo" }), 1),
        BuildError::AudioUnsupported { .. }
    ));
    // An odd channel count has no layout to split into mono tracks.
    assert!(matches!(
        err(
            json!({ "codec": "aac", "split_channels": true, "channels": 3 }),
            0
        ),
        BuildError::AudioUnsupported { .. }
    ));
}

#[test]
fn a_rendition_overrides_the_audio_of_the_transcoder_field_by_field() {
    let args = args_of(
        json!({
            "audio": { "codec": "aac", "bitrate_kbps": 96 },
            "audio_tracks": [{ "index": 1 }],
            "renditions": [
                { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000 },
                  "audio": { "bitrate_kbps": 48 } }
            ]
        }),
        &multi(),
    );
    assert_eq!(values(&args, "-c:a:0"), ["aac"]);
    assert_eq!(values(&args, "-b:a:0"), ["48k"]);
}

#[test]
fn encoder_options_of_audio_are_scoped_to_the_stream() {
    let args = args_of(
        with_audio(json!({ "audio_tracks": [{ "index": 1, "audio": {
            "codec": "opus", "encoder_options": { "application": "voip", "frame_duration": "20" }
        } }]})),
        &multi(),
    );
    assert_eq!(values(&args, "-application:a:0"), ["voip"]);
    assert_eq!(values(&args, "-frame_duration:a:0"), ["20"]);
}

#[test]
fn filters_run_once_and_fan_out_to_the_renditions() {
    let fields = json!({
        "audio": { "codec": "aac", "loudness": {} },
        "audio_tracks": [{ "index": 1 }],
        "renditions": [
            { "id": "hd", "video": { "codec": "h264", "bitrate_kbps": 1000 } },
            { "id": "sd", "video": { "codec": "h264", "bitrate_kbps": 400, "width": 320, "height": 180 },
              "audio": { "bitrate_kbps": 64 } }
        ]
    });
    let args = args_of(fields, &multi());
    let graphs = values(&args, "-filter_complex");
    assert_eq!(graphs.len(), 2);
    assert_eq!(
        graphs[1],
        "[0:i:258]loudnorm=I=-23:TP=-1:LRA=7,asplit=2[a0r0][a0r1]"
    );
    let maps = values(&args, "-map");
    assert!(maps.contains(&"[a0r0]".to_owned()));
    assert!(maps.contains(&"[a0r1]".to_owned()));
}

#[test]
fn split_channels_make_one_mono_stream_per_channel() {
    let args = args_of(
        with_audio(json!({
            "subtitles": "drop", "data": "drop",
            "audio_tracks": [{ "index": 0, "audio": { "codec": "aac", "split_channels": true } }]
        })),
        &multi(),
    );
    let graphs = values(&args, "-filter_complex");
    assert_eq!(
        graphs[1],
        "[0:i:257]aformat=channel_layouts=5.1,channelsplit=channel_layout=5.1\
         [s0c0][s0c1][s0c2][s0c3][s0c4][s0c5]\
         ;[s0c0]channelmap=map=0:channel_layout=mono[a0c0]\
         ;[s0c1]channelmap=map=0:channel_layout=mono[a0c1]\
         ;[s0c2]channelmap=map=0:channel_layout=mono[a0c2]\
         ;[s0c3]channelmap=map=0:channel_layout=mono[a0c3]\
         ;[s0c4]channelmap=map=0:channel_layout=mono[a0c4]\
         ;[s0c5]channelmap=map=0:channel_layout=mono[a0c5]"
    );
    assert_eq!(
        values(&args, "-streamid")[1..],
        ["1:512", "2:513", "3:514", "4:515", "5:516", "6:517"]
    );
    // Mono tracks: no downmix option, one language each.
    assert!(values(&args, "-ac:a:0").is_empty());
    assert_eq!(values(&args, "-metadata:s:a:5"), ["language=eng"]);
}

#[test]
fn pids_are_kept_for_copies_and_deterministic_for_encodes() {
    let fields = with_audio(json!({ "audio_tracks": [
        { "index": 0, "audio": { "codec": "aac" } },
        { "index": 0, "audio": { "codec": "copy" } },
        { "index": 1, "audio": { "codec": "mp2" }, "out_pid": 700 },
        { "index": 1, "audio": { "codec": "opus" } },
    ]}));
    let first = args_of(fields.clone(), &multi());
    let second = args_of(fields, &multi());
    assert_eq!(first, second, "a restart builds the same command");
    assert_eq!(
        values(&first, "-streamid"),
        // video 0x100, AAC 0x200, the AC-3 copy keeps 257, MP2 is 700, Opus 0x201, then the
        // copied teletext, DVB subtitle and SCTE-35 tracks keep theirs.
        [
            "0:256", "1:512", "2:257", "3:700", "4:513", "5:259", "6:260", "7:261"
        ]
    );
}

#[test]
fn colliding_pids_are_an_error_and_the_pmt_pid_moves_out_of_the_way() {
    // Two outputs that both copy the same source track would share its PID.
    assert!(matches!(
        build_with(
            &with_audio(json!({ "audio_tracks": [
                { "index": 0, "audio": { "codec": "copy" } },
                { "index": 0, "audio": { "codec": "copy" } },
            ]})),
            &multi(),
            |_| {}
        )
        .unwrap_err(),
        BuildError::PidConflict { pid: 257, .. }
    ));
    // An out_pid that is a kept source PID.
    assert!(matches!(
        build_with(
            &with_audio(json!({ "audio_tracks": [
                { "index": 1, "out_pid": 259, "audio": { "codec": "aac" } },
            ]})),
            &multi(),
            |_| {}
        )
        .unwrap_err(),
        BuildError::PidConflict { pid: 259, .. }
    ));
    // An entry with an out_pid that produces several streams has no single PID to keep.
    assert!(matches!(
        build_with(
            &with_audio(json!({ "audio_tracks": [{ "out_pid": 600 }] })),
            &multi(),
            |_| {}
        )
        .unwrap_err(),
        BuildError::OutPidAmbiguous { entry: 0 }
    ));
    // A copied track on the PID the PMT would use moves the PMT.
    let mut facts = multi();
    facts.tracks.as_mut().unwrap().audio[0].pid = 0x1000;
    let args = args_of(
        with_audio(json!({ "audio_tracks": [{ "index": 0, "audio": { "codec": "copy" } }] })),
        &facts,
    );
    assert_eq!(values(&args, "-mpegts_pmt_start_pid"), ["8190"]);
    assert!(values(&args, "-streamid").contains(&"1:4096".to_owned()));
}

#[test]
fn subtitles_follow_the_picture_size_and_the_choice() {
    use gammity_transcode::BuildNote;
    let facts = multi();
    // Same size: everything is kept.
    let kept = build_with(&with_audio(json!({})), &facts, |_| {}).unwrap();
    assert!(
        !kept.renditions[0]
            .notes
            .iter()
            .any(|n| matches!(n, BuildNote::SubtitlesDropped { .. }))
    );
    // The copied data track is flagged: ffmpeg rewraps it as private data.
    assert!(
        kept.renditions[0]
            .notes
            .contains(&BuildNote::DataAsPrivateStream { pid: Some(261) })
    );
    // Rescaled: the DVB bitmaps go, the teletext stays, and the status says so.
    let resized = build_with(
        &json!({ "renditions": [{ "id": "a", "video": {
            "codec": "h264", "bitrate_kbps": 400, "width": 320, "height": 180 } }] }),
        &facts,
        |_| {},
    )
    .unwrap();
    let maps = values(&resized.args, "-map");
    assert!(maps.contains(&"0:i:259".to_owned()));
    assert!(!maps.contains(&"0:i:260".to_owned()));
    assert!(
        resized.renditions[0]
            .notes
            .iter()
            .any(|n| matches!(n, BuildNote::SubtitlesDropped { pid: Some(260), .. }))
    );
    // `drop` leaves every ancillary track out, without a note.
    let dropped = build_with(
        &with_audio(json!({ "subtitles": "drop", "data": "drop" })),
        &facts,
        |_| {},
    )
    .unwrap();
    let maps = values(&dropped.args, "-map");
    assert!(!maps.iter().any(|m| m == "0:i:259" || m == "0:i:261"));
    assert!(!dropped.args.contains(&"-copy_unknown".to_owned()));
    assert!(dropped.renditions[0].notes.is_empty());
    // Without the source tracks a rescaled rendition cannot tell DVB from teletext.
    let blind = build_with(
        &json!({ "renditions": [{ "id": "a", "video": {
            "codec": "h264", "bitrate_kbps": 400, "width": 320, "height": 180 } }] }),
        &progressive(),
        |_| {},
    )
    .unwrap();
    assert!(!blind.args.contains(&"0:s?".to_owned()));
    assert!(
        blind.renditions[0]
            .notes
            .iter()
            .any(|n| matches!(n, BuildNote::SubtitlesDropped { pid: None, .. }))
    );
}

#[test]
fn the_service_identity_of_the_source_is_kept() {
    let facts = multi();
    let args = args_of(with_audio(json!({})), &facts);
    assert_eq!(values(&args, "-mpegts_service_id"), ["77"]);
    assert!(args.contains(&"service_name=Source News".to_owned()));
    assert!(args.contains(&"service_provider=SrcProv".to_owned()));
    // An output target's own name wins; control characters in the source's are ignored.
    let command = build_with(&with_audio(json!({})), &facts, |o| {
        o.service_name = Some("Other".into());
    })
    .unwrap();
    assert!(command.args.contains(&"service_name=Other".to_owned()));
    let mut odd = multi();
    odd.service_name = Some("a\nb".into());
    let args = args_of(with_audio(json!({})), &odd);
    assert!(args.contains(&"service_name=tc-a".to_owned()));
    // No facts: ffmpeg's default for the program number, our default for the texts.
    let args = args_of(with_audio(json!({})), &progressive());
    assert!(values(&args, "-mpegts_service_id").is_empty());
    assert!(args.contains(&"service_provider=gammity".to_owned()));
}

#[test]
fn a_copied_video_keeps_its_pid() {
    let args = args_of(
        json!({ "renditions": [{ "id": "a", "video": "copy" }] }),
        &multi(),
    );
    assert_eq!(values(&args, "-streamid")[0], "0:256");
}

#[test]
fn missing_audio_encoders_and_filters_are_reported() {
    let facts = multi();
    let t = matrix::resolved(&with_audio(json!({
        "audio": { "codec": "opus", "loudness": {} }
    })));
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
    caps.encoders.retain(|e| e.name != "libopus");
    assert!(matches!(
        request(&caps),
        Err(BuildError::EncoderUnavailable {
            encoder: "libopus",
            ..
        })
    ));
    let mut caps = matrix::capabilities();
    caps.filters.retain(|f| f != "loudnorm");
    assert!(matches!(
        request(&caps),
        Err(BuildError::FilterUnavailable { filter: "loudnorm" })
    ));
}

#[test]
fn a_copied_scte35_track_is_named_so_gammity_can_restore_it() {
    use gammity_transcode::BuildNote;
    // The source has a private track (261) and a SCTE-35 track (400); only the SCTE-35 PID
    // is named, never the other private data.
    let mut facts = multi();
    let tracks = facts.tracks.as_mut().unwrap();
    tracks.data = vec![261, 400];
    tracks.scte35 = vec![400];
    let built = build_with(&with_audio(json!({})), &facts, |_| {}).unwrap();
    let r = &built.renditions[0];
    assert_eq!(r.scte35_pids, vec![400]);
    assert!(r.notes.contains(&BuildNote::Scte35Restored { pid: 400 }));
    assert!(
        r.notes
            .contains(&BuildNote::DataAsPrivateStream { pid: Some(261) })
    );
    // The PID is kept (that is what lets gammity find it in the output).
    let args = built.args.join(" ");
    assert!(args.contains("-map 0:i:400"), "{args}");
    assert!(args.contains(":400"), "{args}");
    // Dropped data: nothing to restore.
    let dropped = build_with(&with_audio(json!({ "data": "drop" })), &facts, |_| {}).unwrap();
    assert!(dropped.renditions[0].scte35_pids.is_empty());
    // Without the source tracks the PID of the output is not known.
    let mut unknown = facts.clone();
    unknown.tracks = None;
    let built = build_with(&with_audio(json!({})), &unknown, |_| {}).unwrap();
    assert!(built.renditions[0].scte35_pids.is_empty());
}

// ---- extra_args and copying one track type ---------------------------------------------------

fn position(args: &[String], needle: &str) -> usize {
    args.iter()
        .position(|a| a == needle)
        .unwrap_or_else(|| panic!("{needle} not in {args:?}"))
}

#[test]
fn video_extra_args_follow_gammitys_own_options_in_the_video_stream_position() {
    let args = args_of(
        json!({ "renditions": [
            { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000,
                "encoder_options": { "tune": "zerolatency" },
                "extra_args": ["-bf", "0", "-x264-params", "ref=3:me=umh"] } }
        ]}),
        &progressive(),
    );
    // Scoped to the video stream, one argument per item.
    let bf = position(&args, "-bf:v");
    assert_eq!(args[bf + 1], "0");
    // After the encoder options, which come after everything gammity set.
    assert!(bf > position(&args, "-tune:v"));
    assert!(bf > position(&args, "-b:v"));
    assert!(bf > position(&args, "-g:v"));
    // Before the audio options and the output URL.
    assert!(bf < position(&args, "-c:a"));
    assert!(args.last().unwrap().starts_with("unix:"));
    assert_eq!(args.iter().filter(|a| *a == "-i").count(), 1);
}

#[test]
fn a_parameter_list_is_merged_into_gammitys_own() {
    // Golden: one `-x264-params:v`, gammity's keys first and kept, the operator's appended.
    let args = args_of(
        json!({ "renditions": [
            { "id": "a", "video": { "codec": "h264", "rc": "cbr", "bitrate_kbps": 1000,
                "interlace": "tff", "extra_args": ["-x264-params", "ref=3:me=umh"] } }
        ]}),
        &progressive(),
    );
    assert_eq!(
        values(&args, "-x264-params:v"),
        ["open-gop=0:nal-hrd=cbr:tff=1:pic-struct=1:ref=3:me=umh"]
    );
    // The keyframe options gammity owns stay as gammity set them.
    assert_eq!(values(&args, "-sc_threshold:v"), ["0"]);
    assert_eq!(values(&args, "-forced-idr:v"), ["1"]);

    // libx265: an operator key gammity also sets (from `refs`) replaces gammity's value.
    let args = args_of(
        json!({ "renditions": [
            { "id": "a", "video": { "codec": "hevc", "bitrate_kbps": 1000, "refs": 2,
                "extra_args": ["-x265-params", "ref=4:sao=0"] } }
        ]}),
        &progressive(),
    );
    assert_eq!(
        values(&args, "-x265-params:v"),
        ["open-gop=0:scenecut=0:ref=4:sao=0"]
    );

    // MPEG-2 flags are merged too: ffmpeg would keep only the last `-flags`.
    let args = args_of(
        json!({ "renditions": [
            { "id": "a", "video": { "codec": "mpeg2", "bitrate_kbps": 4000,
                "extra_args": ["-flags", "+low_delay"] } }
        ]}),
        &progressive(),
    );
    assert_eq!(values(&args, "-flags:v"), ["+cgop+low_delay"]);
}

#[test]
fn an_option_the_encoder_lacks_is_left_out_with_a_note() {
    // `-rc vbr` is an NVENC option; on the CPU encoder it is dropped and the status says so.
    let built = build_with(
        &json!({ "renditions": [
            { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000,
                "extra_args": ["-preset", "p4", "-rc", "vbr", "-bf", "0"] } }
        ]}),
        &progressive(),
        |_| {},
    )
    .unwrap();
    assert!(!built.args.iter().any(|a| a == "-rc:v"));
    assert_eq!(values(&built.args, "-bf:v"), ["0"]);
    // gammity's own preset stays: `p4` is not a libx264 preset.
    assert_eq!(values(&built.args, "-preset:v"), ["veryfast"]);
    let notes = &built.renditions[0].notes;
    for option in ["-preset", "-rc"] {
        assert!(
            notes.contains(&BuildNote::ExtraArgSkipped {
                option: option.to_owned(),
                encoder: "libx264",
            }),
            "{option}: {notes:?}"
        );
    }
}

#[test]
fn encoder_option_parameter_lists_are_merged_and_program_options_never_reach_ffmpeg() {
    let args = args_of(
        json!({ "renditions": [
            { "id": "a", "video": { "codec": "h264", "rc": "cbr", "bitrate_kbps": 1000,
                "encoder_options": { "x264-params": "ref=3", "tune": "film" },
                "extra_args": ["-x264-params", "me=umh"] } }
        ]}),
        &progressive(),
    );
    assert_eq!(
        values(&args, "-x264-params:v"),
        ["open-gop=0:nal-hrd=cbr:ref=3:me=umh"]
    );
    assert_eq!(values(&args, "-tune:v"), ["film"]);
    for (key, value) in [
        ("vstats", "evil.ts"),
        ("copyts", "1"),
        ("fflags", "+genpts"),
    ] {
        let err = build_with(
            &json!({ "renditions": [
                { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000,
                    "encoder_options": { key: value } } }
            ]}),
            &progressive(),
            |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, BuildError::EncoderOption { .. }),
            "{key}: {err:?}"
        );
    }
}

#[test]
fn an_unvalidated_list_never_reaches_ffmpeg() {
    // The builder reads the list with the allow-list again (the validator refuses it first).
    for list in [
        json!(["-vstats", "no-signal.png"]),
        json!(["-bf"]),
        json!(["-nocopyts"]),
        json!(["-x264-params", "keyint=50"]),
    ] {
        let err = build_with(
            &json!({ "renditions": [
                { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000, "extra_args": list } }
            ]}),
            &progressive(),
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, BuildError::ExtraArgs { .. }), "{err:?}");
    }
}

#[test]
fn audio_extra_args_are_scoped_to_their_output_stream() {
    // Tracks known: `-aac_coder:a:0`, after gammity's bitrate and sample rate.
    let args = args_of(
        with_audio(json!({ "audio_tracks": [{ "index": 1, "audio": {
            "codec": "aac", "extra_args": ["-aac_coder", "twoloop", "-profile", "aac_low"]
        } }]})),
        &multi(),
    );
    let coder = position(&args, "-aac_coder:a:0");
    assert_eq!(args[coder + 1], "twoloop");
    assert!(coder > position(&args, "-b:a:0"));
    assert!(coder > position(&args, "-ar:a:0"));
    assert_eq!(values(&args, "-profile:a:0"), ["aac_low"]);
    // The video stream gets none of them.
    assert!(
        !args
            .iter()
            .any(|a| a == "-aac_coder:v" || a == "-aac_coder")
    );

    // Tracks unknown: every audio stream of the output (`:a`).
    let args = args_of(
        with_audio(json!({ "audio": { "codec": "aac", "extra_args": ["-aac_coder", "fast"] } })),
        &progressive(),
    );
    assert_eq!(values(&args, "-aac_coder:a"), ["fast"]);
    // Golden: the whole audio part of the wildcard map.
    let at = position(&args, "0:a?");
    let end = position(&args, "-aac_coder:a") + 2;
    assert_eq!(
        args[at..end],
        [
            "0:a?",
            "-c:a",
            "aac",
            "-ar:a",
            "48000",
            "-aac_coder:a",
            "fast"
        ]
    );
}

#[test]
fn a_rendition_that_changes_the_audio_codec_drops_the_inherited_extra_args() {
    let args = args_of(
        json!({
            "audio": { "codec": "aac", "extra_args": ["-aac_coder", "fast"] },
            "audio_tracks": [{ "index": 1 }],
            "renditions": [
                { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000 },
                  "audio": { "codec": "opus" } }
            ]
        }),
        &multi(),
    );
    assert_eq!(values(&args, "-c:a:0"), ["libopus"]);
    assert!(
        !args.iter().any(|a| a.starts_with("-aac_coder")),
        "{args:?}"
    );
}

#[test]
fn a_rendition_audio_overrides_the_default_extra_args_as_a_list() {
    let args = args_of(
        json!({
            "audio": { "codec": "aac", "extra_args": ["-aac_coder", "fast"] },
            "audio_tracks": [{ "index": 1 }],
            "renditions": [
                { "id": "a", "video": { "codec": "h264", "bitrate_kbps": 1000 },
                  "audio": { "extra_args": ["-aac_coder", "twoloop"] } }
            ]
        }),
        &multi(),
    );
    assert_eq!(values(&args, "-aac_coder:a:0"), ["twoloop"]);
}

#[test]
fn copy_video_with_transcoded_audio_maps_the_video_untouched() {
    let args = args_of(
        json!({
            "audio": { "codec": "aac", "bitrate_kbps": 96 },
            "renditions": [{ "id": "a", "video": "copy" }]
        }),
        &progressive(),
    );
    let map = position(&args, "0:v:0");
    assert_eq!(args[map - 1], "-map");
    assert_eq!(&args[map + 1..map + 3], ["-c:v", "copy"]);
    // No video graph, no video encoder options.
    assert!(!args.iter().any(|a| a == "-filter_complex"));
    assert!(!args.iter().any(|a| a == "-b:v" || a == "-preset:v"));
    assert_eq!(values(&args, "-c:a"), ["aac"]);
    assert_eq!(values(&args, "-b:a"), ["96k"]);
}

#[test]
fn transcoded_video_with_copied_audio_copies_every_audio_track() {
    let args = args_of(
        with_audio(json!({ "audio": { "codec": "copy" } })),
        &progressive(),
    );
    assert_eq!(values(&args, "-c:a"), ["copy"]);
    assert_eq!(values(&args, "-c:v"), ["libx264"]);
    // A copy has no encoder options, and the operator's extra arguments have no encoder either.
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("-b:a") || a.starts_with("-ar"))
    );

    let args = args_of(
        with_audio(json!({ "audio": { "codec": "copy", "extra_args": ["-aac_coder", "fast"] } })),
        &progressive(),
    );
    assert!(!args.iter().any(|a| a.starts_with("-aac_coder")));

    // Per track, with the tracks known: one copied, one transcoded.
    let args = args_of(
        with_audio(json!({ "audio_tracks": [
            { "index": 0, "audio": { "codec": "copy" } },
            { "index": 1, "audio": { "codec": "aac", "bitrate_kbps": 64 } },
        ]})),
        &multi(),
    );
    assert_eq!(values(&args, "-c:a:0"), ["copy"]);
    assert_eq!(values(&args, "-c:a:1"), ["aac"]);
}

#[test]
fn an_audio_track_select_uses_the_first_alternative_that_matches() {
    let facts = multi(); // 257 eng, 258 deu
    let maps = |select: &str| {
        values(
            &args_of(
                with_audio(json!({ "audio_tracks": [
                    { "select": select, "audio": { "codec": "copy" } }
                ] })),
                &facts,
            ),
            "-map",
        )
    };
    // No French track: the German one (`ger` equals `deu`) is used, not the fallback after it.
    let m = maps("audio:fra | audio:ger | audio#0");
    assert!(m.iter().any(|v| v.contains("258")), "{m:?}");
    assert!(!m.iter().any(|v| v.contains("257")), "{m:?}");
    // The preferred alternative wins when the source has it.
    let m = maps("audio:eng | audio:deu");
    assert!(m.iter().any(|v| v.contains("257")), "{m:?}");
    assert!(!m.iter().any(|v| v.contains("258")), "{m:?}");
    // A PID and a position work as alternatives too.
    let m = maps("999 | audio#1");
    assert!(m.iter().any(|v| v.contains("258")), "{m:?}");
    // Nothing matches: the entry is an error naming the selector.
    match build_with(
        &with_audio(json!({ "audio_tracks": [{ "select": "audio:fra | audio:spa" }] })),
        &facts,
        |_| {},
    )
    .unwrap_err()
    {
        BuildError::AudioTrackNotFound { entry: 0, selector } => {
            assert_eq!(selector, "select audio:fra | audio:spa");
        }
        other => panic!("{other:?}"),
    }
}
