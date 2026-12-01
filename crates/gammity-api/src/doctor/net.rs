//! The checks of `gammity doctor net`.
//!
//! Every check reads `/proc` and `/sys` below [`Host::root`] (the real host: `/`; the tests: a
//! fixture tree) and produces exactly one [`Finding`]: a severity, what was observed, the
//! recommended value, why it matters and the command that fixes it. Nothing is ever written. What
//! cannot be read (no such file, no permission, not Linux) becomes a `skipped` finding. The
//! background of every check, with the measurements of task 17.1, is in `docs/perf.md`
//! ("Tuning guide: `gammity doctor net`").

use std::{collections::BTreeMap, fmt::Write as _, path::PathBuf};

use gammity_config::model::NetSettings;
use serde::Serialize;

#[cfg(test)]
mod tests;

/// How serious a finding is. The order is the order of urgency (`Skipped` is lowest: it says
/// nothing about the host).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The check could not run (not Linux, file missing or unreadable, not readable without root).
    Skipped,
    /// The value is fine.
    Ok,
    /// Worth knowing; matters only for some workloads or settings.
    Info,
    /// Holds delivery back or risks loss under load.
    Warning,
    /// Delivery will fail or lose data at moderate load.
    Critical,
}

impl Severity {
    fn label(self) -> &'static str {
        match self {
            Self::Skipped => "SKIP",
            Self::Ok => "OK",
            Self::Info => "INFO",
            Self::Warning => "WARN",
            Self::Critical => "CRIT",
        }
    }
}

/// The result of one check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Stable identifier (`sysctl.rmem_max`, `multicast.rp_filter`, ...).
    pub id: &'static str,
    /// What the check looks at.
    pub title: &'static str,
    /// The verdict.
    pub severity: Severity,
    /// What was found (or why it could not be read).
    pub observed: String,
    /// The value or state to aim for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// Why it matters for gammity.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub reason: &'static str,
    /// The command that fixes it. Run by the operator, never by gammity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// Counts per severity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    /// Number of critical findings.
    pub critical: usize,
    /// Number of warnings.
    pub warning: usize,
    /// Number of informational findings.
    pub info: usize,
    /// Number of findings that are fine.
    pub ok: usize,
    /// Number of checks that could not run.
    pub skipped: usize,
}

/// The whole report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// `linux`, or `not linux` (all checks are then skipped).
    pub platform: String,
    /// Counts per severity.
    pub summary: Summary,
    /// One finding per check, in a fixed order.
    pub findings: Vec<Finding>,
}

impl Report {
    fn new(platform: &str, findings: Vec<Finding>) -> Self {
        let mut summary = Summary::default();
        for f in &findings {
            match f.severity {
                Severity::Critical => summary.critical += 1,
                Severity::Warning => summary.warning += 1,
                Severity::Info => summary.info += 1,
                Severity::Ok => summary.ok += 1,
                Severity::Skipped => summary.skipped += 1,
            }
        }
        Self {
            platform: platform.to_string(),
            summary,
            findings,
        }
    }

    /// Process exit code: 2 when a critical item failed, 1 for warnings when `strict`, else 0.
    #[must_use]
    pub fn exit_code(&self, strict: bool) -> u8 {
        if self.summary.critical > 0 {
            2
        } else if strict && self.summary.warning > 0 {
            1
        } else {
            0
        }
    }

    /// The report as plain text for a terminal. Fine findings take one line; the others also
    /// show the recommended value, the reason and the fix.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let _ = writeln!(
                out,
                "[{:<4}] {}: {}",
                f.severity.label(),
                f.title,
                f.observed
            );
            if f.severity == Severity::Ok {
                continue;
            }
            if let Some(rec) = &f.recommended {
                let _ = writeln!(out, "       recommended: {rec}");
            }
            if !f.reason.is_empty() {
                let _ = writeln!(out, "       why: {}", f.reason);
            }
            if let Some(fix) = &f.fix {
                for (i, line) in fix.lines().enumerate() {
                    let _ = writeln!(
                        out,
                        "       {} {line}",
                        if i == 0 { "fix:" } else { "    " }
                    );
                }
            }
        }
        let s = &self.summary;
        let _ = writeln!(
            out,
            "\n{} critical, {} warnings, {} info, {} ok, {} skipped",
            s.critical, s.warning, s.info, s.ok, s.skipped
        );
        out
    }
}

/// Where to read from and what the operator wants to use.
#[derive(Debug)]
pub struct Host {
    /// The root that `/proc` and `/sys` are read below.
    pub root: PathBuf,
    /// Whether this is Linux. When not, every check is skipped.
    pub linux: bool,
    /// Interfaces with the kinds of their qdiscs; the error text when they could not be read.
    pub qdiscs: Result<Vec<(String, Vec<String>)>, String>,
    /// `settings.net` of the configuration the operator is going to run.
    pub wanted: NetSettings,
}

impl Host {
    /// The machine gammity runs on.
    #[must_use]
    pub fn real(wanted: &NetSettings) -> Self {
        Self {
            root: PathBuf::from("/"),
            linux: cfg!(target_os = "linux"),
            qdiscs: real_qdiscs(),
            wanted: wanted.clone(),
        }
    }

