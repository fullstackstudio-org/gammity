//! Host and process numbers for `GET /system` and `system.stats`.
//!
//! On Linux everything comes from `/proc`; elsewhere (development on macOS) the fields that
//! cannot be read are simply absent. The parsers are pure functions on the file contents so
//! they are tested on every platform.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use crate::dto::NetRate;

/// Clock ticks per second used by `/proc/<pid>/stat` (`USER_HZ`, 100 on every Linux target
/// gammity supports).
const CLOCK_TICKS: f64 = 100.0;

/// Process CPU time in clock ticks (user + system) from the contents of `/proc/self/stat`.
pub(crate) fn parse_proc_stat_ticks(stat: &str) -> Option<u64> {
    // The command name is in parentheses and may contain spaces; skip past the last ')'.
    let rest = stat.get(stat.rfind(')')? + 1..)?;
    let mut fields = rest.split_whitespace();
    // `rest` starts at field 3 (state); utime and stime are fields 14 and 15.
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime + stime)
}

/// `(busy, total)` jiffies of the host from the first line of `/proc/stat`.
pub(crate) fn parse_host_cpu(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().next()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "cpu" {
        return None;
    }
    let values: Vec<u64> = parts.filter_map(|p| p.parse().ok()).collect();
    if values.len() < 4 {
        return None;
    }
    let idle = values[3] + values.get(4).copied().unwrap_or(0);
    let total: u64 = values.iter().take(8).sum();
    Some((total.saturating_sub(idle), total))
}

/// A `Key:   123 kB` line of `/proc/<pid>/status` or `/proc/meminfo`, in bytes for kB values.
pub(crate) fn parse_kv_bytes(text: &str, key: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with(key))?;
    let rest = line.get(key.len()..)?.strip_prefix(':')?.trim();
    let mut parts = rest.split_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    match parts.next() {
        Some("kB") => Some(n * 1024),
        _ => Some(n),
    }
}

/// Load averages from `/proc/loadavg`.
pub(crate) fn parse_loadavg(text: &str) -> Option<(f32, f32, f32)> {
    let mut parts = text.split_whitespace();
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

/// `(name, rx_bytes, tx_bytes)` per interface from `/proc/net/dev`, without loopback.
pub(crate) fn parse_net_dev(text: &str) -> Vec<(String, u64, u64)> {
    text.lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let name = name.trim();
            if name == "lo" {
                return None;
            }
            let nums: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect();
            Some((name.to_owned(), *nums.first()?, *nums.get(8)?))
        })
        .collect()
}

/// A reading of the host at one moment.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sample {
    pub(crate) process_ticks: Option<u64>,
    pub(crate) host_cpu: Option<(u64, u64)>,
    pub(crate) net: HashMap<String, (u64, u64)>,
}

