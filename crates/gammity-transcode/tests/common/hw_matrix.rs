//! The golden matrix of the hardware pipelines (task 13.5): every family x codec x
//! deinterlace x resize strategy x bit depth x ladder size, plus curated cases for the
//! fallbacks (software decoding, mixed ladders, missing filters, AMF).
//!
//! Nothing here runs on a GPU: the capabilities are those of a fake node with an NVIDIA card
//! (`nvidia:0`), an Intel iGPU (`/dev/dri/renderD128`) and an AMD card
//! (`/dev/dri/renderD129`) whose probe tests all passed. The argument vectors are checked
//! against the ffmpeg 8.0 option tables of the filters and encoders and are untested on real
//! hardware.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

use gammity_config::{model::Config, parse_value};
use gammity_transcode::probe::{
    Av1TsMux, Av1TsStatus, Capabilities, CodecEntry, CodecKind, ComponentOptions, DeviceTest,
    DeviceTestKind, EncodeTest, EncoderFamily, FfmpegInfo, GpuDevice, GpuVendor, OptionProbe,
};
use gammity_transcode::{
    BuildError, BuildRequest, FfmpegCommand, FieldOrder, OutputTarget, ResolvedTranscoder,
    Selection, SourceCodec, SourceFacts, resolve, select,
};
use serde_json::{Value, json};

pub const NVIDIA: &str = "nvidia:0";
pub const INTEL: &str = "/dev/dri/renderD128";
pub const AMD: &str = "/dev/dri/renderD129";

/// The device tests of one API on one device, all passing.
fn device_tests(device: &str, family: EncoderFamily, filters: &[&str]) -> Vec<DeviceTest> {
    let mut tests = Vec::new();
    for codec in ["h264", "hevc", "mpeg2"] {
        tests.push(DeviceTest {
            device: device.into(),
            family,
            kind: DeviceTestKind::Decode,
            name: codec.into(),
            ok: true,
            error: None,
            took_ms: 1,
        });
    }
    for f in filters {
        tests.push(DeviceTest {
            device: device.into(),
            family,
            kind: DeviceTestKind::Filter,
            name: (*f).into(),
            ok: true,
            error: None,
            took_ms: 1,
        });
    }
    tests
}

fn encode_test(device: &str, family: EncoderFamily, encoder: &str) -> EncodeTest {
    EncodeTest {
        device: device.into(),
        family,
        codec: encoder.split('_').next().unwrap_or("").into(),
        encoder: encoder.into(),
        ok: true,
        error: None,
        took_ms: 1,
    }
}

