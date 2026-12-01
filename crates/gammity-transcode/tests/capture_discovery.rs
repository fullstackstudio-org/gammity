//! Device discovery on a fake sysfs/dev tree with recorded ffmpeg output (AD-74): no devices,
//! no ffmpeg and no Linux needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use gammity_transcode::capture::discovery::{
    CaptureDevices, Probe, Roots, RunOutput, Runner, discover, scan_sound_cards, scan_video_nodes,
};
use gammity_transcode::capture::locks::DeviceLocks;

const FORMATS: &str = include_str!("fixtures/capture/list-formats-c920.txt");
const ALSA: &str = include_str!("fixtures/capture/sources-alsa.txt");

/// Answers the two listings with the recorded output and remembers what it was asked.
#[derive(Default)]
struct Recorded {
    asked: std::sync::Mutex<Vec<String>>,
    alsa_missing: bool,
}

#[async_trait]
impl Runner for Recorded {
    async fn run(
        &self,
        _program: &Path,
        args: &[String],
        _timeout: Duration,
    ) -> Result<RunOutput, String> {
        self.asked.lock().unwrap().push(args.join(" "));
        if args.iter().any(|a| a == "alsa") {
            return Ok(if self.alsa_missing {
                RunOutput {
                    stdout: String::new(),
                    stderr: "Unknown device 'alsa'\n".into(),
                }
            } else {
                RunOutput {
                    stdout: ALSA.into(),
                    stderr: String::new(),
                }
            });
        }
        let device = args.last().cloned().unwrap_or_default();
        if device.ends_with("video2") {
            return Ok(RunOutput {
                stdout: String::new(),
                stderr: "[video4linux2,v4l2 @ 0x1] Cannot open video device /dev/video2: Permission denied\n".into(),
            });
        }
        Ok(RunOutput {
            stdout: String::new(),
            stderr: FORMATS.into(),
        })
    }
}

