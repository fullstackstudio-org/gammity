//! GPU and transcoding checks: ffmpeg, the encoders, the NVIDIA driver and card, VAAPI.
//!
//! ffmpeg and the GPUs come from the capability probe the transcoding page already runs
//! (`gammity_transcode::Capabilities`), the driver and card names from `/proc/driver/nvidia` and
//! the render nodes from `/dev/dri` and `/sys/class/drm`, so nothing here starts a process.

use std::fs::OpenOptions;
use std::io::ErrorKind;

use gammity_transcode::{Capabilities, GpuVendor};

use super::{Check, CheckCategory, CheckStatus, Context, DOCS_TRANSCODING, Fix};
use crate::doctor::net::Host;

const GPU: CheckCategory = CheckCategory::Gpu;

/// The oldest ffmpeg gammity is documented to work with: enhanced RTMP (HEVC in RTMP) needs 6.1,
/// and the transcoding command lines are built against the 8.0 options. Older builds lack
/// filters and encoder options the pipelines use (`docs/transcoding.md`, "Requirements").
pub const MIN_FFMPEG: (u32, u32) = (6, 1);
/// The oldest NVIDIA driver branch recommended for NVENC with the ffmpeg gammity targets
/// (`docs/transcoding.md`, "Requirements"). Older drivers lack NVENC API versions that current
/// ffmpeg builds ask for, and their session limit is lower.
pub const MIN_NVIDIA_DRIVER: u32 = 535;
/// The number of concurrent NVENC sessions the driver allows on a consumer (GeForce) card.
pub const NVENC_STOCK_SESSIONS: u32 = 8;
/// The community patch that removes that limit. A third-party project, not endorsed by gammity.
pub const NVIDIA_PATCH: &str = "https://github.com/keylase/nvidia-patch";

pub(super) fn checks(ctx: &Context) -> Vec<Check> {
    let caps = ctx.server.capabilities.as_ref();
    let mut out = vec![ffmpeg(caps), encoders(caps)];
    out.push(nvidia_driver(&ctx.host, caps));
    if let Some(c) = nvidia_sessions(ctx) {
        out.push(c);
    }
    out.push(vaapi(&ctx.host));
    out
}

/// `(major, minor)` of an ffmpeg version such as `8.0.1`, `6.1.1-3ubuntu5` or `n7.1`.
fn parse_ffmpeg_version(v: &str) -> Option<(u32, u32)> {
    let v = v.trim().trim_start_matches(['n', 'N']);
    let mut parts = v.split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    Some((major, minor))
}

fn ffmpeg(caps: Option<&Capabilities>) -> Check {
    let id = "gpu.ffmpeg";
    let title = "ffmpeg";
    let Some(caps) = caps else {
        return Check::unknown(id, GPU, title, "the capability probe has not run");
    };
    let detail = "ffmpeg makes the stream previews, runs the transcoders and reads capture \
                  inputs. A restreamer that only passes streams through does not need it.";
    let info = &caps.ffmpeg;
    let recommended = format!(
        "{}.{} or newer (8.x is what gammity is tested with)",
        MIN_FFMPEG.0, MIN_FFMPEG.1
    );
    let (Some(path), Some(version)) = (&info.path, &info.version) else {
        let why = info
            .error
            .clone()
            .unwrap_or_else(|| "ffmpeg was not found".to_owned());
        return Check::new(id, GPU, title, CheckStatus::Info, why)
            .recommended(recommended)
            .detail(detail)
            .fix(
                Fix::command(
                    "Install ffmpeg, or set `settings.ffmpeg_path`. gammity finds it again without a restart.",
                    "sudo apt install ffmpeg",
                )
                .docs(DOCS_TRANSCODING),
            );
    };
    let current = format!("{version} at {path}");
    match parse_ffmpeg_version(version) {
        Some(v) if v < MIN_FFMPEG => Check::new(id, GPU, title, CheckStatus::Warn, current)
            .recommended(recommended)
            .detail(format!(
                "{detail} This build is older than the minimum: filters and encoder options of \
                 the transcoding pipelines are missing."
            ))
            .fix(
                Fix::text(
                    "Install a newer ffmpeg (a static build, your distribution's newer release, or \
                     a PPA) and point `settings.ffmpeg_path` at it.",
                )
                .docs(DOCS_TRANSCODING),
            ),
        Some(_) => Check::new(id, GPU, title, CheckStatus::Ok, current)
            .recommended(recommended)
            .detail(detail),
        None => Check::new(
            id,
            GPU,
            title,
            CheckStatus::Info,
            format!("{current} (the version cannot be compared)"),
        )
        .recommended(recommended)
        .detail(detail),
    }
}

