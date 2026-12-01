//! Network checks: socket buffers and queues (with the values of `tune.sh`), UDP drops, NIC
//! rings and link, and what `gammity doctor net` already says about queues, qdiscs and
//! multicast.

use std::collections::HashMap;

use super::tune;
use super::{
    Check, CheckCategory, CheckStatus, Context, DOCS_TUNE, Fix, TUNE_COMMAND, UdpCounters, bytes,
    from_finding,
};
use crate::doctor::net::{self, Host};

const NET: CheckCategory = CheckCategory::Network;

/// The network checks, and the UDP counters to keep for the next run.
pub(super) fn checks(ctx: &Context) -> (Vec<Check>, Option<UdpCounters>) {
    let host = &ctx.host;
    let mut out = vec![
        receive_buffers(host),
        send_buffers(host),
        udp_mem(host),
        input_queue(host),
    ];
    let (drops, counters) = udp_drops(ctx);
    out.push(drops);
    out.push(nic_link(host));
    out.push(nic_rings(ctx));
    out.push(congestion(host));

    // The checks of `gammity doctor net` that `tune.sh` has no opinion on, under their own names.
    let report = net::run(host);
    let map: &[(&str, &str, &str)] = &[
        (
            "softnet.drops",
            "network.softnet_drops",
            "Packets dropped in the input queues",
        ),
        (
            "softnet.squeeze",
            "network.softnet_squeeze",
            "Softirq budget exhausted",
        ),
        (
            "nic.drops",
            "network.nic_drops",
            "Interface drop and error counters",
        ),
        (
            "nic.queues",
            "network.nic_queues",
            "NIC queues and CPU cores",
        ),
        (
            "nic.rps_xps",
            "network.nic_rps_xps",
            "RPS and XPS CPU masks",
        ),
        (
            "nic.irq_affinity",
            "network.irq_affinity",
            "NIC interrupts over the CPUs",
        ),
        ("qdisc.default", "network.qdisc_default", "Default qdisc"),
        (
            "qdisc.interfaces",
            "network.qdisc_interfaces",
            "Qdisc per interface",
        ),
        (
            "multicast.route",
            "network.multicast_route",
            "Multicast route",
        ),
        (
            "multicast.rp_filter",
            "network.rp_filter",
            "Reverse path filter",
        ),
        ("multicast.igmp", "network.igmp", "IGMP version"),
    ];
    for (doctor_id, id, title) in map {
        if let Some(f) = report.findings.iter().find(|f| f.id == *doctor_id) {
            out.push(from_finding(f, id, NET, title, DOCS_TUNE));
        }
    }
    (out, counters)
}

/// `sudo sysctl -w a=1 b=2` for the settings that are below their recommendation.
fn sysctl_command(settings: &[(&str, String)]) -> String {
    let args: Vec<String> = settings.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("sudo sysctl -w {}", args.join(" "))
}

fn sysctl_fix(settings: &[(&str, String)]) -> Fix {
    Fix::tune(
        format!(
            "Set the values now with sysctl (lost at the next reboot), or run the tune script, \
             which sets every recommended value and keeps it: {TUNE_COMMAND}"
        ),
        Some(sysctl_command(settings)),
    )
}

/// One `net.core` value with its recommendation.
struct Setting {
    key: &'static str,
    rel: &'static str,
    recommended: u64,
    bytes: bool,
}

fn show(v: u64, in_bytes: bool) -> String {
    if in_bytes { bytes(v) } else { v.to_string() }
}

/// A group of sysctl values that are each only raised: warn when one is below.
fn minimums(host: &Host, id: &str, title: &str, settings: &[Setting], detail: &str) -> Check {
    let mut current = Vec::new();
    let mut recommended = Vec::new();
    let mut low = Vec::new();
    let mut first_error = None;
    for s in settings {
        match host.read_u64(s.rel) {
            Ok(v) => {
                let name = s.key.rsplit('.').next().unwrap_or(s.key);
                current.push(format!("{name} {}", show(v, s.bytes)));
                recommended.push(format!("{name} {}", show(s.recommended, s.bytes)));
                if v < s.recommended {
                    low.push((s.key, s.recommended.to_string()));
                }
            }
            Err(e) => {
                // Older kernels lack some budget settings; only the first one is a reason to give up.
                if first_error.is_none() && current.is_empty() {
                    first_error = Some(e);
                }
            }
        }
    }
    if current.is_empty() {
        let why = first_error.unwrap_or_else(|| "nothing to read".to_owned());
        return Check::unknown(id, NET, title, why);
    }
    let status = if low.is_empty() {
        CheckStatus::Ok
    } else {
        CheckStatus::Warn
    };
    let check = Check::new(id, NET, title, status, current.join(", "))
        .recommended(recommended.join(", "))
        .detail(detail);
    if low.is_empty() {
        check
    } else {
        check.fix(sysctl_fix(&low))
    }
}

