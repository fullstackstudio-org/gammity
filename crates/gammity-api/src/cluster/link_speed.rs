//! The link speed of the network interface a node serves on, read from Linux sysfs and procfs
//! (no C call, no extra dependency), for the node's bandwidth capacity when
//! `cluster.nodes[].capacity` declares none.
//!
//! **Which interface.** The hosts of the node's `play_url` (viewers) and `url` (cluster
//! traffic), in that order: an IPv4 address goes through the interface of the longest
//! matching route in `/proc/net/route`, an IPv6 address through the interface that holds it
//! in `/proc/net/if_inet6`. A host name, an unspecified or a loopback address resolves to the
//! interface of the default route. The first host whose interface has a known speed wins.
//!
//! **Which speed.** `/sys/class/net/<if>/speed` (Mbit/s) of a physical interface (one with a
//! `device`) or of a bond (its speed is the sum of its active members). A virtual interface
//! is followed to what it runs on: a VLAN or macvlan to its `lower_*` interface, a bridge to
//! its fastest member (`brif/`). Anything else (loopback, tunnels, veth, a speed of `-1` or
//! an unreadable file) is unknown, and an unknown speed is no limit.
//!
//! Everything takes a root directory so the tests run against a fake tree.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use crate::dto::DetectedLink;

/// How deep virtual interfaces are followed (a VLAN on a bond on ... is 2).
const MAX_DEPTH: usize = 4;

/// Detects the link speed for the node whose `play_url` and `url` are given (best first),
/// under `root` (`/` on a real system).
#[must_use]
pub fn detect(root: &Path, urls: &[&str]) -> Option<DetectedLink> {
    let routes = read_routes(root);
    let default_if = routes
        .iter()
        .filter(|r| r.mask == 0)
        .min_by_key(|r| r.metric)
        .map(|r| r.iface.clone());
    let mut tried: Vec<String> = Vec::new();
    for url in urls {
        let iface = match host_of(url).and_then(|h| h.parse::<IpAddr>().ok()) {
            Some(ip) if !ip.is_unspecified() && !ip.is_loopback() => match ip {
                IpAddr::V4(v4) => route_iface(&routes, v4),
                IpAddr::V6(v6) => v6_iface(root, v6),
            },
            _ => default_if.clone(),
        };
        let Some(iface) = iface else { continue };
        if tried.contains(&iface) {
            continue;
        }
        tried.push(iface.clone());
        if let Some((interfaces, mbps)) = speed_of(root, &iface, 0) {
            return Some(DetectedLink { interfaces, mbps });
        }
    }
    None
}

/// The host of `http(s)://host:port/...` (an IPv6 literal without its brackets).
fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next();
    }
    let host = authority.split(':').next()?;
    (!host.is_empty()).then_some(host)
}

#[derive(Debug, Clone)]
struct Route {
    iface: String,
    dest: u32,
    mask: u32,
    metric: u32,
}

/// The IPv4 routes of `/proc/net/route` (the kernel writes an address as the hex of its bytes
/// read as a little-endian number).
fn read_routes(root: &Path) -> Vec<Route> {
    let Ok(text) = std::fs::read_to_string(root.join("proc/net/route")) else {
        return Vec::new();
    };
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 8 {
                return None;
            }
            let hex = |s: &str| u32::from_str_radix(s, 16).ok();
            Some(Route {
                iface: f[0].to_owned(),
                dest: u32::from_be_bytes(hex(f[1])?.to_le_bytes()),
                metric: f[6].parse().unwrap_or(0),
                mask: u32::from_be_bytes(hex(f[7])?.to_le_bytes()),
            })
        })
        .collect()
}

/// The interface of the longest route that matches `ip`.
fn route_iface(routes: &[Route], ip: Ipv4Addr) -> Option<String> {
    let ip = u32::from(ip);
    routes
        .iter()
        .filter(|r| ip & r.mask == r.dest & r.mask)
        .max_by(|a, b| {
            a.mask
                .count_ones()
                .cmp(&b.mask.count_ones())
                .then(b.metric.cmp(&a.metric))
        })
        .map(|r| r.iface.clone())
}

