//! Parser and verdict tests on fixture `/proc` and `/sys` trees (the `Host::root` is injected),
//! and the golden JSON of a badly tuned host.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use super::*;

/// A fixture tree in a temporary directory, removed on drop.
struct Tree(PathBuf);

type Files = Vec<(&'static str, &'static str)>;

impl Tree {
    fn new(files: &[(&str, &str)]) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gammity-doctor-net-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for (rel, content) in files {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        Self(dir)
    }

    fn host(&self, qdiscs: &[(&str, &[&str])], txtime: bool) -> Host {
        Host {
            root: self.0.clone(),
            linux: true,
            qdiscs: Ok(qdiscs
                .iter()
                .map(|(n, k)| {
                    (
                        (*n).to_string(),
                        k.iter().map(|s| (*s).to_string()).collect(),
                    )
                })
                .collect()),
            wanted: NetSettings {
                txtime,
                ..NetSettings::default()
            },
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const LIMITS: &str = "Limit                     Soft Limit           Hard Limit           Units     \nMax cpu time              unlimited            unlimited            seconds   \nMax open files            1024                 524288               files     \nMax locked memory         8388608              8388608              bytes     \n";
const LIMITS_GOOD: &str =
    "Max open files            1048576              1048576              files     \n";

const INTERRUPTS_PILED: &str = "           CPU0       CPU1       CPU2       CPU3\n  27:     900000          0          0          0  PCI-MSI 524288-edge      eth0-TxRx-0\n  28:      90000        100          0        100  PCI-MSI 524289-edge      eth0-TxRx-1\n   1:         10          0          0          0  IO-APIC   1-edge      i8042\n";
const INTERRUPTS_SPREAD: &str = "           CPU0       CPU1       CPU2       CPU3\n  27:     250000          0          0          0  PCI-MSI 524288-edge      eth0-TxRx-0\n  28:          0     250000          0          0  PCI-MSI 524289-edge      eth0-TxRx-1\n  29:          0          0     250000          0  PCI-MSI 524290-edge      eth0-TxRx-2\n  30:          0          0          0     250000  PCI-MSI 524291-edge      eth0-TxRx-3\n";

const ROUTE_NONE: &str = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\neth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
const ROUTE_DEFAULT: &str = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\neth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\neth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
const ROUTE_MULTICAST: &str = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\neth1\t000000E0\t00000000\t0001\t0\t0\t0\t000000F0\t0\t0\t0\neth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";

const IGMP_V3: &str = "Idx\tDevice    : Count Querier\tGroup    Users Timer\tReporting\n1\tlo        :     1      V3\n\t\t\t\t010000E0     1 0:00000000\t\t0\n2\teth0      :     3      V3\n\t\t\t\tFB0000E0     1 0:00000000\t\t0\n\t\t\t\t010000E0     1 0:00000000\t\t0\n";
const IGMP_V2: &str = "Idx\tDevice    : Count Querier\tGroup    Users Timer\tReporting\n2\teth0      :     3      V2\n\t\t\t\tFB0000E0     1 0:00000000\t\t0\n\t\t\t\t010000E0     1 0:00000000\t\t0\n";

fn find<'a>(report: &'a Report, id: &str) -> &'a Finding {
    report.findings.iter().find(|f| f.id == id).unwrap()
}

fn sev(report: &Report, id: &str) -> Severity {
    find(report, id).severity
}

/// A well-tuned host with a physical `eth0` of four queues on four CPUs.
fn base() -> Files {
    vec![
        ("sys/devices/system/cpu/online", "0-3\n"),
        ("sys/class/net/lo/operstate", "unknown\n"),
        ("sys/class/net/eth0/operstate", "up\n"),
        ("sys/class/net/eth0/device/vendor", "0x8086\n"),
        ("proc/sys/kernel/osrelease", "6.8.0-45-generic\n"),
        ("proc/sys/net/core/rmem_max", "26214400\n"),
        ("proc/sys/net/core/wmem_max", "8388608\n"),
        ("proc/sys/net/core/netdev_max_backlog", "16384\n"),
        ("proc/sys/net/core/default_qdisc", "fq\n"),
        (
            "proc/net/softnet_stat",
            "0000ffff 00000000 00000000 0 0 0 0 0 0 0 0 0 0\n0000ffff 00000000 00000000 0 0 0 0 0 0 0 0 0 0\n",
        ),
        ("proc/interrupts", INTERRUPTS_SPREAD),
        ("proc/net/route", ROUTE_MULTICAST),
        ("proc/net/igmp", IGMP_V3),
        ("proc/sys/net/ipv4/conf/all/rp_filter", "0\n"),
        ("proc/sys/net/ipv4/conf/eth0/rp_filter", "0\n"),
        ("proc/sys/net/ipv4/conf/all/force_igmp_version", "0\n"),
        ("sys/class/net/eth0/statistics/rx_dropped", "0\n"),
        ("sys/class/net/eth0/queues/rx-0/rps_cpus", "0\n"),
        ("sys/class/net/eth0/queues/rx-1/rps_cpus", "0\n"),
        ("sys/class/net/eth0/queues/rx-2/rps_cpus", "0\n"),
        ("sys/class/net/eth0/queues/rx-3/rps_cpus", "0\n"),
        ("sys/class/net/eth0/queues/tx-0/xps_cpus", "1\n"),
        ("sys/class/net/eth0/queues/tx-1/xps_cpus", "2\n"),
        ("sys/class/net/eth0/queues/tx-2/xps_cpus", "4\n"),
        ("sys/class/net/eth0/queues/tx-3/xps_cpus", "8\n"),
        (
            "sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
            "performance\n",
        ),
        (
            "sys/devices/system/cpu/cpu1/cpufreq/scaling_governor",
            "performance\n",
        ),
        (
            "sys/devices/system/clocksource/clocksource0/current_clocksource",
            "tsc\n",
        ),
        ("proc/self/limits", LIMITS_GOOD),
    ]
}

fn with(mut files: Files, over: &[(&'static str, &'static str)]) -> Files {
    for (k, v) in over {
        files.retain(|(p, _)| p != k);
        files.push((k, v));
    }
    files
}

#[test]
fn well_tuned_host_has_no_warnings() {
    let tree = Tree::new(&base());
    let report = run(&tree.host(&[("eth0", &["mq", "fq"])], true));
    assert_eq!(report.platform, "linux");
    let bad: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.severity > Severity::Info)
        .map(|f| (f.id, &f.observed))
        .collect();
    assert!(bad.is_empty(), "{bad:?}");
    assert_eq!(report.exit_code(true), 0);
    // Only what cannot be read without the ethtool ioctl is skipped.
    assert_eq!(sev(&report, "nic.offload"), Severity::Skipped);
    assert_eq!(report.summary.skipped, 1, "{report:?}");
}

