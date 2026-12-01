//! System checks: file limits, CPU governor, time synchronisation, disks and memory.

use std::collections::HashSet;
use std::path::Path;

use super::tune;
use super::{
    Check, CheckCategory, CheckStatus, Context, DOCS_PERF, DOCS_TUNE, Fix, TUNE_COMMAND, bytes,
    from_finding,
};
use crate::doctor::net::{self, Host};

const SYS: CheckCategory = CheckCategory::System;

pub(super) fn checks(ctx: &Context) -> Vec<Check> {
    let host = &ctx.host;
    let mut out = vec![
        nofile(host),
        fs_limits(host),
        time_sync(host),
        memory(host),
        swap(host),
    ];
    out.extend(disks(ctx));
    out.push(irqbalance(host));

    let report = net::run(host);
    let map: &[(&str, &str, &str, &str)] = &[
        (
            "cpu.governor",
            "system.governor",
            "CPU frequency governor",
            DOCS_TUNE,
        ),
        (
            "cpu.clocksource",
            "system.clocksource",
            "Clock source",
            DOCS_PERF,
        ),
        (
            "kernel.version",
            "system.kernel",
            "Kernel version",
            DOCS_PERF,
        ),
    ];
    for (doctor_id, id, title, docs) in map {
        if let Some(f) = report.findings.iter().find(|f| f.id == *doctor_id) {
            out.push(from_finding(f, id, SYS, title, docs));
        }
    }
    out
}

/// The soft and hard `Max open files` of this process (the gammity service when served by it).
fn parse_nofile(limits: &str) -> Option<(u64, u64)> {
    let rest = limits
        .lines()
        .find_map(|l| l.strip_prefix("Max open files"))?;
    let cols: Vec<&str> = rest.split_whitespace().collect();
    let parse = |s: Option<&&str>| match s {
        Some(&"unlimited") => Some(u64::MAX),
        Some(v) => v.parse::<u64>().ok(),
        None => None,
    };
    Some((parse(cols.first())?, parse(cols.get(1))?))
}

fn limit(v: u64) -> String {
    if v == u64::MAX {
        "unlimited".to_owned()
    } else {
        v.to_string()
    }
}

/// Every input, output, viewer and DVR file takes a descriptor.
fn nofile(host: &Host) -> Check {
    let id = "system.nofile";
    let title = "Open files limit of gammity";
    let text = match host.read("proc/self/limits") {
        Ok(t) => t,
        Err(e) => return Check::unknown(id, SYS, title, e),
    };
    let Some((soft, hard)) = parse_nofile(&text) else {
        return Check::unknown(
            id,
            SYS,
            title,
            "no `Max open files` line in /proc/self/limits",
        );
    };
    let current = format!("soft {}, hard {}", limit(soft), limit(hard));
    let recommended = format!("{} (LimitNOFILE of gammity.service)", tune::LIMIT_NOFILE);
    let detail = "Every input, output, viewer connection and DVR file takes a file descriptor. At \
                  the limit gammity cannot accept viewers or open inputs (\"too many open \
                  files\"). This is the limit of the running gammity process.";
    let status = if soft < 4096 {
        CheckStatus::Fail
    } else if soft < 65_536 {
        CheckStatus::Warn
    } else if soft < tune::LIMIT_NOFILE {
        CheckStatus::Info
    } else {
        return Check::new(id, SYS, title, CheckStatus::Ok, current)
            .recommended(recommended)
            .detail(detail);
    };
    Check::new(id, SYS, title, status, current)
        .recommended(recommended)
        .detail(detail)
        .fix(
            Fix::tune(
                format!(
                    "The packaged unit sets LimitNOFILE={n}; the tune script writes it into a \
                     drop-in too. In your own unit add `LimitNOFILE={n}`. Restart gammity \
                     afterwards.",
                    n = tune::LIMIT_NOFILE
                ),
                Some(format!(
                    "{TUNE_COMMAND}\nsudo systemctl restart gammity\ngrep 'open files' /proc/$(pidof gammity)/limits"
                )),
            ),
        )
}

