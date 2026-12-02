//! The golden matrix of the command builder: software video (task 13.2), audio, track
//! mapping, ancillary tracks and identity (task 13.3).
//!
//! Shared by `tests/command_goldens.rs` (argument vectors against `tests/goldens/command.golden`)
//! and `examples/command_matrix.rs` (writes the cases for `scripts/transcode-golden-e2e.sh`,
//! which runs every one of them through a real ffmpeg on the Linux VM and checks the result
//! with ffprobe).

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

use gammity_config::{model::Config, parse_value};
use gammity_transcode::probe::{
    Av1TsMux, Av1TsStatus, Capabilities, CodecEntry, CodecKind, FfmpegInfo,
};
use gammity_transcode::{
    BuildRequest, FieldOrder, OutputTarget, Pipeline, ResolvedTranscoder, SourceAudio, SourceFacts,
    SourceSubtitle, SourceTracks, SubtitleKind, resolve,
};
use serde_json::{Value, json};

/// Which generated test stream a case reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Src {
    /// 1280x720, 25 fps, progressive, square pixels.
    Progressive,
    /// 720x576, 25 frames (50 fields) per second, top field first, SAR 64:45.
    Interlaced,
    /// 640x360, 25 fps, progressive, with a known service and tracks: video PID 256, AC-3 5.1
    /// `eng` on 257, MP2 stereo `deu` on 258, teletext on 259, DVB subtitles on 260, SCTE-35
    /// on 261; program 77, service `Source News` by `SrcProv`.
    Multi,
    /// Like `Multi` but one stereo AAC track at -35 LUFS on PID 257 and no ancillary tracks.
    Quiet,
    /// Like `Quiet` at -12 LUFS.
    Loud,
}

impl Src {
    pub fn name(self) -> &'static str {
        match self {
            Self::Progressive => "p",
            Self::Interlaced => "i",
            Self::Multi => "m",
            Self::Quiet => "q",
            Self::Loud => "l",
        }
    }

    pub fn facts(self, order: Option<FieldOrder>) -> SourceFacts {
        let fps = Some(gammity_config::model::Fps { num: 25, den: 1 });
        match self {
            Self::Progressive => SourceFacts {
                width: Some(1280),
                height: Some(720),
                fps,
                sar: Some((1, 1)),
                field_order: order.unwrap_or(FieldOrder::Progressive),
                ..SourceFacts::default()
            },
            Self::Interlaced => SourceFacts {
                width: Some(720),
                height: Some(576),
                fps,
                sar: Some((64, 45)),
                field_order: order.unwrap_or(FieldOrder::Tff),
                ..SourceFacts::default()
            },
            Self::Multi => SourceFacts {
                width: Some(640),
                height: Some(360),
                fps,
                sar: Some((1, 1)),
                field_order: order.unwrap_or(FieldOrder::Progressive),
                video_codec: None,
                pnr: Some(77),
                service_name: Some("Source News".into()),
                service_provider: Some("SrcProv".into()),
                tracks: Some(SourceTracks {
                    video_pid: Some(256),
                    audio: vec![
                        SourceAudio {
                            pid: 257,
                            language: Some("eng".into()),
                            channels: Some(6),
                        },
                        SourceAudio {
                            pid: 258,
                            language: Some("deu".into()),
                            channels: Some(2),
                        },
                    ],
                    subtitles: vec![
                        SourceSubtitle {
                            pid: 259,
                            kind: SubtitleKind::Teletext,
                        },
                        SourceSubtitle {
                            pid: 260,
                            kind: SubtitleKind::Dvb,
                        },
                    ],
                    data: vec![261],
                    scte35: Vec::new(),
                }),
                ..SourceFacts::default()
            },
            Self::Quiet | Self::Loud => SourceFacts {
                width: Some(640),
                height: Some(360),
                fps,
                sar: Some((1, 1)),
                field_order: FieldOrder::Progressive,
                video_codec: None,
                pnr: Some(77),
                service_name: Some("Source News".into()),
                service_provider: Some("SrcProv".into()),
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
                ..SourceFacts::default()
            },
        }
    }
}

