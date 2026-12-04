//! Hooks: places where gammity asks an external HTTP endpoint (or, when the operator turned
//! scripts on in the config file, a local script) for a decision or for data.
//!
//! The definitions live in `hooks.endpoints`; an input or a push output binds one with
//! `resolve`, an EPG source of type `hook` or a provisioning source names one, and session
//! endpoints need no binding. See docs/hooks.md.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};
use crate::secret::Secret;

/// Most entries of `resolve.params`.
pub const MAX_RESOLVE_PARAMS: usize = 16;
/// Longest key or value in `resolve.params`, in characters.
pub const MAX_RESOLVE_PARAM_LEN: usize = 256;
/// Most arguments of a script.
pub const MAX_EXEC_ARGS: usize = 32;
/// Longest script argument, in characters.
pub const MAX_EXEC_ARG_LEN: usize = 1024;
/// Most environment variables of a script.
pub const MAX_EXEC_ENV: usize = 32;
/// Default of `max_concurrency` for an endpoint with a `url`.
pub const DEFAULT_URL_CONCURRENCY: u32 = 8;
/// Default of `max_concurrency` for an endpoint with an `exec` script.
pub const DEFAULT_EXEC_CONCURRENCY: u32 = 2;
/// Largest `max_concurrency` of an endpoint with a `url`.
pub const MAX_URL_CONCURRENCY: u32 = 256;
/// Largest `max_concurrency` of an endpoint with an `exec` script.
pub const MAX_EXEC_CONCURRENCY: u32 = 16;
/// Largest `batch_max` of a `session_events` endpoint.
pub const MAX_SESSION_BATCH: u32 = 1000;

/// The `hooks` section: external endpoints gammity calls at fixed points. See docs/hooks.md.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Hooks {
    /// The hook endpoints. Each one is called with a signed JSON request at the point its
    /// `type` names. A hook never runs per packet, and a slow or dead hook never stalls a
    /// stream. Applies live: the next call uses the new definition, nothing restarts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<HookEndpoint>,
}

/// One hook endpoint. The `type` key selects the hook point it serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HookEndpoint {
    /// `input.resolve`: gives an input its address (and credentials) at connect time, for
    /// example a signed CDN URL that expires. Bound per input with `inputs[].resolve`.
    InputResolve(InputResolveHook),
    /// `config.validate`: is asked about every config change made through the API or the
    /// dashboard, after the built-in checks, and may refuse it.
    ConfigValidate(ConfigValidateHook),
    /// `epg.fetch`: delivers an EPG that is not XMLTV, in the gammity EPG JSON, to an
    /// `epg.sources` entry of type `hook`.
    EpgFetch(EpgFetchHook),
    /// `output.resolve`: gives a push output its destination and credentials at connect
    /// time, for example an RTMP stream key from a vault or temporary S3 credentials. Bound
    /// per output with `outputs[].resolve` (or `outputs[].push.resolve` for HLS and DASH).
    OutputResolve(OutputResolveHook),
    /// `session.start`, `session.update` and `session.end`: receives the viewer sessions of
    /// every stream (or of the streams it selects) in ordered batches, at least once, for
    /// billing and audience figures.
    SessionEvents(SessionEventsHook),
    /// `source.discover`: delivers a provider's channel list to a `provisioning.sources`
    /// entry, which turns it into streams.
    SourceDiscover(SourceDiscoverHook),
}

/// Runs `$body` with `$e` bound to the struct inside whichever variant `$endpoint` is. Every
/// endpoint struct has the common keys, so the accessors of [`HookEndpoint`] are one-liners.
macro_rules! on_endpoint {
    ($endpoint:expr, $e:ident => $body:expr) => {
        match $endpoint {
            HookEndpoint::InputResolve($e) => $body,
            HookEndpoint::ConfigValidate($e) => $body,
            HookEndpoint::EpgFetch($e) => $body,
            HookEndpoint::OutputResolve($e) => $body,
            HookEndpoint::SessionEvents($e) => $body,
            HookEndpoint::SourceDiscover($e) => $body,
        }
    };
}

