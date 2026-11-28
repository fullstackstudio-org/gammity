//! Astra-style address options in input URLs.
//!
//! Besides the structured fields, an input may carry its settings in a URL with options after
//! a `#`, the way Cesbo Astra writes them:
//!
//! ```text
//! http://host/path#ua=VLC/3.0&timeout=10&no_reload
//! srt://host:5000#passphrase=...&latency=200&streamid=...&mode=caller
//! udp://eth0@239.1.1.1:1234#src=10.0.0.1&renew=60&socket_size=2097152
//! ```
//!
//! [`expand`] runs on the raw JSON before it is deserialized: the options are mapped onto the
//! typed fields of `HttpInput`, `HlsInput`, `RtspInput`, `SrtInput` and `UdpInput` and the
//! fragment is removed, so the rest of gammity never sees URL options. `http`, `hls` and
//! `rtsp` inputs keep their `url` field. `udp` and `srt` inputs have no URL field in the model; for them a `url` key is
//! accepted as a shorthand for `address`/`port`/`interface` and `host`/`port`/`mode`.
//!
//! A structured field that is also set in the config always wins: the option is dropped and a
//! warning names the path. Unknown options are warned about and ignored. Values of
//! `passphrase` are never copied into a message.

use std::net::IpAddr;

use serde_json::{Map, Value, json};

use crate::validate::Issue;

/// Adds the optional `url` shorthand to the JSON schema of `udp` and `srt` inputs. The model
/// has no such field: [`expand`] turns it into the typed fields before deserializing.
pub(crate) fn url_shorthand_schema(schema: &mut schemars::Schema) {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert(
            "url".to_owned(),
            json!({
                "type": "string",
                "description": "Address shorthand with Astra-style options after `#`, for example `udp://eth0@239.1.1.1:1234#src=10.0.0.1` or `srt://host:9000#latency=200`. Fields set explicitly win over the URL. See docs/config-urls.md."
            }),
        );
    }
}

/// What [`expand`] found: the warnings and errors, in file order.
pub type Findings = Vec<Issue>;

/// Expands the URL options of all inputs in `config` (the raw config document) in place.
/// Returns the findings; any error means the document must not be used.
pub fn expand(config: &mut Value) -> Findings {
    let mut findings = Vec::new();
    let Some(streams) = config.get_mut("streams").and_then(Value::as_array_mut) else {
        return findings;
    };
    for (s, stream) in streams.iter_mut().enumerate() {
        let Some(inputs) = stream.get_mut("inputs").and_then(Value::as_array_mut) else {
            continue;
        };
        for (i, input) in inputs.iter_mut().enumerate() {
            if let Some(object) = input.as_object_mut() {
                let path = format!("streams[{s}].inputs[{i}]");
                expand_input(object, &path, &mut findings);
            }
        }
    }
    findings
}

fn expand_input(input: &mut Map<String, Value>, path: &str, findings: &mut Findings) {
    let Some(Value::String(kind)) = input.get("type") else {
        return;
    };
    let kind = kind.clone();
    let Some(Value::String(url)) = input.get("url") else {
        return;
    };
    let url = url.clone();
    let url_path = format!("{path}.url");
    let mut ctx = Ctx {
        input,
        path: &url_path,
        findings,
    };
    match kind.as_str() {
        "http" | "hls" | "rtsp" => {
            let (base, options) = split_fragment(&url);
            if options.is_some() {
                ctx.input
                    .insert("url".to_owned(), Value::String(base.to_owned()));
            }
            if let Some(options) = options {
                ctx.apply(&kind, options);
            }
        }
        "srt" => {
            ctx.input.remove("url");
            let (base, options) = split_fragment(&url);
            ctx.srt_address(base);
            if let Some(options) = options {
                ctx.apply("srt", options);
            }
            ctx.srt_default_mode();
        }
        "udp" => {
            ctx.input.remove("url");
            let (base, options) = split_fragment(&url);
            let rtp_scheme = ctx.udp_address(base);
            if let Some(options) = options {
                ctx.apply("udp", options);
            }
            // `rtp://` is a default: an explicit `rtp` field or `#rtp=` option decides.
            if rtp_scheme && !ctx.input.contains_key("rtp") {
                ctx.input.insert("rtp".to_owned(), Value::Bool(true));
            }
        }
        _ => {}
    }
}