/// The encoders worth naming, in the order they are shown.
const KEY_ENCODERS: &[&str] = &[
    "libx264",
    "libx265",
    "libsvtav1",
    "h264_nvenc",
    "hevc_nvenc",
    "av1_nvenc",
    "h264_vaapi",
    "hevc_vaapi",
    "av1_vaapi",
    "h264_qsv",
    "hevc_qsv",
    "av1_qsv",
    "h264_amf",
    "hevc_amf",
];

fn encoders(caps: Option<&Capabilities>) -> Check {
    let id = "gpu.encoders";
    let title = "Video encoders";
    let Some(caps) = caps else {
        return Check::unknown(id, GPU, title, "the capability probe has not run");
    };
    if caps.ffmpeg.path.is_none() {
        return Check::unknown(id, GPU, title, "ffmpeg was not found");
    }
    let has = |name: &str| caps.has_encoder(name);
    let found: Vec<&str> = KEY_ENCODERS.iter().copied().filter(|e| has(e)).collect();
    let current = if found.is_empty() {
        "none of the usual video encoders".to_owned()
    } else {
        found.join(", ")
    };
    let detail = "Transcoding needs at least a software H.264 encoder. A GPU is only used when \
                  this ffmpeg build has the encoder of its family (`*_nvenc`, `*_vaapi`, \
                  `*_qsv`, `*_amf`).";
    if !has("libx264") {
        return Check::new(id, GPU, title, CheckStatus::Warn, current)
            .recommended("libx264 (software) and the encoder family of every GPU")
            .detail(detail)
            .fix(
                Fix::text(
                    "Install an ffmpeg build with libx264 (most distribution packages have it).",
                )
                .docs(DOCS_TRANSCODING),
            );
    }
    // A GPU the probe found whose family this ffmpeg cannot encode with.
    let missing: Vec<&str> = caps
        .devices
        .iter()
        .filter_map(|d| {
            let (family, suffix) = match d.vendor {
                GpuVendor::Nvidia => ("NVIDIA", "_nvenc"),
                GpuVendor::Intel => ("Intel", "_qsv"),
                GpuVendor::Amd => ("AMD", "_amf"),
                GpuVendor::Other => return None,
            };
            let vaapi_ok = matches!(d.vendor, GpuVendor::Intel | GpuVendor::Amd)
                && caps.encoders.iter().any(|e| e.name.ends_with("_vaapi"));
            let ok = vaapi_ok || caps.encoders.iter().any(|e| e.name.ends_with(suffix));
            (!ok).then_some(family)
        })
        .collect();
    if !missing.is_empty() {
        return Check::new(
            id,
            GPU,
            title,
            CheckStatus::Warn,
            format!(
                "{current}; no hardware encoder for the {} GPU",
                missing.join(", ")
            ),
        )
        .recommended("an ffmpeg build with the encoder family of every GPU")
        .detail(detail)
        .fix(
            Fix::text(
                "A GPU was found but this ffmpeg cannot encode on it. Install an ffmpeg built with \
                 NVENC (nv-codec-headers), VAAPI or QSV support.",
            )
            .docs(DOCS_TRANSCODING),
        );
    }
    Check::new(id, GPU, title, CheckStatus::Ok, current).detail(detail)
}

/// The driver version in `NVRM version: NVIDIA UNIX x86_64 Kernel Module  580.178.04  ...`.
fn parse_driver_version(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|t| {
            let mut parts = t.split('.');
            parts
                .next()
                .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                && parts
                    .next()
                    .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                && parts.all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_owned)
}