#[test]
fn check_table_matches_run() {
    let tree = Tree::new(&base());
    let report = run(&tree.host(&[], false));
    let ids: Vec<_> = report.findings.iter().map(|f| f.id).collect();
    let table: Vec<_> = CHECKS.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, table);
    for f in &report.findings {
        assert_eq!(f.title, title(f.id));
    }
}

#[test]
fn sysctl_below_recommended_warns_and_below_default_is_critical() {
    let tree = Tree::new(&with(base(), &[("proc/sys/net/core/rmem_max", "212992\n")]));
    let r = run(&tree.host(&[], false));
    let f = find(&r, "sysctl.rmem_max");
    assert_eq!(f.severity, Severity::Warning);
    assert!(f.observed.contains("212992 (208 KiB)"), "{}", f.observed);
    assert!(
        f.fix
            .as_deref()
            .unwrap()
            .contains("sysctl -w net.core.rmem_max=26214400")
    );
    assert_eq!(r.exit_code(false), 0);
    assert_eq!(r.exit_code(true), 1);

    let tree = Tree::new(&with(base(), &[("proc/sys/net/core/rmem_max", "65536\n")]));
    let r = run(&tree.host(&[], false));
    assert_eq!(sev(&r, "sysctl.rmem_max"), Severity::Critical);
    assert_eq!(r.exit_code(false), 2);
}

#[test]
fn unreadable_or_garbled_files_are_skipped_not_fatal() {
    let tree = Tree::new(&with(base(), &[("proc/sys/net/core/wmem_max", "lots\n")]));
    let r = run(&tree.host(&[], false));
    let f = find(&r, "sysctl.wmem_max");
    assert_eq!(f.severity, Severity::Skipped);
    assert!(f.observed.contains("not a number"), "{}", f.observed);

    // An empty root and qdiscs that could not be read: everything is skipped, nothing panics.
    let empty = Tree::new(&[]);
    let mut host = empty.host(&[], false);
    host.qdiscs = Err("cannot query qdiscs: permission denied".to_string());
    let r = run(&host);
    assert_eq!(r.summary.skipped, CHECKS.len(), "{r:?}");
    assert_eq!(r.exit_code(true), 0);
    assert!(
        find(&r, "limits.nofile")
            .observed
            .contains("not available on this host")
    );
}

