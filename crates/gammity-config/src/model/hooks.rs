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
    /// `input.select`: advises the failover controller which input of a stream to prefer or
    /// avoid. Bound per stream with `streams[].backup.select`.
    InputSelect(InputSelectHook),
    /// `play.redirect`: tells a balancer node where to send a viewer (HTTP only). Bound with
    /// `cluster.balancer.redirect`.
    PlayRedirect(PlayRedirectHook),
    /// `stream.metadata`: delivers names, descriptions, logos and the like of existing streams
    /// to a `provisioning.sources` entry of type `metadata`.
    StreamMetadata(StreamMetadataHook),
    /// `scte35.decide`: asked once per ad break whether to pass it, switch to a slate or
    /// switch to another input. Bound per stream with `streams[].processing.scte35.decide`.
    Scte35Decide(Scte35DecideHook),
    /// `alert.enrich`: adds fields to an alert, and may suppress it, before an alert exporter
    /// sends it. Bound per exporter with `monitoring.exporters[].enrich`.
    AlertEnrich(AlertEnrichHook),
    /// `record.done`: receives one event per finished recording unit in ordered batches, at
    /// least once, for archiving and post-processing.
    RecordDone(RecordDoneHook),
    /// `config.changed`: receives every config change, whatever its origin, in ordered
    /// batches, at least once, for example to commit each version to git.
    ConfigChanged(ConfigChangedHook),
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
            HookEndpoint::InputSelect($e) => $body,
            HookEndpoint::PlayRedirect($e) => $body,
            HookEndpoint::StreamMetadata($e) => $body,
            HookEndpoint::Scte35Decide($e) => $body,
            HookEndpoint::AlertEnrich($e) => $body,
            HookEndpoint::RecordDone($e) => $body,
            HookEndpoint::ConfigChanged($e) => $body,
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
            Self::InputSelect(_) => "input_select",
            Self::PlayRedirect(_) => "play_redirect",
            Self::StreamMetadata(_) => "stream_metadata",
            Self::Scte35Decide(_) => "scte35_decide",
            Self::AlertEnrich(_) => "alert_enrich",
            Self::RecordDone(_) => "record_done",
            Self::ConfigChanged(_) => "config_changed",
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
            Self::InputSelect(_) => "input.select",
            Self::PlayRedirect(_) => "play.redirect",
            Self::StreamMetadata(_) => "stream.metadata",
            Self::Scte35Decide(_) => "scte35.decide",
            Self::AlertEnrich(_) => "alert.enrich",
            Self::RecordDone(_) => "record.done",
            Self::ConfigChanged(_) => "config.changed",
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
    /// script. A notify endpoint delivers one batch at a time, in order: always 1.
    #[must_use]
    pub fn max_concurrency(&self) -> u32 {
        if self.is_notify() {
            return 1;
        }
        let set = match self {
            Self::InputResolve(e) => e.max_concurrency,
            Self::ConfigValidate(e) => e.max_concurrency,
            Self::EpgFetch(e) => e.max_concurrency,
            Self::OutputResolve(e) => e.max_concurrency,
            Self::SourceDiscover(e) => e.max_concurrency,
            Self::InputSelect(e) => e.max_concurrency,
            Self::PlayRedirect(e) => e.max_concurrency,
            Self::StreamMetadata(e) => e.max_concurrency,
            Self::Scte35Decide(e) => e.max_concurrency,
            Self::AlertEnrich(e) => e.max_concurrency,
            Self::SessionEvents(_) | Self::RecordDone(_) | Self::ConfigChanged(_) => None,
        };
        set.unwrap_or(if self.is_script() {
            DEFAULT_EXEC_CONCURRENCY
        } else {
            DEFAULT_URL_CONCURRENCY
        })
    }

    /// The `max_concurrency` key as written (a notify endpoint never accepts one; validation
    /// rejects it).
    #[must_use]
    pub fn max_concurrency_setting(&self) -> Option<u32> {
        match self {
            Self::InputResolve(e) => e.max_concurrency,
            Self::ConfigValidate(e) => e.max_concurrency,
            Self::EpgFetch(e) => e.max_concurrency,
            Self::OutputResolve(e) => e.max_concurrency,
            Self::SessionEvents(e) => e.max_concurrency,
            Self::SourceDiscover(e) => e.max_concurrency,
            Self::InputSelect(e) => e.max_concurrency,
            Self::PlayRedirect(e) => e.max_concurrency,
            Self::StreamMetadata(e) => e.max_concurrency,
            Self::Scte35Decide(e) => e.max_concurrency,
            Self::AlertEnrich(e) => e.max_concurrency,
            Self::RecordDone(e) => e.max_concurrency,
            Self::ConfigChanged(e) => e.max_concurrency,
        }
    }

    /// Whether the endpoint is of the notify class: events delivered in ordered batches from
    /// an on-disk spool (`session_events`, `record_done`, `config_changed`). Such an endpoint
    /// delivers one batch at a time and accepts no `max_concurrency`.
    #[must_use]
    pub fn is_notify(&self) -> bool {
        matches!(
            self,
            Self::SessionEvents(_) | Self::RecordDone(_) | Self::ConfigChanged(_)
        )
    }

    /// The `allowed_hosts` of an endpoint that has them (`input_resolve`, `output_resolve`,
    /// `source_discover`, `play_redirect`).
    #[must_use]
    pub fn allowed_hosts(&self) -> &[String] {
        match self {
            Self::InputResolve(e) => &e.allowed_hosts,
            Self::OutputResolve(e) => &e.allowed_hosts,
            Self::SourceDiscover(e) => &e.allowed_hosts,
            Self::PlayRedirect(e) => &e.allowed_hosts,
            Self::ConfigValidate(_)
            | Self::EpgFetch(_)
            | Self::SessionEvents(_)
            | Self::InputSelect(_)
            | Self::StreamMetadata(_)
            | Self::Scte35Decide(_)
            | Self::AlertEnrich(_)
            | Self::RecordDone(_)
            | Self::ConfigChanged(_) => &[],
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

/// An `input.select` endpoint: advises the failover controller which input of a stream to
/// prefer or avoid. It never switches anything itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputSelectHook {
    /// Unique id; `streams[].backup.select.hook` refers to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not asked: a stream bound to one fails over by its own rules.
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
}

/// A `play.redirect` endpoint: tells a balancer node where to send a viewer. HTTP only: there is
/// no script variant. It can never refuse a viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayRedirectHook {
    /// Unique id; `cluster.balancer.redirect.hook` refers to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not asked: the balancer uses its own choice.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the request (required). Redirects are never
    /// followed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Not accepted: `play.redirect` is HTTP only. Parsed only so that validation can say so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub exec: Option<HookExec>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the body. For a URL endpoint only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Extra request headers (for example `Authorization`); the values are secrets. For a URL
    /// endpoint only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Timeout of one call, in milliseconds. A balancer must answer fast, so the default is
    /// short. Default: 500.
    #[serde(
        default = "d::hook_redirect_timeout_ms::get",
        skip_serializing_if = "d::hook_redirect_timeout_ms::is"
    )]
    #[schemars(transform = d::hook_redirect_timeout_ms::schema)]
    #[schemars(range(min = 50, max = 5000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
    /// Seconds an answer is reused when it carries no `ttl_s` of its own. 0 (default) asks
    /// for every request.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(max = 3600))]
    pub cache_s: u32,
    /// What an answer is cached under, a list of `stream`, `country`, `family` and `ip`.
    /// Empty (default): `stream` and `country`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cache_key: Vec<RedirectCacheKey>,
    /// Host names an answer's `url` may point at: names, `*.suffix` patterns or IP addresses.
    /// Required before a `url` answer is accepted; without it only `node` answers work.
    /// Loopback, link-local, unspecified and multicast addresses and `localhost` are refused
    /// unless listed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
}