fn receive_buffers(host: &Host) -> Check {
    minimums(
        host,
        "network.rmem",
        "Receive socket buffers",
        &[
            Setting {
                key: "net.core.rmem_max",
                rel: "proc/sys/net/core/rmem_max",
                recommended: tune::RMEM_MAX,
                bytes: true,
            },
            Setting {
                key: "net.core.rmem_default",
                rel: "proc/sys/net/core/rmem_default",
                recommended: tune::RMEM_DEFAULT,
                bytes: true,
            },
        ],
        "rmem_max caps the receive buffer of every UDP, RTP and SRT input; a burst overflows a \
         small one and the kernel drops datagrams without a trace (continuity errors on a \
         healthy source). rmem_default is the buffer of sockets that ask for none.",
    )
}

fn send_buffers(host: &Host) -> Check {
    minimums(
        host,
        "network.wmem",
        "Send socket buffers",
        &[
            Setting {
                key: "net.core.wmem_max",
                rel: "proc/sys/net/core/wmem_max",
                recommended: tune::WMEM_MAX,
                bytes: true,
            },
            Setting {
                key: "net.core.wmem_default",
                rel: "proc/sys/net/core/wmem_default",
                recommended: tune::WMEM_DEFAULT,
                bytes: true,
            },
        ],
        "wmem_max caps the send buffer of every UDP output. Paced outputs queue datagrams ahead \
         of the wire and need room for them.",
    )
}

fn input_queue(host: &Host) -> Check {
    minimums(
        host,
        "network.backlog",
        "Input queue and softirq budget",
        &[
            Setting {
                key: "net.core.netdev_max_backlog",
                rel: "proc/sys/net/core/netdev_max_backlog",
                recommended: tune::NETDEV_MAX_BACKLOG,
                bytes: false,
            },
            Setting {
                key: "net.core.netdev_budget",
                rel: "proc/sys/net/core/netdev_budget",
                recommended: tune::NETDEV_BUDGET,
                bytes: false,
            },
            Setting {
                key: "net.core.netdev_budget_usecs",
                rel: "proc/sys/net/core/netdev_budget_usecs",
                recommended: tune::NETDEV_BUDGET_USECS,
                bytes: false,
            },
        ],
        "netdev_max_backlog is the per-CPU queue between the NIC and the protocol stack: when it \
         is full, packets drop before any socket sees them. A small budget ends a receive round \
         early and leaves work for the next one.",
    )
}

/// `net.ipv4.udp_mem`: how much memory all UDP sockets together may hold, scaled to the RAM.
fn udp_mem(host: &Host) -> Check {
    let id = "network.udp_mem";
    let title = "UDP memory (udp_mem)";
    let meminfo = match host.read("proc/meminfo") {
        Ok(t) => t,
        Err(e) => return Check::unknown(id, NET, title, e),
    };
    let Some(total_bytes) = crate::sys::parse_kv_bytes(&meminfo, "MemTotal") else {
        return Check::unknown(id, NET, title, "no MemTotal in /proc/meminfo");
    };
    let want = tune::udp_mem(total_bytes / 1024);
    let text = match host.read("proc/sys/net/ipv4/udp_mem") {
        Ok(t) => t,
        Err(e) => return Check::unknown(id, NET, title, e),
    };
    let have: Vec<u64> = text
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect();
    if have.len() != 3 {
        return Check::unknown(id, NET, title, format!("cannot parse {text:?}"));
    }
    let join = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>().join(" ");
    let current = format!("{} pages", join(&have));
    let recommended = format!(
        "{} pages (1/32, 1/16 and 1/8 of {} of RAM)",
        join(&want),
        bytes(total_bytes)
    );
    let detail = "How many pages all UDP sockets together may hold (low, pressure, max). The \
                  default is scaled for a web server; many streams with big buffers need room. \
                  Buffers use memory only while data waits in them.";
    if have.iter().zip(want).all(|(h, w)| *h >= w) {
        return Check::new(id, NET, title, CheckStatus::Ok, current)
            .recommended(recommended)
            .detail(detail);
    }
    // Each field is only raised, like the script does.
    let target: Vec<u64> = have.iter().zip(want).map(|(h, w)| (*h).max(w)).collect();
    Check::new(id, NET, title, CheckStatus::Warn, current)
        .recommended(recommended)
        .detail(detail)
        .fix(Fix::tune(
            format!(
                "Set it now with sysctl, or run the tune script, which computes it from the RAM \
                 and keeps it: {TUNE_COMMAND}"
            ),
            Some(format!(
                "sudo sysctl -w net.ipv4.udp_mem=\"{}\"",
                join(&target)
            )),
        ))
}

