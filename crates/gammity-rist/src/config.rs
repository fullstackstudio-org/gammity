//! From the config (`rist` inputs and outputs) to [`RistOptions`].

use std::net::{IpAddr, Ipv4Addr};

use gammity_config::model::{RistLink, RistMode, RistProfile};

use crate::{Peer, Profile, RistError, RistOptions, SrpUser};

/// Builds the transport options of a `rist` input or output. The passphrase is resolved
/// (environment references) here, so a changed variable is picked up at the next start.
/// `interface_ipv4` resolves an interface name to the address a listener binds when it has
/// no `host` of its own.
pub fn options_from_link(
    link: &RistLink<'_>,
    label: &str,
    interface_ipv4: impl Fn(&str) -> std::io::Result<Ipv4Addr>,
) -> Result<RistOptions, RistError> {
    link.check().map_err(RistError::Invalid)?;
    let mut peers = Vec::new();
    for path in link.paths() {
        let host = path.host.map(str::trim).filter(|h| !h.is_empty());
        let mut peer = Peer {
            listen: path.mode == RistMode::Listener,
            host: host.map(str::to_owned),
            port: path.port,
            interface: path.interface.map(str::to_owned),
            weight: path.weight,
        };
        if peer.listen {
            let multicast = host
                .and_then(|h| {
                    h.trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<IpAddr>()
                        .ok()
                })
                .is_some_and(|ip| ip.is_multicast());
            // A unicast listener binds the interface's address (an explicit `host` wins); a
            // multicast group is joined on the interface (`miface`).
            if !multicast
                && let Some(iface) = peer.interface.take()
                && host.is_none()
            {
                let ip = match iface.parse::<IpAddr>() {
                    Ok(ip) => ip,
                    Err(_) => IpAddr::V4(
                        interface_ipv4(&iface)
                            .map_err(|e| RistError::Invalid(format!("interface `{iface}`: {e}")))?,
                    ),
                };
                peer.host = Some(ip.to_string());
            }
        }
        peers.push(peer);
    }
    let secret = match link.secret {
        Some(s) => Some(
            s.resolve()
                .map_err(|e| RistError::Invalid(format!("secret: {e}")))?
                .into_owned(),
        ),
        None => None,
    };
    let resolve = |secret: &gammity_config::Secret, what: &str| -> Result<String, RistError> {
        secret
            .resolve()
            .map(std::borrow::Cow::into_owned)
            .map_err(|e| RistError::Invalid(format!("{what}: {e}")))
    };
    let srp_user = match (link.username, link.password) {
        (Some(username), Some(password)) => Some(SrpUser {
            username: username.to_owned(),
            password: resolve(password, "password")?,
        }),
        _ => None,
    };
    let mut srp_users = Vec::new();
    for (k, u) in link.users.iter().enumerate() {
        srp_users.push(SrpUser {
            username: u.username.clone(),
            password: resolve(&u.password, &format!("users[{k}].password"))?,
        });
    }
    let opts = RistOptions {
        profile: match link.profile {
            RistProfile::Simple => Profile::Simple,
            RistProfile::Main => Profile::Main,
            RistProfile::Advanced => Profile::Advanced,
        },
        peers,
        buffer_ms: link.buffer_ms,
        secret,
        aes_bits: link.aes.bits(),
        bandwidth_kbps: link.bandwidth_kbps,
        cname: link.cname.map(str::to_owned),
        srp_user,
        srp_users,
        srp_compat: link.srp_compat,
        admission: false,
        label: label.to_owned(),
    };
    opts.validate()?;
    Ok(opts)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_config::model::RistOutput;

    fn output(v: serde_json::Value) -> RistOutput {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn paths_become_peers() {
        let o = output(serde_json::json!({
            "id": "o", "mode": "caller", "host": "192.0.2.1", "port": 5000, "weight": 3,
            "interface": "eth0", "secret": "psk-value", "aes": "256", "profile": "advanced",
            "peers": [
                { "mode": "listener", "port": 5002, "interface": "eth1" },
                { "mode": "listener", "host": "239.1.1.1", "port": 5004, "interface": "eth2" },
                { "mode": "listener", "port": 5006, "interface": "10.9.9.9" }
            ]
        }));
        let opts = options_from_link(&o.link(), "s/o", |name| {
            assert_eq!(name, "eth1");
            Ok(Ipv4Addr::new(10, 1, 1, 1))
        })
        .unwrap();
        assert_eq!(opts.profile, Profile::Advanced);
        assert_eq!(opts.aes_bits, 256);
        assert_eq!(opts.secret.as_deref(), Some("psk-value"));
        let p = &opts.peers;
        assert_eq!((p[0].listen, p[0].weight), (false, 3));
        assert_eq!(
            p[0].interface.as_deref(),
            Some("eth0"),
            "a caller binds its interface"
        );
        assert_eq!(p[1].host.as_deref(), Some("10.1.1.1"));
        assert_eq!(p[1].interface, None);
        assert_eq!(p[2].host.as_deref(), Some("239.1.1.1"));
        assert_eq!(
            p[2].interface.as_deref(),
            Some("eth2"),
            "multicast joins on it"
        );
        assert_eq!(p[3].host.as_deref(), Some("10.9.9.9"));
    }

    #[test]
    fn invalid_links_are_refused() {
        let o = output(serde_json::json!({ "id": "o", "mode": "caller", "port": 5000 }));
        assert!(options_from_link(&o.link(), "x", |_| Ok(Ipv4Addr::LOCALHOST)).is_err());
    }
}