impl HookEndpoint {
    /// The endpoint id, unique within `hooks.endpoints`.
    #[must_use]
    pub fn id(&self) -> &str {
        on_endpoint!(self, e => &e.id)
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InputResolve(_) => "input_resolve",
            Self::ConfigValidate(_) => "config_validate",
            Self::EpgFetch(_) => "epg_fetch",
            Self::OutputResolve(_) => "output_resolve",
            Self::SessionEvents(_) => "session_events",
            Self::SourceDiscover(_) => "source_discover",
        }
    }

    /// The hook point the endpoint serves, as it is sent in the `X-Gammity-Hook` header.
    #[must_use]
    pub fn hook_point(&self) -> &'static str {
        match self {
            Self::InputResolve(_) => "input.resolve",
            Self::ConfigValidate(_) => "config.validate",
            Self::EpgFetch(_) => "epg.fetch",
            Self::OutputResolve(_) => "output.resolve",
            Self::SessionEvents(_) => "session.events",
            Self::SourceDiscover(_) => "source.discover",
        }
    }

    /// Whether the endpoint is enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        on_endpoint!(self, e => e.enabled)
    }

    /// The URL of an HTTP endpoint.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        on_endpoint!(self, e => e.url.as_deref())
    }

    /// The script of a script endpoint.
    #[must_use]
    pub fn exec(&self) -> Option<&HookExec> {
        on_endpoint!(self, e => e.exec.as_ref())
    }

    /// Whether the endpoint runs a local script instead of calling a URL.
    #[must_use]
    pub fn is_script(&self) -> bool {
        self.exec().is_some()
    }

    /// The signing secret of an HTTP endpoint.
    #[must_use]
    pub fn secret(&self) -> Option<&Secret> {
        on_endpoint!(self, e => e.secret.as_ref())
    }

    /// The extra request headers of an HTTP endpoint.
    #[must_use]
    pub fn headers(&self) -> &BTreeMap<String, Secret> {
        on_endpoint!(self, e => &e.headers)
    }

    /// The timeout of one call, in milliseconds.
    #[must_use]
    pub fn timeout_ms(&self) -> u32 {
        on_endpoint!(self, e => e.timeout_ms)
    }

    /// The most calls in flight at once: `max_concurrency`, else 8 for a URL and 2 for a
    /// script. A `session_events` endpoint delivers one batch at a time, in order: always 1.
    #[must_use]
    pub fn max_concurrency(&self) -> u32 {
        if matches!(self, Self::SessionEvents(_)) {
            return 1;
        }
        let set = match self {
            Self::InputResolve(e) => e.max_concurrency,
            Self::ConfigValidate(e) => e.max_concurrency,
            Self::EpgFetch(e) => e.max_concurrency,
            Self::OutputResolve(e) => e.max_concurrency,
            Self::SourceDiscover(e) => e.max_concurrency,
            Self::SessionEvents(_) => None,
        };
        set.unwrap_or(if self.is_script() {
            DEFAULT_EXEC_CONCURRENCY
        } else {
            DEFAULT_URL_CONCURRENCY
        })
    }

    /// The `max_concurrency` key as written (a `session_events` endpoint never accepts one;
    /// validation rejects it).
    #[must_use]
    pub fn max_concurrency_setting(&self) -> Option<u32> {
        match self {
            Self::InputResolve(e) => e.max_concurrency,
            Self::ConfigValidate(e) => e.max_concurrency,
            Self::EpgFetch(e) => e.max_concurrency,
            Self::OutputResolve(e) => e.max_concurrency,
            Self::SessionEvents(e) => e.max_concurrency,
            Self::SourceDiscover(e) => e.max_concurrency,
        }
    }

    /// The `allowed_hosts` of an endpoint that has them (`input_resolve`, `output_resolve`,
    /// `source_discover`).
    #[must_use]
    pub fn allowed_hosts(&self) -> &[String] {
        match self {
            Self::InputResolve(e) => &e.allowed_hosts,
            Self::OutputResolve(e) => &e.allowed_hosts,
            Self::SourceDiscover(e) => &e.allowed_hosts,
            Self::ConfigValidate(_) | Self::EpgFetch(_) | Self::SessionEvents(_) => &[],
        }
    }
}