/// The `Udp:` line pair of `/proc/net/snmp` as name -> value.
fn parse_snmp_udp(text: &str) -> HashMap<String, u64> {
    let mut lines = text.lines().filter(|l| l.starts_with("Udp:"));
    let (Some(names), Some(values)) = (lines.next(), lines.next()) else {
        return HashMap::new();
    };
    names
        .split_whitespace()
        .skip(1)
        .zip(values.split_whitespace().skip(1))
        .filter_map(|(n, v)| Some((n.to_owned(), v.parse().ok()?)))
        .collect()
}

/// Datagrams the kernel dropped because a socket buffer was full. A counter that only exists since
/// boot tells little; one that rose since the previous report is a live loss.
fn udp_drops(ctx: &Context) -> (Check, Option<UdpCounters>) {
    let id = "network.udp_drops";
    let title = "UDP datagrams dropped on full buffers";
    let text = match ctx.host.read("proc/net/snmp") {
        Ok(t) => t,
        Err(e) => return (Check::unknown(id, NET, title, e), None),
    };
    let udp = parse_snmp_udp(&text);
    let Some(&rcvbuf) = udp.get("RcvbufErrors") else {
        return (
            Check::unknown(id, NET, title, "no RcvbufErrors counter in /proc/net/snmp"),
            None,
        );
    };
    let in_errors = udp.get("InErrors").copied().unwrap_or(0);
    let now = UdpCounters {
        at_ms: ctx.now_ms,
        rcvbuf_errors: rcvbuf,
        in_errors,
    };
    let detail = "Every datagram counted here arrived at a socket whose receive buffer was full \
                  and was thrown away: a strong sign the buffers are too small or a reader is \
                  too slow. It shows up as continuity errors on a stream whose source is healthy.";
    let fix = Fix::tune(
        format!(
            "Raise the socket buffers (see the receive buffer check) with the tune script: \
             {TUNE_COMMAND}. The buffer of one input is `socket_buffer_kb` in its config."
        ),
        Some(
            "nstat -az UdpRcvbufErrors   # the counter; run twice to see whether it rises"
                .to_owned(),
        ),
    );
    let since = ctx
        .previous_udp
        .filter(|p| ctx.now_ms.saturating_sub(p.at_ms) >= 10_000 && rcvbuf >= p.rcvbuf_errors);
    let check = match since {
        Some(prev) => {
            let delta = rcvbuf - prev.rcvbuf_errors;
            let secs = ctx.now_ms.saturating_sub(prev.at_ms) / 1000;
            if delta > 0 {
                Check::new(
                    id,
                    NET,
                    title,
                    CheckStatus::Fail,
                    format!("rising: {delta} dropped in the last {secs} s ({rcvbuf} since boot)"),
                )
                .recommended("0 new drops")
                .detail(detail)
                .fix(fix)
            } else if rcvbuf > 0 {
                Check::new(
                    id,
                    NET,
                    title,
                    CheckStatus::Ok,
                    format!("none in the last {secs} s ({rcvbuf} since boot)"),
                )
                .recommended("0 new drops")
                .detail(detail)
            } else {
                Check::new(id, NET, title, CheckStatus::Ok, "none since boot")
                    .recommended("0 new drops")
                    .detail(detail)
            }
        }
        None if rcvbuf > 0 => Check::new(
            id,
            NET,
            title,
            CheckStatus::Warn,
            format!("{rcvbuf} since boot; refresh later to see whether it still rises"),
        )
        .recommended("0 new drops")
        .detail(detail)
        .fix(fix),
        None => Check::new(id, NET, title, CheckStatus::Ok, "none since boot")
            .recommended("0 new drops")
            .detail(detail),
    };
    (check, Some(now))
}

