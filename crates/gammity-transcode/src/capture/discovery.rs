//! Finding capture devices without opening them ourselves and without ioctl FFI.
//!
//! - **Video nodes** come from `/sys/class/video4linux/*` (the kernel's name for the device,
//!   the driver, the bus) and `/dev/v4l/by-id` and `/dev/v4l/by-path` (stable names); a node
//!   whose `index` is not 0 is a metadata node of the same device and is left out.
//! - **Formats and sizes** come from ffmpeg: `-f v4l2 -list_formats all -i <device>`. ffmpeg
//!   does not list frame rates, so the picker offers common rates instead.
//! - **ALSA capture devices** come from `ffmpeg -sources alsa`.
//! - A video node and an audio card behind the same USB device are paired (`audio_hint`): that
//!   is how a capture stick shows up (a video node and a sound card).
//!
//! A device a running input holds is listed as `in_use_by` and not probed (probing would open
//! it). The file system and the ffmpeg runs go through [`Roots`] and [`Runner`], so the parsers
//! and the whole listing are tested with recorded output and a fake tree.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::locks::DeviceLocks;

/// How long one ffmpeg listing may take before it is given up (a stuck driver).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(6);

/// One frame size a format offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FrameSize {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// One pixel format or compression of a video device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VideoFormat {
    /// `raw` or `compressed`.
    pub kind: String,
    /// ffmpeg's name: `yuyv422`, `nv12`, `mjpeg`, `h264`.
    pub name: String,
    /// The `format` of a capture input that asks for it (`yuyv`, `nv12`, `mjpeg`, `h264`),
    /// `null` for a format gammity has no setting for.
    pub config_format: Option<String>,
    /// The driver's description (`YUYV 4:2:2`, `Motion-JPEG`).
    pub description: String,
    /// The driver converts to this format in software.
    pub emulated: bool,
    /// The frame sizes of the device for this format.
    pub sizes: Vec<FrameSize>,
    /// The device takes any size in this range, in steps (`min_width`, `max_width`,
    /// `step_width`, ...); `sizes` is empty then.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stepwise: Option<Stepwise>,
}

/// A continuous range of frame sizes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Stepwise {
    /// Smallest width.
    pub min_width: u32,
    /// Largest width.
    pub max_width: u32,
    /// Width step.
    pub step_width: u32,
    /// Smallest height.
    pub min_height: u32,
    /// Largest height.
    pub max_height: u32,
    /// Height step.
    pub step_height: u32,
}

/// A V4L2 video device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VideoDevice {
    /// The device node, `/dev/video0`.
    pub path: String,
    /// The kernel's name for the device (`HD Pro Webcam C920`).
    pub name: String,
    /// The kernel driver (`uvcvideo`, `v4l2 loopback`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub driver: Option<String>,
    /// The bus the device sits on, `usb:1-2` or `pci:0000:03:00.0`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub bus: Option<String>,
    /// Stable names below `/dev/v4l/by-id`; prefer one of these as `video_device`.
    pub by_id: Vec<String>,
    /// Stable names below `/dev/v4l/by-path`.
    pub by_path: Vec<String>,
    /// The formats and sizes; empty when the device is in use or could not be listed.
    pub formats: Vec<VideoFormat>,
    /// The input that holds the device right now (`stream/input`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub in_use_by: Option<String>,
    /// Why the formats could not be listed (`Permission denied`, busy by another program, ...).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// The ALSA device of the sound card behind the same USB device, a good `audio_device`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub audio_hint: Option<String>,
}

/// An ALSA capture device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AudioDevice {
    /// The ALSA name to put in `audio_device`.
    pub name: String,
    /// ffmpeg's description (`USB Audio Device, USB Audio`).
    pub description: String,
    /// The input that holds the device right now.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub in_use_by: Option<String>,
}

/// The listing `GET /api/v1/capture/devices` returns.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct CaptureDevices {
    /// Capture devices exist on this platform (Linux).
    pub supported: bool,
    /// ffmpeg was found; without it only the names are listed.
    pub ffmpeg: bool,
    /// The video devices.
    pub video: Vec<VideoDevice>,
    /// The ALSA capture devices.
    pub audio: Vec<AudioDevice>,
    /// Things that went wrong while listing (ffmpeg without ALSA, a device that timed out).
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------------------
// Parsing ffmpeg's listings.

