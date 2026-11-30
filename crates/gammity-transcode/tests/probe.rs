//! The capability probe against fake `ffmpeg` and `nvidia-smi` scripts (several GPUs, a failing
//! device, a missing encoder) and against the real ffmpeg when the machine has one. No test
//! needs a GPU: hardware paths are exercised through the fakes only and are untested on
//! hardware.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gammity_transcode::{Av1TsStatus, EncoderFamily, GpuVendor, ProbeCache, ProbeOptions, probe};

const ENCODERS: &str = r" V..... = Video
 A..... = Audio
 S..... = Subtitle
 ------
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)
 V....D hevc_nvenc           NVIDIA NVENC hevc encoder (codec hevc)
 V....D h264_vaapi           H.264/AVC (VAAPI) (codec h264)
 V....D h264_qsv             H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (Intel Quick Sync Video acceleration) (codec h264)
 V....D mpeg2video           MPEG-2 video
 V....D libsvtav1            SVT-AV1(Scalable Video Technology for AV1) encoder (codec av1)
 A....D aac                  AAC (Advanced Audio Coding)
 A....D libopus              libopus Opus (codec opus)
 S..... ass                  ASS (Advanced SubStation Alpha) subtitle (codec ass)
";

const DECODERS: &str = r" V..... = Video
 ------
 V....D h264                 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10
 V....D h264_cuvid           Nvidia CUVID H264 decoder (codec h264)
 A....D aac                  AAC (Advanced Audio Coding)
";

const FILTERS: &str = r"Filters:
  T.. = Timeline support
  .S. = Slice threading
  ..C = Command support
  A = Audio input/output
  V = Video input/output
  N = Dynamic number and/or type of input/output
  | = Source or sink filter
 ------
 ... scale             V->V       Scale the input video size and/or convert the image format.
 .S. scale_cuda        V->V       GPU accelerated video resizer
 T.C overlay_cuda      VV->V      Overlay one video on top of another using CUDA
 ... aresample         A->A       Resample audio data.
";

const HWACCELS: &str = "Hardware acceleration methods:\ncuda\nvaapi\nqsv\n";

/// A scratch directory that is removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-probe-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A fake ffmpeg: listings from files next to it; test graphs fail for `-gpu 1` (a device
/// that runs out of sessions) and for VAAPI on render node 128.
fn fake_ffmpeg(dir: &Scratch) -> PathBuf {
    fs::write(dir.path().join("encoders.txt"), ENCODERS).unwrap();
    fs::write(dir.path().join("decoders.txt"), DECODERS).unwrap();
    fs::write(dir.path().join("filters.txt"), FILTERS).unwrap();
    fs::write(dir.path().join("hwaccels.txt"), HWACCELS).unwrap();
    let d = dir.path().display();
    dir.script(
        "ffmpeg",
        &format!(
            r#"all="$*"
case "$all" in
  *-version*) echo "ffmpeg version 8.0.1 Copyright (c) 2000-2025 the FFmpeg developers"; echo x >> "{d}/runs"; exit 0;;
  *-encoders*) cat "{d}/encoders.txt"; exit 0;;
  *-decoders*) cat "{d}/decoders.txt"; exit 0;;
  *-filters*) cat "{d}/filters.txt"; exit 0;;
  *-hwaccels*) cat "{d}/hwaccels.txt"; exit 0;;
esac
case "$all" in
  *"-gpu 1"*) echo "OpenEncodeSessionEx failed: out of memory (10)" >&2; exit 1;;
  *renderD128*h264_vaapi*) echo "Failed to initialise VAAPI connection: -1 (unknown libva error)." >&2; echo "Error initializing output stream 0:0" >&2; exit 1;;
  *"-f mpegts"*) printf 'G'; head -c 187 /dev/zero; exit 0;;
  *) exit 0;;
esac
"#
        ),
    )
}