/// A local script that serves a hook instead of a URL. **Insecure**: the script runs with the
/// rights of the user gammity runs as, and only when `settings.hook_scripts.enabled` is on,
/// which can be set in the config file only (not through the dashboard or the API). The
/// request JSON arrives on stdin and the answer is read from stdout; see docs/hooks.md.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookExec {
    /// File name of the script in `settings.hook_scripts.dir`, without a path, for example
    /// `resolve.py`. The file must be an executable regular file owned by root or by the user
    /// gammity runs as, and not writable by group or others.
    #[schemars(regex(pattern = r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$"))]
    pub file: String,
    /// Arguments, as a list: they are passed as they are, with no shell. Request data never
    /// reaches the command line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variables of the script, added to a clean environment. The values are
    /// secrets. `PATH`, `LD_*` and `GAMMITY_HOOK*` cannot be set.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, Secret>,
}

/// What an `input_resolve` or `output_resolve` endpoint does when it fails or does not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResolveOnError {
    /// The connect attempt fails and the normal backoff and failover take over. A younger
    /// earlier answer is still used first (see `max_stale_s`).
    #[default]
    Fail,
    /// Open the address configured on the input or output, as if it had no hook.
    Configured,
}

/// What a `config_validate` endpoint does when it fails or does not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValidateOnError {
    /// The change is allowed, so a dead policy service never locks the dashboard.
    #[default]
    Allow,
    /// The change is refused while the endpoint cannot be asked. The config file can still
    /// be edited.
    Deny,
}

/// An `input.resolve` endpoint: answers with the address of an input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputResolveHook {
    /// Unique id; `inputs[].resolve.hook` refers to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not called: an input bound to one opens its configured address.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the request. Exactly one of `url` and
    /// `exec`. Redirects are never followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A local script instead of a URL. Insecure, off unless `settings.hook_scripts.enabled`
    /// is set in the config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<HookExec>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the body. For a URL endpoint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Extra request headers (for example `Authorization`); the values are secrets. For a URL
    /// endpoint only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Timeout of one call, in milliseconds. Default: 3000.
    #[serde(
        default = "d::hook_timeout_ms::get",
        skip_serializing_if = "d::hook_timeout_ms::is"
    )]
    #[schemars(transform = d::hook_timeout_ms::schema)]
    #[schemars(range(min = 100, max = 30000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
    /// Seconds an answer is reused when it carries no `ttl_s` of its own. 0 (default) asks
    /// on every connect.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(max = 86400))]
    pub cache_s: u32,
    /// Seconds past its time-to-live an earlier answer may still be used while the endpoint
    /// fails. Default: 300.
    #[serde(
        default = "d::hook_max_stale_s::get",
        skip_serializing_if = "d::hook_max_stale_s::is"
    )]
    #[schemars(transform = d::hook_max_stale_s::schema)]
    #[schemars(range(max = 86400))]
    pub max_stale_s: u32,
    /// What happens when the endpoint fails or does not answer and no earlier answer can be
    /// used. Default: `fail`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ResolveOnError>)]
    pub on_error: ResolveOnError,
    /// Host names the endpoint may point an input at: names, `*.suffix` patterns or IP
    /// addresses. When set, an answer for any other host is refused. Loopback, link-local,
    /// unspecified and multicast addresses and `localhost` are refused unless listed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
}

