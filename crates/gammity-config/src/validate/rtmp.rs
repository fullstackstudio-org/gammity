//! Validation of the RTMP server (`rtmp`) and the RTMP inputs (AD-23).

use std::collections::HashMap;

use super::{Validator, binds_overlap};
use crate::model::{Config, Input, PlayPolicy, RtmpInput, RtmpMode};

/// Longest publish name.
const MAX_NAME: usize = 128;

/// Whether `name` is usable as a publish name or application name: letters, digits, `.`,
/// `_` and `-`, not starting with `.`.
pub(crate) fn valid_rtmp_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl Validator {
    pub(super) fn rtmp(&mut self, c: &Config) {
        let r = &c.rtmp;
        if !valid_rtmp_name(&r.app) {
            self.error(
                "rtmp.app",
                "must be 1 to 128 letters, digits, '.', '_' or '-' (not starting with '.')",
            );
        }
        self.min("rtmp.max_connections", r.max_connections, 1);
        self.min("rtmp.max_connections_per_ip", r.max_connections_per_ip, 1);
        for (i, l) in r.listeners.iter().enumerate() {
            let base = format!("rtmp.listeners[{i}]");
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
            if let Some(j) = r.listeners[..i]
                .iter()
                .position(|o| binds_overlap(o.bind, l.bind))
            {
                self.error(
                    &format!("{base}.bind"),
                    format!(
                        "address {} conflicts with rtmp.listeners[{j}] ({})",
                        l.bind, r.listeners[j].bind
                    ),
                );
            } else if let Some(j) = c
                .http
                .listeners
                .iter()
                .position(|o| binds_overlap(o.bind, l.bind))
            {
                self.error(
                    &format!("{base}.bind"),
                    format!(
                        "address {} conflicts with http.listeners[{j}] ({})",
                        l.bind, c.http.listeners[j].bind
                    ),
                );
            }
        }

        // Publish names are unique over every listener input, enabled or not, so enabling an
        // input never makes another one unreachable.
        let mut names: HashMap<String, String> = HashMap::new();
        for (s, stream) in c.streams.iter().enumerate() {
            for (k, input) in stream.inputs.iter().enumerate() {
                let Input::Rtmp(i) = input else { continue };
                let base = format!("streams[{s}].inputs[{k}]");
                self.rtmp_input(c, &base, i);
                if i.mode != RtmpMode::Listener {
                    continue;
                }
                let name = i.publish_name(&stream.id);
                let path = if i.name.is_some() {
                    format!("{base}.name")
                } else {
                    base.clone()
                };
                if !valid_rtmp_name(name) {
                    self.error(
                        &path,
                        format!(
                            "publish name {name:?} must be 1 to 128 letters, digits, '.', '_' or \
                             '-' (not starting with '.')"
                        ),
                    );
                } else if let Some(first) = names.insert(name.to_owned(), base.clone()) {
                    self.error(
                        &path,
                        format!("publish name {name:?} is already used by {first}"),
                    );
                }
            }
        }
    }

    fn rtmp_input(&mut self, c: &Config, base: &str, i: &RtmpInput) {
        if let Some(key) = &i.key {
            self.secret(&format!("{base}.key"), key);
            if key.literal().is_some_and(|k| {
                k.is_empty() || k.len() > 256 || k.bytes().any(|b| b.is_ascii_control())
            }) {
                self.error(
                    &format!("{base}.key"),
                    "must be 1 to 256 characters without control characters",
                );
            }
        }
        if let Some(publish) = &i.publish {
            self.publish_policy(&format!("{base}.publish"), publish);
        }
        if i.mode != RtmpMode::Listener {
            return;
        }
        if c.rtmp.listeners.is_empty() {
            self.error(
                &format!("{base}.mode"),
                "a listener input needs the RTMP server: add an entry to rtmp.listeners",
            );
        }
        let policy: &PlayPolicy = i.publish.as_ref().unwrap_or(&c.auth.publish);
        if i.key.is_none() && policy.backend.is_none() && policy.allow.is_empty() {
            self.error(
                &format!("{base}.key"),
                "is required: without a key, a publish policy with a backend or a non-empty \
                 allow list, anybody could publish to this input",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::valid_rtmp_name;

    #[test]
    fn publish_names() {
        for ok in ["live", "ch1", "a.b_c-d", "X"] {
            assert!(valid_rtmp_name(ok), "{ok}");
        }
        for bad in ["", ".x", "a/b", "a?b", "a b", "ä", &"x".repeat(129)] {
            assert!(!valid_rtmp_name(bad), "{bad}");
        }
    }
}
