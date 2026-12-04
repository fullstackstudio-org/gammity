//! HTTP push: gammity uploads its HLS or DASH output, or a transport stream, to a
//! server it does not run (an origin, a CDN ingest, an S3-compatible object store).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default, is_false};
use super::hooks::OutputResolve;
use crate::secret::Secret;

/// HTTP method of an upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub enum PushMethod {
    /// `PUT` (WebDAV, S3, nginx with `dav_methods`, most origins).
    #[default]
    #[serde(rename = "PUT")]
    Put,
    /// `POST`.
    #[serde(rename = "POST")]
    Post,
}

impl PushMethod {
    /// The method as sent on the wire.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Put => "PUT",
            Self::Post => "POST",
        }
    }
}

/// How an upload authenticates. The `type` key selects the variant.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PushAuth {
    /// No `Authorization` header (put credentials in `headers` if the server wants another
    /// scheme).
    #[default]
    None,
    /// HTTP basic authentication.
    Basic {
        /// User name.
        username: String,
        /// Password.
        password: Secret,
    },
    /// `Authorization: Bearer <token>`.
    Bearer {
        /// The token.
        token: Secret,
    },
    /// AWS Signature Version 4 (S3 and S3-compatible object stores). The payload is signed
    /// with its SHA-256, so plain `http://` endpoints work too.
    Sigv4 {
        /// The region, for example `eu-west-1` (`auto` or `us-east-1` for most
        /// S3-compatible stores).
        region: String,
        /// The service in the credential scope. Default: `s3`.
        #[serde(
            default = "d::push_sigv4_service::get",
            skip_serializing_if = "d::push_sigv4_service::is"
        )]
        #[schemars(transform = d::push_sigv4_service::schema)]
        service: String,
        /// The access key id.
        access_key: Secret,
        /// The secret access key.
        secret_key: Secret,
        /// The session token of temporary credentials (`x-amz-security-token`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_token: Option<Secret>,
    },
}

impl PushAuth {
    /// Whether this is [`PushAuth::None`].
    #[must_use]
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

/// Push delivery of an HLS or DASH output: every new segment and init segment, then
/// the playlists or the manifest that name them, is uploaded to `url`, and optionally
/// deleted again when it leaves the window. The output still serves the same files on its
/// own play path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpPush {
    /// The destination directory: a file `{base}/index.m3u8` of the output is sent to
    /// `{url}/index.m3u8`. Must be `http://` or `https://`; a query is kept on every
    /// request. Redirects are followed only within the same host.
    pub url: String,
    /// The method of the uploads. Default: `PUT`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PushMethod>)]
    pub method: PushMethod,
    /// Extra request headers. Values may be secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Authentication. Default: none.
    #[serde(default, skip_serializing_if = "PushAuth::is_none")]
    pub auth: PushAuth,
    /// Delete (`DELETE`) segments from the destination once they left the window. Default:
    /// off (leave that to a lifecycle rule of the store).
    #[serde(default, skip_serializing_if = "is_false")]
    #[schemars(extend("default" = false))]
    pub delete_old: bool,
    /// Timeout of one request in seconds. Default: 10.
    #[serde(
        default = "d::push_timeout_s::get",
        skip_serializing_if = "d::push_timeout_s::is"
    )]
    #[schemars(transform = d::push_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// Retries of a failed upload (connection errors, 408, 429 and 5xx), with a growing
    /// pause. Default: 3.
    #[serde(
        default = "d::push_retries::get",
        skip_serializing_if = "d::push_retries::is"
    )]
    #[schemars(transform = d::push_retries::schema)]
    pub retries: u32,
    /// Largest number of uploads waiting. When the destination is slower than the stream,
    /// the oldest waiting upload is dropped (and counted). Default: 64.
    #[serde(
        default = "d::push_queue::get",
        skip_serializing_if = "d::push_queue::is"
    )]
    #[schemars(transform = d::push_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask a hook for the destination and the credentials (`url`, `headers`, `auth`) before
    /// the first upload and again when they expire or the server refuses them, for example
    /// temporary S3 credentials. The configured `url` stays required: it is the fallback and
    /// the host the answer is checked against. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<OutputResolve>,
}

/// MPEG-TS pushed over one long HTTP request (`type: "http_push"`): a chunked `POST` or
/// `PUT` of the transport stream to a URL, reconnected when the connection ends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpPushOutput {
    /// Output id, unique within the stream.
    pub id: String,
    /// Disabled outputs are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Which components of the stream this output carries, by type (`{ "drop": [...] }` or
    /// `{ "keep": [...] }`), applied after the stream's processing. See "Component filters" in
    /// docs/outputs.md.
    #[serde(default, skip_serializing_if = "super::ComponentFilter::is_empty")]
    pub filter: super::ComponentFilter,
    /// The stage of a placed stream this output runs with: `ingest` (on the node
    /// that ingests the stream) or `deliver` (on every node of the stream's deliver groups).
    /// Default: `ingest` for push outputs (`udp`, `modulator`, an `srt` caller, `rtmp` push,
    /// `http_push`, `hls`/`dash` with `push`) and previews, `deliver` for the others. Only for
    /// streams with `placement`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::OutputStage>,
    /// Only for a stream with `transcode`: which part of the stream this output carries, a
    /// rendition id or `source` (the stream before transcoding). Default: the whole ABR
    /// ladder for `hls` and `dash`, the primary (first) rendition for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// In a hot-standby pair (`cluster.standby`): `active_only` sends only on the
    /// active node, `always` on both. Default: `active_only` for push outputs (`udp`,
    /// `modulator`, an `srt` caller, `rtmp` push, `http_push`, `hls`/`dash` with `push`),
    /// `always` for the others. Without `cluster.standby` it has no effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby: Option<super::OutputStandby>,
    /// The URL to send the stream to (`http://` or `https://`). Redirects are followed only
    /// within the same host.
    pub url: String,
    /// The method. Default: `POST`.
    #[serde(
        default = "d::http_push_method::get",
        skip_serializing_if = "d::http_push_method::is"
    )]
    #[schemars(transform = d::http_push_method::schema)]
    pub method: PushMethod,
    /// Extra request headers. Values may be secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Authentication. `sigv4` signs the request without hashing the payload
    /// (`UNSIGNED-PAYLOAD`). Default: none.
    #[serde(default, skip_serializing_if = "PushAuth::is_none")]
    pub auth: PushAuth,
    /// Seconds to wait for the connection and for each write. Default: 10.
    #[serde(
        default = "d::push_timeout_s::get",
        skip_serializing_if = "d::push_timeout_s::is"
    )]
    #[schemars(transform = d::push_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// Seconds to wait before reconnecting; the wait doubles up to 30 seconds (or this
    /// value, if larger) while the server stays unavailable. Default: 5.
    #[serde(
        default = "d::rtmp_reconnect_s::get",
        skip_serializing_if = "d::rtmp_reconnect_s::is"
    )]
    #[schemars(transform = d::rtmp_reconnect_s::schema)]
    #[schemars(range(min = 1))]
    pub reconnect_s: u32,
    /// Ask a hook for the destination and the credentials (`url`, `headers`, `auth`) every
    /// time the output connects, for example a short-lived token. The configured `url` stays
    /// required: it is the fallback and the host the answer is checked against. See
    /// docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<OutputResolve>,
}