fn nvidia_driver(host: &Host, caps: Option<&Capabilities>) -> Check {
    let id = "gpu.nvidia_driver";
    let title = "NVIDIA driver";
    let from_proc = host
        .read("proc/driver/nvidia/version")
        .ok()
        .and_then(|t| parse_driver_version(&t));
    let from_probe = caps.and_then(|c| {
        c.devices
            .iter()
            .filter(|d| d.vendor == GpuVendor::Nvidia)
            .find_map(|d| d.driver.clone())
    });
    let Some(version) = from_proc.or(from_probe) else {
        return Check::new(
            id,
            GPU,
            title,
            CheckStatus::Info,
            "no NVIDIA driver loaded (fine without an NVIDIA GPU)",
        );
    };
    let detail = "NVENC and NVDEC come with the proprietary driver. Old branches lack the NVENC \
                  API that current ffmpeg builds ask for and allow fewer sessions per GPU.";
    let recommended = format!("{MIN_NVIDIA_DRIVER} or newer");
    let major: Option<u32> = version.split('.').next().and_then(|m| m.parse().ok());
    match major {
        Some(m) if m < MIN_NVIDIA_DRIVER => {
            Check::new(id, GPU, title, CheckStatus::Warn, version)
                .recommended(recommended)
                .detail(detail)
                .fix(
                    Fix::command(
                        "Install a newer driver branch, then reboot (or reload the module).",
                        "ubuntu-drivers devices   # the recommended driver\nsudo ubuntu-drivers install",
                    )
                    .docs(DOCS_TRANSCODING),
                )
        }
        _ => Check::new(id, GPU, title, CheckStatus::Ok, version)
            .recommended(recommended)
            .detail(detail),
    }
}

/// The model names of the NVIDIA cards: `/proc/driver/nvidia/gpus/*/information` first, the
/// capability probe for the ones it did not name.
fn nvidia_cards(host: &Host, caps: Option<&Capabilities>) -> Vec<String> {
    let mut names = Vec::new();
    for dir in host.list("proc/driver/nvidia/gpus") {
        let Ok(text) = host.read(&format!("proc/driver/nvidia/gpus/{dir}/information")) else {
            continue;
        };
        if let Some(model) = text
            .lines()
            .find_map(|l| l.strip_prefix("Model:"))
            .map(|m| m.trim().to_owned())
        {
            names.push(model);
        }
    }
    if names.is_empty()
        && let Some(caps) = caps
    {
        names.extend(
            caps.devices
                .iter()
                .filter(|d| d.vendor == GpuVendor::Nvidia)
                .filter_map(|d| d.name.clone()),
        );
    }
    names
}

/// Consumer cards (GeForce, TITAN) allow a few concurrent NVENC sessions; professional cards do
/// not have that limit.
fn is_consumer(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("geforce") || n.contains("titan")
}

fn nvidia_sessions(ctx: &Context) -> Option<Check> {
    let id = "gpu.nvidia_sessions";
    let title = "NVENC session limit of consumer cards";
    let caps = ctx.server.capabilities.as_ref();
    let consumer: Vec<String> = nvidia_cards(&ctx.host, caps)
        .into_iter()
        .filter(|n| is_consumer(n))
        .collect();
    if consumer.is_empty() {
        return None;
    }
    let busiest = ctx
        .server
        .gpus
        .iter()
        .filter(|g| g.vendor == GpuVendor::Nvidia)
        .map(|g| g.sessions)
        .max()
        .unwrap_or(0);
    let cards = consumer.join(", ");
    let detail = format!(
        "NVIDIA limits a GeForce or TITAN card to a few concurrent encode sessions ({NVENC_STOCK_SESSIONS} on \
         current drivers, fewer on old ones); a ladder that needs more fails with \
         `OpenEncodeSessionEx failed`. Professional cards (Quadro, RTX A, L4) have no such limit. \
         The default `max_sessions` of gammity is 16 per GPU: set it to the limit of the card in \
         `settings.transcoding.gpus`, or lift the limit."
    );
    let how = format!(
        "The community project nvidia-patch ({NVIDIA_PATCH}) removes the limit by patching the \
         driver library. It is a third-party patch: gammity does not ship or endorse it, and it \
         must be applied again after every driver update. Evaluate it yourself, including the \
         licence of the driver, before using it."
    );
    let fix = Fix::text(how).docs(DOCS_TRANSCODING);
    if busiest > NVENC_STOCK_SESSIONS {
        return Some(
            Check::new(
                id,
                GPU,
                title,
                CheckStatus::Ok,
                format!(
                    "{cards}: {busiest} sessions are running on one GPU, so the limit is lifted"
                ),
            )
            .detail(detail),
        );
    }
    if busiest == NVENC_STOCK_SESSIONS {
        return Some(
            Check::new(
                id,
                GPU,
                title,
                CheckStatus::Warn,
                format!("{cards}: {busiest} sessions on one GPU, the stock limit; the next one fails unless the limit is lifted"),
            )
            .recommended("more sessions than the stock limit, or a limit of max_sessions to match")
            .detail(detail)
            .fix(fix),
        );
    }
    Some(
        Check::new(
            id,
            GPU,
            title,
            CheckStatus::Info,
            format!("{cards}; whether the limit is lifted: unknown (no GPU has run more than {NVENC_STOCK_SESSIONS} sessions yet)"),
        )
        .detail(detail)
        .fix(fix),
    )
}