/// A `stream.metadata` endpoint: delivers the descriptive fields (name, description, logo, ...) of
/// the streams a `provisioning.sources` entry of type `metadata` covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamMetadataHook {
    /// Unique id; `provisioning.sources[].hook` of a `metadata` source refers to it.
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
}

/// A `scte35.decide` endpoint: asked once per ad break what the stream does (pass, slate or
/// replace by another input of the stream).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scte35DecideHook {
    /// Unique id; `streams[].processing.scte35.decide.hook` refers to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not asked: every break passes.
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
    /// Timeout of one call, in milliseconds. The answer is only useful before the splice
    /// point, so the default is short. Default: 1000.
    #[serde(
        default = "d::hook_quick_timeout_ms::get",
        skip_serializing_if = "d::hook_quick_timeout_ms::is"
    )]
    #[schemars(transform = d::hook_quick_timeout_ms::schema)]
    #[schemars(range(min = 100, max = 5000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
}

/// An `alert.enrich` endpoint: adds fields to an alert before an exporter sends it, and may
/// suppress it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertEnrichHook {
    /// Unique id; `monitoring.exporters[].enrich.hook` refers to it.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints are not asked: alerts go out unchanged.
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
    /// Timeout of one call, in milliseconds. Default: 1000.
    #[serde(
        default = "d::hook_quick_timeout_ms::get",
        skip_serializing_if = "d::hook_quick_timeout_ms::is"
    )]
    #[schemars(transform = d::hook_quick_timeout_ms::schema)]
    #[schemars(range(min = 100, max = 10000))]
    pub timeout_ms: u32,
    /// Most calls in flight at the same time; further calls wait. Without a value a URL
    /// endpoint allows 8 and a script 2 (at most 256, and 16 for a script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrency: Option<u32>,
    /// Seconds an answer is reused for the same event kind, stream and input. 0 (default)
    /// asks for every alert.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(range(max = 3600))]
    pub cache_s: u32,
}

