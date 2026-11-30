//! Global settings, softcams and users.

use std::str::FromStr;

use gammity_config::model::Cidr;
use serde_json::{Map, Value, json};

use super::{Conv, Doc, Entry};
use crate::{
    finish::Item,
    value::{as_bool, as_i64, as_text, as_u64, show},
};

/// An argon2id hash in valid PHC form whose digest is 32 zero bytes: no password produces it,
/// so a user with this hash cannot log in until a real password is set.
pub(crate) const UNUSABLE_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$aW1wb3J0ZWRmcm9tYXN0cmE$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// Global settings that influence the conversion of streams.
#[derive(Debug, Default)]
pub(crate) struct Globals {
    /// `settings.http_play_stream`: every stream is playable over HTTP-TS at `/play/<id>`.
    pub(crate) http_play_stream: bool,
    /// `settings.http_play_hls`: every stream is playable over HLS.
    pub(crate) http_play_hls: bool,
    /// HLS segment duration in seconds (`hls.duration`).
    pub(crate) hls_segment_s: Option<u64>,
    /// HLS playlist length in segments (`hls.quantity`).
    pub(crate) hls_window: Option<u64>,
    /// `settings.http_keep_active`, the default of the streams.
    pub(crate) keep_active: Option<i64>,
}

const SETTINGS_INFO: &[(&str, &str)] = &[
    (
        "control_port",
        "the API port is set by `http.listeners` (role `api`)",
    ),
    ("control_path", "gammity serves its API under /api/v1"),
    ("instance_name", "not converted"),
    (
        "tsdb_interval",
        "gammity keeps its own history; see `monitoring` for exports",
    ),
    (
        "http_port",
        "HTTP play is served on `http.listeners` with the `play` role; add one for this port",
    ),
    (
        "http_play_port",
        "HTTP play is served on `http.listeners` with the `play` role; add one for this port",
    ),
    (
        "crt_chain",
        "TLS is configured per listener (`http.listeners[].tls`)",
    ),
    (
        "crt_key",
        "TLS is configured per listener (`http.listeners[].tls`)",
    ),
    (
        "http_play_logos",
        "logos are set per stream (`streams[].logo`)",
    ),
    (
        "http_play_logos_path",
        "logos are set per stream (`streams[].logo`)",
    ),
    (
        "xmltv_address",
        "EPG export files are written to the paths in `epg.exports`",
    ),
    ("http_access_log", "not converted"),
];

impl Conv {
    pub(super) fn globals_from(&mut self, doc: &Doc) {
        if let Some(hls) = &doc.hls {
            self.globals.hls_segment_s = hls.get("duration").and_then(as_u64).filter(|n| *n > 0);
            self.globals.hls_window = hls.get("quantity").and_then(as_u64).filter(|n| *n > 0);
            for key in hls.value.keys() {
                if key != "duration" && key != "quantity" {
                    self.report
                        .info(&format!("hls.{key}"), "HLS option not converted");
                }
            }
        }
        let Some(settings) = &doc.settings else {
            return;
        };
        self.out.http_path = "settings".to_owned();
        self.out.auth_path = "settings.auth".to_owned();
        for (key, value) in &settings.value {
            let path = format!("settings.{key}");
            match key.as_str() {
                "http_play_stream" => {
                    self.globals.http_play_stream = as_bool(value).unwrap_or(false);
                    if self.globals.http_play_stream {
                        self.report
                            .info(
                                &path,
                                "every stream gets an `http_ts` output (served at /play/<id>)",
                            )
                            .hint("make sure an `http.listeners` entry has the `play` role");
                    }
                }
                "http_play_hls" => {
                    self.globals.http_play_hls = as_bool(value).unwrap_or(false);
                    if self.globals.http_play_hls {
                        self.report.info(
                            &path,
                            "every stream gets an `hls` output (served at /hls/<id>/index.m3u8) with `on_demand: true`: the segmenter runs only while someone watches",
                        );
                    }
                }
                "http_play_playlist" => {
                    if as_bool(value) == Some(true) {
                        self.out
                            .http
                            .insert("playlist".to_owned(), json!({ "enabled": true }));
                        self.report
                            .info(&path, "the M3U playlist is served at /playlist.m3u8");
                    }
                }
                "http_keep_active" => {
                    self.globals.keep_active = as_i64(value);
                }
                "trusted_proxies" => {
                    let (nets, bad) = cidrs(value);
                    if !nets.is_empty() {
                        self.out
                            .http
                            .insert("trusted_proxies".to_owned(), Value::Array(nets));
                    }
                    for b in bad {
                        self.report.warn(
                            &path,
                            format!("`{b}` is not an address or network; left out"),
                        );
                    }
                }
                "auth" => self.auth_settings(&path, value),
                "http_ip_allow" | "http_ip_deny" => {
                    let mut wrap = Map::new();
                    wrap.insert(key.clone(), value.clone());
                    self.auth_settings("settings", &Value::Object(wrap));
                }
                _ => {
                    if let Some((_, note)) = SETTINGS_INFO.iter().find(|(k, _)| k == key) {
                        self.report.info(&path, format!("not converted: {note}"));
                    } else {
                        self.report
                            .unsupported(&path, format!("setting `{key}` is not converted"));
                    }
                }
            }
        }
    }

