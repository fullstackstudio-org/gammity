//! The GPU manager (task 13.6) against fake device tables: placement, limits, `on_full`,
//! failure classification, the degraded timer, exact accounting under concurrency and the usage
//! readers (fake `nvidia-smi`, fake sysfs). No GPU needed; nothing here proves the hardware
//! behaviour itself.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::{model::Config, parse_value};
use gammity_transcode::command::{Pipeline, candidates};
use gammity_transcode::gpu::{self, FaultKind, GpuManager, PlaceError, UsageSources};
use gammity_transcode::testing;
use gammity_transcode::{BuildRequest, HwDevice, OutputTarget, ResolvedTranscoder, build, resolve};
use proptest::prelude::*;
use serde_json::{Value, json};

/// A ladder of `n` H.264 renditions (720p, 540p, 360p, ...), `hw: nvenc` unless set.
fn ladder(n: usize, extra: Value) -> Value {
    let heights = [720, 540, 360, 288, 240, 180];
    let renditions: Vec<Value> = (0..n)
        .map(|i| {
            json!({
                "id": format!("r{i}"),
                "video": { "codec": "h264", "height": heights[i % heights.len()], "bitrate_kbps": 1000 }
            })
        })
        .collect();
    let mut t = json!({ "id": "t", "source": "src", "hw": "nvenc", "renditions": renditions });
    if let (Some(t), Some(extra)) = (t.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            t.insert(k.clone(), v.clone());
        }
    }
    t
}

fn config(t: &Value, gpus: Value) -> Config {
    parse_value(&json!({
        "version": 1,
        "settings": { "transcoding": { "gpus": gpus } },
        "streams": [{
            "id": "src",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.255.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }],
        "transcoders": [t]
    }))
    .unwrap()
}

/// The resolved transcoder and a manager synced to `caps` with the limits of `gpus`.
fn setup(
    t: &Value,
    gpus: Value,
    caps: &gammity_transcode::Capabilities,
) -> (ResolvedTranscoder, GpuManager) {
    let c = config(t, gpus);
    let r = resolve(&c, &c.transcoders[0]).unwrap();
    let m = GpuManager::new();
    m.set_limits(&c.settings.transcoding.gpus);
    m.sync(caps);
    (r, m)
}

fn hw(p: &Pipeline) -> &gammity_transcode::HwPipeline {
    match p {
        Pipeline::Hardware(h) => h,
        other => panic!("expected a hardware pipeline, got {other:?}"),
    }
}

fn sessions(m: &GpuManager, id: &str) -> u32 {
    m.snapshot().iter().find(|g| g.id == id).unwrap().sessions
}

#[test]
fn auto_places_the_whole_ladder_on_the_device_with_most_free_sessions() {
    let caps = testing::nvidia_capabilities(2, 16_000);
    let facts = testing::facts();
    let gpus = json!([{ "device": "0", "max_sessions": 4 }, { "device": "1", "max_sessions": 6 }]);
    let (t, m) = setup(&ladder(2, json!({})), gpus, &caps);
    let choice = candidates(&t, &caps, &facts);
    let a = m.place("a", &t, &choice, &facts).unwrap();
    // nvidia:1 has 6 free sessions, nvidia:0 has 4.
    assert_eq!(hw(&a.pipeline).device, HwDevice::Index(1));
    assert!(hw(&a.pipeline).cpu_renditions.is_empty());
    assert_eq!(sessions(&m, "nvidia:1"), 2);
    // Now 4 and 4: a tie on sessions; nvidia:1 has less free memory (reserved), so nvidia:0.
    let b = m.place("b", &t, &choice, &facts).unwrap();
    assert_eq!(hw(&b.pipeline).device, HwDevice::Index(0));
    let snap = m.snapshot();
    assert_eq!(snap[0].transcoders, vec!["b".to_owned()]);
    assert_eq!(snap[1].transcoders, vec!["a".to_owned()]);
    assert!(snap[1].memory_reserved_mb > 0);
    drop(a);
    drop(b);
    assert_eq!(sessions(&m, "nvidia:0") + sessions(&m, "nvidia:1"), 0);
    assert_eq!(m.snapshot()[1].memory_reserved_mb, 0);
}