/// A `config.validate` endpoint: may refuse a config change made through the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigValidateHook {
    /// Unique id; shown in front of the problems it reports.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not asked.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the request. Exactly one of `url` and
    /// `exec`. Redirects are never followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A local script instead of a URL. Insecure, off unless `settings.hook_scripts.enabled`
    /// is set in the config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<HookExec>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the body. For a URL endpoint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Extra request headers (for example `Authorization`); the values are secrets. For a URL
    /// endpoint only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Timeout of one call, in milliseconds. Default: 3000.
    #[serde(
        default = "d::hook_timeout_ms::get",
        skip_serializing_if = "d::hook_timeout_ms::is"
    )]
    #[schemars(transform = d::hook_timeout_ms::schema)]
    #[schemars(range(min = 100, max = 10000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
    /// What happens when the endpoint fails or does not answer. `allow` (default) lets the
    /// change through; `deny` refuses it, which also means that no change can be saved
    /// through the dashboard or the API while the endpoint is unreachable.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ValidateOnError>)]
    pub on_error: ValidateOnError,
}

/// An `epg.fetch` endpoint: delivers the guide of an `epg.sources` entry of type `hook`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpgFetchHook {
    /// Unique id; `epg.sources[].hook` refers to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not called: a source that names one stays empty.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the request. Exactly one of `url` and
    /// `exec`. Redirects are never followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A local script instead of a URL. Insecure, off unless `settings.hook_scripts.enabled`
    /// is set in the config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<HookExec>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the body. For a URL endpoint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Extra request headers (for example `Authorization`); the values are secrets. For a URL
    /// endpoint only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Timeout of one call, in milliseconds. Default: 30000.
    #[serde(
        default = "d::epg_hook_timeout_ms::get",
        skip_serializing_if = "d::epg_hook_timeout_ms::is"
    )]
    #[schemars(transform = d::epg_hook_timeout_ms::schema)]
    #[schemars(range(min = 1000, max = 300000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
}

/// The binding of an input to an `input_resolve` endpoint: the input's address and credentials
/// are asked from the hook when it connects. For `http`, `hls` and `rtsp` inputs and for `rtmp`
/// and `srt` inputs in caller mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputResolve {
    /// Id of an `input_resolve` endpoint in `hooks.endpoints`.
    pub hook: String,
    /// Values sent to the hook with every call (at most 16 entries of 256 characters), for
    /// example the channel name at the provider. They are shown in the dashboard and the API:
    /// do not put credentials here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

/// `settings.hook_scripts`: whether hook endpoints may run local scripts. **Insecure by
/// nature**: a script runs with the rights of the user gammity runs as. The switch is read
/// from the config file once, at start: it cannot be changed through the dashboard, the API,
/// an import, a restore or the cluster, and a change in the file needs a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct HookScripts {
    /// Allow hook endpoints with an `exec` script to run. Off by default: without it a script
    /// endpoint never runs. Only read from the config file at start.
    #[serde(skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub enabled: bool,
    /// The directory the scripts are looked up in; `exec.file` is a name in it. Keep it owned
    /// by root and not writable by others. Default: `/etc/gammity/hooks.d`.
    #[serde(skip_serializing_if = "d::hook_scripts_dir::is")]
    #[schemars(transform = d::hook_scripts_dir::schema)]
    pub dir: String,
    /// When gammity runs as root: the user id the scripts run as instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    /// When gammity runs as root: the group id the scripts run as instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
}

impl Default for HookScripts {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: d::hook_scripts_dir::get(),
            uid: None,
            gid: None,
        }
    }
}