    /// `auth` of the settings: HTTP play access lists.
    fn auth_settings(&mut self, path: &str, value: &Value) {
        let Value::Object(auth) = value else {
            return;
        };
        let mut play = Map::new();
        for (key, v) in auth {
            let kpath = format!("{path}.{key}");
            match key.as_str() {
                "http_ip_allow" => {
                    let (nets, bad) = cidrs(v);
                    for b in bad {
                        self.report.warn(
                            &kpath,
                            format!("`{b}` is not an address or network; left out"),
                        );
                    }
                    if !nets.is_empty() {
                        play.insert("allow".to_owned(), Value::Array(nets));
                    }
                }
                "http_ip_deny" => {
                    self.report
                        .unsupported(&kpath, "the IP deny list is not converted: gammity has only an allow list")
                        .hint("list the addresses that may connect in `auth.play.allow` (addresses, CIDR networks or ranges `a.b.c.d-e.f.g.h`), or decide in an `http` access backend; see docs/auth-backend.md");
                }
                "enable" => {}
                "securetoken" => {
                    self.report
                        .unsupported(&kpath, "Astra securetoken is not converted: gammity has no signed tokens")
                        .hint("list the tokens in a `static` backend (`auth.backends[].tokens`) or check them in an `http` backend, and point `auth.play.backend` at it; see docs/auth-backend.md");
                }
                "backend" => {
                    self.report
                        .unsupported(&kpath, "the Astra auth backend is not converted")
                        .hint("add an `auth.backends` entry of type `http` and point `auth.play.backend` at it; see docs/auth-backend.md");
                }
                "http_token_deny" => {
                    self.report
                        .unsupported(&kpath, "the token deny list is not converted: gammity has no revoked-token list")
                        .hint("a `static` backend only admits the tokens it lists, so a token that is not listed is refused; or refuse it in an `http` backend");
                }
                _ => {
                    self.report
                        .unsupported(&kpath, format!("access option `{key}` is not converted"));
                }
            }
        }
        if !play.is_empty() {
            self.out.auth.insert("play".to_owned(), Value::Object(play));
        }
    }