fn fake_smi(dir: &Scratch) -> PathBuf {
    dir.script(
        "nvidia-smi",
        "echo '0, NVIDIA RTX A2000, 12282, 550.54.14'\necho '1, NVIDIA RTX A2000, 12282, 550.54.14'\n",
    )
}

/// `renderD128` Intel, `renderD129` AMD, `renderD130` NVIDIA (the same card as nvidia-smi's).
fn fake_drm(dir: &Scratch) -> (PathBuf, PathBuf) {
    let dri = dir.path().join("dri");
    let sys = dir.path().join("sys");
    fs::create_dir_all(&dri).unwrap();
    for (node, vendor, id) in [
        ("renderD128", "0x8086", "0x46a6"),
        ("renderD129", "0x1002", "0x73bf"),
        ("renderD130", "0x10de", "0x2531"),
    ] {
        fs::write(dri.join(node), "").unwrap();
        let device = sys.join(node).join("device");
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("vendor"), format!("{vendor}\n")).unwrap();
        fs::write(device.join("device"), format!("{id}\n")).unwrap();
    }
    // A control node and a card node are not render nodes.
    fs::write(dri.join("card0"), "").unwrap();
    fs::write(dri.join("controlD64"), "").unwrap();
    (dri, sys)
}

fn options(dir: &Scratch) -> ProbeOptions {
    let (dri, sys) = fake_drm(dir);
    ProbeOptions {
        ffmpeg: Some(fake_ffmpeg(dir)),
        nvidia_smi: fake_smi(dir),
        dri_dir: dri,
        sysfs_drm: sys,
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn lists_what_ffmpeg_reports() {
    let dir = Scratch::new("lists");
    let caps = probe(&options(&dir));
    assert_eq!(caps.ffmpeg.version.as_deref(), Some("8.0.1"));
    assert_eq!(caps.ffmpeg.error, None);
    assert!(caps.has_encoder("libx264"));
    assert!(caps.has_encoder("aac"));
    assert!(
        !caps.has_encoder("libx265"),
        "a missing encoder is not listed"
    );
    assert_eq!(caps.encoders.len(), 10);
    assert_eq!(caps.decoders.len(), 3);
    assert!(caps.decoders.iter().any(|d| d.name == "h264_cuvid"));
    assert_eq!(
        caps.filters,
        ["scale", "scale_cuda", "overlay_cuda", "aresample"]
    );
    assert_eq!(caps.hwaccels, ["cuda", "vaapi", "qsv"]);
}

#[test]
fn finds_every_device() {
    let dir = Scratch::new("devices");
    let caps = probe(&options(&dir));
    let ids: Vec<&str> = caps.devices.iter().map(|d| d.id.as_str()).collect();
    let node = |n: &str| dir.path().join("dri").join(n).display().to_string();
    assert_eq!(
        ids,
        [
            "nvidia:0".to_owned(),
            "nvidia:1".to_owned(),
            node("renderD128"),
            node("renderD129")
        ],
        "the NVIDIA render node is the card nvidia-smi already listed"
    );
    let first = &caps.devices[0];
    assert_eq!(first.vendor, GpuVendor::Nvidia);
    assert_eq!(first.name.as_deref(), Some("NVIDIA RTX A2000"));
    assert_eq!(first.memory_mb, Some(12_282));
    assert_eq!(first.driver.as_deref(), Some("550.54.14"));
    assert_eq!(caps.devices[2].vendor, GpuVendor::Intel);
    assert_eq!(caps.devices[3].vendor, GpuVendor::Amd);
}

#[test]
fn a_failing_device_does_not_hide_the_others() {
    let dir = Scratch::new("failing");
    let caps = probe(&options(&dir));
    let node = |n: &str| dir.path().join("dri").join(n).display().to_string();
    let test = |device: &str, encoder: &str| {
        caps.tests
            .iter()
            .find(|t| t.device == device && t.encoder == encoder)
            .unwrap_or_else(|| panic!("no test of {encoder} on {device}: {:#?}", caps.tests))
    };

    // Software.
    assert!(test("cpu", "libx264").ok);
    assert!(test("cpu", "mpeg2video").ok);
    assert!(test("cpu", "libsvtav1").ok);
    assert!(caps.encoder_works("cpu", "libx264"));
    // GPU 0 works, GPU 1 is out of sessions.
    assert!(test("nvidia:0", "h264_nvenc").ok);
    assert!(test("nvidia:0", "hevc_nvenc").ok);
    let failed = test("nvidia:1", "h264_nvenc");
    assert!(!failed.ok);
    assert_eq!(failed.family, EncoderFamily::Nvenc);
    assert!(
        failed.error.as_deref().unwrap().contains("out of memory"),
        "{:?}",
        failed.error
    );
    // Intel: QSV works, VAAPI is broken; AMD: VAAPI works.
    assert!(test(&node("renderD128"), "h264_qsv").ok);
    let vaapi = test(&node("renderD128"), "h264_vaapi");
    assert!(!vaapi.ok);
    assert_eq!(
        vaapi.error.as_deref(),
        Some("Error initializing output stream 0:0"),
        "the last line ffmpeg printed"
    );
    assert!(test(&node("renderD129"), "h264_vaapi").ok);
    // No test for encoders the build does not have, and none on the wrong vendor.
    assert!(!caps.tests.iter().any(|t| t.encoder == "libx265"));
    assert!(!caps.tests.iter().any(|t| t.encoder == "av1_nvenc"));
    assert!(
        !caps
            .tests
            .iter()
            .any(|t| t.device == "nvidia:0" && t.family != EncoderFamily::Nvenc)
    );
    assert!(caps.codec_works(EncoderFamily::Nvenc, "h264"));
    assert!(caps.codec_works(EncoderFamily::Qsv, "h264"));
    assert!(!caps.codec_works(EncoderFamily::Amf, "h264"));
}

#[test]
fn av1_in_transport_streams_is_tested() {
    let dir = Scratch::new("av1");
    let caps = probe(&options(&dir));
    assert_eq!(caps.av1_ts.status, Av1TsStatus::Supported);
    assert_eq!(caps.av1_ts.encoder.as_deref(), Some("libsvtav1"));

    // Without an AV1 encoder there is nothing to make test frames with.
    let dir = Scratch::new("av1-none");
    let opts = options(&dir);
    let encoders = ENCODERS.replace(" V....D libsvtav1", " X....D notav1");
    fs::write(dir.path().join("encoders.txt"), encoders).unwrap();
    let caps = probe(&opts);
    assert_eq!(caps.av1_ts.status, Av1TsStatus::Untested);
    assert!(
        caps.av1_ts
            .detail
            .as_deref()
            .unwrap()
            .contains("no software AV1 encoder")
    );

    // ffmpeg that cannot write the stream: unsupported, with its message.
    let dir = Scratch::new("av1-refused");
    let opts = options(&dir);
    let script = fs::read_to_string(opts.ffmpeg.as_ref().unwrap()).unwrap();
    let script = script.replace(
        r#"*"-f mpegts"*) printf 'G'; head -c 187 /dev/zero; exit 0;;"#,
        r#"*"-f mpegts"*) echo "Could not find tag for codec av1 in stream #0, codec not currently supported in container" >&2; exit 1;;"#,
    );
    fs::write(opts.ffmpeg.as_ref().unwrap(), script).unwrap();
    let caps = probe(&opts);
    assert_eq!(caps.av1_ts.status, Av1TsStatus::Unsupported);
    assert!(
        caps.av1_ts
            .detail
            .as_deref()
            .unwrap()
            .contains("not currently supported")
    );
}

#[test]
fn works_without_ffmpeg_and_still_reports_devices() {
    let dir = Scratch::new("no-ffmpeg");
    let mut opts = options(&dir);
    opts.ffmpeg = None;
    let caps = probe(&opts);
    assert!(caps.ffmpeg.error.as_deref().unwrap().contains("not found"));
    assert_eq!(caps.ffmpeg.version, None);
    assert!(caps.encoders.is_empty() && caps.tests.is_empty());
    assert_eq!(caps.av1_ts.status, Av1TsStatus::Untested);
    assert_eq!(caps.devices.len(), 4, "devices are found without ffmpeg");

    // An ffmpeg that does not run is reported, not fatal.
    opts.ffmpeg = Some(dir.path().join("does-not-exist"));
    let caps = probe(&opts);
    assert!(
        caps.ffmpeg
            .error
            .as_deref()
            .unwrap()
            .contains("cannot run ffmpeg")
    );
}

#[test]
fn works_without_any_gpu() {
    let dir = Scratch::new("no-gpu");
    let mut opts = options(&dir);
    opts.nvidia_smi = dir.path().join("no-such-smi");
    opts.dri_dir = dir.path().join("no-dri");
    let caps = probe(&opts);
    assert!(caps.devices.is_empty());
    assert!(caps.tests.iter().all(|t| t.device == "cpu"));
    assert!(caps.encoder_works("cpu", "libx264"));

    // A failing nvidia-smi (no driver loaded) means no NVIDIA devices.
    opts.nvidia_smi = dir.script("smi-broken", "echo 'NVIDIA-SMI has failed' >&2\nexit 9\n");
    assert!(probe(&opts).devices.is_empty());
    // Output that is not CSV is ignored.
    opts.nvidia_smi = dir.script("smi-odd", "echo 'No devices were found'\n");
    assert!(probe(&opts).devices.is_empty());
}

#[test]
fn an_nvidia_render_node_without_nvidia_smi_is_listed_but_not_tested() {
    let dir = Scratch::new("no-smi");
    let mut opts = options(&dir);
    opts.nvidia_smi = dir.path().join("no-such-smi");
    let caps = probe(&opts);
    let nvidia = caps
        .devices
        .iter()
        .find(|d| d.vendor == GpuVendor::Nvidia)
        .unwrap();
    assert!(nvidia.note.as_deref().unwrap().contains("nvidia-smi"));
    assert!(!caps.tests.iter().any(|t| t.device == nvidia.id));
}

#[test]
fn a_hanging_command_times_out() {
    let dir = Scratch::new("hang");
    let mut opts = options(&dir);
    opts.ffmpeg = Some(dir.script("ffmpeg", "exec sleep 5\n"));
    opts.timeout = Duration::from_millis(300);
    let started = std::time::Instant::now();
    let caps = probe(&opts);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the probe waited for the hanging command"
    );
    assert!(caps.ffmpeg.error.as_deref().unwrap().contains("timed out"));
}

#[test]
fn one_hanging_encoder_test_is_a_failed_test_only() {
    let dir = Scratch::new("hang-test");
    let mut opts = options(&dir);
    let script = fs::read_to_string(opts.ffmpeg.as_ref().unwrap()).unwrap();
    // The test of GPU 1 hangs instead of failing.
    let script = script.replace(
        r#"*"-gpu 1"*) echo "OpenEncodeSessionEx failed: out of memory (10)" >&2; exit 1;;"#,
        r#"*"-gpu 1"*) exec sleep 5;;"#,
    );
    fs::write(opts.ffmpeg.as_ref().unwrap(), script).unwrap();
    opts.timeout = Duration::from_millis(500);
    let caps = probe(&opts);
    let hung = caps
        .tests
        .iter()
        .find(|t| t.device == "nvidia:1" && t.encoder == "h264_nvenc")
        .unwrap();
    assert!(!hung.ok);
    assert!(hung.error.as_deref().unwrap().contains("timed out"));
    assert!(caps.encoder_works("nvidia:0", "h264_nvenc"));
    assert!(caps.encoder_works("cpu", "libx264"));
}

#[tokio::test]
async fn the_result_is_cached_and_refreshable() {
    let dir = Scratch::new("cache");
    let opts = options(&dir);
    let runs = || {
        fs::read_to_string(dir.path().join("runs"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let cache = ProbeCache::new();
    assert!(cache.cached().await.is_none());

    let first = cache.get(opts.clone()).await;
    let second = cache.get(opts.clone()).await;
    assert_eq!(runs(), 1, "the second call is served from the cache");
    assert_eq!(first.probed_at_ms, second.probed_at_ms);
    assert!(cache.cached().await.is_some());

    // Concurrent callers share one probe.
    let (a, b) = tokio::join!(cache.get(opts.clone()), cache.get(opts.clone()));
    assert_eq!(a.probed_at_ms, b.probed_at_ms);
    assert_eq!(runs(), 1);

    cache.refresh(opts.clone()).await;
    assert_eq!(runs(), 2, "refresh probes again");

    // Other options (a changed settings.ffmpeg_path) probe again.
    let mut other = opts;
    other.timeout = Duration::from_secs(6);
    cache.get(other).await;
    assert_eq!(runs(), 3);
}

/// The real probe against the ffmpeg of this machine: the encoder list is the one
/// `ffmpeg -encoders` prints. Skipped without ffmpeg; needs no GPU.
#[test]
fn real_ffmpeg_matches_its_own_listing() {
    let opts = ProbeOptions::detect(None);
    let Some(ffmpeg) = opts.ffmpeg.clone() else {
        eprintln!("skipped: no ffmpeg in PATH");
        return;
    };
    let caps = probe(&opts);
    assert!(caps.ffmpeg.version.is_some(), "{:?}", caps.ffmpeg);
    let out = std::process::Command::new(&ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let by_hand: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("------"))
        .skip(1)
        .filter_map(|l| l.split_whitespace().nth(1))
        .collect();
    let probed: Vec<&str> = caps.encoders.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(probed, by_hand);
    assert!(!probed.is_empty());
    // Whatever software encoders exist were tested on the CPU.
    for t in &caps.tests {
        assert!(caps.has_encoder(&t.encoder));
    }
    for name in ["libx264", "libx265", "mpeg2video"] {
        if caps.has_encoder(name) {
            assert!(
                caps.tests
                    .iter()
                    .any(|t| t.device == "cpu" && t.encoder == name),
                "{name} was not tested"
            );
        }
    }
    eprintln!(
        "real probe: ffmpeg {:?}, {} encoders, {} devices, {} tests ({} ok), av1_ts {:?}",
        caps.ffmpeg.version,
        caps.encoders.len(),
        caps.devices.len(),
        caps.tests.len(),
        caps.tests.iter().filter(|t| t.ok).count(),
        caps.av1_ts.status,
    );
}

#[test]
fn filters_are_parsed_with_two_or_three_flag_columns() {
    // ffmpeg 8 and older print three flag columns (`TSC`), ffmpeg 9 two (`TS`).
    let v8 = "Filters:\n  T.. = Timeline support\n  ------\n TSC bwdif             V->V       Deinterlace.\n ... scale             V->V       Scale.\n";
    let v9 = "Filters:\n  T.. = Timeline support\n  ------\n TS bwdif             V->V       Deinterlace.\n .. scale             V->V       Scale.\n";
    // Some builds (Ubuntu's ffmpeg 8) print no rule under the legend.
    let no_rule = "Filters:\n  T.. = Timeline support\n  .S. = Slice threading\n  A = Audio input/output\n | = Source or sink filter\n TS bwdif             V->V       Deinterlace.\n .. scale             V->V       Scale.\n";
    for text in [v8, v9, no_rule] {
        assert_eq!(
            gammity_transcode::probe::parse_filters(text),
            ["bwdif", "scale"]
        );
    }
}
