//! Validation of the WebRTC server (`webrtc`) and the `webrtc` outputs (AD-66).

use super::{Validator, binds_overlap};
use crate::model::{Config, IceServer, Output, WebRtcOutput};

impl Validator {
    pub(super) fn webrtc(&mut self, c: &Config) {
        let w = &c.webrtc;
        self.min("webrtc.max_sessions", w.max_sessions, 1);
        self.min("webrtc.max_sessions_per_ip", w.max_sessions_per_ip, 1);
        if w.listen.port() == 0 {
            self.error("webrtc.listen", "port 0 is not allowed");
        }
        for (i, ip) in w.public_ips.iter().enumerate() {
            if ip.is_unspecified() || ip.is_multicast() {
                self.error(
                    &format!("webrtc.public_ips[{i}]"),
                    "must be a unicast address viewers can reach",
                );
            }
        }
        if let Some(stun) = &w.stun_server
            && !valid_host_port(stun)
        {
            self.error(
                "webrtc.stun_server",
                "must be host:port, for example stun.example.net:3478",
            );
        }
        if let Some(tcp) = w.tcp_listen
            && tcp.port() == 0
        {
            self.error("webrtc.tcp_listen", "port 0 is not allowed");
        }
        for (i, server) in w.ice_servers.iter().enumerate() {
            self.ice_server(&format!("webrtc.ice_servers[{i}]"), server);
        }
        let used = c
            .streams
            .iter()
            .any(|s| s.outputs.iter().any(|o| matches!(o, Output::WebRtc(_))));
        if !used {
            return;
        }
        // The UDP port must not collide with the other UDP listeners of gammity.
        if c.srt.port != 0
            && binds_overlap(
                std::net::SocketAddr::new(w.listen.ip(), c.srt.port),
                w.listen,
            )
        {
            self.error(
                "webrtc.listen",
                format!("port {} is already used by srt.port", w.listen.port()),
            );
        }
        if let Some(tcp) = w.tcp_listen {
            let taken = c
                .http
                .listeners
                .iter()
                .enumerate()
                .map(|(i, l)| (format!("http.listeners[{i}]"), l.bind))
                .chain(
                    c.rtmp
                        .listeners
                        .iter()
                        .enumerate()
                        .map(|(i, l)| (format!("rtmp.listeners[{i}]"), l.bind)),
                )
                .chain(
                    c.rtsp
                        .listeners
                        .iter()
                        .enumerate()
                        .map(|(i, l)| (format!("rtsp.listeners[{i}]"), l.bind)),
                )
                .find(|(_, bind)| binds_overlap(*bind, tcp));
            if let Some((other, _)) = taken {
                self.error(
                    "webrtc.tcp_listen",
                    format!("TCP port {} is already used by {other}", tcp.port()),
                );
            }
        }
        if (c.rtsp.udp_port_min..=c.rtsp.udp_port_max).contains(&w.listen.port())
            && !c.rtsp.listeners.is_empty()
        {
            self.error(
                "webrtc.listen",
                format!(
                    "port {} lies in the RTP port pool of the RTSP server (rtsp.udp_port_min to rtsp.udp_port_max)",
                    w.listen.port()
                ),
            );
        }
    }

    /// One STUN or TURN server: its URLs and the credentials a TURN server needs.
    fn ice_server(&mut self, base: &str, s: &IceServer) {
        if s.urls.is_empty() {
            self.error(
                &format!("{base}.urls"),
                "name at least one stun:, turn: or turns: URL",
            );
        }
        let mut turn = false;
        for (k, url) in s.urls.iter().enumerate() {
            match ice_url_scheme(url) {
                Some(IceScheme::Stun) => {}
                Some(IceScheme::Turn) => turn = true,
                None => self.error(
                    &format!("{base}.urls[{k}]"),
                    "must be stun:host[:port], turn:host[:port][?transport=udp|tcp] or turns:host[:port][?transport=tcp]",
                ),
            }
        }
        let fixed = s.username.is_some() || s.password.is_some();
        if s.username.is_some() != s.password.is_some() {
            self.error(base, "username and password go together");
        }
        if fixed && s.secret.is_some() {
            self.error(
                base,
                "give either username and password or secret (short-lived credentials), not both",
            );
        }
        if turn && !fixed && s.secret.is_none() {
            self.error(
                base,
                "a TURN server needs credentials: username and password, or its shared secret",
            );
        }
        if !turn && (fixed || s.secret.is_some()) {
            self.warn(base, "credentials are only used for turn: and turns: URLs");
        }
        if let Some(u) = &s.username
            && (u.is_empty() || u.contains(['"', '\\']) || u.chars().any(char::is_control))
        {
            self.error(
                &format!("{base}.username"),
                "must not be empty or contain quotes, backslashes or control characters",
            );
        }
        if let Some(p) = &s.password {
            self.secret(&format!("{base}.password"), p);
        }
        if let Some(secret) = &s.secret {
            self.secret(&format!("{base}.secret"), secret);
        }
        if !(60..=604_800).contains(&s.credential_ttl_s) {
            self.error(
                &format!("{base}.credential_ttl_s"),
                "must be from 60 (a minute) to 604800 (a week)",
            );
        }
    }