    pub(super) fn softcam(&mut self, entry: &Entry) {
        let path = entry.path.as_str();
        let source_id = entry
            .get("id")
            .and_then(as_text)
            .or_else(|| entry.var.clone())
            .or_else(|| entry.get("name").and_then(as_text))
            .unwrap_or_default();
        let kind = entry
            .get("type")
            .and_then(as_text)
            .unwrap_or_else(|| "newcamd".to_owned())
            .to_ascii_lowercase();
        let skip = |conv: &mut Self, reason: String| {
            conv.softcams_skipped.insert(source_id.clone(), reason);
        };
        if kind != "newcamd" {
            self.report
                .unsupported(path, format!("softcam type `{kind}` is not supported; only newcamd is"))
                .hint("expose the card through a newcamd port of your card server (OSCam supports this)");
            skip(self, format!("its type `{kind}` is not supported"));
            return;
        }
        let host = entry.get("host").and_then(as_text).unwrap_or_default();
        let port = entry
            .get("port")
            .and_then(as_u64)
            .filter(|p| (1..=65535).contains(p));
        let user = entry.get("user").and_then(as_text).unwrap_or_default();
        let pass = entry
            .get("pass")
            .or_else(|| entry.get("password"))
            .and_then(as_text);
        let (Some(port), false, Some(pass)) = (port, host.trim().is_empty(), pass) else {
            self.report
                .unsupported(path, "softcam without host, port or password; not imported");
            skip(self, "it has no host, port or password".to_owned());
            return;
        };
        let id = self.softcam_ids.claim(&source_id, "softcam");
        self.note_id(path, "softcam", &source_id, &id);
        let mut out = Map::new();
        out.insert("id".into(), json!(id));
        if let Some(name) = entry.get("name").and_then(as_text) {
            out.insert("name".into(), json!(name));
        }
        let enabled = entry.get("enable").and_then(as_bool).unwrap_or(true)
            && !entry.get("disable").and_then(as_bool).unwrap_or(false);
        if !enabled {
            out.insert("enabled".into(), json!(false));
        }
        out.insert("type".into(), json!("newcamd"));
        out.insert("host".into(), json!(host));
        out.insert("port".into(), json!(port));
        out.insert("user".into(), json!(user));
        out.insert("password".into(), json!(pass));
        let key = entry.get("key").and_then(as_text);
        // Astra (like most newcamd clients) uses the standard key when none is set, and so does
        // gammity: an absent `des_key` stays absent. A key with spaces is compacted.
        let compact = key
            .as_deref()
            .map(|k| k.split_whitespace().collect::<String>());
        match compact
            .as_deref()
            .filter(|k| k.len() == 28 && k.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            Some(k) => {
                out.insert("des_key".into(), json!(k));
            }
            None if key.is_some() => {
                self.report.warn(
                    path,
                    "the DES key is not 28 hex digits; it is left out, so the standard newcamd key 01 02 ... 14 is used, as Astra does",
                );
            }
            None => {
                self.report.info(
                    path,
                    "no DES key is set; gammity uses the standard newcamd key 01 02 ... 14 by default, as Astra does",
                );
            }
        }
        self.report
            .info(
                path,
                "the password and DES key are copied into the config as plain text",
            )
            .hint("move them to the environment: `\"password\": \"${env:NAME}\"`");
        if let Some(caid) = entry.get("caid").and_then(as_text) {
            if caid.len() == 4 && caid.bytes().all(|b| b.is_ascii_hexdigit()) {
                out.insert("caid".into(), json!(caid.to_ascii_uppercase()));
            } else {
                self.report.warn(
                    path,
                    format!("caid `{caid}` is not four hex digits; left out"),
                );
            }
        }
        if let Some(t) = entry.get("timeout").and_then(as_u64).filter(|t| *t >= 1) {
            out.insert("timeout_s".into(), json!(t));
        }
        // Astra forwards EMMs unless `disable_emm` is set; gammity only when `emm` is true.
        let disable_emm = entry.get("disable_emm").and_then(as_bool).unwrap_or(false);
        if !disable_emm {
            out.insert("emm".into(), json!(true));
        }
        if entry.get("split_cam").and_then(as_bool) == Some(true) {
            out.insert("split_cam".into(), json!(true));
        }
        if let Some(shift) = entry.get("shift").and_then(as_u64) {
            if shift <= 10_000 {
                out.insert("shift_ms".into(), json!(shift));
            } else {
                self.report.warn(
                    path,
                    format!("shift {shift} ms is above gammity's 10000 ms; left out"),
                );
            }
        }
        if let Some(skip) = entry.get("skip_ecm").and_then(as_u64) {
            out.insert("skip_ecm".into(), json!(skip.min(100)));
        }
        for (key, value) in &entry.value {
            match key.as_str() {
                "id" | "name" | "type" | "host" | "port" | "user" | "pass" | "password" | "key"
                | "caid" | "timeout" | "disable_emm" | "split_cam" | "shift" | "skip_ecm"
                | "enable" | "disable" => {}
                "ignore_cw" => {
                    if as_bool(value) == Some(true) {
                        self.report.info(
                            &format!("{path}.ignore_cw"),
                            "`ignore_cw` has no gammity equivalent; gammity checks every control word",
                        );
                    }
                }
                other => {
                    self.report.unsupported(
                        &format!("{path}.{other}"),
                        format!(
                            "softcam option `{other}` ({}) is not converted",
                            show(value)
                        ),
                    );
                }
            }
        }
        self.softcam_map.insert(source_id.clone(), id.clone());
        if let Some(var) = &entry.var {
            self.softcam_map.insert(var.clone(), id.clone());
        }
        Conv::push_item(&mut self.out.softcam, Value::Object(out), path);
    }