/// A node with three GPUs and an ffmpeg that has every filter and encoder the pipelines use.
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
    let hw_encoders = [
        "h264_nvenc",
        "hevc_nvenc",
        "h264_qsv",
        "hevc_qsv",
        "h264_vaapi",
        "hevc_vaapi",
        "h264_amf",
        "hevc_amf",
        "av1_nvenc",
        "av1_qsv",
        "av1_vaapi",
        "av1_amf",
    ];
    let mut tests = Vec::new();
    for e in ["h264_nvenc", "hevc_nvenc", "av1_nvenc"] {
        tests.push(encode_test(NVIDIA, EncoderFamily::Nvenc, e));
    }
    for e in ["h264_qsv", "hevc_qsv", "av1_qsv"] {
        tests.push(encode_test(INTEL, EncoderFamily::Qsv, e));
    }
    for e in ["h264_vaapi", "hevc_vaapi", "av1_vaapi"] {
        tests.push(encode_test(INTEL, EncoderFamily::Vaapi, e));
        tests.push(encode_test(AMD, EncoderFamily::Vaapi, e));
    }
    for e in ["h264_amf", "hevc_amf", "av1_amf"] {
        tests.push(encode_test(AMD, EncoderFamily::Amf, e));
    }
    let mut device_tests_all = device_tests(
        NVIDIA,
        EncoderFamily::Nvenc,
        &["scale_cuda", "bwdif_cuda", "yadif_cuda", "pad_cuda"],
    );
    device_tests_all.extend(device_tests(
        INTEL,
        EncoderFamily::Qsv,
        &["vpp_qsv", "hwmap"],
    ));
    device_tests_all.extend(device_tests(
        INTEL,
        EncoderFamily::Vaapi,
        &["scale_vaapi", "deinterlace_vaapi", "pad_vaapi"],
    ));
    device_tests_all.extend(device_tests(
        AMD,
        EncoderFamily::Vaapi,
        &["scale_vaapi", "deinterlace_vaapi", "pad_vaapi"],
    ));
    Capabilities {
        probed_at_ms: 0,
        took_ms: 0,
        ffmpeg: FfmpegInfo {
            path: Some("ffmpeg".into()),
            version: Some("8.0.1".into()),
            error: None,
        },
        encoders: ["libx264", "libx265", "mpeg2video", "libsvtav1"]
            .into_iter()
            .chain(hw_encoders)
            .map(video)
            .chain(["aac", "mp2", "ac3"].map(audio))
            .collect(),
        decoders: [
            "h264",
            "hevc",
            "mpeg2video",
            "h264_qsv",
            "hevc_qsv",
            "mpeg2_qsv",
        ]
        .map(video)
        .to_vec(),
        filters: [
            "bwdif",
            "yadif",
            "scale",
            "pad",
            "crop",
            "fps",
            "setsar",
            "aformat",
            "hwupload",
            "hwdownload",
            "hwmap",
            "scale_cuda",
            "bwdif_cuda",
            "yadif_cuda",
            "pad_cuda",
            "vpp_qsv",
            "scale_vaapi",
            "deinterlace_vaapi",
            "pad_vaapi",
        ]
        .map(String::from)
        .to_vec(),
        hwaccels: ["cuda", "qsv", "vaapi"].map(String::from).to_vec(),
        options: Default::default(),
        devices: vec![
            GpuDevice {
                id: NVIDIA.into(),
                vendor: GpuVendor::Nvidia,
                name: Some("NVIDIA L4".into()),
                index: Some(0),
                render_node: None,
                memory_mb: Some(23034),
                driver: Some("570.00".into()),
                source: "nvidia-smi".into(),
                note: None,
            },
            GpuDevice {
                id: INTEL.into(),
                vendor: GpuVendor::Intel,
                name: None,
                index: None,
                render_node: Some(INTEL.into()),
                memory_mb: None,
                driver: Some("i915".into()),
                source: "drm".into(),
                note: None,
            },
            GpuDevice {
                id: AMD.into(),
                vendor: GpuVendor::Amd,
                name: None,
                index: None,
                render_node: Some(AMD.into()),
                memory_mb: None,
                driver: Some("amdgpu".into()),
                source: "drm".into(),
                note: None,
            },
        ],
        tests,
        device_tests: device_tests_all,
        av1_ts: Av1TsMux {
            status: Av1TsStatus::Supported,
            encoder: None,
            detail: None,
        },
    }
}

/// The source of a case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Src {
    /// 1280x720, 25 fps, progressive, H.264.
    Progressive,
    /// 720x576, 25 frames per second, top field first, SAR 64:45, MPEG-2.
    Interlaced,
    /// Like `Progressive` but the codec is not known (software decoding).
    UnknownCodec,
}

impl Src {
    pub fn facts(self) -> SourceFacts {
        let fps = Some(gammity_config::model::Fps { num: 25, den: 1 });
        match self {
            Self::Progressive | Self::UnknownCodec => SourceFacts {
                width: Some(1280),
                height: Some(720),
                fps,
                sar: Some((1, 1)),
                field_order: FieldOrder::Progressive,
                video_codec: (self == Self::Progressive).then_some(SourceCodec::H264),
                ..SourceFacts::default()
            },
            Self::Interlaced => SourceFacts {
                width: Some(720),
                height: Some(576),
                fps,
                sar: Some((64, 45)),
                field_order: FieldOrder::Tff,
                video_codec: Some(SourceCodec::Mpeg2),
                ..SourceFacts::default()
            },
        }
    }
}

