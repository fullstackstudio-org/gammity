//! Validation of the WebRTC server (`webrtc`) and the `webrtc` outputs (AD-66).

use super::{Validator, binds_overlap};
use crate::model::{Config, Output, WebRtcOutput};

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
    use super::valid_host_port;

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