fn physical(host: &Host) -> Vec<net::Interface> {
    host.active_interfaces()
        .into_iter()
        .filter(|i| i.physical)
        .collect()
}

/// Speed and duplex of every physical interface, as the kernel reports them without root.
fn nic_link(host: &Host) -> Check {
    let id = "network.nic_link";
    let title = "NIC link speed and duplex";
    let ifaces = physical(host);
    if ifaces.is_empty() {
        return Check::new(
            id,
            NET,
            title,
            CheckStatus::Info,
            "no physical interface (virtual machine or container)",
        );
    }
    let mut shown = Vec::new();
    let mut slow = Vec::new();
    let mut half = Vec::new();
    for i in &ifaces {
        let speed = host
            .read(&format!("sys/class/net/{}/speed", i.name))
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|s| *s > 0);
        let duplex = host
            .read(&format!("sys/class/net/{}/duplex", i.name))
            .ok()
            .filter(|d| d != "unknown");
        if speed.is_none() && duplex.is_none() {
            continue;
        }
        let mut row = i.name.clone();
        if let Some(s) = speed {
            row.push_str(&format!(" {s} Mbit/s"));
            if s < 1000 {
                slow.push(i.name.clone());
            }
        }
        if let Some(d) = &duplex {
            row.push_str(&format!(" {d}"));
            if d != "full" {
                half.push(i.name.clone());
            }
        }
        shown.push(row);
    }
    if shown.is_empty() {
        return Check::new(
            id,
            NET,
            title,
            CheckStatus::Info,
            "the interfaces report no speed (virtual NIC, or the link is down)",
        );
    }
    let detail = "A link that negotiated half duplex or less than 1 Gbit/s (a bad cable, a port \
                  set by hand, an old switch) cannot carry many streams and shows as drops and \
                  errors.";
    let current = shown.join(", ");
    if slow.is_empty() && half.is_empty() {
        return Check::new(id, NET, title, CheckStatus::Ok, current)
            .recommended("full duplex, 1 Gbit/s or more")
            .detail(detail);
    }
    let name = slow.first().or(half.first()).cloned().unwrap_or_default();
    Check::new(id, NET, title, CheckStatus::Warn, current)
        .recommended("full duplex, 1 Gbit/s or more")
        .detail(detail)
        .fix(Fix::command(
            "Check the cable, the switch port and the negotiated mode; auto-negotiation should be on.",
            format!("ethtool {name}   # Speed, Duplex and Auto-negotiation"),
        ))
}

/// `(current rx, current tx, max rx, max tx)` from the text of `ethtool -g`.
fn parse_rings(text: &str) -> Option<(u64, u64, u64, u64)> {
    #[derive(PartialEq)]
    enum Part {
        None,
        Max,
        Current,
    }
    let mut part = Part::None;
    let (mut max_rx, mut max_tx, mut cur_rx, mut cur_tx) = (None, None, None, None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("Pre-set maximums") {
            part = Part::Max;
        } else if line.starts_with("Current hardware settings") {
            part = Part::Current;
        } else if let Some(v) = line.strip_prefix("RX:") {
            let v = v.trim().parse::<u64>().ok();
            match part {
                Part::Max => max_rx = v,
                Part::Current => cur_rx = v,
                Part::None => {}
            }
        } else if let Some(v) = line.strip_prefix("TX:") {
            let v = v.trim().parse::<u64>().ok();
            match part {
                Part::Max => max_tx = v,
                Part::Current => cur_tx = v,
                Part::None => {}
            }
        }
    }
    Some((cur_rx?, cur_tx.unwrap_or(0), max_rx?, max_tx.unwrap_or(0)))
}