/// `fs.nr_open` and `fs.file-max`: the kernel ceilings behind `LimitNOFILE`.
fn fs_limits(host: &Host) -> Check {
    let id = "system.fs_limits";
    let title = "Kernel file limits";
    let (open, max) = (
        host.read_u64("proc/sys/fs/nr_open"),
        host.read_u64("proc/sys/fs/file-max"),
    );
    let (open, max) = match (open, max) {
        (Ok(o), Ok(m)) => (o, m),
        (Err(e), _) | (_, Err(e)) => return Check::unknown(id, SYS, title, e),
    };
    let current = format!("nr_open {open}, file-max {max}");
    let recommended = format!("nr_open {}, file-max {}", tune::NR_OPEN, tune::FILE_MAX);
    let detail = "nr_open is the per-process ceiling: the kernel refuses a LimitNOFILE above it. \
                  file-max is the system-wide ceiling; every input, output and viewer takes a \
                  descriptor.";
    let mut low = Vec::new();
    if open < tune::NR_OPEN {
        low.push(("fs.nr_open", tune::NR_OPEN));
    }
    if max < tune::FILE_MAX {
        low.push(("fs.file-max", tune::FILE_MAX));
    }
    if low.is_empty() {
        return Check::new(id, SYS, title, CheckStatus::Ok, current)
            .recommended(recommended)
            .detail(detail);
    }
    let args: Vec<String> = low.iter().map(|(k, v)| format!("{k}={v}")).collect();
    Check::new(id, SYS, title, CheckStatus::Warn, current)
        .recommended(recommended)
        .detail(detail)
        .fix(Fix::tune(
            format!(
                "Set the values now with sysctl, or run the tune script, which keeps them: {TUNE_COMMAND}"
            ),
            Some(format!("sudo sysctl -w {}", args.join(" "))),
        ))
}

/// The `comm` of every process (readable by everyone); `None` when `/proc` cannot be listed.
fn running(host: &Host) -> Option<HashSet<String>> {
    let pids: Vec<String> = host
        .list("proc")
        .into_iter()
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        .collect();
    if pids.is_empty() {
        return None;
    }
    Some(
        pids.iter()
            .filter_map(|p| host.read(&format!("proc/{p}/comm")).ok())
            .collect(),
    )
}

fn irqbalance(host: &Host) -> Check {
    let id = "system.irqbalance";
    let title = "irqbalance";
    let Some(procs) = running(host) else {
        return Check::unknown(id, SYS, title, "cannot list the processes in /proc");
    };
    let on = procs.contains("irqbalance");
    let detail = "irqbalance moves NIC and DVB card interrupts between CPUs. That is fine for \
                  most hosts. The tune script with --irq-affinity pins them itself and stops \
                  irqbalance (and brings it back on uninstall), because the two would undo each other.";
    Check::new(
        id,
        SYS,
        title,
        CheckStatus::Info,
        if on { "running" } else { "not running" },
    )
    .detail(detail)
}