/// Static and instantaneous values that need no previous sample.
#[derive(Debug, Clone, Default)]
pub(crate) struct Gauges {
    pub(crate) rss_bytes: Option<u64>,
    pub(crate) threads: Option<u32>,
    pub(crate) load: Option<(f32, f32, f32)>,
    pub(crate) mem_total: Option<u64>,
    pub(crate) mem_available: Option<u64>,
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Reads the counters that need two samples to become rates.
pub(crate) fn read_sample() -> Sample {
    Sample {
        process_ticks: read("/proc/self/stat").and_then(|s| parse_proc_stat_ticks(&s)),
        host_cpu: read("/proc/stat").and_then(|s| parse_host_cpu(&s)),
        net: read("/proc/net/dev")
            .map(|s| {
                parse_net_dev(&s)
                    .into_iter()
                    .map(|(n, rx, tx)| (n, (rx, tx)))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// CPU time (user + system) the process used so far, in seconds.
pub(crate) fn process_cpu_seconds() -> Option<f64> {
    let ticks = read("/proc/self/stat").and_then(|s| parse_proc_stat_ticks(&s))?;
    // Clock ticks are far below 2^52, so the conversion is exact.
    #[allow(clippy::cast_precision_loss)]
    Some(ticks as f64 / CLOCK_TICKS)
}

/// Number of open file descriptors of the process.
pub(crate) fn open_fds() -> Option<u64> {
    let dir = std::fs::read_dir("/proc/self/fd").ok()?;
    // The listing itself holds one descriptor open.
    Some((dir.count() as u64).saturating_sub(1))
}

/// Reads the values that need no previous sample.
pub(crate) fn read_instant() -> Gauges {
    let status = read("/proc/self/status");
    let meminfo = read("/proc/meminfo");
    Gauges {
        rss_bytes: status.as_deref().and_then(|s| parse_kv_bytes(s, "VmRSS")),
        threads: status
            .as_deref()
            .and_then(|s| parse_kv_bytes(s, "Threads"))
            .and_then(|n| u32::try_from(n).ok()),
        load: read("/proc/loadavg").and_then(|s| parse_loadavg(&s)),
        mem_total: meminfo
            .as_deref()
            .and_then(|s| parse_kv_bytes(s, "MemTotal")),
        mem_available: meminfo
            .as_deref()
            .and_then(|s| parse_kv_bytes(s, "MemAvailable")),
    }
}

/// Turns consecutive samples into percentages and rates.
#[derive(Debug)]
pub(crate) struct Rates {
    cores: f64,
    last: Option<(Instant, Sample)>,
}

/// Rates between two samples.
#[derive(Debug, Clone, Default)]
pub(crate) struct RateValues {
    pub(crate) cpu_percent: Option<f32>,
    pub(crate) host_cpu_percent: Option<f32>,
    pub(crate) net: Vec<NetRate>,
}

impl Rates {
    pub(crate) fn new() -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            cores: cores as f64,
            last: None,
        }
    }

    /// Takes a new sample and computes the rates since the previous one.
    pub(crate) fn update(&mut self, now: Instant, sample: Sample) -> RateValues {
        let mut out = RateValues::default();
        let mut net: Vec<(&String, &(u64, u64))> = sample.net.iter().collect();
        net.sort_by(|a, b| a.0.cmp(b.0));
        if let Some((then, prev)) = &self.last {
            let secs = now.duration_since(*then).as_secs_f64().max(0.001);
            if let (Some(a), Some(b)) = (prev.process_ticks, sample.process_ticks) {
                let cpu = b.saturating_sub(a) as f64 / CLOCK_TICKS / secs / self.cores * 100.0;
                out.cpu_percent = Some(cpu.clamp(0.0, 100.0) as f32);
            }
            if let (Some((pb, pt)), Some((nb, nt))) = (prev.host_cpu, sample.host_cpu)
                && nt > pt
            {
                let busy = nb.saturating_sub(pb) as f64 / (nt - pt) as f64 * 100.0;
                out.host_cpu_percent = Some(busy.clamp(0.0, 100.0) as f32);
            }
            out.net = net
                .iter()
                .map(|(name, (rx, tx))| {
                    let (prx, ptx) = prev.net.get(*name).copied().unwrap_or((*rx, *tx));
                    NetRate {
                        name: (*name).clone(),
                        rx_bps: rate(prx, *rx, secs),
                        tx_bps: rate(ptx, *tx, secs),
                        rx_bytes: *rx,
                        tx_bytes: *tx,
                    }
                })
                .collect();
        } else {
            out.net = net
                .iter()
                .map(|(name, (rx, tx))| NetRate {
                    name: (*name).clone(),
                    rx_bps: 0,
                    tx_bps: 0,
                    rx_bytes: *rx,
                    tx_bytes: *tx,
                })
                .collect();
        }
        self.last = Some((now, sample));
        out
    }
}

fn rate(prev: u64, now: u64, secs: f64) -> u64 {
    (now.saturating_sub(prev) as f64 / secs).round() as u64
}

/// The host name, where it can be read.
pub(crate) fn hostname() -> Option<String> {
    let name = read("/proc/sys/kernel/hostname").or_else(|| read("/etc/hostname"))?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The CPU model from the contents of `/proc/cpuinfo` (the first `model name` line; ARM
/// kernels have `Model` or `Hardware` instead).
pub(crate) fn parse_cpu_model(cpuinfo: &str) -> Option<String> {
    for key in ["model name", "Model", "Hardware"] {
        let found = cpuinfo.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            (k.trim() == key).then(|| v.split_whitespace().collect::<Vec<_>>().join(" "))
        });
        if let Some(v) = found.filter(|v| !v.is_empty()) {
            return Some(v);
        }
    }
    None
}

/// The CPU model of this host, where it can be read.
pub(crate) fn cpu_model() -> Option<String> {
    parse_cpu_model(&read("/proc/cpuinfo")?)
}

/// `(total, free)` bytes of the file system that holds `path`, or of its nearest existing
/// parent (the data directory may not be created yet).
pub(crate) fn disk_usage(path: &std::path::Path) -> Option<(u64, u64)> {
    let existing = path.ancestors().find(|p| p.exists())?;
    let st = rustix::fs::statvfs(existing).ok()?;
    let unit = if st.f_frsize == 0 {
        st.f_bsize
    } else {
        st.f_frsize
    };
    Some((
        st.f_blocks.saturating_mul(unit),
        st.f_bavail.saturating_mul(unit),
    ))
}

/// Finds an executable `ffmpeg` in `PATH`.
pub(crate) fn find_ffmpeg() -> Option<PathBuf> {
    find_in_path("ffmpeg", &std::env::var_os("PATH")?)
}

fn find_in_path(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parses_process_ticks_with_spaces_in_the_name() {
        let stat = "1234 (my (odd) name) S 1 1234 1234 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 8 0";
        assert_eq!(parse_proc_stat_ticks(stat), Some(300));
        assert_eq!(parse_proc_stat_ticks("garbage"), None);
    }

    #[test]
    fn parses_the_cpu_model() {
        let intel = "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: Intel(R)  Xeon(R) CPU E5-2680 v4 @ 2.40GHz\nmodel name\t: other\n";
        assert_eq!(
            parse_cpu_model(intel).as_deref(),
            Some("Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz")
        );
        assert_eq!(
            parse_cpu_model("Hardware\t: BCM2835\n").as_deref(),
            Some("BCM2835")
        );
        assert_eq!(parse_cpu_model("processor : 0\n"), None);
    }

    #[test]
    fn disk_usage_walks_up_to_an_existing_parent() {
        let dir = std::env::temp_dir().join("gammity-no-such-dir/data");
        let (total, free) = disk_usage(&dir).expect("the temp dir exists");
        assert!(total > 0 && free <= total);
    }

    #[test]
    fn parses_host_cpu() {
        let stat = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 1 2 3 4";
        assert_eq!(parse_host_cpu(stat), Some((150, 1000)));
        assert_eq!(parse_host_cpu("intr 1 2"), None);
    }

    #[test]
    fn parses_status_and_meminfo() {
        let status = "Name:\tgammity\nVmRSS:\t   2048 kB\nThreads:\t12\n";
        assert_eq!(parse_kv_bytes(status, "VmRSS"), Some(2048 * 1024));
        assert_eq!(parse_kv_bytes(status, "Threads"), Some(12));
        assert_eq!(parse_kv_bytes(status, "Missing"), None);
        let mem = "MemTotal:       16384 kB\nMemAvailable:    4096 kB\n";
        assert_eq!(parse_kv_bytes(mem, "MemAvailable"), Some(4096 * 1024));
    }

    #[test]
    fn parses_loadavg_and_net_dev() {
        assert_eq!(
            parse_loadavg("0.52 0.40 0.30 1/200 999\n"),
            Some((0.52, 0.40, 0.30))
        );
        let net = "Inter-|   Receive |  Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n    lo: 10 1 0 0 0 0 0 0 10 1 0 0 0 0 0 0\n  eth0: 1000 5 0 0 0 0 0 0 2000 6 0 0 0 0 0 0\n";
        assert_eq!(parse_net_dev(net), vec![("eth0".to_owned(), 1000, 2000)]);
    }

    #[test]
    fn rates_follow_the_samples() {
        let mut rates = Rates {
            cores: 2.0,
            last: None,
        };
        let t0 = Instant::now();
        let first = Sample {
            process_ticks: Some(0),
            host_cpu: Some((0, 100)),
            net: HashMap::from([("eth0".to_owned(), (1000, 0))]),
        };
        assert_eq!(rates.update(t0, first).cpu_percent, None);
        let second = Sample {
            process_ticks: Some(100),
            host_cpu: Some((50, 200)),
            net: HashMap::from([("eth0".to_owned(), (3000, 500))]),
        };
        let v = rates.update(t0 + Duration::from_secs(2), second);
        // 100 ticks = 1 s of CPU over 2 s on 2 cores = 25 %.
        assert_eq!(v.cpu_percent, Some(25.0));
        assert_eq!(v.host_cpu_percent, Some(50.0));
        assert_eq!(v.net[0].rx_bps, 1000);
        assert_eq!(v.net[0].tx_bps, 250);
    }

    #[test]
    fn finds_executables_in_a_path() {
        let found = find_in_path("sh", std::ffi::OsStr::new("/nonexistent:/bin:/usr/bin"));
        assert!(found.is_some());
        assert!(find_in_path("definitely-not-a-program", std::ffi::OsStr::new("/bin")).is_none());
    }
}