/// Ring sizes against their maximum. They are only behind the `ethtool` ioctl, so the check asks
/// the `ethtool` program (which needs no root for `-g`) and says so when it is not there.
fn nic_rings(ctx: &Context) -> Check {
    let id = "network.nic_rings";
    let title = "NIC ring sizes";
    let host = &ctx.host;
    let ifaces = physical(host);
    let Some(first) = ifaces.first() else {
        return Check::new(
            id,
            NET,
            title,
            CheckStatus::Info,
            "no physical interface (virtual machine or container)",
        );
    };
    let detail = "The receive ring holds packets the NIC has taken from the wire until the \
                  driver polls them. A small ring overflows in a burst (rx_missed_errors and \
                  rx_fifo_errors grow). The tune script sets the rings to the card's maximum; a \
                  larger ring adds a little latency under overload.";
    let mut rows = Vec::new();
    let mut want = Vec::new();
    let mut below = Vec::new();
    let mut failure: Option<String> = None;
    for i in &ifaces {
        match (ctx.ethtool_rings)(&i.name) {
            Ok(text) => match parse_rings(&text) {
                Some((rx, tx, max_rx, max_tx)) => {
                    rows.push(format!("{} rx {rx}/{max_rx}, tx {tx}/{max_tx}", i.name));
                    if rx < max_rx || tx < max_tx {
                        below.push(i.name.clone());
                        want.push(format!(
                            "sudo ethtool -G {} rx {} tx {}",
                            i.name,
                            max_rx.max(rx),
                            max_tx.max(tx)
                        ));
                    }
                }
                None => {
                    failure.get_or_insert(format!("cannot read the rings of {}", i.name));
                }
            },
            Err(e) => {
                failure.get_or_insert(e);
            }
        }
    }
    if rows.is_empty() {
        let why = failure.unwrap_or_else(|| "no ring sizes reported".to_owned());
        return Check::new(
            id,
            NET,
            title,
            CheckStatus::Unknown,
            format!("{why}; read them with: ethtool -g {}", first.name),
        )
        .detail(detail);
    }
    let current = format!("{} (current/maximum)", rows.join("; "));
    if below.is_empty() {
        return Check::new(id, NET, title, CheckStatus::Ok, current)
            .recommended("the card's maximum")
            .detail(detail);
    }
    // Misses on the NIC are the sign the ring is too small; without them it is only a
    // recommendation.
    let missed = below.iter().any(|name| {
        ["rx_missed_errors", "rx_fifo_errors"].iter().any(|c| {
            host.read_u64(&format!("sys/class/net/{name}/statistics/{c}"))
                .is_ok_and(|v| v > 0)
        })
    });
    Check::new(
        id,
        NET,
        title,
        if missed {
            CheckStatus::Warn
        } else {
            CheckStatus::Info
        },
        current,
    )
    .recommended("the card's maximum")
    .detail(detail)
    .fix(Fix::tune(
        format!(
            "Set the rings to the maximum now, or let the tune script do it and re-apply it at \
             boot: {TUNE_COMMAND}"
        ),
        Some(want.join("\n")),
    ))
}

