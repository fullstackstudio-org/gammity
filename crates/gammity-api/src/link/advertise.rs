//! The address other servers reach this server's link listener at, when `link.advertise` is
//! empty: derived from the config and the network interfaces, so a join code needs no
//! address typed in.
//!
//! Order: the `url` of this node in `cluster.nodes`; else the first listener with the `link`
//! role whose address is not loopback. A listener bound to a specific address uses it; one
//! bound to the unspecified address (`0.0.0.0`, `[::]`) uses the first address of an
//! interface that is up, not loopback, and not a container or VPN bridge (those come last).
//! The scheme is `https` when the listener has TLS, the port is the listener's.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use gammity_config::model::{Config, ListenerRole};
use gammity_input::NetInterface;

/// Interface name prefixes of bridges and tunnels: their addresses are only used when no
/// other interface has one.
const VIRTUAL: [&str; 11] = [
    "docker", "br-", "veth", "virbr", "cni", "flannel", "cali", "kube", "tun", "tap", "wg",
];

/// The effective advertised address: `link.advertise`, else [`derived`] from the interfaces
/// of this machine.
#[must_use]
pub fn effective(config: &Config) -> Option<String> {
    config.link.advertise.clone().or_else(|| default_of(config))
}

/// The address an empty `link.advertise` stands for (from the interfaces of this machine).
#[must_use]
pub fn default_of(config: &Config) -> Option<String> {
    let needs_interfaces = config
        .http
        .listeners
        .iter()
        .any(|l| l.roles.contains(&ListenerRole::Link) && l.bind.ip().is_unspecified());
    let interfaces = if needs_interfaces {
        gammity_input::list_interfaces().unwrap_or_default()
    } else {
        Vec::new()
    };
    derived(config, &interfaces)
}

/// The address an empty `link.advertise` stands for, from `config` and `interfaces`.
#[must_use]
pub fn derived(config: &Config, interfaces: &[NetInterface]) -> Option<String> {
    if let Some(cluster) = &config.cluster
        && let Some(node) = cluster.node(&cluster.id)
    {
        let url = node.url.trim().trim_end_matches('/');
        if !url.is_empty() {
            return Some(url.to_owned());
        }
    }
    config
        .http
        .listeners
        .iter()
        .filter(|l| l.roles.contains(&ListenerRole::Link))
        .find_map(|l| {
            let ip = match l.bind.ip() {
                ip if ip.is_unspecified() => interface_address(interfaces, ip.is_ipv6())?,
                ip if ip.is_loopback() => return None,
                ip => ip,
            };
            let scheme = if l.tls.is_some() { "https" } else { "http" };
            let host = match ip {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6) => format!("[{v6}]"),
            };
            Some(format!("{scheme}://{host}:{}", l.bind.port()))
        })
}

/// The first usable address of an interface: IPv4 first (an IPv6 address only for a listener
/// bound to `[::]`), physical interfaces before bridges and tunnels.
fn interface_address(interfaces: &[NetInterface], v6_ok: bool) -> Option<IpAddr> {
    let usable = |i: &&NetInterface| i.up && !i.loopback;
    let is_virtual = |i: &NetInterface| VIRTUAL.iter().any(|p| i.name.starts_with(p));
    let v4 = |i: &NetInterface| -> Option<IpAddr> {
        i.ipv4.iter().copied().find(|a| v4_ok(*a)).map(IpAddr::V4)
    };
    let v6 = |i: &NetInterface| -> Option<IpAddr> {
        i.ipv6
            .iter()
            .copied()
            .find(|a| v6_global(*a))
            .map(IpAddr::V6)
    };
    for physical in [true, false] {
        let mut candidates = interfaces
            .iter()
            .filter(usable)
            .filter(|i| is_virtual(i) != physical);
        if let Some(found) = candidates.clone().find_map(v4) {
            return Some(found);
        }
        if v6_ok && let Some(found) = candidates.find_map(v6) {
            return Some(found);
        }
    }
    None
}

fn v4_ok(a: Ipv4Addr) -> bool {
    !a.is_loopback() && !a.is_unspecified() && !a.is_link_local() && !a.is_multicast()
}