/// Whether the clock is kept right: DVR timestamps, EPG, and the cluster's clock skew depend on it.
fn time_sync(host: &Host) -> Check {
    let id = "system.time_sync";
    let title = "Time synchronisation";
    if !host.exists("run") {
        return Check::unknown(id, SYS, title, "cannot look at /run on this host");
    }
    let procs = running(host).unwrap_or_default();
    let detail = "The clock decides the timestamps of the DVR, the EPG schedule and the clock \
                  skew between cluster nodes. A clock that drifts breaks catch-up and \
                  programme matching.";
    let recommended = "a running NTP client (chrony or systemd-timesyncd) that is synchronised";
    if host.exists("run/systemd/timesync/synchronized") {
        return Check::new(
            id,
            SYS,
            title,
            CheckStatus::Ok,
            "systemd-timesyncd, synchronised",
        )
        .recommended(recommended)
        .detail(detail);
    }
    let daemon = ["chronyd", "ntpd", "ntpd-rs", "openntpd", "ntpsec"]
        .into_iter()
        .find(|d| procs.contains(*d))
        .map(str::to_owned);
    if let Some(d) = daemon {
        // chrony and ntpd keep their state in memory; only their own tools can ask for it.
        let cmd = if d == "chronyd" {
            "chronyc tracking"
        } else {
            "ntpq -p"
        };
        return Check::new(
            id,
            SYS,
            title,
            CheckStatus::Ok,
            format!(
                "{d} is running (whether it is synchronised is not readable without its own tool)"
            ),
        )
        .recommended(recommended)
        .detail(detail)
        .fix(Fix::command(
            "Check that it is synchronised: the offset should be milliseconds.",
            cmd,
        ));
    }
    if procs.contains("systemd-timesyn") || host.exists("run/systemd/timesync") {
        return Check::new(
            id,
            SYS,
            title,
            CheckStatus::Warn,
            "systemd-timesyncd runs but has not synchronised yet",
        )
        .recommended(recommended)
        .detail(detail)
        .fix(Fix::command(
            "Check that the host can reach an NTP server (UDP 123).",
            "timedatectl timesync-status",
        ));
    }
    Check::new(id, SYS, title, CheckStatus::Warn, "no NTP client found running")
        .recommended(recommended)
        .detail(detail)
        .fix(Fix::command(
            "Install an NTP client (or switch on systemd-timesyncd).",
            "sudo apt install chrony\nsudo systemctl enable --now chrony   # or: sudo timedatectl set-ntp true",
        ))
}

fn meminfo(host: &Host, key: &str) -> Result<u64, String> {
    let text = host.read("proc/meminfo")?;
    crate::sys::parse_kv_bytes(&text, key).ok_or_else(|| format!("no {key} in /proc/meminfo"))
}

/// What is left for streams, DVR buffers and the page cache.
fn memory(host: &Host) -> Check {
    let id = "system.memory";
    let title = "Memory headroom";
    let (total, available) = match (meminfo(host, "MemTotal"), meminfo(host, "MemAvailable")) {
        (Ok(t), Ok(a)) => (t, a),
        (Err(e), _) | (_, Err(e)) => return Check::unknown(id, SYS, title, e),
    };
    if total == 0 {
        return Check::unknown(id, SYS, title, "MemTotal is 0");
    }
    let percent = available * 100 / total;
    let current = format!(
        "{} available of {} ({percent} %)",
        bytes(available),
        bytes(total)
    );
    let detail = "Memory that can be given to programs without swapping. Socket buffers, the \
                  stream buses, DVR writes and ffmpeg all grow under load.";
    let status = if percent < 5 {
        CheckStatus::Fail
    } else if percent < 10 {
        CheckStatus::Warn
    } else {
        CheckStatus::Ok
    };
    let check = Check::new(id, SYS, title, status, current)
        .recommended("at least 10 % available")
        .detail(detail);
    if status == CheckStatus::Ok {
        check
    } else {
        check.fix(Fix::command(
            "See what uses the memory; add RAM, or move streams or transcoders to another node.",
            "ps aux --sort=-rss | head -15",
        ))
    }
}

fn swap(host: &Host) -> Check {
    let id = "system.swap";
    let title = "Swap use";
    let (total, free) = match (meminfo(host, "SwapTotal"), meminfo(host, "SwapFree")) {
        (Ok(t), Ok(f)) => (t, f),
        (Err(e), _) | (_, Err(e)) => return Check::unknown(id, SYS, title, e),
    };
    let detail = "A host that swaps while carrying streams adds latency to every read of memory \
                  that was paged out, which shows up as jitter and drops.";
    if total == 0 {
        return Check::new(id, SYS, title, CheckStatus::Ok, "no swap").detail(detail);
    }
    let used = total.saturating_sub(free);
    let current = format!("{} of {} in use", bytes(used), bytes(total));
    if used == 0 {
        Check::new(id, SYS, title, CheckStatus::Ok, current).detail(detail)
    } else {
        Check::new(id, SYS, title, CheckStatus::Info, current)
            .recommended("little or none")
            .detail(detail)
    }
}

