//! The subscriber's side of one upstream (AD-72 points 5 and 6): the signed requests a
//! server makes to the `/link/v1/` of another one.
//!
//! [`UpstreamApi`] is what the rest of the subscriber (the upstream tasks of
//! [`super::state`] and the `gammity` input of [`super::source`]) talks to; the real
//! implementation ([`HttpUpstreamApi`]) signs every request for the publisher's link id with
//! the key of the upstream entry and checks every answer, over the shared peer client
//! ([`crate::peer::client`]). A [`Connector`] builds one for an upstream entry (resolving its
//! keys), so tests can put a fake upstream in its place and run on paused time.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Bytes;
use gammity_config::model::{LinkUpstream, MIN_LINK_KEY_LEN};
use serde::Deserialize;

use gammity_srt::{RejectKind, SrtConnection, SrtError, SrtOptions, SrtPassphrase};

use super::{PREFIX, serve_srt};
use crate::dto::{LinkCataloguePage, LinkDescriptor, LinkWatchAnswer};
use crate::peer::auth::{KeySlot, LINK, SigningKeys, new_nonce, now_ms};
use crate::peer::client::{Call, FetchError, PeerClient, PeerStream};

/// Largest `hello` answer.
const HELLO_LIMIT: usize = 16 * 1024;
/// Largest descriptor answer (the publisher builds at most 64 KiB).
const DESCRIPTOR_LIMIT: usize = 128 * 1024;
/// Largest preview picture the link carries (both sides keep to it).
pub const PREVIEW_LIMIT: usize = 2 * 1024 * 1024;
/// Largest catalogue page (500 entries).
const CATALOGUE_LIMIT: usize = 4 * 1024 * 1024;
/// Largest watch answer (500 entries).
const WATCH_LIMIT: usize = 1024 * 1024;

/// How long `hello` and a descriptor may take.
const SMALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a preview picture may take.
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the head of a catch-up answer may take (a VOD playlist of many hours is read from
/// the index first).
pub const DVR_HEAD_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a catch-up answer may go without data: paced forms deliver at least one chunk a
/// segment, and a segment is at most 30 s long (twice that, for a segment that ends late at a
/// keyframe).
pub const DVR_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a catalogue page may take.
const CATALOGUE_TIMEOUT: Duration = Duration::from_secs(20);
/// What a watch may take beyond the wait it asks for.
const WATCH_SLACK: Duration = Duration::from_secs(10);

/// The answer of `GET /link/v1/hello`; unknown fields are ignored.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Hello {
    /// Version of the link protocol.
    pub protocol: u32,
    /// The gammity version of the publisher.
    pub version: String,
    /// The link id of the publisher.
    pub id: String,
    /// The instance id of the publisher.
    pub instance: String,
    /// The publisher's clock, Unix milliseconds.
    pub time_ms: u64,
    /// What the publisher speaks (unknown names are ignored).
    pub features: Vec<String>,
    /// What this peer may read.
    pub share: Vec<String>,
    /// The publisher rotated this peer's key and the request was still signed with the old
    /// one: fetch the new key (`POST /link/v1/rotate`, task 18.6).
    #[serde(default)]
    pub rotate: bool,
}

/// A `hello` and what the exchange showed of the clocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloAnswer {
    /// The publisher's answer.
    pub hello: Hello,
    /// The publisher's clock minus ours, in milliseconds (halfway through the request).
    pub skew_ms: i64,
}

/// A descriptor and its entity tag.
#[derive(Debug, Clone)]
pub struct FetchedDescriptor {
    /// The descriptor.
    pub descriptor: LinkDescriptor,
    /// Its `ETag`, for the next conditional request.
    pub etag: Option<String>,
}

/// A preview picture and its entity tag.
#[derive(Debug, Clone)]
pub struct FetchedPicture {
    /// The body, as the upstream sent it (the caller checks that it is a JPEG).
    pub bytes: Bytes,
    /// Its `ETag`, for the next conditional request.
    pub etag: Option<String>,
}

