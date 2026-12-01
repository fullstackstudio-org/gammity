//! The Optimize page: is this host set up well for gammity, and what should the operator change?
//!
//! [`run`] turns a [`Context`] (what was read from the host) into a [`Report`] of small checks.
//! Every check reads `/proc`, `/sys` or `/dev` below [`Host::root`], so the real host and a
//! fixture tree in a test use the same code. Nothing here writes a setting or needs root: what
//! cannot be read becomes an `unknown` check with the reason. The recommended values are the
//! ones of `packaging/tune.sh` (see [`tune`]); the fix of a check is a command for the operator
//! to run, never something gammity runs itself.
//!
//! - [`network`]: socket buffers, queues, NIC rings and link, drops.
//! - [`system`]: file limits, time sync, disks, memory and the CPU.
//! - [`gpu`]: ffmpeg, the encoders and the NVIDIA and VAAPI hardware.
//! - [`dvb`]: DVB adapters, their drivers and firmware errors.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::doctor::net::{Finding, Host, Severity};

pub mod cache;
pub mod dvb;
pub mod gpu;
pub mod network;
pub mod system;
pub mod tune;

#[cfg(test)]
mod testutil;

/// Where the fix of a tuning check is explained.
pub const DOCS_TUNE: &str = "https://gammity.com/docs/quick-start/tune";
/// The hardware and driver notes of transcoding.
pub const DOCS_TRANSCODING: &str =
    "https://gammity.com/docs/transcoding#driver-and-permission-setup";
/// The tuning guide of `gammity doctor net`.
pub const DOCS_PERF: &str =
    "https://gammity.com/docs/perf#tuning-guide-gammity-doctor-net-task-173";
/// The documented way to install the tuned settings.
pub const TUNE_COMMAND: &str = "sudo bash tune.sh install";

/// Verdict of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "OptimizeStatus")]
pub enum CheckStatus {
    /// The value is fine.
    Ok,
    /// Holds delivery back or risks loss under load.
    Warn,
    /// Is losing data now or will fail at moderate load.
    Fail,
    /// Worth knowing; no action needed for most hosts.
    Info,
    /// The check could not run (not Linux, not readable without root, not installed).
    Unknown,
}

/// What a check looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "OptimizeCategory")]
pub enum CheckCategory {
    /// Socket buffers, queues, interfaces.
    Network,
    /// File limits, time, disks, memory, CPU.
    System,
    /// ffmpeg and transcoding hardware.
    Gpu,
    /// DVB adapters.
    Dvb,
}

/// What the operator can do about a check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "OptimizeFix")]
pub struct Fix {
    /// What to do, in a sentence or two.
    pub text: String,
    /// The command to run on the host, when there is one. Several lines are several commands.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub command: Option<String>,
    /// A documentation page with the background.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub docs: Option<String>,
}

impl Fix {
    /// A fix that is explained in the documentation of the tune script.
    pub(crate) fn tune(text: impl Into<String>, command: Option<String>) -> Self {
        Self {
            text: text.into(),
            command,
            docs: Some(DOCS_TUNE.to_owned()),
        }
    }

    /// A fix with a command and no documentation page.
    pub(crate) fn command(text: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            command: Some(command.into()),
            docs: None,
        }
    }

    /// A fix that is only text.
    pub(crate) fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            command: None,
            docs: None,
        }
    }

    pub(crate) fn docs(mut self, url: &str) -> Self {
        self.docs = Some(url.to_owned());
        self
    }
}

/// One check of the Optimize page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "OptimizeCheck")]
pub struct Check {
    /// Stable identifier, `<category>.<name>` (`network.rmem`).
    pub id: String,
    /// The group of the page.
    pub category: CheckCategory,
    /// What the check looks at.
    pub title: String,
    /// The verdict.
    pub status: CheckStatus,
    /// What was found; for `unknown` the reason it could not be read.
    pub current: String,
    /// The value or state to aim for.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub recommended: Option<String>,
    /// Why it matters for gammity.
    pub detail: String,
    /// What to change. Absent when there is nothing to do.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fix: Option<Fix>,
}

impl Check {
    pub(crate) fn new(
        id: &str,
        category: CheckCategory,
        title: &str,
        status: CheckStatus,
        current: impl Into<String>,
    ) -> Self {
        Self {
            id: id.to_owned(),
            category,
            title: title.to_owned(),
            status,
            current: current.into(),
            recommended: None,
            detail: String::new(),
            fix: None,
        }
    }