/// One case.
pub struct Case {
    pub name: String,
    pub src: Src,
    /// The transcoder fields (`id` and `source` are added).
    pub transcoder: Value,
    /// Changes to the capabilities (a missing filter, a failed test).
    pub caps: fn(&mut Capabilities),
}

fn same(_: &mut Capabilities) {}

/// The ffmpeg 4.4.2 of Ubuntu 22.04 (nv-codec-headers 11.1, the newest NVENC API that Kepler
/// GPUs on the legacy 470 driver accept), as `ffmpeg -h` of the jammy package lists it:
/// `scale_cuda` takes `w`, `h`, `interp_algo`, `passthrough`, `param` and
/// `force_original_aspect_ratio` and `force_divisible_by` but no `format`; `h264_nvenc` and
/// `hevc_nvenc` have no `cbr_padding`; there is no `bwdif_cuda`, no `pad_cuda` and no SVT-AV1.
pub fn ffmpeg44(c: &mut Capabilities) {
    c.ffmpeg.version = Some("4.4.2-0ubuntu0.22.04.1".into());
    c.filters.retain(|f| f != "bwdif_cuda" && f != "pad_cuda");
    c.device_tests
        .retain(|t| t.name != "bwdif_cuda" && t.name != "pad_cuda");
    c.encoders.retain(|e| e.name != "libsvtav1");
    let list = |name: &str, options: &[&str]| ComponentOptions {
        name: name.into(),
        options: options.iter().map(|o| (*o).to_owned()).collect(),
    };
    let nvenc = [
        "preset",
        "tune",
        "profile",
        "level",
        "rc",
        "rc-lookahead",
        "surfaces",
        "cbr",
        "2pass",
        "gpu",
        "delay",
        "no-scenecut",
        "forced-idr",
        "b_adapt",
        "spatial-aq",
        "temporal-aq",
        "zerolatency",
        "nonref_p",
        "strict_gop",
        "aq-strength",
        "cq",
        "aud",
        "bluray-compat",
        "init_qpP",
        "init_qpB",
        "init_qpI",
        "qp",
        "weighted_pred",
        "coder",
        "b_ref_mode",
        "a53cc",
        "dpb_size",
        "multipass",
        "ldkfs",
    ];
    c.options = OptionProbe {
        encoders: vec![list("h264_nvenc", &nvenc), list("hevc_nvenc", &nvenc)],
        filters: vec![list(
            "scale_cuda",
            &[
                "w",
                "h",
                "interp_algo",
                "passthrough",
                "param",
                "force_original_aspect_ratio",
                "force_divisible_by",
            ],
        )],
    };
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

/// Selects and builds a case.
pub fn build_case(case: &Case) -> (Selection, Result<FfmpegCommand, BuildError>) {
    let t = resolved(&case.transcoder);
    let mut caps = capabilities();
    (case.caps)(&mut caps);
    let facts = case.src.facts();
    let selection = select(&t, &caps, &facts).unwrap();
    let outputs = targets(&t);
    let command = gammity_transcode::build(&BuildRequest {
        transcoder: &t,
        capabilities: &caps,
        source: &facts,
        outputs: &outputs,
        pipeline: selection.pipeline.clone(),
    });
    (selection, command)
}

/// `hw` and `device` of a family.
fn family(name: &str) -> (&'static str, &'static str) {
    match name {
        "nvenc" => ("nvenc", "0"),
        "qsv" => ("qsv", INTEL),
        "vaapi" => ("vaapi", INTEL),
        _ => ("amf", AMD),
    }
}

/// A Pascal card (GTX 1080 Ti): `av1_nvenc` is in the build but its test fails, as NVENC
/// has no AV1 before Ada.
pub fn pascal(c: &mut Capabilities) {
    for t in c.tests.iter_mut().filter(|t| t.encoder == "av1_nvenc") {
        t.ok = false;
        t.error = Some("OpenEncodeSessionEx failed: unsupported device (2): (no details)".into());
    }
}

/// An ffmpeg without libsvtav1 (libaom-av1 is the software AV1 encoder).
pub fn aom_only(c: &mut Capabilities) {
    c.encoders.retain(|e| e.name != "libsvtav1");
    c.encoders.push(CodecEntry {
        name: "libaom-av1".into(),
        kind: CodecKind::Video,
        description: String::new(),
    });
}

/// The cartesian matrix: family x codec x deinterlace x resize x bit depth x ladder size.
pub fn matrix() -> Vec<Case> {
    let mut cases = Vec::new();
    for fam in ["nvenc", "qsv", "vaapi", "amf"] {
        let (hw, device) = family(fam);
        for codec in ["h264", "hevc", "av1"] {
            for deint in ["off", "frame", "field"] {
                for resize in ["scale", "fit", "crop"] {
                    let depths: &[u8] = if codec == "h264" { &[8] } else { &[8, 10] };
                    for &depth in depths {
                        for ladder in [1_usize, 3] {
                            let sizes: &[(u32, u32)] = if ladder == 1 {
                                &[(640, 360)]
                            } else {
                                &[(960, 540), (640, 360), (480, 270)]
                            };
                            let renditions: Vec<Value> = sizes
                                .iter()
                                .enumerate()
                                .map(|(i, (w, h))| {
                                    let mut v = json!({
                                        "codec": codec, "width": w, "height": h,
                                        "resize": resize,
                                        "background": "#102030",
                                    });
                                    match (1200_usize.checked_div(i), 1600_usize.checked_div(i)) {
                                        (Some(b), Some(max)) => {
                                            v["bitrate_kbps"] = json!(b);
                                            v["max_bitrate_kbps"] = json!(max);
                                        }
                                        _ => {
                                            v["rc"] = json!("cbr");
                                            v["bitrate_kbps"] = json!(2500);
                                        }
                                    }
                                    if depth == 10 {
                                        v["pix_fmt"] = json!("p010le");
                                    }
                                    json!({ "id": format!("r{i}"), "video": v })
                                })
                                .collect();
                            let mut t = json!({
                                "hw": hw, "device": device, "renditions": renditions,
                            });
                            let src = if deint == "off" {
                                t["deinterlace"] = json!("off");
                                Src::Progressive
                            } else {
                                t["deinterlace"] = json!("on");
                                t["deinterlace_rate"] = json!(deint);
                                Src::Interlaced
                            };
                            cases.push(Case {
                                name: format!(
                                    "{fam}_{codec}_deint-{deint}_{resize}_{depth}bit_x{ladder}"
                                ),
                                src,
                                transcoder: t,
                                caps: same,
                            });
                        }
                    }
                }
            }
        }
    }
    cases
}

fn one(id: &str, video: Value) -> Value {
    json!([{ "id": id, "video": video }])
}

/// Curated cases with the full argument vector in the golden file.
pub fn curated() -> Vec<Case> {
    let case = |name: &str, src: Src, transcoder: Value| Case {
        name: name.to_owned(),
        src,
        transcoder,
        caps: same,
    };
    let with = |name: &str, src: Src, transcoder: Value, caps: fn(&mut Capabilities)| Case {
        name: name.to_owned(),
        src,
        transcoder,
        caps,
    };
    vec![
        case(
            "nvenc_full_device_ladder",
            Src::Progressive,
            json!({ "hw": "nvenc", "device": "0", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000, "profile": "high", "level": "4.1", "preset": "slow", "b_frames": 2, "refs": 3 } },
                { "id": "sd", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1200, "max_bitrate_kbps": 1500, "fps": 25 } },
                { "id": "q", "video": { "codec": "hevc", "width": 960, "height": 540, "rc": "crf", "crf": 26, "max_bitrate_kbps": 3000 } }
            ] }),
        ),
        case(
            "nvenc_crop_and_deinterlace_field",
            Src::Interlaced,
            json!({ "hw": "nvenc", "crop": { "x": 16, "y": 8, "width": 688, "height": 560 },
                    "deinterlace": "on", "deinterlace_rate": "field",
                    "renditions": one("a", json!({ "codec": "h264", "width": 640, "height": 360, "rc": "cbr", "bitrate_kbps": 1500 })) }),
        ),
        case(
            "nvenc_interlaced_output",
            Src::Interlaced,
            json!({ "hw": "nvenc", "deinterlace": "off",
                    "renditions": one("a", json!({ "codec": "h264", "interlace": "tff", "rc": "cbr", "bitrate_kbps": 4000, "sar": "16:11" })) }),
        ),
        case(
            "nvenc_hevc10_fit_pads_on_the_cpu",
            Src::Progressive,
            json!({ "hw": "nvenc", "renditions": one("a", json!({ "codec": "hevc", "pix_fmt": "p010le", "width": 800, "height": 600, "resize": "fit", "bitrate_kbps": 3000 })) }),
        ),
        with(
            "nvenc_mixed_ladder_device_decode",
            Src::Progressive,
            json!({ "hw": "nvenc", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000 } },
                { "id": "m2", "video": { "codec": "mpeg2", "width": 720, "height": 576, "resize": "fit", "rc": "cbr", "bitrate_kbps": 5000 } },
                { "id": "av", "video": { "codec": "av1", "width": 640, "height": 360, "bitrate_kbps": 900 } },
                { "id": "copy", "video": "copy" }
            ] }),
            pascal,
        ),
        case(
            "nvenc_mixed_ladder_software_decode",
            Src::UnknownCodec,
            json!({ "hw": "nvenc", "deinterlace": "on", "crop": { "x": 0, "y": 0, "width": 1280, "height": 704 }, "renditions": [
                { "id": "hd", "video": { "codec": "hevc", "width": 1280, "height": 704, "rc": "cbr", "bitrate_kbps": 4000 } },
                { "id": "m2", "video": { "codec": "mpeg2", "width": 720, "height": 576, "rc": "cbr", "bitrate_kbps": 5000 } }
            ] }),
        ),
        case(
            "nvenc_decode_sw",
            Src::Progressive,
            json!({ "hw": "nvenc", "decode": "sw", "renditions": one("a", json!({ "codec": "h264", "height": 480, "bitrate_kbps": 1500 })) }),
        ),
        with(
            "nvenc_without_cuda_deinterlacer",
            Src::Interlaced,
            json!({ "hw": "nvenc", "deinterlace": "on", "renditions": one("a", json!({ "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1500 })) }),
            |c| c.filters.retain(|f| f != "bwdif_cuda" && f != "yadif_cuda"),
        ),
        with(
            "nvenc_yadif_cuda_when_bwdif_cuda_is_missing",
            Src::Interlaced,
            json!({ "hw": "nvenc", "deinterlace": "adaptive", "renditions": one("a", json!({ "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1500 })) }),
            |c| c.filters.retain(|f| f != "bwdif_cuda"),
        ),
        with(
            "nvenc_without_pad_cuda",
            Src::Progressive,
            json!({ "hw": "nvenc", "renditions": one("a", json!({ "codec": "h264", "width": 800, "height": 600, "resize": "fit", "background": "#ffffff", "bitrate_kbps": 1500 })) }),
            |c| c.filters.retain(|f| f != "pad_cuda"),
        ),
        with(
            "nvenc_ffmpeg44_ladder",
            Src::Progressive,
            json!({ "hw": "nvenc", "device": "0", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000, "profile": "high", "level": "4.1", "preset": "slow", "b_frames": 2, "refs": 3 } },
                { "id": "sd", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1200, "max_bitrate_kbps": 1500, "fps": 25 } },
                { "id": "q", "video": { "codec": "hevc", "width": 960, "height": 540, "rc": "crf", "crf": 26, "max_bitrate_kbps": 3000 } }
            ] }),
            ffmpeg44,
        ),
        with(
            "nvenc_ffmpeg44_interlaced_source_field_rate",
            Src::Interlaced,
            json!({ "hw": "nvenc", "deinterlace": "on", "deinterlace_rate": "field",
                    "renditions": one("a", json!({ "codec": "h264", "width": 640, "height": 360, "rc": "cbr", "bitrate_kbps": 1500 })) }),
            ffmpeg44,
        ),
        with(
            "nvenc_ffmpeg44_fit_pads_on_the_cpu",
            Src::Progressive,
            json!({ "hw": "nvenc", "renditions": one("a", json!({ "codec": "h264", "width": 800, "height": 600, "resize": "fit", "background": "#ffffff", "bitrate_kbps": 1500 })) }),
            ffmpeg44,
        ),
        with(
            "nvenc_ffmpeg44_crop_to_fill_and_ten_bit_go_to_the_cpu",
            Src::Progressive,
            json!({ "hw": "nvenc", "renditions": [
                { "id": "scale", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1200 } },
                { "id": "fill", "video": { "codec": "h264", "width": 480, "height": 480, "resize": "crop", "bitrate_kbps": 900 } },
                { "id": "deep", "video": { "codec": "hevc", "pix_fmt": "p010le", "width": 640, "height": 360, "bitrate_kbps": 1200 } }
            ] }),
            ffmpeg44,
        ),
        case(
            "qsv_full_device_ladder",
            Src::Progressive,
            json!({ "hw": "qsv", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000, "profile": "main", "level": "4.1", "preset": "p6" } },
                { "id": "sd", "video": { "codec": "hevc", "width": 640, "resize": "scale", "rc": "crf", "crf": 24 } },
                { "id": "ld", "video": { "codec": "h264", "width": 480, "height": 270, "bitrate_kbps": 600, "buffer_ms": 1000 } }
            ] }),
        ),
        case(
            "qsv_crop_fit_and_crop_strategy",
            Src::Interlaced,
            json!({ "hw": "qsv", "deinterlace": "auto", "crop": { "x": 8, "y": 0, "width": 704, "height": 576 }, "renditions": [
                { "id": "fit", "video": { "codec": "h264", "width": 640, "height": 480, "resize": "fit", "bitrate_kbps": 1500 } },
                { "id": "crop", "video": { "codec": "h264", "width": 480, "height": 480, "resize": "crop", "rc": "crf", "crf": 25, "max_bitrate_kbps": 1800 } }
            ] }),
        ),
        with(
            "qsv_fit_without_vaapi_filters",
            Src::Progressive,
            json!({ "hw": "qsv", "renditions": one("a", json!({ "codec": "h264", "width": 800, "height": 600, "resize": "fit", "bitrate_kbps": 1500 })) }),
            |c| c.filters.retain(|f| f != "scale_vaapi" && f != "pad_vaapi"),
        ),
        case(
            "qsv_interlaced_output",
            Src::Interlaced,
            json!({ "hw": "qsv", "deinterlace": "off", "renditions": one("a", json!({ "codec": "h264", "interlace": "bff", "rc": "cbr", "bitrate_kbps": 4000 })) }),
        ),
        case(
            "vaapi_full_device_ladder",
            Src::Progressive,
            json!({ "hw": "vaapi", "device": INTEL, "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000, "profile": "baseline", "preset": "veryfast", "refs": 2 } },
                { "id": "sd", "video": { "codec": "hevc", "width": 640, "height": 360, "resize": "crop", "rc": "crf", "crf": 27 } },
                { "id": "ld", "video": { "codec": "hevc", "pix_fmt": "p010le", "width": 480, "height": 360, "resize": "fit", "bitrate_kbps": 700, "max_bitrate_kbps": 900 } }
            ] }),
        ),
        case(
            "vaapi_crop_and_adaptive_deinterlace",
            Src::Interlaced,
            json!({ "hw": "vaapi", "device": AMD, "deinterlace": "adaptive", "crop": { "x": 0, "y": 72, "width": 720, "height": 432 },
                    "renditions": one("a", json!({ "codec": "h264", "rc": "cbr", "bitrate_kbps": 2000 })) }),
        ),
        case(
            "vaapi_no_hw_decoder_for_the_source",
            Src::UnknownCodec,
            json!({ "hw": "vaapi", "renditions": one("a", json!({ "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1500 })) }),
        ),
        case(
            "amf_vaapi_decode",
            Src::Progressive,
            json!({ "hw": "amf", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000, "preset": "p7", "b_frames": 2 } },
                { "id": "sd", "video": { "codec": "hevc", "width": 640, "height": 360, "bitrate_kbps": 1200 } }
            ] }),
        ),
        case(
            "amf_software_decode",
            Src::Progressive,
            json!({ "hw": "amf", "decode": "sw", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "crf", "crf": 23 } },
                { "id": "m2", "video": { "codec": "mpeg2", "width": 720, "height": 576, "rc": "cbr", "bitrate_kbps": 5000 } }
            ] }),
        ),
        case(
            "nvenc_av1_ladder",
            Src::Progressive,
            json!({ "hw": "nvenc", "renditions": [
                { "id": "hd", "video": { "codec": "av1", "width": 1920, "height": 1080, "rc": "cbr", "bitrate_kbps": 4500, "level": "4.1", "preset": "fast" } },
                { "id": "sd", "video": { "codec": "av1", "width": 960, "height": 540, "rc": "crf", "crf": 32, "max_bitrate_kbps": 2000 } },
                { "id": "ten", "video": { "codec": "av1", "pix_fmt": "yuv420p10le", "width": 1280, "height": 720, "bitrate_kbps": 2500, "profile": "main" } }
            ] }),
        ),
        case(
            "qsv_av1",
            Src::Progressive,
            json!({ "hw": "qsv", "renditions": [
                { "id": "hd", "video": { "codec": "av1", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 3000, "level": "4.0", "profile": "main" } },
                { "id": "sd", "video": { "codec": "av1", "width": 640, "height": 360, "rc": "crf", "crf": 30 } }
            ] }),
        ),
        case(
            "vaapi_av1",
            Src::Progressive,
            json!({ "hw": "vaapi", "device": AMD, "renditions": [
                { "id": "hd", "video": { "codec": "av1", "width": 1280, "height": 720, "rc": "vbr", "bitrate_kbps": 3000, "max_bitrate_kbps": 4000, "level": "4.1", "preset": "slow" } },
                { "id": "sd", "video": { "codec": "av1", "width": 640, "height": 360, "rc": "crf", "crf": 30 } }
            ] }),
        ),
        case(
            "amf_av1",
            Src::Progressive,
            json!({ "hw": "amf", "renditions": [
                { "id": "hd", "video": { "codec": "av1", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 3000, "preset": "p6" } },
                { "id": "sd", "video": { "codec": "av1", "pix_fmt": "yuv420p10le", "width": 640, "height": 360, "rc": "crf", "crf": 63 } }
            ] }),
        ),
        with(
            "nvenc_pascal_av1_on_the_cpu_with_libaom",
            Src::Progressive,
            json!({ "hw": "nvenc", "renditions": [
                { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000 } },
                { "id": "av", "video": { "codec": "av1", "width": 960, "height": 540, "rc": "crf", "crf": 34, "preset": "8" } }
            ] }),
            |c| {
                pascal(c);
                aom_only(c);
            },
        ),
        case(
            "auto_prefers_nvenc",
            Src::Progressive,
            json!({ "renditions": one("a", json!({ "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 1500, "encoder_options": { "spatial-aq": "1" }, "extra_args": ["-bf", "2"] })) }),
        ),
    ]
}