#[test]
fn ties_on_sessions_go_to_the_device_with_more_free_memory() {
    let mut caps = testing::nvidia_capabilities(2, 8_000);
    caps.devices[1].memory_mb = Some(24_000);
    let facts = testing::facts();
    let (t, m) = setup(&ladder(1, json!({})), json!([]), &caps);
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    assert_eq!(hw(&p.pipeline).device, HwDevice::Index(1));
}

#[test]
fn on_full_cpu_encodes_what_does_not_fit_in_software() {
    let caps = testing::nvidia_capabilities(1, 16_000);
    let facts = testing::facts();
    let (t, m) = setup(
        &ladder(3, json!({})),
        json!([{ "device": "0", "max_sessions": 2 }]),
        &caps,
    );
    let choice = candidates(&t, &caps, &facts);
    let p = m.place("a", &t, &choice, &facts).unwrap();
    let h = hw(&p.pipeline);
    assert_eq!(h.device, HwDevice::Index(0));
    let cpu: Vec<&str> = h.cpu_renditions.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(cpu, ["r2"]);
    assert!(h.cpu_renditions[0].reason.contains("no room on nvidia:0"));
    assert!(
        p.notes
            .iter()
            .any(|n| n.contains("\"r2\" is encoded on the CPU"))
    );
    assert_eq!(sessions(&m, "nvidia:0"), 2);
    // The mixed plan builds: two NVENC encoders and one libx264.
    let cmd = build_cmd(&t, &caps, p.pipeline.clone(), &facts);
    assert_eq!(cmd.args.iter().filter(|a| *a == "h264_nvenc").count(), 2);
    assert_eq!(cmd.args.iter().filter(|a| *a == "libx264").count(), 1);

    // The device is full now: the next ladder runs wholly on the CPU.
    let q = m.place("b", &t, &choice, &facts).unwrap();
    assert_eq!(q.pipeline, Pipeline::Software);
    assert!(q.reservation.is_none());
    assert!(q.notes[0].contains("no GPU has room"), "{:?}", q.notes);
}

#[test]
fn on_full_split_puts_the_rest_on_a_second_gpu() {
    let caps = testing::nvidia_capabilities(2, 16_000);
    let facts = testing::facts();
    let (t, m) = setup(
        &ladder(3, json!({ "device": "auto", "on_full": "split" })),
        json!([{ "device": "0", "max_sessions": 2 }, { "device": "1", "max_sessions": 1 }]),
        &caps,
    );
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    let h = hw(&p.pipeline);
    assert_eq!(h.device, HwDevice::Index(0));
    let split = h.split.as_ref().unwrap();
    assert_eq!(split.device, HwDevice::Index(1));
    assert_eq!(split.renditions, ["r2"]);
    assert!(h.cpu_renditions.is_empty());
    assert_eq!(sessions(&m, "nvidia:0"), 2);
    assert_eq!(sessions(&m, "nvidia:1"), 1);
    assert_eq!(p.reservation.as_ref().unwrap().devices().len(), 2);

    // The split command (software decoding here): the system-memory branch goes up to GPU 1
    // and its NVENC encoder.
    let cmd = build_cmd(&t, &caps, p.pipeline.clone(), &testing::facts());
    let graph = cmd
        .args
        .iter()
        .find(|a| a.contains("hwupload_cuda=device=1"))
        .expect("an upload to the second GPU");
    assert!(
        graph.contains("[w1]format=nv12,hwupload_cuda=device=1,scale_cuda="),
        "{graph}"
    );
    assert!(!graph.contains("hwdownload"), "{graph}");
    assert_eq!(cmd.args.iter().filter(|a| *a == "h264_nvenc").count(), 3);
    assert_eq!(cmd.pipeline.split_device.as_deref(), Some("nvidia:1"));
    assert!(
        cmd.pipeline.sw_hops.iter().any(|h| h.stage == "split"),
        "{:?}",
        cmd.pipeline.sw_hops
    );
    drop(p);
    assert_eq!(sessions(&m, "nvidia:0") + sessions(&m, "nvidia:1"), 0);
}

