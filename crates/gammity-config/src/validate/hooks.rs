//! Validation of the hooks: `hooks.endpoints`, `settings.hook_scripts`, the `resolve` binding
//! of an input and the `hook` EPG source (docs/hooks.md).

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;

use super::{ID_RULE, URL_RULE, Validator, is_http_url, unknown_reference, valid_id};
use crate::model::{
    Config, EpgSource, HookEndpoint, HookExec, Input, MAX_EXEC_ARG_LEN, MAX_EXEC_ARGS,
    MAX_EXEC_CONCURRENCY, MAX_EXEC_ENV, MAX_RESOLVE_PARAM_LEN, MAX_RESOLVE_PARAMS,
    MAX_URL_CONCURRENCY, Output, RtmpMode, RtmpOutputMode, SessionEventsHook, SessionHookEvent,
    SrtMode,
};
use crate::secret::Secret;

/// A literal signing secret shorter than this gets a warning.
const MIN_GOOD_SECRET_LEN: usize = 16;
/// Largest `cache_s` and `max_stale_s`: one day.
const MAX_CACHE_S: u64 = 86_400;

/// What a hook reference is meant to point at: the endpoint type and what the reference is
/// for, in the words of an "is not ..." message.
#[derive(Clone, Copy)]
pub(super) enum Wanted {
    /// An `input_resolve` endpoint, for `inputs[].resolve.hook`.
    InputResolve,
    /// An `epg_fetch` endpoint, for `epg.sources[].hook`.
    EpgFetch,
    /// An `output_resolve` endpoint, for `outputs[].resolve.hook`.
    OutputResolve,
    /// A `source_discover` endpoint, for `provisioning.sources[].hook`.
    SourceDiscover,
    /// An `input_select` endpoint, for `streams[].backup.select.hook`.
    InputSelect,
    /// A `play_redirect` endpoint, for `cluster.balancer.redirect.hook`.
    PlayRedirect,
    /// A `stream_metadata` endpoint, for `provisioning.sources[].hook` of a `metadata` source.
    StreamMetadata,
    /// A `scte35_decide` endpoint, for `streams[].processing.scte35.decide.hook`.
    Scte35Decide,
    /// An `alert_enrich` endpoint, for `monitoring.exporters[].enrich.hook`.
    AlertEnrich,
}

impl Wanted {
    fn kind(self) -> &'static str {
        match self {
            Self::InputResolve => "input_resolve",
            Self::EpgFetch => "epg_fetch",
            Self::OutputResolve => "output_resolve",
            Self::SourceDiscover => "source_discover",
            Self::InputSelect => "input_select",
            Self::PlayRedirect => "play_redirect",
            Self::StreamMetadata => "stream_metadata",
            Self::Scte35Decide => "scte35_decide",
            Self::AlertEnrich => "alert_enrich",
        }
    }

    fn what(self) -> &'static str {
        match self {
            Self::InputResolve => "an input_resolve hook endpoint",
            Self::EpgFetch => "an epg_fetch hook endpoint",
            Self::OutputResolve => "an output_resolve hook endpoint",
            Self::SourceDiscover => "a source_discover hook endpoint",
            Self::InputSelect => "an input_select hook endpoint",
            Self::PlayRedirect => "a play_redirect hook endpoint",
            Self::StreamMetadata => "a stream_metadata hook endpoint",
            Self::Scte35Decide => "a scte35_decide hook endpoint",
            Self::AlertEnrich => "an alert_enrich hook endpoint",
        }
    }
}

/// Environment variables a script may not get: gammity sets them itself, or they make the
/// shell, an interpreter or the loader run or load other code.
const DENIED_ENV: &[&str] = &[
    "PATH",
    "IFS",
    "ENV",
    "BASH_ENV",
    "BASHOPTS",
    "SHELLOPTS",
    "CDPATH",
    "GLOBIGNORE",
    "PS4",
    "PROMPT_COMMAND",
    "ZDOTDIR",
    "NODE_OPTIONS",
    "NODE_PATH",
    "RUBYOPT",
    "RUBYLIB",
    "GCONV_PATH",
    "LOCPATH",
    "NLSPATH",
    "HOSTALIASES",
    "RESOLV_HOST_CONF",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "CLASSPATH",
    "PHPRC",
    "PHP_INI_SCAN_DIR",
    "TCLLIBPATH",
];