    pub(crate) fn recommended(mut self, value: impl Into<String>) -> Self {
        self.recommended = Some(value.into());
        self
    }

    pub(crate) fn detail(mut self, text: impl Into<String>) -> Self {
        self.detail = text.into();
        self
    }

    pub(crate) fn fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }

    /// A check that could not run: `current` carries the reason.
    pub(crate) fn unknown(
        id: &str,
        category: CheckCategory,
        title: &str,
        why: impl Into<String>,
    ) -> Self {
        Self::new(id, category, title, CheckStatus::Unknown, why)
    }
}

/// Counts per status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "OptimizeSummary")]
pub struct Summary {
    /// Checks that are fine.
    pub ok: u32,
    /// Warnings.
    pub warn: u32,
    /// Problems.
    pub fail: u32,
    /// Informational checks.
    pub info: u32,
    /// Checks that could not run.
    pub unknown: u32,
}

/// `GET /system/optimize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "OptimizeReport")]
pub struct Report {
    /// When the report was made, Unix milliseconds.
    pub generated_at_ms: u64,
    /// `linux`, or `not linux` (most checks are then `unknown`).
    pub platform: String,
    /// Counts per status.
    pub summary: Summary,
    /// The checks, grouped by category in page order.
    pub checks: Vec<Check>,
}

impl Report {
    /// The report of `checks`, with the summary counted.
    #[must_use]
    pub fn new(platform: &str, generated_at_ms: u64, checks: Vec<Check>) -> Self {
        let mut summary = Summary::default();
        for c in &checks {
            match c.status {
                CheckStatus::Ok => summary.ok += 1,
                CheckStatus::Warn => summary.warn += 1,
                CheckStatus::Fail => summary.fail += 1,
                CheckStatus::Info => summary.info += 1,
                CheckStatus::Unknown => summary.unknown += 1,
            }
        }
        Self {
            generated_at_ms,
            platform: platform.to_owned(),
            summary,
            checks,
        }
    }
}

/// Free and total bytes of a file system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpace {
    /// Size of the file system.
    pub total: u64,
    /// What an unprivileged process can still write.
    pub available: u64,
}

/// What the page needs from the running server besides the host files.
#[derive(Debug, Default)]
pub struct ServerFacts {
    /// The resolved `settings.data_dir`.
    pub data_dir: Option<PathBuf>,
    /// The resolved DVR directory.
    pub dvr_dir: Option<PathBuf>,
    /// The result of the capability probe (`None`: it did not run).
    pub capabilities: Option<gammity_transcode::Capabilities>,
    /// The GPU table of the transcoder manager.
    pub gpus: Vec<gammity_transcode::GpuStatus>,
}

/// The UDP error counters of `/proc/net/snmp` at one moment, kept between two reports to tell a
/// counter that rises from one that is only old.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpCounters {
    /// When it was read, Unix milliseconds.
    pub at_ms: u64,
    /// `RcvbufErrors`: datagrams dropped because a socket buffer was full.
    pub rcvbuf_errors: u64,
    /// `InErrors`: datagrams the kernel could not deliver.
    pub in_errors: u64,
}

/// Everything a run reads. The functions are injected so that the tests run without a disk or a
/// subprocess.
#[derive(Debug)]
pub struct Context {
    /// The root that `/proc`, `/sys` and `/dev` are read below, and the doctor's view of it.
    pub host: Host,
    /// Facts the server knows.
    pub server: ServerFacts,
    /// Free space of the file system that holds a path.
    pub disk: fn(&Path) -> Result<DiskSpace, String>,
    /// `ethtool -g <interface>`: the text on success, the reason otherwise.
    pub ethtool_rings: fn(&str) -> Result<String, String>,
    /// The UDP counters of the previous report.
    pub previous_udp: Option<UdpCounters>,
    /// The current time, Unix milliseconds.
    pub now_ms: u64,
}

impl Context {
    /// The machine gammity runs on.
    #[must_use]
    pub fn real(
        wanted: &gammity_config::model::NetSettings,
        server: ServerFacts,
        previous_udp: Option<UdpCounters>,
    ) -> Self {
        Self {
            host: Host::real(wanted),
            server,
            disk: real_disk,
            ethtool_rings: real_ethtool_rings,
            previous_udp,
            now_ms: now_ms(),
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn real_disk(path: &Path) -> Result<DiskSpace, String> {
    let st =
        rustix::fs::statvfs(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let unit = if st.f_frsize == 0 {
        st.f_bsize
    } else {
        st.f_frsize
    };
    Ok(DiskSpace {
        total: st.f_blocks.saturating_mul(unit),
        available: st.f_bavail.saturating_mul(unit),
    })
}

/// `ethtool -g` needs no root and asks the driver once.
fn real_ethtool_rings(iface: &str) -> Result<String, String> {
    let out = std::process::Command::new("ethtool")
        .arg("-g")
        .arg(iface)
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "ethtool is not installed".to_owned()
            } else {
                format!("cannot run ethtool: {e}")
            }
        })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!(
            "ethtool -g {iface}: {}",
            err.lines().next().unwrap_or("not supported").trim()
        ))
    }
}