/// An `output.resolve` endpoint: answers with the destination and credentials of a push
/// output at connect time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputResolveHook {
    /// Unique id; `outputs[].resolve.hook` and `outputs[].push.resolve.hook` refer to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not called: an output bound to one connects to its configured
    /// address with its configured credentials.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the request. Exactly one of `url` and
    /// `exec`. Redirects are never followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A local script instead of a URL. Insecure, off unless `settings.hook_scripts.enabled`
    /// is set in the config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<HookExec>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the body. For a URL endpoint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Extra request headers (for example `Authorization`); the values are secrets. For a URL
    /// endpoint only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Timeout of one call, in milliseconds. Default: 3000.
    #[serde(
        default = "d::hook_timeout_ms::get",
        skip_serializing_if = "d::hook_timeout_ms::is"
    )]
    #[schemars(transform = d::hook_timeout_ms::schema)]
    #[schemars(range(min = 100, max = 30000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
    /// Seconds an answer is reused when it carries no `ttl_s` of its own. 0 (default) asks
    /// on every connect.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(max = 86400))]
    pub cache_s: u32,
    /// Seconds past its time-to-live an earlier answer may still be used while the endpoint
    /// fails (never after the destination refused the credentials). Default: 300.
    #[serde(
        default = "d::hook_max_stale_s::get",
        skip_serializing_if = "d::hook_max_stale_s::is"
    )]
    #[schemars(transform = d::hook_max_stale_s::schema)]
    #[schemars(range(max = 86400))]
    pub max_stale_s: u32,
    /// What happens when the endpoint fails or does not answer and no earlier answer can be
    /// used. `fail` (default): the output does not connect and its normal reconnect backoff
    /// is the retry. `configured`: the output connects with its configured address and
    /// credentials, as if it had no hook.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ResolveOnError>)]
    pub on_error: ResolveOnError,
    /// Host names the endpoint may point an output at: names, `*.suffix` patterns or IP
    /// addresses. Without it, an answer's `url` must have the host of the configured address
    /// (the key, the credentials, the path and the query may change), so a mistaken or
    /// compromised hook cannot send the stream elsewhere. Loopback, link-local, unspecified
    /// and multicast addresses and `localhost` are refused unless listed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
}

/// The events a `session_events` endpoint can be sent.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SessionHookEvent {
    /// A viewer session started (`session.start`).
    Start,
    /// A progress record of every session still open, every `update_s` seconds
    /// (`session.update`), for accounting of sessions that run for days.
    Update,
    /// A viewer session ended (`session.end`), with its duration and bytes.
    End,
}

impl SessionHookEvent {
    /// The name as it appears in the `events` key.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Update => "update",
            Self::End => "end",
        }
    }

    /// The event name in the delivered batch (`session.start`, ...).
    #[must_use]
    pub fn event_name(self) -> &'static str {
        match self {
            Self::Start => "session.start",
            Self::Update => "session.update",
            Self::End => "session.end",
        }
    }
}

/// A `session.*` endpoint: receives the viewer sessions in ordered, at-least-once batches
/// that are kept on disk until the receiver acknowledges them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionEventsHook {
    /// Unique id; also the name of its spool directory below `settings.data_dir`.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints receive nothing and keep no spool.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the batches. Exactly one of `url` and
    /// `exec`. Redirects are never followed. Sessions are personal data: use `https://` and
    /// a `secret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A local script instead of a URL. Insecure, off unless `settings.hook_scripts.enabled`
    /// is set in the config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<HookExec>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the body. For a URL endpoint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Extra request headers (for example `Authorization`); the values are secrets. For a URL
    /// endpoint only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Timeout of one batch, in milliseconds. Default: 10000.
    #[serde(
        default = "d::session_hook_timeout_ms::get",
        skip_serializing_if = "d::session_hook_timeout_ms::is"
    )]
    #[schemars(transform = d::session_hook_timeout_ms::schema)]
    #[schemars(range(min = 1000, max = 60000))]
    pub timeout_ms: u32,
    /// Not accepted: batches are delivered one at a time, in order. Parsed only so that
    /// validation can say so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub max_concurrency: Option<u32>,
    /// Which events to deliver: a list of `start`, `update` and `end`. Empty (default):
    /// `start` and `end`. `update` needs `update_s`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<SessionHookEvent>,
    /// Seconds between the progress records (`session.update`) of every session still open.
    /// 0 (default) is off, else 60 to 86400.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(max = 86400))]
    pub update_s: u32,
    /// Only the sessions of these streams: stream ids or `tag:<tag>`. Empty (default): every
    /// stream.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<String>,
    /// Most events in one batch. Default: 200.
    #[serde(
        default = "d::session_hook_batch_max::get",
        skip_serializing_if = "d::session_hook_batch_max::is"
    )]
    #[schemars(transform = d::session_hook_batch_max::schema)]
    #[schemars(range(min = 1, max = 1000))]
    pub batch_max: u32,
    /// Longest wait, in milliseconds, for a batch to fill before it is sent. Default: 1000.
    #[serde(
        default = "d::session_hook_batch_ms::get",
        skip_serializing_if = "d::session_hook_batch_ms::is"
    )]
    #[schemars(transform = d::session_hook_batch_ms::schema)]
    #[schemars(range(min = 100, max = 60000))]
    pub batch_ms: u32,
    /// Size of the on-disk spool in MiB. When the receiver stays away and the spool is full,
    /// the oldest events are dropped (and counted). Default: 64.
    #[serde(
        default = "d::session_hook_spool_mb::get",
        skip_serializing_if = "d::session_hook_spool_mb::is"
    )]
    #[schemars(transform = d::session_hook_spool_mb::schema)]
    #[schemars(range(min = 1, max = 4096))]
    pub spool_mb: u32,
    /// Seconds an undelivered event is kept; older events are dropped (and counted).
    /// Default: 86400.
    #[serde(
        default = "d::session_hook_max_age_s::get",
        skip_serializing_if = "d::session_hook_max_age_s::is"
    )]
    #[schemars(transform = d::session_hook_max_age_s::schema)]
    #[schemars(range(min = 60, max = 604800))]
    pub max_age_s: u32,
}