/// Parses the output of `ffmpeg -f v4l2 -list_formats all -i <device>` (stderr).
#[must_use]
pub fn parse_list_formats(text: &str) -> Vec<VideoFormat> {
    text.lines().filter_map(parse_format_line).collect()
}

fn parse_format_line(line: &str) -> Option<VideoFormat> {
    // Drop the `[video4linux2,v4l2 @ 0x...] ` prefix.
    let line = match line.find("] ") {
        Some(i) if line.trim_start().starts_with('[') => &line[i + 2..],
        _ => line,
    };
    let t = line.trim_start();
    let (kind, rest) = if let Some(r) = t.strip_prefix("Raw") {
        ("raw", r)
    } else {
        ("compressed", t.strip_prefix("Compressed")?)
    };
    let rest = rest.trim_start().strip_prefix(':')?;
    // `name : description : [Emulated :] sizes`. The description may hold colons (`4:2:2`) but
    // never a space before one.
    let mut parts = rest.split(" :");
    let name = parts.next()?.trim().to_owned();
    let description = parts.next()?.trim().to_owned();
    let mut emulated = false;
    let mut tail = String::new();
    for part in parts {
        if part.trim() == "Emulated" {
            emulated = true;
        } else {
            tail.push_str(part);
            tail.push(' ');
        }
    }
    let (sizes, stepwise) = parse_sizes(&tail);
    let config_format = match (kind, name.as_str()) {
        ("raw", "yuyv422") => Some("yuyv"),
        ("raw", "nv12") => Some("nv12"),
        ("compressed", "mjpeg") => Some("mjpeg"),
        ("compressed", "h264") => Some("h264"),
        _ => None,
    }
    .map(str::to_owned);
    Some(VideoFormat {
        kind: kind.to_owned(),
        name,
        config_format,
        description,
        emulated,
        sizes,
        stepwise,
    })
}

/// `640x480 1280x720` and the stepwise form `{160-1920, 16}x{120-1080, 8}`.
fn parse_sizes(text: &str) -> (Vec<FrameSize>, Option<Stepwise>) {
    let mut sizes = Vec::new();
    let mut stepwise = None;
    for word in text.split_whitespace() {
        if let Some(s) = parse_stepwise(word, text) {
            stepwise = Some(s);
            break;
        }
        if let Some((w, h)) = word.split_once('x')
            && let (Ok(w), Ok(h)) = (w.parse(), h.parse())
        {
            sizes.push(FrameSize {
                width: w,
                height: h,
            });
        }
    }
    (sizes, stepwise)
}

/// `{min-max, step}x{min-max, step}` (ffmpeg writes the `, ` inside, so the word split cuts it;
/// the whole text is searched from the word that opens it).
fn parse_stepwise(word: &str, text: &str) -> Option<Stepwise> {
    if !word.starts_with('{') {
        return None;
    }
    let from = text.find(word)?;
    let body = &text[from..];
    let numbers: Vec<u32> = body
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    let [min_w, max_w, step_w, min_h, max_h, step_h, ..] = numbers[..] else {
        return None;
    };
    Some(Stepwise {
        min_width: min_w,
        max_width: max_w,
        step_width: step_w,
        min_height: min_h,
        max_height: max_h,
        step_height: step_h,
    })
}

