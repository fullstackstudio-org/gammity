//! Validation of the RTSP playback server (`rtsp`) and the `rtsp` outputs (AD-69).

use std::collections::HashMap;

use super::rtmp::valid_rtmp_name;
use super::{Validator, binds_overlap};
use crate::model::{Config, Output, PlayRequire, RtspOutput};

/// Fewest ports of the UDP pool (two pairs: one player with video and audio).
const MIN_UDP_PORTS: u32 = 4;

impl Validator {
    pub(super) fn rtsp(&mut self, c: &Config) {
        let r = &c.rtsp;
        self.min("rtsp.max_connections", r.max_connections, 1);
        self.min("rtsp.max_connections_per_ip", r.max_connections_per_ip, 1);
        if !(10..=3600).contains(&r.session_timeout_s) {
            self.error("rtsp.session_timeout_s", "must be 10 to 3600 seconds");
        }
        if r.udp_port_min < 1024 {
            self.error("rtsp.udp_port_min", "must be 1024 or higher");
        }
        if u32::from(r.udp_port_max) + 1 < u32::from(r.udp_port_min) + MIN_UDP_PORTS {
            self.error(
                "rtsp.udp_port_max",
                format!(
                    "must leave at least {MIN_UDP_PORTS} ports from rtsp.udp_port_min ({})",
                    r.udp_port_min
                ),
            );
        }
        for (i, l) in r.listeners.iter().enumerate() {
            let base = format!("rtsp.listeners[{i}]");
            if l.bind.port() == 0 {
                self.error(&format!("{base}.bind"), "port 0 is not allowed");
            }
            if let Some(tls) = &l.tls {
                if tls.cert.is_empty() {
                    self.error(&format!("{base}.tls.cert"), "must not be empty");
                }
                if tls.key.is_empty() {
                    self.error(&format!("{base}.tls.key"), "must not be empty");
                }
            }
            let conflict = r.listeners[..i]
                .iter()
                .position(|o| binds_overlap(o.bind, l.bind))
                .map(|j| (format!("rtsp.listeners[{j}]"), r.listeners[j].bind))
                .or_else(|| {
                    c.http
                        .listeners
                        .iter()
                        .position(|o| binds_overlap(o.bind, l.bind))
                        .map(|j| (format!("http.listeners[{j}]"), c.http.listeners[j].bind))
                })
                .or_else(|| {
                    c.rtmp
                        .listeners
                        .iter()
                        .position(|o| binds_overlap(o.bind, l.bind))
                        .map(|j| (format!("rtmp.listeners[{j}]"), c.rtmp.listeners[j].bind))
                });
            if let Some((other, bind)) = conflict {
                self.error(
                    &format!("{base}.bind"),
                    format!("address {} conflicts with {other} ({bind})", l.bind),
                );
            }
        }

        // Path names are unique over every RTSP output, enabled or not, so enabling an
        // output never makes another one unreachable.
        let mut names: HashMap<String, String> = HashMap::new();
        for (s, stream) in c.streams.iter().enumerate() {
            for (k, output) in stream.outputs.iter().enumerate() {
                let Output::Rtsp(o) = output else { continue };
                let base = format!("streams[{s}].outputs[{k}]");
                if c.rtsp.listeners.is_empty() {
                    self.error(
                        &format!("{base}.type"),
                        "an rtsp output needs the RTSP server: add an entry to rtsp.listeners",
                    );
                }
                let name = o.path_name(&stream.id);
                let path = if o.name.is_some() {
                    format!("{base}.name")
                } else {
                    base.clone()
                };
                if !valid_rtmp_name(name) {
                    self.error(
                        &path,
                        format!(
                            "path name {name:?} must be 1 to 128 letters, digits, '.', '_' or \
                             '-' (not starting with '.')"
                        ),
                    );
                } else if let Some(first) = names.insert(name.to_owned(), base) {
                    self.error(
                        &path,
                        format!("path name {name:?} is already used by {first}"),
                    );
                }
            }
        }
    }

    /// One `rtsp` output: its policy and limits.
    pub(super) fn rtsp_output(&mut self, base: &str, o: &RtspOutput) {
        if let Some(play) = &o.play {
            self.play_policy(&format!("{base}.play"), play);
            if play.require == PlayRequire::User {
                self.error(
                    &format!("{base}.play.require"),
                    "\"user\" cannot be met by an RTSP player (there is no dashboard login): \
                     use \"token\", allow/deny or a backend",
                );
            }
        }
        if let Some(n) = o.max_clients {
            self.min(&format!("{base}.max_clients"), n, 1);
        }
    }
}