    /// The trimmed text of a file, or why it could not be read.
    pub(crate) fn read(&self, rel: &str) -> Result<String, String> {
        std::fs::read_to_string(self.root.join(rel))
            .map(|s| s.trim().to_string())
            .map_err(|e| format!("cannot read /{rel}: {}", describe(&e)))
    }

    pub(crate) fn read_u64(&self, rel: &str) -> Result<u64, String> {
        let text = self.read(rel)?;
        text.split_whitespace()
            .next()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| format!("/{rel} holds {text:?}, not a number"))
    }

    /// The sorted names of the entries of a directory (empty when unreadable).
    pub(crate) fn list(&self, rel: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join(rel))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    pub(crate) fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
    }

    /// Number of online CPUs (`/sys/devices/system/cpu/online`).
    pub(crate) fn cores(&self) -> Option<usize> {
        let text = self.read("sys/devices/system/cpu/online").ok()?;
        parse_cpu_list(&text)
    }

    /// Interfaces that carry traffic: everything but `lo` that is not administratively down.
    pub(crate) fn active_interfaces(&self) -> Vec<Interface> {
        self.list("sys/class/net")
            .into_iter()
            .filter(|n| n != "lo")
            .filter_map(|name| {
                let state = self
                    .read(&format!("sys/class/net/{name}/operstate"))
                    .unwrap_or_default();
                if state == "down" || state == "notpresent" {
                    return None;
                }
                let physical = self.exists(&format!("sys/class/net/{name}/device"));
                Some(Interface { name, physical })
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Interface {
    pub(crate) name: String,
    /// Backed by a device (a NIC), as opposed to veth, bridge, dummy, tun, ...
    pub(crate) physical: bool,
}

#[cfg(target_os = "linux")]
fn real_qdiscs() -> Result<Vec<(String, Vec<String>)>, String> {
    gammity_output::interface_qdiscs().map_err(|e| format!("cannot query qdiscs: {e}"))
}

#[cfg(not(target_os = "linux"))]
fn real_qdiscs() -> Result<Vec<(String, Vec<String>)>, String> {
    Err("Linux only".to_string())
}

pub(crate) fn describe(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "not available on this host".to_string(),
        std::io::ErrorKind::PermissionDenied => "permission denied (needs root)".to_string(),
        _ => e.to_string(),
    }
}

/// `0-3,8,10-11` -> number of CPUs.
pub(crate) fn parse_cpu_list(text: &str) -> Option<usize> {
    let mut n = 0usize;
    for part in text.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (usize, usize) = (a.parse().ok()?, b.parse().ok()?);
                n += b.checked_sub(a)? + 1;
            }
            None => {
                let _: usize = part.parse().ok()?;
                n += 1;
            }
        }
    }
    (n > 0).then_some(n)
}

/// The hexadecimal CPU mask of the first `n` CPUs in the format of `rps_cpus`
/// (comma-separated groups of 32 bits).
fn cpu_mask(n: usize) -> String {
    let groups = n.div_ceil(32).max(1);
    let mut parts = Vec::new();
    for g in (0..groups).rev() {
        let bits = if (g + 1) * 32 <= n { 32 } else { n - g * 32 };
        let value = if bits == 32 {
            u32::MAX
        } else {
            (1u32 << bits) - 1
        };
        parts.push(if g == groups - 1 {
            format!("{value:x}")
        } else {
            format!("{value:08x}")
        });
    }
    parts.join(",")
}

pub(crate) fn format_bytes(v: u64) -> String {
    if v >= 1 << 20 && v.is_multiple_of(1 << 20) {
        format!("{v} ({} MiB)", v >> 20)
    } else if v >= 1 << 10 && v.is_multiple_of(1 << 10) {
        format!("{v} ({} KiB)", v >> 10)
    } else {
        v.to_string()
    }
}

/// The ids and titles of all checks in report order, used for the report of a host without Linux
/// and to keep the two lists from drifting apart (a test compares them).
const CHECKS: &[(&str, &str)] = &[
    ("kernel.version", "Kernel version"),
    (
        "sysctl.rmem_max",
        "Receive socket buffer limit (net.core.rmem_max)",
    ),
    (
        "sysctl.wmem_max",
        "Send socket buffer limit (net.core.wmem_max)",
    ),
    (
        "sysctl.netdev_max_backlog",
        "Input queue per CPU (net.core.netdev_max_backlog)",
    ),
    ("softnet.drops", "Packets dropped in the input queues"),
    ("softnet.squeeze", "Softirq budget exhausted (time squeeze)"),
    ("nic.drops", "Interface drop and error counters"),
    ("nic.queues", "NIC queues (RSS) against CPU cores"),
    ("nic.rps_xps", "RPS/XPS CPU masks"),
    ("nic.irq_affinity", "NIC interrupt spread over the CPUs"),
    ("nic.offload", "Ring sizes and offload flags"),
    ("qdisc.default", "Default qdisc (net.core.default_qdisc)"),
    (
        "qdisc.interfaces",
        "Qdisc per interface (kernel pacing needs fq or etf)",
    ),
    ("multicast.route", "Multicast route"),
    ("multicast.rp_filter", "Reverse path filter"),
    ("multicast.igmp", "IGMP version"),
    ("cpu.governor", "CPU frequency governor"),
    ("cpu.clocksource", "Clock source"),
    ("limits.nofile", "Open files limit of this process"),
];