/// Parses the output of `ffmpeg -sources alsa` (stdout): `* default [Description]` and
/// `  hw:CARD=Device,DEV=0 [USB Audio Device, USB Audio]`.
#[must_use]
pub fn parse_alsa_sources(text: &str) -> Vec<AudioDevice> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_start_matches(['*', ' ']).trim_end();
            let (name, rest) = line.split_once(' ')?;
            let description = rest.strip_prefix('[')?.strip_suffix(']')?;
            // The header line (`Auto-detected sources for alsa:`) has no bracket.
            Some(AudioDevice {
                name: name.to_owned(),
                description: description.to_owned(),
                in_use_by: None,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// The file system.

/// Where sysfs and `/dev` are; tests point it at a fake tree.
#[derive(Debug, Clone)]
pub struct Roots {
    /// `/sys`.
    pub sys: PathBuf,
    /// `/dev`.
    pub dev: PathBuf,
}

impl Default for Roots {
    fn default() -> Self {
        Self {
            sys: PathBuf::from("/sys"),
            dev: PathBuf::from("/dev"),
        }
    }
}

fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// The sort key of `videoN`: numeric, so `video10` follows `video9`.
fn node_number(name: &str) -> Option<u32> {
    name.strip_prefix("video")?.parse().ok()
}

/// `usb:1-2` or `pci:0000:03:00.0` out of a resolved sysfs device path.
fn bus_of(resolved: &Path) -> Option<String> {
    let names: Vec<String> = resolved
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
        .collect();
    // USB devices are `<bus>-<port>[.<port>...]`, their interfaces add `:<config>.<iface>`.
    if let Some(usb) = names.iter().rev().find(|n| {
        !n.contains(':')
            && n.split_once('-').is_some_and(|(b, p)| {
                b.bytes().all(|c| c.is_ascii_digit())
                    && !b.is_empty()
                    && p.bytes().all(|c| c.is_ascii_digit() || c == b'.')
                    && !p.is_empty()
            })
    }) {
        return Some(format!("usb:{usb}"));
    }
    names
        .iter()
        .rev()
        .find(|n| {
            n.len() == 12
                && n.as_bytes().get(4) == Some(&b':')
                && n.as_bytes().get(7) == Some(&b':')
                && n.as_bytes().get(10) == Some(&b'.')
        })
        .map(|pci| format!("pci:{pci}"))
}

/// One video node as sysfs shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoNode {
    /// `/dev/videoN`.
    pub path: String,
    /// The kernel name.
    pub name: String,
    /// The driver.
    pub driver: Option<String>,
    /// The bus.
    pub bus: Option<String>,
    /// Stable names below by-id.
    pub by_id: Vec<String>,
    /// Stable names below by-path.
    pub by_path: Vec<String>,
}

/// Lists the video capture nodes: every `videoN` of sysfs whose `index` is 0.
#[must_use]
pub fn scan_video_nodes(roots: &Roots) -> Vec<VideoNode> {
    let class = roots.sys.join("class/video4linux");
    let Ok(entries) = std::fs::read_dir(&class) else {
        return Vec::new();
    };
    let mut nodes: BTreeMap<u32, VideoNode> = BTreeMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(n) = node_number(&name) else {
            continue;
        };
        let dir = entry.path();
        // The metadata node of a UVC device has index 1; only index 0 can capture.
        if read_trim(&dir.join("index")).is_some_and(|i| i != "0") {
            continue;
        }
        let device = dir.join("device");
        let resolved = std::fs::canonicalize(&device).ok();
        let driver = std::fs::read_link(device.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()));
        let path = roots.dev.join(&name).display().to_string();
        nodes.insert(
            n,
            VideoNode {
                by_id: symlinks_to(&roots.dev.join("v4l/by-id"), &roots.dev.join(&name)),
                by_path: symlinks_to(&roots.dev.join("v4l/by-path"), &roots.dev.join(&name)),
                name: read_trim(&dir.join("name")).unwrap_or_else(|| name.clone()),
                driver,
                bus: resolved.as_deref().and_then(bus_of),
                path,
            },
        );
    }
    nodes.into_values().collect()
}

/// What is known about one configured device path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Identity {
    /// The node the path resolves to, when it differs from the path (a by-id symlink).
    pub resolved: Option<String>,
    /// The kernel's name for the device.
    pub name: Option<String>,
}

/// The identity of the device at `path` on this host.
#[must_use]
pub fn device_identity(path: &str) -> Identity {
    device_identity_in(&Roots::default(), path)
}

/// [`device_identity`] with the roots as a parameter.
#[must_use]
pub fn device_identity_in(roots: &Roots, path: &str) -> Identity {
    let Ok(resolved) = std::fs::canonicalize(path) else {
        return Identity::default();
    };
    let name = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|node| read_trim(&roots.sys.join("class/video4linux").join(node).join("name")));
    let shown = resolved.display().to_string();
    Identity {
        resolved: (shown != path).then_some(shown),
        name,
    }
}

/// The entries of `dir` that are symlinks resolving to `target`, as full paths.
fn symlinks_to(dir: &Path, target: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let target = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let mut out: Vec<String> = entries
        .flatten()
        .filter(|e| std::fs::canonicalize(e.path()).is_ok_and(|p| p == target))
        .map(|e| e.path().display().to_string())
        .collect();
    out.sort();
    out
}

/// The sound cards of `/sys/class/sound` as `(bus, ALSA name)`: the name is
/// `hw:CARD=<id>,DEV=0`.
#[must_use]
pub fn scan_sound_cards(roots: &Roots) -> Vec<(String, String)> {
    let class = roots.sys.join("class/sound");
    let Ok(entries) = std::fs::read_dir(&class) else {
        return Vec::new();
    };
    let mut cards: Vec<(String, String)> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.strip_prefix("card")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
        })
        .filter_map(|e| {
            let dir = e.path();
            let id = read_trim(&dir.join("id"))?;
            let resolved = std::fs::canonicalize(dir.join("device")).ok()?;
            Some((bus_of(&resolved)?, format!("hw:CARD={id},DEV=0")))
        })
        .collect();
    cards.sort();
    cards
}