/// The render nodes in `/dev/dri` with their kernel driver, and whether the gammity process may
/// open them (the `render` group).
fn vaapi(host: &Host) -> Check {
    let id = "gpu.vaapi";
    let title = "VAAPI render nodes";
    let nodes: Vec<String> = host
        .list("dev/dri")
        .into_iter()
        .filter(|n| n.starts_with("renderD"))
        .collect();
    let detail = "VAAPI and QSV use a render node of an Intel or AMD GPU. The user that runs \
                  gammity must be allowed to open it (usually the `render` group), and the \
                  driver (`intel-media-va-driver`, Mesa) must match the GPU.";
    if nodes.is_empty() {
        return Check::new(
            id,
            GPU,
            title,
            CheckStatus::Info,
            "no render node (no Intel or AMD GPU, or its driver is not loaded)",
        )
        .detail(detail);
    }
    let mut rows = Vec::new();
    let mut denied = Vec::new();
    for node in &nodes {
        let driver = std::fs::read_link(
            host.root
                .join(format!("sys/class/drm/{node}/device/driver")),
        )
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        let open = OpenOptions::new()
            .read(true)
            .write(true)
            .open(host.root.join(format!("dev/dri/{node}")));
        let mut row = node.clone();
        if let Some(d) = driver {
            row.push_str(&format!(" ({d})"));
        }
        if let Err(e) = &open
            && e.kind() == ErrorKind::PermissionDenied
        {
            row.push_str(" no access");
            denied.push(node.clone());
        }
        rows.push(row);
    }
    let current = rows.join(", ");
    if denied.is_empty() {
        return Check::new(id, GPU, title, CheckStatus::Ok, current).detail(detail);
    }
    Check::new(id, GPU, title, CheckStatus::Warn, current)
        .recommended("readable and writable by the user that runs gammity")
        .detail(detail)
        .fix(
            Fix::command(
                "Add the service user to the group that owns the render node (`render`), or in \
                 the systemd unit add `SupplementaryGroups=render`. Restart gammity afterwards.",
                format!(
                    "ls -l /dev/dri/{}\nsudo usermod -aG render gammity",
                    denied.first().map_or("renderD128", String::as_str)
                ),
            )
            .docs(DOCS_TRANSCODING),
        )
}

#[cfg(test)]
mod tests {
    use gammity_transcode::{
        Av1TsMux, Av1TsStatus, CodecEntry, CodecKind, FfmpegInfo, GpuDevice, GpuStatus,
    };

    use super::super::testutil::{Tree, find};
    use super::*;

    fn encoder(name: &str) -> CodecEntry {
        CodecEntry {
            name: name.to_owned(),
            kind: CodecKind::Video,
            description: String::new(),
        }
    }

    fn caps(version: Option<&str>, encoders: &[&str], devices: Vec<GpuDevice>) -> Capabilities {
        Capabilities {
            probed_at_ms: 1,
            took_ms: 1,
            ffmpeg: FfmpegInfo {
                path: version.map(|_| "/usr/bin/ffmpeg".to_owned()),
                version: version.map(str::to_owned),
                error: version.is_none().then(|| "ffmpeg was not found".to_owned()),
            },
            encoders: encoders.iter().map(|e| encoder(e)).collect(),
            decoders: Vec::new(),
            filters: Vec::new(),
            hwaccels: Vec::new(),
            options: Default::default(),
            devices,
            tests: Vec::new(),
            device_tests: Vec::new(),
            av1_ts: Av1TsMux {
                status: Av1TsStatus::Untested,
                encoder: None,
                detail: None,
            },
        }
    }

    fn nvidia(name: &str, driver: &str) -> GpuDevice {
        GpuDevice {
            id: "nvidia:0".to_owned(),
            vendor: GpuVendor::Nvidia,
            name: Some(name.to_owned()),
            index: Some(0),
            render_node: None,
            memory_mb: Some(11_264),
            driver: Some(driver.to_owned()),
            source: "nvidia-smi".to_owned(),
            note: None,
        }
    }