/// Run every check.
#[must_use]
pub fn run(host: &Host) -> Report {
    if !host.linux {
        let findings = CHECKS
            .iter()
            .map(|(id, title)| Finding {
                id,
                title,
                severity: Severity::Skipped,
                observed: "Linux only".to_string(),
                recommended: None,
                reason: "",
                fix: None,
            })
            .collect();
        return Report::new("not linux", findings);
    }
    let cores = host.cores();
    let ifaces = host.active_interfaces();
    let findings = vec![
        kernel_version(host),
        sysctl_min(
            host,
            &SysctlSpec {
                id: "sysctl.rmem_max",
                key: "net.core.rmem_max",
                recommended: 26_214_400,
                critical_below: Some(212_992),
                bytes: true,
                reason: "Caps the receive buffer of every UDP/RTP input. A burst from a multicast source or a stalled reader overflows a small buffer and the kernel drops datagrams silently (continuity errors downstream).",
            },
        ),
        sysctl_min(
            host,
            &SysctlSpec {
                id: "sysctl.wmem_max",
                key: "net.core.wmem_max",
                recommended: 8_388_608,
                critical_below: None,
                bytes: true,
                reason: "Caps the send buffer of every UDP output. A paced output that sends ahead (kernel pacing, batches of 64 datagrams) needs room for them or sends block or fail.",
            },
        ),
        sysctl_min(
            host,
            &SysctlSpec {
                id: "sysctl.netdev_max_backlog",
                key: "net.core.netdev_max_backlog",
                recommended: 16_384,
                critical_below: None,
                bytes: false,
                reason: "Packets that arrive faster than the CPU can process them wait here (RPS and loopback traffic); when it is full they are dropped. The default of 1000 is small for many Gbit/s of multicast.",
            },
        ),
        softnet(host, SoftnetKind::Drops),
        softnet(host, SoftnetKind::Squeeze),
        nic_drops(host, &ifaces),
        nic_queues(host, &ifaces, cores),
        nic_rps_xps(host, &ifaces, cores),
        nic_irq_affinity(host, &ifaces, cores),
        nic_offload(&ifaces),
        qdisc_default(host),
        qdisc_interfaces(host, &ifaces),
        multicast_route(host),
        multicast_rp_filter(host, &ifaces),
        multicast_igmp(host),
        cpu_governor(host),
        cpu_clocksource(host),
        limits_nofile(host),
    ];
    debug_assert!(
        findings
            .iter()
            .map(|f| f.id)
            .eq(CHECKS.iter().map(|(id, _)| *id)),
        "CHECKS and run() must list the same checks in the same order"
    );
    Report::new("linux", findings)
}

