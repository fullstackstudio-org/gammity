//! Hooks: places where gammity asks an external HTTP endpoint (or, when the operator turned
//! scripts on in the config file, a local script) for a decision or for data.
//!
//! The definitions live in `hooks.endpoints`; an input binds one with `resolve`, an EPG source
//! of type `hook` names one. See docs/hooks.md.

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
}

impl HookEndpoint {
    /// The endpoint id, unique within `hooks.endpoints`.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::InputResolve(e) => &e.id,
            Self::ConfigValidate(e) => &e.id,
            Self::EpgFetch(e) => &e.id,
        }
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InputResolve(_) => "input_resolve",
            Self::ConfigValidate(_) => "config_validate",
            Self::EpgFetch(_) => "epg_fetch",
        }
    }

    /// The hook point the endpoint serves, as it is sent in the `X-Gammity-Hook` header.
    #[must_use]
    pub fn hook_point(&self) -> &'static str {
        match self {
            Self::InputResolve(_) => "input.resolve",
            Self::ConfigValidate(_) => "config.validate",
            Self::EpgFetch(_) => "epg.fetch",
        }
    }

    /// Whether the endpoint is enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        match self {
            Self::InputResolve(e) => e.enabled,
            Self::ConfigValidate(e) => e.enabled,
            Self::EpgFetch(e) => e.enabled,
        }
    }

    /// The URL of an HTTP endpoint.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::InputResolve(e) => e.url.as_deref(),
            Self::ConfigValidate(e) => e.url.as_deref(),
            Self::EpgFetch(e) => e.url.as_deref(),
        }
    }

    /// The script of a script endpoint.
    #[must_use]
    pub fn exec(&self) -> Option<&HookExec> {
        match self {
            Self::InputResolve(e) => e.exec.as_ref(),
            Self::ConfigValidate(e) => e.exec.as_ref(),
            Self::EpgFetch(e) => e.exec.as_ref(),
        }
    }

    /// Whether the endpoint runs a local script instead of calling a URL.
    #[must_use]
    pub fn is_script(&self) -> bool {
        self.exec().is_some()
    }

    /// The signing secret of an HTTP endpoint.
    #[must_use]
    pub fn secret(&self) -> Option<&Secret> {
        match self {
            Self::InputResolve(e) => e.secret.as_ref(),
            Self::ConfigValidate(e) => e.secret.as_ref(),
            Self::EpgFetch(e) => e.secret.as_ref(),
        }
    }

    /// The extra request headers of an HTTP endpoint.
    #[must_use]
    pub fn headers(&self) -> &BTreeMap<String, Secret> {
        match self {
            Self::InputResolve(e) => &e.headers,
            Self::ConfigValidate(e) => &e.headers,
            Self::EpgFetch(e) => &e.headers,
        }
    }

    /// The timeout of one call, in milliseconds.
    #[must_use]
    pub fn timeout_ms(&self) -> u32 {
        match self {
            Self::InputResolve(e) => e.timeout_ms,
            Self::ConfigValidate(e) => e.timeout_ms,
            Self::EpgFetch(e) => e.timeout_ms,
        }
    }

    /// The most calls in flight at once: `max_concurrency`, else 8 for a URL and 2 for a
    /// script.
    #[must_use]
    pub fn max_concurrency(&self) -> u32 {
        let set = match self {
            Self::InputResolve(e) => e.max_concurrency,
            Self::ConfigValidate(e) => e.max_concurrency,
            Self::EpgFetch(e) => e.max_concurrency,
        };
        set.unwrap_or(if self.is_script() {
            DEFAULT_EXEC_CONCURRENCY
        } else {
            DEFAULT_URL_CONCURRENCY
        })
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

/// What an `input_resolve` endpoint does when it fails or does not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResolveOnError {
    /// The connect attempt fails and the normal backoff and failover take over. A younger
    /// earlier answer is still used first (see `max_stale_s`).
    #[default]
    Fail,
    /// Open the address configured on the input, as if it had no hook.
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