    fn status(sessions: u32) -> GpuStatus {
        GpuStatus {
            id: "nvidia:0".to_owned(),
            vendor: GpuVendor::Nvidia,
            name: Some("GeForce".to_owned()),
            enabled: true,
            max_sessions: 16,
            max_sessions_configured: false,
            max_memory_mb: None,
            sessions,
            decode_sessions: 0,
            encode_sessions: sessions,
            memory_reserved_mb: 0,
            transcoders: Vec::new(),
            usage: None,
            degraded: false,
            degraded_until_ms: None,
            degraded_reason: None,
            faults: 0,
        }
    }

    #[test]
    fn ffmpeg_versions() {
        assert_eq!(parse_ffmpeg_version("8.0.1"), Some((8, 0)));
        assert_eq!(parse_ffmpeg_version("6.1.1-3ubuntu5"), Some((6, 1)));
        assert_eq!(parse_ffmpeg_version("n7.1"), Some((7, 1)));
        assert_eq!(parse_ffmpeg_version("N-117000-gabc"), None);

        assert_eq!(ffmpeg(None).status, CheckStatus::Unknown);
        let c = ffmpeg(Some(&caps(Some("8.0.1"), &[], vec![])));
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(c.current, "8.0.1 at /usr/bin/ffmpeg");
        let c = ffmpeg(Some(&caps(Some("4.4.2"), &[], vec![])));
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(c.fix.is_some());
        let c = ffmpeg(Some(&caps(Some("6.1"), &[], vec![])));
        assert_eq!(c.status, CheckStatus::Ok, "the minimum itself is fine");
        let c = ffmpeg(Some(&caps(None, &[], vec![])));
        assert_eq!(c.status, CheckStatus::Info);
        assert_eq!(c.current, "ffmpeg was not found");
        assert_eq!(
            c.fix.unwrap().command.as_deref(),
            Some("sudo apt install ffmpeg")
        );
    }

    #[test]
    fn encoders_and_the_gpu_that_cannot_be_used() {
        let c = encoders(Some(&caps(
            Some("8.0.1"),
            &["libx264", "libx265", "libfoo"],
            vec![],
        )));
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(c.current, "libx264, libx265");

        let c = encoders(Some(&caps(Some("8.0.1"), &["libx265"], vec![])));
        assert_eq!(c.status, CheckStatus::Warn);

        let gpu = nvidia("NVIDIA GeForce GTX 1080 Ti", "580.178.04");
        let c = encoders(Some(&caps(Some("8.0.1"), &["libx264"], vec![gpu.clone()])));
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(
            c.current.contains("no hardware encoder for the NVIDIA GPU"),
            "{}",
            c.current
        );
        let c = encoders(Some(&caps(
            Some("8.0.1"),
            &["libx264", "h264_nvenc"],
            vec![gpu],
        )));
        assert_eq!(c.status, CheckStatus::Ok);

        assert_eq!(
            encoders(Some(&caps(None, &[], vec![]))).status,
            CheckStatus::Unknown
        );
        assert_eq!(encoders(None).status, CheckStatus::Unknown);
    }

    const NVRM: &str = "NVRM version: NVIDIA UNIX x86_64 Kernel Module  580.178.04  Tue Jan  6 20:00:00 UTC 2026\nGCC version:  gcc version 13.3.0\n";

    #[test]
    fn nvidia_driver_from_proc_and_from_the_probe() {
        assert_eq!(parse_driver_version(NVRM).as_deref(), Some("580.178.04"));
        assert_eq!(parse_driver_version("nothing here"), None);

        let tree = Tree::new(&[("proc/driver/nvidia/version", NVRM)]);
        let c = nvidia_driver(&tree.host(), None);
        assert_eq!(
            (c.status, c.current.as_str()),
            (CheckStatus::Ok, "580.178.04")
        );

        let tree = Tree::new(&[(
            "proc/driver/nvidia/version",
            "NVRM version: NVIDIA UNIX x86_64 Kernel Module  470.256.02  x\n",
        )]);
        let c = nvidia_driver(&tree.host(), None);
        assert_eq!(c.status, CheckStatus::Warn);
        assert_eq!(c.recommended.as_deref(), Some("535 or newer"));

        // Without /proc/driver/nvidia (a container) the probe knows the driver.
        let tree = Tree::new(&[]);
        let probe = caps(Some("8.0.1"), &[], vec![nvidia("NVIDIA L4", "535.104.05")]);
        let c = nvidia_driver(&tree.host(), Some(&probe));
        assert_eq!(
            (c.status, c.current.as_str()),
            (CheckStatus::Ok, "535.104.05")
        );

        let c = nvidia_driver(&tree.host(), None);
        assert_eq!(c.status, CheckStatus::Info);
    }