#[test]
fn softnet_counts_are_hexadecimal_and_summed_over_cpus() {
    let tree = Tree::new(&with(
        base(),
        &[(
            "proc/net/softnet_stat",
            "000186a0 0000000a 00000014 0 0 0 0 0 0 0 0 0 0\n000186a0 00000000 00000000 0 0 0 0 0 0 0 0 0 0\n",
        )],
    ));
    let r = run(&tree.host(&[], false));
    // 200 000 processed, 10 dropped, 20 squeezed (20 * 1000 <= 200 000: only informational).
    assert_eq!(
        find(&r, "softnet.drops").observed,
        "10 dropped of 200000 packets since boot"
    );
    assert_eq!(sev(&r, "softnet.drops"), Severity::Warning);
    assert_eq!(sev(&r, "softnet.squeeze"), Severity::Info);

    let tree = Tree::new(&with(
        base(),
        &[(
            "proc/net/softnet_stat",
            "000003e8 00000000 00000100 0 0 0\n",
        )],
    ));
    assert_eq!(
        sev(&run(&tree.host(&[], false)), "softnet.squeeze"),
        Severity::Warning
    );
}

#[test]
fn nic_counters_are_reported_per_interface() {
    let tree = Tree::new(&with(
        base(),
        &[
            ("sys/class/net/eth0/statistics/rx_missed_errors", "5123\n"),
            ("sys/class/net/eth0/statistics/rx_dropped", "7\n"),
            ("sys/class/net/eth1/operstate", "down\n"),
            ("sys/class/net/eth1/statistics/rx_dropped", "99\n"),
        ],
    ));
    let r = run(&tree.host(&[], false));
    let f = find(&r, "nic.drops");
    assert_eq!(f.severity, Severity::Warning);
    assert_eq!(f.observed, "eth0: rx_dropped=7, rx_missed_errors=5123");
    assert!(
        f.fix
            .as_deref()
            .unwrap()
            .contains("ethtool -G eth0 rx 4096")
    );
}

#[test]
fn queues_rps_and_irq_spread() {
    // One rx queue on 4 CPUs, RPS off, all interrupts on CPU0.
    let tree = Tree::new(&with(base(), &[("proc/interrupts", INTERRUPTS_PILED)]));
    for q in ["rx-1", "rx-2", "rx-3"] {
        std::fs::remove_dir_all(tree.0.join(format!("sys/class/net/eth0/queues/{q}"))).unwrap();
    }
    let r = run(&tree.host(&[], false));
    let q = find(&r, "nic.queues");
    assert_eq!(q.severity, Severity::Info);
    assert_eq!(q.observed, "eth0: 1 rx / 4 tx queues (4 CPUs)");
    assert!(
        q.fix
            .as_deref()
            .unwrap()
            .contains("ethtool -L eth0 combined 4")
    );
    let rps = find(&r, "nic.rps_xps");
    assert_eq!(rps.severity, Severity::Info);
    assert!(
        rps.fix
            .as_deref()
            .unwrap()
            .contains("echo f > /sys/class/net/eth0/queues/rx-0/rps_cpus")
    );
    let irq = find(&r, "nic.irq_affinity");
    assert_eq!(irq.severity, Severity::Warning);
    assert!(
        irq.observed
            .contains("2 IRQs, 99% of the interrupts on CPU0"),
        "{}",
        irq.observed
    );
    assert!(irq.fix.as_deref().unwrap().contains("for irq in 27 28;"));
}

#[test]
fn virtual_interfaces_skip_nic_checks() {
    let tree = Tree::new(&base());
    std::fs::remove_dir_all(tree.0.join("sys/class/net/eth0/device")).unwrap();
    let r = run(&tree.host(&[], false));
    for id in ["nic.queues", "nic.rps_xps", "nic.irq_affinity"] {
        assert_eq!(sev(&r, id), Severity::Skipped, "{id}");
    }
}