fn tree(name: &str) -> (Roots, PathBuf) {
    let root = std::env::temp_dir().join(format!("gammity-disc-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let sys = root.join("sys");
    let dev = root.join("dev");
    let usb = sys.join("devices/pci0000:00/0000:00:14.0/usb1/1-2");
    let pci = sys.join("devices/pci0000:00/0000:03:00.0");
    for dir in [
        usb.join("1-2:1.0"),
        usb.join("1-2:1.1"),
        usb.join("1-2:1.2"),
        pci.clone(),
        sys.join("class/video4linux/video0"),
        sys.join("class/video4linux/video1"),
        sys.join("class/video4linux/video2"),
        sys.join("class/video4linux/video10"),
        sys.join("class/sound/card1"),
        sys.join("class/sound/card0"),
        sys.join("class/sound/controlC1"),
        dev.join("v4l/by-id"),
        dev.join("v4l/by-path"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let video = |n: &str, name: &str, index: &str, device: &Path| {
        let dir = sys.join("class/video4linux").join(n);
        std::fs::write(dir.join("name"), format!("{name}\n")).unwrap();
        std::fs::write(dir.join("index"), format!("{index}\n")).unwrap();
        symlink(device, dir.join("device")).unwrap();
        std::fs::write(dev.join(n), b"").unwrap();
    };
    video("video0", "HD Pro Webcam C920", "0", &usb.join("1-2:1.0"));
    // The metadata node of the same camera.
    video("video1", "HD Pro Webcam C920", "1", &usb.join("1-2:1.0"));
    video("video2", "Some PCIe grabber", "0", &pci);
    video("video10", "Loopback", "0", &pci);
    symlink(
        usb.join("1-2:1.0/../../../../../bus/usb/drivers/uvcvideo"),
        usb.join("1-2:1.0/driver"),
    )
    .unwrap();
    symlink(
        "../../video0",
        dev.join("v4l/by-id/usb-046d_HD_Pro_Webcam_C920-video-index0"),
    )
    .unwrap();
    symlink(
        "../../video0",
        dev.join("v4l/by-path/pci-0000:00:14.0-usb-0:2:1.0-video-index0"),
    )
    .unwrap();
    // The sound card of the same USB device, and the onboard one on the PCI bus.
    std::fs::write(sys.join("class/sound/card1/id"), "Link\n").unwrap();
    symlink(usb.join("1-2:1.1"), sys.join("class/sound/card1/device")).unwrap();
    std::fs::write(sys.join("class/sound/card0/id"), "PCH\n").unwrap();
    symlink(&pci, sys.join("class/sound/card0/device")).unwrap();
    (Roots { sys, dev }, root)
}

#[test]
fn video_nodes_come_from_sysfs_without_the_metadata_nodes() {
    let (roots, root) = tree("nodes");
    let nodes = scan_video_nodes(&roots);
    let paths: Vec<_> = nodes
        .iter()
        .map(|n| n.path.rsplit('/').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        paths,
        ["video0", "video2", "video10"],
        "numeric order, no index 1"
    );
    let cam = &nodes[0];
    assert_eq!(cam.name, "HD Pro Webcam C920");
    assert_eq!(cam.driver.as_deref(), Some("uvcvideo"));
    assert_eq!(cam.bus.as_deref(), Some("usb:1-2"));
    assert_eq!(cam.by_id.len(), 1);
    assert!(cam.by_id[0].ends_with("usb-046d_HD_Pro_Webcam_C920-video-index0"));
    assert_eq!(cam.by_path.len(), 1);
    assert_eq!(nodes[1].bus.as_deref(), Some("pci:0000:03:00.0"));
    assert!(nodes[1].by_id.is_empty());
    let cards = scan_sound_cards(&roots);
    assert!(cards.contains(&("usb:1-2".to_owned(), "hw:CARD=Link,DEV=0".to_owned())));
    assert!(cards.contains(&(
        "pci:0000:03:00.0".to_owned(),
        "hw:CARD=PCH,DEV=0".to_owned()
    )));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_listing_pairs_the_video_node_with_the_sound_card_and_probes_the_formats() {
    let (roots, root) = tree("listing");
    let runner = Recorded::default();
    let locks = DeviceLocks::default();
    let ffmpeg = PathBuf::from("/fake/ffmpeg");
    let devices = discover(&Probe {
        roots: &roots,
        ffmpeg: Some(&ffmpeg),
        runner: &runner,
        locks: &locks,
        supported: true,
    })
    .await;
    assert!(devices.supported && devices.ffmpeg);
    assert_eq!(devices.video.len(), 3);
    let cam = &devices.video[0];
    assert_eq!(cam.audio_hint.as_deref(), Some("hw:CARD=Link,DEV=0"));
    let names: Vec<_> = cam.formats.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["yuyv422", "nv12", "h264", "mjpeg"]);
    // A device ffmpeg cannot open says why, and keeps its place in the list.
    let grabber = &devices.video[1];
    assert!(grabber.formats.is_empty());
    assert!(
        grabber
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Permission denied"),
        "{grabber:?}"
    );
    // The PCI grabber shares a bus with the onboard card: that is the card's hint, and the
    // pairing is by bus only, so it is the listing's business to offer, not to guess more.
    assert_eq!(grabber.audio_hint.as_deref(), Some("hw:CARD=PCH,DEV=0"));
    assert_eq!(devices.audio.len(), 5);
    assert!(devices.warnings.is_empty(), "{:?}", devices.warnings);
    let asked = runner.asked.lock().unwrap().clone();
    assert!(
        asked
            .iter()
            .any(|a| a.contains("-f v4l2 -list_formats all -i") && a.ends_with("video0")),
        "{asked:?}"
    );
    assert!(
        asked.iter().any(|a| a.contains("-sources alsa")),
        "{asked:?}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_device_a_running_input_holds_is_not_opened_again() {
    let (roots, root) = tree("held");
    let runner = Recorded::default();
    let locks = DeviceLocks::default();
    let video0 = roots.dev.join("video0").display().to_string();
    let _held = locks
        .acquire(
            "cam/usb",
            &[
                DeviceLocks::video_key(&video0),
                DeviceLocks::audio_key("hw:CARD=Link,DEV=0"),
            ],
        )
        .unwrap();
    let ffmpeg = PathBuf::from("/fake/ffmpeg");
    let devices = discover(&Probe {
        roots: &roots,
        ffmpeg: Some(&ffmpeg),
        runner: &runner,
        locks: &locks,
        supported: true,
    })
    .await;
    let cam = &devices.video[0];
    assert_eq!(cam.in_use_by.as_deref(), Some("cam/usb"));
    assert!(cam.formats.is_empty() && cam.error.is_none());
    assert!(
        !runner
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|a| a.ends_with("video0")),
        "the held device must not be probed"
    );
    let link = devices
        .audio
        .iter()
        .find(|a| a.name == "hw:CARD=Link,DEV=0")
        .unwrap();
    assert_eq!(link.in_use_by.as_deref(), Some("cam/usb"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn without_ffmpeg_or_alsa_the_names_are_still_listed() {
    let (roots, root) = tree("noffmpeg");
    let locks = DeviceLocks::default();
    let runner = Recorded::default();
    let devices = discover(&Probe {
        roots: &roots,
        ffmpeg: None,
        runner: &runner,
        locks: &locks,
        supported: true,
    })
    .await;
    assert!(!devices.ffmpeg);
    assert_eq!(devices.video.len(), 3);
    assert!(devices.video.iter().all(|v| v.formats.is_empty()));
    assert!(
        devices
            .warnings
            .iter()
            .any(|w| w.contains("ffmpeg was not found"))
    );
    assert!(runner.asked.lock().unwrap().is_empty());

    let runner = Recorded {
        alsa_missing: true,
        ..Recorded::default()
    };
    let ffmpeg = PathBuf::from("/fake/ffmpeg");
    let devices = discover(&Probe {
        roots: &roots,
        ffmpeg: Some(&ffmpeg),
        runner: &runner,
        locks: &locks,
        supported: true,
    })
    .await;
    assert!(devices.audio.is_empty());
    assert!(
        devices.warnings.iter().any(|w| w.contains("without ALSA")),
        "{:?}",
        devices.warnings
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn another_platform_lists_nothing_and_says_why() {
    let (roots, root) = tree("platform");
    let locks = DeviceLocks::default();
    let runner = Recorded::default();
    let devices: CaptureDevices = discover(&Probe {
        roots: &roots,
        ffmpeg: None,
        runner: &runner,
        locks: &locks,
        supported: false,
    })
    .await;
    assert!(!devices.supported);
    assert!(devices.video.is_empty() && devices.audio.is_empty());
    assert_eq!(devices.warnings.len(), 1);
    let _ = std::fs::remove_dir_all(root);
}