/// A `record.done` endpoint: receives one event per finished, immutable recording unit, in
/// ordered, at-least-once batches that are kept on disk until the receiver acknowledges them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordDoneHook {
    /// Unique id; also the name of its spool directory below `settings.data_dir`.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints receive nothing and keep no spool.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the batches. Exactly one of `url` and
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
    /// Which units to deliver: `extent` (a sealed 10-minute extent of the archive) and
    /// `programme` (a finished per-programme file, `streams[].dvr.programme_files`). Empty
    /// (default): `programme` for the streams that write programme files, `extent` for the
    /// others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub units: Vec<RecordUnit>,
    /// Only the recordings of these streams: stream ids or `tag:<tag>`. Empty (default):
    /// every stream.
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

/// A `config.changed` endpoint: receives one event per config change, whatever its origin, in
/// ordered, at-least-once batches that are kept on disk until the receiver acknowledges them.
/// Not the same as the alert event `config_changed`, which is a chat notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigChangedHook {
    /// Unique id; also the name of its spool directory below `settings.data_dir`.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled endpoints receive nothing and keep no spool.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// `http://` or `https://` URL that receives the batches. Exactly one of `url` and
    /// `exec`. Redirects are never followed. The events say who changed the config and to
    /// which revision; use `https://` and a `secret` anyway.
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
    /// What an event carries. Both values are accepted and send the same event today: the
    /// origin, the actor and the short revision of the change, with no config content. The
    /// value is reserved for events that will carry more; set `config` only if you want to
    /// receive them when they do. Fetch the content of a revision with the config history
    /// routes.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ConfigChangedInclude>)]
    pub include: ConfigChangedInclude,
    /// Only changes from these origins. Empty (default): every origin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<ConfigChangeOrigin>,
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

/// What an answer of a `play_redirect` endpoint is cached under (`cache_key`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RedirectCacheKey {
    /// The stream id.
    Stream,
    /// The viewer's country, from the GeoIP database.
    Country,
    /// The delivery family (`hls`, `dash`, `http_ts`, ...).
    Family,
    /// The viewer's IP address.
    Ip,
}

impl RedirectCacheKey {
    /// The default of `cache_key`: `stream` and `country`.
    pub const DEFAULT: [Self; 2] = [Self::Stream, Self::Country];

    /// The name as it appears in `cache_key`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Country => "country",
            Self::Family => "family",
            Self::Ip => "ip",
        }
    }
}