/// The interface that holds the IPv6 address `ip` (`/proc/net/if_inet6`).
fn v6_iface(root: &Path, ip: Ipv6Addr) -> Option<String> {
    let text = std::fs::read_to_string(root.join("proc/net/if_inet6")).ok()?;
    let want = ip
        .octets()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    text.lines().find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        (f.len() >= 6 && f[0].eq_ignore_ascii_case(&want)).then(|| f[5].to_owned())
    })
}

fn net_dir(root: &Path, iface: &str) -> Option<PathBuf> {
    // An interface name never holds a path separator; refuse one rather than leave the tree.
    if iface.is_empty() || iface.contains('/') || iface.starts_with('.') {
        return None;
    }
    let dir = root.join("sys/class/net").join(iface);
    dir.is_dir().then_some(dir)
}

/// The speed (Mbit/s) of `iface` and the interfaces it was read from.
fn speed_of(root: &Path, iface: &str, depth: usize) -> Option<(Vec<String>, f64)> {
    if depth > MAX_DEPTH {
        return None;
    }
    let dir = net_dir(root, iface)?;
    if dir.join("device").exists() || dir.join("bonding").is_dir() {
        let speed = std::fs::read_to_string(dir.join("speed")).ok()?;
        let mbps: i64 = speed.trim().parse().ok()?;
        #[allow(clippy::cast_precision_loss)]
        return (mbps > 0).then(|| (vec![iface.to_owned()], mbps as f64));
    }
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    // A VLAN or macvlan: the interface it runs on.
    let mut lowers: Vec<&str> = entries
        .iter()
        .filter_map(|n| n.strip_prefix("lower_"))
        .collect();
    lowers.sort_unstable();
    // A bridge: its members.
    let mut members: Vec<String> = std::fs::read_dir(dir.join("brif"))
        .map(|rd| {
            rd.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    members.sort_unstable();
    lowers
        .into_iter()
        .map(str::to_owned)
        .chain(members)
        .filter_map(|lower| speed_of(root, &lower, depth + 1))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(mut ifs, mbps)| {
            ifs.insert(0, iface.to_owned());
            (ifs, mbps)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake root, removed when dropped.
    struct Tree(PathBuf);

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Tree {
        fn new() -> Self {
            static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("gammity-linkspeed-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("mkdir");
            Self(dir)
        }
        fn root(&self) -> &Path {
            &self.0
        }
        fn file(&self, rel: &str, text: &str) -> &Self {
            let p = self.root().join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(p, text).expect("write");
            self
        }
        fn dir(&self, rel: &str) -> &Self {
            std::fs::create_dir_all(self.root().join(rel)).expect("mkdir");
            self
        }
        /// A physical interface with `speed` Mbit/s.
        fn nic(&self, name: &str, speed: &str) -> &Self {
            self.dir(&format!("sys/class/net/{name}/device"))
                .file(&format!("sys/class/net/{name}/speed"), speed)
        }
        fn routes(&self, lines: &[&str]) -> &Self {
            let mut text = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n".to_owned();
            for l in lines {
                text.push_str(l);
                text.push('\n');
            }
            self.file("proc/net/route", &text)
        }
    }

    // 10.0.0.0/24 on eth0, 192.168.1.0/24 on eth1, default via eth1.
    const ROUTES: [&str; 3] = [
        "eth1\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0",
        "eth0\t0000000A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0",
        "eth1\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0",
    ];

    #[test]
    fn the_host_of_a_url() {
        assert_eq!(host_of("http://10.0.0.5:8000"), Some("10.0.0.5"));
        assert_eq!(host_of("https://tv.example/path"), Some("tv.example"));
        assert_eq!(host_of("https://[2001:db8::1]:443/x"), Some("2001:db8::1"));
        assert_eq!(host_of("http://u:p@10.0.0.5/"), Some("10.0.0.5"));
        assert_eq!(host_of("http://"), None);
    }

    #[test]
    fn the_interface_of_the_address_gives_the_speed() {
        let t = Tree::new();
        t.routes(&ROUTES)
            .nic("eth0", "10000\n")
            .nic("eth1", "1000\n");
        let d = detect(t.root(), &["http://10.0.0.5:8000"]).expect("detected");
        assert_eq!(d.interfaces, vec!["eth0"]);
        assert!((d.mbps - 10_000.0).abs() < f64::EPSILON);
        // play_url first: its interface wins.
        let d = detect(t.root(), &["http://192.168.1.7", "http://10.0.0.5:8000"]).expect("d");
        assert_eq!(d.interfaces, vec!["eth1"]);
        // A name or 0.0.0.0: the default route.
        let d = detect(t.root(), &["https://node1.example:8443"]).expect("default route");
        assert_eq!(d.interfaces, vec!["eth1"]);
        let d = detect(t.root(), &["http://0.0.0.0:8000"]).expect("default route");
        assert_eq!(d.interfaces, vec!["eth1"]);
    }

    #[test]
    fn virtual_interfaces_are_followed_or_ignored() {
        let t = Tree::new();
        t.routes(&[
            "br0\t00000000\t0101A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0",
            "eth0.100\t0000000A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0",
            "tun0\t00001FAC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0",
        ])
        .nic("eth0", "25000")
        .nic("eth1", "1000")
        .nic("eth2", "10000")
        // VLAN on eth0.
        .dir("sys/class/net/eth0.100/lower_eth0")
        // Bridge over eth1 and eth2: its fastest member.
        .dir("sys/class/net/br0/brif/eth1")
        .dir("sys/class/net/br0/brif/eth2")
        // A tunnel: no device, nothing under it.
        .file("sys/class/net/tun0/speed", "-1")
        // A bond reports the sum of its members.
        .dir("sys/class/net/bond0/bonding")
        .file("sys/class/net/bond0/speed", "20000");
        let d = detect(t.root(), &["http://10.0.0.9"]).expect("vlan");
        assert_eq!(d.interfaces, vec!["eth0.100", "eth0"]);
        assert!((d.mbps - 25_000.0).abs() < f64::EPSILON);
        let d = detect(t.root(), &["http://node.example"]).expect("bridge");
        assert_eq!(d.interfaces, vec!["br0", "eth2"]);
        assert!((d.mbps - 10_000.0).abs() < f64::EPSILON);
        assert_eq!(
            detect(t.root(), &["http://172.31.0.1"]),
            None,
            "tunnel: unknown"
        );
        // A bond as the route of the address.
        let t2 = Tree::new();
        t2.routes(&["bond0\t00000000\t0101A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0"])
            .dir("sys/class/net/bond0/bonding")
            .file("sys/class/net/bond0/speed", "20000");
        let d = detect(t2.root(), &["http://n"]).expect("bond");
        assert_eq!(d.interfaces, vec!["bond0"]);
        assert!((d.mbps - 20_000.0).abs() < f64::EPSILON);
    }

    #[test]
    fn unknown_speeds_are_no_limit() {
        let t = Tree::new();
        t.routes(&ROUTES).nic("eth0", "-1").nic("eth1", "garbage");
        assert_eq!(
            detect(t.root(), &["http://10.0.0.5", "http://192.168.1.2"]),
            None
        );
        // No procfs at all (not Linux): nothing.
        let empty = Tree::new();
        assert_eq!(detect(empty.root(), &["http://10.0.0.5"]), None);
        // The first host without a known speed falls through to the next.
        let t = Tree::new();
        t.routes(&ROUTES).nic("eth0", "-1").nic("eth1", "1000");
        let d = detect(t.root(), &["http://10.0.0.5", "http://192.168.1.2"]).expect("eth1");
        assert_eq!(d.interfaces, vec!["eth1"]);
    }

    #[test]
    fn an_ipv6_address_is_found_on_its_interface() {
        let t = Tree::new();
        t.nic("eth3", "40000").file(
            "proc/net/if_inet6",
            "20010db8000000000000000000000001 03 40 00 80     eth3\nfe800000000000000000000000000001 02 40 20 80 lo\n",
        );
        let d = detect(t.root(), &["https://[2001:db8::1]:8443"]).expect("v6");
        assert_eq!(d.interfaces, vec!["eth3"]);
    }

    #[test]
    fn an_interface_name_cannot_leave_the_tree() {
        let t = Tree::new();
        assert_eq!(speed_of(t.root(), "../../etc", 0), None);
        assert_eq!(speed_of(t.root(), "a/b", 0), None);
    }
}