#[test]
fn a_split_ladder_decoded_on_the_first_gpu_downloads_once_for_the_second() {
    use gammity_transcode::probe::{DeviceTest, DeviceTestKind, EncoderFamily};
    let mut caps = testing::nvidia_capabilities(2, 16_000);
    caps.device_tests.push(DeviceTest {
        device: "nvidia:0".into(),
        family: EncoderFamily::Nvenc,
        kind: DeviceTestKind::Decode,
        name: "h264".into(),
        ok: true,
        error: None,
        took_ms: 1,
    });
    let mut facts = testing::facts();
    facts.video_codec = Some(gammity_transcode::SourceCodec::H264);
    facts.width = Some(1920);
    facts.height = Some(1080);
    let (t, m) = setup(
        &ladder(3, json!({ "on_full": "split", "deinterlace": "off" })),
        json!([{ "device": "0", "max_sessions": 3 }, { "device": "1", "max_sessions": 1 }]),
        &caps,
    );
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    let h = hw(&p.pipeline);
    // The decode session and two encoders on GPU 0, the third rendition on GPU 1.
    assert_eq!(h.device, HwDevice::Index(0));
    assert_eq!(h.split.as_ref().unwrap().renditions, ["r2"]);
    let snap = m.snapshot();
    assert_eq!((snap[0].decode_sessions, snap[0].encode_sessions), (1, 2));
    assert_eq!((snap[1].decode_sessions, snap[1].encode_sessions), (0, 1));
    assert_eq!(
        snap[0].memory_reserved_mb,
        gpu::estimate_memory_mb(1920, 1080, false)
            + gpu::estimate_memory_mb(1280, 720, true)
            + gpu::estimate_memory_mb(960, 540, true)
    );
    let cmd = build_cmd(&t, &caps, p.pipeline.clone(), &facts);
    let graph = cmd
        .args
        .iter()
        .find(|a| a.contains("hwupload_cuda=device=1"))
        .expect("an upload to the second GPU");
    assert_eq!(graph.matches("hwdownload").count(), 1, "{graph}");
    assert!(
        cmd.args
            .windows(2)
            .any(|w| w[0] == "-hwaccel" && w[1] == "cuda"),
        "{:?}",
        cmd.args
    );
    assert_eq!(cmd.pipeline.decoder, "cuda");
}

#[test]
fn a_split_ladder_may_use_a_gpu_that_a_fixed_device_does_not_name() {
    let caps = testing::nvidia_capabilities(2, 16_000);
    let facts = testing::facts();
    let (t, m) = setup(
        &ladder(2, json!({ "device": "1", "on_full": "split" })),
        json!([{ "device": "1", "max_sessions": 1 }]),
        &caps,
    );
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    let h = hw(&p.pipeline);
    assert_eq!(h.device, HwDevice::Index(1));
    assert_eq!(h.split.as_ref().unwrap().device, HwDevice::Index(0));
    assert!(
        p.notes.iter().any(|n| n.contains("second GPU nvidia:0")),
        "{:?}",
        p.notes
    );
    // With `on_full: "cpu"` the fixed device is the only one used.
    let (t, m) = setup(
        &ladder(2, json!({ "device": "1" })),
        json!([{ "device": "1", "max_sessions": 1 }]),
        &caps,
    );
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    assert_eq!(hw(&p.pipeline).cpu_renditions.len(), 1);
    assert_eq!(sessions(&m, "nvidia:0"), 0);
}

#[test]
fn on_full_split_with_no_second_gpu_falls_back_to_the_cpu() {
    let caps = testing::nvidia_capabilities(1, 16_000);
    let facts = testing::facts();
    let (t, m) = setup(
        &ladder(2, json!({ "on_full": "split" })),
        json!([{ "device": "0", "max_sessions": 1 }]),
        &caps,
    );
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    let h = hw(&p.pipeline);
    assert!(h.split.is_none());
    assert_eq!(h.cpu_renditions.len(), 1);
}