#[test]
fn qdisc_severity_depends_on_txtime() {
    let tree = Tree::new(&base());
    let r = run(&tree.host(&[("eth0", &["mq", "fq_codel"])], false));
    assert_eq!(sev(&r, "qdisc.interfaces"), Severity::Info);
    assert!(
        find(&r, "qdisc.interfaces")
            .observed
            .contains("eth0: mq, fq_codel")
    );

    let r = run(&tree.host(&[("eth0", &["mq", "fq_codel"])], true));
    assert_eq!(sev(&r, "qdisc.interfaces"), Severity::Warning);
    assert!(
        find(&r, "qdisc.interfaces")
            .fix
            .as_deref()
            .unwrap()
            .contains("tc qdisc replace dev eth0 root fq")
    );

    let r = run(&tree.host(
        &[("eth0", &["mq", "pfifo_fast", "pfifo_fast", "pfifo_fast"])],
        true,
    ));
    assert!(
        find(&r, "qdisc.interfaces")
            .observed
            .contains("eth0: mq, pfifo_fast x3")
    );

    let r = run(&tree.host(&[("eth0", &["etf"])], true));
    assert_eq!(sev(&r, "qdisc.interfaces"), Severity::Ok);
}

#[test]
fn default_qdisc_other_than_fq_is_informational() {
    let tree = Tree::new(&with(
        base(),
        &[("proc/sys/net/core/default_qdisc", "fq_codel\n")],
    ));
    let r = run(&tree.host(&[], false));
    assert_eq!(sev(&r, "qdisc.default"), Severity::Info);
}

#[test]
fn multicast_route_cases() {
    for (route, expected, needle) in [
        (ROUTE_MULTICAST, Severity::Ok, "224.0.0.0/4 via eth1"),
        (ROUTE_DEFAULT, Severity::Info, "default route via eth0"),
        (
            ROUTE_NONE,
            Severity::Warning,
            "no multicast route and no default",
        ),
    ] {
        let tree = Tree::new(&with(base(), &[("proc/net/route", route)]));
        let r = run(&tree.host(&[], false));
        let f = find(&r, "multicast.route");
        assert_eq!(f.severity, expected, "{}", f.observed);
        assert!(f.observed.contains(needle), "{}", f.observed);
    }
}

#[test]
fn rp_filter_effective_value_is_the_larger_one() {
    // all=1 makes eth0 strict even with its own value 0.
    let tree = Tree::new(&with(
        base(),
        &[("proc/sys/net/ipv4/conf/all/rp_filter", "1\n")],
    ));
    let r = run(&tree.host(&[], false));
    let f = find(&r, "multicast.rp_filter");
    assert_eq!(f.severity, Severity::Warning);
    assert!(f.observed.contains("eth0=1"), "{}", f.observed);
    assert!(
        f.fix
            .as_deref()
            .unwrap()
            .contains("net.ipv4.conf.eth0.rp_filter=2")
    );

    // all=2 (loose) with interface 1: effective 2, fine.
    let tree = Tree::new(&with(
        base(),
        &[
            ("proc/sys/net/ipv4/conf/all/rp_filter", "2\n"),
            ("proc/sys/net/ipv4/conf/eth0/rp_filter", "1\n"),
        ],
    ));
    assert_eq!(
        sev(&run(&tree.host(&[], false)), "multicast.rp_filter"),
        Severity::Ok
    );
}

#[test]
fn igmp_reports_joined_groups_and_old_queriers() {
    let tree = Tree::new(&base());
    let r = run(&tree.host(&[], false));
    assert_eq!(
        find(&r, "multicast.igmp").observed,
        "eth0: querier V3, 2 groups joined"
    );
    assert_eq!(sev(&r, "multicast.igmp"), Severity::Ok);

    let tree = Tree::new(&with(base(), &[("proc/net/igmp", IGMP_V2)]));
    assert_eq!(
        sev(&run(&tree.host(&[], false)), "multicast.igmp"),
        Severity::Info
    );
}

#[test]
fn governor_clocksource_and_limits() {
    let tree = Tree::new(&with(
        base(),
        &[
            (
                "sys/devices/system/cpu/cpu1/cpufreq/scaling_governor",
                "powersave\n",
            ),
            (
                "sys/devices/system/clocksource/clocksource0/current_clocksource",
                "hpet\n",
            ),
            ("proc/self/limits", LIMITS),
        ],
    ));
    let r = run(&tree.host(&[], false));
    assert_eq!(
        find(&r, "cpu.governor").observed,
        "performance on 1 CPUs, powersave on 1 CPUs"
    );
    assert_eq!(sev(&r, "cpu.governor"), Severity::Info);
    assert_eq!(sev(&r, "cpu.clocksource"), Severity::Warning);
    let n = find(&r, "limits.nofile");
    assert_eq!(n.severity, Severity::Critical);
    assert!(
        n.observed.starts_with("soft 1024, hard 524288"),
        "{}",
        n.observed
    );
    assert_eq!(r.exit_code(false), 2);

    let tree = Tree::new(&with(
        base(),
        &[(
            "proc/self/limits",
            "Max open files            8192                 unlimited            files\n",
        )],
    ));
    let r = run(&tree.host(&[], false));
    assert_eq!(sev(&r, "limits.nofile"), Severity::Warning);
    assert!(
        find(&r, "limits.nofile")
            .observed
            .contains("hard unlimited")
    );
}