    fn geforce_tree() -> Tree {
        Tree::new(&[(
            "proc/driver/nvidia/gpus/0000:01:00.0/information",
            "Model: \t\t NVIDIA GeForce GTX 1080 Ti\nIRQ:   \t\t 140\nGPU UUID: \t GPU-x\n",
        )])
    }

    #[test]
    fn consumer_cards_get_the_session_limit_note() {
        assert!(is_consumer("NVIDIA GeForce RTX 3090"));
        assert!(is_consumer("NVIDIA TITAN V"));
        assert!(!is_consumer("NVIDIA RTX A4000"));
        assert!(!is_consumer("Tesla T4"));
        assert!(!is_consumer("NVIDIA L4"));

        let tree = geforce_tree();
        let mut ctx = tree.context();
        let c = nvidia_sessions(&ctx).unwrap();
        assert_eq!(c.status, CheckStatus::Info);
        assert!(c.current.contains("NVIDIA GeForce GTX 1080 Ti"));
        assert!(c.current.contains("unknown"));
        let fix = c.fix.unwrap();
        assert!(fix.text.contains(NVIDIA_PATCH));
        assert!(fix.text.contains("third-party"));
        assert!(
            fix.command.is_none(),
            "gammity never offers to run a third-party patch"
        );

        ctx.server.gpus = vec![status(8)];
        assert_eq!(nvidia_sessions(&ctx).unwrap().status, CheckStatus::Warn);
        ctx.server.gpus = vec![status(12)];
        let c = nvidia_sessions(&ctx).unwrap();
        assert_eq!(c.status, CheckStatus::Ok);
        assert!(c.current.contains("limit is lifted"));
    }

    #[test]
    fn professional_cards_and_no_card_have_no_session_check() {
        let tree = Tree::new(&[(
            "proc/driver/nvidia/gpus/0000:01:00.0/information",
            "Model: \t\t NVIDIA RTX A4000\n",
        )]);
        assert!(nvidia_sessions(&tree.context()).is_none());
        assert!(nvidia_sessions(&Tree::new(&[]).context()).is_none());
        // The probe names the card when /proc does not (a container).
        let tree = Tree::new(&[]);
        let mut ctx = tree.context();
        ctx.server.capabilities = Some(caps(
            Some("8.0.1"),
            &[],
            vec![nvidia("NVIDIA GeForce RTX 4090", "580.1")],
        ));
        assert!(nvidia_sessions(&ctx).is_some());
    }

    #[test]
    fn render_nodes_and_their_driver() {
        let tree = Tree::new(&[("dev/dri/renderD128", ""), ("dev/dri/card0", "")]);
        tree.link(
            "sys/class/drm/renderD128/device/driver",
            "../../../../bus/pci/drivers/i915",
        );
        let c = vaapi(&tree.host());
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(c.current, "renderD128 (i915)");

        let none = Tree::new(&[]);
        assert_eq!(vaapi(&none.host()).status, CheckStatus::Info);
    }

    #[cfg(unix)]
    #[test]
    fn a_render_node_that_cannot_be_opened_warns() {
        use std::os::unix::fs::PermissionsExt;
        // Root opens anything; the test is only meaningful for a normal user.
        let tree = Tree::new(&[("dev/dri/renderD128", "")]);
        let node = tree.0.join("dev/dri/renderD128");
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&node)
            .is_ok()
        {
            return;
        }
        let c = vaapi(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(c.current.contains("no access"));
        assert!(
            c.fix
                .unwrap()
                .command
                .unwrap()
                .contains("usermod -aG render")
        );
        std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn the_gpu_checks_all_appear() {
        let tree = geforce_tree();
        let mut ctx = tree.context();
        ctx.server.capabilities = Some(caps(Some("8.0.1"), &["libx264", "h264_nvenc"], vec![]));
        let list = checks(&ctx);
        for id in [
            "gpu.ffmpeg",
            "gpu.encoders",
            "gpu.nvidia_driver",
            "gpu.nvidia_sessions",
            "gpu.vaapi",
        ] {
            find(&list, id);
        }
    }
}