/// Free space of the data directory and the DVR directory.
fn disks(ctx: &Context) -> Vec<Check> {
    let mut out = Vec::new();
    let data = ctx.server.data_dir.as_deref();
    let dvr = ctx.server.dvr_dir.as_deref();
    if let Some(path) = data {
        out.push(disk(
            ctx,
            "system.disk_data",
            "Free space of the data directory",
            path,
            "gammity keeps its state, config history, audit log, session records and stream pictures here.",
            "`settings.data_dir`",
        ));
    }
    if let Some(path) = dvr {
        out.push(disk(
            ctx,
            "system.disk_dvr",
            "Free space of the DVR directory",
            path,
            "The archives. Below `settings.dvr.min_free_gb` gammity deletes the oldest extents (or pauses the recorders), so a full disk loses archive time first.",
            "`settings.dvr.dir`",
        ));
    }
    out
}

fn disk(ctx: &Context, id: &str, title: &str, path: &Path, detail: &str, setting: &str) -> Check {
    if !path.exists() {
        return Check::new(
            id,
            SYS,
            title,
            CheckStatus::Info,
            format!("{} does not exist yet", path.display()),
        )
        .detail(detail);
    }
    let space = match (ctx.disk)(path) {
        Ok(s) => s,
        Err(e) => return Check::unknown(id, SYS, title, e),
    };
    if space.total == 0 {
        return Check::unknown(
            id,
            SYS,
            title,
            format!("{} reports no size", path.display()),
        );
    }
    let percent = space.available * 100 / space.total;
    let current = format!(
        "{} free of {} ({percent} %) on {}",
        bytes(space.available),
        bytes(space.total),
        path.display()
    );
    let status = if percent < 3 {
        CheckStatus::Fail
    } else if percent < 10 {
        CheckStatus::Warn
    } else {
        CheckStatus::Ok
    };
    let check = Check::new(id, SYS, title, status, current)
        .recommended("at least 10 % free")
        .detail(detail);
    if status == CheckStatus::Ok {
        return check;
    }
    check.fix(Fix::command(
        format!("Free space or move the directory to a bigger disk ({setting})."),
        format!("du -xh --max-depth=1 {} | sort -h | tail", path.display()),
    ))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::DiskSpace;
    use super::super::testutil::{Tree, find};
    use super::*;

    fn limits(soft: &str, hard: &str) -> String {
        format!(
            "Limit  Soft Limit  Hard Limit  Units\nMax cpu time  unlimited  unlimited  seconds\nMax open files            {soft}              {hard}              files     \n"
        )
    }

    #[test]
    fn open_files_limit_levels() {
        for (soft, status) in [
            ("1024", CheckStatus::Fail),
            ("8192", CheckStatus::Warn),
            ("524288", CheckStatus::Info),
            ("1048576", CheckStatus::Ok),
            ("unlimited", CheckStatus::Ok),
        ] {
            let tree = Tree::new(&[("proc/self/limits", &limits(soft, "1048576"))]);
            let c = nofile(&tree.host());
            assert_eq!(c.status, status, "{soft}");
            assert_eq!(
                c.recommended.as_deref(),
                Some("1048576 (LimitNOFILE of gammity.service)")
            );
        }
        let tree = Tree::new(&[("proc/self/limits", &limits("1024", "4096"))]);
        let c = nofile(&tree.host());
        assert_eq!(c.current, "soft 1024, hard 4096");
        assert!(c.fix.unwrap().command.unwrap().contains("tune.sh install"));
        let tree = Tree::new(&[]);
        assert_eq!(nofile(&tree.host()).status, CheckStatus::Unknown);
    }

    #[test]
    fn kernel_file_limits_use_the_tune_values() {
        let tree = Tree::new(&[
            ("proc/sys/fs/nr_open", "1048576\n"),
            ("proc/sys/fs/file-max", "2097152\n"),
        ]);
        assert_eq!(fs_limits(&tree.host()).status, CheckStatus::Ok);
        let tree = Tree::new(&[
            ("proc/sys/fs/nr_open", "1048576\n"),
            ("proc/sys/fs/file-max", "800000\n"),
        ]);
        let c = fs_limits(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert_eq!(
            c.fix.unwrap().command.as_deref(),
            Some("sudo sysctl -w fs.file-max=2097152")
        );
    }

    fn procs(names: &[&'static str]) -> Vec<(String, String)> {
        names
            .iter()
            .enumerate()
            .map(|(i, n)| (format!("proc/{}/comm", 100 + i), format!("{n}\n")))
            .collect()
    }

    fn tree_with(files: &[(&str, &str)], procs: &[(String, String)]) -> Tree {
        let tree = Tree::new(files);
        for (p, c) in procs {
            tree.write(p, c);
        }
        tree
    }

    #[test]
    fn time_sync_by_daemon() {
        // timesyncd, synchronised
        let tree = tree_with(
            &[("run/systemd/timesync/synchronized", "")],
            &procs(&["systemd-timesyn"]),
        );
        assert_eq!(time_sync(&tree.host()).status, CheckStatus::Ok);
        // timesyncd, not synchronised yet
        let tree = tree_with(
            &[("run/systemd/timesync/clock", "")],
            &procs(&["systemd-timesyn"]),
        );
        let c = time_sync(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(
            c.current.contains("not synchronised yet")
                || c.current.contains("has not synchronised")
        );
        // chrony: running, state needs chronyc
        let tree = tree_with(&[("run/chrony/chronyd.pid", "1\n")], &procs(&["chronyd"]));
        let c = time_sync(&tree.host());
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(c.fix.unwrap().command.as_deref(), Some("chronyc tracking"));
        // nothing
        let tree = tree_with(&[("run/lock/x", "")], &procs(&["sshd"]));
        let c = time_sync(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(c.fix.unwrap().command.unwrap().contains("chrony"));
        // no /run at all
        let tree = Tree::new(&[]);
        assert_eq!(time_sync(&tree.host()).status, CheckStatus::Unknown);
    }

    #[test]
    fn irqbalance_is_informational() {
        let tree = tree_with(&[], &procs(&["irqbalance", "sshd"]));
        let c = irqbalance(&tree.host());
        assert_eq!(
            (c.status, c.current.as_str()),
            (CheckStatus::Info, "running")
        );
        let tree = tree_with(&[], &procs(&["sshd"]));
        assert_eq!(irqbalance(&tree.host()).current, "not running");
        let tree = Tree::new(&[]);
        assert_eq!(irqbalance(&tree.host()).status, CheckStatus::Unknown);
    }

    fn meminfo_text(total_kb: u64, avail_kb: u64, swap_kb: u64, swap_free_kb: u64) -> String {
        format!(
            "MemTotal:       {total_kb} kB\nMemAvailable:   {avail_kb} kB\nSwapTotal:      {swap_kb} kB\nSwapFree:       {swap_free_kb} kB\n"
        )
    }

    #[test]
    fn memory_headroom_levels() {
        for (avail, status) in [
            (50_000, CheckStatus::Ok),
            (8_000, CheckStatus::Warn),
            (3_000, CheckStatus::Fail),
        ] {
            let tree = Tree::new(&[("proc/meminfo", &meminfo_text(100_000, avail, 0, 0))]);
            assert_eq!(memory(&tree.host()).status, status, "{avail}");
        }
        assert_eq!(memory(&Tree::new(&[]).host()).status, CheckStatus::Unknown);
    }

    #[test]
    fn swap_is_informational() {
        let tree = Tree::new(&[("proc/meminfo", &meminfo_text(1000, 500, 0, 0))]);
        assert_eq!(swap(&tree.host()).current, "no swap");
        let tree = Tree::new(&[("proc/meminfo", &meminfo_text(1000, 500, 2048, 2048))]);
        assert_eq!(swap(&tree.host()).status, CheckStatus::Ok);
        let tree = Tree::new(&[("proc/meminfo", &meminfo_text(1000, 500, 2048, 1024))]);
        let c = swap(&tree.host());
        assert_eq!(c.status, CheckStatus::Info);
        assert_eq!(c.current, "1 MiB of 2 MiB in use");
    }

    #[test]
    fn disks_warn_below_ten_percent() {
        let tree = Tree::new(&[]);
        let data: PathBuf = tree.0.join("data");
        let dvr: PathBuf = tree.0.join("dvr");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&dvr).unwrap();
        let mut ctx = tree.context();
        ctx.server.data_dir = Some(data);
        ctx.server.dvr_dir = Some(dvr);
        for (available, status) in [
            (500, CheckStatus::Ok),
            (100, CheckStatus::Ok),
            (80, CheckStatus::Warn),
            (30, CheckStatus::Warn),
            (20, CheckStatus::Fail),
        ] {
            ctx.disk = match available {
                500 => |_| {
                    Ok(DiskSpace {
                        total: 1000,
                        available: 500,
                    })
                },
                100 => |_| {
                    Ok(DiskSpace {
                        total: 1000,
                        available: 100,
                    })
                },
                80 => |_| {
                    Ok(DiskSpace {
                        total: 1000,
                        available: 80,
                    })
                },
                30 => |_| {
                    Ok(DiskSpace {
                        total: 1000,
                        available: 30,
                    })
                },
                _ => |_| {
                    Ok(DiskSpace {
                        total: 1000,
                        available: 20,
                    })
                },
            };
            let checks = disks(&ctx);
            assert_eq!(
                find(&checks, "system.disk_data").status,
                status,
                "{available}"
            );
            assert_eq!(
                find(&checks, "system.disk_dvr").status,
                status,
                "{available}"
            );
        }
        let c = find(&disks(&ctx), "system.disk_dvr").clone();
        assert!(c.fix.unwrap().text.contains("settings.dvr.dir"));
    }

    #[test]
    fn missing_or_unreadable_disk() {
        let tree = Tree::new(&[]);
        let mut ctx = tree.context();
        ctx.server.dvr_dir = Some(tree.0.join("not-yet"));
        assert_eq!(
            find(&disks(&ctx), "system.disk_dvr").status,
            CheckStatus::Info
        );
        std::fs::create_dir_all(tree.0.join("dvr")).unwrap();
        ctx.server.dvr_dir = Some(tree.0.join("dvr"));
        let c = disks(&ctx).remove(0);
        assert_eq!(c.status, CheckStatus::Unknown);
        assert!(c.current.contains("no disk"));
        // No directories known: no disk checks.
        ctx.server.dvr_dir = None;
        assert!(disks(&ctx).is_empty());
    }

    #[test]
    fn doctor_findings_are_renamed() {
        let tree = Tree::new(&[
            ("proc/sys/kernel/osrelease", "4.15.0\n"),
            (
                "sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
                "powersave\n",
            ),
        ]);
        let checks = checks(&tree.context());
        let kernel = find(&checks, "system.kernel");
        assert_eq!(kernel.status, CheckStatus::Warn);
        let gov = find(&checks, "system.governor");
        assert_eq!(gov.status, CheckStatus::Info);
        assert_eq!(
            gov.recommended.as_deref(),
            Some("performance on hosts that must pace streams precisely")
        );
        find(&checks, "system.clocksource");
    }
}