    pub(super) fn user(&mut self, name: &str, entry: &Entry) {
        let path = entry.path.as_str();
        if name.trim().is_empty() {
            self.report
                .unsupported(path, "a user without a name; not imported");
            return;
        }
        let kind = entry.get("type").and_then(as_u64).unwrap_or(1);
        let role = match kind {
            1 => "admin",
            2 => "observer",
            3 => "stream",
            other => {
                self.report
                    .unsupported(path, format!("unknown user type {other}; not imported"));
                return;
            }
        };
        // Play access (a token or the packages of the user) only for users that are on and of
        // a known type; the early returns above never get here.
        if entry.get("enable").and_then(as_bool) == Some(false) {
            if entry.get("packages").is_some() || entry.get("token").is_some() {
                self.report.info(
                    path,
                    format!("user `{name}` is disabled in Astra: no play access (token or packages) was created for it"),
                );
            }
        } else {
            self.access_users.push((name.to_owned(), entry.clone()));
        }
        let mut out = Map::new();
        out.insert("name".into(), json!(name));
        out.insert("password_hash".into(), json!(UNUSABLE_PASSWORD_HASH));
        out.insert("role".into(), json!(role));
        out.insert("enabled".into(), json!(false));
        let was_enabled = entry.get("enable").and_then(as_bool).unwrap_or(true);
        let state = if was_enabled {
            ""
        } else {
            " (it was disabled in Astra too)"
        };
        self.report
            .warn(
                path,
                format!(
                    "user `{name}` is created disabled, with role `{role}` and a placeholder password that matches no password{state}: Astra stores only a hash of the password, which cannot be turned into gammity's argon2id hash"
                ),
            )
            .hint(format!(
                "set a new password (Settings > Users, `POST /api/v1/users/{name}/password` or `gammity hash-password`), then enable the user"
            ));
        if let Some(ip) = entry.get("ip") {
            let (nets, bad) = cidrs(ip);
            for b in bad {
                self.report.warn(
                    &format!("{path}.ip"),
                    format!("`{b}` is not an address or network; left out"),
                );
            }
            if !nets.is_empty() {
                out.insert("allow".into(), Value::Array(nets));
            }
        }
        for key in entry.value.keys() {
            let kpath = format!("{path}.{key}");
            match key.as_str() {
                "type" | "enable" | "ip" | "cipher" | "password" | "pass" | "created" | "name"
                | "login" => {}
                "interface" => {}
                // Read by `finish_access_users` after the streams are known.
                "packages" | "token" => {}
                // `expire` is read by `finish_access_users` (it needs a token or packages).
                "expire" if entry.get("packages").is_some() || entry.get("token").is_some() => {}
                "expire" | "conlimit" => {
                    self.report
                        .unsupported(&kpath, format!("user option `{key}` is not converted"))
                        .hint("play users with tokens, expiry and connection limits: a static entry in `auth.backends`; see docs/auth-backend.md");
                }
                other => {
                    self.report
                        .unsupported(&kpath, format!("user option `{other}` is not converted"));
                }
            }
        }
        if role == "stream" {
            self.report.info(
                path,
                "stream users can only play streams on routes with `require: \"user\"`",
            );
        }
        self.out.users.push(Item::new(Value::Object(out), path));
    }

