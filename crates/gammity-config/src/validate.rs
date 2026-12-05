//! Semantic validation: everything the JSON schema cannot express.
//!
//! Every problem is an [`Issue`] with a path such as `streams[2].outputs[0].port`. Messages are
//! Dutch because they are shown to operators.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::SocketAddr,
};

use crate::{
    model::{
        AuthBackend, Config, EpgChannels, EpgDefaults, EpgExport, EpgServices, EpgSource,
        EpgSourceType, FileInput, HlsContainer, HlsInput, HlsLowLatency, HlsOutput,
        HttpAuthBackend, HttpInput, Input, ListenerRole, MAX_SRT_PATH_WEIGHT, MAX_SRT_PATHS,
        Output, PcapInput, PidLayout, PlayPolicy, PlayRequire, PreviewMode, PreviewSource,
        Processing, PsiMode, RtmpOutputMode, RtspInput, RtspTransport, SCHEMA_VERSION, ServiceInfo,
        SrtBonding, SrtInput, SrtIpVersion, SrtMode, SrtOutput, SrtPath, StableMode,
        StaticAuthBackend, Stream, StreamEpg, SubtitleFormat, SubtitleInsert, SubtitleTrack,
        SubtitleTracks, Subtitles, UdpInput, UdpOutput,
    },
    secret::{Secret, SecretKind},
};

mod adapters;
mod align;
mod av1;
mod cas;
mod clients;
mod cluster;
mod custom_tables;
mod drm;
mod dvr;
mod fallback;
mod filter;
mod geoip;
mod hook_bindings;
mod hooks;
mod inline;
mod ladder;
mod link;
mod modulator;
mod monitoring;
mod nodes;
mod provisioning;
mod push;
mod rtmp;
mod rtsp;
mod signed;
mod simulcrypt;
mod transcode;
mod ui;
mod webrtc;
pub use signed::{MIN_HS256_SECRET, key_bytes, valid_kid};
pub use ui::is_embed_origin;

/// Longest list of ids a "does not exist" problem still spells out.
const LIST_IDS_UP_TO: usize = 10;

/// Whether a value typed into an id field looks like a URL or a file path instead of an id.
fn looks_like_url_or_path(value: &str) -> bool {
    value.contains("://") || value.contains('/') || value.contains('\\') || value.starts_with('~')
}

/// The problem of a reference to something that is not defined: names what the field takes
/// (`what`, "a DVB adapter"), where such things are defined (`defined_in`, "Adapters") and, when
/// there are few, which ids are available.
pub(crate) fn unknown_reference(
    value: &str,
    what: &str,
    defined_in: &str,
    available: &[&str],
) -> String {
    if available.is_empty() {
        format!("{value:?} is not {what}: none is defined yet. Add one under {defined_in} first.")
    } else if available.len() <= LIST_IDS_UP_TO {
        format!(
            "{value:?} is not {what}. Pick one of those under {defined_in} ({}), or add it there first.",
            available.join(", ")
        )
    } else {
        format!(
            "{value:?} is not {what}. Pick the id of one defined under {defined_in}, or add it there first."
        )
    }
}

/// The problem of a bad reference to an EPG source: `field` is the setting that takes its id
/// (`epg.source`). A URL or a file path gets its own advice, because that is the usual mistake.
pub(crate) fn unknown_epg_source(field: &str, value: &str, available: &[&str]) -> String {
    if looks_like_url_or_path(value) {
        let kind = if value.contains("://") {
            "a URL"
        } else {
            "a file path"
        };
        format!(
            "{field} takes the id of an EPG source, not {kind}. Add {value:?} under Settings \u{2192} EPG sources and use its id here."
        )
    } else {
        unknown_reference(value, "an EPG source", "Settings \u{2192} EPG", available)
    }
}

/// How serious an [`Issue`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The config cannot be used.
    Error,
    /// The config works but something is probably not intended.
    Warning,
}

/// One validation finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Error or warning.
    pub severity: Severity,
    /// Location in the config, for example `streams[2].outputs[0].port`. Empty for the whole file.
    pub path: String,
    /// What is wrong, for people.
    pub message: String,
}

impl Issue {
    /// An error at `path`.
    pub fn error(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            path: path.into(),
            message: message.into(),
        }
    }

    /// A warning at `path`.
    pub fn warning(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            path: path.into(),
            message: message.into(),
        }
    }

    /// Whether this is an error.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// Whether any issue is an error.
#[must_use]
pub fn has_errors(issues: &[Issue]) -> bool {
    issues.iter().any(Issue::is_error)
}

/// Validate a parsed config. Returns errors and warnings in file order.
///
/// A config with inline transcoding (`streams[].transcode`, AD-75) is checked twice: the rules
/// of the inline sections on the file itself, then every other rule on the lowered config
/// ([`crate::inline::lower`]), with each path and message mapped back to the file (no issue
/// names an internal `~` id or path). The one allowance for the lowered config is the id rule
/// for the internal ids.
#[must_use]
pub fn validate(config: &Config) -> Vec<Issue> {
    // A config that was not resolved yet (built in code, not parsed) is checked as resolved:
    // the checks of the link, the cluster and the dashboard servers run on the runtime lists.
    let resolved;
    let config = if nodes_authored(config) && !config.is_resolved() {
        resolved = config.clone().resolved();
        &resolved
    } else {
        config
    };
    let issues = validate_resolved(config);
    if nodes_authored(config) {
        nodes::at_authored_paths(config, issues)
    } else {
        issues
    }
}

/// Whether the config writes anything that [`Config::resolve`] turns into entries of the
/// runtime lists.
fn nodes_authored(c: &Config) -> bool {
    !c.nodes.is_empty()
        || c.link
            .upstreams
            .iter()
            .any(|u| u.take.is_some() || u.manage.is_some())
        || c.link.peers.iter().any(|p| p.manage.is_some())
        || c.cluster
            .as_ref()
            .is_some_and(|cl| cl.nodes.iter().any(|n| n.manage.is_some()))
}

fn validate_resolved(config: &Config) -> Vec<Issue> {
    let mut file = Validator::default();
    file.inline_transcoding(config);
    let Some((lowered, map)) = crate::inline::lower_config(config) else {
        let mut v = Validator::default();
        v.config(config);
        v.issues.append(&mut file.issues);
        return v.issues;
    };
    let mut v = Validator {
        internal_ids: map.hidden_ids().into_iter().map(str::to_owned).collect(),
        ..Validator::default()
    };
    v.config(&lowered);
    let mut out: Vec<Issue> = Vec::with_capacity(v.issues.len() + file.issues.len());
    let lowered_issues = v
        .issues
        .into_iter()
        .filter_map(|issue| inline::file_issue(&map, issue));
    // The issues of the file rules have file paths already.
    for issue in lowered_issues.chain(file.issues) {
        if !out.contains(&issue) {
            out.push(issue);
        }
    }
    out
}

mod mux;

#[derive(Default)]
struct Validator {
    issues: Vec<Issue>,
    /// Ids of `auth.backends`, for the `backend` references of policies.
    backend_ids: Vec<String>,
    /// Stream ids, for the stream lists of static backends.
    stream_ids: Vec<String>,
    /// `(id, enabled)` of `adapters`, for the `adapter` references of `dvb` inputs.
    adapter_ids: Vec<(String, bool)>,
    /// `(id, rendition ids, enabled)` of `transcoders`, for the `transcode` inputs.
    transcoders: Vec<(String, Vec<String>, bool)>,
    /// `(id, enabled)` of `link.upstreams`, for the `from` of `gammity` inputs.
    link_upstreams: Vec<(String, bool)>,
    /// The SRT mode of the link in effect, for the `link` outputs that offer only SRT.
    link_srt: crate::model::LinkSrt,
    /// The cluster names a `gammity` input may pull from (task 15.4): this node's id, the
    /// other nodes and the groups. Empty without a `cluster` section.
    cluster_names: ClusterNames,
    /// The internal ids of a lowered config (AD-75): stream and transcoder ids that do not
    /// follow the id rule because they are made of a stream id, `~` and a part name.
    internal_ids: std::collections::HashSet<String>,
    /// `(id, type, enabled)` of `hooks.endpoints`, for the `resolve` of inputs and the `hook`
    /// of EPG sources.
    hook_endpoints: Vec<(String, &'static str, bool)>,
}

/// The names of the cluster, for the `from` of `gammity` inputs.
#[derive(Default)]
struct ClusterNames {
    own: Option<String>,
    nodes: Vec<String>,
    groups: Vec<String>,
}

impl ClusterNames {
    fn is_node_or_group(&self, id: &str) -> bool {
        self.nodes.iter().any(|n| n == id) || self.groups.iter().any(|g| g == id)
    }
}

impl Validator {
    /// The problem of a reference to a stream that is not in `streams`.
    fn unknown_stream(&self, id: &str) -> String {
        // The internal parts of inline streams are no choice to offer (AD-75).
        let ids: Vec<&str> = self
            .stream_ids
            .iter()
            .filter(|s| !self.internal_ids.contains(*s))
            .map(String::as_str)
            .collect();
        unknown_reference(id, "a stream", "Streams", &ids)
    }

    fn error(&mut self, path: &str, message: impl Into<String>) {
        self.issues.push(Issue::error(path, message));
    }

    fn warn(&mut self, path: &str, message: impl Into<String>) {
        self.issues.push(Issue::warning(path, message));
    }

    /// Error when `value` is outside `min..=max`.
    fn range(&mut self, path: &str, value: u64, min: u64, max: u64) {
        if value < min || value > max {
            let message = if max == u64::MAX {
                format!("must be at least {min} (got {value})")
            } else {
                format!("must be between {min} and {max} (got {value})")
            };
            self.error(path, message);
        }
    }

    fn min(&mut self, path: &str, value: impl Into<u64>, min: u64) {
        self.range(path, value.into(), min, u64::MAX);
    }

    fn real(&mut self, path: &str, value: Option<f64>, min: f64, max: f64) {
        if let Some(v) = value
            && (!v.is_finite() || v < min || v > max)
        {
            self.error(path, format!("must be between {min} and {max} (got {v})"));
        }
    }

    /// The threshold blocks shared by `settings.quality` and `streams[].quality`.
    fn quality_checks(
        &mut self,
        base: &str,
        interval: Option<u32>,
        black: &crate::model::BlackCheck,
        freeze: &crate::model::FreezeCheck,
        silence: &crate::model::SilenceCheck,
        loudness: &crate::model::LoudnessCheck,
    ) {
        if let Some(i) = interval {
            self.range(&format!("{base}.keyframe_interval_s"), i.into(), 1, 60);
        }
        self.real(
            &format!("{base}.black.threshold"),
            black.threshold,
            0.0,
            1.0,
        );
        self.real(
            &format!("{base}.black.min_duration_s"),
            black.min_duration_s,
            0.1,
            3600.0,
        );
        self.real(
            &format!("{base}.freeze.min_duration_s"),
            freeze.min_duration_s,
            0.1,
            3600.0,
        );
        self.real(
            &format!("{base}.silence.threshold_db"),
            silence.threshold_db,
            -120.0,
            0.0,
        );
        self.real(
            &format!("{base}.silence.min_duration_s"),
            silence.min_duration_s,
            0.1,
            3600.0,
        );
        self.real(
            &format!("{base}.loudness.target_lufs"),
            loudness.target_lufs,
            -70.0,
            0.0,
        );
        self.real(
            &format!("{base}.loudness.tolerance_lu"),
            loudness.tolerance_lu,
            0.5,
            40.0,
        );
        self.real(
            &format!("{base}.loudness.min_duration_s"),
            loudness.min_duration_s,
            1.0,
            3600.0,
        );
    }