/// TCP congestion control: `bbr` keeps the throughput of TCP viewers up on lossy paths.
fn congestion(host: &Host) -> Check {
    let id = "network.congestion";
    let title = "TCP congestion control";
    let current = match host.read("proc/sys/net/ipv4/tcp_congestion_control") {
        Ok(c) => c,
        Err(e) => return Check::unknown(id, NET, title, e),
    };
    let available = host
        .read("proc/sys/net/ipv4/tcp_available_congestion_control")
        .unwrap_or_default();
    let detail = "Matters for HLS, HTTP-TS and other TCP viewers over long or lossy paths; UDP \
                  and SRT streams do not use it. The tune script sets bbr (with the fq qdisc) \
                  when the kernel has the module.";
    if current == "bbr" {
        return Check::new(id, NET, title, CheckStatus::Ok, current)
            .recommended("bbr")
            .detail(detail);
    }
    let have_bbr = available.split_whitespace().any(|c| c == "bbr");
    let text = if have_bbr {
        "bbr is loaded; the tune script switches to it"
    } else {
        "the tune script loads tcp_bbr when the kernel has it and switches to it"
    };
    Check::new(id, NET, title, CheckStatus::Info, current)
        .recommended("bbr")
        .detail(detail)
        .fix(Fix::tune(
            format!("{text}: {TUNE_COMMAND}"),
            Some("sudo sysctl -w net.ipv4.tcp_congestion_control=bbr".to_owned()),
        ))
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{Tree, find};
    use super::*;

    const SNMP: &str = "Ip: Forwarding\nIp: 1\nUdp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors SndbufErrors InCsumErrors\nUdp: 5000 1 {err} 4000 {err} 0 0\n";

    fn snmp(errors: u64) -> String {
        SNMP.replace("{err}", &errors.to_string())
    }

    fn good() -> Vec<(&'static str, &'static str)> {
        vec![
            ("proc/sys/net/core/rmem_max", "67108864\n"),
            ("proc/sys/net/core/rmem_default", "4194304\n"),
            ("proc/sys/net/core/wmem_max", "67108864\n"),
            ("proc/sys/net/core/wmem_default", "1048576\n"),
            ("proc/sys/net/core/netdev_max_backlog", "32768\n"),
            ("proc/sys/net/core/netdev_budget", "600\n"),
            ("proc/sys/net/core/netdev_budget_usecs", "8000\n"),
        ]
    }

    #[test]
    fn stock_buffers_warn_with_the_tune_values() {
        let tree = Tree::new(&[
            ("proc/sys/net/core/rmem_max", "212992\n"),
            ("proc/sys/net/core/rmem_default", "212992\n"),
        ]);
        let c = receive_buffers(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert_eq!(c.current, "rmem_max 208 KiB, rmem_default 208 KiB");
        assert_eq!(
            c.recommended.as_deref(),
            Some("rmem_max 64 MiB, rmem_default 4 MiB")
        );
        let fix = c.fix.unwrap();
        assert_eq!(
            fix.command.as_deref(),
            Some("sudo sysctl -w net.core.rmem_max=67108864 net.core.rmem_default=4194304")
        );
        assert!(fix.text.contains(TUNE_COMMAND));
        assert_eq!(fix.docs.as_deref(), Some(DOCS_TUNE));
    }

    #[test]
    fn a_larger_value_than_recommended_is_fine_and_only_low_ones_are_in_the_fix() {
        let tree = Tree::new(&[
            ("proc/sys/net/core/rmem_max", "134217728\n"),
            ("proc/sys/net/core/rmem_default", "212992\n"),
        ]);
        let c = receive_buffers(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert_eq!(
            c.fix.unwrap().command.as_deref(),
            Some("sudo sysctl -w net.core.rmem_default=4194304")
        );
        let tree = Tree::new(&[
            ("proc/sys/net/core/rmem_max", "134217728\n"),
            ("proc/sys/net/core/rmem_default", "4194304\n"),
        ]);
        assert_eq!(receive_buffers(&tree.host()).status, CheckStatus::Ok);
    }

    #[test]
    fn unreadable_buffers_are_unknown_with_the_reason() {
        let tree = Tree::new(&[]);
        let c = send_buffers(&tree.host());
        assert_eq!(c.status, CheckStatus::Unknown);
        assert!(c.current.contains("wmem_max"), "{}", c.current);
        assert!(c.fix.is_none());
    }

    #[test]
    fn tuned_queue_values_are_ok_and_a_missing_budget_is_skipped() {
        let tree = Tree::new(&good());
        assert_eq!(input_queue(&tree.host()).status, CheckStatus::Ok);
        let tree = Tree::new(&[("proc/sys/net/core/netdev_max_backlog", "1000\n")]);
        let c = input_queue(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert_eq!(c.current, "netdev_max_backlog 1000");
    }

    #[test]
    fn udp_mem_scales_with_ram_and_raises_only_low_fields() {
        // 16 GiB: 131072 262144 524288 pages.
        let tree = Tree::new(&[
            ("proc/meminfo", "MemTotal:       16777216 kB\n"),
            ("proc/sys/net/ipv4/udp_mem", "187170\t249561\t374340\n"),
        ]);
        let c = udp_mem(&tree.host());
        // low is above the recommendation; pressure and max are below it and raised.
        assert_eq!(c.status, CheckStatus::Warn);
        assert_eq!(
            c.fix.unwrap().command.as_deref(),
            Some("sudo sysctl -w net.ipv4.udp_mem=\"187170 262144 524288\"")
        );
        let tree = Tree::new(&[
            ("proc/meminfo", "MemTotal:       16777216 kB\n"),
            ("proc/sys/net/ipv4/udp_mem", "131072 262144 524288\n"),
        ]);
        assert_eq!(udp_mem(&tree.host()).status, CheckStatus::Ok);
        let tree = Tree::new(&[("proc/sys/net/ipv4/udp_mem", "1 2 3\n")]);
        assert_eq!(udp_mem(&tree.host()).status, CheckStatus::Unknown);
    }

    #[test]
    fn udp_drops_without_a_previous_report_use_the_boot_total() {
        let tree = Tree::new(&[("proc/net/snmp", &snmp(0))]);
        let (c, kept) = udp_drops(&tree.context());
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(kept.unwrap().rcvbuf_errors, 0);

        let tree = Tree::new(&[("proc/net/snmp", &snmp(42))]);
        let (c, kept) = udp_drops(&tree.context());
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(c.current.starts_with("42 since boot"), "{}", c.current);
        assert_eq!(kept.unwrap().rcvbuf_errors, 42);
    }

    #[test]
    fn udp_drops_that_rise_are_a_problem() {
        let tree = Tree::new(&[("proc/net/snmp", &snmp(150))]);
        let mut ctx = tree.context();
        ctx.previous_udp = Some(UdpCounters {
            at_ms: ctx.now_ms - 60_000,
            rcvbuf_errors: 100,
            in_errors: 100,
        });
        let (c, _) = udp_drops(&ctx);
        assert_eq!(c.status, CheckStatus::Fail);
        assert_eq!(
            c.current,
            "rising: 50 dropped in the last 60 s (150 since boot)"
        );
        assert!(c.fix.is_some());

        // Old drops that stopped rising are fine.
        ctx.previous_udp = Some(UdpCounters {
            at_ms: ctx.now_ms - 60_000,
            rcvbuf_errors: 150,
            in_errors: 150,
        });
        let (c, _) = udp_drops(&ctx);
        assert_eq!(c.status, CheckStatus::Ok);
        assert!(
            c.current.starts_with("none in the last 60 s"),
            "{}",
            c.current
        );

        // A sample that is only seconds old says nothing: fall back to the boot total.
        ctx.previous_udp = Some(UdpCounters {
            at_ms: ctx.now_ms - 2_000,
            rcvbuf_errors: 150,
            in_errors: 150,
        });
        assert_eq!(udp_drops(&ctx).0.status, CheckStatus::Warn);
    }

    #[test]
    fn udp_drops_unknown_without_snmp() {
        let tree = Tree::new(&[]);
        let (c, kept) = udp_drops(&tree.context());
        assert_eq!(c.status, CheckStatus::Unknown);
        assert!(kept.is_none());
    }

    fn with_nic(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut files = vec![
            ("sys/class/net/lo/operstate", "unknown\n"),
            ("sys/class/net/eth0/operstate", "up\n"),
            ("sys/class/net/eth0/device/vendor", "0x8086\n"),
        ];
        files.extend_from_slice(extra);
        files
    }

    #[test]
    fn link_speed_and_duplex() {
        let tree = Tree::new(&with_nic(&[
            ("sys/class/net/eth0/speed", "10000\n"),
            ("sys/class/net/eth0/duplex", "full\n"),
        ]));
        let c = nic_link(&tree.host());
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(c.current, "eth0 10000 Mbit/s full");

        let tree = Tree::new(&with_nic(&[
            ("sys/class/net/eth0/speed", "100\n"),
            ("sys/class/net/eth0/duplex", "half\n"),
        ]));
        let c = nic_link(&tree.host());
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(c.fix.unwrap().command.unwrap().starts_with("ethtool eth0"));

        // A virtual NIC reports no speed.
        let tree = Tree::new(&with_nic(&[("sys/class/net/eth0/speed", "-1\n")]));
        assert_eq!(nic_link(&tree.host()).status, CheckStatus::Info);
        // No physical interface at all.
        let tree = Tree::new(&[("sys/class/net/lo/operstate", "unknown\n")]);
        assert_eq!(nic_link(&tree.host()).status, CheckStatus::Info);
    }

    const ETHTOOL_SMALL: &str = "Ring parameters for eth0:\nPre-set maximums:\nRX:\t\t4096\nRX Mini:\t\tn/a\nRX Jumbo:\t\tn/a\nTX:\t\t4096\nCurrent hardware settings:\nRX:\t\t512\nRX Mini:\t\tn/a\nRX Jumbo:\t\tn/a\nTX:\t\t512\n";
    const ETHTOOL_MAX: &str = "Pre-set maximums:\nRX:\t\t4096\nTX:\t\t4096\nCurrent hardware settings:\nRX:\t\t4096\nTX:\t\t4096\n";

    #[test]
    fn ring_text_is_parsed() {
        assert_eq!(parse_rings(ETHTOOL_SMALL), Some((512, 512, 4096, 4096)));
        assert_eq!(parse_rings("garbage"), None);
    }

    #[test]
    fn rings_below_the_maximum_are_info_and_warn_with_misses() {
        let tree = Tree::new(&with_nic(&[]));
        let mut ctx = tree.context();
        ctx.ethtool_rings = |_| Ok(ETHTOOL_SMALL.to_owned());
        let c = nic_rings(&ctx);
        assert_eq!(c.status, CheckStatus::Info);
        assert_eq!(c.current, "eth0 rx 512/4096, tx 512/4096 (current/maximum)");
        assert_eq!(
            c.fix.unwrap().command.as_deref(),
            Some("sudo ethtool -G eth0 rx 4096 tx 4096")
        );

        let tree = Tree::new(&with_nic(&[(
            "sys/class/net/eth0/statistics/rx_missed_errors",
            "12\n",
        )]));
        let mut ctx = tree.context();
        ctx.ethtool_rings = |_| Ok(ETHTOOL_SMALL.to_owned());
        assert_eq!(nic_rings(&ctx).status, CheckStatus::Warn);

        ctx.ethtool_rings = |_| Ok(ETHTOOL_MAX.to_owned());
        assert_eq!(nic_rings(&ctx).status, CheckStatus::Ok);
    }

    #[test]
    fn rings_without_ethtool_are_unknown_with_the_command() {
        let tree = Tree::new(&with_nic(&[]));
        let c = nic_rings(&tree.context());
        assert_eq!(c.status, CheckStatus::Unknown);
        assert_eq!(
            c.current,
            "ethtool is not installed; read them with: ethtool -g eth0"
        );
    }

    #[test]
    fn congestion_control_is_informational() {
        let tree = Tree::new(&[
            ("proc/sys/net/ipv4/tcp_congestion_control", "cubic\n"),
            (
                "proc/sys/net/ipv4/tcp_available_congestion_control",
                "reno cubic bbr\n",
            ),
        ]);
        let c = congestion(&tree.host());
        assert_eq!(c.status, CheckStatus::Info);
        assert!(c.fix.unwrap().text.contains("bbr is loaded"));
        let tree = Tree::new(&[("proc/sys/net/ipv4/tcp_congestion_control", "bbr\n")]);
        assert_eq!(congestion(&tree.host()).status, CheckStatus::Ok);
    }

    #[test]
    fn doctor_findings_appear_under_their_page_names() {
        let tree = Tree::new(&[
            ("proc/sys/net/ipv4/conf/all/rp_filter", "1\n"),
            ("proc/sys/net/ipv4/conf/eth0/rp_filter", "1\n"),
            ("sys/class/net/eth0/operstate", "up\n"),
            ("sys/class/net/eth0/device/vendor", "0x8086\n"),
        ]);
        let (checks, _) = super::checks(&tree.context());
        let rp = find(&checks, "network.rp_filter");
        assert_eq!(rp.status, CheckStatus::Warn);
        assert!(
            rp.fix
                .as_ref()
                .unwrap()
                .command
                .as_deref()
                .unwrap()
                .contains("rp_filter")
        );
        assert_eq!(rp.fix.as_ref().unwrap().docs.as_deref(), Some(DOCS_TUNE));
        for id in [
            "network.rmem",
            "network.wmem",
            "network.udp_mem",
            "network.backlog",
            "network.udp_drops",
            "network.nic_link",
            "network.nic_rings",
            "network.congestion",
            "network.softnet_drops",
            "network.igmp",
        ] {
            find(&checks, id);
        }
    }
}