/// What a catch-up request relays to the upstream: the file name (re-rendered from its parsed
/// values), and of the viewer's request only `Range` and `If-None-Match`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DvrAsk {
    /// `Range`, when the viewer sent a plain byte range.
    pub range: Option<String>,
    /// `If-None-Match`, when the viewer sent one.
    pub if_none_match: Option<String>,
    /// Link hops so far (`X-Gammity-Link-Hops` of the request to the upstream).
    pub hops: u32,
}

/// The answer of a catch-up file, being read.
pub struct DvrAnswer {
    /// HTTP status, as the upstream signed it (`2xx`, `3xx` or `4xx`).
    pub status: u16,
    /// The headers that may be passed on (`Content-Type`, `Content-Length`,
    /// `Content-Range`, `ETag`, `Content-Disposition`, `Location`, `Cache-Control`),
    /// lower-case names.
    pub headers: Vec<(&'static str, String)>,
    /// The body; the answer head was verified before this exists.
    pub body: Box<dyn TsFeed>,
}

impl fmt::Debug for DvrAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DvrAnswer")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

/// The headers of a catch-up answer that are passed on to a viewer; nothing else of the
/// upstream's answer is.
pub const DVR_PASSED_HEADERS: [&str; 7] = [
    "content-type",
    "content-length",
    "content-range",
    "etag",
    "content-disposition",
    "location",
    "cache-control",
];

/// The header that counts the link hops of a relayed catch-up request.
pub const HOPS_HEADER: &str = "x-gammity-link-hops";

/// The guide document of an upstream, being read.
pub struct EpgDocument {
    /// Its `ETag`, for the next conditional request.
    pub etag: Option<String>,
    /// Its size, when the answer says it.
    pub length: Option<u64>,
    /// The (gzip-compressed XMLTV) body; the answer head was verified before this exists.
    pub body: Box<dyn TsFeed>,
}

impl fmt::Debug for EpgDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EpgDocument")
            .field("etag", &self.etag)
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

/// What the pull over SRT needs of the publisher's offer (the `srt` or `srt_output` entry of
/// the descriptor's `transports`) and of this input.
#[derive(Clone, PartialEq, Eq)]
pub struct SrtPull {
    /// The publisher's UDP port (the one its descriptor announces, or the upstream entry's
    /// `srt_port`); the host is the one of the upstream's URL.
    pub port: u16,
    /// The latency to ask for: the largest of what the input, the upstream entry and the
    /// publisher want.
    pub latency: Duration,
    /// How long the handshake may take.
    pub head: Duration,
    /// The port is the stream's own SRT output (`srt_output`): an ordinary caller, without a
    /// signed stream id. Else the listener of the link.
    pub via_output: bool,
    /// The link SRT passphrase, when the offer needs it (wiped when dropped, never shown).
    pub passphrase: Option<zeroize::Zeroizing<String>>,
}

impl std::fmt::Debug for SrtPull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SrtPull")
            .field("port", &self.port)
            .field("latency", &self.latency)
            .field("head", &self.head)
            .field("via_output", &self.via_output)
            .field("passphrase", &self.passphrase.as_ref().map(|_| "***"))
            .finish()
    }
}

/// Link statistics of a pull that has any (SRT), as the receiver sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NetStats {
    /// Smoothed round-trip time in microseconds (0: not measured yet).
    pub rtt_us: u64,
    /// Packets detected as lost.
    pub lost: u64,
    /// Retransmitted packets received (recovered losses).
    pub retransmitted: u64,
    /// Packets dropped because they could not be recovered within the latency.
    pub dropped: u64,
}

/// A transport stream (or another long body) being pulled.
#[async_trait]
pub trait TsFeed: Send {
    /// The next chunk of the stream; `Ok(None)` when the publisher ended it.
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, FetchError>;

    /// Statistics of the connection, for transports that have them.
    fn net_stats(&self) -> Option<NetStats> {
        None
    }
}

#[async_trait]
impl TsFeed for PeerStream {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, FetchError> {
        PeerStream::next_chunk(self).await
    }
}

/// Everything a subscriber asks of one upstream.
#[async_trait]
pub trait UpstreamApi: Send + Sync + fmt::Debug {
    /// `GET /link/v1/hello`.
    async fn hello(&self) -> Result<HelloAnswer, FetchError>;