#[test]
fn old_kernel_warns() {
    let tree = Tree::new(&with(
        base(),
        &[("proc/sys/kernel/osrelease", "4.15.0-1\n")],
    ));
    assert_eq!(
        sev(&run(&tree.host(&[], false)), "kernel.version"),
        Severity::Warning
    );
}

#[test]
fn cpu_list_and_mask_helpers() {
    assert_eq!(parse_cpu_list("0-7"), Some(8));
    assert_eq!(parse_cpu_list("0-3,8,10-11\n"), Some(7));
    assert_eq!(parse_cpu_list(""), None);
    assert_eq!(parse_cpu_list("x"), None);
    assert_eq!(cpu_mask(1), "1");
    assert_eq!(cpu_mask(4), "f");
    assert_eq!(cpu_mask(8), "ff");
    assert_eq!(cpu_mask(32), "ffffffff");
    assert_eq!(cpu_mask(40), "ff,ffffffff");
    assert_eq!(cpu_mask(64), "ffffffff,ffffffff");
}

#[test]
fn not_linux_skips_everything() {
    let mut host = Tree::new(&[]).host(&[], false);
    host.linux = false;
    let r = run(&host);
    assert_eq!(r.platform, "not linux");
    assert_eq!(r.summary.skipped, CHECKS.len());
    assert!(r.findings.iter().all(|f| f.observed == "Linux only"));
    assert_eq!(r.exit_code(true), 0);
    assert!(r.to_text().contains("[SKIP] Kernel version: Linux only"));
}

/// A badly tuned host.
fn bad_host_report() -> Report {
    let tree = Tree::new(&with(
        base(),
        &[
            ("proc/sys/net/core/rmem_max", "212992\n"),
            ("proc/sys/net/core/wmem_max", "212992\n"),
            ("proc/sys/net/core/netdev_max_backlog", "1000\n"),
            ("proc/sys/net/core/default_qdisc", "fq_codel\n"),
            ("proc/net/softnet_stat", "000186a0 0000000a 00000014 0 0\n"),
            ("sys/class/net/eth0/statistics/rx_missed_errors", "5123\n"),
            ("proc/interrupts", INTERRUPTS_PILED),
            ("proc/net/route", ROUTE_DEFAULT),
            ("proc/net/igmp", IGMP_V2),
            ("proc/sys/net/ipv4/conf/all/rp_filter", "1\n"),
            (
                "sys/devices/system/clocksource/clocksource0/current_clocksource",
                "hpet\n",
            ),
            ("proc/self/limits", LIMITS),
        ],
    ));
    run(&tree.host(&[("eth0", &["mq", "fq_codel"])], true))
}

/// The JSON as printed by `--json`.
#[test]
fn json_golden() {
    let report = bad_host_report();
    let json = serde_json::to_string_pretty(&report).unwrap() + "\n";
    let golden: &Path = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/cli/doctor/net/golden_bad_host.json"
    ));
    if std::env::var_os("GAMMITY_UPDATE_GOLDEN").is_some() {
        std::fs::write(golden, &json).unwrap();
    }
    let expected = std::fs::read_to_string(golden).unwrap();
    assert_eq!(json, expected, "regenerate with GAMMITY_UPDATE_GOLDEN=1");
    assert_eq!(report.exit_code(false), 2);
}

#[test]
fn text_report_shows_fix_for_findings_only() {
    let text = bad_host_report().to_text();
    assert!(text.contains("[CRIT] Open files limit of this process"));
    assert!(text.contains("       fix: sysctl -w net.core.rmem_max=26214400"));
    assert!(text.contains("       why: "));
    assert!(
        text.contains("[OK  ] Kernel version: 6.8.0-45-generic\n[WARN]"),
        "{text}"
    );
    assert!(text.trim_end().ends_with("skipped"));
}
