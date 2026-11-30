//! Validation of the RTMP server (`rtmp`) and the RTMP inputs (AD-23).

use std::collections::HashMap;

use super::{Validator, binds_overlap};
use crate::model::{
    Config, Input, Output, PlayPolicy, PlayRequire, RtmpInput, RtmpMode, RtmpOutput, RtmpOutputMode,
};

/// Longest publish name.
const MAX_NAME: usize = 128;
/// RTMP stream keys shorter than this get a validation warning.
const MIN_GOOD_KEY_LEN: usize = 16;

/// What is wrong with an RTMP URL (`rtmp[s]://host[:port]/app[/stream][?query]`), if anything.
///
/// `stream`: `Some(true)` demands a stream name, `Some(false)` forbids one, `None` allows
/// both. The query is only checked for control characters; it may hold a secret.
pub(crate) fn rtmp_url_problem(url: &str, stream: Option<bool>) -> Option<String> {
    let rest = ["rtmp://", "rtmps://"].iter().find_map(|scheme| {
        url.get(..scheme.len())
            .filter(|head| head.eq_ignore_ascii_case(scheme))
            .map(|_| &url[scheme.len()..])
    });
    let Some(rest) = rest else {
        return Some("must start with rtmp:// or rtmps://".into());
    };
    if url.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return Some("must not contain spaces or control characters".into());
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.contains('@') {
        return Some("must not contain user info: credentials belong in the stream key".into());
    }
    let host_port = authority.strip_prefix('[').map_or(authority, |v6| {
        v6.split_once(']').map_or(authority, |(_, after)| after)
    });
    if authority.is_empty() || authority.starts_with(':') {
        return Some("has no host".into());
    }
    if let Some((_, port)) = host_port.rsplit_once(':')
        && !port.is_empty()
        && port.parse::<u16>().ok().is_none_or(|p| p == 0)
    {
        return Some(format!("invalid port {port:?}"));
    }
    let (app, name) = match path.split_once('/') {
        Some((app, name)) => (app, name),
        None => (path, ""),
    };
    let app = app.split('?').next().unwrap_or_default();
    if app.is_empty() {
        return Some("has no application name: rtmp://host/app[/stream]".into());
    }
    match (
        stream,
        name.split('?').next().unwrap_or_default().is_empty(),
    ) {
        (Some(true), true) => Some("has no stream name: rtmp://host/app/stream".into()),
        (Some(false), false) => {
            Some("must not name the stream when `key` is set: the key is the stream name".into())
        }
        _ => None,
    }
}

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

        // Play names are unique over every listener output, enabled or not (a separate
        // namespace from the publish names: one is for players, the other for publishers).
        let mut plays: HashMap<String, String> = HashMap::new();
        for (s, stream) in c.streams.iter().enumerate() {
            for (k, output) in stream.outputs.iter().enumerate() {
                let Output::Rtmp(o) = output else { continue };
                if o.mode != RtmpOutputMode::Listener {
                    continue;
                }
                let base = format!("streams[{s}].outputs[{k}]");
                if c.rtmp.listeners.is_empty() {
                    self.error(
                        &format!("{base}.mode"),
                        "a listener output needs the RTMP server: add an entry to rtmp.listeners",
                    );
                }
                let name = o.play_name(&stream.id);
                let path = if o.name.is_some() {
                    format!("{base}.name")
                } else {
                    base.clone()
                };
                if !valid_rtmp_name(name) {
                    self.error(
                        &path,
                        format!(
                            "play name {name:?} must be 1 to 128 letters, digits, '.', '_' or \
                             '-' (not starting with '.')"
                        ),
                    );
                } else if let Some(first) = plays.insert(name.to_owned(), base) {
                    self.error(
                        &path,
                        format!("play name {name:?} is already used by {first}"),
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
            } else if key
                .literal()
                .is_some_and(|k| k.chars().count() < MIN_GOOD_KEY_LEN)
            {
                self.warn(
                    &format!("{base}.key"),
                    format!(
                        "is shorter than {MIN_GOOD_KEY_LEN} characters: a short key can be \
                         guessed; use a long random one"
                    ),
                );
            }
        }
        if let Some(publish) = &i.publish {
            self.publish_policy(&format!("{base}.publish"), publish);
        }
        if i.mode == RtmpMode::Caller {
            match &i.url {
                None => self.error(&format!("{base}.url"), "is required in caller mode"),
                Some(url) => {
                    if let Some(problem) = rtmp_url_problem(url, Some(true)) {
                        self.error(&format!("{base}.url"), problem);
                    }
                }
            }
            for (set, field) in [
                (i.name.is_some(), "name"),
                (i.key.is_some(), "key"),
                (i.publish.is_some(), "publish"),
            ] {
                if set {
                    self.error(
                        &format!("{base}.{field}"),
                        "only applies to listener mode: a caller input pulls from `url`",
                    );
                }
            }
            return;
        }
        if i.url.is_some() {
            self.error(
                &format!("{base}.url"),
                "only applies to caller mode: a listener input waits for a publisher",
            );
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

impl Validator {
    /// An RTMP output: in push mode the target URL and the stream key, in listener mode the
    /// play name and policy.
    pub(super) fn rtmp_output(&mut self, base: &str, o: &RtmpOutput) {
        if o.mode == RtmpOutputMode::Listener {
            for (field, set) in [
                ("url", !o.url.is_empty()),
                ("key", o.key.is_some()),
                ("reconnect_s", o.reconnect_s != 5),
            ] {
                if set {
                    self.error(
                        &format!("{base}.{field}"),
                        "only applies to push mode: a listener output waits for players",
                    );
                }
            }
            if let Some(play) = &o.play {
                self.play_policy(&format!("{base}.play"), play);
                if play.require == PlayRequire::User {
                    self.error(
                        &format!("{base}.play.require"),
                        "\"user\" cannot be met by an RTMP player (there is no login): use \
                         \"token\", allow/deny or a backend",
                    );
                }
            }
            if let Some(n) = o.max_clients {
                self.min(&format!("{base}.max_clients"), n, 1);
            }
            return;
        }
        for (field, set) in [
            ("name", o.name.is_some()),
            ("max_clients", o.max_clients.is_some()),
            ("play", o.play.is_some()),
        ] {
            if set {
                self.error(
                    &format!("{base}.{field}"),
                    "only applies to listener mode: a push output publishes to `url`",
                );
            }
        }
        let stream = if o.key.is_some() { Some(false) } else { None };
        let names_stream = rtmp_url_problem(&o.url, Some(true)).is_none();
        if let Some(problem) = rtmp_url_problem(&o.url, stream) {
            self.error(&format!("{base}.url"), problem);
        } else if o.key.is_none() {
            if names_stream {
                self.warn(
                    &format!("{base}.url"),
                    "names the stream in the url, which the config API shows: put the stream key \
                     in `key` to keep it secret",
                );
            } else {
                self.error(
                    &format!("{base}.key"),
                    "is required when `url` names no stream: the key is the stream name",
                );
            }
        }
        if let Some(key) = &o.key {
            self.secret(&format!("{base}.key"), key);
            if key.literal().is_some_and(|k| {
                k.is_empty() || k.len() > 512 || k.bytes().any(|b| b.is_ascii_control())
            }) {
                self.error(
                    &format!("{base}.key"),
                    "must be 1 to 512 characters without control characters",
                );
            }
        }
        self.min(&format!("{base}.reconnect_s"), o.reconnect_s, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::{rtmp_url_problem, valid_rtmp_name};

    #[test]
    fn urls() {
        for ok in [
            "rtmp://host/app/stream",
            "rtmps://host:444/app/stream?key=1",
            "RTMP://[::1]:1935/app/s",
        ] {
            assert_eq!(rtmp_url_problem(ok, Some(true)), None, "{ok}");
        }
        assert_eq!(rtmp_url_problem("rtmp://host/app", Some(false)), None);
        assert_eq!(rtmp_url_problem("rtmp://host/app/x", None), None);
        for bad in [
            "http://host/app/s",
            "rtmp:///app/s",
            "rtmp://host/",
            "rtmp://host",
            "rtmp://host:0/app/s",
            "rtmp://host:x/app/s",
            "rtmp://u:p@host/app/s",
            "rtmp://host/app/s s",
        ] {
            assert!(rtmp_url_problem(bad, Some(true)).is_some(), "{bad}");
        }
        assert!(rtmp_url_problem("rtmp://host/app", Some(true)).is_some());
        assert!(rtmp_url_problem("rtmp://host/app/x", Some(false)).is_some());
    }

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