/// The units a `record_done` endpoint can be sent.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RecordUnit {
    /// A sealed extent of the archive (10 minutes).
    Extent,
    /// A finished per-programme file.
    Programme,
}

impl RecordUnit {
    /// The name as it appears in `units`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extent => "extent",
            Self::Programme => "programme",
        }
    }
}

/// What a `config_changed` event carries (`include`). Reserved: today every event carries the
/// origin, the actor and the revision only, whichever value is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfigChangedInclude {
    /// The default: what the change was (origin, actor, revision). Reserved for the paths
    /// that changed.
    #[default]
    Changes,
    /// Reserved for the whole config, redacted as in `GET /config`. Not sent yet.
    Config,
}

/// Where a config change came from (`origin` of a `config_changed` event).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConfigChangeOrigin {
    /// The API or the dashboard.
    Api,
    /// The config file changed on disk and was reloaded.
    File,
    /// A restore of an earlier version.
    Restore,
    /// An import of a whole config.
    Import,
    /// Pushed by the cluster controller.
    Cluster,
    /// An applied provisioning proposal.
    Provision,
    /// The config as it was loaded at start.
    Start,
}

impl ConfigChangeOrigin {
    /// The name as it appears in `origins`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::File => "file",
            Self::Restore => "restore",
            Self::Import => "import",
            Self::Cluster => "cluster",
            Self::Provision => "provision",
            Self::Start => "start",
        }
    }
}

/// The binding of a stream to an `input_select` endpoint (`streams[].backup.select`): the hook
/// advises which input to prefer or avoid. It is asked in a background task, never inside the
/// failover controller, and its advice lapses by itself, so a dead hook always ends in plain
/// automatic failover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputSelect {
    /// Id of an `input_select` endpoint in `hooks.endpoints`.
    pub hook: String,
    /// Values sent to the hook with every call (at most 16 entries of 256 characters). They
    /// are shown in the dashboard and the API: do not put credentials here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// Seconds between two questions besides the ones asked at start and after every input
    /// health change or switch. 0 asks on events only, else 10 to 3600. Default: 60.
    #[serde(
        default = "d::select_refresh_s::get",
        skip_serializing_if = "d::select_refresh_s::is"
    )]
    #[schemars(transform = d::select_refresh_s::schema)]
    #[schemars(range(max = 3600))]
    pub refresh_s: u32,
}

/// The binding of the balancer to a `play_redirect` endpoint (`cluster.balancer.redirect`):
/// a balancer node asks the hook before it answers a `/lb/...` request with `302`. HTTP only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BalancerRedirect {
    /// Id of a `play_redirect` endpoint in `hooks.endpoints`.
    pub hook: String,
}

/// The binding of the ad breaks of a stream to a `scte35_decide` endpoint
/// (`processing.scte35.decide`): asked once per break, the hook says whether the stream passes
/// it, switches to a slate, or switches to another input for a while.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scte35Decide {
    /// Id of a `scte35_decide` endpoint in `hooks.endpoints`.
    pub hook: String,
    /// Values sent to the hook with every call (at most 16 entries of 256 characters). They
    /// are shown in the dashboard and the API: do not put credentials here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// Id of the input of this stream that the answer `slate` switches to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slate: Option<String>,
    /// Longest an ad break may take over the stream, in seconds (1 to 3600). Default: 600.
    #[serde(
        default = "d::scte35_max_break_s::get",
        skip_serializing_if = "d::scte35_max_break_s::is"
    )]
    #[schemars(transform = d::scte35_max_break_s::schema)]
    #[schemars(range(min = 1, max = 3600))]
    pub max_break_s: u32,
}

/// The binding of an alert exporter to an `alert_enrich` endpoint (`monitoring.exporters[].enrich`):
/// asked in the exporter's own sink worker, so the alert producer never waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertEnrich {
    /// Id of an `alert_enrich` endpoint in `hooks.endpoints`.
    pub hook: String,
    /// Let the hook drop an alert for this exporter (`suppress: true` in its answer). Off by
    /// default: a hook that can only add fields cannot lose an alert.
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub may_suppress: bool,
}