// ---------------------------------------------------------------------------------------
// Running ffmpeg.

/// What a probe run printed.
#[derive(Debug, Clone, Default)]
pub struct RunOutput {
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// Runs the ffmpeg listings.
#[async_trait]
pub trait Runner: Send + Sync {
    /// Runs `program args...` and returns what it printed, whatever its exit status (ffmpeg
    /// exits non-zero after a listing).
    ///
    /// # Errors
    /// A message when the process could not run or did not finish in `timeout`.
    async fn run(
        &self,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<RunOutput, String>;
}

/// Runs real processes.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessRunner;

#[async_trait]
impl Runner for ProcessRunner {
    async fn run(
        &self,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<RunOutput, String> {
        let child = tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(timeout, child).await {
            Err(_) => Err(format!("timed out after {} s", timeout.as_secs())),
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(out)) => Ok(RunOutput {
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            }),
        }
    }
}

/// The arguments that list the formats of one device.
#[must_use]
pub fn list_formats_args(device: &str) -> Vec<String> {
    [
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "info",
        "-f",
        "v4l2",
        "-list_formats",
        "all",
        "-i",
        device,
    ]
    .map(String::from)
    .to_vec()
}

/// The arguments that list the ALSA capture devices.
#[must_use]
pub fn list_alsa_args() -> Vec<String> {
    ["-hide_banner", "-nostdin", "-sources", "alsa"]
        .map(String::from)
        .to_vec()
}

/// The error line of a failed listing: the last line that names the device and a reason.
fn probe_error(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| {
            let lower = l.to_ascii_lowercase();
            lower.contains("permission denied")
                || lower.contains("busy")
                || lower.contains("no such")
                || lower.contains("cannot open")
                || lower.contains("not a video capture")
                || lower.contains("inappropriate ioctl")
        })
        .map(|l| l.rsplit("] ").next().unwrap_or(l).to_owned())
}

/// Everything a listing needs.
pub struct Probe<'a> {
    /// Where sysfs and `/dev` are.
    pub roots: &'a Roots,
    /// ffmpeg, if it was found.
    pub ffmpeg: Option<&'a Path>,
    /// How to run it.
    pub runner: &'a dyn Runner,
    /// The devices the running inputs hold.
    pub locks: &'a DeviceLocks,
    /// Capture devices exist on this platform (`cfg!(target_os = "linux")`).
    pub supported: bool,
}

impl std::fmt::Debug for Probe<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Probe")
            .field("roots", &self.roots)
            .field("ffmpeg", &self.ffmpeg)
            .finish_non_exhaustive()
    }
}