/// Turns a finding of `gammity doctor net` into a check, so the page and the command say the
/// same thing about the same setting.
pub(crate) fn from_finding(
    f: &Finding,
    id: &str,
    category: CheckCategory,
    title: &str,
    docs: &str,
) -> Check {
    let status = match f.severity {
        Severity::Skipped => CheckStatus::Unknown,
        Severity::Ok => CheckStatus::Ok,
        Severity::Info => CheckStatus::Info,
        Severity::Warning => CheckStatus::Warn,
        Severity::Critical => CheckStatus::Fail,
    };
    let mut check = Check::new(id, category, title, status, f.observed.clone());
    check.recommended = f.recommended.clone();
    check.detail = f.reason.to_owned();
    if status == CheckStatus::Ok {
        return check;
    }
    if let Some(command) = &f.fix {
        check.fix = Some(Fix {
            text: "Run the commands as root. They change the running kernel; the tune script \
                   sets the recommended values and keeps them after a reboot."
                .to_owned(),
            command: Some(command.clone()),
            docs: Some(docs.to_owned()),
        });
    }
    check
}

/// Runs every check. The second value is the UDP counters to keep for the next run.
#[must_use]
pub fn run(ctx: &Context) -> (Report, Option<UdpCounters>) {
    let mut checks = Vec::new();
    let (network, counters) = network::checks(ctx);
    checks.extend(network);
    checks.extend(system::checks(ctx));
    checks.extend(gpu::checks(ctx));
    checks.extend(dvb::checks(ctx));
    let platform = if ctx.host.linux { "linux" } else { "not linux" };
    (Report::new(platform, ctx.now_ms, checks), counters)
}

/// A quantity in bytes for a person: `64 MiB`.
pub(crate) fn bytes(v: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)];
    for (name, size) in UNITS {
        if v >= size {
            let whole = v / size;
            let tenth = (v % size) * 10 / size;
            return if tenth == 0 {
                format!("{whole} {name}")
            } else {
                format!("{whole}.{tenth} {name}")
            };
        }
    }
    format!("{v} B")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_readable() {
        assert_eq!(bytes(67_108_864), "64 MiB");
        assert_eq!(bytes(212_992), "208 KiB");
        assert_eq!(bytes(1_610_612_736), "1.5 GiB");
        assert_eq!(bytes(100), "100 B");
    }

    #[test]
    fn report_counts_every_status() {
        let c = |s| Check::new("a.b", CheckCategory::System, "t", s, "x");
        let report = Report::new(
            "linux",
            1,
            vec![
                c(CheckStatus::Ok),
                c(CheckStatus::Ok),
                c(CheckStatus::Warn),
                c(CheckStatus::Fail),
                c(CheckStatus::Info),
                c(CheckStatus::Unknown),
            ],
        );
        assert_eq!(
            report.summary,
            Summary {
                ok: 2,
                warn: 1,
                fail: 1,
                info: 1,
                unknown: 1
            }
        );
    }

    #[test]
    fn ids_are_unique_and_prefixed_by_their_category() {
        let tree = testutil::Tree::new(&[]);
        let (report, _) = run(&tree.context());
        let mut seen = std::collections::HashSet::new();
        for c in &report.checks {
            assert!(seen.insert(c.id.clone()), "duplicate id {}", c.id);
            let prefix = match c.category {
                CheckCategory::Network => "network.",
                CheckCategory::System => "system.",
                CheckCategory::Gpu => "gpu.",
                CheckCategory::Dvb => "dvb.",
            };
            assert!(c.id.starts_with(prefix), "{} is not {prefix}*", c.id);
        }
    }

    #[test]
    fn an_empty_host_is_all_unknown_or_info_and_never_panics() {
        let tree = testutil::Tree::new(&[]);
        let (report, _) = run(&tree.context());
        assert!(!report.checks.is_empty());
        assert_eq!(report.summary.fail, 0);
        assert_eq!(report.summary.warn, 0, "{:?}", report.checks);
    }
}