    fn stream_quality(&mut self, base: &str, q: &crate::model::StreamQuality) {
        let base = format!("{base}.quality");
        self.quality_checks(
            &base,
            q.keyframe_interval_s,
            &q.black,
            &q.freeze,
            &q.silence,
            &q.loudness,
        );
        if let Some(pid) = q.video_pid {
            self.range(&format!("{base}.video_pid"), pid.into(), 16, 8190);
        }
        for (k, pid) in q.audio_pids.iter().enumerate() {
            self.range(&format!("{base}.audio_pids[{k}]"), (*pid).into(), 16, 8190);
            if q.audio_pids[..k].contains(pid) {
                self.error(&format!("{base}.audio_pids[{k}]"), "duplicate PID");
            }
        }
        for (k, lang) in q.audio_languages.iter().enumerate() {
            if lang.len() != 3 || !lang.bytes().all(|b| b.is_ascii_lowercase()) {
                self.error(
                    &format!("{base}.audio_languages[{k}]"),
                    "must be a three-letter lowercase ISO 639 code, for example `deu`",
                );
            }
        }
    }

    fn secret(&mut self, path: &str, secret: &Secret) {
        match secret.kind() {
            SecretKind::Literal => {}
            SecretKind::Invalid => self.error(
                path,
                "invalid reference, use the form ${env:NAME} where NAME consists of letters, digits and _",
            ),
            SecretKind::Env(name) => {
                if std::env::var_os(name).is_none() {
                    self.warn(path, format!("environment variable {name} is not set"));
                }
            }
        }
    }

    fn config(&mut self, c: &Config) {
        if c.version != SCHEMA_VERSION {
            self.error(
                "version",
                format!(
                    "schema version {} is not supported, expected {SCHEMA_VERSION}",
                    c.version
                ),
            );
        }
        self.hook_index(c);
        self.settings(c);
        self.http(c);
        self.drm(c);
        self.auth(c);
        self.logging(c);
        self.monitoring(c);
        self.epg(c);
        self.adapters(c);
        self.adapter_descrambles(c);
        self.softcams(c);
        self.transcoder_index(c);
        self.link_upstream_index(c);
        self.hooks(c);
        self.streams(c);
        self.provisioning(c);
        self.stream_references(c);
        self.multiplexes(c);
        self.ui(c);
        self.known_clients(c);
        self.known_players(c);
        self.geoip(c);
        self.outputs_across_streams(c);
        self.srt_shared(c);
        self.cas_systems(c);
        self.scrambles(c);
        self.rtmp(c);
        self.rtsp(c);
        self.webrtc(c);
        self.transcoding(c);
        self.capture_inputs(c);
        self.ladders(c);
        self.av1_outputs(c);
        self.cluster(c);
        self.aligns(c);
        self.link(c);
        self.nodes(c);
        self.dvr(c);
    }

    fn settings(&mut self, c: &Config) {
        let s = &c.settings;
        if let Some(threads) = s.threads {
            self.min("settings.threads", threads, 1);
        }
        self.range("settings.flush_ms", s.flush_ms.into(), 1, 1000);
        self.range("settings.udp_flush_ms", s.udp_flush_ms.into(), 0, 100);
        self.range("settings.udp_read_ms", s.udp_read_ms.into(), 0, 20);
        self.range("settings.http_flush_ms", s.http_flush_ms.into(), 0, 100);
        self.range(
            "settings.net.busy_poll_us",
            s.net.busy_poll_us.into(),
            0,
            100_000,
        );
        self.min("settings.source_bus_chunks", s.source_bus_chunks, 16);
        self.min("settings.stream_bus_chunks", s.stream_bus_chunks, 16);
        self.min("settings.preview_concurrency", s.preview_concurrency, 1);
        if s.ffmpeg_path.as_deref().is_some_and(str::is_empty) {
            self.error("settings.ffmpeg_path", "must not be empty");
        }
        let f = &s.failover;
        self.min("settings.failover.down_after_s", f.down_after_s, 1);
        self.range(
            "settings.failover.low_bitrate_percent",
            f.low_bitrate_percent.into(),
            1,
            99,
        );
        self.min("settings.failover.low_bitrate_s", f.low_bitrate_s, 1);
        if let Some(v) = f.no_data_after_ms {
            self.range("settings.failover.no_data_after_ms", v.into(), 200, 30_000);
        }
        self.range(
            "settings.failover.switch_settle_ms",
            f.switch_settle_ms.into(),
            0,
            10_000,
        );
        self.range(
            "settings.failover.switch_max_wait_s",
            f.switch_max_wait_s.into(),
            1,
            60,
        );
        self.fail_on("settings.failover.fail_on", &f.fail_on);
        let q = &s.quality;
        self.quality_checks(
            "settings.quality",
            q.keyframe_interval_s,
            &q.black,
            &q.freeze,
            &q.silence,
            &q.loudness,
        );
    }

    fn fail_on(&mut self, path: &str, list: &[crate::model::FailOn]) {
        if list.is_empty() {
            self.error(path, "at least one condition is required");
        }
        for (k, item) in list.iter().enumerate() {
            if list[..k].contains(item) {
                self.error(&format!("{path}[{k}]"), "duplicate condition");
            }
        }
    }

    fn http(&mut self, c: &Config) {
        let listeners = &c.http.listeners;
        for (i, l) in listeners.iter().enumerate() {
            let base = format!("http.listeners[{i}]");
            if l.roles.is_empty() {
                self.error(&format!("{base}.roles"), "at least one role is required");
            }
            if let Some(tls) = &l.tls {
                if tls.cert.is_empty() {
                    self.error(&format!("{base}.tls.cert"), "must not be empty");
                }
                if tls.key.is_empty() {
                    self.error(&format!("{base}.tls.key"), "must not be empty");
                }
                if let Some(acme) = &tls.acme {
                    self.tls_acme(&format!("{base}.tls.acme"), acme);
                    if !tls.cert.is_empty() && tls.cert == tls.key {
                        self.error(
                            &format!("{base}.tls.key"),
                            "cert and key must be different files",
                        );
                    }
                }
            }
            if let Some(j) = listeners[..i]
                .iter()
                .position(|o| binds_overlap(o.bind, l.bind))
            {
                self.error(
                    &format!("{base}.bind"),
                    format!(
                        "address {} conflicts with http.listeners[{j}] ({})",
                        l.bind, listeners[j].bind
                    ),
                );
            }
        }
        if !listeners
            .iter()
            .any(|l| l.roles.contains(&ListenerRole::Api))
        {
            self.warn(
                "http.listeners",
                "no listener with the api role: the API and the dashboard are unreachable",
            );
        }
    }

    fn tls_acme(&mut self, base: &str, acme: &crate::model::TlsAcme) {
        if acme.domains.is_empty() {
            self.error(
                &format!("{base}.domains"),
                "at least one domain is required",
            );
        }
        for (k, d) in acme.domains.iter().enumerate() {
            if let Some(problem) = crate::model::TlsAcme::domain_problem(d) {
                self.error(&format!("{base}.domains[{k}]"), format!("{d}: {problem}"));
            } else if acme.domains[..k].contains(d) {
                self.error(&format!("{base}.domains[{k}]"), "duplicate domain");
            }
        }
        if acme.domains.len() > 100 {
            self.error(
                &format!("{base}.domains"),
                "at most 100 domains per certificate",
            );
        }
        let email = acme.email.trim();
        let plausible = email
            .split_once('@')
            .is_some_and(|(user, host)| !user.is_empty() && host.contains('.'))
            && !email.contains(char::is_whitespace);
        if !plausible {
            self.error(
                &format!("{base}.email"),
                "an e-mail address is required for the ACME account",
            );
        }
        if let Some(dir) = &acme.directory {
            if !(dir.starts_with("https://") || dir.starts_with("http://")) {
                self.error(
                    &format!("{base}.directory"),
                    "must be an http(s):// URL of an ACME directory",
                );
            } else if dir.starts_with("http://") {
                self.warn(
                    &format!("{base}.directory"),
                    "plain http:// to the ACME server: only for a local test CA",
                );
            }
            if acme.staging {
                self.warn(
                    &format!("{base}.staging"),
                    "ignored: directory names the CA",
                );
            }
        }
    }

    fn auth(&mut self, c: &Config) {
        let a = &c.auth;
        self.min("auth.session_ttl_s", a.session_ttl_s, 1);
        self.min("auth.login_rate_limit", a.login_rate_limit, 1);
        self.range("auth.remember_days", u64::from(a.remember_days), 0, 365);
        self.stream_ids = c.streams.iter().map(|s| s.id.clone()).collect();
        self.backends(&a.backends);
        self.play_policy("auth.play", &a.play);
        self.publish_policy("auth.publish", &a.publish);

        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, u) in c.users.iter().enumerate() {
            let base = format!("users[{i}]");
            if u.name.is_empty() {
                self.error(&format!("{base}.name"), "must not be empty");
            } else if let Some(first) = seen.insert(&u.name, i) {
                self.error(
                    &format!("{base}.name"),
                    format!("username {:?} also appears in users[{first}]", u.name),
                );
            }
            if !is_argon2id_hash(&u.password_hash) {
                self.error(
                    &format!("{base}.password_hash"),
                    "not a valid argon2id hash, create one with `gammity hash-password`",
                );
            }
            if let Some(totp) = &u.totp {
                match totp.secret.kind() {
                    crate::SecretKind::Literal => {
                        if crate::base32::decode(totp.secret.raw())
                            .is_none_or(|key| key.len() < crate::base32::MIN_TOTP_KEY)
                        {
                            self.error(
                                &format!("{base}.totp.secret"),
                                "must be base32 (RFC 4648) of at least 16 bytes",
                            );
                        }
                    }
                    crate::SecretKind::Env(_) => {}
                    crate::SecretKind::Invalid => self.error(
                        &format!("{base}.totp.secret"),
                        crate::SecretError::InvalidReference.to_string(),
                    ),
                }
                for (j, code) in totp.recovery_codes.iter().enumerate() {
                    if code.len() != 64 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
                        self.error(
                            &format!("{base}.totp.recovery_codes[{j}]"),
                            "must be a SHA-256 of 64 hexadecimal characters",
                        );
                    }
                }
            }
        }