/// Lists the capture devices of this host.
pub async fn discover(probe: &Probe<'_>) -> CaptureDevices {
    let mut out = CaptureDevices {
        supported: probe.supported,
        ffmpeg: probe.ffmpeg.is_some(),
        ..CaptureDevices::default()
    };
    if !out.supported {
        out.warnings
            .push("capture devices need Linux (V4L2 and ALSA)".to_owned());
        return out;
    }
    let held = probe.locks.held();
    let sound = scan_sound_cards(probe.roots);
    for node in scan_video_nodes(probe.roots) {
        let in_use_by = held
            .iter()
            .find(|(device, _)| {
                std::fs::canonicalize(&node.path).is_ok_and(|p| p.display().to_string() == *device)
                    || *device == node.path
            })
            .map(|(_, owner)| owner.clone());
        let audio_hint = node.bus.as_ref().and_then(|bus| {
            sound
                .iter()
                .find(|(b, _)| b == bus)
                .map(|(_, name)| name.clone())
        });
        let mut device = VideoDevice {
            path: node.path.clone(),
            name: node.name,
            driver: node.driver,
            bus: node.bus,
            by_id: node.by_id,
            by_path: node.by_path,
            formats: Vec::new(),
            in_use_by,
            error: None,
            audio_hint,
        };
        if device.in_use_by.is_none()
            && let Some(ffmpeg) = probe.ffmpeg
        {
            match probe
                .runner
                .run(ffmpeg, &list_formats_args(&node.path), PROBE_TIMEOUT)
                .await
            {
                Ok(run) => {
                    device.formats = parse_list_formats(&run.stderr);
                    if device.formats.is_empty() {
                        device.error = probe_error(&run.stderr);
                    }
                }
                Err(e) => {
                    out.warnings.push(format!("{}: {e}", node.path));
                    device.error = Some(e);
                }
            }
        }
        out.video.push(device);
    }
    if let Some(ffmpeg) = probe.ffmpeg {
        match probe
            .runner
            .run(ffmpeg, &list_alsa_args(), PROBE_TIMEOUT)
            .await
        {
            Ok(run) => {
                out.audio = parse_alsa_sources(&run.stdout);
                if out.audio.is_empty() {
                    let text = format!("{}{}", run.stdout, run.stderr);
                    let lower = text.to_ascii_lowercase();
                    if lower.contains("unknown device") || lower.contains("not found") {
                        out.warnings
                            .push("this ffmpeg was built without ALSA support".to_owned());
                    }
                }
            }
            Err(e) => out.warnings.push(format!("ALSA: {e}")),
        }
    } else {
        out.warnings
            .push("ffmpeg was not found: formats and ALSA devices are not listed".to_owned());
    }
    let held_audio: Vec<(String, String)> = held;
    for device in &mut out.audio {
        device.in_use_by = held_audio
            .iter()
            .find(|(d, _)| *d == device.name)
            .map(|(_, o)| o.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMATS: &str = include_str!("../../tests/fixtures/capture/list-formats-c920.txt");
    const ALSA: &str = include_str!("../../tests/fixtures/capture/sources-alsa.txt");

    #[test]
    fn formats_are_read_with_sizes_and_config_names() {
        let formats = parse_list_formats(FORMATS);
        let names: Vec<_> = formats.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["yuyv422", "nv12", "h264", "mjpeg"]);
        let yuyv = &formats[0];
        assert_eq!(yuyv.kind, "raw");
        assert_eq!(yuyv.description, "YUYV 4:2:2");
        assert_eq!(yuyv.config_format.as_deref(), Some("yuyv"));
        assert_eq!(yuyv.sizes.len(), 4);
        assert_eq!(
            yuyv.sizes[0],
            FrameSize {
                width: 640,
                height: 480
            }
        );
        let h264 = &formats[2];
        assert_eq!(h264.kind, "compressed");
        assert_eq!(h264.config_format.as_deref(), Some("h264"));
        let mjpeg = &formats[3];
        assert_eq!(
            mjpeg.sizes.last().map(|s| (s.width, s.height)),
            Some((1920, 1080))
        );
        assert!(formats.iter().all(|f| !f.emulated));
    }

    #[test]
    fn emulated_and_stepwise_formats() {
        let text = "[video4linux2,v4l2 @ 0x1] Raw       :       rgb24 :           RGB3 (24 bits) : Emulated : {160-1920, 16}x{120-1080, 8}\n\
                    [video4linux2,v4l2 @ 0x1] Compressed:      mjpeg :  Motion-JPEG : 1280x720\n\
                    [video4linux2,v4l2 @ 0x1] Raw       : Unsupported :          Some weird format : 320x240\n\
                    unrelated line\n";
        let formats = parse_list_formats(text);
        assert_eq!(formats.len(), 3);
        assert!(formats[0].emulated);
        assert!(formats[0].sizes.is_empty());
        assert_eq!(
            formats[0].stepwise,
            Some(Stepwise {
                min_width: 160,
                max_width: 1920,
                step_width: 16,
                min_height: 120,
                max_height: 1080,
                step_height: 8
            })
        );
        assert_eq!(formats[0].config_format, None);
        assert_eq!(formats[2].config_format, None);
    }

    #[test]
    fn alsa_sources_skip_the_header() {
        let devices = parse_alsa_sources(ALSA);
        let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "default",
                "sysdefault:CARD=PCH",
                "hw:CARD=PCH,DEV=0",
                "hw:CARD=Link,DEV=0",
                "plughw:CARD=Link,DEV=0"
            ]
        );
        assert_eq!(devices[3].description, "Cam Link 4K, USB Audio");
    }

    #[test]
    fn no_devices_is_an_empty_listing() {
        assert!(parse_list_formats("").is_empty());
        assert!(parse_list_formats("/dev/video9: No such file or directory").is_empty());
        assert!(parse_alsa_sources("").is_empty());
        assert!(parse_alsa_sources("Device not found\n").is_empty());
    }
}
