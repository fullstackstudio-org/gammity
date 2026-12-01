//! Validation of DRM (AD-67): `drm.providers`, the `drm` of HLS and DASH outputs, the
//! ClearKey licence endpoint and the unprotected outputs of a protected stream.

use std::collections::HashMap;

use super::{Validator, unknown_reference};
use crate::model::{Config, DrmProvider, DrmSystem, HlsContainer, Output, OutputDrm, Stream};
use crate::secret::SecretKind;

/// Parses a key id or key: 32 hex digits, dashes (a UUID) ignored.
pub(crate) fn parse_hex16(text: &str) -> Option<[u8; 16]> {
    let digits: Vec<u8> = text.bytes().filter(|b| *b != b'-').collect();
    if digits.len() != 32 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, pair) in digits.chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// Whether `text` is base64 (standard or URL-safe, padding optional) of at least one byte.
fn is_base64(text: &str) -> bool {
    let body = text.trim_end_matches('=');
    !body.is_empty()
        && body.len() % 4 != 1
        && text.len() - body.len() <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'))
}

impl Validator {
    /// `drm.providers` and `settings.clearkey_licence`.
    pub(super) fn drm(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, provider) in c.drm.providers.iter().enumerate() {
            let base = format!("drm.providers[{i}]");
            let id = provider.id();
            if id.is_empty() {
                self.error(&format!("{base}.id"), "must not be empty");
            } else if let Some(first) = seen.insert(id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("provider id {id:?} also appears in drm.providers[{first}]"),
                );
            }
            match provider {
                DrmProvider::Static(p) => {
                    if p.keys.is_empty() {
                        self.error(&format!("{base}.keys"), "needs at least one key");
                    }
                    let mut kids: HashMap<[u8; 16], usize> = HashMap::new();
                    for (k, key) in p.keys.iter().enumerate() {
                        let kbase = format!("{base}.keys[{k}]");
                        match parse_hex16(&key.key_id) {
                            None => self.error(
                                &format!("{kbase}.key_id"),
                                "must be 32 hex digits or a UUID",
                            ),
                            Some(kid) => {
                                if let Some(first) = kids.insert(kid, k) {
                                    self.error(
                                        &format!("{kbase}.key_id"),
                                        format!("the same key id as {base}.keys[{first}]"),
                                    );
                                }
                            }
                        }
                        self.secret(&format!("{kbase}.key"), &key.key);
                        if key.key.kind() == SecretKind::Literal
                            && parse_hex16(key.key.raw()).is_none()
                        {
                            self.error(
                                &format!("{kbase}.key"),
                                "must be 32 hex digits (an AES-128 key)",
                            );
                        }
                    }
                    for (system, data) in [
                        ("widevine", &p.pssh.widevine),
                        ("playready", &p.pssh.playready),
                    ] {
                        if data.as_deref().is_some_and(|d| !is_base64(d)) {
                            self.error(&format!("{base}.pssh.{system}"), "must be base64");
                        }
                    }
                }
            }
        }
        if let Some(ck) = &c.settings.clearkey_licence {
            let open = ck.allow.iter().any(|n| {
                let ip = n.addr();
                !ip.is_loopback() || (n.prefix() == 0)
            });
            if c.http.trusted_proxies.is_empty() {
                self.warn(
                    "settings.clearkey_licence",
                    "http.trusted_proxies is empty: behind a reverse proxy on this host every \
                     client arrives from loopback and gets content keys; list the proxy in \
                     http.trusted_proxies (or keep the play listener off loopback proxies)",
                );
            }
            if open {
                self.warn(
                    "settings.clearkey_licence.allow",
                    "clients beyond loopback get content keys in the clear: use this for \
                     tests only",
                );
            }
        }
    }

    /// The `drm` of an HLS or DASH output at `base` (the output's path).
    pub(super) fn output_drm(&mut self, c: &Config, base: &str, output: &Output) {
        let (drm, hls) = match output {
            Output::Hls(o) => (o.drm.as_ref(), Some(o)),
            Output::Dash(o) => (o.drm.as_ref(), None),
            _ => return,
        };
        let Some(drm) = drm else {
            return;
        };
        let path = format!("{base}.drm");
        if let Some(o) = hls {
            if o.container != HlsContainer::Fmp4 {
                self.error(
                    &path,
                    "needs container \"fmp4\": common encryption is for CMAF segments",
                );
            }
            if o.encryption.is_some() {
                self.error(
                    &path,
                    "cannot be combined with encryption (AES-128); remove one of them",
                );
            }
        }
        self.drm_systems(c, &path, drm);
    }

    fn drm_systems(&mut self, c: &Config, path: &str, drm: &OutputDrm) {
        let Some(provider) = c.drm.providers.iter().find(|p| p.id() == drm.provider) else {
            let ids: Vec<&str> = c.drm.providers.iter().map(DrmProvider::id).collect();
            self.error(
                &format!("{path}.provider"),
                unknown_reference(&drm.provider, "a key provider", "drm.providers", &ids),
            );
            return;
        };
        let DrmProvider::Static(p) = provider;
        if drm.systems.is_empty() {
            self.error(&format!("{path}.systems"), "needs at least one DRM system");
        }
        for (i, system) in drm.systems.iter().enumerate() {
            let spath = format!("{path}.systems[{i}]");
            if drm.systems[..i].contains(system) {
                self.error(&spath, format!("{} is listed twice", system.as_str()));
                continue;
            }
            match system {
                DrmSystem::Clearkey => {
                    if c.settings.clearkey_licence.is_none() {
                        self.warn(
                            &spath,
                            "settings.clearkey_licence is off: players get the key from \
                             elsewhere (their own configuration)",
                        );
                    }
                }
                DrmSystem::Widevine | DrmSystem::Playready => {
                    let data = if *system == DrmSystem::Widevine {
                        &p.pssh.widevine
                    } else {
                        &p.pssh.playready
                    };
                    if data.is_none() {
                        self.error(
                            &spath,
                            format!(
                                "the key provider {:?} has no {} pssh data (pssh.{})",
                                p.id,
                                system.as_str(),
                                system.as_str()
                            ),
                        );
                    }
                }
                DrmSystem::Fairplay => self.error(
                    &spath,
                    "fairplay needs a key provider that returns skd:// key URIs; the static \
                     provider cannot",
                ),
            }
        }
        if drm.rotate_s > 0 && p.keys.len() < 2 {
            self.warn(
                &format!("{path}.rotate_s"),
                format!(
                    "the key provider {:?} has one key: there is nothing to rotate",
                    p.id
                ),
            );
        }
    }

    /// AD-67: an output of a protected stream without `drm` is a way around the protection.
    pub(super) fn drm_siblings(&mut self, base: &str, s: &Stream) {
        let protected = |o: &Output| match o {
            Output::Hls(h) => h.drm.is_some(),
            Output::Dash(d) => d.drm.is_some(),
            _ => false,
        };
        if !s.outputs.iter().any(|o| o.enabled() && protected(o)) {
            return;
        }
        for (i, o) in s.outputs.iter().enumerate() {
            if o.enabled() && !protected(o) {
                self.warn(
                    &format!("{base}.outputs[{i}]"),
                    format!(
                        "this {} output carries the stream without DRM while another output \
                         of the stream has drm: it is a way around the protection",
                        o.kind()
                    ),
                );
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_value)]
mod tests {
    use crate::model::Config;
    use crate::validate::{Severity, validate};

    fn issues(json: serde_json::Value) -> Vec<(String, Severity, String)> {
        let c: Config = serde_json::from_value(json).unwrap();
        validate(&c)
            .into_iter()
            .map(|i| (i.path, i.severity, i.message))
            .collect()
    }

    fn base(outputs: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "drm": { "providers": [{
                "id": "test",
                "type": "static",
                "keys": [{ "key_id": "0123456789abcdef0123456789abcdef",
                           "key": "00112233445566778899aabbccddeeff" }],
                "pssh": { "widevine": "CAESEAEjRWeJq83vASNFZ4mrze8=" }
            }]},
            "settings": { "clearkey_licence": {} },
            "http": { "trusted_proxies": ["10.0.0.1"] },
            "streams": [{
                "id": "s1",
                "inputs": [{ "type": "udp", "id": "in", "address": "239.1.1.1", "port": 1234 }],
                "outputs": outputs
            }]
        })
    }

    fn errors(list: &[(String, Severity, String)]) -> Vec<&str> {
        list.iter()
            .filter(|(_, s, _)| *s == Severity::Error)
            .map(|(p, _, _)| p.as_str())
            .collect()
    }

    #[test]
    fn a_valid_drm_output_has_no_issues() {
        let list = issues(base(serde_json::json!([
            { "type": "dash", "id": "d", "drm": { "provider": "test",
              "systems": ["clearkey", "widevine"] } },
            { "type": "hls", "id": "h", "container": "fmp4",
              "drm": { "provider": "test", "scheme": "cbcs" } }
        ])));
        let drm: Vec<_> = list
            .iter()
            .filter(|(p, _, _)| {
                p.starts_with("streams") || p.starts_with("drm") || p.starts_with("settings")
            })
            .collect();
        assert!(drm.is_empty(), "{list:?}");
    }

    #[test]
    fn drm_mistakes_are_errors() {
        let mut cfg = base(serde_json::json!([
            { "type": "hls", "id": "ts", "drm": { "provider": "test" } },
            { "type": "hls", "id": "both", "container": "fmp4",
              "encryption": { "method": "aes-128" }, "drm": { "provider": "test" } },
            { "type": "dash", "id": "nope", "drm": { "provider": "missing" } },
            { "type": "dash", "id": "sys", "drm": { "provider": "test",
              "systems": ["playready", "fairplay", "clearkey", "clearkey"] } }
        ]));
        cfg["drm"]["providers"][0]["keys"]
            .as_array_mut()
            .unwrap()
            .push(
                serde_json::json!({ "key_id": "01234567-89ab-cdef-0123-456789abcdef",
                                      "key": "short" }),
            );
        cfg["drm"]["providers"][0]["pssh"]["playready"] = "not base64!".into();
        let list = issues(cfg);
        let e = errors(&list);
        for path in [
            "streams[0].outputs[0].drm",
            "streams[0].outputs[1].drm",
            "streams[0].outputs[2].drm.provider",
            "streams[0].outputs[3].drm.systems[1]",
            "streams[0].outputs[3].drm.systems[3]",
            "drm.providers[0].keys[1].key_id",
            "drm.providers[0].keys[1].key",
            "drm.providers[0].pssh.playready",
        ] {
            assert!(e.contains(&path), "{path} missing in {list:?}");
        }
        // PlayReady data is there (if broken): no "no pssh data" error for systems[0].
        assert!(
            !e.contains(&"streams[0].outputs[3].drm.systems[0]"),
            "{list:?}"
        );
    }

    #[test]
    fn unprotected_siblings_and_useless_rotation_are_warnings() {
        let mut cfg = base(serde_json::json!([
            { "type": "dash", "id": "d", "drm": { "provider": "test", "rotate_s": 60 } },
            { "type": "http_ts", "id": "ts" },
            { "type": "hls", "id": "off", "enabled": false }
        ]));
        cfg["settings"] = serde_json::json!({});
        cfg["http"] = serde_json::json!({});
        let list = issues(cfg);
        assert!(errors(&list).is_empty(), "{list:?}");
        let warned: Vec<&str> = list.iter().map(|(p, _, _)| p.as_str()).collect();
        assert!(warned.contains(&"streams[0].outputs[1]"), "{list:?}");
        assert!(
            !warned.contains(&"streams[0].outputs[2]"),
            "disabled: {list:?}"
        );
        assert!(
            warned.contains(&"streams[0].outputs[0].drm.rotate_s"),
            "{list:?}"
        );
        assert!(
            warned.contains(&"streams[0].outputs[0].drm.systems[0]"),
            "{list:?}"
        );
    }

    #[test]
    fn clearkey_without_trusted_proxies_is_a_warning() {
        let mut cfg = base(serde_json::json!([
            { "type": "dash", "id": "d", "drm": { "provider": "test" } }
        ]));
        cfg["http"] = serde_json::json!({});
        let list = issues(cfg);
        assert!(
            list.iter().any(|(p, s, m)| p == "settings.clearkey_licence"
                && *s == Severity::Warning
                && m.contains("trusted_proxies")),
            "{list:?}"
        );
    }
}