    /// Astra users that carry packages (and a play token) become entries of one `static`
    /// access backend, `astra-users`: packages do not exist in gammity, so a user's packages
    /// are expanded to the ids of the streams that list them. A user without a play token
    /// becomes a `users[]` entry without a password (it matches only the gammity user of the
    /// same name); one with a token becomes a `tokens[]` entry.
    ///
    /// Never an entry without streams: an empty list would admit every stream.
    pub(super) fn finish_access_users(&mut self) {
        let mut tokens = Vec::new();
        let mut users = Vec::new();
        for (name, entry) in std::mem::take(&mut self.access_users) {
            let path = entry.path.as_str();
            // The key decides, not what could be parsed from it: a `packages` that is present
            // but yields no stream must never turn into an entry without `streams`, which
            // would admit every stream.
            let packages_key = entry.get("packages");
            let packages: Vec<String> = match packages_key {
                Some(Value::Array(items)) => {
                    let names: Vec<String> = items.iter().filter_map(as_text).collect();
                    if names.len() != items.len() {
                        self.report.warn(
                            &format!("{path}.packages"),
                            format!("user `{name}`: `packages` has entries that are not package names; they are left out"),
                        );
                    }
                    names
                }
                Some(other) => {
                    self.report.warn(
                        &format!("{path}.packages"),
                        format!(
                            "user `{name}`: `packages` must be a list of package names (got {})",
                            show(other)
                        ),
                    );
                    Vec::new()
                }
                None => Vec::new(),
            };
            let token = entry
                .get("token")
                .and_then(as_text)
                .filter(|t| !t.is_empty());
            if packages_key.is_none() && token.is_none() {
                continue;
            }
            let mut streams: Vec<String> = Vec::new();
            for package in &packages {
                match self.package_streams.get(package) {
                    Some(ids) => {
                        for id in ids {
                            if !streams.contains(id) {
                                streams.push(id.clone());
                            }
                        }
                    }
                    None => {
                        self.report.warn(
                            &format!("{path}.packages"),
                            format!("no stream lists package `{package}`; it adds no stream to user `{name}`"),
                        );
                    }
                }
            }
            if packages_key.is_some() && streams.is_empty() {
                self.report
                    .warn(
                        path,
                        format!("user `{name}` has packages but none of them lists a stream, so no play access was created (an empty list would admit every stream)"),
                    )
                    .hint("list the stream ids in `streams` of a token or user of a `static` backend by hand");
                continue;
            }
            let expires = match entry.get("expire").and_then(as_u64) {
                None | Some(0) => None,
                // Milliseconds and seconds since 1970; anything smaller is not a date.
                Some(t) if t >= 100_000_000_000 => Some(t / 1000),
                Some(t) if t >= 946_684_800 => Some(t),
                Some(_) => {
                    self.report
                        .warn(
                            &format!("{path}.expire"),
                            format!("user `{name}`: `expire` is not a Unix time, so it cannot be converted; no play access was created (it would never expire)"),
                        )
                        .hint("add `expires` (Unix seconds) to the token or user of a `static` backend by hand");
                    continue;
                }
            };
            if entry.get("expire").is_some()
                && expires.is_none()
                && entry.get("expire").and_then(as_u64).is_none()
            {
                self.report
                    .warn(
                        &format!("{path}.expire"),
                        format!("user `{name}`: `expire` is not a number, so it cannot be converted; no play access was created (it would never expire)"),
                    );
                continue;
            }
            let is_token = token.is_some();
            match token {
                Some(token) => {
                    let mut t = Map::new();
                    t.insert("token".into(), json!(token));
                    t.insert("user".into(), json!(name));
                    if !streams.is_empty() {
                        t.insert("streams".into(), json!(streams));
                    }
                    if let Some(e) = expires {
                        t.insert("expires".into(), json!(e));
                    }
                    tokens.push(Value::Object(t));
                }
                None => {
                    let mut u = Map::new();
                    u.insert("name".into(), json!(name));
                    u.insert("streams".into(), json!(streams));
                    if let Some(e) = expires {
                        u.insert("expires".into(), json!(e));
                    }
                    users.push(Value::Object(u));
                }
            }
            let shown = if streams.is_empty() {
                "every stream".to_owned()
            } else {
                format!("{} stream(s)", streams.len())
            };
            self.report
                .info(
                    path,
                    format!("user `{name}` became an entry of the static access backend `astra-users` ({shown}; packages were expanded to stream ids)"),
                )
                .hint(if is_token {
                    "name the backend in `auth.play.backend` (or on a stream) to enforce it; see docs/auth-backend.md"
                } else {
                    "name the backend in `auth.play.backend` (or on a stream) to enforce it; the user has no password, so it matches only the gammity user of the same name (add a `password` for clients); see docs/auth-backend.md"
                });
        }
        if tokens.is_empty() && users.is_empty() {
            return;
        }
        let mut backend = Map::new();
        backend.insert("type".into(), json!("static"));
        backend.insert("id".into(), json!("astra-users"));
        if !tokens.is_empty() {
            backend.insert("tokens".into(), Value::Array(tokens));
        }
        if !users.is_empty() {
            backend.insert("users".into(), Value::Array(users));
        }
        let list = self
            .out
            .auth
            .entry("backends".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(list) = list {
            list.push(Value::Object(backend));
        }
        if self.out.auth_path.is_empty() {
            self.out.auth_path = "users".to_owned();
        }
    }

    /// Turns on the CI slot of the adapters a `dvb://<adapter>#cam` input uses.
    pub(super) fn enable_ci_slots(&mut self) {
        let ids = std::mem::take(&mut self.adapters_with_ci);
        for item in &mut self.out.adapters {
            let Some(id) = item.value.get("id").and_then(Value::as_str) else {
                continue;
            };
            if ids.iter().any(|i| i == id)
                && let Some(obj) = item.value.as_object_mut()
            {
                let ci = obj.entry("ci").or_insert_with(|| json!({}));
                if let Some(ci) = ci.as_object_mut() {
                    ci.remove("enabled");
                }
            }
        }
    }
}

/// Networks from a list or a comma/space separated string: `(valid as JSON, invalid texts)`.
pub(crate) fn cidrs(value: &Value) -> (Vec<Value>, Vec<String>) {
    let texts: Vec<String> = match value {
        Value::Array(items) => items.iter().filter_map(as_text).collect(),
        Value::String(s) => s
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    for t in texts {
        let t = t.trim().to_owned();
        if t.is_empty() {
            continue;
        }
        if serde_json::from_value::<Cidr>(Value::String(t.clone())).is_ok() {
            ok.push(Value::String(t));
        } else if let Some(net) = wildcard(&t) {
            ok.push(Value::String(net));
        } else {
            bad.push(t);
        }
    }
    (ok, bad)
}

/// `10.0.*.*` style wildcards as a network.
fn wildcard(text: &str) -> Option<String> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() != 4 || !parts.contains(&"*") {
        return None;
    }
    let fixed = parts.iter().take_while(|p| **p != "*").count();
    if parts[fixed..].iter().any(|p| *p != "*") {
        return None;
    }
    let mut octets = Vec::new();
    for p in &parts[..fixed] {
        octets.push(u8::from_str(p).ok()?.to_string());
    }
    while octets.len() < 4 {
        octets.push("0".to_owned());
    }
    Some(format!("{}/{}", octets.join("."), fixed * 8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks_from_lists_strings_and_wildcards() {
        let (ok, bad) = cidrs(&json!("10.0.0.0/8, 192.0.2.1 nonsense 172.16.*.*"));
        assert_eq!(
            ok,
            vec![
                json!("10.0.0.0/8"),
                json!("192.0.2.1"),
                json!("172.16.0.0/16")
            ]
        );
        assert_eq!(bad, vec!["nonsense".to_owned()]);
        let (ok, _) = cidrs(&json!(["2001:db8::/32"]));
        assert_eq!(ok, vec![json!("2001:db8::/32")]);
    }

    #[test]
    fn the_placeholder_hash_has_the_argon2id_shape() {
        let rest = UNUSABLE_PASSWORD_HASH
            .strip_prefix("$argon2id$")
            .expect("prefix");
        assert_eq!(rest.split('$').count(), 4);
    }
}