fn title(id: &'static str) -> &'static str {
    CHECKS.iter().find(|(i, _)| *i == id).map_or(id, |(_, t)| t)
}

fn skipped(id: &'static str, why: impl Into<String>) -> Finding {
    Finding {
        id,
        title: title(id),
        severity: Severity::Skipped,
        observed: why.into(),
        recommended: None,
        reason: "",
        fix: None,
    }
}

/// A fine result: one line, nothing to explain.
fn ok(id: &'static str, observed: impl Into<String>) -> Finding {
    Finding {
        id,
        title: title(id),
        severity: Severity::Ok,
        observed: observed.into(),
        recommended: None,
        reason: "",
        fix: None,
    }
}

fn finding(
    id: &'static str,
    severity: Severity,
    observed: impl Into<String>,
    recommended: Option<String>,
    reason: &'static str,
    fix: Option<String>,
) -> Finding {
    Finding {
        id,
        title: title(id),
        severity,
        observed: observed.into(),
        recommended,
        reason,
        fix,
    }
}

const SYSCTL_CONF: &str = "/etc/sysctl.d/90-gammity-net.conf";

/// `sysctl -w` plus the line that makes it permanent.
fn sysctl_fix(settings: &[(&str, &str)]) -> String {
    let now = settings
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    let persist = settings
        .iter()
        .map(|(k, v)| format!("{k} = {v}"))
        .collect::<Vec<_>>()
        .join("\\n");
    format!("sysctl -w {now}\nprintf '{persist}\\n' >> {SYSCTL_CONF}   # keep it after a reboot")
}

/// Kernels below 4.19 lack `SO_TXTIME` (4.19) and `UDP_SEGMENT` (4.18).
fn kernel_version(host: &Host) -> Finding {
    let id = "kernel.version";
    let text = match host.read("proc/sys/kernel/osrelease") {
        Ok(t) => t,
        Err(e) => return skipped(id, e),
    };
    let mut parts = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    if (major, minor) >= (4, 19) {
        ok(id, text)
    } else {
        finding(
            id,
            Severity::Warning,
            text,
            Some("Linux 4.19 or newer (5.x or newer preferred)".to_string()),
            "Without SO_TXTIME and UDP_SEGMENT, settings.net.txtime falls back to the user-space pacer and unicast GSO is unavailable.",
            Some("Upgrade the distribution kernel.".to_string()),
        )
    }
}

struct SysctlSpec {
    id: &'static str,
    key: &'static str,
    recommended: u64,
    /// Below this the value is worse than the kernel default (somebody lowered it).
    critical_below: Option<u64>,
    bytes: bool,
    reason: &'static str,
}

fn sysctl_min(host: &Host, spec: &SysctlSpec) -> Finding {
    let rel = format!("proc/sys/{}", spec.key.replace('.', "/"));
    let value = match host.read_u64(&rel) {
        Ok(v) => v,
        Err(e) => return skipped(spec.id, e),
    };
    let show = |v: u64| {
        if spec.bytes {
            format_bytes(v)
        } else {
            v.to_string()
        }
    };
    let observed = format!("{} = {}", spec.key, show(value));
    if value >= spec.recommended {
        return ok(spec.id, observed);
    }
    let severity = if spec.critical_below.is_some_and(|c| value < c) {
        Severity::Critical
    } else {
        Severity::Warning
    };
    finding(
        spec.id,
        severity,
        observed,
        Some(format!("at least {}", show(spec.recommended))),
        spec.reason,
        Some(sysctl_fix(&[(spec.key, &spec.recommended.to_string())])),
    )
}

#[derive(Clone, Copy)]
enum SoftnetKind {
    Drops,
    Squeeze,
}

/// `/proc/net/softnet_stat`: one line per CPU, hexadecimal columns processed, dropped, time_squeeze.
fn softnet(host: &Host, kind: SoftnetKind) -> Finding {
    let id = match kind {
        SoftnetKind::Drops => "softnet.drops",
        SoftnetKind::Squeeze => "softnet.squeeze",
    };
    let text = match host.read("proc/net/softnet_stat") {
        Ok(t) => t,
        Err(e) => return skipped(id, e),
    };
    let (mut processed, mut dropped, mut squeezed) = (0u64, 0u64, 0u64);
    for line in text.lines() {
        let cols: Vec<u64> = line
            .split_whitespace()
            .take(3)
            .filter_map(|c| u64::from_str_radix(c, 16).ok())
            .collect();
        if let [p, d, s] = cols[..] {
            processed += p;
            dropped += d;
            squeezed += s;
        }
    }
    match kind {
        SoftnetKind::Drops if dropped == 0 => {
            ok(id, format!("0 dropped of {processed} packets since boot"))
        }
        SoftnetKind::Drops => finding(
            id,
            Severity::Warning,
            format!("{dropped} dropped of {processed} packets since boot"),
            Some("0".to_string()),
            "A CPU's input queue was full and the kernel dropped packets before any socket saw them (counted since boot; check whether it still grows).",
            Some(format!(
                "watch -d -n1 'cat /proc/net/softnet_stat'   # does the second column still grow?\n{}",
                sysctl_fix(&[("net.core.netdev_max_backlog", "16384")])
            )),
        ),
        SoftnetKind::Squeeze if squeezed == 0 => {
            ok(id, format!("0 squeezes in {processed} packets since boot"))
        }
        SoftnetKind::Squeeze => {
            let heavy = squeezed.saturating_mul(1000) > processed;
            finding(
                id,
                if heavy {
                    Severity::Warning
                } else {
                    Severity::Info
                },
                format!("{squeezed} squeezes in {processed} packets since boot"),
                Some("as few as possible".to_string()),
                "The softirq ran out of its budget (netdev_budget or its time slice) with packets left, so the rest waited for the next round: added latency and, at the limit, drops.",
                Some(sysctl_fix(&[
                    ("net.core.netdev_budget", "600"),
                    ("net.core.netdev_budget_usecs", "8000"),
                ])),
            )
        }
    }
}

fn nic_drops(host: &Host, ifaces: &[Interface]) -> Finding {
    let id = "nic.drops";
    if ifaces.is_empty() {
        return skipped(id, "no active interface found");
    }
    let mut bad = Vec::new();
    for i in ifaces {
        let mut parts = Vec::new();
        for counter in [
            "rx_dropped",
            "rx_missed_errors",
            "rx_fifo_errors",
            "rx_errors",
            "tx_dropped",
            "tx_errors",
        ] {
            let rel = format!("sys/class/net/{}/statistics/{counter}", i.name);
            if let Ok(v) = host.read_u64(&rel)
                && v > 0
            {
                parts.push(format!("{counter}={v}"));
            }
        }
        if !parts.is_empty() {
            bad.push((i, parts.join(", ")));
        }
    }
    let Some((first, _)) = bad.first() else {
        let names: Vec<&str> = ifaces.iter().map(|i| i.name.as_str()).collect();
        return ok(id, format!("no drops or errors on {}", names.join(", ")));
    };
    let first = &first.name;
    let observed = bad
        .iter()
        .map(|(i, p)| format!("{}: {p}", i.name))
        .collect::<Vec<_>>()
        .join("; ");
    finding(
        id,
        Severity::Warning,
        observed,
        Some("0 (counters run since boot; check that they still grow)".to_string()),
        "rx_missed/rx_fifo mean the NIC's receive ring overflowed before the kernel emptied it; rx_dropped means the kernel dropped a packet (queue or socket limits); errors point at the cable, the port or the driver.",
        Some(format!(
            "ethtool -S {first} | grep -Ei 'drop|miss|fifo|err'   # which counter grows\nethtool -g {first}   # current and maximum ring sizes\nethtool -G {first} rx 4096   # bigger receive ring (up to the maximum shown)"
        )),
    )
}

fn queue_count(host: &Host, iface: &str, prefix: &str) -> usize {
    host.list(&format!("sys/class/net/{iface}/queues"))
        .iter()
        .filter(|n| n.starts_with(prefix))
        .count()
}

fn physical(ifaces: &[Interface]) -> Vec<&Interface> {
    ifaces.iter().filter(|i| i.physical).collect()
}

const NO_NIC: &str = "no physical interface (virtual machine or container)";

fn nic_queues(host: &Host, ifaces: &[Interface], cores: Option<usize>) -> Finding {
    let id = "nic.queues";
    let Some(cores) = cores else {
        return skipped(id, "number of CPUs unknown");
    };
    let nics = physical(ifaces);
    if nics.is_empty() {
        return skipped(id, NO_NIC);
    }
    let mut few = Vec::new();
    let mut seen = Vec::new();
    for i in &nics {
        let rx = queue_count(host, &i.name, "rx-");
        let tx = queue_count(host, &i.name, "tx-");
        seen.push(format!("{}: {rx} rx / {tx} tx queues", i.name));
        if rx <= 1 && cores >= 4 {
            few.push(i.name.clone());
        }
    }
    let observed = format!("{} ({cores} CPUs)", seen.join("; "));
    match few.first() {
        None => ok(id, observed),
        Some(first) => finding(
            id,
            Severity::Info,
            observed,
            Some(format!(
                "one receive queue per CPU, up to what the NIC supports ({cores})"
            )),
            "With one receive queue all incoming packets are processed by one CPU; at several Gbit/s that CPU saturates while the others idle. Spreading flows over queues (RSS) spreads the work.",
            Some(format!(
                "ethtool -l {first}   # maximum and current number of channels\nethtool -L {first} combined {cores}"
            )),
        ),
    }
}

fn nic_rps_xps(host: &Host, ifaces: &[Interface], cores: Option<usize>) -> Finding {
    let id = "nic.rps_xps";
    let Some(cores) = cores else {
        return skipped(id, "number of CPUs unknown");
    };
    let nics = physical(ifaces);
    if nics.is_empty() {
        return skipped(id, NO_NIC);
    }
    let mut unset = Vec::new();
    let mut observed = Vec::new();
    for i in &nics {
        let rx = queue_count(host, &i.name, "rx-");
        let tx = queue_count(host, &i.name, "tx-");
        let off = |dir: &str, n: usize, file: &str| -> usize {
            (0..n)
                .filter(|q| {
                    host.read(&format!("sys/class/net/{}/queues/{dir}-{q}/{file}", i.name))
                        .is_ok_and(|m| m.chars().all(|c| c == '0' || c == ','))
                })
                .count()
        };
        let rps_off = off("rx", rx, "rps_cpus");
        let xps_off = off("tx", tx, "xps_cpus");
        observed.push(format!(
            "{}: RPS off on {rps_off}/{rx} rx queues, XPS off on {xps_off}/{tx} tx queues",
            i.name
        ));
        if rx > 0 && rx < cores && rps_off == rx {
            unset.push(i.name.clone());
        }
    }
    let observed = observed.join("; ");
    match unset.first() {
        None => ok(id, observed),
        Some(name) => finding(
            id,
            Severity::Info,
            observed,
            Some(format!(
                "RPS on every receive queue when there are fewer queues than CPUs (mask {})",
                cpu_mask(cores)
            )),
            "RPS spreads the protocol processing of one receive queue over several CPUs. It helps when the NIC has fewer queues than the host has CPUs; with RSS on every CPU it is not needed.",
            Some(format!(
                "echo {} > /sys/class/net/{name}/queues/rx-0/rps_cpus   # for every rx-N\nsysctl -w net.core.rps_sock_flow_entries=32768",
                cpu_mask(cores)
            )),
        ),
    }
}

/// `/proc/interrupts`: a header `CPU0 CPU1 ...`, then `IRQ: counts... chip name`.
fn nic_irq_affinity(host: &Host, ifaces: &[Interface], cores: Option<usize>) -> Finding {
    let id = "nic.irq_affinity";
    let nics = physical(ifaces);
    if nics.is_empty() {
        return skipped(id, NO_NIC);
    }
    let text = match host.read("proc/interrupts") {
        Ok(t) => t,
        Err(e) => return skipped(id, e),
    };
    let mut lines = text.lines();
    let ncpu = lines.next().map_or(0, |h| h.split_whitespace().count());
    let cores = cores.unwrap_or(ncpu);
    if ncpu < 2 || cores < 4 {
        return ok(id, format!("{cores} CPUs: nothing to spread"));
    }
    let body: Vec<&str> = lines.collect();
    let mut observed = Vec::new();
    let mut piled: Vec<(String, Vec<String>)> = Vec::new();
    for i in &nics {
        let mut per_cpu = vec![0u64; ncpu];
        let mut irqs = Vec::new();
        for line in &body {
            let Some((irq, rest)) = line.split_once(':') else {
                continue;
            };
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            let counts: Vec<u64> = tokens
                .iter()
                .take(ncpu)
                .map_while(|t| t.parse().ok())
                .collect();
            let label = tokens.get(counts.len()..).unwrap_or_default().join(" ");
            if !label.contains(i.name.as_str()) {
                continue;
            }
            irqs.push(irq.trim().to_string());
            for (slot, c) in per_cpu.iter_mut().zip(&counts) {
                *slot += c;
            }
        }
        let total: u64 = per_cpu.iter().sum();
        if irqs.is_empty() || total < 1000 {
            continue;
        }
        let (busiest, top) = per_cpu
            .iter()
            .enumerate()
            .max_by_key(|(_, c)| **c)
            .map_or((0, 0), |(n, c)| (n, *c));
        let sharing = per_cpu.iter().filter(|c| **c * 50 > total).count();
        observed.push(format!(
            "{}: {} IRQs, {}% of the interrupts on CPU{busiest} ({sharing} CPUs take more than 2%)",
            i.name,
            irqs.len(),
            top * 100 / total,
        ));
        if top * 10 > total * 9 {
            piled.push((i.name.clone(), irqs));
        }
    }
    if observed.is_empty() {
        return ok(id, "no NIC interrupts counted yet");
    }
    let observed = observed.join("; ");
    match piled.first() {
        None => ok(id, observed),
        Some((name, irqs)) => finding(
            id,
            Severity::Warning,
            observed,
            Some("interrupts spread over several CPUs".to_string()),
            "When one CPU takes (almost) all of a NIC's interrupts it also runs the receive softirqs and saturates first, long before the link does.",
            Some(format!(
                "systemctl enable --now irqbalance   # or pin them yourself, one CPU per queue IRQ of {name}:\nfor irq in {}; do echo <cpu> > /proc/irq/$irq/smp_affinity_list; done",
                irqs.iter().take(8).cloned().collect::<Vec<_>>().join(" ")
            )),
        ),
    }
}

/// Ring sizes and offload flags exist only behind the `ethtool` ioctl, which is not exposed in
/// `/proc` or `/sys` and needs `unsafe` to call: reported as skipped with the commands to read them.
fn nic_offload(ifaces: &[Interface]) -> Finding {
    let name = ifaces
        .iter()
        .find(|i| i.physical)
        .or(ifaces.first())
        .map_or("<interface>", |i| i.name.as_str());
    let mut f = skipped(
        "nic.offload",
        "ring sizes and offload flags (GRO/GSO/TSO, UDP segmentation) are not readable without the ethtool ioctl",
    );
    f.recommended =
        Some("GRO and GSO on; tx-udp-segmentation on for unicast UDP outputs".to_string());
    f.fix = Some(format!(
        "ethtool -g {name}   # ring sizes: raise rx towards the maximum if nic.drops shows misses\nethtool -k {name} | grep -E 'generic-receive-offload|generic-segmentation-offload|tx-udp-segmentation|rx-udp-gro-forwarding'"
    ));
    f
}

fn qdisc_default(host: &Host) -> Finding {
    let id = "qdisc.default";
    let value = match host.read("proc/sys/net/core/default_qdisc") {
        Ok(v) => v,
        Err(e) => return skipped(id, e),
    };
    let observed = format!("net.core.default_qdisc = {value}");
    if value == "fq" {
        return ok(id, observed);
    }
    finding(
        id,
        Severity::Info,
        observed,
        Some("fq (only needed for settings.net.txtime)".to_string()),
        "New interfaces get this qdisc. Kernel pacing of CBR outputs needs fq (or etf) on the interface that sends them; the default only applies to interfaces created or reset afterwards.",
        Some(sysctl_fix(&[("net.core.default_qdisc", "fq")])),
    )
}

/// `mq, pfifo_fast, pfifo_fast, ...` -> `mq, pfifo_fast x8` (a multi-queue NIC has a child per queue).
fn summarize_kinds(kinds: &[&str]) -> String {
    let mut out: Vec<(&str, usize)> = Vec::new();
    for k in kinds {
        match out.iter_mut().find(|(name, _)| name == k) {
            Some((_, n)) => *n += 1,
            None => out.push((k, 1)),
        }
    }
    out.iter()
        .map(|(k, n)| {
            if *n > 1 {
                format!("{k} x{n}")
            } else {
                (*k).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn qdisc_interfaces(host: &Host, ifaces: &[Interface]) -> Finding {
    let id = "qdisc.interfaces";
    let qdiscs = match &host.qdiscs {
        Ok(q) => q,
        Err(e) => return skipped(id, e.clone()),
    };
    let mut rows = Vec::new();
    let mut without = Vec::new();
    for i in ifaces {
        let kinds: Vec<&str> = qdiscs
            .iter()
            .find(|(n, _)| *n == i.name)
            .map(|(_, k)| k.iter().map(String::as_str).collect())
            .unwrap_or_default();
        let paced = kinds.iter().any(|k| *k == "fq" || *k == "etf");
        rows.push(format!(
            "{}: {}{}",
            i.name,
            if kinds.is_empty() {
                "none".to_string()
            } else {
                summarize_kinds(&kinds)
            },
            if paced {
                " (honours transmit times)"
            } else {
                ""
            }
        ));
        if !paced {
            without.push(i.name.clone());
        }
    }
    if rows.is_empty() {
        return skipped(id, "no active interface found");
    }
    let observed = rows.join("; ");
    let Some(first) = without.first() else {
        return ok(id, observed);
    };
    // A missing fq is only a problem for an operator who asked for kernel pacing.
    let wanted = host.wanted.txtime;
    finding(
        id,
        if wanted {
            Severity::Warning
        } else {
            Severity::Info
        },
        observed,
        Some("fq (or etf) on every interface that sends paced UDP".to_string()),
        if wanted {
            "settings.net.txtime is on, but an output on an interface without fq or etf falls back to the user-space pacer (about 2.5 times the pacer CPU, see docs/perf.md)."
        } else {
            "Only matters when you turn on settings.net.txtime: kernel pacing halves the pacer CPU at the same or better PCR timing (docs/perf.md), but needs fq or etf on the sending interface."
        },
        Some(format!(
            "tc qdisc replace dev {first} root fq   # multi-queue NIC: root mq with an fq child per queue, or set default_qdisc=fq and re-create the qdisc\ntc qdisc show dev {first}"
        )),
    )
}

/// `/proc/net/route`: destination and mask are little-endian hexadecimal, so 224.0.0.0/4 is
/// `000000E0` and `000000F0`.
fn multicast_route(host: &Host) -> Finding {
    let id = "multicast.route";
    let text = match host.read("proc/net/route") {
        Ok(t) => t,
        Err(e) => return skipped(id, e),
    };
    let (mut multicast, mut default) = (None, None);
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let [iface, dest, _gw, _flags, _refs, _use, _metric, mask, ..] = cols[..] else {
            continue;
        };
        if dest.eq_ignore_ascii_case("000000E0") && mask.eq_ignore_ascii_case("000000F0") {
            multicast = Some(iface.to_string());
        } else if dest == "00000000" && mask == "00000000" && default.is_none() {
            default = Some(iface.to_string());
        }
    }
    let fix = "name the interface in the config (`interface` on UDP inputs and outputs), or add a route:\nip route add 224.0.0.0/4 dev <interface>   # the interface that faces your multicast network";
    let recommended = "a 224.0.0.0/4 route on the interface that faces the multicast sources";
    match (multicast, default) {
        (Some(i), _) => ok(id, format!("224.0.0.0/4 via {i}")),
        (None, Some(i)) => finding(
            id,
            Severity::Info,
            format!("no multicast route; multicast follows the default route via {i}"),
            Some(recommended.to_string()),
            "Without a multicast route, joins and multicast sends use the default route's interface, which is usually the wrong one on a host with a separate multicast network.",
            Some(fix.to_string()),
        ),
        (None, None) => finding(
            id,
            Severity::Warning,
            "no multicast route and no default route",
            Some(recommended.to_string()),
            "Multicast outputs fail with \"network is unreachable\" and inputs cannot join a group unless the config names the interface.",
            Some(fix.to_string()),
        ),
    }
}

/// The effective `rp_filter` of an interface is the larger of `conf/all` and `conf/<if>`.
fn multicast_rp_filter(host: &Host, ifaces: &[Interface]) -> Finding {
    let id = "multicast.rp_filter";
    let all = match host.read_u64("proc/sys/net/ipv4/conf/all/rp_filter") {
        Ok(v) => v,
        Err(e) => return skipped(id, e),
    };
    let mut strict = Vec::new();
    let mut rows = vec![format!("all={all}")];
    for i in ifaces {
        let Ok(v) = host.read_u64(&format!("proc/sys/net/ipv4/conf/{}/rp_filter", i.name)) else {
            continue;
        };
        let effective = v.max(all);
        rows.push(format!("{}={effective}", i.name));
        if effective == 1 {
            strict.push(i.name.clone());
        }
    }
    let observed = format!("effective net.ipv4.conf.*.rp_filter: {}", rows.join(", "));
    let Some(first) = strict.first() else {
        return ok(id, observed);
    };
    let iface_key = format!("net.ipv4.conf.{first}.rp_filter");
    finding(
        id,
        Severity::Warning,
        observed,
        Some("2 (loose) or 0 on interfaces that receive multicast".to_string()),
        "Strict reverse path filtering drops a packet whose source address is not routed back through the interface it arrived on, which is normal for multicast from a contribution network: the stream arrives but nothing is delivered.",
        Some(format!(
            "{}\n# the effective value is the larger of 'all' and the interface's own, so lower both",
            sysctl_fix(&[("net.ipv4.conf.all.rp_filter", "2"), (&iface_key, "2")])
        )),
    )
}

/// `/proc/net/igmp`: an interface line is `idx device : groups querier-version`, followed by
/// indented lines for its groups.
fn multicast_igmp(host: &Host) -> Finding {
    let id = "multicast.igmp";
    let text = match host.read("proc/net/igmp") {
        Ok(t) => t,
        Err(e) => return skipped(id, e),
    };
    let mut rows = Vec::new();
    let mut old = false;
    for line in text.lines().skip(1) {
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        let [_idx, dev, ":", count, version, ..] = cols[..] else {
            continue;
        };
        if dev == "lo" {
            continue;
        }
        let groups: u32 = count.parse().unwrap_or(0);
        // Every interface has 224.0.0.1; more means somebody joined a group.
        if groups > 1 {
            if version.starts_with("V1") || version.starts_with("V2") {
                old = true;
            }
            rows.push(format!(
                "{dev}: querier {version}, {} groups joined",
                groups - 1
            ));
        }
    }
    let forced = host
        .read_u64("proc/sys/net/ipv4/conf/all/force_igmp_version")
        .unwrap_or(0);
    let mut observed = if rows.is_empty() {
        "no multicast group joined at the moment".to_string()
    } else {
        rows.join("; ")
    };
    if forced != 0 {
        let _ = write!(observed, "; force_igmp_version={forced}");
    }
    if !old && forced == 0 {
        return ok(id, observed);
    }
    finding(
        id,
        Severity::Info,
        observed,
        Some("IGMPv3 where the network supports it".to_string()),
        "IGMPv1/v2 queriers cannot do source-specific joins (a stream input with a `source`), and a switch without a querier or snooping can stop forwarding a group after a few minutes.",
        Some("sysctl -w net.ipv4.conf.all.force_igmp_version=0   # let the kernel follow the querier\n# the querier is the switch or router: enable IGMPv3 there, and an IGMP querier on the VLAN".to_string()),
    )
}

fn cpu_governor(host: &Host) -> Finding {
    let id = "cpu.governor";
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for cpu in host.list("sys/devices/system/cpu") {
        let is_cpu = cpu
            .strip_prefix("cpu")
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if !is_cpu {
            continue;
        }
        let rel = format!("sys/devices/system/cpu/{cpu}/cpufreq/scaling_governor");
        if let Ok(g) = host.read(&rel) {
            *counts.entry(g).or_default() += 1;
        }
    }
    if counts.is_empty() {
        return skipped(
            id,
            "no cpufreq on this host (virtual machine, or the driver is absent)",
        );
    }
    let observed = counts
        .iter()
        .map(|(g, n)| format!("{g} on {n} CPUs"))
        .collect::<Vec<_>>()
        .join(", ");
    if counts.keys().all(|g| g == "performance") {
        return ok(id, observed);
    }
    finding(
        id,
        Severity::Info,
        observed,
        Some("performance on hosts that must pace streams precisely".to_string()),
        "A CPU that clocks down between wake-ups answers the pacer thread later and ramps up under load, which adds jitter to paced outputs.",
        Some("cpupower frequency-set -g performance   # or: echo performance | tee /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor".to_string()),
    )
}

fn cpu_clocksource(host: &Host) -> Finding {
    let id = "cpu.clocksource";
    let value = match host.read("sys/devices/system/clocksource/clocksource0/current_clocksource") {
        Ok(v) => v,
        Err(e) => return skipped(id, e),
    };
    let observed = format!("current_clocksource = {value}");
    let fine = [
        "tsc",
        "kvm-clock",
        "arch_sys_counter",
        "hyperv_clocksource_tsc_page",
    ];
    if fine.contains(&value.as_str()) {
        return ok(id, observed);
    }
    let slow = ["hpet", "acpi_pm", "jiffies"].contains(&value.as_str());
    finding(
        id,
        if slow { Severity::Warning } else { Severity::Info },
        observed,
        Some("tsc (or kvm-clock in a virtual machine)".to_string()),
        "The pacer reads the clock for every datagram. Reading hpet or acpi_pm takes microseconds and traps in a virtual machine, which costs CPU and adds jitter.",
        Some("cat /sys/devices/system/clocksource/clocksource0/available_clocksource\necho tsc > /sys/devices/system/clocksource/clocksource0/current_clocksource   # or boot with clocksource=tsc".to_string()),
    )
}

/// `Max open files  <soft>  <hard>  files` in `/proc/self/limits`.
fn limits_nofile(host: &Host) -> Finding {
    let id = "limits.nofile";
    let text = match host.read("proc/self/limits") {
        Ok(t) => t,
        Err(e) => return skipped(id, e),
    };
    const PREFIX: &str = "Max open files";
    let Some(rest) = text.lines().find_map(|l| l.strip_prefix(PREFIX)) else {
        return skipped(id, "no `Max open files` line in /proc/self/limits");
    };
    let cols: Vec<&str> = rest.split_whitespace().collect();
    let parse = |s: Option<&&str>| match s {
        Some(&"unlimited") => Some(u64::MAX),
        Some(v) => v.parse::<u64>().ok(),
        None => None,
    };
    let (Some(soft), Some(hard)) = (parse(cols.first()), parse(cols.get(1))) else {
        return skipped(id, format!("cannot parse {rest:?}"));
    };
    let show = |v: u64| {
        if v == u64::MAX {
            "unlimited".to_string()
        } else {
            v.to_string()
        }
    };
    let observed = format!(
        "soft {}, hard {} (the limit of this command; the service has its own)",
        show(soft),
        show(hard)
    );
    let severity = if soft < 4096 {
        Severity::Critical
    } else if soft < 65_536 {
        Severity::Warning
    } else {
        return ok(id, observed);
    };
    finding(
        id,
        severity,
        observed,
        Some("at least 65536 for the gammity service (the packaged unit sets 1048576)".to_string()),
        "Every input, output, viewer connection and DVR file takes a file descriptor. At the limit gammity cannot accept viewers or open inputs (\"too many open files\").",
        Some("gammity service install   # the unit sets LimitNOFILE=1048576; in your own unit: LimitNOFILE=1048576\ngrep 'open files' /proc/$(pidof gammity)/limits   # the running service's limit\nulimit -n 1048576   # for a shell that starts gammity by hand (needs a high hard limit)".to_string()),
    )
}
