//! Validation of DRM (AD-67): `drm.providers`, the `drm` of HLS and DASH outputs, the
//! ClearKey licence endpoint and the unprotected outputs of a protected stream.

use std::collections::HashMap;

use super::{Validator, is_http_url, unknown_reference};
use crate::model::{
    Config, CpixDrmProvider, CpixPreset, DrmProvider, DrmScheme, DrmSystem, HlsContainer, KeyFetch,
    Output, OutputDrm, PlayreadyDrmProvider, StaticDrmProvider, Stream, WidevineDrmProvider,
};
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

/// The number of bytes that base64 `text` decodes to (standard or URL-safe, padding
/// optional), if it is base64.
fn base64_len(text: &str) -> Option<usize> {
    if !is_base64(text) {
        return None;
    }
    let body = text.trim_end_matches('=').len();
    Some(body * 3 / 4)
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
                DrmProvider::Static(p) => self.static_provider(&base, p),
                DrmProvider::Cpix(p) => self.cpix_provider(&base, p),
                DrmProvider::Widevine(p) => self.widevine_provider(&base, p),
                DrmProvider::Playready(p) => self.playready_provider(&base, p),
            }
        }
        self.content_id_clashes(c);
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

    fn static_provider(&mut self, base: &str, p: &StaticDrmProvider) {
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
            if key.key.kind() == SecretKind::Literal && parse_hex16(key.key.raw()).is_none() {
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

    /// A key server address: `https://` only (keys never travel in the clear).
    fn key_server_url(&mut self, path: &str, url: &str) {
        if !url.starts_with("https://") || !is_http_url(url) {
            self.error(
                path,
                "must be an https:// address: content keys never travel unencrypted",
            );
        } else if url
            .split_once("://")
            .is_some_and(|(_, r)| r.split(['/', '?', '#']).next().unwrap_or("").contains('@'))
        {
            self.error(
                path,
                "must not carry credentials: use token, username/password or headers",
            );
        }
    }

    fn content_id(&mut self, path: &str, template: &str) {
        let rest = template.replace("{stream}", "").replace("{output}", "");
        if template.trim().is_empty() {
            self.error(path, "must not be empty");
        } else if rest.contains(['{', '}']) {
            self.error(path, "knows only the placeholders {stream} and {output}");
        } else if !template.contains("{stream}") {
            self.warn(
                path,
                "has no {stream}: every stream that uses this provider asks for the same keys \
                 unless the content ids differ otherwise",
            );
        }
    }

    /// Two outputs of different streams whose content ids (at one key provider) are the
    /// same would get the same keys: an error (one licence would open both streams).
    fn content_id_clashes(&mut self, c: &Config) {
        let mut seen: HashMap<(&str, String), (usize, String)> = HashMap::new();
        for (si, stream) in c.streams.iter().enumerate() {
            for (oi, output) in stream.outputs.iter().enumerate() {
                let drm = match output {
                    Output::Hls(o) => o.drm.as_ref(),
                    Output::Dash(o) => o.drm.as_ref(),
                    _ => None,
                };
                let Some(drm) = drm else {
                    continue;
                };
                let template = match c.drm.providers.iter().find(|p| p.id() == drm.provider) {
                    Some(DrmProvider::Cpix(p)) => &p.content_id,
                    Some(DrmProvider::Widevine(p)) => &p.content_id,
                    Some(DrmProvider::Playready(p)) => &p.content_id,
                    _ => continue,
                };
                let resolved = template
                    .replace("{stream}", &stream.id)
                    .replace("{output}", output.id());
                let path = format!("streams[{si}].outputs[{oi}].drm");
                match seen.get(&(drm.provider.as_str(), resolved.clone())) {
                    Some((other, other_path)) if *other != si => {
                        let msg = format!(
                            "the content id {resolved:?} at the key provider {:?} is also the one \
                             of {other_path} (another stream): both streams would get the same \
                             keys; put {{stream}} in the provider's content_id",
                            drm.provider
                        );
                        self.error(&path, msg);
                    }
                    Some(_) => {}
                    None => {
                        seen.insert((drm.provider.as_str(), resolved), (si, path));
                    }
                }
            }
        }
    }

    /// `encryption.keyserver` of an AES-128 HLS output (task 16.4).
    pub(super) fn hls_key_server(
        &mut self,
        base: &str,
        ks: &crate::model::HlsKeyServer,
        rotate_s: u32,
    ) {
        let known = |t: &str| {
            !t.replace("{stream}", "")
                .replace("{output}", "")
                .replace("{period}", "")
                .contains(['{', '}'])
        };
        self.key_server_url(&format!("{base}.url"), &ks.url);
        if !known(&ks.url) {
            self.error(
                &format!("{base}.url"),
                "knows only the placeholders {stream}, {output} and {period}",
            );
        }
        let publish = format!("{base}.publish");
        if !is_http_url(&ks.publish) {
            self.error(
                &publish,
                "must be an http(s):// address that players can reach",
            );
        } else if !known(&ks.publish) {
            self.error(
                &publish,
                "knows only the placeholders {stream}, {output} and {period}",
            );
        } else if ks.publish.len() > 900
            || !ks
                .publish
                .bytes()
                .all(|b| (0x20..0x7f).contains(&b) && b != b'"')
        {
            self.error(
                &publish,
                "must be printable ASCII without quotes (it goes into the playlists)",
            );
        } else if ks.publish.starts_with("http://") {
            self.warn(&publish, "players fetch the key unencrypted: use https://");
        }
        if rotate_s > 0 {
            for (field, value) in [("url", &ks.url), ("publish", &ks.publish)] {
                if !value.contains("{period}") {
                    self.error(
                        &format!("{base}.{field}"),
                        "needs {period} with rotate_s: every key period has its own key",
                    );
                }
            }
        }
        if let Some(t) = &ks.token {
            self.secret(&format!("{base}.token"), t);
        }
        for (name, value) in &ks.headers {
            let path = format!("{base}.headers.{name}");
            if !super::push::is_header_name(name) {
                self.error(&path, "is not a valid header name");
            }
            self.secret(&path, value);
        }
        if ks.tls.cert.is_some() != ks.tls.key.is_some() {
            self.error(
                &format!("{base}.tls"),
                "a client certificate needs both cert and key",
            );
        }
        self.key_fetch(base, &ks.fetch);
    }

    fn key_fetch(&mut self, base: &str, f: &KeyFetch) {
        if f.timeout_s == 0 || f.timeout_s > 120 {
            self.error(&format!("{base}.timeout_s"), "must be 1 to 120 seconds");
        }
        if f.retries > 10 {
            self.error(&format!("{base}.retries"), "must be at most 10");
        }
    }

    fn cpix_provider(&mut self, base: &str, p: &CpixDrmProvider) {
        match (&p.url, p.preset.default_url()) {
            (Some(url), _) => self.key_server_url(&format!("{base}.url"), url),
            (None, Some(_)) => {}
            (None, None) => self.error(
                &format!("{base}.url"),
                format!(
                    "the {} preset needs the address of the key server",
                    p.preset.as_str()
                ),
            ),
        }
        self.content_id(&format!("{base}.content_id"), &p.content_id);
        if p.preset == CpixPreset::Buydrm && p.token.is_none() {
            self.error(
                &format!("{base}.token"),
                "BuyDRM KeyOS needs the authentication token (a JSON web token from the KeyOS \
                 portal); see docs/drm.md",
            );
        }
        if let Some(t) = &p.token {
            self.secret(&format!("{base}.token"), t);
        }
        match (&p.username, &p.password) {
            (Some(_), None) => self.error(&format!("{base}.password"), "needed with username"),
            (None, Some(_)) => self.error(&format!("{base}.username"), "needed with password"),
            (Some(_), Some(pw)) => {
                self.secret(&format!("{base}.password"), pw);
                if p.token.is_some() && p.preset != CpixPreset::Buydrm {
                    self.error(
                        &format!("{base}.token"),
                        "token (bearer) and username/password both set the Authorization \
                         header: keep one",
                    );
                }
            }
            (None, None) => {}
        }
        for (name, value) in &p.headers {
            let path = format!("{base}.headers.{name}");
            if !super::push::is_header_name(name) {
                self.error(&path, "is not a valid header name");
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host" | "content-length" | "content-type" | "transfer-encoding" | "connection"
            ) {
                self.error(&path, "is set by gammity itself and cannot be configured");
            }
            self.secret(&path, value);
        }
        if p.tls.cert.is_some() != p.tls.key.is_some() {
            self.error(
                &format!("{base}.tls"),
                "a client certificate needs both cert and key",
            );
        }
        self.key_fetch(base, &p.fetch);
    }

    fn widevine_provider(&mut self, base: &str, p: &WidevineDrmProvider) {
        self.key_server_url(&format!("{base}.url"), &p.url);
        if p.signer.trim().is_empty() {
            self.error(&format!("{base}.signer"), "must not be empty");
        }
        self.secret(&format!("{base}.signing_key"), &p.signing_key);
        if p.signing_key.kind() == SecretKind::Literal {
            let digits = p.signing_key.raw().len();
            if !(digits == 32 || digits == 64)
                || !p.signing_key.raw().bytes().all(|b| b.is_ascii_hexdigit())
            {
                self.error(
                    &format!("{base}.signing_key"),
                    "must be 32 or 64 hex digits (an AES-128 or AES-256 key)",
                );
            }
        }
        self.secret(&format!("{base}.signing_iv"), &p.signing_iv);
        if p.signing_iv.kind() == SecretKind::Literal && parse_hex16(p.signing_iv.raw()).is_none() {
            self.error(&format!("{base}.signing_iv"), "must be 32 hex digits");
        }
        self.content_id(&format!("{base}.content_id"), &p.content_id);
        if !matches!(
            p.track_type.as_str(),
            "SD" | "HD" | "UHD1" | "UHD2" | "AUDIO"
        ) {
            self.error(
                &format!("{base}.track_type"),
                "must be SD, HD, UHD1, UHD2 or AUDIO",
            );
        }
        self.key_fetch(base, &p.fetch);
    }

    fn playready_provider(&mut self, base: &str, p: &PlayreadyDrmProvider) {
        self.secret(&format!("{base}.key_seed"), &p.key_seed);
        if p.key_seed.kind() == SecretKind::Literal {
            let ok = is_base64(p.key_seed.raw())
                && base64_len(p.key_seed.raw()).is_some_and(|n| n >= 30);
            if !ok {
                self.error(
                    &format!("{base}.key_seed"),
                    "must be base64 of at least 30 bytes",
                );
            }
        }
        if !is_http_url(&p.la_url) {
            self.error(&format!("{base}.la_url"), "must be an http(s):// address");
        }
        self.content_id(&format!("{base}.content_id"), &p.content_id);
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
        if drm.systems.is_empty() {
            self.error(&format!("{path}.systems"), "needs at least one DRM system");
        }
        for (i, system) in drm.systems.iter().enumerate() {
            let spath = format!("{path}.systems[{i}]");
            if drm.systems[..i].contains(system) {
                self.error(&spath, format!("{} is listed twice", system.as_str()));
                continue;
            }
            if !provider.systems().contains(system) {
                let why = match (system, provider) {
                    (DrmSystem::Fairplay, DrmProvider::Static(_)) => {
                        "fairplay needs a key provider that returns skd:// key URIs (cpix); \
                         the static provider cannot"
                            .to_owned()
                    }
                    (DrmSystem::Clearkey, _) => format!(
                        "clearkey would hand the keys of the {} provider {:?} to players \
                         without the DRM service: only static keys may be used with ClearKey",
                        provider.type_name(),
                        provider.id()
                    ),
                    _ => format!(
                        "the {} key provider {:?} cannot signal {}",
                        provider.type_name(),
                        provider.id(),
                        system.as_str()
                    ),
                };
                self.error(&spath, why);
                continue;
            }
            match (system, provider) {
                (DrmSystem::Clearkey, _) => {
                    if c.settings.clearkey_licence.is_none() {
                        self.warn(
                            &spath,
                            "settings.clearkey_licence is off: players get the key from \
                             elsewhere (their own configuration)",
                        );
                    }
                }
                (DrmSystem::Widevine | DrmSystem::Playready, DrmProvider::Static(p)) => {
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
                (DrmSystem::Fairplay, _) if drm.scheme != DrmScheme::Cbcs => {
                    self.error(
                        &spath,
                        "fairplay needs scheme \"cbcs\" (FairPlay players decrypt \
                         AES-CBC only)",
                    );
                }
                _ => {}
            }
        }
        if let DrmProvider::Static(p) = provider
            && drm.rotate_s > 0
            && p.keys.len() < 2
        {
            self.warn(
                &format!("{path}.rotate_s"),
                format!(
                    "the key provider {:?} has one key: there is nothing to rotate",
                    p.id
                ),
            );
        }
        if !matches!(provider, DrmProvider::Static(_)) && drm.rotate_s > 0 && drm.rotate_s < 10 {
            self.warn(
                &format!("{path}.rotate_s"),
                "asks the key provider for a new key every few seconds: most DRM services \
                 expect key periods of minutes or hours",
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
        // AD-68: the clear forms of the archive (TS catch-up, timeshift, exports) are refused
        // for such a stream; say so, unless it chose either way.
        if let Some(dvr) = &s.dvr
            && dvr.serves()
            && dvr.encryption.is_none()
            && !dvr.allow_clear
        {
            self.warn(
                &format!("{base}.dvr"),
                "an output of this stream encrypts with drm, so the clear forms of its archive \
                 (HLS with TS segments, timeshift and clip TS, the MP4 export) answer 403 \
                 drm_protected; DASH and HLS-fMP4 catch-up are encrypted like the outputs. Set \
                 dvr.encryption for AES-128 TS catch-up, or dvr.allow_clear to serve them clear"
                    .to_owned(),
            );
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
    fn an_archive_of_a_protected_stream_without_a_choice_is_a_warning() {
        let outputs = serde_json::json!([
            { "type": "dash", "id": "d", "drm": { "provider": "test" } }
        ]);
        let warned = |dvr: serde_json::Value| {
            let mut cfg = base(outputs.clone());
            cfg["streams"][0]["dvr"] = dvr;
            issues(cfg).iter().any(|(p, s, m)| {
                p == "streams[0].dvr" && *s == Severity::Warning && m.contains("drm_protected")
            })
        };
        assert!(warned(serde_json::json!({ "retention_h": 1 })));
        assert!(!warned(
            serde_json::json!({ "retention_h": 1, "allow_clear": true })
        ));
        assert!(!warned(serde_json::json!({ "retention_h": 1,
            "encryption": { "method": "aes-128" } })));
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

    fn providers(list: serde_json::Value, outputs: serde_json::Value) -> serde_json::Value {
        let mut cfg = base(outputs);
        cfg["drm"]["providers"] = list;
        cfg
    }

    #[test]
    fn a_buydrm_provider_with_fairplay_has_no_issues() {
        let list = issues(providers(
            serde_json::json!([
                { "id": "buydrm", "type": "cpix", "preset": "buydrm",
                  "token": "eyJhbGciOi.payload.sig", "max_stale_s": 300 },
                { "id": "speke", "type": "cpix", "url": "https://kms.example/speke/v2",
                  "headers": { "X-Api-Key": "k" },
                  "tls": { "cert": "/etc/gammity/c.pem", "key": "/etc/gammity/c.key" } },
                { "id": "wv", "type": "widevine",
                  "url": "https://license.uat.widevine.com/cenc/getcontentkey/widevine_test",
                  "signer": "widevine_test",
                  "signing_key": "1ae8ccd0e7985cc0b6203a55855a1034afc252980e970ca90e5202689f947ab9",
                  "signing_iv": "d58ce954203b7c9a9a9d467f59839249" },
                { "id": "pr", "type": "playready",
                  "key_seed": "XVBovsmzhP9gRIZxWfFta3VVRPzVEWmJsazEJ46I",
                  "la_url": "https://pr.example/rightsmanager.asmx" }
            ]),
            serde_json::json!([
                { "type": "hls", "id": "h", "container": "fmp4",
                  "drm": { "provider": "buydrm", "scheme": "cbcs",
                           "systems": ["fairplay", "widevine", "playready"], "rotate_s": 3600 } },
                { "type": "dash", "id": "d1", "path": "/dash/d1", "drm": { "provider": "wv", "systems": ["widevine"] } },
                { "type": "dash", "id": "d2", "path": "/dash/d2", "drm": { "provider": "pr", "systems": ["playready"] } },
                { "type": "dash", "id": "d3", "path": "/dash/d3", "drm": { "provider": "speke", "systems": ["widevine"] } }
            ]),
        ));
        let relevant: Vec<_> = list
            .iter()
            .filter(|(p, _, _)| p.starts_with("streams") || p.starts_with("drm"))
            .collect();
        assert!(relevant.is_empty(), "{list:?}");
    }

    #[test]
    fn key_provider_mistakes_are_errors() {
        let list = issues(providers(
            serde_json::json!([
                { "id": "b", "type": "cpix", "preset": "buydrm" },
                { "id": "s", "type": "cpix", "url": "http://kms.example/x", "username": "u",
                  "content_id": "{stream}-{nope}", "tls": { "cert": "/c.pem" },
                  "headers": { "Content-Length": "1" }, "timeout_s": 0 },
                { "id": "n", "type": "cpix" },
                { "id": "u", "type": "cpix", "url": "https://user:pw@kms.example/" },
                { "id": "wv", "type": "widevine", "url": "https://wv.example/", "signer": "",
                  "signing_key": "abcd", "signing_iv": "zz", "track_type": "4K" },
                { "id": "pr", "type": "playready", "key_seed": "c2hvcnQ=", "la_url": "nope" }
            ]),
            serde_json::json!([
                { "type": "hls", "id": "h", "container": "fmp4",
                  "drm": { "provider": "s", "systems": ["fairplay", "clearkey"] } },
                { "type": "dash", "id": "d", "drm": { "provider": "wv", "systems": ["playready"] } }
            ]),
        ));
        let e = errors(&list);
        for path in [
            "drm.providers[0].token",
            "drm.providers[1].url",
            "drm.providers[1].password",
            "drm.providers[1].content_id",
            "drm.providers[1].tls",
            "drm.providers[1].headers.Content-Length",
            "drm.providers[1].timeout_s",
            "drm.providers[2].url",
            "drm.providers[3].url",
            "drm.providers[4].signer",
            "drm.providers[4].signing_key",
            "drm.providers[4].signing_iv",
            "drm.providers[4].track_type",
            "drm.providers[5].key_seed",
            "drm.providers[5].la_url",
            // FairPlay needs cbcs; ClearKey never with keys of a DRM service.
            "streams[0].outputs[0].drm.systems[0]",
            "streams[0].outputs[0].drm.systems[1]",
            "streams[0].outputs[1].drm.systems[0]",
        ] {
            assert!(e.contains(&path), "{path} missing in {list:?}");
        }
        let ck = list
            .iter()
            .find(|(p, _, _)| p == "streams[0].outputs[0].drm.systems[1]")
            .unwrap();
        assert!(ck.2.contains("only static keys"), "{ck:?}");
    }

    #[test]
    fn content_ids_shared_by_two_streams_are_an_error() {
        let out = |id: &str| {
            serde_json::json!({ "type": "dash", "id": id, "path": format!("/dash/{id}"),
                "drm": { "provider": "kms", "systems": ["widevine"] } })
        };
        let mut cfg = providers(
            serde_json::json!([
                { "id": "kms", "type": "cpix", "url": "https://kms.example/", "content_id": "channel" }
            ]),
            serde_json::json!([out("a"), out("b")]),
        );
        let mut second = cfg["streams"][0].clone();
        second["id"] = "s2".into();
        second["outputs"] = serde_json::json!([out("c")]);
        second["inputs"][0]["address"] = "239.1.1.2".into();
        cfg["streams"].as_array_mut().unwrap().push(second);
        let list = issues(cfg.clone());
        let e = errors(&list);
        // Two outputs of one stream may share a content id; another stream may not.
        assert!(!e.contains(&"streams[0].outputs[1].drm"), "{list:?}");
        assert!(e.contains(&"streams[1].outputs[0].drm"), "{list:?}");
        assert!(
            list.iter()
                .any(|(p, s, _)| p == "drm.providers[0].content_id" && *s == Severity::Warning),
            "{list:?}"
        );
        // With {stream} in the template: no clash, no warning.
        cfg["drm"]["providers"][0]["content_id"] = "tv-{stream}".into();
        let list = issues(cfg);
        assert!(
            !list.iter().any(
                |(p, _, _)| p.starts_with("drm.providers[0].content_id") || p.ends_with(".drm")
            ),
            "{list:?}"
        );
    }

    #[test]
    fn hls_key_server_mistakes_are_errors() {
        let cfg = |ks: serde_json::Value| {
            providers(
                serde_json::json!([]),
                serde_json::json!([{ "type": "hls", "id": "h",
                    "encryption": { "method": "aes-128", "rotate_s": 60, "keyserver": ks } }]),
            )
        };
        let good = issues(cfg(serde_json::json!({
            "url": "https://kms.example/key/{stream}/{period}",
            "publish": "https://keys.example/{stream}/{period}.key",
            "token": "t"
        })));
        assert!(
            !good
                .iter()
                .any(|(p, s, _)| p.contains("keyserver") && *s == Severity::Error),
            "{good:?}"
        );
        let bad = issues(cfg(serde_json::json!({
            "url": "http://kms.example/key/{stream}",
            "publish": "keys/{period}\".key",
            "tls": { "key": "/k.pem" }
        })));
        let e = errors(&bad);
        for path in [
            "streams[0].outputs[0].encryption.keyserver.url",
            "streams[0].outputs[0].encryption.keyserver.publish",
            "streams[0].outputs[0].encryption.keyserver.tls",
        ] {
            assert!(e.contains(&path), "{path} missing in {bad:?}");
        }
        let nop = issues(cfg(serde_json::json!({
            "url": "https://kms.example/key/{stream}",
            "publish": "https://keys.example/{stream}.key"
        })));
        assert!(
            nop.iter()
                .filter(|(p, s, m)| p.contains("keyserver")
                    && *s == Severity::Error
                    && m.contains("{period}"))
                .count()
                == 2,
            "{nop:?}"
        );
    }
}