/// What the e2e script expects ffprobe to say about one rendition.
#[derive(Debug, Clone, Default)]
pub struct Expect {
    pub id: &'static str,
    /// `None` for a copied video.
    pub codec: Option<&'static str>,
    pub width: u32,
    pub height: u32,
    /// `N:D`.
    pub sar: &'static str,
    /// `r_frame_rate`, for example `25/1`.
    pub fps: &'static str,
    /// `progressive`, `tt` or `bb`.
    pub field_order: &'static str,
    pub pix_fmt: &'static str,
    pub profile: Option<&'static str>,
    pub level: Option<u32>,
    /// Exact distance between keyframes in frames (after the first one).
    pub gop: Option<u32>,
    /// Upper bound of the distance, for frame rates the grid does not divide.
    pub gop_max: Option<u32>,
    /// Constant bitrate to check within 10 per cent.
    pub cbr_kbps: Option<u32>,
    /// The video is copied: its keyframes are the source's.
    pub copy: bool,
    /// The audio streams in output order; empty: only "there is audio" is checked.
    pub audio: Vec<AudioExpect>,
    /// Subtitle and data streams that must be there: `(pid, codec_name)`.
    pub others: Vec<(u16, &'static str)>,
    /// Streams that must not be there: PIDs.
    pub absent: Vec<u16>,
    /// PID of the video stream.
    pub video_pid: Option<u16>,
    /// Program number, service name and provider.
    pub service: Option<(u16, &'static str, &'static str)>,
    /// PIDs of G.711 audio: ffmpeg muxes it as private data (`bin_data`), so there is no audio
    /// stream to find; these are checked instead.
    pub private_audio: Vec<u16>,
}

/// What ffprobe should say about one audio stream.
#[derive(Debug, Clone, Default)]
pub struct AudioExpect {
    pub codec: &'static str,
    pub channels: Option<u32>,
    pub sample_rate: Option<u32>,
    pub language: Option<&'static str>,
    pub pid: Option<u16>,
    /// Integrated loudness in LUFS to reach within 1.5 LU.
    pub lufs: Option<f64>,
}

/// One golden case.
pub struct Case {
    pub name: &'static str,
    pub src: Src,
    pub order: Option<FieldOrder>,
    /// The transcoder fields (`id` and `source` are added).
    pub transcoder: Value,
    pub expect: Vec<Expect>,
}

pub fn capabilities() -> Capabilities {
    let video = |name: &str| CodecEntry {
        name: name.to_owned(),
        kind: CodecKind::Video,
        description: String::new(),
    };
    let audio = |name: &str| CodecEntry {
        name: name.to_owned(),
        kind: CodecKind::Audio,
        description: String::new(),
    };
    Capabilities {
        probed_at_ms: 0,
        took_ms: 0,
        ffmpeg: FfmpegInfo {
            path: Some("ffmpeg".into()),
            version: Some("8.0.1".into()),
            error: None,
        },
        encoders: ["libx264", "libx265", "mpeg2video", "libsvtav1"]
            .map(video)
            .into_iter()
            .chain(
                [
                    "aac",
                    "mp2",
                    "ac3",
                    "eac3",
                    "libopus",
                    "pcm_alaw",
                    "pcm_mulaw",
                ]
                .map(audio),
            )
            .collect(),
        decoders: Vec::new(),
        filters: [
            "bwdif",
            "yadif",
            "scale",
            "pad",
            "crop",
            "fps",
            "setsar",
            "aformat",
            "volume",
            "loudnorm",
            "channelsplit",
            "channelmap",
            "asplit",
        ]
        .map(String::from)
        .to_vec(),
        hwaccels: Vec::new(),
        options: Default::default(),
        devices: Vec::new(),
        tests: Vec::new(),
        device_tests: Vec::new(),
        av1_ts: Av1TsMux {
            status: Av1TsStatus::Supported,
            encoder: None,
            detail: None,
        },
    }
}

/// Resolves a transcoder given as JSON (the fields of `transcoders[]` except `id`/`source`).
pub fn resolved(fields: &Value) -> ResolvedTranscoder {
    let mut transcoder = json!({ "id": "tc", "source": "src" });
    transcoder
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let config: Config = parse_value(&json!({
        "version": 1,
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": [transcoder]
    }))
    .unwrap();
    resolve(&config, &config.transcoders[0]).unwrap()
}

/// One output target per rendition, as the e2e script and the goldens use them.
pub fn targets(t: &ResolvedTranscoder) -> Vec<OutputTarget> {
    t.renditions
        .iter()
        .map(|r| OutputTarget {
            rendition: r.id.clone(),
            path: format!("/run/gammity/transcode/{}/{}.sock", t.id, r.id),
            service_name: None,
            service_provider: None,
        })
        .collect()
}

/// Builds the command of a case.
pub fn build_case(
    case: &Case,
) -> Result<gammity_transcode::FfmpegCommand, gammity_transcode::BuildError> {
    let t = resolved(&case.transcoder);
    let caps = capabilities();
    let facts = case.src.facts(case.order);
    let outputs = targets(&t);
    gammity_transcode::build(&BuildRequest {
        transcoder: &t,
        capabilities: &caps,
        source: &facts,
        outputs: &outputs,
        pipeline: Pipeline::Software,
    })
}

fn x(id: &'static str) -> Expect {
    Expect {
        id,
        codec: None,
        sar: "1:1",
        fps: "25/1",
        field_order: "progressive",
        pix_fmt: "yuv420p",
        ..Expect::default()
    }
}

fn h264(id: &'static str, w: u32, h: u32) -> Expect {
    Expect {
        codec: Some("h264"),
        width: w,
        height: h,
        ..x(id)
    }
}

fn hevc(id: &'static str, w: u32, h: u32) -> Expect {
    Expect {
        codec: Some("hevc"),
        width: w,
        height: h,
        ..x(id)
    }
}

fn mpeg2(id: &'static str, w: u32, h: u32) -> Expect {
    Expect {
        codec: Some("mpeg2video"),
        width: w,
        height: h,
        ..x(id)
    }
}

fn av1(id: &'static str, w: u32, h: u32) -> Expect {
    Expect {
        codec: Some("av1"),
        width: w,
        height: h,
        ..x(id)
    }
}

fn one(id: &str, video: Value) -> Value {
    json!([{ "id": id, "video": video }])
}

pub fn cases() -> Vec<Case> {
    use Src::{Interlaced as I, Progressive as P};
    let mut cases = vec![
        // ---- H.264, progressive source ----
        Case {
            name: "h264_scale_vbr_1",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "h264", "width": 640, "height": 360, "resize": "scale",
                "bitrate_kbps": 1500, "max_bitrate_kbps": 2000, "profile": "main",
                "level": "3.1", "preset": "veryfast", "b_frames": 2, "refs": 3
            })) }),
            expect: vec![Expect {
                profile: Some("Main"),
                level: Some(31),
                gop: Some(50),
                ..h264("a", 640, 360)
            }],
        },
        Case {
            name: "h264_fit_cbr_1",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "h264", "width": 800, "height": 600, "resize": "fit",
                "background": "#112233", "rc": "cbr", "bitrate_kbps": 1200,
                "profile": "high", "level": "4.0"
            })) }),
            expect: vec![Expect {
                profile: Some("High"),
                level: Some(40),
                gop: Some(50),
                cbr_kbps: Some(1200),
                ..h264("a", 800, 600)
            }],
        },
        Case {
            name: "h264_crop_crf_1",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "h264", "width": 480, "height": 480, "resize": "crop",
                "rc": "crf", "crf": 28
            })) }),
            expect: vec![Expect {
                gop: Some(50),
                ..h264("a", 480, 480)
            }],
        },
        Case {
            name: "h264_ladder_4",
            src: P,
            order: None,
            transcoder: json!({ "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 3000 } },
                { "id": "sd", "video": { "codec": "h264", "width": 854, "height": 480, "rc": "cbr", "bitrate_kbps": 1500, "fps": 25 } },
                { "id": "ld", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 800, "max_bitrate_kbps": 1000, "fps": "25/2" } },
                { "id": "xs", "video": { "codec": "h264", "width": 426, "height": 240, "rc": "crf", "crf": 30 } }
            ] }),
            expect: vec![
                Expect {
                    gop: Some(50),
                    cbr_kbps: Some(3000),
                    ..h264("hd", 1280, 720)
                },
                Expect {
                    gop: Some(50),
                    cbr_kbps: Some(1500),
                    ..h264("sd", 854, 480)
                },
                Expect {
                    fps: "25/2",
                    gop: Some(25),
                    ..h264("ld", 640, 360)
                },
                Expect {
                    gop: Some(50),
                    ..h264("xs", 426, 240)
                },
            ],
        },
        Case {
            name: "h264_10bit_vbr",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 3000,
                "max_bitrate_kbps": 4000, "profile": "high10", "pix_fmt": "yuv420p10le"
            })) }),
            expect: vec![Expect {
                pix_fmt: "yuv420p10le",
                profile: Some("High 10"),
                gop: Some(50),
                ..h264("a", 1280, 720)
            }],
        },
        Case {
            name: "h264_gop_frames",
            src: P,
            order: None,
            transcoder: json!({ "gop_frames": 25, "renditions": one("a", json!({
                "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1000
            })) }),
            expect: vec![Expect {
                gop: Some(25),
                ..h264("a", 640, 360)
            }],
        },
        Case {
            name: "h264_gop_seconds_1",
            src: P,
            order: None,
            transcoder: json!({ "gop_s": 1.0, "renditions": one("a", json!({
                "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1000
            })) }),
            expect: vec![Expect {
                gop: Some(25),
                ..h264("a", 640, 360)
            }],
        },
        Case {
            name: "h264_open_gop",
            src: P,
            order: None,
            transcoder: json!({ "open_gop": true, "renditions": one("a", json!({
                "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1000, "b_frames": 3
            })) }),
            expect: vec![Expect {
                gop: Some(50),
                ..h264("a", 640, 360)
            }],
        },
        Case {
            name: "h264_encoder_options",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1000,
                "encoder_options": { "tune": "zerolatency", "aq-mode": "2" }
            })) }),
            expect: vec![Expect {
                gop: Some(50),
                ..h264("a", 640, 360)
            }],
        },
        Case {
            name: "h264_copy_and_encode",
            src: P,
            order: None,
            transcoder: json!({ "renditions": [
                { "id": "orig", "video": "copy" },
                { "id": "ld", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 800 } }
            ] }),
            expect: vec![
                Expect {
                    codec: Some("h264"),
                    width: 1280,
                    height: 720,
                    pix_fmt: "yuv420p",
                    copy: true,
                    ..x("orig")
                },
                Expect {
                    gop: Some(50),
                    ..h264("ld", 640, 360)
                },
            ],
        },
        Case {
            name: "h264_fps_ntsc",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1000,
                "fps": "30000/1001"
            })) }),
            expect: vec![Expect {
                fps: "30000/1001",
                gop_max: Some(60),
                ..h264("a", 640, 360)
            }],
        },
        Case {
            name: "h264_one_dimension",
            src: P,
            order: None,
            transcoder: json!({ "renditions": [
                { "id": "w", "video": { "codec": "h264", "width": 960, "bitrate_kbps": 1500 } },
                { "id": "h", "video": { "codec": "h264", "height": 270, "bitrate_kbps": 600 } }
            ] }),
            expect: vec![
                Expect {
                    gop: Some(50),
                    ..h264("w", 960, 540)
                },
                Expect {
                    gop: Some(50),
                    ..h264("h", 480, 270)
                },
            ],
        },
        Case {
            name: "h264_crop_input",
            src: P,
            order: None,
            transcoder: json!({ "crop": { "x": 0, "y": 90, "width": 1280, "height": 540 }, "renditions": one("a", json!({
                "codec": "h264", "width": 640, "bitrate_kbps": 1000
            })) }),
            expect: vec![Expect {
                gop: Some(50),
                ..h264("a", 640, 270)
            }],
        },
        // ---- HEVC ----
        Case {
            name: "hevc_scale_cbr",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "hevc", "width": 960, "height": 540, "resize": "scale",
                "rc": "cbr", "bitrate_kbps": 1500, "profile": "main", "level": "4.0"
            })) }),
            expect: vec![Expect {
                profile: Some("Main"),
                level: Some(120),
                gop: Some(50),
                cbr_kbps: Some(1500),
                ..hevc("a", 960, 540)
            }],
        },
        Case {
            name: "hevc_fit_vbr_10bit",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "hevc", "width": 1024, "height": 768, "resize": "fit",
                "bitrate_kbps": 2500, "max_bitrate_kbps": 3500, "profile": "main10",
                "pix_fmt": "yuv420p10le"
            })) }),
            expect: vec![Expect {
                pix_fmt: "yuv420p10le",
                profile: Some("Main 10"),
                gop: Some(50),
                ..hevc("a", 1024, 768)
            }],
        },
        Case {
            name: "hevc_ladder_3",
            src: P,
            order: None,
            transcoder: json!({ "renditions": [
                { "id": "hd", "video": { "codec": "hevc", "width": 1280, "height": 720, "rc": "crf", "crf": 28 } },
                { "id": "sd", "video": { "codec": "hevc", "width": 854, "height": 480, "rc": "cbr", "bitrate_kbps": 1200 } },
                { "id": "ld", "video": { "codec": "hevc", "width": 426, "height": 240, "bitrate_kbps": 400, "max_bitrate_kbps": 600, "resize": "crop" } }
            ] }),
            expect: vec![
                Expect {
                    gop: Some(50),
                    ..hevc("hd", 1280, 720)
                },
                Expect {
                    gop: Some(50),
                    cbr_kbps: Some(1200),
                    ..hevc("sd", 854, 480)
                },
                Expect {
                    gop: Some(50),
                    ..hevc("ld", 426, 240)
                },
            ],
        },
        // ---- MPEG-2 ----
        Case {
            name: "mpeg2_fit_cbr",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "mpeg2", "width": 720, "height": 576, "resize": "fit",
                "rc": "cbr", "bitrate_kbps": 4000, "profile": "main", "level": "main"
            })) }),
            expect: vec![Expect {
                profile: Some("Main"),
                level: Some(8),
                gop: Some(50),
                cbr_kbps: Some(4000),
                ..mpeg2("a", 720, 576)
            }],
        },
        Case {
            name: "mpeg2_ladder_2",
            src: P,
            order: None,
            transcoder: json!({ "renditions": [
                { "id": "hd", "video": { "codec": "mpeg2", "width": 1280, "height": 720, "bitrate_kbps": 6000, "max_bitrate_kbps": 8000, "b_frames": 2 } },
                { "id": "sd", "video": { "codec": "mpeg2", "width": 640, "height": 360, "rc": "cbr", "bitrate_kbps": 2000, "resize": "crop" } }
            ] }),
            expect: vec![
                Expect {
                    gop: Some(50),
                    ..mpeg2("hd", 1280, 720)
                },
                Expect {
                    gop: Some(50),
                    cbr_kbps: Some(2000),
                    ..mpeg2("sd", 640, 360)
                },
            ],
        },
        // ---- AV1 (SVT-AV1) ----
        Case {
            name: "av1_scale_vbr",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "av1", "width": 640, "height": 360, "resize": "scale",
                "bitrate_kbps": 800, "preset": "10"
            })) }),
            expect: vec![Expect {
                gop: Some(50),
                ..av1("a", 640, 360)
            }],
        },
        Case {
            name: "av1_crf_10bit",
            src: P,
            order: None,
            transcoder: json!({ "renditions": one("a", json!({
                "codec": "av1", "width": 640, "height": 360, "rc": "crf", "crf": 35,
                "pix_fmt": "yuv420p10le", "preset": "12"
            })) }),
            expect: vec![Expect {
                pix_fmt: "yuv420p10le",
                gop: Some(50),
                ..av1("a", 640, 360)
            }],
        },
        Case {
            name: "av1_ladder_2",
            src: P,
            order: None,
            transcoder: json!({ "renditions": [
                { "id": "sd", "video": { "codec": "av1", "width": 854, "height": 480, "rc": "cbr", "bitrate_kbps": 1000 } },
                { "id": "ld", "video": { "codec": "av1", "width": 426, "height": 240, "bitrate_kbps": 300, "max_bitrate_kbps": 400, "resize": "fit" } }
            ] }),
            expect: vec![
                Expect {
                    gop: Some(50),
                    cbr_kbps: Some(1000),
                    ..av1("sd", 854, 480)
                },
                Expect {
                    gop: Some(50),
                    ..av1("ld", 426, 240)
                },
            ],
        },
    ];

    // ---- Interlaced source: deinterlacing, anamorphic sources, interlaced output ----
    let deint = |mode: &'static str, rate: &'static str| json!({ "deinterlace": mode, "deinterlace_rate": rate });
    let with = |base: Value, renditions: Value| {
        let mut base = base;
        base.as_object_mut()
            .unwrap()
            .insert("renditions".into(), renditions);
        base
    };
    cases.extend([
        Case {
            name: "i_h264_deint_on_frame_square",
            src: I,
            order: None,
            transcoder: with(deint("on", "frame"), one("a", json!({
                "codec": "h264", "width": 1024, "height": 576, "bitrate_kbps": 1500
            }))),
            expect: vec![Expect { gop: Some(50), ..h264("a", 1024, 576) }],
        },
        Case {
            name: "i_h264_deint_on_field_fit",
            src: I,
            order: None,
            transcoder: with(deint("on", "field"), one("a", json!({
                "codec": "h264", "width": 1280, "height": 720, "resize": "fit", "bitrate_kbps": 3000
            }))),
            expect: vec![Expect { fps: "50/1", gop: Some(100), ..h264("a", 1280, 720) }],
        },
        Case {
            name: "i_h264_deint_adaptive_crop",
            src: I,
            order: None,
            transcoder: with(deint("adaptive", "frame"), one("a", json!({
                "codec": "h264", "width": 854, "height": 480, "resize": "crop", "bitrate_kbps": 1200
            }))),
            expect: vec![Expect { gop: Some(50), ..h264("a", 854, 480) }],
        },
        Case {
            name: "i_h264_deint_auto_tff",
            src: I,
            order: Some(FieldOrder::Tff),
            transcoder: with(deint("auto", "frame"), one("a", json!({
                "codec": "h264", "width": 1024, "height": 576, "bitrate_kbps": 1500
            }))),
            expect: vec![Expect { gop: Some(50), ..h264("a", 1024, 576) }],
        },
        Case {
            name: "i_h264_deint_auto_bff_field",
            src: I,
            order: Some(FieldOrder::Bff),
            transcoder: with(deint("auto", "field"), one("a", json!({
                "codec": "h264", "width": 1024, "height": 576, "bitrate_kbps": 1500
            }))),
            expect: vec![Expect { fps: "50/1", gop: Some(100), ..h264("a", 1024, 576) }],
        },
        Case {
            name: "i_h264_deint_auto_unknown",
            src: I,
            order: Some(FieldOrder::Unknown),
            transcoder: with(deint("auto", "frame"), one("a", json!({
                "codec": "h264", "width": 1024, "height": 576, "bitrate_kbps": 1500
            }))),
            expect: vec![Expect { gop: Some(50), ..h264("a", 1024, 576) }],
        },
        Case {
            name: "i_h264_dar_16_9",
            src: I,
            order: None,
            transcoder: with(deint("on", "frame"), one("a", json!({
                "codec": "h264", "width": 720, "height": 576, "dar": "16:9", "bitrate_kbps": 1500
            }))),
            expect: vec![Expect { sar: "64:45", gop: Some(50), ..h264("a", 720, 576) }],
        },
        Case {
            name: "i_h264_tff_out",
            src: I,
            order: None,
            transcoder: with(deint("off", "frame"), one("a", json!({
                "codec": "h264", "width": 720, "height": 576, "resize": "scale", "sar": "64:45",
                "interlace": "tff", "bitrate_kbps": 3000
            }))),
            expect: vec![Expect { sar: "64:45", field_order: "tt", gop: Some(50), ..h264("a", 720, 576) }],
        },
        Case {
            name: "i_h264_bff_out",
            src: I,
            order: None,
            transcoder: with(deint("off", "frame"), one("a", json!({
                "codec": "h264", "width": 720, "height": 576, "resize": "scale", "sar": "64:45",
                "interlace": "bff", "bitrate_kbps": 3000
            }))),
            expect: vec![Expect { sar: "64:45", field_order: "bb", gop: Some(50), ..h264("a", 720, 576) }],
        },
        Case {
            name: "i_h264_mbaff_out_cbr",
            src: I,
            order: None,
            transcoder: with(deint("off", "frame"), one("a", json!({
                "codec": "h264", "width": 720, "height": 576, "resize": "scale", "sar": "64:45",
                "interlace": "mbaff", "rc": "cbr", "bitrate_kbps": 3000
            }))),
            expect: vec![Expect { sar: "64:45", field_order: "tt", gop: Some(50), cbr_kbps: Some(3000), ..h264("a", 720, 576) }],
        },
        Case {
            name: "i_mpeg2_tff_out",
            src: I,
            order: None,
            transcoder: with(deint("off", "frame"), one("a", json!({
                "codec": "mpeg2", "width": 720, "height": 576, "dar": "16:9",
                "interlace": "tff", "rc": "cbr", "bitrate_kbps": 4000
            }))),
            expect: vec![Expect { sar: "64:45", field_order: "tt", gop: Some(50), cbr_kbps: Some(4000), ..mpeg2("a", 720, 576) }],
        },
        Case {
            name: "i_hevc_tff_out",
            src: I,
            order: None,
            transcoder: with(deint("off", "frame"), one("a", json!({
                "codec": "hevc", "width": 720, "height": 576, "resize": "scale", "sar": "64:45",
                "interlace": "tff", "bitrate_kbps": 2000
            }))),
            expect: vec![Expect { sar: "64:45", field_order: "any", gop: Some(50), ..hevc("a", 720, 576) }],
        },
    ]);
    cases.extend(audio_cases());
    cases
}