    /// One `webrtc` output: its policy and limits.
    pub(super) fn webrtc_output(&mut self, base: &str, o: &WebRtcOutput) {
        if let Some(play) = &o.play {
            self.play_policy(&format!("{base}.play"), play);
        }
        if let Some(n) = o.max_clients {
            self.min(&format!("{base}.max_clients"), n, 1);
        }
    }
}

/// The kind of an ICE server URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IceScheme {
    Stun,
    Turn,
}

/// The scheme of an ICE server URL (RFC 7064, RFC 7065), `None` when it is not one: a host
/// name or address, an optional port, and for TURN an optional `?transport=udp|tcp`. The URL
/// goes into an HTTP header, so nothing else is allowed.
fn ice_url_scheme(url: &str) -> Option<IceScheme> {
    let (scheme, rest) = url.split_once(':')?;
    let (kind, transports): (IceScheme, &[&str]) = match scheme {
        "stun" | "stuns" => (IceScheme::Stun, &[]),
        "turn" => (IceScheme::Turn, &["udp", "tcp"]),
        "turns" => (IceScheme::Turn, &["tcp"]),
        _ => return None,
    };
    let (address, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    if let Some(q) = query {
        let transport = q.strip_prefix("transport=")?;
        if !transports.contains(&transport) {
            return None;
        }
    }
    let host_ok = |h: &str| {
        !h.is_empty()
            && h.len() <= 253
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    };
    if let Some(v6) = address.strip_prefix('[') {
        let (ip, after) = v6.split_once(']')?;
        ip.parse::<std::net::Ipv6Addr>().ok()?;
        if !after.is_empty() {
            after
                .strip_prefix(':')?
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)?;
        }
        return Some(kind);
    }
    match address.rsplit_once(':') {
        Some((host, port)) => {
            port.parse::<u16>().ok().filter(|p| *p != 0)?;
            host_ok(host).then_some(kind)
        }
        None => host_ok(address).then_some(kind),
    }
}

/// `host:port` with a port from 1 to 65535 and a host of letters, digits, `.`, `-`, or an
/// IPv6 address in brackets.
fn valid_host_port(s: &str) -> bool {
    let Some((host, port)) = s.rsplit_once(':') else {
        return false;
    };
    if !port.parse::<u16>().is_ok_and(|p| p != 0) {
        return false;
    }
    if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return v6.parse::<std::net::Ipv6Addr>().is_ok();
    }
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::{IceScheme, ice_url_scheme, valid_host_port};

    #[test]
    fn ice_server_urls() {
        for (url, kind) in [
            ("stun:stun.example.net", IceScheme::Stun),
            ("stun:192.0.2.1:3478", IceScheme::Stun),
            ("turn:turn.example.net:3478?transport=udp", IceScheme::Turn),
            ("turn:turn.example.net?transport=tcp", IceScheme::Turn),
            ("turns:turn.example.net:443?transport=tcp", IceScheme::Turn),
            ("turn:[2001:db8::1]:3478", IceScheme::Turn),
        ] {
            assert_eq!(ice_url_scheme(url), Some(kind), "{url}");
        }
        for bad in [
            "turn.example.net",
            "http://turn.example.net",
            "turn:",
            "turn:host:0",
            "turns:host?transport=udp",
            "turn:host?transport=sctp",
            "turn:host?foo=bar",
            "turn:host name",
            "turn:host\"; rel=x",
            "turn:[nope]:1",
        ] {
            assert_eq!(ice_url_scheme(bad), None, "{bad}");
        }
    }

    #[test]
    fn stun_addresses() {
        for ok in [
            "stun.example.net:3478",
            "192.0.2.1:19302",
            "[2001:db8::1]:3478",
        ] {
            assert!(valid_host_port(ok), "{ok}");
        }
        for bad in [
            "stun.example.net",
            ":3478",
            "host:0",
            "host:99999",
            "a b:1",
            "[nope]:1",
        ] {
            assert!(!valid_host_port(bad), "{bad}");
        }
    }
}