fn v6_global(a: Ipv6Addr) -> bool {
    // Neither loopback, unspecified, multicast nor link-local (fe80::/10).
    !a.is_loopback()
        && !a.is_unspecified()
        && !a.is_multicast()
        && (a.segments()[0] & 0xffc0) != 0xfe80
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn iface(name: &str, up: bool, loopback: bool, v4: &[&str], v6: &[&str]) -> NetInterface {
        NetInterface {
            name: name.to_owned(),
            up,
            loopback,
            multicast: true,
            ipv4: v4.iter().map(|a| a.parse().unwrap()).collect(),
            ipv6: v6.iter().map(|a| a.parse().unwrap()).collect(),
        }
    }

    fn config(listeners: &str, extra: &str) -> Config {
        serde_json::from_str(&format!(
            r#"{{ "version": 1, "http": {{ "listeners": {listeners} }} {extra} }}"#
        ))
        .unwrap()
    }

    fn machine() -> Vec<NetInterface> {
        vec![
            iface("docker0", true, false, &["172.17.0.1"], &[]),
            iface(
                "eth0",
                true,
                false,
                &["169.254.3.3", "10.20.0.5"],
                &["fe80::1", "2001:db8::5"],
            ),
            iface("lo", true, true, &["127.0.0.1"], &["::1"]),
        ]
    }

    #[test]
    fn an_unspecified_listener_takes_the_first_physical_interface() {
        let c = config(r#"[{ "bind": "0.0.0.0:8000", "roles": ["link"] }]"#, "");
        assert_eq!(
            derived(&c, &machine()).as_deref(),
            Some("http://10.20.0.5:8000")
        );
        // A bridge only when nothing else has an address; a downed interface never.
        let only_bridge = vec![
            iface("docker0", true, false, &["172.17.0.1"], &[]),
            iface("eth0", false, false, &["10.20.0.5"], &[]),
        ];
        assert_eq!(
            derived(&c, &only_bridge).as_deref(),
            Some("http://172.17.0.1:8000")
        );
        assert_eq!(derived(&c, &[]), None, "no interface: nothing to offer");
    }

    #[test]
    fn tls_a_specific_address_and_ipv6() {
        let tls = r#", "tls": { "cert": "/etc/gammity/cert.pem", "key": "/etc/gammity/key.pem" }"#;
        let c = config(
            &format!(r#"[{{ "bind": "10.20.0.9:8443", "roles": ["link"] {tls} }}]"#),
            "",
        );
        assert_eq!(
            derived(&c, &machine()).as_deref(),
            Some("https://10.20.0.9:8443")
        );
        let c = config(r#"[{ "bind": "[::]:8000", "roles": ["link"] }]"#, "");
        let v6_only = vec![iface("eth0", true, false, &[], &["fe80::1", "2001:db8::5"])];
        assert_eq!(
            derived(&c, &v6_only).as_deref(),
            Some("http://[2001:db8::5]:8000")
        );
        // An IPv4 listener never advertises an IPv6 address.
        let c = config(r#"[{ "bind": "0.0.0.0:8000", "roles": ["link"] }]"#, "");
        assert_eq!(derived(&c, &v6_only), None);
    }

    #[test]
    fn only_link_listeners_off_loopback_count() {
        // Loopback and a listener without the link role are skipped; the next one is used.
        let c = config(
            r#"[{ "bind": "127.0.0.1:8000", "roles": ["link"] },
                { "bind": "10.20.0.9:8001", "roles": ["api"] },
                { "bind": "0.0.0.0:8002", "roles": ["link", "play"] }]"#,
            "",
        );
        assert_eq!(
            derived(&c, &machine()).as_deref(),
            Some("http://10.20.0.5:8002")
        );
        let c = config(r#"[{ "bind": "127.0.0.1:8000", "roles": ["link"] }]"#, "");
        assert_eq!(derived(&c, &machine()), None);
    }

    #[test]
    fn a_cluster_node_advertises_its_node_url_and_the_setting_wins() {
        let cluster = r#", "cluster": { "id": "n1", "secret": "0123456789abcdef0123456789abcdef",
            "nodes": [{ "id": "n0", "url": "https://n0.example.net:8443" },
                      { "id": "n1", "url": "https://n1.example.net:8443/" }] }"#;
        let c = config(
            r#"[{ "bind": "0.0.0.0:8000", "roles": ["link"] }]"#,
            cluster,
        );
        assert_eq!(
            derived(&c, &machine()).as_deref(),
            Some("https://n1.example.net:8443")
        );
        let mut c = config(r#"[{ "bind": "0.0.0.0:8000", "roles": ["link"] }]"#, "");
        c.link.advertise = Some("https://origin.example.net:8443".to_owned());
        assert_eq!(
            effective(&c).as_deref(),
            Some("https://origin.example.net:8443")
        );
    }
}