#[test]
fn on_full_fail_refuses_until_there_is_room() {
    let caps = testing::nvidia_capabilities(1, 16_000);
    let facts = testing::facts();
    let (t, m) = setup(
        &ladder(2, json!({ "on_full": "fail" })),
        json!([{ "device": "0", "max_sessions": 3 }]),
        &caps,
    );
    let choice = candidates(&t, &caps, &facts);
    let a = m.place("a", &t, &choice, &facts).unwrap();
    let err = m.place("b", &t, &choice, &facts).unwrap_err();
    match &err {
        PlaceError::Full(reason) => {
            assert!(reason.contains("on_full: fail"), "{reason}");
            assert!(reason.contains("2/3 sessions"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    drop(a);
    assert!(m.place("b", &t, &choice, &facts).is_ok());
}

#[test]
fn a_disabled_gpu_is_never_used() {
    let caps = testing::nvidia_capabilities(1, 16_000);
    let facts = testing::facts();
    let gpus = json!([{ "device": "0", "enabled": false }]);
    // An explicit family without another device fails like a missing device.
    let (t, m) = setup(&ladder(1, json!({})), gpus.clone(), &caps);
    let err = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap_err();
    assert!(matches!(err, PlaceError::Select(_)), "{err:?}");
    assert!(err.to_string().contains("disabled"), "{err}");
    // `hw: auto` runs on the CPU.
    let (t, m) = setup(&ladder(1, json!({ "hw": "auto" })), gpus, &caps);
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    assert_eq!(p.pipeline, Pipeline::Software);
    assert!(!m.snapshot()[0].enabled);
}

#[test]
fn memory_limits_are_counted_too() {
    let caps = testing::nvidia_capabilities(1, 16_000);
    let facts = testing::facts();
    // 720p takes ~161 MiB and 540p ~143 MiB by the estimate: only the first fits in 200 MiB.
    let (t, m) = setup(
        &ladder(2, json!({})),
        json!([{ "device": "0", "max_memory_mb": 200 }]),
        &caps,
    );
    let p = m
        .place("a", &t, &candidates(&t, &caps, &facts), &facts)
        .unwrap();
    let h = hw(&p.pipeline);
    assert_eq!(h.cpu_renditions.len(), 1);
    assert_eq!(h.cpu_renditions[0].id, "r1");
    assert_eq!(
        m.snapshot()[0].memory_reserved_mb,
        gpu::estimate_memory_mb(1280, 720, true)
    );
}

#[test]
fn a_degraded_gpu_is_avoided_until_its_timer_ends() {
    let caps = testing::nvidia_capabilities(2, 16_000);
    let facts = testing::facts();
    let c = config(&ladder(1, json!({})), json!([]));
    let t = resolve(&c, &c.transcoders[0]).unwrap();
    let m = GpuManager::with_degrade_for(Duration::from_millis(300));
    m.sync(&caps);
    let choice = candidates(&t, &caps, &facts);
    assert!(m.degrade("nvidia:0", "out of memory"));
    assert!(!m.degrade("nvidia:0", "again"), "already degraded");
    let snap = m.snapshot();
    assert!(snap[0].degraded);
    assert_eq!(snap[0].faults, 2);
    assert!(snap[0].degraded_until_ms.is_some());
    let p = m.place("a", &t, &choice, &facts).unwrap();
    assert_eq!(hw(&p.pipeline).device, HwDevice::Index(1));
    drop(p);
    // Both degraded: the CPU (on_full: cpu).
    m.degrade("nvidia:1", "device lost");
    let p = m.place("a", &t, &choice, &facts).unwrap();
    assert_eq!(p.pipeline, Pipeline::Software);
    assert!(p.notes[0].contains("degraded"), "{:?}", p.notes);
    std::thread::sleep(Duration::from_millis(350));
    assert!(!m.is_degraded("nvidia:0"));
    let p = m.place("a", &t, &choice, &facts).unwrap();
    assert!(matches!(p.pipeline, Pipeline::Hardware(_)));
    assert!(!m.snapshot()[0].degraded);
}

#[test]
fn concurrent_placement_never_exceeds_a_limit() {
    let caps = Arc::new(testing::nvidia_capabilities(2, 1_000_000));
    let facts = Arc::new(testing::facts());
    let (t, m) = setup(
        &ladder(2, json!({ "on_full": "fail" })),
        json!([{ "device": "0", "max_sessions": 5 }, { "device": "1", "max_sessions": 7 }]),
        &caps,
    );
    let t = Arc::new(t);
    let choice = Arc::new(candidates(&t, &caps, &facts));
    let barrier = Arc::new(std::sync::Barrier::new(16));
    let handles: Vec<_> = (0..16)
        .map(|i| {
            let (m, t, choice, facts, barrier) = (
                m.clone(),
                Arc::clone(&t),
                Arc::clone(&choice),
                Arc::clone(&facts),
                Arc::clone(&barrier),
            );
            std::thread::spawn(move || {
                barrier.wait();
                let mut held = Vec::new();
                for round in 0..200 {
                    if let Ok(p) = m.place(&format!("t{i}"), &t, &choice, &facts) {
                        held.push(p);
                    }
                    for g in m.snapshot() {
                        assert!(g.sessions <= g.max_sessions, "{g:?}");
                    }
                    if round % 3 == 0 {
                        held.pop();
                    }
                }
                held.len()
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    for g in m.snapshot() {
        assert_eq!(g.sessions, 0, "{g:?}");
        assert_eq!(g.memory_reserved_mb, 0, "{g:?}");
        assert!(g.transcoders.is_empty());
    }
}

/// One step of a random reserve/release sequence.
#[derive(Debug, Clone)]
enum Op {
    Place { ladder: usize, on_full: u8 },
    Release(usize),
    Degrade(u32),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (1_usize..5, 0_u8..3).prop_map(|(ladder, on_full)| Op::Place { ladder, on_full }),
        (0_usize..16).prop_map(Op::Release),
        (0_u32..3).prop_map(Op::Degrade),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Whatever the order of placements, releases and device errors: no device goes over its
    /// session or memory limit, the table always equals the sum of the held reservations, and
    /// everything is free once they are dropped.
    #[test]
    fn reserve_release_sequences_keep_exact_accounting(
        limits in proptest::collection::vec((1_u32..6, 300_u32..2000), 3),
        ops in proptest::collection::vec(op(), 1..60),
    ) {
        let caps = testing::nvidia_capabilities(3, 100_000);
        let facts = testing::facts();
        let gpus: Vec<Value> = limits
            .iter()
            .enumerate()
            .map(|(i, (s, mb))| json!({ "device": i.to_string(), "max_sessions": s, "max_memory_mb": mb }))
            .collect();
        let m = GpuManager::with_degrade_for(Duration::from_secs(60));
        let mut held = Vec::new();
        for op in ops {
            match op {
                Op::Place { ladder: n, on_full } => {
                    let on_full = ["cpu", "split", "fail"][usize::from(on_full)];
                    let c = config(&ladder(n, json!({ "hw": "auto", "on_full": on_full })), Value::Array(gpus.clone()));
                    m.set_limits(&c.settings.transcoding.gpus);
                    m.sync(&caps);
                    let t = resolve(&c, &c.transcoders[0]).unwrap();
                    let choice = candidates(&t, &caps, &facts);
                    if let Ok(p) = m.place("x", &t, &choice, &facts) {
                        // A hardware plan always has something on its first device.
                        if let Pipeline::Hardware(h) = &p.pipeline {
                            let r = p.reservation.as_ref().unwrap();
                            prop_assert!(r.sessions_on(&h.device.probe_id()) >= 1);
                        }
                        held.push(p);
                    }
                }
                Op::Release(i) => {
                    if !held.is_empty() {
                        let i = i % held.len();
                        held.remove(i);
                    }
                }
                Op::Degrade(d) => {
                    m.degrade(&format!("nvidia:{d}"), "test");
                }
            }
            for g in m.snapshot() {
                prop_assert!(g.sessions <= g.max_sessions, "{:?}", g);
                prop_assert!(g.memory_reserved_mb <= g.max_memory_mb.unwrap_or(u64::MAX), "{:?}", g);
                let expected: u32 = held
                    .iter()
                    .filter_map(|p| p.reservation.as_ref())
                    .map(|r| r.sessions_on(&g.id))
                    .sum();
                prop_assert_eq!(g.sessions, expected);
            }
        }
        drop(held);
        for g in m.snapshot() {
            prop_assert_eq!(g.sessions, 0);
            prop_assert_eq!(g.memory_reserved_mb, 0);
        }
    }
}

/// Lines as ffmpeg 6..8 prints them (taken from bug reports and the sources), each with the
/// classification it must get.
#[test]
fn failures_are_classified_from_recorded_stderr() {
    let samples: &[(&str, Option<FaultKind>)] = &[
        (
            "[h264_nvenc @ 0x55d0c8a3c240] OpenEncodeSessionEx failed: out of memory (10): (no details)",
            Some(FaultKind::EncoderOpen),
        ),
        (
            "[h264_nvenc @ 0x5581] OpenEncodeSessionEx failed: incompatible client key (21): (no details)",
            Some(FaultKind::EncoderOpen),
        ),
        (
            "[h264_nvenc @ 0x1] No capable devices found",
            Some(FaultKind::EncoderOpen),
        ),
        (
            "[AVHWDeviceContext @ 0x55] cu->cuMemAlloc(&data, size) failed -> CUDA_ERROR_OUT_OF_MEMORY: out of memory",
            Some(FaultKind::OutOfMemory),
        ),
        (
            "[hevc_nvenc @ 0x7f] NV_ENC_ERR_OUT_OF_MEMORY",
            Some(FaultKind::OutOfMemory),
        ),
        (
            "[h264_qsv @ 0x5] Error during encoding: MFX_ERR_MEMORY_ALLOC",
            Some(FaultKind::OutOfMemory),
        ),
        (
            "[hwupload @ 0x56] Failed to allocate frame pool: out of memory",
            Some(FaultKind::OutOfMemory),
        ),
        (
            "[h264 @ 0x55] cu->cuCtxSynchronize() failed -> CUDA_ERROR_LAUNCH_FAILED: unspecified launch failure",
            Some(FaultKind::DeviceLost),
        ),
        (
            "[AVHWFramesContext @ 0x5] cu->cuMemcpy2DAsync failed -> CUDA_ERROR_ILLEGAL_ADDRESS: an illegal memory access was encountered",
            Some(FaultKind::DeviceLost),
        ),
        (
            "[h264_vaapi @ 0x5] Failed to sync surface 0x4: 1 (operation failed).",
            Some(FaultKind::DeviceLost),
        ),
        (
            "[hevc_qsv @ 0x5] Error during encoding: MFX_ERR_DEVICE_LOST",
            Some(FaultKind::DeviceLost),
        ),
        (
            "[AVHWDeviceContext @ 0x5] Cannot load libcuda.so.1",
            Some(FaultKind::DeviceOpen),
        ),
        (
            "Device creation failed: -542398533.",
            Some(FaultKind::DeviceOpen),
        ),
        (
            "[AVHWDeviceContext @ 0x5] Failed to initialise VAAPI connection: -1 (unknown libva error).",
            Some(FaultKind::EncoderOpen),
        ),
        // Not device errors.
        ("[mpegts @ 0x5] Packet corrupt (stream = 0, dts = 1).", None),
        (
            "[libx264 @ 0x5] Error setting option crf to value 99.",
            None,
        ),
        (
            "Error while decoding stream #0:0: Cannot allocate memory",
            None,
        ),
        ("[aac @ 0x5] out of memory in the bitstream writer", None),
        ("frame=  250 fps= 25 q=28.0 size=    1024kB", None),
    ];
    for (line, want) in samples {
        assert_eq!(gpu::classify_failure(line), *want, "{line}");
    }
}

/// A fake `nvidia-smi` that prints the usage CSV (with a field the driver does not support).
fn fake_nvidia_smi(dir: &std::path::Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("nvidia-smi");
    let script = "#!/bin/sh\n\
        case \"$1\" in --query-gpu=index,memory.used*) ;; *) exit 9 ;; esac\n\
        echo '0, 1234, 15360, 37, 12, [N/A]'\n\
        echo '1, 0, 24576, 0, 0, 0'\n";
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn the_usage_is_read_from_a_fake_nvidia_smi_and_sysfs() {
    let dir = std::env::temp_dir().join(format!("gmt-gpu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let smi = fake_nvidia_smi(&dir);
    // An amdgpu render node in a fake sysfs.
    let dev = dir.join("drm").join("renderD129").join("device");
    std::fs::create_dir_all(&dev).unwrap();
    std::fs::write(dev.join("mem_info_vram_used"), "536870912\n").unwrap();
    std::fs::write(dev.join("mem_info_vram_total"), "8589934592\n").unwrap();
    std::fs::write(dev.join("gpu_busy_percent"), "55\n").unwrap();
    let sources = UsageSources {
        nvidia_smi: smi,
        sysfs_drm: dir.join("drm"),
        timeout: Duration::from_secs(5),
    };
    let nodes = vec![
        "/dev/dri/renderD129".to_owned(),
        "/dev/dri/renderD130".to_owned(),
    ];
    // The fake script was just written: `ETXTBSY` is retried by the runner.
    let usage = gpu::poll_usage(&sources, true, &nodes);
    assert_eq!(usage.len(), 3, "{usage:?}");
    let (id, u) = &usage[0];
    assert_eq!(id, "nvidia:0");
    assert_eq!(u.memory_used_mb, Some(1234));
    assert_eq!(u.memory_total_mb, Some(15360));
    assert_eq!(u.utilization, Some(37.0));
    assert_eq!(u.encoder_utilization, Some(12.0));
    assert_eq!(u.decoder_utilization, None);
    assert_eq!(u.source, "nvidia-smi");
    let (id, u) = &usage[2];
    assert_eq!(id, "/dev/dri/renderD129");
    assert_eq!(u.memory_used_mb, Some(512));
    assert_eq!(u.memory_total_mb, Some(8192));
    assert_eq!(u.utilization, Some(55.0));
    assert_eq!(u.source, "sysfs");

    // Stored in the table; measured use limits the free memory of a device.
    let caps = testing::nvidia_capabilities(2, 15_360);
    let m = GpuManager::new();
    m.sync(&caps);
    m.set_usage(usage);
    let snap = m.snapshot();
    assert_eq!(snap[0].usage.as_ref().unwrap().memory_used_mb, Some(1234));
    assert!(snap[1].usage.is_some());

    // A missing tool gives nothing and does not fail.
    let none = gpu::poll_usage(
        &UsageSources {
            nvidia_smi: dir.join("missing"),
            sysfs_drm: dir.join("nothing"),
            timeout: Duration::from_secs(1),
        },
        true,
        &nodes,
    );
    assert!(none.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn usage_csv_rows_without_an_index_are_skipped() {
    let rows = gpu::parse_usage_csv("garbage\n2, [Not Supported], 8000, 1, 2, 3\n", 7);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "nvidia:2");
    assert_eq!(rows[0].1.memory_used_mb, None);
    assert_eq!(rows[0].1.at_ms, 7);
}

fn build_cmd(
    t: &ResolvedTranscoder,
    caps: &gammity_transcode::Capabilities,
    pipeline: Pipeline,
    facts: &gammity_transcode::SourceFacts,
) -> gammity_transcode::FfmpegCommand {
    let outputs: Vec<OutputTarget> = t
        .renditions
        .iter()
        .enumerate()
        .map(|(i, r)| OutputTarget {
            rendition: r.id.clone(),
            path: format!("/run/t/{i}.sock"),
            service_name: None,
            service_provider: None,
        })
        .collect();
    build(&BuildRequest {
        transcoder: t,
        capabilities: caps,
        source: facts,
        outputs: &outputs,
        pipeline,
    })
    .unwrap()
}