/// Prefixes of environment variables a script may not get (the same reasons as
/// [`DENIED_ENV`]): the dynamic loaders and the start-up variables of Python, Perl and Lua.
const DENIED_ENV_PREFIXES: &[&str] = &["GAMMITY_HOOK", "LD_", "DYLD_", "PYTHON", "PERL", "LUA_"];

/// Whether `name` is a usable environment variable name for a script: upper case letters,
/// digits and `_`, not starting with a digit, and none of the names gammity sets itself or that
/// change what is loaded.
fn env_name_problem(name: &str) -> Option<&'static str> {
    let mut chars = name.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_uppercase() || c == '_');
    if !first_ok
        || name.len() > 64
        || !chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Some("must be upper case letters, digits and _, not starting with a digit");
    }
    if DENIED_ENV.contains(&name) || DENIED_ENV_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return Some("is set by gammity or changes what the script loads; it cannot be set");
    }
    None
}

/// Whether `file` is a bare file name of a script: `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`.
fn valid_script_name(file: &str) -> bool {
    let mut chars = file.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && file.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `name` is a plain host name: dot separated labels of letters, digits and `-`.
fn valid_host_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Whether an `allowed_hosts` entry is a host name, a `*.suffix` pattern or an IP address.
fn valid_allowed_host(entry: &str) -> bool {
    if entry.parse::<IpAddr>().is_ok() {
        return true;
    }
    entry
        .strip_prefix("*.")
        .map_or_else(|| valid_host_name(entry), valid_host_name)
}

/// The host of an `http(s)://` URL, without user info, port and brackets.
fn http_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next();
    }
    Some(authority.split(':').next().unwrap_or(authority))
}

/// Whether `host` is the local machine: `localhost` or a loopback address.
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The valid-header-name rule of RFC 9110 tokens, as the HTTP access backend uses it.
fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

impl Validator {
    /// Records the endpoints for the references of inputs and EPG sources.
    pub(super) fn hook_index(&mut self, c: &Config) {
        self.hook_endpoints = c
            .hooks
            .endpoints
            .iter()
            .map(|e| (e.id().to_owned(), e.kind(), e.enabled()))
            .collect();
    }