        // Users who must set up 2FA store it in the config: impossible while it is read-only.
        if !c.settings.config_writable {
            let missing: Vec<&str> = c
                .users
                .iter()
                .filter(|u| {
                    u.enabled
                        && u.totp.is_none()
                        && u.role != crate::model::Role::Stream
                        && a.require_2fa.applies_to(u.role)
                })
                .map(|u| u.name.as_str())
                .collect();
            if !missing.is_empty() {
                self.warn(
                    "auth.require_2fa",
                    format!(
                        "the configuration is read-only (settings.config_writable: false), so \
                         these users cannot set up the two-factor authentication they need and \
                         can only log in to set it up: {}",
                        missing.join(", ")
                    ),
                );
            }
        }

        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, t) in c.api_tokens.iter().enumerate() {
            let base = format!("api_tokens[{i}]");
            if t.name.is_empty() {
                self.error(&format!("{base}.name"), "must not be empty");
            } else if let Some(first) = seen.insert(&t.name, i) {
                self.error(
                    &format!("{base}.name"),
                    format!(
                        "token name {:?} also appears in api_tokens[{first}]",
                        t.name
                    ),
                );
            }
            if t.token_hash.len() != 64 || !t.token_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                self.error(
                    &format!("{base}.token_hash"),
                    "must be a SHA-256 of 64 hexadecimal characters",
                );
            }
        }
    }

    fn backends(&mut self, backends: &[AuthBackend]) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, b) in backends.iter().enumerate() {
            let base = format!("auth.backends[{i}]");
            if !valid_id(b.id()) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(b.id(), i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "backend id {:?} also appears in auth.backends[{first}]",
                        b.id()
                    ),
                );
            }
            match b {
                AuthBackend::Http(h) => self.http_backend(&base, h),
                AuthBackend::Static(s) => self.static_backend(&base, s),
                AuthBackend::Signed(s) => self.signed_backend(&base, s),
            }
        }
        self.backend_ids = backends.iter().map(|b| b.id().to_owned()).collect();
    }

    fn http_backend(&mut self, base: &str, h: &HttpAuthBackend) {
        if !is_http_url(&h.url) {
            self.error(&format!("{base}.url"), URL_RULE);
        }
        self.range(
            &format!("{base}.timeout_ms"),
            h.timeout_ms.into(),
            1,
            60_000,
        );
        self.range(
            &format!("{base}.max_concurrency"),
            h.max_concurrency.into(),
            1,
            1024,
        );
        for (name, value) in &h.headers {
            let path = format!("{base}.headers.{name}");
            let valid_name = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
            if !valid_name {
                self.error(&path, "not a valid HTTP header name");
            }
            self.secret(&path, value);
        }
        if h.on_error == crate::model::AuthOnError::Allow {
            self.warn(
                &format!("{base}.on_error"),
                "\"allow\" admits every client while the backend is down",
            );
        }
        if h.recheck_s > 0 && h.recheck_s < 5 {
            self.warn(
                &format!("{base}.recheck_s"),
                "re-checks more often than every 5 s ask the backend for every session that often",
            );
        }
    }

    fn static_backend(&mut self, base: &str, s: &StaticAuthBackend) {
        let mut grants = Vec::new();
        for (i, t) in s.tokens.iter().enumerate() {
            let tbase = format!("{base}.tokens[{i}]");
            self.secret(&format!("{tbase}.token"), &t.token);
            if t.token.literal().is_some_and(str::is_empty) {
                self.error(&format!("{tbase}.token"), "must not be empty");
            }
            grants.push((tbase, &t.streams));
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, u) in s.users.iter().enumerate() {
            let ubase = format!("{base}.users[{i}]");
            if u.name.is_empty() {
                self.error(&format!("{ubase}.name"), "must not be empty");
            } else if let Some(first) = seen.insert(&u.name, i) {
                self.error(
                    &format!("{ubase}.name"),
                    format!("user {:?} also appears in {base}.users[{first}]", u.name),
                );
            }
            if let Some(password) = &u.password {
                self.secret(&format!("{ubase}.password"), password);
                if password.literal().is_some_and(str::is_empty) {
                    self.error(&format!("{ubase}.password"), "must not be empty");
                }
            }
            grants.push((ubase, &u.streams));
        }
        for (path, streams) in grants {
            for stream in streams {
                if !self.stream_ids.iter().any(|id| id == stream) {
                    let message = self.unknown_stream(stream);
                    self.warn(&format!("{path}.streams"), message);
                }
            }
        }
    }

    /// Checks the `backend` reference of a policy.
    fn policy_backend(&mut self, base: &str, p: &PlayPolicy) {
        if let Some(id) = &p.backend
            && !self.backend_ids.iter().any(|b| b == id)
        {
            let ids: Vec<&str> = self.backend_ids.iter().map(String::as_str).collect();
            let message =
                unknown_reference(id, "an access backend", "Settings \u{2192} Access", &ids);
            self.error(&format!("{base}.backend"), message);
        }
    }

    /// A policy for SRT and RTMP publishers: only `allow` and `backend` apply.
    fn publish_policy(&mut self, base: &str, p: &PlayPolicy) {
        self.play_policy(base, p);
        if p.require != PlayRequire::None {
            self.warn(
                &format!("{base}.require"),
                "is not enforced for publishers: use allow or a backend",
            );
        }
    }

    fn play_policy(&mut self, base: &str, p: &PlayPolicy) {
        self.policy_backend(base, p);
    }

    fn logging(&mut self, c: &Config) {
        self.min("logging.ring_size", c.logging.ring_size, 1);
        if let Some(file) = &c.logging.file {
            if file.path.is_empty() {
                self.error("logging.file.path", "must not be empty");
            }
            self.min("logging.file.max_size_mb", file.max_size_mb, 1);
        }
        if let Some(syslog) = &c.logging.syslog {
            if let Err(e) = syslog.target() {
                self.error("logging.syslog.address", e);
            }
            if syslog.app_name.is_empty()
                || syslog.app_name.len() > 48
                || !syslog.app_name.chars().all(|ch| ch.is_ascii_graphic())
            {
                self.error(
                    "logging.syslog.app_name",
                    "must be 1 to 48 printable ASCII characters without spaces",
                );
            }
        }
    }

    /// `category`, `logo` and `tvg_id` end up in M3U playlists.
    fn playlist_fields(&mut self, base: &str, s: &Stream) {
        let text_ok = |v: &str| {
            !v.is_empty() && v.len() <= 200 && !v.chars().any(|c| c.is_control() || c == '"')
        };
        for (name, value) in [("category", &s.category), ("tvg_id", &s.tvg_id)] {
            if let Some(v) = value
                && !text_ok(v)
            {
                self.error(
                    &format!("{base}.{name}"),
                    "must be 1 to 200 characters of single-line text without double quotes",
                );
            }
        }
        if let Some(logo) = &s.logo
            && (!is_http_url(logo) || logo.len() > 2048 || logo.contains('"'))
        {
            self.error(&format!("{base}.logo"), URL_RULE);
        }
    }

    fn epg(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, s) in c.epg.sources.iter().enumerate() {
            let base = format!("epg.sources[{i}]");
            if !valid_id(&s.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&s.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("id {:?} also appears in epg.sources[{first}]", s.id),
                );
            }
            if s.link.is_some() {
                self.error(
                    &format!("{base}.link"),
                    "is set by the gammity link for the guide of an upstream and cannot be configured",
                );
            }
            match s.kind {
                EpgSourceType::Xmltv => self.xmltv_source(&base, s),
                EpgSourceType::Eit => self.eit_source(c, &base, s),
                EpgSourceType::Hook => self.hook_source(&base, s),
            }
            self.id_map(&format!("{base}.id_map"), &s.id_map);
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, e) in c.epg.exports.iter().enumerate() {
            let base = format!("epg.exports[{i}]");
            if !valid_id(&e.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&e.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("id {:?} also appears in epg.exports[{first}]", e.id),
                );
            }
            self.epg_export(c, &base, e);
        }
        self.id_map("epg.id_map", &c.epg.id_map);
        self.epg_defaults("epg.defaults", &c.epg.defaults);
    }

    fn xmltv_source(&mut self, base: &str, s: &EpgSource) {
        match (&s.url, &s.path) {
            (Some(_), Some(_)) => self.error(base, "url and path are mutually exclusive"),
            (None, None) => self.error(base, "specify a url or a path"),
            (Some(url), None) => {
                if !is_http_url(url) {
                    self.error(&format!("{base}.url"), URL_RULE);
                }
            }
            (None, Some(path)) => {
                if path.is_empty() {
                    self.error(&format!("{base}.path"), "must not be empty");
                }
            }
        }
        self.range(
            &format!("{base}.refresh_s"),
            s.refresh_s.into(),
            60,
            u64::MAX,
        );
        self.min(&format!("{base}.timeout_s"), s.timeout_s, 1);
        if s.timezone.as_deref().is_some_and(str::is_empty) {
            self.error(&format!("{base}.timezone"), "must not be empty");
        }
        let eit_only = [
            ("stream", s.stream.is_some()),
            ("adapter", s.adapter.is_some()),
            ("input", s.input.is_some()),
            ("tables", s.tables.is_some()),
            ("services", s.services.is_some()),
            ("schedule", s.schedule.is_some()),
            ("days", s.days.is_some()),
        ];
        for (name, set) in eit_only {
            if set {
                self.error(
                    &format!("{base}.{name}"),
                    "only valid for sources of type \"eit\"",
                );
            }
        }
        self.no_hook_keys(base, s);
    }

    fn eit_source(&mut self, c: &Config, base: &str, s: &EpgSource) {
        for (name, set) in [("url", s.url.is_some()), ("path", s.path.is_some())] {
            if set {
                self.error(
                    &format!("{base}.{name}"),
                    "only valid for sources of type \"xmltv\"",
                );
            }
        }
        if s.timezone.is_some() {
            self.error(
                &format!("{base}.timezone"),
                "only valid for sources of type \"xmltv\"",
            );
        }
        self.no_hook_keys(base, s);
        match (s.stream.as_deref(), s.adapter.as_deref()) {
            (None, None) => self.error(
                &format!("{base}.stream"),
                "specify the stream (or the adapter) to read the EIT from",
            ),
            (Some(_), Some(_)) => self.error(
                &format!("{base}.adapter"),
                "give either a stream or an adapter, not both",
            ),
            (None, Some(adapter_id)) => match c.adapters.iter().find(|a| a.id == adapter_id) {
                None => {
                    let ids: Vec<&str> = c.adapters.iter().map(|a| a.id.as_str()).collect();
                    self.error(
                        &format!("{base}.adapter"),
                        unknown_reference(adapter_id, "a DVB adapter", "Adapters", &ids),
                    );
                }
                Some(a) if !a.enabled => self.warn(
                    &format!("{base}.adapter"),
                    format!("adapter {adapter_id:?} is disabled; the source stays empty"),
                ),
                Some(_) => {}
            },
            (Some(stream_id), None) => match c.stream(stream_id) {
                None => {
                    let message = self.unknown_stream(stream_id);
                    self.error(&format!("{base}.stream"), message);
                }
                Some(stream) => {
                    if !stream.enabled {
                        self.warn(
                            &format!("{base}.stream"),
                            format!("stream {stream_id:?} is disabled; the source stays empty"),
                        );
                    }
                    // The inputs of a stream transcoded inline are those of its source part
                    // (AD-75), where the EIT is collected.
                    let inputs = c
                        .stream(&crate::inline::part_id(stream_id, crate::inline::SOURCE))
                        .unwrap_or(stream);
                    if let Some(input) = &s.input
                        && !inputs.inputs.iter().any(|i| i.id() == input)
                    {
                        self.error(
                            &format!("{base}.input"),
                            format!("stream {stream_id:?} has no input {input:?}"),
                        );
                    }
                }
            },
        }
        if s.input.is_some() && s.stream.is_none() {
            self.error(&format!("{base}.input"), "needs a stream");
        }
        if let Some(days) = s.days {
            self.range(&format!("{base}.days"), days.into(), 1, 14);
        }
        if let Some(EpgServices::List(list)) = &s.services
            && list.is_empty()
        {
            self.error(
                &format!("{base}.services"),
                "must be \"all\" or a non-empty list of service ids",
            );
        }
    }

    fn epg_export(&mut self, c: &Config, base: &str, e: &EpgExport) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (j, id) in e.sources.iter().enumerate() {
            if !c.epg.sources.iter().any(|s| &s.id == id) {
                let ids: Vec<&str> = c.epg.sources.iter().map(|s| s.id.as_str()).collect();
                self.error(
                    &format!("{base}.sources[{j}]"),
                    unknown_epg_source("epg.exports[].sources", id, &ids),
                );
            }
            if let Some(first) = seen.insert(id, j) {
                self.error(
                    &format!("{base}.sources[{j}]"),
                    format!("source {id:?} also appears in {base}.sources[{first}]"),
                );
            }
        }
        if let EpgChannels::List(list) = &e.channels {
            if list.is_empty() {
                self.error(
                    &format!("{base}.channels"),
                    "must be \"all\" or a non-empty list of channel ids",
                );
            }
            if list.iter().any(String::is_empty) {
                self.error(&format!("{base}.channels"), "channel ids must not be empty");
            }
        }
        if let Some(template) = &e.channel_id {
            if let Some(problem) = channel_id_template_problem(template) {
                self.error(&format!("{base}.channel_id"), problem);
            } else if !template.contains('{') && !selects_single_service(c, e) {
                self.warn(
                    &format!("{base}.channel_id"),
                    "has no placeholder: every EIT channel gets the same id and only the first is exported",
                );
            }
        }
        self.id_map(&format!("{base}.id_map"), &e.id_map);
        self.range(&format!("{base}.days"), e.days.into(), 1, 14);
        self.min(&format!("{base}.write_interval_s"), e.write_interval_s, 1);
        if e.file.as_deref().is_some_and(str::is_empty) {
            self.error(&format!("{base}.file"), "must not be empty");
        }
        if let Some(file) = e.file.as_deref().filter(|f| !f.is_empty())
            && let Some(first) = c
                .epg
                .exports
                .iter()
                .find(|o| o.file.as_deref() == Some(file))
            && first.id != e.id
        {
            self.error(
                &format!("{base}.file"),
                format!("{file:?} is also the file of export {:?}", first.id),
            );
        }
        if e.file.is_none() && !e.http {
            self.warn(
                base,
                "has neither a file nor http: the export is only available through the API",
            );
        }
    }

    fn id_map(&mut self, base: &str, map: &BTreeMap<String, String>) {
        let mut targets: HashMap<&str, &str> = HashMap::new();
        for (from, to) in map {
            if from.is_empty() || to.is_empty() {
                self.error(
                    &format!("{base}[{from:?}]"),
                    "channel ids in an id_map must not be empty",
                );
            } else if let Some(first) = targets.insert(to, from) {
                self.error(
                    &format!("{base}[{from:?}]"),
                    format!(
                        "{from:?} and {first:?} are both replaced by {to:?}: two channels cannot share an id"
                    ),
                );
            }
        }
    }

    fn epg_defaults(&mut self, base: &str, d: &EpgDefaults) {
        if let Some(lang) = &d.language {
            self.lang(&format!("{base}.language"), lang);
        }
        if let Some(days) = d.schedule_days {
            self.range(&format!("{base}.schedule_days"), days.into(), 1, 14);
        }
        if let Some(rate) = d.max_bitrate_kbps {
            self.min(&format!("{base}.max_bitrate_kbps"), rate, 1);
        }
    }

    fn lang(&mut self, path: &str, lang: &str) {
        if !is_lang(lang) {
            self.error(
                path,
                "must be a language code of 3 lowercase letters (ISO 639-2), for example nld",
            );
        }
    }

    fn streams(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, s) in c.streams.iter().enumerate() {
            let base = format!("streams[{i}]");
            if !valid_id(&s.id) && !self.internal_ids.contains(&s.id) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(&s.id, i) {
                self.error(
                    &format!("{base}.id"),
                    format!("stream id {:?} also appears in streams[{first}]", s.id),
                );
            }
            self.stream(c, &base, s);
        }
    }

    fn stream(&mut self, c: &Config, base: &str, s: &Stream) {
        if let Some(cluster) = &s.cluster {
            let path = format!("{base}.cluster.filter");
            self.component_filter(&path, &cluster.filter, false);
            if c.cluster.is_none() && !cluster.filter.is_empty() {
                self.warn(
                    &path,
                    "this server is not a cluster node: the filter takes effect for intra-cluster replication only",
                );
            }
        }
        if let Some(od) = &s.on_demand {
            self.min(
                &format!("{base}.on_demand.idle_timeout_s"),
                od.idle_timeout_s,
                1,
            );
            // An output that pushes data to a destination would make the stream run (and use
            // its source) for nobody; only outputs that wait for clients fit.
            for (k, o) in s.outputs.iter().enumerate() {
                let kind = match o {
                    Output::Udp(_) => "udp",
                    Output::Srt(srt) if srt.mode == SrtMode::Caller => "srt caller",
                    Output::Rtmp(r) if r.mode == RtmpOutputMode::Push => "rtmp",
                    Output::HttpPush(_) => "http_push",
                    Output::Hls(h) if h.push.is_some() => "hls push",
                    Output::Dash(d) if d.push.is_some() => "dash push",
                    _ => continue,
                };
                if o.enabled() {
                    self.error(
                        &format!("{base}.outputs[{k}]"),
                        format!(
                            "a {kind} output pushes data and cannot be combined with on_demand; \
                             disable it or remove on_demand"
                        ),
                    );
                }
            }
        }
        self.playlist_fields(base, s);
        self.stream_image(base, s);

        if s.enabled && s.inputs.is_empty() && crate::fallback::resolve(c, s).input_id.is_none() {
            self.warn(
                &format!("{base}.inputs"),
                "has no input: it is off air unless a fallback applies",
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (j, input) in s.inputs.iter().enumerate() {
            let ibase = format!("{base}.inputs[{j}]");
            if !valid_id(input.id()) {
                self.error(&format!("{ibase}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(input.id(), j) {
                self.error(
                    &format!("{ibase}.id"),
                    format!(
                        "input id {:?} also appears in {base}.inputs[{first}]",
                        input.id()
                    ),
                );
            }
            if let Some(pnr) = input.pnr() {
                self.min(&format!("{ibase}.pnr"), pnr, 1);
            }
            if let Some(t) = input.timeout_s() {
                self.min(&format!("{ibase}.timeout_s"), t, 1);
            }
            if let Some(p) = input.priority() {
                self.min(&format!("{ibase}.priority"), p, 1);
            }
            self.input(&ibase, input);
            self.input_descramble(c, &ibase, input, s);
            if let Some(stable) = input.stable() {
                self.stable(&format!("{ibase}.stable"), input, stable, s);
            }
        }

        if s.enabled && s.whole_transponder_rebuilt() {
            self.warn(
                &format!("{base}.processing.psi.mode"),
                "a dvb input without pnr is the whole transponder, but this stream rebuilds its PSI \
                 (psi.mode \"regenerate\", or other settings need it), so the output carries only \
                 the first program: set pnr on the input, or use psi.mode \"passthrough\" without \
                 those settings",
            );
        }

        if let Some(t) = s.backup.down_after_s {
            self.min(&format!("{base}.backup.down_after_s"), t, 1);
        }
        if let Some(v) = s.backup.low_bitrate_percent {
            self.range(
                &format!("{base}.backup.low_bitrate_percent"),
                v.into(),
                1,
                99,
            );
        }
        if let Some(v) = s.backup.no_data_after_ms {
            self.range(
                &format!("{base}.backup.no_data_after_ms"),
                v.into(),
                200,
                30_000,
            );
        }
        if let Some(v) = s.backup.low_bitrate_s {
            self.min(&format!("{base}.backup.low_bitrate_s"), v, 1);
        }
        if let Some(v) = s.backup.switch_settle_ms {
            self.range(
                &format!("{base}.backup.switch_settle_ms"),
                v.into(),
                0,
                10_000,
            );
        }
        if let Some(v) = s.backup.switch_max_wait_s {
            self.range(&format!("{base}.backup.switch_max_wait_s"), v.into(), 1, 60);
        }
        if let Some(list) = &s.backup.fail_on {
            self.fail_on(&format!("{base}.backup.fail_on"), list);
        }

        self.backup_select(base, s);
        self.scte35_decide(base, s);
        self.processing(base, &s.processing);
        self.stream_custom_tables(base, s);
        self.stream_quality(base, &s.quality);
        if s.scramble.is_some() && s.quality.resolve(&c.settings.quality).is_some() {
            self.warn(
                &format!("{base}.quality"),
                "a scrambled stream cannot be checked; quality monitoring stays off for it",
            );
        }

        if let Some(epg) = &s.epg {
            self.stream_epg(c, &format!("{base}.epg"), epg);
        }

        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (j, output) in s.outputs.iter().enumerate() {
            let obase = format!("{base}.outputs[{j}]");
            if !valid_id(output.id()) {
                self.error(&format!("{obase}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(output.id(), j) {
                self.error(
                    &format!("{obase}.id"),
                    format!(
                        "output id {:?} also appears in {base}.outputs[{first}]",
                        output.id()
                    ),
                );
            }
            self.output(&obase, &s.id, output);
            if let Output::Preview(o) = output
                && o.source == PreviewSource::Link
                && !s.inputs.iter().any(|i| matches!(i, Input::Gammity(_)))
            {
                self.error(
                    &format!("{obase}.source"),
                    "\"link\" relays the picture of the gammity upstream: the stream needs a \
                     `gammity` input",
                );
            }
            self.output_drm(c, &obase, output);
            if let Output::Hls(o) = output
                && let Some(e) = &o.encryption
            {
                self.hls_encryption(c, &format!("{obase}.encryption"));
                if let Some(ks) = &e.keyserver {
                    self.hls_key_server(&format!("{obase}.encryption.keyserver"), ks, e.rotate_s);
                }
            }
        }
        self.drm_siblings(base, s);

        if let Some(play) = &s.play {
            self.play_policy(&format!("{base}.play"), play);
        }
    }

    /// `low_latency` of an HLS output (AD-28): the part length, its relation to the segment
    /// length, and what it cannot be combined with (encryption, AD-25). Both containers
    /// have parts (fMP4: one CMAF chunk per part and track).
    fn hls_low_latency(&mut self, base: &str, o: &HlsOutput, ll: &HlsLowLatency) {
        let path = format!("{base}.low_latency.part_ms");
        let part_ms = u64::from(ll.part_ms);
        if !(200..=2000).contains(&part_ms) {
            self.range(&path, part_ms, 200, 2000);
        } else if o.segment_s >= 1 && part_ms * 2 > u64::from(o.segment_s) * 1000 {
            self.error(
                &path,
                format!(
                    "must be at most half of segment_s ({} ms), so a segment has at least two parts",
                    u64::from(o.segment_s) * 500
                ),
            );
        }
        if o.encryption.is_some() {
            self.error(
                &format!("{base}.low_latency"),
                "cannot be combined with encryption: parts are not encrypted; remove one of them",
            );
        }
    }

    /// An HLS output with `encryption` (AD-25, AD-27). The combination with `low_latency` is
    /// an error (see [`Self::hls_low_latency`]).
    fn hls_encryption(&mut self, c: &Config, path: &str) {
        let tls_play = c
            .http
            .listeners
            .iter()
            .any(|l| l.tls.is_some() && l.roles.contains(&ListenerRole::Play));
        if !tls_play {
            self.warn(
                path,
                "no HTTPS listener has the play role: the AES-128 keys travel in clear text",
            );
        }
    }

    fn stream_epg(&mut self, c: &Config, base: &str, epg: &StreamEpg) {
        if !c.epg.sources.iter().any(|s| s.id == epg.source) {
            let ids: Vec<&str> = c.epg.sources.iter().map(|s| s.id.as_str()).collect();
            self.error(
                &format!("{base}.source"),
                unknown_epg_source("epg.source", &epg.source, &ids),
            );
        }
        if epg.channel.is_empty() {
            self.error(&format!("{base}.channel"), "must not be empty");
        }
        if let Some(id) = &epg.xmltv_id {
            if id.is_empty() {
                self.error(&format!("{base}.xmltv_id"), "must not be empty");
            } else if let Some(first) = c.streams.iter().find(|other| {
                other.epg.as_ref().is_some_and(|e| {
                    e.xmltv_id.as_deref() == Some(id.as_str()) && !std::ptr::eq(e, epg)
                })
            }) {
                self.error(
                    &format!("{base}.xmltv_id"),
                    format!(
                        "{id:?} is also the xmltv_id of stream {:?}: two channels cannot share an id",
                        first.id
                    ),
                );
            }
        }
        if let Some(lang) = &epg.language {
            self.lang(&format!("{base}.language"), lang);
        }
        if let Some(days) = epg.schedule_days {
            self.range(&format!("{base}.schedule_days"), days.into(), 1, 14);
        }
        if let Some(rate) = epg.max_bitrate_kbps {
            self.min(&format!("{base}.max_bitrate_kbps"), rate, 1);
        }
    }

    fn input(&mut self, base: &str, input: &Input) {
        if let Some(t2mi) = input.t2mi() {
            self.t2mi(&format!("{base}.t2mi"), t2mi);
        }
        match input {
            Input::Udp(i) => self.udp_input(base, i),
            Input::Http(i) => self.http_input(base, i),
            Input::Hls(i) => self.hls_input(base, i),
            Input::Srt(i) => self.srt_input(base, i),
            Input::Rist(i) => self.rist_input(base, i),
            Input::Rtsp(i) => self.rtsp_input(base, i),
            // Checked with the RTMP server, see `rtmp`.
            Input::Rtmp(_) => {}
            Input::File(i) => self.file_input(base, i),
            Input::Pcap(i) => self.pcap_input(base, i),
            Input::Dvb(i) => self.dvb_input(base, i),
            Input::Image(i) => self.image_input(base, i),
            Input::Transcode(i) => self.transcode_input(base, i),
            // Checked together with the other capture inputs, see `capture_inputs`.
            Input::Capture(_) => {}
            Input::Gammity(i) => self.gammity_input(base, i),
            // Made by the lowering from an input checked where the operator wrote it (AD-75a).
            Input::Fallback(_) => {}
            // Checked with the other references between streams, see `stream_references`.
            Input::Stream(_) => {}
        }
        self.input_resolve(base, input);
    }

    /// The `stable` block of an input of stream `s`.
    fn stable(&mut self, base: &str, input: &Input, stable: &StableMode, s: &Stream) {
        self.range(&format!("{base}.delay_s"), stable.delay_s.into(), 10, 60);
        self.range(&format!("{base}.hold_s"), stable.hold_s.into(), 1, 60);
        self.range(
            &format!("{base}.max_bitrate_mbps"),
            stable.max_bitrate_mbps.into(),
            1,
            200,
        );
        if let Some(max) = stable.max_delay_s {
            if max <= stable.delay_s {
                self.error(
                    &format!("{base}.max_delay_s"),
                    "must be larger than delay_s",
                );
            } else {
                self.range(&format!("{base}.max_delay_s"), max.into(), 11, 300);
            }
        }
        for (k, id) in stable.redundant.iter().enumerate() {
            let path = format!("{base}.redundant[{k}]");
            if id == input.id() {
                self.error(&path, "an input cannot be redundant with itself");
            } else if stable.redundant[..k].contains(id) {
                self.error(&path, format!("{id:?} is listed twice"));
            } else {
                match s.inputs.iter().find(|i| i.id() == id) {
                    None => self.error(&path, format!("no input {id:?} in this stream")),
                    Some(other) if !matches!(other.kind(), "udp" | "http" | "hls" | "srt") => {
                        self.error(
                            &path,
                            format!(
                                "input {id:?} is of type {}: only udp, http, hls and srt inputs \
                                 can be merged",
                                other.kind()
                            ),
                        );
                    }
                    Some(other) if other.kind() == "udp" && other.enabled() => self.warn(
                        &path,
                        format!(
                            "udp input {id:?} is also enabled on its own: when both run, the \
                             same port is bound twice; set it to \"enabled\": false to use it \
                             for the merge only"
                        ),
                    ),
                    Some(_) => {}
                }
            }
        }
    }

    fn mirrors(&mut self, base: &str, mirrors: &[String]) {
        for (k, url) in mirrors.iter().enumerate() {
            if !is_http_url(url) {
                self.error(&format!("{base}.mirrors[{k}]"), URL_RULE);
            }
        }
    }

    fn udp_input(&mut self, base: &str, i: &UdpInput) {
        if let Some(source) = i.source {
            if !i.address.is_multicast() {
                self.error(
                    &format!("{base}.source"),
                    "a source address (SSM) is only allowed with a multicast address",
                );
            } else if source.is_ipv4() != i.address.is_ipv4() {
                self.error(
                    &format!("{base}.source"),
                    "source address and group must have the same IP version",
                );
            }
        }
        if i.port == 0 {
            self.error(&format!("{base}.port"), "port 0 is not allowed");
        }
        if let Some(kb) = i.socket_buffer_kb {
            self.min(&format!("{base}.socket_buffer_kb"), kb, 1);
        }
        if let Some(s) = i.igmp_renew_s {
            self.min(&format!("{base}.igmp_renew_s"), s, 1);
        }
    }

    fn http_input(&mut self, base: &str, i: &HttpInput) {
        if !is_http_url(&i.url) {
            self.error(&format!("{base}.url"), URL_RULE);
        }
        for (name, value) in &i.headers {
            self.secret(&format!("{base}.headers.{name}"), value);
        }
        self.min(&format!("{base}.connect_timeout_s"), i.connect_timeout_s, 1);
        self.mirrors(base, &i.mirrors);
    }

    fn hls_input(&mut self, base: &str, i: &HlsInput) {
        if !is_http_url(&i.url) {
            self.error(&format!("{base}.url"), URL_RULE);
        }
        for (name, value) in &i.headers {
            self.secret(&format!("{base}.headers.{name}"), value);
        }
        self.min(&format!("{base}.segment_timeout_s"), i.segment_timeout_s, 1);
        self.min(
            &format!("{base}.live_edge_segments"),
            i.live_edge_segments,
            1,
        );
        self.mirrors(base, &i.mirrors);
    }

    fn rtsp_input(&mut self, base: &str, i: &RtspInput) {
        let url = &i.url;
        let rest = url
            .strip_prefix("rtsp://")
            .or_else(|| url.strip_prefix("rtsps://"));
        let host_ok = rest.is_some_and(|r| {
            let authority = r.split(['/', '?', '#']).next().unwrap_or("");
            let host = authority.rsplit('@').next().unwrap_or("");
            !host.is_empty() && !host.starts_with(':')
        });
        if !host_ok || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            self.error(
                &format!("{base}.url"),
                "must be an rtsp:// or rtsps:// URL with a host",
            );
        }
        if let Some(password) = &i.password {
            self.secret(&format!("{base}.password"), password);
        }
        if let Some(user) = &i.username
            && (user.is_empty() || user.contains(['\r', '\n', ':']))
        {
            self.error(
                &format!("{base}.username"),
                "must not be empty or contain ':' or line breaks",
            );
        }
        if i.user_agent
            .as_deref()
            .is_some_and(|ua| ua.chars().any(char::is_control))
        {
            self.error(
                &format!("{base}.user_agent"),
                "must not contain control characters",
            );
        }
        if !i.tls_verify && !url.starts_with("rtsps://") {
            self.warn(
                &format!("{base}.tls_verify"),
                "is ignored: only relevant for rtsps:// URLs",
            );
        }
        if url.starts_with("rtsps://") && i.transport == RtspTransport::Udp {
            self.error(
                &format!("{base}.transport"),
                "rtsps:// needs transport \"tcp\" (plain RTP over UDP would bypass TLS)",
            );
        }
        self.min(&format!("{base}.connect_timeout_s"), i.connect_timeout_s, 1);
    }

    fn file_input(&mut self, base: &str, i: &FileInput) {
        if i.path.is_empty() {
            self.error(&format!("{base}.path"), "must not be empty");
        }
    }

    fn pcap_input(&mut self, base: &str, i: &PcapInput) {
        if i.path.trim().is_empty() {
            self.error(&format!("{base}.path"), "must not be empty");
        }
        if let Err(why) = i.flow_addr() {
            self.error(&format!("{base}.flow"), &why);
        }
    }

    fn srt_input(&mut self, base: &str, i: &SrtInput) {
        if let Some(publish) = &i.publish {
            self.publish_policy(&format!("{base}.publish"), publish);
            if i.mode != SrtMode::Listener {
                self.warn(
                    &format!("{base}.publish"),
                    "is ignored: only relevant when mode = \"listener\"",
                );
            }
        }
        self.srt_common(
            base,
            SrtCommon {
                mode: i.mode,
                host: i.host.as_deref(),
                port: i.port,
                passphrase: i.passphrase.as_ref(),
                pbkeylen: i.pbkeylen,
                connect_timeout_s: i.connect_timeout_s,
                shared: false,
                bonded: !i.paths.is_empty(),
            },
        );
        self.srt_bonding(
            base,
            &SrtBondingConfig {
                mode: i.mode,
                bonding: i.bonding,
                paths: &i.paths,
                host: i.host.as_deref(),
                port: i.port,
                interface: i.interface.as_deref(),
                shared: false,
            },
        );
        self.srt_ip_version(base, i.mode, i.ip_version, i.link_local);
        self.srt_packetfilter(base, i.packetfilter.as_deref());
        if let Some(s) = i.statsout_s {
            self.min(&format!("{base}.statsout_s"), s, 1);
        }
    }

    /// A `rist` input: the transport settings and the publish policy.
    fn rist_input(&mut self, base: &str, i: &crate::model::RistInput) {
        self.rist_link(base, &i.link());
        if let Some(publish) = &i.publish {
            self.publish_policy(&format!("{base}.publish"), publish);
            if !i
                .link()
                .paths()
                .any(|p| p.mode == crate::model::RistMode::Listener)
            {
                self.warn(
                    &format!("{base}.publish"),
                    "is ignored: only relevant for a listening path",
                );
            }
        }
    }

    /// A `rist` input or output: the transport settings (see `RistLink::check`).
    fn rist_link(&mut self, base: &str, link: &crate::model::RistLink<'_>) {
        if let Err(problem) = link.check() {
            self.error(base, problem);
        }
        if let Some(secret) = link.secret {
            self.secret(&format!("{base}.secret"), secret);
        }
        if let Some(password) = link.password {
            self.secret(&format!("{base}.password"), password);
        }
        for (k, user) in link.users.iter().enumerate() {
            self.secret(&format!("{base}.users[{k}].password"), &user.password);
        }
    }

    fn srt_common(&mut self, base: &str, c: SrtCommon<'_>) {
        if c.port == 0 && !c.shared && !c.bonded {
            self.error(&format!("{base}.port"), "port 0 is not allowed");
        }
        match (c.mode, c.host) {
            (SrtMode::Caller, None) if c.bonded => {}
            (SrtMode::Caller, None) => {
                self.error(
                    &format!("{base}.host"),
                    "is required when mode = \"caller\"",
                );
            }
            (_, Some(host)) if host.is_empty() || host.chars().any(char::is_whitespace) => {
                self.error(
                    &format!("{base}.host"),
                    "not a valid hostname or IP address",
                );
            }
            _ => {}
        }
        if let Some(pass) = c.passphrase {
            self.secret(&format!("{base}.passphrase"), pass);
            if let Some(literal) = pass.literal()
                && !(10..=79).contains(&literal.chars().count())
            {
                self.error(
                    &format!("{base}.passphrase"),
                    "must be between 10 and 79 characters long",
                );
            }
        }
        if let Some(len) = c.pbkeylen {
            if !matches!(len, 16 | 24 | 32) {
                self.error(&format!("{base}.pbkeylen"), "must be 16, 24 or 32");
            }
            if c.passphrase.is_none() {
                self.error(
                    &format!("{base}.pbkeylen"),
                    "is only allowed together with a passphrase",
                );
            }
        }
        self.min(&format!("{base}.connect_timeout_s"), c.connect_timeout_s, 1);
    }

    /// The `bonding` and `paths` of an SRT input or output.
    fn srt_bonding(&mut self, base: &str, c: &SrtBondingConfig<'_>) {
        let Some(mode) = c.bonding else {
            if !c.paths.is_empty() {
                self.error(
                    &format!("{base}.paths"),
                    "needs `bonding` (\"broadcast\" or \"backup\")",
                );
            }
            return;
        };
        if c.shared {
            self.error(
                &format!("{base}.bonding"),
                "is not possible on the shared SRT port: give the output a port of its own (shared: false)",
            );
            return;
        }
        if c.paths.len() < 2 {
            self.error(&format!("{base}.paths"), "bonding needs at least two paths");
        }
        if c.paths.len() > MAX_SRT_PATHS {
            self.error(
                &format!("{base}.paths"),
                format!("at most {MAX_SRT_PATHS} paths are allowed"),
            );
        }
        for (name, set) in [
            ("host", c.host.is_some()),
            ("port", c.port != 0),
            ("interface", c.interface.is_some()),
        ] {
            if set {
                self.error(
                    &format!("{base}.{name}"),
                    "is set per path with bonding: move it into `paths`",
                );
            }
        }
        for (k, path) in c.paths.iter().enumerate() {
            let at = format!("{base}.paths[{k}]");
            if path.port == 0 {
                self.error(&format!("{at}.port"), "port 0 is not allowed");
            }
            match (c.mode, path.host.as_deref()) {
                (SrtMode::Caller, None) => {
                    self.error(&format!("{at}.host"), "is required when mode = \"caller\"");
                }
                (_, Some(host)) if host.is_empty() || host.chars().any(char::is_whitespace) => {
                    self.error(&format!("{at}.host"), "not a valid hostname or IP address");
                }
                (SrtMode::Listener, Some(host))
                    if host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .parse::<std::net::IpAddr>()
                        .is_err() =>
                {
                    self.error(
                        &format!("{at}.host"),
                        "must be a local IP address in listener mode",
                    );
                }
                _ => {}
            }
            if let Some(iface) = &path.interface
                && (iface.is_empty() || iface.chars().any(char::is_whitespace))
            {
                self.error(
                    &format!("{at}.interface"),
                    "not a valid interface name or IP address",
                );
            }
            if let Some(w) = path.weight {
                if w > MAX_SRT_PATH_WEIGHT {
                    self.error(
                        &format!("{at}.weight"),
                        format!("must be at most {MAX_SRT_PATH_WEIGHT}"),
                    );
                }
                if mode != SrtBonding::Backup {
                    self.warn(
                        &format!("{at}.weight"),
                        "is ignored: only \"backup\" bonding uses weights",
                    );
                } else if c.mode == SrtMode::Listener {
                    self.warn(
                        &format!("{at}.weight"),
                        "is ignored on a listener: the caller decides the weights",
                    );
                }
            }
            // Two caller paths may go to the same address over different interfaces.
            let all_addresses = |p: &SrtPath| p.host.is_none() && p.interface.is_none();
            if c.paths[..k].iter().any(|p| {
                p.host == path.host && p.port == path.port && p.interface == path.interface
            }) {
                self.error(&at, "is the same path as an earlier one");
            } else if c.mode == SrtMode::Listener
                && c.paths[..k]
                    .iter()
                    .any(|p| p.port == path.port && (all_addresses(p) || all_addresses(path)))
            {
                self.error(
                    &format!("{at}.port"),
                    "is already used by an earlier path that listens on all addresses",
                );
            }
        }
    }

    /// Checks the `subtitles` setting of an HLS (`dash == false`) or DASH output.
    fn subtitles(&mut self, base: &str, subs: &Subtitles, dash: bool) {
        if let Subtitles::Full(c) = subs {
            if c.formats.is_empty() {
                self.warn(
                    &format!("{base}.formats"),
                    "is empty: no subtitles are offered",
                );
            }
            for (i, f) in c.formats.iter().enumerate() {
                if c.formats[..i].contains(f) {
                    self.error(&format!("{base}.formats[{i}]"), "is listed twice");
                }
            }
            if !dash && c.formats.contains(&SubtitleFormat::Ttml) {
                self.warn(
                    &format!("{base}.formats"),
                    "ttml is ignored by HLS outputs (it is served by DASH outputs)",
                );
            }
        }
        let SubtitleTracks::List(tracks) = subs.tracks() else {
            return;
        };
        let path = |i: usize| match subs {
            Subtitles::Full(_) => format!("{base}.tracks[{i}]"),
            _ => format!("{base}[{i}]"),
        };
        let mut seen: Vec<(u8, u16)> = Vec::new();
        for (i, t) in tracks.iter().enumerate() {
            let p = path(i);
            let key = self.subtitle_track(&p, t);
            if seen.contains(&key) {
                self.error(&p, "is listed twice");
            }
            seen.push(key);
        }
    }

    /// Checks one subtitle track; returns a key that identifies it (for duplicates).
    fn subtitle_track(&mut self, p: &str, t: &SubtitleTrack) -> (u8, u16) {
        let key = match t {
            SubtitleTrack::Teletext { page, .. } => {
                if !(100..=899).contains(page) {
                    self.error(
                        &format!("{p}.page"),
                        "must be a teletext page from 100 to 899",
                    );
                }
                (0, *page)
            }
            SubtitleTrack::Cea608 { channel, .. } => {
                if !(1..=4).contains(channel) {
                    self.error(&format!("{p}.channel"), "must be 1 to 4 (CC1..CC4)");
                }
                (1, u16::from(*channel))
            }
            SubtitleTrack::Dvb { pid, ocr, .. } => {
                if let Some(pid) = pid
                    && !(0x20..=0x1FFE).contains(pid)
                {
                    self.error(&format!("{p}.pid"), "must be a PID from 32 to 8190");
                }
                if !ocr {
                    self.error(
                        &format!("{p}.ocr"),
                        "must be true: DVB subtitles become text only with OCR",
                    );
                }
                (2, pid.unwrap_or(0))
            }
        };
        if let Some(l) = t.language()
            && !(l.len() == 3 && l.bytes().all(|b| b.is_ascii_lowercase()))
        {
            self.error(
                &format!("{p}.language"),
                "must be an ISO 639-2 code of three lowercase letters (\"nld\")",
            );
        }
        key
    }

    /// Checks `subtitles.insert` of an output; `can_carry` is false for outputs that do not
    /// send the stream as MPEG-TS.
    fn subtitle_inserts(&mut self, base: &str, inserts: &[SubtitleInsert], can_carry: bool) {
        if inserts.is_empty() {
            return;
        }
        if !can_carry {
            self.error(
                base,
                "this output cannot carry inserted subtitle PIDs: only TS outputs can \
                 (udp, http_ts, srt and hls with TS segments)",
            );
            return;
        }
        let mut pids: Vec<u16> = Vec::new();
        let mut pages: Vec<u16> = Vec::new();
        for (i, ins) in inserts.iter().enumerate() {
            let p = format!("{base}[{i}]");
            self.subtitle_track(&format!("{p}.from"), ins.from());
            match ins {
                SubtitleInsert::Teletext { page, from, .. } => {
                    if !(100..=899).contains(page) {
                        self.error(
                            &format!("{p}.page"),
                            "must be a teletext page from 100 to 899",
                        );
                    }
                    if pages.contains(page) {
                        self.error(&format!("{p}.page"), "is inserted twice");
                    }
                    pages.push(*page);
                    if matches!(from, SubtitleTrack::Teletext { .. }) {
                        self.error(
                            &format!("{p}.from"),
                            "is teletext already: its PID passes through the output unchanged",
                        );
                    }
                }
                SubtitleInsert::Dvb { from, .. } => {
                    if matches!(from, SubtitleTrack::Dvb { .. }) {
                        self.error(
                            &format!("{p}.from"),
                            "is DVB subtitles already: its PID passes through the output unchanged",
                        );
                    }
                }
            }
            if let Some(l) = ins.language()
                && !(l.len() == 3 && l.bytes().all(|b| b.is_ascii_lowercase()))
            {
                self.error(
                    &format!("{p}.language"),
                    "must be an ISO 639-2 code of three lowercase letters (\"nld\")",
                );
            }
            if let Some(pid) = ins.pid() {
                if !(0x20..=0x1FFE).contains(&pid) {
                    self.error(&format!("{p}.pid"), "must be a PID from 32 to 8190");
                }
                if pids.contains(&pid) {
                    self.error(&format!("{p}.pid"), "is used twice");
                }
                pids.push(pid);
            }
        }
    }

    fn output(&mut self, base: &str, stream_id: &str, output: &Output) {
        self.output_resolve(base, output);
        match output {
            Output::Udp(o) => {
                self.udp_output(base, o);
                self.subtitle_inserts(
                    &format!("{base}.subtitles.insert"),
                    &o.subtitles.insert,
                    true,
                );
            }
            Output::Modulator(o) => self.modulator_output(base, o),
            Output::Rtmp(o) => self.rtmp_output(base, o),
            Output::Rtsp(o) => self.rtsp_output(base, o),
            Output::WebRtc(o) => self.webrtc_output(base, o),
            Output::HttpPush(o) => self.http_push_output(base, o),
            Output::Link(o) => self.link_output(base, o),
            Output::HttpTs(o) => {
                if let Some(play) = &o.play {
                    self.play_policy(&format!("{base}.play"), play);
                }
                if let Some(n) = o.max_clients {
                    self.min(&format!("{base}.max_clients"), n, 1);
                }
                if let Some(kb) = o.client_buffer_kb {
                    self.min(&format!("{base}.client_buffer_kb"), kb, 1);
                }
                self.subtitle_inserts(
                    &format!("{base}.subtitles.insert"),
                    &o.subtitles.insert,
                    true,
                );
            }
            Output::Hls(o) => {
                self.min(&format!("{base}.segment_s"), o.segment_s, 1);
                self.min(&format!("{base}.window"), o.window, 1);
                self.min(&format!("{base}.idle_s"), o.idle_s, 1);
                self.subtitles(&format!("{base}.subtitles"), &o.subtitles, false);
                let ts = o.container == HlsContainer::Ts;
                self.subtitle_inserts(
                    &format!("{base}.subtitles.insert"),
                    o.subtitles.insert(),
                    ts,
                );
                if let Some(push) = &o.push {
                    self.http_push(&format!("{base}.push"), push);
                }
                if let Some(ll) = &o.low_latency {
                    self.hls_low_latency(base, o, ll);
                }
            }
            Output::Dash(o) => {
                self.min(&format!("{base}.segment_s"), o.segment_s, 1);
                self.min(&format!("{base}.window"), o.window, 1);
                self.min(&format!("{base}.idle_s"), o.idle_s, 1);
                self.subtitles(&format!("{base}.subtitles"), &o.subtitles, true);
                self.subtitle_inserts(
                    &format!("{base}.subtitles.insert"),
                    o.subtitles.insert(),
                    false,
                );
                if let Some(push) = &o.push {
                    self.http_push(&format!("{base}.push"), push);
                }
            }
            Output::Icecast(o) => {
                if let Some(play) = &o.play {
                    self.play_policy(&format!("{base}.play"), play);
                }
                if let Some(n) = o.max_clients {
                    self.min(&format!("{base}.max_clients"), n, 1);
                }
                if let Some(lang) = &o.language
                    && !(lang.len() == 3 && lang.bytes().all(|b| b.is_ascii_lowercase()))
                {
                    self.error(
                        &format!("{base}.language"),
                        "must be an ISO 639-2 code of three lowercase letters",
                    );
                }
                for (field, value) in [("name", &o.name), ("genre", &o.genre)] {
                    if value.as_deref().is_some_and(|v| v.contains(['\r', '\n'])) {
                        self.error(&format!("{base}.{field}"), "must be a single line");
                    }
                }
            }
            Output::Srt(o) => {
                self.srt_output(base, o);
                self.subtitle_inserts(
                    &format!("{base}.subtitles.insert"),
                    &o.subtitles.insert,
                    true,
                );
                if let Some(play) = &o.play {
                    self.play_policy(&format!("{base}.play"), play);
                    if play.require != PlayRequire::None {
                        self.warn(
                            &format!("{base}.play.require"),
                            "is not enforced for SRT outputs: use allow/deny or a backend",
                        );
                    }
                }
            }
            Output::Rist(o) => self.rist_link(base, &o.link()),
            Output::Preview(o) => {
                self.min(&format!("{base}.interval_s"), o.interval_s, 1);
                self.range(&format!("{base}.width"), o.width.into(), 16, 4096);
                self.range(&format!("{base}.quality"), o.quality.into(), 1, 31);
                if o.source == PreviewSource::Link {
                    // The picture is the upstream's: nothing is decoded here.
                    if o.mode != PreviewMode::default() {
                        self.warn(
                            &format!("{base}.mode"),
                            "is ignored with source \"link\": the picture is fetched from the upstream when a viewer asks for it",
                        );
                    }
                    if o.width != 480 {
                        self.warn(
                            &format!("{base}.width"),
                            "is ignored with source \"link\": the picture has the size the upstream makes it",
                        );
                    }
                    if o.quality != 5 {
                        self.warn(
                            &format!("{base}.quality"),
                            "is ignored with source \"link\": the picture has the quality the upstream makes it",
                        );
                    }
                }
                if o.mode != PreviewMode::Enabled && o.interval_s != 30 {
                    self.warn(
                        &format!("{base}.interval_s"),
                        "is ignored: only relevant when mode = \"enabled\"",
                    );
                }
                if o.mode != PreviewMode::OnDemand && o.cache_s != 10 {
                    self.warn(
                        &format!("{base}.cache_s"),
                        "is ignored: only relevant when mode = \"on_demand\"",
                    );
                }
            }
        }
        let scramble = match output {
            Output::Udp(o) => o.scramble.as_ref(),
            Output::Srt(o) => o.scramble.as_ref(),
            _ => None,
        };
        if let Some(scramble) = scramble {
            self.output_scramble(base, scramble);
        }
        if let Some(path) = output.http_path(stream_id)
            && let Some(problem) = http_path_problem(&path)
        {
            self.error(&format!("{base}.path"), problem);
        }
        let filter = output.filter();
        if !filter.is_empty() {
            if output.carries_ts() {
                self.component_filter(&format!("{base}.filter"), filter, true);
            } else {
                self.error(
                    &format!("{base}.filter"),
                    "a preview output carries no transport stream: a component filter does not apply",
                );
            }
        }
    }

    fn udp_output(&mut self, base: &str, o: &UdpOutput) {
        if o.port == 0 {
            self.error(&format!("{base}.port"), "port 0 is not allowed");
        }
        self.range(&format!("{base}.ttl"), o.ttl.into(), 1, 255);
        self.range(
            &format!("{base}.packets_per_datagram"),
            o.packets_per_datagram.into(),
            1,
            7,
        );
        if let Some(kbps) = o.cbr_kbps {
            self.min(&format!("{base}.cbr_kbps"), kbps, 1);
        }
        if let Some(kb) = o.socket_buffer_kb {
            self.min(&format!("{base}.socket_buffer_kb"), kb, 1);
        }
        if let Some(ms) = o.cbr_buffer_ms {
            self.range(&format!("{base}.cbr_buffer_ms"), ms.into(), 10, 5000);
            if o.cbr_kbps.is_none() {
                self.warn(
                    &format!("{base}.cbr_buffer_ms"),
                    "is ignored: only relevant together with cbr_kbps",
                );
            }
        }
        if !matches!(o.ts_size, 188 | 204) {
            self.error(&format!("{base}.ts_size"), "must be 188 or 204");
        }
        let multicast = o.address.is_multicast();
        if o.sap && !multicast {
            self.error(&format!("{base}.sap"), "needs a multicast address");
        }
        if o.join && !multicast {
            self.error(&format!("{base}.join"), "needs a multicast address");
        }
        if let Some(source) = o.source_address {
            if source.is_ipv4() != o.address.is_ipv4() {
                self.error(
                    &format!("{base}.source_address"),
                    "must be of the same family (IPv4 or IPv6) as address",
                );
            } else if source.is_multicast() || source.is_unspecified() {
                self.error(
                    &format!("{base}.source_address"),
                    "must be a unicast address of this host (or a virtual address keepalived moves to it)",
                );
            }
        }
        if let Err(e) = o.reload_time() {
            self.error(&format!("{base}.reload"), e);
        }
        if let Some(dscp) = o.dscp {
            self.range(&format!("{base}.dscp"), dscp.into(), 0, 63);
        }
    }

    fn srt_packetfilter(&mut self, base: &str, filter: Option<&str>) {
        if let Some(f) = filter
            && let Err(e) = crate::model::check_packetfilter(f)
        {
            self.error(&format!("{base}.packetfilter"), e);
        }
    }

    fn srt_output(&mut self, base: &str, o: &SrtOutput) {
        self.srt_common(
            base,
            SrtCommon {
                mode: o.mode,
                host: o.host.as_deref(),
                port: o.port,
                passphrase: o.passphrase.as_ref(),
                pbkeylen: o.pbkeylen,
                connect_timeout_s: o.connect_timeout_s,
                shared: o.shared,
                bonded: !o.paths.is_empty(),
            },
        );
        self.srt_bonding(
            base,
            &SrtBondingConfig {
                mode: o.mode,
                bonding: o.bonding,
                paths: &o.paths,
                host: o.host.as_deref(),
                port: o.port,
                interface: o.interface.as_deref(),
                shared: o.shared,
            },
        );
        if o.shared {
            self.srt_shared_output(base, o);
        } else {
            self.srt_ip_version(base, o.mode, o.ip_version, o.link_local);
        }
        if let Some(n) = o.max_clients {
            if o.mode == SrtMode::Caller {
                self.error(
                    &format!("{base}.max_clients"),
                    "is only allowed when mode = \"listener\"",
                );
            }
            self.min(&format!("{base}.max_clients"), n, 1);
        }
        self.srt_packetfilter(base, o.packetfilter.as_deref());
        if let Some(pct) = o.oheadbw {
            self.range(&format!("{base}.oheadbw"), pct.into(), 5, 100);
            if o.maxbw_kbps.is_some() {
                self.error(
                    &format!("{base}.oheadbw"),
                    "is not allowed together with maxbw_kbps (libsrt ignores it then)",
                );
            }
        }
        if o.inputbw_kbps.is_some() && o.maxbw_kbps.is_some() {
            self.error(
                &format!("{base}.inputbw_kbps"),
                "is not allowed together with maxbw_kbps (libsrt ignores it then)",
            );
        }
        for (name, v) in [
            ("maxbw_kbps", o.maxbw_kbps),
            ("inputbw_kbps", o.inputbw_kbps),
        ] {
            if let Some(kbps) = v {
                self.range(&format!("{base}.{name}"), kbps, 1, 10_000_000);
            }
        }
        if let Some(s) = o.statsout_s {
            self.min(&format!("{base}.statsout_s"), s, 1);
        }
    }

    /// `ip_version` and `link_local` of an SRT listener on an interface name.
    fn srt_ip_version(
        &mut self,
        base: &str,
        mode: SrtMode,
        ip_version: Option<SrtIpVersion>,
        link_local: bool,
    ) {
        let v4_only = ip_version.is_none_or(|v| v == SrtIpVersion::V4);
        if link_local && v4_only {
            self.error(
                &format!("{base}.link_local"),
                "needs ip_version \"v6\" or \"both\" (fe80:: is an IPv6 address)",
            );
        }
        if mode == SrtMode::Caller {
            for (name, set) in [
                ("ip_version", ip_version.is_some()),
                ("link_local", link_local),
            ] {
                if set {
                    self.warn(
                        &format!("{base}.{name}"),
                        "is ignored: only relevant when mode = \"listener\"",
                    );
                }
            }
        }
    }

    /// An `srt` output with `shared: true`: a listener without a port, address or packet
    /// filter of its own, whose `streamid` (when set) is a plain name.
    fn srt_shared_output(&mut self, base: &str, o: &SrtOutput) {
        if o.mode != SrtMode::Listener {
            self.error(
                &format!("{base}.shared"),
                "is only possible when mode = \"listener\"",
            );
            return;
        }
        if o.port != 0 {
            self.error(
                &format!("{base}.port"),
                "is not used on the shared SRT port: remove it, or set shared to false for a port of its own",
            );
        }
        for (name, set) in [
            ("host", o.host.is_some()),
            ("interface", o.interface.is_some()),
            ("ip_version", o.ip_version.is_some()),
            ("link_local", o.link_local),
            ("packetfilter", o.packetfilter.is_some()),
        ] {
            if set {
                self.error(
                    &format!("{base}.{name}"),
                    "is not possible on the shared SRT port (the address is set once in `srt`): use a port of its own for it",
                );
            }
        }
        if let Some(name) = o.streamid.as_deref()
            && let Err(e) = check_srt_route_name(name)
        {
            self.error(&format!("{base}.streamid"), e);
        }
    }

    /// The shared SRT port (`srt`) and the names its outputs answer to.
    fn srt_shared(&mut self, c: &Config) {
        let cfg = &c.srt;
        if cfg.port == 0 {
            self.error("srt.port", "port 0 is not allowed");
        }
        if let Some(iface) = &cfg.interface
            && (iface.is_empty() || iface.chars().any(char::is_whitespace))
        {
            self.error("srt.interface", "not a valid interface name or IP address");
        }
        self.srt_ip_version("srt", SrtMode::Listener, cfg.ip_version, cfg.link_local);
        let mut routes: HashMap<String, String> = HashMap::new();
        let streams = c
            .streams
            .iter()
            .enumerate()
            .filter(|(_, s)| s.enabled)
            .map(|(i, s)| (format!("streams[{i}]"), s.id.as_str(), &s.outputs));
        let multiplexes = c
            .multiplexes
            .iter()
            .enumerate()
            .filter(|(_, m)| m.enabled)
            .map(|(i, m)| (format!("multiplexes[{i}]"), m.id.as_str(), &m.outputs));
        for (owner, id, outputs) in streams.chain(multiplexes) {
            for (j, o) in outputs.iter().enumerate() {
                let Output::Srt(srt) = o else { continue };
                if !srt.enabled || !srt.on_shared_port() {
                    continue;
                }
                let here = format!("{owner}.outputs[{j}]");
                // A rendition output of a stream transcoded inline is the stream `<id>~<part>`.
                let stream = match &srt.rendition {
                    Some(part) => format!("{id}{}{part}", crate::inline::SEPARATOR),
                    None => id.to_owned(),
                };
                let key = crate::model::srt_route_key(&stream, srt);
                if let Some(first) = routes.insert(key.clone(), here.clone()) {
                    self.error(
                        &format!("{here}.streamid"),
                        format!(
                            "the name {key:?} on the shared SRT port is already used by {first}: give one of them another streamid"
                        ),
                    );
                }
            }
        }
        if let Some(default) = &cfg.default_stream
            && !routes.contains_key(default)
        {
            self.warn(
                "srt.default_stream",
                format!("no srt output on the shared port answers to {default:?}: callers without a stream id are refused"),
            );
        }
    }

    /// Checks that compare outputs of different streams and multiplexes: URL paths and network
    /// destinations.
    fn outputs_across_streams(&mut self, c: &Config) {
        let mut paths: HashMap<String, String> = HashMap::new();
        let mut udp_targets: HashMap<(std::net::IpAddr, u16), String> = HashMap::new();
        let mut srt_ports: HashMap<u16, String> = HashMap::new();
        if let Some(port) = c.link.srt_port.filter(|p| {
            *p != 0
                && c.link.srt_mode() == crate::model::LinkSrt::Auto
                && (c.link.publishes() || c.cluster.is_some())
        }) {
            srt_ports.insert(port, "link.srt_port".to_owned());
        }
        let shared_srt = c.shared_srt_in_use();
        if shared_srt {
            if let Some(first) = srt_ports.insert(c.srt.port, "srt.port".to_owned()) {
                self.error(
                    "srt.port",
                    format!("SRT port {} is already used by {first}", c.srt.port),
                );
            }
            // An `srt` input in listener mode cannot share the port either.
            for (i, s) in c.streams.iter().enumerate().filter(|(_, s)| s.enabled) {
                for (j, input) in s.inputs.iter().enumerate() {
                    if let Input::Srt(srt) = input
                        && srt.mode == SrtMode::Listener
                        && input.enabled()
                        && (srt.port == c.srt.port
                            || srt.paths.iter().any(|p| p.port == c.srt.port))
                    {
                        self.error(
                            &format!("streams[{i}].inputs[{j}].port"),
                            format!(
                                "SRT port {} is already used by srt.port (the shared SRT port)",
                                c.srt.port
                            ),
                        );
                    }
                }
            }
        }

        let streams = c
            .streams
            .iter()
            .enumerate()
            .map(|(i, s)| (format!("streams[{i}]"), s.id.as_str(), true, &s.outputs));
        let multiplexes = c.multiplexes.iter().enumerate().map(|(i, m)| {
            (
                format!("multiplexes[{i}]"),
                m.id.as_str(),
                m.enabled,
                &m.outputs,
            )
        });
        for (owner, id, owner_enabled, outputs) in streams.chain(multiplexes) {
            if !owner_enabled {
                continue;
            }
            for (j, o) in outputs.iter().enumerate() {
                if !o.enabled() {
                    continue;
                }
                let here = format!("{owner}.outputs[{j}]");
                if let Some(path) = o.http_path(id)
                    && let Some(first) = paths.insert(path.clone(), here.clone())
                {
                    self.error(
                        &format!("{here}.path"),
                        format!("path {path} is already used by {first}"),
                    );
                }
                match o {
                    Output::Udp(u) => {
                        if let Some(first) = udp_targets.insert((u.address, u.port), here.clone()) {
                            self.error(
                                &format!("{here}.port"),
                                format!(
                                    "destination {}:{} is already used by {first}",
                                    u.address, u.port
                                ),
                            );
                        }
                    }
                    Output::Srt(srt) if srt.mode == SrtMode::Listener && !srt.shared => {
                        // A bonded listener listens on the port of every path.
                        let ports: Vec<(String, u16)> = if srt.paths.is_empty() {
                            vec![(format!("{here}.port"), srt.port)]
                        } else {
                            srt.paths
                                .iter()
                                .enumerate()
                                .map(|(k, p)| (format!("{here}.paths[{k}].port"), p.port))
                                .collect()
                        };
                        for (at, port) in ports {
                            if let Some(first) = srt_ports.insert(port, here.clone())
                                && first != here
                            {
                                self.error(
                                    &at,
                                    format!("SRT port {port} is already used by {first}"),
                                );
                            }
                        }
                    }
                    Output::Rist(rist) => {
                        // Listening paths bind UDP ports (the simple profile the next one too).
                        let link = rist.link();
                        let simple = link.profile == crate::model::RistProfile::Simple;
                        for path in link
                            .paths()
                            .filter(|p| p.mode == crate::model::RistMode::Listener)
                        {
                            let ports =
                                [Some(path.port), simple.then(|| path.port.wrapping_add(1))];
                            for port in ports.into_iter().flatten() {
                                if let Some(first) = srt_ports.insert(port, here.clone())
                                    && first != here
                                {
                                    self.error(
                                        &format!("{here}.port"),
                                        format!("UDP port {port} is already used by {first}"),
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// `psi.tot`: needs a generated TDT, a valid country, region and time zone or fixed offset.
    fn stream_tot(&mut self, psi_base: &str, psi: &crate::model::Psi) {
        let Some(tot) = &psi.tot else {
            return;
        };
        let base = format!("{psi_base}.tot");
        if psi.tdt != crate::model::TdtMode::Generate {
            self.error(
                &base,
                "a TOT is only generated together with a generated TDT: set psi.tdt to \"generate\"",
            );
        }
        if tot.country.len() != 3 || !tot.country.bytes().all(|b| b.is_ascii_uppercase()) {
            self.error(
                &format!("{base}.country"),
                "must be an ISO 3166-1 alpha-3 country code of 3 uppercase letters, for example NLD",
            );
        }
        self.range(&format!("{base}.region_id"), tot.region_id.into(), 0, 63);
        if tot.is_auto() {
            match tot.timezone.as_deref() {
                None => self.error(
                    &format!("{base}.timezone"),
                    "offset \"auto\" needs an IANA time zone such as Europe/Amsterdam",
                ),
                Some(tz) if jiff::tz::TimeZone::get(tz).is_err() => self.error(
                    &format!("{base}.timezone"),
                    format!("unknown time zone {tz:?}: use an IANA name such as Europe/Amsterdam"),
                ),
                Some(_) => {}
            }
        } else {
            if tot.fixed_minutes().is_none() {
                self.error(
                    &format!("{base}.offset"),
                    format!(
                        "{:?} is not \"auto\" or an offset like +01:00 or -03:30 (at most 14:00)",
                        tot.offset
                    ),
                );
            }
            if tot.timezone.is_some() {
                self.error(
                    &format!("{base}.timezone"),
                    "a fixed offset has no time zone: remove it or use offset \"auto\"",
                );
            }
        }
    }

    fn processing(&mut self, stream_base: &str, p: &Processing) {
        let base = format!("{stream_base}.processing");
        for (name, value) in [
            ("set_pnr", p.set_pnr),
            ("set_tsid", p.set_tsid),
            ("set_onid", p.set_onid),
        ] {
            if let Some(v) = value {
                self.min(&format!("{base}.{name}"), v, 1);
            }
        }
        for (name, value) in [
            ("pat_interval_ms", p.psi.pat_interval_ms),
            ("pmt_interval_ms", p.psi.pmt_interval_ms),
            ("sdt_interval_ms", p.psi.sdt_interval_ms),
        ] {
            self.range(&format!("{base}.psi.{name}"), value.into(), 10, 10_000);
        }
        self.stream_tot(&format!("{base}.psi"), &p.psi);

        for (name, list) in [("drop_pids", &p.drop_pids), ("keep_pids", &p.keep_pids)] {
            for (k, sel) in list.iter().enumerate() {
                self.selector_alternatives(&format!("{base}.{name}[{k}]"), sel);
            }
        }
        for (k, entry) in p.pid_map.iter().enumerate() {
            self.selector_alternatives(&format!("{base}.pid_map[{k}].from"), &entry.from);
        }

        for (k, entry) in p.pid_map.iter().enumerate() {
            let ebase = format!("{base}.pid_map[{k}]");
            if !(32..=8190).contains(&entry.to) {
                self.error(
                    &format!("{ebase}.to"),
                    format!(
                        "PID {} is outside 32..=8190 (0..31 and 8191 are reserved)",
                        entry.to
                    ),
                );
            }
            if let Some(first) = p.pid_map[..k].iter().position(|e| e.to == entry.to) {
                self.error(
                    &format!("{ebase}.to"),
                    format!("PID {} also appears in pid_map[{first}]", entry.to),
                );
            }
            if let Some(first) = p.pid_map[..k].iter().position(|e| e.from == entry.from) {
                self.error(
                    &format!("{ebase}.from"),
                    format!("{} also appears in pid_map[{first}]", entry.from),
                );
            }
        }

        // A target must not land on a PID that also passes unchanged: a numeric `keep_pids`
        // entry that is not remapped itself would end up on the same output PID.
        for (k, entry) in p.pid_map.iter().enumerate() {
            let collides = p.keep_pids.iter().position(|sel| {
                *sel == crate::model::PidSelector::Pid(entry.to)
                    && !p.pid_map.iter().any(|e| e.from == *sel)
            });
            if let Some(i) = collides {
                self.error(
                    &format!("{base}.pid_map[{k}].to"),
                    format!(
                        "PID {} is also passed through unchanged (keep_pids[{i}]); two PIDs would collide",
                        entry.to
                    ),
                );
            }
        }

        if !p.keep_pids.is_empty() && !p.drop_pids.is_empty() {
            self.error(
                &format!("{base}.keep_pids"),
                "cannot be combined with drop_pids: choose one or the other",
            );
        }

        for (k, lang) in p.languages.audio.iter().enumerate() {
            self.lang(&format!("{base}.languages.audio[{k}]"), lang);
        }
        for (k, lang) in p.languages.subtitle.iter().enumerate() {
            self.lang(&format!("{base}.languages.subtitle[{k}]"), lang);
        }

        if p.psi.mode == PsiMode::Passthrough {
            let msg = "does not work with psi.mode = \"passthrough\" (only drop_pids works then)";
            let mut conflicts: Vec<&str> = Vec::new();
            if !p.pid_map.is_empty() {
                conflicts.push("pid_map");
            }
            if !p.keep_pids.is_empty() {
                conflicts.push("keep_pids");
            }
            if p.set_pnr.is_some() {
                conflicts.push("set_pnr");
            }
            if p.set_tsid.is_some() {
                conflicts.push("set_tsid");
            }
            if p.set_onid.is_some() {
                conflicts.push("set_onid");
            }
            if p.service != ServiceInfo::default() {
                conflicts.push("service");
            }
            if p.pid_layout == PidLayout::Normalize {
                conflicts.push("pid_layout");
            }
            if p.languages != crate::model::Languages::default() {
                conflicts.push("languages");
            }
            for name in conflicts {
                self.error(&format!("{base}.{name}"), msg);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SrtBondingConfig<'a> {
    mode: SrtMode,
    bonding: Option<SrtBonding>,
    paths: &'a [SrtPath],
    host: Option<&'a str>,
    port: u16,
    interface: Option<&'a str>,
    shared: bool,
}

#[derive(Clone, Copy)]
struct SrtCommon<'a> {
    mode: SrtMode,
    host: Option<&'a str>,
    port: u16,
    passphrase: Option<&'a Secret>,
    pbkeylen: Option<u8>,
    connect_timeout_s: u32,
    /// An output on the shared SRT port: it has no port of its own.
    shared: bool,
    /// Bonded (`paths`): host and port are per path.
    bonded: bool,
}

/// A name callers of the shared SRT port ask for (`streamid` of a shared output): what fits in
/// the `r` field of an access-control stream id.
fn check_srt_route_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("must not be empty: remove it to use the stream id".into());
    }
    if name.len() > 256 {
        return Err("must be at most 256 bytes long".into());
    }
    if name.starts_with("#!")
        || name
            .chars()
            .any(|c| matches!(c, ',' | '=' | '?' | '&') || c.is_whitespace() || c.is_control())
    {
        return Err(
            "is a name callers send in their stream id: no spaces, `,`, `=`, `?`, `&` or `#!`"
                .into(),
        );
    }
    Ok(())
}

/// A frequency for messages: `11778`, `10744.5`.
fn mhz(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{v:.0}")
    } else {
        format!("{v:.3}").trim_end_matches('0').to_owned()
    }
}

const ID_RULE: &str =
    "invalid id: use a-z, 0-9, _ and -, start with a letter or digit, at most 64 characters";
const URL_RULE: &str = "must be an http:// or https:// URL with a host";

/// `^[a-z0-9][a-z0-9_-]{0,63}$`
fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && id.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Placeholders allowed in `epg.exports[].channel_id`.
const CHANNEL_ID_PLACEHOLDERS: [&str; 5] =
    ["service_id", "tsid", "onid", "service_name", "stream_id"];

/// What is wrong with an export channel id template, if anything.
/// True when the export reads exactly one `eit` source that collects exactly one service, so a
/// fixed channel id names that one channel and cannot collide.
fn selects_single_service(c: &Config, e: &EpgExport) -> bool {
    let [id] = e.sources.as_slice() else {
        return false;
    };
    c.epg.sources.iter().any(|s| {
        &s.id == id
            && s.kind == EpgSourceType::Eit
            && matches!(&s.services, Some(EpgServices::List(l)) if l.len() == 1)
    })
}

fn channel_id_template_problem(template: &str) -> Option<String> {
    if template.is_empty() {
        return Some("must not be empty".to_owned());
    }
    let mut rest = template;
    while let Some(open) = rest.find(['{', '}']) {
        if !rest[open..].starts_with('{') {
            return Some("unbalanced } in the template".to_owned());
        }
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            return Some("unclosed { in the template".to_owned());
        };
        let name = &after[..close];
        if !CHANNEL_ID_PLACEHOLDERS.contains(&name) {
            return Some(format!(
                "unknown placeholder {{{name}}}; use {{service_id}}, {{tsid}}, {{onid}}, {{service_name}} or {{stream_id}}"
            ));
        }
        rest = &after[close + 1..];
    }
    None
}

fn is_lang(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|b| b.is_ascii_lowercase())
}

fn is_http_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    rest.is_some_and(|r| {
        let host = r.split(['/', '?', '#']).next().unwrap_or("");
        !host.is_empty() && !url.chars().any(char::is_whitespace)
    })
}

/// A PHC string for argon2id: `$argon2id$v=19$m=..,t=..,p=..$salt$hash`.
fn is_argon2id_hash(hash: &str) -> bool {
    let Some(rest) = hash.strip_prefix("$argon2id$") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('$').collect();
    parts.len() == 4
        && parts[0].starts_with("v=")
        && parts[1].contains("m=")
        && parts[2..].iter().all(|p| !p.is_empty())
}

fn http_path_problem(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return Some("must start with /".to_owned());
    }
    if path.len() > 256 {
        return Some("is too long (at most 256 characters)".to_owned());
    }
    if path
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#'))
    {
        return Some("must not contain spaces, ? or #".to_owned());
    }
    if path.split('/').any(|seg| seg == "..") {
        return Some("must not contain ..".to_owned());
    }
    if path.contains('{') || path.contains('}') {
        return Some("only the {id} placeholder is allowed".to_owned());
    }
    None
}

/// Two bind addresses collide when the ports are equal and the IPs are equal or one is a wildcard.
fn binds_overlap(a: SocketAddr, b: SocketAddr) -> bool {
    a.port() == b.port()
        && (a.ip() == b.ip()
            || (a.ip().is_unspecified() && a.ip().is_ipv4() == b.ip().is_ipv4())
            || (b.ip().is_unspecified() && a.ip().is_ipv4() == b.ip().is_ipv4()))
}