/// The URL without its fragment, and the fragment (the options) when there is one.
fn split_fragment(url: &str) -> (&str, Option<&str>) {
    match url.split_once('#') {
        Some((base, options)) => (base, Some(options)),
        None => (url, None),
    }
}

/// Percent-decodes `text`; invalid escapes are kept as written.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `host:port` with an optional bracketed IPv6 host; the port is split off at the last colon
/// outside the brackets.
fn split_host_port(authority: &str) -> (&str, Option<&str>) {
    if let Some(rest) = authority.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((host, tail)) => (host, tail.strip_prefix(':')),
            None => (authority, None),
        };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    }
}

struct Ctx<'a> {
    input: &'a mut Map<String, Value>,
    /// Path of the `url` key, for messages.
    path: &'a str,
    findings: &'a mut Findings,
}

impl Ctx<'_> {
    fn error(&mut self, message: String) {
        self.findings.push(Issue::error(self.path, message));
    }

    fn warn(&mut self, message: String) {
        self.findings.push(Issue::warning(self.path, message));
    }

    /// Sets `field` from the URL; when the config already has it, the config wins and a
    /// differing value is reported (without printing it: it may be a secret).
    fn set(&mut self, what: &str, field: &str, value: Value) {
        match self.input.get(field) {
            None => {
                self.input.insert(field.to_owned(), value);
            }
            Some(existing) if *existing == value => {}
            Some(_) => self.warn(format!(
                "{what} conflicts with the structured field \"{field}\"; the field wins and the URL value is ignored"
            )),
        }
    }

    fn number(&mut self, option: &str, text: &str, min: u64, max: u64) -> Option<u64> {
        match text.parse::<u64>() {
            Ok(n) if (min..=max).contains(&n) => Some(n),
            _ => {
                self.error(format!(
                    "option \"{option}\" needs a whole number from {min} to {max}"
                ));
                None
            }
        }
    }

    fn boolean(&mut self, option: &str, text: &str) -> Option<bool> {
        match text.to_ascii_lowercase().as_str() {
            "" | "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => {
                self.error(format!(
                    "option \"{option}\" needs 1/0, true/false, yes/no or on/off"
                ));
                None
            }
        }
    }

    fn ip(&mut self, option: &str, text: &str) -> Option<IpAddr> {
        match text.parse::<IpAddr>() {
            Ok(ip) => Some(ip),
            Err(_) => {
                self.error(format!("option \"{option}\" needs an IP address"));
                None
            }
        }
    }

    /// Maps the `key=value&flag` list for an input of `kind`.
    fn apply(&mut self, kind: &str, options: &str) {
        for part in options.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            let key = decode(key).to_ascii_lowercase();
            let value = decode(value);
            let what = format!("option \"{key}\"");
            match (kind, key.as_str()) {
                (_, "pnr") => {
                    if let Some(n) = self.number(&key, &value, 1, 65535) {
                        self.set(&what, "pnr", n.into());
                    }
                }
                (_, "timeout") => {
                    if let Some(n) = self.number(&key, &value, 1, u64::from(u32::MAX)) {
                        self.set(&what, "timeout_s", n.into());
                    }
                }
                ("http" | "hls" | "rtsp", "ua") => self.set(&what, "user_agent", value.into()),
                ("http" | "hls", "no_reload") => self.warn(
                    "option \"no_reload\" has no effect: gammity only restarts the inputs whose configuration changed"
                        .to_owned(),
                ),
                ("rtsp", "tcp" | "udp") => {
                    if value.is_empty() || self.boolean(&key, &value) == Some(true) {
                        self.set(&what, "transport", key.as_str().into());
                    }
                }
                ("rtsp", "transport") => match value.to_ascii_lowercase().as_str() {
                    t @ ("tcp" | "udp") => self.set(&what, "transport", t.into()),
                    _ => self.error("option \"transport\" must be tcp or udp".to_owned()),
                },
                ("rtsp", "tracks") => match value.to_ascii_lowercase().as_str() {
                    t @ ("all" | "video" | "audio") => self.set(&what, "tracks", t.into()),
                    _ => self.error("option \"tracks\" must be all, video or audio".to_owned()),
                },
                ("http" | "rtsp", "connect_timeout") => {
                    if let Some(n) = self.number(&key, &value, 1, u64::from(u32::MAX)) {
                        self.set(&what, "connect_timeout_s", n.into());
                    }
                }
                ("http" | "rtsp", "reconnect_delay") => {
                    if let Some(n) = self.number(&key, &value, 0, u64::from(u32::MAX)) {
                        self.set(&what, "reconnect_delay_s", n.into());
                    }
                }
                ("http" | "rtsp", "tls_verify") => {
                    if let Some(b) = self.boolean(&key, &value) {
                        self.set(&what, "tls_verify", b.into());
                    }
                }
                ("hls", "segment_timeout") => {
                    if let Some(n) = self.number(&key, &value, 1, u64::from(u32::MAX)) {
                        self.set(&what, "segment_timeout_s", n.into());
                    }
                }
                ("srt", "passphrase") => self.set(&what, "passphrase", value.into()),
                ("srt", "streamid") => self.set(&what, "streamid", value.into()),
                ("srt", "packetfilter") => self.set(&what, "packetfilter", value.into()),
                ("srt", "statsout") => {
                    if let Some(n) = self.number(&key, &value, 1, u64::from(u32::MAX)) {
                        self.set(&what, "statsout_s", n.into());
                    }
                }
                ("srt", "latency") => {
                    if let Some(n) = self.number(&key, &value, 0, u64::from(u32::MAX)) {
                        self.set(&what, "latency_ms", n.into());
                    }
                }
                ("srt", "pbkeylen") => {
                    if let Some(n) = self.number(&key, &value, 16, 32) {
                        self.set(&what, "pbkeylen", n.into());
                    }
                }
                ("srt", "connect_timeout") => {
                    if let Some(n) = self.number(&key, &value, 1, u64::from(u32::MAX)) {
                        self.set(&what, "connect_timeout_s", n.into());
                    }
                }
                ("srt", "mode") => match value.to_ascii_lowercase().as_str() {
                    mode @ ("caller" | "listener") => self.set(&what, "mode", mode.into()),
                    _ => self.error("option \"mode\" must be caller or listener".to_owned()),
                },
                ("srt" | "udp", "interface") => self.set(&what, "interface", value.into()),
                ("udp", "src") => {
                    if let Some(ip) = self.ip(&key, &value) {
                        self.set(&what, "source", ip.to_string().into());
                    }
                }
                ("udp", "renew") => {
                    if let Some(n) = self.number(&key, &value, 1, u64::from(u32::MAX)) {
                        self.set(&what, "igmp_renew_s", n.into());
                    }
                }
                ("udp", "socket_size") => {
                    // Astra counts bytes, gammity KiB.
                    if let Some(n) = self.number(&key, &value, 1, u64::from(u32::MAX) * 1024) {
                        let kb = n.div_ceil(1024).min(u64::from(u32::MAX));
                        self.set(&what, "socket_buffer_kb", kb.into());
                    }
                }
                ("udp", "rtp") => {
                    if value.eq_ignore_ascii_case("auto") {
                        self.set(&what, "rtp", "auto".into());
                    } else if let Some(b) = self.boolean(&key, &value) {
                        self.set(&what, "rtp", b.into());
                    }
                }
                _ => self.warn(format!(
                    "unknown option \"{key}\" for {kind} inputs; it is ignored"
                )),
            }
        }
    }

    /// `srt://host:port`. An empty host means listener mode.
    fn srt_address(&mut self, base: &str) {
        let Some(rest) = base.strip_prefix("srt://") else {
            self.error("an SRT input URL must start with srt://".to_owned());
            return;
        };
        let authority = rest.split('/').next().unwrap_or_default();
        let (host, port) = split_host_port(authority);
        match port.and_then(|p| p.parse::<u16>().ok()) {
            Some(port) => self.set("the URL port", "port", port.into()),
            None => self.error("the SRT URL needs a port: srt://host:port".to_owned()),
        }
        if !host.is_empty() {
            self.set("the URL host", "host", decode(host).into());
        }
    }

    /// Without a `mode` (field or `#mode=`), a URL with a host is a caller and one without
    /// a host listens.
    fn srt_default_mode(&mut self) {
        if !self.input.contains_key("mode") {
            let mode = if self.input.contains_key("host") {
                "caller"
            } else {
                "listener"
            };
            self.input
                .insert("mode".to_owned(), Value::String(mode.to_owned()));
        }
    }

    /// `udp://[interface@]address:port`, also `rtp://`. Returns whether the scheme was `rtp`.
    fn udp_address(&mut self, base: &str) -> bool {
        let (rest, rtp) = if let Some(rest) = base.strip_prefix("udp://") {
            (rest, false)
        } else if let Some(rest) = base.strip_prefix("rtp://") {
            (rest, true)
        } else {
            self.error("a UDP input URL must start with udp:// or rtp://".to_owned());
            return false;
        };
        let authority = rest.split('/').next().unwrap_or_default();
        let (interface, endpoint) = match authority.split_once('@') {
            Some((interface, endpoint)) => (Some(interface), endpoint),
            None => (None, authority),
        };
        let (host, port) = split_host_port(endpoint);
        match host.parse::<IpAddr>() {
            Ok(ip) => self.set("the URL address", "address", ip.to_string().into()),
            Err(_) => self.error(
                "the UDP URL needs an IP address (udp://[interface@]239.1.1.1:1234)".to_owned(),
            ),
        }
        if let Some(p) = port {
            match p.parse::<u16>() {
                Ok(port) => self.set("the URL port", "port", port.into()),
                Err(_) => {
                    self.error("the port of the UDP URL is not a valid port number".to_owned());
                }
            }
        }
        if let Some(interface) = interface.filter(|i| !i.is_empty()) {
            self.set("the URL interface", "interface", decode(interface).into());
        }
        rtp
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn run(input: Value) -> (Value, Findings) {
        let mut config = json!({ "version": 1, "streams": [ { "id": "s", "inputs": [input] } ] });
        let findings = expand(&mut config);
        (config["streams"][0]["inputs"][0].clone(), findings)
    }

    fn errors(findings: &Findings) -> Vec<&Issue> {
        findings.iter().filter(|i| i.is_error()).collect()
    }

    #[test]
    fn http_options_map_to_fields_and_the_fragment_is_removed() {
        let (input, findings) = run(json!({
            "type": "http", "id": "a",
            "url": "http://host/path?x=1#ua=VLC%2F3.0&timeout=10&connect_timeout=4&reconnect_delay=1&tls_verify=0&pnr=7"
        }));
        assert!(findings.is_empty(), "{findings:?}");
        assert_eq!(input["url"], "http://host/path?x=1");
        assert_eq!(input["user_agent"], "VLC/3.0");
        assert_eq!(input["timeout_s"], 10);
        assert_eq!(input["connect_timeout_s"], 4);
        assert_eq!(input["reconnect_delay_s"], 1);
        assert_eq!(input["tls_verify"], false);
        assert_eq!(input["pnr"], 7);
    }

    #[test]
    fn plain_ua_keeps_slashes_and_url_without_options_is_untouched() {
        let (input, _) = run(json!({ "type": "http", "id": "a", "url": "http://h/p#ua=VLC/3.0" }));
        assert_eq!(input["user_agent"], "VLC/3.0");
        let (input, findings) = run(json!({ "type": "http", "id": "a", "url": "http://h/p" }));
        assert!(findings.is_empty());
        assert_eq!(
            input,
            json!({ "type": "http", "id": "a", "url": "http://h/p" })
        );
    }

    #[test]
    fn no_reload_is_accepted_with_a_note_and_unknown_options_warn() {
        let (input, findings) = run(json!({
            "type": "http", "id": "a", "url": "http://h/p#no_reload&bogus=1&cc_limit=5"
        }));
        assert_eq!(input["url"], "http://h/p");
        assert_eq!(findings.len(), 3, "{findings:?}");
        assert!(findings.iter().all(|f| !f.is_error()));
        assert!(findings[0].message.contains("no_reload"));
        assert!(findings[1].message.contains("unknown option \"bogus\""));
        assert!(findings[2].message.contains("\"cc_limit\""));
        assert_eq!(findings[0].path, "streams[0].inputs[0].url");
    }

    #[test]
    fn structured_fields_win_with_a_warning_naming_the_path() {
        let (input, findings) = run(json!({
            "type": "http", "id": "a", "url": "http://h/p#ua=FromUrl&timeout=10",
            "user_agent": "FromField", "timeout_s": 10
        }));
        assert_eq!(input["user_agent"], "FromField");
        // Same value: nothing to say.
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].path, "streams[0].inputs[0].url");
        assert!(findings[0].message.contains("\"user_agent\""));
        assert!(!findings[0].message.contains("FromUrl"));
    }

    #[test]
    fn bad_values_are_errors() {
        let (_, findings) =
            run(json!({ "type": "http", "id": "a", "url": "http://h/p#timeout=soon" }));
        assert_eq!(errors(&findings).len(), 1);
        let (_, findings) =
            run(json!({ "type": "http", "id": "a", "url": "http://h/p#tls_verify=maybe" }));
        assert_eq!(errors(&findings).len(), 1);
    }

    #[test]
    fn hls_takes_ua_and_segment_timeout_but_not_http_only_options() {
        let (input, findings) = run(json!({
            "type": "hls", "id": "a", "url": "https://h/live.m3u8#ua=Player&segment_timeout=20&connect_timeout=3"
        }));
        assert_eq!(input["user_agent"], "Player");
        assert_eq!(input["segment_timeout_s"], 20);
        assert_eq!(findings.len(), 1);
        assert!(findings[0].message.contains("connect_timeout"));
    }

    #[test]
    fn rtsp_takes_ua_transport_and_tracks() {
        let (input, findings) = run(json!({
            "type": "rtsp", "id": "a",
            "url": "rtsp://user:pw@cam.example/stream1#ua=Cam%20Client&udp&tracks=video&timeout=7&connect_timeout=3&reconnect_delay=1"
        }));
        assert!(findings.is_empty(), "{findings:?}");
        assert_eq!(input["url"], "rtsp://user:pw@cam.example/stream1");
        assert_eq!(input["user_agent"], "Cam Client");
        assert_eq!(input["transport"], "udp");
        assert_eq!(input["tracks"], "video");
        assert_eq!(input["timeout_s"], 7);
        assert_eq!(input["connect_timeout_s"], 3);
        assert_eq!(input["reconnect_delay_s"], 1);

        let (input, findings) =
            run(json!({ "type": "rtsp", "id": "a", "url": "rtsp://cam.example/s#tcp" }));
        assert!(findings.is_empty(), "{findings:?}");
        assert_eq!(input["transport"], "tcp");

        let (_, findings) =
            run(json!({ "type": "rtsp", "id": "a", "url": "rtsp://cam.example/s#tracks=both" }));
        assert_eq!(errors(&findings).len(), 1);
        let (_, findings) = run(
            json!({ "type": "rtsp", "id": "a", "url": "rtsp://cam.example/s#segment_timeout=3" }),
        );
        assert!(
            findings[0].message.contains("unknown option"),
            "{findings:?}"
        );
    }

    #[test]
    fn srt_caller_url() {
        let (input, findings) = run(json!({
            "type": "srt", "id": "a",
            "url": "srt://203.0.113.5:9000#passphrase=0123456789abc&latency=200&streamid=live%2Fa&pbkeylen=32&connect_timeout=3&timeout=8&packetfilter=fec,cols:10,rows:5&statsout=10"
        }));
        assert!(findings.is_empty(), "{findings:?}");
        assert!(input.get("url").is_none());
        assert_eq!(input["mode"], "caller");
        assert_eq!(input["host"], "203.0.113.5");
        assert_eq!(input["port"], 9000);
        assert_eq!(input["passphrase"], "0123456789abc");
        assert_eq!(input["latency_ms"], 200);
        assert_eq!(input["streamid"], "live/a");
        assert_eq!(input["pbkeylen"], 32);
        assert_eq!(input["connect_timeout_s"], 3);
        assert_eq!(input["timeout_s"], 8);
        assert_eq!(input["packetfilter"], "fec,cols:10,rows:5");
        assert_eq!(input["statsout_s"], 10);
    }

    #[test]
    fn srt_listener_by_empty_host_or_mode_option() {
        let (input, _) = run(json!({ "type": "srt", "id": "a", "url": "srt://:9000" }));
        assert_eq!(input["mode"], "listener");
        assert!(input.get("host").is_none());
        let (input, _) =
            run(json!({ "type": "srt", "id": "a", "url": "srt://0.0.0.0:9000#mode=listener" }));
        assert_eq!(input["mode"], "listener");
        assert_eq!(input["host"], "0.0.0.0");
        let (input, _) =
            run(json!({ "type": "srt", "id": "a", "url": "srt://[2001:db8::1]:9000" }));
        assert_eq!(input["host"], "2001:db8::1");
        assert_eq!(input["mode"], "caller");
    }

    #[test]
    fn srt_conflicts_keep_the_field_and_never_print_the_passphrase() {
        let (input, findings) = run(json!({
            "type": "srt", "id": "a", "url": "srt://h:9000#passphrase=supersecretvalue&latency=300",
            "passphrase": "otherpassphrase1", "latency_ms": 100, "mode": "caller", "host": "h"
        }));
        assert_eq!(input["passphrase"], "otherpassphrase1");
        assert_eq!(input["latency_ms"], 100);
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(findings.iter().all(|f| !f.message.contains("supersecret")));
        assert!(
            findings
                .iter()
                .any(|f| f.message.contains("\"passphrase\""))
        );
    }

    #[test]
    fn srt_errors() {
        let (_, findings) = run(json!({ "type": "srt", "id": "a", "url": "srt://host" }));
        assert_eq!(errors(&findings).len(), 1);
        let (_, findings) = run(json!({ "type": "srt", "id": "a", "url": "udp://host:1" }));
        assert!(!errors(&findings).is_empty());
        let (_, findings) = run(json!({ "type": "srt", "id": "a", "url": "srt://h:1#mode=both" }));
        assert_eq!(errors(&findings).len(), 1);
    }

    #[test]
    fn udp_url_with_interface_and_options() {
        let (input, findings) = run(json!({
            "type": "udp", "id": "a",
            "url": "udp://eth0@239.1.1.1:1234#src=10.0.0.1&renew=60&socket_size=2097152&rtp=0&timeout=3"
        }));
        assert!(findings.is_empty(), "{findings:?}");
        assert!(input.get("url").is_none());
        assert_eq!(input["interface"], "eth0");
        assert_eq!(input["address"], "239.1.1.1");
        assert_eq!(input["port"], 1234);
        assert_eq!(input["source"], "10.0.0.1");
        assert_eq!(input["igmp_renew_s"], 60);
        assert_eq!(input["socket_buffer_kb"], 2048);
        assert_eq!(input["rtp"], false);
        assert_eq!(input["timeout_s"], 3);
    }

    #[test]
    fn udp_url_variants() {
        let (input, _) = run(json!({ "type": "udp", "id": "a", "url": "udp://239.1.1.1" }));
        assert_eq!(input["address"], "239.1.1.1");
        assert!(input.get("port").is_none());
        let (input, _) = run(
            json!({ "type": "udp", "id": "a", "url": "rtp://192.168.1.5@[ff02::1]:5004#rtp=auto" }),
        );
        assert_eq!(input["interface"], "192.168.1.5");
        assert_eq!(input["address"], "ff02::1");
        assert_eq!(input["rtp"], "auto");
        let (input, _) = run(json!({ "type": "udp", "id": "a", "url": "rtp://239.1.1.1:5004" }));
        assert_eq!(input["rtp"], true);
        // Odd socket sizes round up to whole KiB.
        let (input, _) =
            run(json!({ "type": "udp", "id": "a", "url": "udp://239.1.1.1:1#socket_size=1500" }));
        assert_eq!(input["socket_buffer_kb"], 2);
    }

    #[test]
    fn udp_conflicts_and_errors() {
        let (input, findings) = run(json!({
            "type": "udp", "id": "a", "url": "udp://239.1.1.1:1234#src=10.0.0.1",
            "address": "239.2.2.2", "port": 1234, "source": "10.0.0.9"
        }));
        assert_eq!(input["address"], "239.2.2.2");
        assert_eq!(input["source"], "10.0.0.9");
        assert_eq!(findings.len(), 2, "{findings:?}");
        let (_, findings) =
            run(json!({ "type": "udp", "id": "a", "url": "udp://example.com:1234" }));
        assert_eq!(errors(&findings).len(), 1);
        let (_, findings) =
            run(json!({ "type": "udp", "id": "a", "url": "udp://239.1.1.1:1234#src=nope" }));
        assert_eq!(errors(&findings).len(), 1);
    }

    #[test]
    fn other_input_types_and_inputs_without_url_are_left_alone() {
        let file = json!({ "type": "file", "id": "a", "path": "/x.ts" });
        let (input, findings) = run(file.clone());
        assert_eq!(input, file);
        assert!(findings.is_empty());
        let udp = json!({ "type": "udp", "id": "a", "address": "239.1.1.1" });
        assert_eq!(run(udp.clone()).0, udp);
    }

    #[test]
    fn paths_follow_stream_and_input_index() {
        let mut config = json!({ "streams": [
            { "id": "a", "inputs": [ { "type": "file", "id": "x", "path": "p" } ] },
            { "id": "b", "inputs": [
                { "type": "file", "id": "y", "path": "p" },
                { "type": "http", "id": "z", "url": "http://h/#bogus" }
            ] }
        ] });
        let findings = expand(&mut config);
        assert_eq!(findings[0].path, "streams[1].inputs[1].url");
    }
}