    pub(super) fn hooks(&mut self, c: &Config) {
        let scripts = &c.settings.hook_scripts;
        if scripts.enabled {
            self.warn(
                "settings.hook_scripts.enabled",
                "gammity runs local scripts: insecure, a script has the rights of the user \
                 gammity runs as (see docs/hooks.md)",
            );
        }
        if scripts.uid.is_some() && scripts.gid.is_none() {
            self.error(
                "settings.hook_scripts.gid",
                "is required with uid: without it the scripts keep the group of gammity",
            );
        }
        if !scripts.dir.starts_with('/') || scripts.dir.contains('\0') {
            self.error(
                "settings.hook_scripts.dir",
                "must be an absolute path, for example /etc/gammity/hooks.d",
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, endpoint) in c.hooks.endpoints.iter().enumerate() {
            let base = format!("hooks.endpoints[{i}]");
            if !valid_id(endpoint.id()) {
                self.error(&format!("{base}.id"), ID_RULE);
            } else if let Some(first) = seen.insert(endpoint.id(), i) {
                self.error(
                    &format!("{base}.id"),
                    format!(
                        "endpoint id {:?} also appears in hooks.endpoints[{first}]",
                        endpoint.id()
                    ),
                );
            }
            self.hook_transport(&base, endpoint, scripts.enabled);
            self.hook_limits(&base, endpoint);
            match endpoint {
                HookEndpoint::InputResolve(e) => {
                    self.range(&format!("{base}.cache_s"), e.cache_s.into(), 0, MAX_CACHE_S);
                    self.range(
                        &format!("{base}.max_stale_s"),
                        e.max_stale_s.into(),
                        0,
                        MAX_CACHE_S,
                    );
                    self.allowed_hosts(&base, &e.allowed_hosts, None);
                }
                HookEndpoint::OutputResolve(e) => {
                    self.range(&format!("{base}.cache_s"), e.cache_s.into(), 0, MAX_CACHE_S);
                    self.range(
                        &format!("{base}.max_stale_s"),
                        e.max_stale_s.into(),
                        0,
                        MAX_CACHE_S,
                    );
                    self.allowed_hosts(&base, &e.allowed_hosts, Some("the stream"));
                }
                HookEndpoint::SourceDiscover(e) => {
                    self.allowed_hosts(&base, &e.allowed_hosts, None);
                }
                HookEndpoint::PlayRedirect(e) => {
                    self.play_redirect(&base, e);
                    self.allowed_hosts(&base, &e.allowed_hosts, Some("the viewer"));
                }
                HookEndpoint::AlertEnrich(e) => self.alert_enrich_endpoint(&base, e),
                HookEndpoint::RecordDone(e) => self.record_done(&base, c, e),
                HookEndpoint::ConfigChanged(e) => self.config_changed(&base, e),
                HookEndpoint::InputSelect(_)
                | HookEndpoint::StreamMetadata(_)
                | HookEndpoint::Scte35Decide(_) => {}
                HookEndpoint::SessionEvents(e) => self.session_events(&base, c, e),
                HookEndpoint::ConfigValidate(e) => {
                    if e.on_error == crate::model::ValidateOnError::Deny {
                        self.warn(
                            &format!("{base}.on_error"),
                            "\"deny\" refuses every change while the endpoint is unreachable: \
                             no change can be saved through the dashboard or the API (the \
                             config file can still be edited)",
                        );
                    }
                }
                HookEndpoint::EpgFetch(_) => {}
            }
        }
    }

    /// The `allowed_hosts` of an endpoint. `star_warns`: a lone `*` is accepted but warned
    /// about (the hook could then send what is named, the stream or the viewer, anywhere).
    fn allowed_hosts(&mut self, base: &str, hosts: &[String], star_warns: Option<&str>) {
        for (k, host) in hosts.iter().enumerate() {
            let path = format!("{base}.allowed_hosts[{k}]");
            if let Some(what) = star_warns.filter(|_| host == "*") {
                self.warn(
                    &path,
                    format!("\"*\" allows every host: the hook can send {what} anywhere"),
                );
            } else if !valid_allowed_host(host) {
                self.error(
                    &path,
                    "must be a host name, a pattern like *.example.net, or an IP address",
                );
            }
        }
    }

    /// The keys that only a `session_events` endpoint has.
    fn session_events(&mut self, base: &str, c: &Config, e: &SessionEventsHook) {
        self.notify_limits(
            base,
            e.max_concurrency,
            [e.batch_max, e.batch_ms, e.spool_mb, e.max_age_s],
        );
        if e.update_s != 0 {
            self.range(&format!("{base}.update_s"), e.update_s.into(), 60, 86_400);
        }
        let wants_update = e.events.contains(&SessionHookEvent::Update);
        if wants_update && e.update_s == 0 {
            self.error(
                &format!("{base}.update_s"),
                "is required when events lists \"update\": the seconds between two progress \
                 records (60 to 86400)",
            );
        } else if e.update_s != 0 && !e.events.is_empty() && !wants_update {
            self.warn(
                &format!("{base}.update_s"),
                "has no effect: add \"update\" to events to receive the progress records",
            );
        } else if e.update_s != 0 && e.events.is_empty() {
            self.warn(
                &format!("{base}.update_s"),
                "has no effect while events is empty (start and end only): list the events, \
                 including \"update\"",
            );
        }
        let mut seen = Vec::new();
        for (k, event) in e.events.iter().enumerate() {
            if seen.contains(event) {
                self.error(
                    &format!("{base}.events[{k}]"),
                    format!("{:?} is listed twice", event.as_str()),
                );
            }
            seen.push(*event);
        }
        self.stream_selectors(base, "streams", c, &e.streams);
    }

    /// The url / exec choice and what belongs to each.
    fn hook_transport(&mut self, base: &str, endpoint: &HookEndpoint, scripts_enabled: bool) {
        // `play.redirect` is HTTP only: a script is refused whatever else is set.
        let http_only = matches!(endpoint, HookEndpoint::PlayRedirect(_));
        let exec = if http_only { None } else { endpoint.exec() };
        if http_only && endpoint.exec().is_some() {
            self.error(
                &format!("{base}.exec"),
                "is not accepted: play.redirect is HTTP only. Use a url",
            );
        }
        match (endpoint.url(), exec) {
            (Some(_), Some(_)) => {
                self.error(base, "specify either a url or an exec script, not both");
            }
            (None, None) if http_only => {
                if endpoint.exec().is_none() {
                    self.error(base, "specify a url");
                }
            }
            (None, None) => self.error(base, "specify a url or an exec script"),
            (Some(url), None) => {
                if !is_http_url(url) {
                    self.error(&format!("{base}.url"), URL_RULE);
                } else if http_host(url).is_some_and(|h| !is_loopback_host(h))
                    && url.starts_with("http://")
                {
                    self.warn(
                        &format!("{base}.url"),
                        "plain http:// to another host: the request, and with it the data of \
                         the hook, travels in clear text; use https://",
                    );
                }
            }
            (None, Some(exec)) => {
                self.hook_exec(&format!("{base}.exec"), exec);
                if !scripts_enabled && endpoint.enabled() {
                    self.warn(
                        &format!("{base}.exec"),
                        "this endpoint will not run: scripts are not turned on (set \
                         settings.hook_scripts.enabled in the config file and restart)",
                    );
                }
            }
        }
        if exec.is_some() {
            if endpoint.secret().is_some() {
                self.error(
                    &format!("{base}.secret"),
                    "only applies to an endpoint with a url: a script has no network to protect",
                );
            }
            if !endpoint.headers().is_empty() {
                self.error(
                    &format!("{base}.headers"),
                    "only applies to an endpoint with a url: a script gets no request headers",
                );
            }
        }
        if let Some(secret) = endpoint.secret() {
            let path = format!("{base}.secret");
            self.secret(&path, secret);
            if secret
                .literal()
                .is_some_and(|s| s.chars().count() < MIN_GOOD_SECRET_LEN)
            {
                self.warn(
                    &path,
                    format!(
                        "is shorter than {MIN_GOOD_SECRET_LEN} characters: a short secret can \
                         be guessed; use a long random one"
                    ),
                );
            }
        }
        for (name, value) in endpoint.headers() {
            let path = format!("{base}.headers.{name}");
            if !valid_header_name(name) {
                self.error(&path, "not a valid HTTP header name");
            }
            self.secret(&path, value);
        }
    }

    fn hook_exec(&mut self, base: &str, exec: &HookExec) {
        if !valid_script_name(&exec.file) {
            self.error(
                &format!("{base}.file"),
                "must be a file name in the scripts directory, without a path: letters, digits, \
                 '.', '_' and '-', starting with a letter or digit (at most 128 characters)",
            );
        }
        if exec.args.len() > MAX_EXEC_ARGS {
            self.error(
                &format!("{base}.args"),
                format!(
                    "at most {MAX_EXEC_ARGS} arguments are allowed (got {})",
                    exec.args.len()
                ),
            );
        }
        for (k, arg) in exec.args.iter().enumerate() {
            if arg.chars().count() > MAX_EXEC_ARG_LEN || arg.contains('\0') {
                self.error(
                    &format!("{base}.args[{k}]"),
                    format!("must be at most {MAX_EXEC_ARG_LEN} characters without NUL"),
                );
            }
        }
        if exec.env.len() > MAX_EXEC_ENV {
            self.error(
                &format!("{base}.env"),
                format!(
                    "at most {MAX_EXEC_ENV} variables are allowed (got {})",
                    exec.env.len()
                ),
            );
        }
        for (name, value) in &exec.env {
            let path = format!("{base}.env.{name}");
            if let Some(problem) = env_name_problem(name) {
                self.error(&path, format!("the name {problem}"));
            }
            self.hook_env_value(&path, value);
        }
    }

    fn hook_env_value(&mut self, path: &str, value: &Secret) {
        self.secret(path, value);
        if value.literal().is_some_and(|v| v.contains('\0')) {
            self.error(path, "must not contain NUL");
        }
    }

    /// `timeout_ms` and `max_concurrency` of one endpoint.
    fn hook_limits(&mut self, base: &str, endpoint: &HookEndpoint) {
        let (min, max) = match endpoint {
            HookEndpoint::InputResolve(_)
            | HookEndpoint::OutputResolve(_)
            | HookEndpoint::InputSelect(_) => (100, 30_000),
            HookEndpoint::ConfigValidate(_) => (100, 10_000),
            HookEndpoint::EpgFetch(_) | HookEndpoint::SourceDiscover(_) => (1000, 300_000),
            HookEndpoint::SessionEvents(_)
            | HookEndpoint::RecordDone(_)
            | HookEndpoint::ConfigChanged(_) => (1000, 60_000),
            HookEndpoint::PlayRedirect(_) => (50, 5000),
            HookEndpoint::StreamMetadata(_) => (1000, 300_000),
            HookEndpoint::Scte35Decide(_) => (100, 5000),
            HookEndpoint::AlertEnrich(_) => (100, 10_000),
        };
        self.range(
            &format!("{base}.timeout_ms"),
            endpoint.timeout_ms().into(),
            min,
            max,
        );
        // A notify endpoint rejects the key altogether (see `notify_limits`).
        let configured = if endpoint.is_notify() {
            None
        } else {
            endpoint.max_concurrency_setting()
        };
        if let Some(n) = configured {
            let limit = if endpoint.is_script() {
                MAX_EXEC_CONCURRENCY
            } else {
                MAX_URL_CONCURRENCY
            };
            self.range(
                &format!("{base}.max_concurrency"),
                n.into(),
                1,
                limit.into(),
            );
        }
    }

    /// The `resolve` binding of an input.
    pub(super) fn input_resolve(&mut self, base: &str, input: &Input) {
        let Some(resolve) = input.resolve() else {
            return;
        };
        let path = format!("{base}.resolve");
        let listener = match input {
            Input::Rtmp(i) => i.mode == RtmpMode::Listener,
            Input::Srt(i) => i.mode == SrtMode::Listener,
            _ => false,
        };
        if listener {
            self.error(
                &path,
                "only applies to an input in caller mode: a listener has no address to resolve",
            );
        }
        if matches!(input, Input::Srt(i) if i.bonding.is_some()) {
            self.error(
                &path,
                "is not possible on a bonded SRT input: bonding connects over its configured `paths`",
            );
        }
        self.hook_reference(
            &format!("{path}.hook"),
            &resolve.hook,
            Wanted::InputResolve,
            "the configured address is used",
        );
        self.hook_params(&format!("{path}.params"), &resolve.params);
    }

    /// The `resolve` binding of an output (`push.resolve` of an HLS or DASH output).
    pub(super) fn output_resolve(&mut self, base: &str, output: &Output) {
        let Some(resolve) = output.resolve() else {
            return;
        };
        let path = match output {
            Output::Hls(_) | Output::Dash(_) => format!("{base}.push.resolve"),
            _ => format!("{base}.resolve"),
        };
        let listener = match output {
            Output::Rtmp(o) => o.mode == RtmpOutputMode::Listener,
            Output::Srt(o) => o.mode == SrtMode::Listener,
            _ => false,
        };
        if listener {
            self.error(
                &path,
                "only applies to an output that pushes: a listener has no destination to resolve",
            );
        }
        if matches!(output, Output::Srt(o) if o.bonding.is_some()) {
            self.error(
                &path,
                "is not possible on a bonded SRT output: bonding connects over its configured `paths`",
            );
        }
        self.hook_reference(
            &format!("{path}.hook"),
            &resolve.hook,
            Wanted::OutputResolve,
            "the configured address and credentials are used",
        );
        self.hook_params(&format!("{path}.params"), &resolve.params);
    }

    /// An `epg.sources[]` entry of type `hook`.
    pub(super) fn hook_source(&mut self, base: &str, s: &EpgSource) {
        for (name, set) in [
            ("url", s.url.is_some()),
            ("path", s.path.is_some()),
            ("timezone", s.timezone.is_some()),
            ("stream", s.stream.is_some()),
            ("adapter", s.adapter.is_some()),
            ("input", s.input.is_some()),
            ("tables", s.tables.is_some()),
            ("services", s.services.is_some()),
            ("schedule", s.schedule.is_some()),
            ("days", s.days.is_some()),
        ] {
            if set {
                let only = if matches!(name, "url" | "path" | "timezone") {
                    "xmltv"
                } else {
                    "eit"
                };
                self.error(
                    &format!("{base}.{name}"),
                    format!("only valid for sources of type {only:?}, not for \"hook\""),
                );
            }
        }
        self.range(
            &format!("{base}.refresh_s"),
            s.refresh_s.into(),
            60,
            u64::MAX,
        );
        match s.hook.as_deref() {
            None | Some("") => self.error(
                &format!("{base}.hook"),
                "is required: the id of an epg_fetch endpoint in hooks.endpoints",
            ),
            Some(hook) => self.hook_reference(
                &format!("{base}.hook"),
                hook,
                Wanted::EpgFetch,
                "the source stays empty",
            ),
        }
        self.hook_params(&format!("{base}.params"), &s.params);
    }

    /// Sources that are not of type `hook` have no hook keys.
    pub(super) fn no_hook_keys(&mut self, base: &str, s: &EpgSource) {
        for (name, set) in [("hook", s.hook.is_some()), ("params", !s.params.is_empty())] {
            if set {
                self.error(
                    &format!("{base}.{name}"),
                    "only valid for sources of type \"hook\"",
                );
            }
        }
    }

    /// A reference to an endpoint: it must exist, be of the wanted type, and a disabled one
    /// gets a warning saying what happens instead.
    pub(super) fn hook_reference(
        &mut self,
        path: &str,
        hook: &str,
        wanted: Wanted,
        when_disabled: &str,
    ) {
        let found = self
            .hook_endpoints
            .iter()
            .find(|(id, _, _)| id == hook)
            .map(|(_, kind, enabled)| (*kind, *enabled));
        match found {
            None => {
                let ids: Vec<&str> = self
                    .hook_endpoints
                    .iter()
                    .filter(|(_, kind, _)| *kind == wanted.kind())
                    .map(|(id, _, _)| id.as_str())
                    .collect();
                self.error(
                    path,
                    unknown_reference(hook, wanted.what(), "Settings \u{2192} Hooks", &ids),
                );
            }
            Some((kind, _)) if kind != wanted.kind() => self.error(
                path,
                format!(
                    "{hook:?} is a {kind} endpoint, not {}: pick an endpoint of type {}",
                    wanted.what(),
                    wanted.kind()
                ),
            ),
            Some((_, false)) => self.warn(
                path,
                format!("hook endpoint {hook:?} is disabled; {when_disabled}"),
            ),
            Some(_) => {}
        }
    }

    pub(super) fn hook_params(&mut self, base: &str, params: &BTreeMap<String, String>) {
        if params.len() > MAX_RESOLVE_PARAMS {
            self.error(
                base,
                format!(
                    "at most {MAX_RESOLVE_PARAMS} params are allowed (got {})",
                    params.len()
                ),
            );
        }
        for (name, value) in params {
            let path = format!("{base}.{name}");
            if name.is_empty() || name.chars().count() > MAX_RESOLVE_PARAM_LEN {
                self.error(
                    &path,
                    format!("a param name must be 1 to {MAX_RESOLVE_PARAM_LEN} characters"),
                );
            }
            if value.chars().count() > MAX_RESOLVE_PARAM_LEN {
                self.error(
                    &path,
                    format!("a param value must be at most {MAX_RESOLVE_PARAM_LEN} characters"),
                );
            }
        }
    }
}