    /// One page of `GET /link/v1/catalogue`.
    async fn catalogue(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<LinkCataloguePage, FetchError>;

    /// `GET /link/v1/watch`: waits up to `wait` for a change after `cursor`.
    async fn watch(&self, cursor: u64, wait: Duration) -> Result<LinkWatchAnswer, FetchError>;

    /// `GET /link/v1/epg.xml.gz`, conditional on `etag`; `Ok(None)` is a `304`. Waits at most
    /// `head` for the answer to start, and fails a read after `idle` without data.
    async fn open_epg(
        &self,
        etag: Option<&str>,
        head: Duration,
        idle: Duration,
    ) -> Result<Option<EpgDocument>, FetchError>;

    /// `GET /link/v1/streams/{id}`, conditional on `etag`; `Ok(None)` is a `304`.
    async fn descriptor(
        &self,
        stream: &str,
        etag: Option<&str>,
    ) -> Result<Option<FetchedDescriptor>, FetchError>;

    /// `GET /link/v1/streams/{id}/preview.jpg`, conditional on `etag`; `Ok(None)` is a
    /// `304`. At most [`PREVIEW_LIMIT`] bytes.
    async fn preview(
        &self,
        stream: &str,
        etag: Option<&str>,
    ) -> Result<Option<FetchedPicture>, FetchError>;

    /// `GET /link/v1/streams/{id}/ts`: waits at most `head` for the answer to start, and
    /// fails a read after `idle` without data.
    async fn open_ts(
        &self,
        stream: &str,
        head: Duration,
        idle: Duration,
    ) -> Result<Box<dyn TsFeed>, FetchError>;

    /// Pulls the stream over SRT (task 15L.11): a caller on the publisher's `link.srt_port`,
    /// authorised in the handshake with a stream id signed with the link key and a passphrase
    /// derived from it. Waits at most `pull.head` for the handshake.
    async fn open_srt(
        &self,
        _stream: &str,
        _pull: &SrtPull,
    ) -> Result<Box<dyn TsFeed>, FetchError> {
        Err(FetchError::Unreachable(
            "this upstream cannot be pulled over SRT".to_owned(),
        ))
    }

    /// `GET /link/v1/streams/{id}/dvr/{file}` (`file` is a checked catch-up file name).
    /// Any status the upstream signed comes back; a `5xx` is an error.
    async fn open_dvr(
        &self,
        stream: &str,
        file: &str,
        ask: &DvrAsk,
    ) -> Result<DvrAnswer, FetchError>;

    /// `GET /link/v1/streams/{id}/dvr/extents?from=&to=` (Unix seconds, task 15L.9): the
    /// signed status and body (at most [`EXTENTS_LIMIT`] bytes). A `5xx` is an error.
    async fn dvr_extents(
        &self,
        _stream: &str,
        _from_s: Option<i64>,
        _to_s: Option<i64>,
    ) -> Result<(u16, Bytes), FetchError> {
        Err(FetchError::Unreachable(
            "this upstream offers no archive copy".to_owned(),
        ))
    }

    /// `GET /link/v1/streams/{id}/dvr/extents/{path}` with `Range: bytes={start}-{end}`
    /// (`path` is `YYYY-MM-DD/HHMMSS.idx|ts`), `?wait=1` to long-poll an index for bytes
    /// beyond `start`: the signed status and body. A `5xx` is an error.
    async fn dvr_extent_range(
        &self,
        _stream: &str,
        _path: &str,
        _start: u64,
        _end: u64,
        _wait: bool,
    ) -> Result<(u16, Bytes), FetchError> {
        Err(FetchError::Unreachable(
            "this upstream offers no archive copy".to_owned(),
        ))
    }
}

/// Largest extent list the link carries.
pub const EXTENTS_LIMIT: usize = 8 * 1024 * 1024;
/// How long an extent read may take to start (an index read long-polls up to 2 s).
const EXTENTS_TIMEOUT: Duration = Duration::from_secs(20);
/// How long an extent read may go without data.
const EXTENTS_IDLE: Duration = Duration::from_secs(30);

/// Reads a relayed body of at most `limit` bytes.
async fn read_body(feed: &mut dyn TsFeed, limit: usize) -> Result<Bytes, FetchError> {
    let mut out = Vec::new();
    while let Some(chunk) = feed.next_chunk().await? {
        if out.len() + chunk.len() > limit {
            return Err(FetchError::Unreachable(
                "the answer is too large".to_owned(),
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(out))
}

/// Builds the [`UpstreamApi`] of an upstream entry. Called at every (re)connect, so a changed
/// environment variable behind a key is picked up then.
pub trait Connector: Send + Sync + fmt::Debug {
    /// The api for `upstream`; the error is a message for people (never a key).
    fn connect(&self, upstream: &LinkUpstream) -> Result<Arc<dyn UpstreamApi>, String>;

    /// The api for the implicit upstream of another cluster node (task 15.4), signed with
    /// the cluster's link keys.
    fn connect_node(
        &self,
        upstream: &LinkUpstream,
        cluster: &crate::cluster::ClusterService,
    ) -> Result<Arc<dyn UpstreamApi>, String> {
        Ok(Arc::new(HttpUpstreamApi::for_node(
            upstream,
            cluster.link_keys(),
            cluster.client().tls().cloned(),
            cluster.pinning().cloned(),
        )?))
    }
}

/// Percent-encodes a stream id for a path segment (ids are plain in practice).
fn segment(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The real upstream: signed requests over [`PeerClient`].
pub struct HttpUpstreamApi {
    client: PeerClient,
    base_url: String,
    audience: String,
    /// The id this server has at the upstream (the `u` of an SRT stream id).
    peer: String,
    keys: Arc<SigningKeys>,
    /// The key before a rotation, tried once when the current one is refused.
    previous: Option<Arc<SigningKeys>>,
    /// The previous key is the one that works.
    use_previous: AtomicBool,
}

impl fmt::Debug for HttpUpstreamApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpUpstreamApi")
            .field("base_url", &self.base_url)
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

/// Resolves a key of an upstream entry; the error names the path, never the value.
fn resolve(
    path: &str,
    secret: &gammity_config::Secret,
) -> Result<zeroize::Zeroizing<String>, String> {
    let value = zeroize::Zeroizing::new(
        secret
            .resolve()
            .map_err(|e| format!("{path}: {e}"))?
            .into_owned(),
    );
    if value.len() < MIN_LINK_KEY_LEN {
        return Err(format!(
            "{path} is {} bytes long after resolving, at least {MIN_LINK_KEY_LEN} are needed",
            value.len()
        ));
    }
    Ok(value)
}

impl HttpUpstreamApi {
    /// The api of `upstream`: resolves its keys and reads its CA file.
    pub fn new(upstream: &LinkUpstream) -> Result<Self, String> {
        let key = resolve("key", &upstream.key)?;
        let previous = upstream
            .previous_key
            .as_ref()
            .map(|k| resolve("previous_key", k))
            .transpose()?;
        let ca = upstream
            .ca
            .as_deref()
            .map(|path| {
                std::fs::read(path).map_err(|e| format!("cannot read the CA file {path:?}: {e}"))
            })
            .transpose()?;
        let client = match upstream.fingerprint.as_deref() {
            Some(text) => {
                let fp = crate::pairing::pin::parse_fingerprint(text)
                    .ok_or("fingerprint is not a SHA-256 fingerprint")?;
                PeerClient::pinned(LINK, &upstream.peer, fp)?
            }
            None => PeerClient::with_server_ca(LINK, &upstream.peer, None, ca.as_deref())?,
        };
        Ok(Self {
            client,
            base_url: upstream.url.trim_end_matches('/').to_owned(),
            audience: upstream.audience().to_owned(),
            peer: upstream.peer.clone(),
            keys: Arc::new(SigningKeys::single(LINK, key.as_bytes())),
            previous: previous.map(|p| Arc::new(SigningKeys::single(LINK, p.as_bytes()))),
            use_previous: AtomicBool::new(false),
        })
    }

    /// The api of another node of this server's cluster (task 15.4): the request is signed
    /// with the link keys of the cluster secret (`keys`, both secrets during a rotation are
    /// accepted by the other side) to the node's id, over the cluster's mutual TLS when it
    /// has one.
    pub fn for_node(
        upstream: &LinkUpstream,
        keys: Arc<SigningKeys>,
        tls: Option<crate::tls::TlsClientCert>,
        pinning: Option<rustls::ClientConfig>,
    ) -> Result<Self, String> {
        let client = match pinning {
            Some(config) if tls.is_none() => {
                PeerClient::with_tls_config(LINK, &upstream.peer, config)?
            }
            _ => PeerClient::new(LINK, &upstream.peer, tls)?,
        };
        Ok(Self {
            client,
            base_url: upstream.url.trim_end_matches('/').to_owned(),
            audience: upstream.audience().to_owned(),
            peer: upstream.peer.clone(),
            keys,
            previous: None,
            use_previous: AtomicBool::new(false),
        })
    }

    fn keys(&self) -> Arc<SigningKeys> {
        match &self.previous {
            Some(previous) if self.use_previous.load(Ordering::Relaxed) => Arc::clone(previous),
            _ => Arc::clone(&self.keys),
        }
    }

    /// `POST /link/v1/rotate` (task 18.6), signed with the current key, or with the key
    /// before a rotation when `with_previous`.
    pub async fn rotate(
        &self,
        body: &super::rotation::RotateBody,
        with_previous: bool,
    ) -> Result<super::rotation::RotateAnswer, String> {
        let keys = match (&self.previous, with_previous) {
            (Some(p), true) => Arc::clone(p),
            _ => Arc::clone(&self.keys),
        };
        let path = format!("{PREFIX}/rotate");
        let call = Call {
            keys,
            peer: &self.audience,
            base_url: &self.base_url,
            path: &path,
            limit: 16 * 1024,
            timeout: SMALL_TIMEOUT,
        };
        self.client
            .post_json(&call, body)
            .await
            .map(|(a, _)| a)
            .map_err(|e| crate::cluster::describe_fetch(&e))
    }

    fn call<'a>(&'a self, path: &'a str, limit: usize, timeout: Duration) -> Call<'a> {
        Call {
            keys: self.keys(),
            peer: &self.audience,
            base_url: &self.base_url,
            path,
            limit,
            timeout,
        }
    }

    async fn hello_with(&self) -> Result<HelloAnswer, FetchError> {
        let path = format!("{PREFIX}/hello");
        let (hello, fetched): (Hello, _) = self
            .client
            .get_json(&self.call(&path, HELLO_LIMIT, SMALL_TIMEOUT))
            .await?;
        let skew_ms = i64::try_from(hello.time_ms).unwrap_or(i64::MAX)
            - i64::try_from(fetched.local_mid_ms).unwrap_or(i64::MAX);
        Ok(HelloAnswer { hello, skew_ms })
    }
}

#[async_trait]
impl UpstreamApi for HttpUpstreamApi {
    async fn hello(&self) -> Result<HelloAnswer, FetchError> {
        self.use_previous.store(false, Ordering::Relaxed);
        match self.hello_with().await {
            Err(FetchError::Refused(code)) if self.previous.is_some() => {
                self.use_previous.store(true, Ordering::Relaxed);
                match self.hello_with().await {
                    Ok(answer) => {
                        tracing::warn!(
                            "the link key was refused, but the previous key works: switch the \
                             upstream's key to the new one on both sides to finish the rotation"
                        );
                        Ok(answer)
                    }
                    Err(_) => {
                        self.use_previous.store(false, Ordering::Relaxed);
                        Err(FetchError::Refused(code))
                    }
                }
            }
            other => other,
        }
    }

    async fn catalogue(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<LinkCataloguePage, FetchError> {
        let mut path = format!("{PREFIX}/catalogue?limit={limit}");
        if let Some(cursor) = cursor {
            path.push_str("&cursor=");
            path.push_str(&segment(cursor));
        }
        let (page, _) = self
            .client
            .get_json(&self.call(&path, CATALOGUE_LIMIT, CATALOGUE_TIMEOUT))
            .await?;
        Ok(page)
    }

    async fn watch(&self, cursor: u64, wait: Duration) -> Result<LinkWatchAnswer, FetchError> {
        let path = format!("{PREFIX}/watch?cursor={cursor}&wait={}", wait.as_secs());
        let (answer, _) = self
            .client
            .get_json(&self.call(&path, WATCH_LIMIT, wait + WATCH_SLACK))
            .await?;
        Ok(answer)
    }

    async fn descriptor(
        &self,
        stream: &str,
        etag: Option<&str>,
    ) -> Result<Option<FetchedDescriptor>, FetchError> {
        let path = format!("{PREFIX}/streams/{}", segment(stream));
        let call = self.call(&path, DESCRIPTOR_LIMIT, SMALL_TIMEOUT);
        let fetched = match etag {
            Some(tag) => match self.client.get_if_none_match(&call, tag).await? {
                Some(f) => f,
                None => return Ok(None),
            },
            None => self.client.get(&call).await?,
        };
        let descriptor = serde_json::from_slice(&fetched.body)
            .map_err(|e| FetchError::Unreachable(format!("invalid answer: {e}")))?;
        Ok(Some(FetchedDescriptor {
            descriptor,
            etag: fetched.etag,
        }))
    }

    async fn preview(
        &self,
        stream: &str,
        etag: Option<&str>,
    ) -> Result<Option<FetchedPicture>, FetchError> {
        let path = format!("{PREFIX}/streams/{}/preview.jpg", segment(stream));
        let call = self.call(&path, PREVIEW_LIMIT, PREVIEW_TIMEOUT);
        let fetched = match etag {
            Some(tag) => match self.client.get_if_none_match(&call, tag).await? {
                Some(f) => f,
                None => return Ok(None),
            },
            None => self.client.get(&call).await?,
        };
        Ok(Some(FetchedPicture {
            bytes: fetched.body,
            etag: fetched.etag,
        }))
    }

    async fn open_ts(
        &self,
        stream: &str,
        head: Duration,
        idle: Duration,
    ) -> Result<Box<dyn TsFeed>, FetchError> {
        let path = format!("{PREFIX}/streams/{}/ts", segment(stream));
        let call = self.call(&path, 0, head);
        let stream = self.client.get_stream(&call, idle).await?;
        Ok(Box::new(stream))
    }

    async fn open_srt(&self, stream: &str, pull: &SrtPull) -> Result<Box<dyn TsFeed>, FetchError> {
        let url = reqwest::Url::parse(&self.base_url)
            .map_err(|e| FetchError::Unreachable(format!("invalid upstream URL: {e}")))?;
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::Unreachable("the upstream URL has no host".to_owned()))?;
        // The listener is IPv4: prefer an A record when the name has both.
        let resolved: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, pull.port))
            .await
            .map_err(|e| FetchError::Unreachable(format!("cannot resolve {host}: {e}")))?
            .collect();
        let target = resolved
            .iter()
            .find(|a| a.is_ipv4())
            .or(resolved.first())
            .ok_or_else(|| FetchError::Unreachable(format!("{host} has no address")))?;
        let remote = target.to_string();
        let invalid = |e: SrtError| FetchError::Unreachable(format!("SRT: {e}"));
        if pull.via_output {
            // The stream's own SRT output: an ordinary caller, encrypted with the link SRT
            // passphrase when the output has it.
            let passphrase = match &pull.passphrase {
                Some(p) => Some(SrtPassphrase::new(p.as_str()).map_err(invalid)?),
                None => None,
            };
            let opts = SrtOptions {
                latency: pull.latency,
                passphrase,
                connect_timeout: pull.head.max(Duration::from_secs(1)),
                ..SrtOptions::default()
            };
            return match gammity_srt::connect(&remote, &opts).await {
                Ok(conn) => Ok(Box::new(SrtFeed { conn })),
                Err(e) => Err(srt_failure(e)),
            };
        }
        let keys = self.keys();
        let nonce = new_nonce()
            .ok_or_else(|| FetchError::Unreachable("no randomness for a nonce".to_owned()))?;
        let stream_id = serve_srt::SrtStreamId::signed(
            &keys,
            KeySlot::Current,
            &self.audience,
            stream,
            &self.peer,
            now_ms(),
            &nonce,
        )
        .map_err(|e| FetchError::Unreachable(format!("cannot name the stream over SRT: {e}")))?;
        let mixed = serve_srt::mix_passphrase(
            keys.srt_passphrase(KeySlot::Current),
            pull.passphrase.as_deref().map(String::as_str),
        );
        let opts = SrtOptions {
            latency: pull.latency,
            passphrase: Some(SrtPassphrase::new(mixed.as_str()).map_err(invalid)?),
            // AES-256.
            pbkeylen: 32,
            streamid: Some(stream_id),
            connect_timeout: pull.head.max(Duration::from_secs(1)),
            ..SrtOptions::default()
        };
        match gammity_srt::connect(&remote, &opts).await {
            Ok(conn) => Ok(Box::new(SrtFeed { conn })),
            Err(e) => Err(srt_failure(e)),
        }
    }

    async fn open_dvr(
        &self,
        stream: &str,
        file: &str,
        ask: &DvrAsk,
    ) -> Result<DvrAnswer, FetchError> {
        // The file name was parsed and re-rendered by the caller: plain ASCII, but encode it
        // per segment anyway (it may hold one `/`, as in `key/`, which is never relayed).
        let file: Vec<String> = file.split('/').map(segment).collect();
        let path = format!(
            "{PREFIX}/streams/{}/dvr/{}",
            segment(stream),
            file.join("/")
        );
        let call = self.call(&path, 0, DVR_HEAD_TIMEOUT);
        let hops = ask.hops.to_string();
        let answer = self
            .client
            .get_relay(
                &call,
                DVR_IDLE_TIMEOUT,
                ask.range.as_deref(),
                ask.if_none_match.as_deref(),
                &[(HOPS_HEADER, hops.as_str())],
            )
            .await?;
        let headers = DVR_PASSED_HEADERS
            .iter()
            .filter_map(|name| answer.header(name).map(|v| (*name, v.to_owned())))
            .collect();
        Ok(DvrAnswer {
            status: answer.status,
            headers,
            body: Box::new(answer),
        })
    }

    async fn dvr_extents(
        &self,
        stream: &str,
        from_s: Option<i64>,
        to_s: Option<i64>,
    ) -> Result<(u16, Bytes), FetchError> {
        let mut path = format!("{PREFIX}/streams/{}/dvr/extents", segment(stream));
        let mut sep = '?';
        for (k, v) in [("from", from_s), ("to", to_s)] {
            if let Some(v) = v {
                path.push_str(&format!("{sep}{k}={v}"));
                sep = '&';
            }
        }
        let call = self.call(&path, 0, EXTENTS_TIMEOUT);
        let mut answer = self
            .client
            .get_relay(&call, EXTENTS_IDLE, None, None, &[])
            .await?;
        let status = answer.status;
        let body = read_body(&mut answer, EXTENTS_LIMIT).await?;
        Ok((status, body))
    }

    async fn dvr_extent_range(
        &self,
        stream: &str,
        path: &str,
        start: u64,
        end: u64,
        wait: bool,
    ) -> Result<(u16, Bytes), FetchError> {
        // `path` was rendered from parsed numbers: digits, `-`, `/` and `.` only.
        let mut url = format!("{PREFIX}/streams/{}/dvr/extents/{path}", segment(stream));
        if wait {
            url.push_str("?wait=1");
        }
        let call = self.call(&url, 0, EXTENTS_TIMEOUT);
        let range = format!("bytes={start}-{end}");
        let mut answer = self
            .client
            .get_relay(&call, EXTENTS_IDLE, Some(&range), None, &[])
            .await?;
        let status = answer.status;
        if status == 206
            && !answer
                .header("content-range")
                .is_some_and(|c| c.starts_with(&format!("bytes {start}-")))
        {
            return Err(FetchError::Unreachable(
                "the answer covers another range".to_owned(),
            ));
        }
        let limit = usize::try_from(end.saturating_sub(start))
            .unwrap_or(usize::MAX)
            .saturating_add(64 * 1024);
        let body = read_body(&mut answer, limit).await?;
        Ok((status, body))
    }

    async fn open_epg(
        &self,
        etag: Option<&str>,
        head: Duration,
        idle: Duration,
    ) -> Result<Option<EpgDocument>, FetchError> {
        let path = format!("{PREFIX}/epg.xml.gz");
        let call = self.call(&path, 0, head);
        let stream = match etag {
            Some(tag) => {
                self.client
                    .get_stream_if_none_match(&call, idle, tag)
                    .await?
            }
            None => Some(self.client.get_stream(&call, idle).await?),
        };
        Ok(stream.map(|s| EpgDocument {
            etag: s.etag.clone(),
            length: s.length,
            body: Box::new(s),
        }))
    }
}

/// A pull over SRT.
struct SrtFeed {
    conn: SrtConnection,
}

#[async_trait]
impl TsFeed for SrtFeed {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, FetchError> {
        Ok(self.conn.recv_batch().await)
    }

    fn net_stats(&self) -> Option<NetStats> {
        let s = self.conn.stats()?;
        Some(NetStats {
            rtt_us: s
                .rtt
                .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
            lost: s.rx_lost,
            retransmitted: s.rx_retransmitted,
            dropped: s.rx_dropped,
        })
    }
}

/// What a failed SRT connect means for the input: a refusal by the publisher's handshake is
/// told apart from a network failure, without ever repeating more than a code.
fn srt_failure(e: SrtError) -> FetchError {
    match e {
        SrtError::Rejected(RejectKind::Unauthorized) => FetchError::Refused("unauthorized".into()),
        SrtError::Rejected(RejectKind::Forbidden) => FetchError::Unreachable(
            "the upstream does not offer this stream to this server over SRT".to_owned(),
        ),
        SrtError::Rejected(RejectKind::Busy) => FetchError::Busy,
        SrtError::Rejected(kind) => {
            FetchError::Unreachable(format!("SRT handshake refused: {kind}"))
        }
        SrtError::Timeout => FetchError::Unreachable("SRT handshake timed out".to_owned()),
        other => FetchError::Unreachable(format!("SRT: {other}")),
    }
}

/// The connector of a running server: [`HttpUpstreamApi`] for every upstream.
#[derive(Debug, Default)]
pub struct HttpConnector;

impl Connector for HttpConnector {
    fn connect(&self, upstream: &LinkUpstream) -> Result<Arc<dyn UpstreamApi>, String> {
        Ok(Arc::new(HttpUpstreamApi::new(upstream)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_ids_are_encoded_for_a_path() {
        assert_eq!(segment("ch1"), "ch1");
        assert_eq!(segment("a b/c"), "a%20b%2Fc");
        assert_eq!(segment("news-24_hd.v2"), "news-24_hd.v2");
    }

    #[test]
    fn a_ca_file_that_is_missing_or_empty_is_refused() {
        let mut upstream: LinkUpstream = serde_json::from_str(
            r#"{ "id": "hq", "url": "https://hq.example.net", "peer": "edge",
                 "key": "0123456789abcdef0123456789abcdef", "ca": "/nonexistent/ca.pem" }"#,
        )
        .unwrap();
        let e = HttpUpstreamApi::new(&upstream).unwrap_err();
        assert!(e.contains("cannot read the CA file"), "{e}");
        let file = std::env::temp_dir().join(format!("gammity-link-ca-{}.pem", std::process::id()));
        std::fs::write(&file, "not a certificate").unwrap();
        upstream.ca = Some(file.display().to_string());
        let e = HttpUpstreamApi::new(&upstream).unwrap_err();
        assert!(e.contains("CA file"), "{e}");
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_short_or_missing_key_is_refused_without_naming_it() {
        let upstream: LinkUpstream = serde_json::from_str(
            r#"{ "id": "hq", "url": "https://hq.example.net", "peer": "edge", "key": "too-short-secret-key" }"#,
        )
        .unwrap();
        let e = HttpUpstreamApi::new(&upstream).unwrap_err();
        assert!(
            e.contains("at least 32") && !e.contains("too-short-secret-key"),
            "{e}"
        );
    }
}