impl SessionEventsHook {
    /// The events delivered: `events`, or `start` and `end` when it is empty. `update` is
    /// left out while `update_s` is 0.
    #[must_use]
    pub fn effective_events(&self) -> Vec<SessionHookEvent> {
        let mut out: Vec<SessionHookEvent> = if self.events.is_empty() {
            vec![SessionHookEvent::Start, SessionHookEvent::End]
        } else {
            let mut set = self.events.clone();
            set.sort_unstable();
            set.dedup();
            set
        };
        if self.update_s == 0 {
            out.retain(|e| *e != SessionHookEvent::Update);
        }
        out
    }
}

/// A `source.discover` endpoint: delivers the channel list of a provider to a
/// `provisioning.sources` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceDiscoverHook {
    /// Unique id; `provisioning.sources[].hook` refers to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not called: a source that names one keeps its last answer.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the request. Exactly one of `url` and
    /// `exec`. Redirects are never followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A local script instead of a URL. Insecure, off unless `settings.hook_scripts.enabled`
    /// is set in the config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<HookExec>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the body. For a URL endpoint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Extra request headers (for example `Authorization`); the values are secrets. For a URL
    /// endpoint only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Timeout of one call, in milliseconds. Default: 30000.
    #[serde(
        default = "d::epg_hook_timeout_ms::get",
        skip_serializing_if = "d::epg_hook_timeout_ms::is"
    )]
    #[schemars(transform = d::epg_hook_timeout_ms::schema)]
    #[schemars(range(min = 1000, max = 300000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
    /// Host names the channels' inputs may point at: names, `*.suffix` patterns or IP
    /// addresses. When set, a channel with an input on any other host is refused. Loopback,
    /// link-local and unspecified addresses and `localhost` are refused unless listed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
}

/// The binding of a push output to an `output_resolve` endpoint: the output's destination and
/// credentials are asked from the hook when it connects. For `rtmp` outputs in push mode,
/// `srt` outputs in caller mode and `http_push` outputs, and (as `push.resolve`) for the
/// upload of `hls` and `dash` outputs. The configured address stays required: it is the label,
/// the fallback and the host the answer is checked against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputResolve {
    /// Id of an `output_resolve` endpoint in `hooks.endpoints`.
    pub hook: String,
    /// Values sent to the hook with every call (at most 16 entries of 256 characters), for
    /// example the channel at the platform. They are shown in the dashboard and the API: do
    /// not put credentials here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}