const SERVICE: Option<(u16, &str, &str)> = Some((77, "Source News", "SrcProv"));

fn aud(codec: &'static str, channels: u32, language: &'static str, pid: u16) -> AudioExpect {
    AudioExpect {
        codec,
        channels: Some(channels),
        sample_rate: Some(48000),
        language: Some(language),
        pid: Some(pid),
        lufs: None,
    }
}

/// The ancillary tracks of the `Multi` source, copied: teletext, DVB subtitles, SCTE-35. ffmpeg
/// writes the SCTE-35 track as private data (`bin_data`), so that is what ffprobe sees.
fn all_ancillary() -> Vec<(u16, &'static str)> {
    vec![
        (259, "dvb_teletext"),
        (260, "dvb_subtitle"),
        (261, "bin_data"),
    ]
}

/// Audio, track mapping, ancillary tracks and identity (task 13.3).
fn audio_cases() -> Vec<Case> {
    use Src::{Loud, Multi as M, Progressive as P, Quiet};
    let enc = || json!({ "codec": "h264", "bitrate_kbps": 1000 });
    let video = |id: &'static str| Expect {
        video_pid: Some(256),
        service: SERVICE,
        ..h264(id, 640, 360)
    };
    let no_ancillary = json!({ "subtitles": "drop", "data": "drop" });
    let with = |base: Value, extra: Value| {
        let mut base = base;
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        base
    };
    vec![
        Case {
            name: "audio_default_all_tracks",
            src: M,
            order: None,
            transcoder: json!({ "renditions": one("a", enc()) }),
            expect: vec![Expect {
                audio: vec![aud("aac", 6, "eng", 512), aud("aac", 2, "deu", 513)],
                others: all_ancillary(),
                ..video("a")
            }],
        },
        Case {
            name: "audio_ac3_copy_aac_opus",
            src: M,
            order: None,
            transcoder: json!({
                "audio_tracks": [
                    { "index": 0, "audio": { "codec": "aac", "layout": "stereo", "bitrate_kbps": 128 } },
                    { "index": 0, "audio": { "codec": "copy" } },
                    { "index": 1, "audio": { "codec": "opus", "bitrate_kbps": 64 } }
                ],
                "renditions": one("a", enc())
            }),
            expect: vec![Expect {
                audio: vec![
                    aud("aac", 2, "eng", 512),
                    AudioExpect {
                        sample_rate: None,
                        ..aud("ac3", 6, "eng", 257)
                    },
                    aud("opus", 2, "deu", 513),
                ],
                others: all_ancillary(),
                ..video("a")
            }],
        },
        Case {
            name: "audio_filters_volume_loudness",
            src: M,
            order: None,
            transcoder: with(
                json!({
                    "audio_tracks": [{ "index": 1, "audio": {
                        "codec": "aac", "layout": "stereo", "volume_db": 3.0,
                        "loudness": { "target_lufs": -23.0, "true_peak_db": -1.5, "range_lu": 9.0 }
                    } }],
                    "renditions": one("a", enc())
                }),
                no_ancillary.clone(),
            ),
            expect: vec![Expect {
                audio: vec![aud("aac", 2, "deu", 512)],
                absent: vec![259, 260, 261],
                ..video("a")
            }],
        },
        Case {
            name: "audio_split_channels",
            src: M,
            order: None,
            transcoder: with(
                json!({
                    "audio_tracks": [{ "index": 0, "audio": {
                        "codec": "aac", "bitrate_kbps": 64, "split_channels": true
                    } }],
                    "renditions": one("a", enc())
                }),
                no_ancillary.clone(),
            ),
            expect: vec![Expect {
                audio: (0..6).map(|i| aud("aac", 1, "eng", 512 + i)).collect(),
                absent: vec![259, 260, 261],
                ..video("a")
            }],
        },
        Case {
            name: "audio_ladder_shared_graph",
            src: M,
            order: None,
            transcoder: json!({
                "audio": { "codec": "aac", "loudness": {} },
                "audio_tracks": [{ "index": 1 }],
                "renditions": [
                    { "id": "hd", "video": { "codec": "h264", "bitrate_kbps": 1000 } },
                    { "id": "sd", "video": { "codec": "h264", "width": 320, "height": 180, "bitrate_kbps": 400 },
                      "audio": { "bitrate_kbps": 64 } }
                ]
            }),
            expect: vec![
                Expect {
                    audio: vec![aud("aac", 2, "deu", 512)],
                    others: all_ancillary(),
                    ..video("hd")
                },
                Expect {
                    audio: vec![aud("aac", 2, "deu", 512)],
                    // The bitmap subtitles are not copied into a rescaled picture.
                    others: vec![(259, "dvb_teletext"), (261, "bin_data")],
                    absent: vec![260],
                    ..Expect {
                        video_pid: Some(256),
                        service: SERVICE,
                        ..h264("sd", 320, 180)
                    }
                },
            ],
        },
        Case {
            name: "audio_select_language_and_pid",
            src: M,
            order: None,
            transcoder: with(
                json!({
                    "audio_tracks": [
                        { "language": "deu", "out_language": "ger",
                          "audio": { "codec": "mp2", "bitrate_kbps": 192 } },
                        { "pid": 257, "out_pid": 600,
                          "audio": { "codec": "eac3", "bitrate_kbps": 384 } }
                    ],
                    "renditions": one("a", enc())
                }),
                no_ancillary.clone(),
            ),
            expect: vec![Expect {
                audio: vec![aud("mp2", 2, "ger", 512), aud("eac3", 6, "eng", 600)],
                absent: vec![259, 260, 261],
                ..video("a")
            }],
        },
        Case {
            name: "audio_g711_alaw",
            src: M,
            order: None,
            transcoder: with(
                json!({
                    "audio_tracks": [{ "index": 1, "audio": { "codec": "alaw" } }],
                    "renditions": one("a", enc())
                }),
                no_ancillary,
            ),
            expect: vec![Expect {
                private_audio: vec![512],
                ..video("a")
            }],
        },
        Case {
            name: "audio_video_copy_keeps_pids",
            src: M,
            order: None,
            transcoder: json!({
                "audio_tracks": [{ "index": 1, "audio": { "codec": "aac" } }],
                "renditions": [{ "id": "a", "video": "copy" }]
            }),
            expect: vec![Expect {
                audio: vec![aud("aac", 2, "deu", 512)],
                others: all_ancillary(),
                copy: true,
                ..video("a")
            }],
        },
        Case {
            name: "audio_loudness_quiet_source",
            src: Quiet,
            order: None,
            transcoder: json!({
                "audio": { "codec": "aac", "loudness": { "target_lufs": -23.0 } },
                "renditions": one("a", enc())
            }),
            expect: vec![Expect {
                audio: vec![AudioExpect {
                    lufs: Some(-23.0),
                    ..aud("aac", 2, "eng", 512)
                }],
                ..video("a")
            }],
        },
        Case {
            name: "audio_loudness_loud_source",
            src: Loud,
            order: None,
            transcoder: json!({
                "audio": { "codec": "aac", "loudness": { "target_lufs": -23.0 } },
                "renditions": one("a", enc())
            }),
            expect: vec![Expect {
                audio: vec![AudioExpect {
                    lufs: Some(-23.0),
                    ..aud("aac", 2, "eng", 512)
                }],
                ..video("a")
            }],
        },
        Case {
            // The source tracks are not known: every track is mapped with wildcards and the
            // filters run per output stream.
            name: "audio_wildcard_filters",
            src: P,
            order: None,
            transcoder: json!({
                "audio": { "codec": "aac", "layout": "stereo", "volume_db": -3.0 },
                "renditions": one("a", json!({ "codec": "h264", "bitrate_kbps": 1000, "width": 640, "height": 360 }))
            }),
            expect: vec![Expect {
                audio: vec![AudioExpect {
                    codec: "aac",
                    channels: Some(2),
                    sample_rate: Some(48000),
                    ..AudioExpect::default()
                }],
                ..h264("a", 640, 360)
            }],
        },
    ]
}
