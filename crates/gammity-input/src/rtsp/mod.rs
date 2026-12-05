//! RTSP source (RFC 2326) for IP cameras and encoders.
//!
//! One session: `OPTIONS`, `DESCRIBE` (following at most [`MAX_REDIRECTS`] redirects),
//! `SETUP` per selected track (RTP interleaved in the TCP connection, or unicast UDP),
//! `PLAY`, keepalives (`GET_PARAMETER`, or `OPTIONS` when the server does not offer it) well
//! within the session timeout, and `TEARDOWN` when the source stops. Basic and Digest
//! authentication; `rtsps://` runs the same over TLS (interleaved only). A lost session is
//! set up again with exponential backoff.
//!
//! What the server sends becomes TS for the core:
//!
//! - MPEG-TS payloads (RTP payload type 33) pass through the [`TsAligner`];
//! - H.264, H.265 and AAC are depacketized ([`depack`]), put on one 90 kHz timeline with lip
//!   sync from RTCP sender reports ([`clock`]) and muxed into an SPTS by
//!   [`gammity_ts::es_mux::EsMuxer`] (PAT/PMT, PES with PTS/DTS, PCR, parameter sets in
//!   front of every keyframe);
//! - other codecs (G.711, MJPEG, ...) are skipped with a warning.

mod clock;
mod depack;
mod sdp;

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{RtspInput, RtspTracks, RtspTransport};
use gammity_core::repeat::{RetryLog, RetryNote};
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_rtsp::auth::{self, Auth, Credentials, Retry};
use gammity_rtsp::proto::{self, Item, Reader, Request, Response};
use gammity_ts::aligner::{Aligned, TsAligner};
use gammity_ts::es_mux::{self, AacConfig, EsCodec, EsFrame, EsMuxer, NalCodec};
use reqwest::Url;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use self::clock::{Reception, Reorder, Rtcp, SessionClock};
use self::depack::{AacDepack, AudioAu, RtpIn, VideoAu, VideoDepack};
use self::sdp::{Codec, TrackSpec};
use crate::rtp::{self, RtpStats, SeqTracker};
use crate::{AlignStats, AlignerSync, InputError};

/// Largest wait between two connection attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Smallest wait, so a `reconnect_delay_s` of 0 cannot spin.
const MIN_BACKOFF: Duration = Duration::from_millis(100);
/// Response and data timeout when `timeout_s` is unset.
const DEFAULT_TIMEOUT_S: u32 = 10;
/// Redirects followed per session (Security Considerations: at most 5).
const MAX_REDIRECTS: usize = 5;
/// Requests sent again after a `401` before giving up.
const MAX_AUTH_ROUNDS: usize = 3;
/// How often the muxer is ticked to keep the PCR running.
const MUX_TICK: Duration = Duration::from_millis(10);
/// Receiver reports to UDP servers.
const RR_INTERVAL: Duration = Duration::from_secs(5);
/// Size of the UDP receive buffers.
const UDP_BUFFER: usize = 64 * 1024;
/// Queue between the UDP socket tasks and the session.
const UDP_QUEUE: usize = 1024;

/// Counters of one received track.
#[derive(Debug, Default)]
pub struct RtspTrackStats {
    /// RTP packets, loss, reordering and resyncs.
    pub rtp: RtpStats,
    /// Interarrival jitter in microseconds (a gauge: the latest value).
    pub jitter_us: Counter,
    /// Access units (frames) handed to the muxer.
    pub frames: Counter,
    /// RTP payloads that could not be depacketized.
    pub malformed: Counter,
}

/// Counters of an RTSP source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct RtspStats {
    /// Connection attempts, successful or not.
    pub attempts: Counter,
    /// Sessions that reached `PLAY`.
    pub sessions: Counter,
    /// Sessions that ended or could not be set up (and were retried).
    pub disconnects: Counter,
    /// Redirects followed.
    pub redirects: Counter,
    /// Requests refused with `401` after the credentials were sent.
    pub auth_failures: Counter,
    /// Keepalive requests sent.
    pub keepalives: Counter,
    /// Bytes of RTP payload received.
    pub bytes: Counter,
    /// Video keyframes (IDR/IRAP access units).
    pub keyframes: Counter,
    /// Timeline resyncs (a track's timestamps jumped).
    pub resyncs: Counter,
    /// Lip sync corrections from RTCP sender reports.
    pub lipsync: Counter,
    /// Tracks of the session description that were not received (unsupported codecs).
    pub skipped_tracks: Counter,
    /// The video track (or the MPEG-TS track).
    pub video: RtspTrackStats,
    /// The audio track.
    pub audio: RtspTrackStats,
    /// TS alignment counters of MPEG-TS payloads.
    pub align: AlignStats,
}

/// Creates RTSP sources from an [`RtspInput`].
#[derive(Debug, Clone)]
pub struct RtspFactory {
    input: RtspInput,
    url: Url,
    key: SourceKey,
    stats: Arc<RtspStats>,
    /// The hook the address comes from (`resolve`).
    resolve: Option<Arc<crate::resolve::Binding>>,
}

impl RtspFactory {
    /// Validates the input and builds the factory. The password is resolved on every
    /// (re)start, so a changed environment variable is picked up at the next reconnect.
    pub fn new(input: &RtspInput) -> Result<Self, InputError> {
        let mut url =
            Url::parse(&input.url).map_err(|e| InputError::Invalid(format!("invalid URL: {e}")))?;
        if !matches!(url.scheme(), "rtsp" | "rtsps") {
            return Err(InputError::Invalid(
                "URL must be rtsp:// or rtsps://".into(),
            ));
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err(InputError::Invalid("URL has no host".into()));
        }
        if url.scheme() == "rtsps" && input.transport == RtspTransport::Udp {
            return Err(InputError::Invalid(
                "rtsps:// needs transport \"tcp\"".into(),
            ));
        }
        url.set_fragment(None);
        if url.scheme() == "rtsps" {
            crate::http_ts::install_crypto_provider();
        }
        Ok(Self {
            key: key_of(&url, input),
            url,
            input: input.clone(),
            stats: Arc::new(RtspStats::default()),
            resolve: None,
        })
    }

    /// Binds the factory to the `resolve` hook of its input: every connection attempt asks
    /// `binding` for the address and credentials first.
    pub(crate) fn bind(mut self, binding: Arc<crate::resolve::Binding>) -> Self {
        if let Some(r) = &self.input.resolve {
            self.key = SourceKey::new(format!(
                "{}{}",
                self.key.as_str(),
                crate::resolve::key_suffix(r)
            ));
            if self.url.scheme() != "rtsps" {
                // A hook may answer with rtsps://.
                crate::http_ts::install_crypto_provider();
            }
            self.resolve = Some(binding);
        }
        self
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<RtspStats> {
        Arc::clone(&self.stats)
    }
}

/// Key: the URL (its user info stays out of the display form, see [`SourceKey::new`]) plus a
/// keyed hash of the settings that change the session.
fn key_of(url: &Url, input: &RtspInput) -> SourceKey {
    let mut hasher = crate::secret_hasher();
    input.transport.hash(&mut hasher);
    input.tracks.hash(&mut hasher);
    input.user_agent.hash(&mut hasher);
    input.username.hash(&mut hasher);
    input.password.as_ref().map(|p| p.raw()).hash(&mut hasher);
    input.tls_verify.hash(&mut hasher);
    input
        .guard
        .as_ref()
        .map(|g| &g.allowed_hosts)
        .hash(&mut hasher);
    SourceKey::new(format!("{url} #{:016x}", hasher.finish()))
}

impl SourceFactory for RtspFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        let credentials = credentials(&self.url, &self.input)?;
        let mut url = self.url.clone();
        // Credentials go into Authorization headers, never into request lines.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        let timeout = Duration::from_secs(u64::from(
            self.input.timeout_s.unwrap_or(DEFAULT_TIMEOUT_S).max(1),
        ));
        Ok(Box::new(RtspSource {
            settings: Arc::new(Settings {
                url,
                credentials,
                transport: self.input.transport,
                tracks: self.input.tracks,
                user_agent: self
                    .input
                    .user_agent
                    .clone()
                    .unwrap_or_else(|| gammity_core::USER_AGENT.to_owned()),
                connect_timeout: Duration::from_secs(u64::from(
                    self.input.connect_timeout_s.max(1),
                )),
                timeout,
                tls_verify: self.input.tls_verify,
                guard: None,
                trust: self
                    .input
                    .guard
                    .as_ref()
                    .map(|g| gammity_core::HostTrust::new(&g.allowed_hosts)),
            }),
            base_delay: Duration::from_secs(u64::from(self.input.reconnect_delay_s))
                .max(MIN_BACKOFF),
            stats: Arc::clone(&self.stats),
            resolve: self
                .resolve
                .as_ref()
                .map(|b| crate::resolve::CallerResolving::new(Arc::clone(b))),
        }))
    }

    fn resolve_report(&self) -> Option<Arc<gammity_core::ResolveReport>> {
        self.resolve.as_ref().map(|b| b.report())
    }
}

/// The credentials: the `username`/`password` fields win over the user info of the URL.
fn credentials(url: &Url, input: &RtspInput) -> Result<Option<Credentials>, SourceError> {
    let user = match &input.username {
        Some(u) => u.clone(),
        None => percent_decode(url.username()),
    };
    let password = match &input.password {
        Some(p) => p
            .resolve()
            .map_err(|e| SourceError::Other(format!("password: {e}")))?
            .into_owned(),
        None => url.password().map(percent_decode).unwrap_or_default(),
    };
    Ok((!user.is_empty()).then_some(Credentials { user, password }))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Clone)]
struct Settings {
    url: Url,
    credentials: Option<Credentials>,
    transport: RtspTransport,
    tracks: RtspTracks,
    user_agent: String,
    connect_timeout: Duration,
    timeout: Duration,
    tls_verify: bool,
    /// The addresses a resolved target may connect to (`None`: the configured address).
    guard: Option<gammity_core::AddressGuard>,
    /// The input's own `guard` (an input a provisioning hook wrote), per host.
    trust: Option<gammity_core::HostTrust>,
}

struct RtspSource {
    settings: Arc<Settings>,
    base_delay: Duration,
    stats: Arc<RtspStats>,
    resolve: Option<crate::resolve::CallerResolving>,
}

/// The settings of the next session of a bound input: the configured ones with the address
/// and credentials of the hook's answer. `Err` is why there is no address.
fn resolved_settings(
    base: &Arc<Settings>,
    outcome: gammity_core::ResolveOutcome,
) -> Result<Arc<Settings>, String> {
    use gammity_core::ResolveOutcome;
    match outcome {
        ResolveOutcome::Configured => Ok(Arc::clone(base)),
        ResolveOutcome::Unavailable { reason } => Err(reason),
        ResolveOutcome::Resolved(t) => {
            let mut url =
                Url::parse(&t.url).map_err(|_| "the hook gave an invalid address".to_owned())?;
            url.set_fragment(None);
            if url.scheme() == "rtsps" && base.transport == RtspTransport::Udp {
                return Err("the hook gave an rtsps:// address; it needs transport \"tcp\"".into());
            }
            let from_url = {
                let user = percent_decode(url.username());
                (!user.is_empty()).then(|| Credentials {
                    user,
                    password: url.password().map(percent_decode).unwrap_or_default(),
                })
            };
            let _ = url.set_username("");
            let _ = url.set_password(None);
            let credentials = match (&t.credentials.username, from_url) {
                (Some(user), _) => Some(Credentials {
                    user: user.clone(),
                    password: t.credentials.password.clone().unwrap_or_default(),
                }),
                (None, Some(c)) => Some(c),
                (None, None) if t.use_configured_credentials => base.credentials.clone(),
                (None, None) => None,
            };
            let mut settings = (**base).clone();
            settings.url = url;
            settings.credentials = credentials;
            settings.guard = Some(t.guard);
            Ok(Arc::new(settings))
        }
    }
}

/// The status that refused the address in the error text of a session (`401`, `403`, `404`).
fn refused_status(reason: &str) -> Option<u16> {
    if reason.contains("(401)") {
        return Some(401);
    }
    crate::resolve::status_in(reason, &[401, 403, 404])
}

/// How one session ended.
#[derive(Debug)]
enum Ended {
    Cancelled,
    /// `got_data` tells whether the session delivered media (resets the backoff).
    Lost {
        reason: String,
        got_data: bool,
    },
}

fn lost(reason: impl Into<String>) -> Ended {
    Ended::Lost {
        reason: reason.into(),
        got_data: false,
    }
}

#[async_trait]
impl Source for RtspSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let mut delay = self.base_delay;
        let mut retry_log = RetryLog::new();
        loop {
            ctx.set_status(SourceStatus::Connecting);
            self.stats.attempts.inc();
            let ended = match &mut self.resolve {
                None => session(&self.settings, &self.stats, &ctx).await,
                Some(r) => match r.next(&ctx.cancel).await {
                    None => Ended::Cancelled,
                    Some(outcome) => match resolved_settings(&self.settings, outcome) {
                        Ok(settings) => session(&settings, &self.stats, &ctx).await,
                        Err(reason) => lost(reason),
                    },
                },
            };
            if let (Some(r), Ended::Lost { reason, got_data }) = (&mut self.resolve, &ended) {
                r.ended(*got_data, refused_status(reason));
            }
            match ended {
                Ended::Cancelled => return Ok(()),
                Ended::Lost { reason, got_data } => {
                    self.stats.disconnects.inc();
                    if got_data {
                        delay = self.base_delay;
                        retry_log.recovered();
                    }
                    match retry_log.failed(ctx.on_air(), std::time::Instant::now()) {
                        RetryNote::Lost => {
                            tracing::warn!(source = %ctx.key, "RTSP input lost ({reason}), retrying in {delay:?}");
                        }
                        RetryNote::Summary { attempts } => {
                            tracing::warn!(source = %ctx.key, "RTSP input still retrying ({reason}): {attempts} more failed attempts, retrying in {delay:?}");
                        }
                        RetryNote::Quiet => {
                            tracing::debug!(source = %ctx.key, "RTSP input unavailable ({reason}), retrying in {delay:?}");
                        }
                    }
                    ctx.set_status(SourceStatus::Failed { reason });
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return Ok(()),
                        () = tokio::time::sleep(delay) => {}
                    }
                    delay = (delay * 2).min(MAX_BACKOFF.max(self.base_delay));
                }
            }
        }
    }
}

/// A byte stream to the server: TCP or TLS over TCP.
trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// The RTSP connection: framing, CSeq, authentication and the session id.
struct Conn {
    io: Pin<Box<dyn Stream>>,
    reader: Reader,
    cseq: u32,
    auth: Auth,
    user_agent: String,
    session: Option<String>,
    timeout: Duration,
    peer: SocketAddr,
}

impl Conn {
    async fn open(
        settings: &Settings,
        url: &Url,
        credentials: Option<Credentials>,
    ) -> Result<Self, String> {
        let host = url
            .host_str()
            .unwrap_or("")
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let tls = url.scheme() == "rtsps";
        let port = url.port().unwrap_or(if tls { 322 } else { 554 });
        let connect = async {
            match crate::resolve::caller_guard(settings.guard, settings.trust.as_ref(), &host) {
                // A resolved target or a guarded input: only the addresses its guard allows.
                Some(guard) => {
                    let addrs = crate::resolve::allowed_addrs(&host, port, guard)
                        .await
                        .map_err(std::io::Error::other)?;
                    TcpStream::connect(&addrs[..]).await
                }
                None => TcpStream::connect((host.as_str(), port)).await,
            }
        };
        let tcp = tokio::time::timeout(settings.connect_timeout, connect)
            .await
            .map_err(|_| format!("connect timed out after {:?}", settings.connect_timeout))?
            .map_err(|e| format!("connect failed: {e}"))?;
        let _ = tcp.set_nodelay(true);
        let peer = tcp.peer_addr().map_err(|e| e.to_string())?;
        let io: Pin<Box<dyn Stream>> = if tls {
            Box::pin(tls_connect(tcp, &host, settings).await?)
        } else {
            Box::pin(tcp)
        };
        Ok(Self {
            io,
            reader: Reader::default(),
            cseq: 0,
            auth: Auth::new(credentials),
            user_agent: settings.user_agent.clone(),
            session: None,
            timeout: settings.timeout,
            peer,
        })
    }

    async fn write(&mut self, data: &[u8]) -> Result<(), String> {
        tokio::time::timeout(self.timeout, self.io.write_all(data))
            .await
            .map_err(|_| "write timed out".to_owned())?
            .map_err(|e| format!("write failed: {e}"))
    }

    /// Builds a request with the common headers and returns it with its CSeq.
    fn build(&mut self, method: &str, uri: &str, extra: &[(&str, &str)]) -> (u32, Vec<u8>) {
        self.cseq = self.cseq.wrapping_add(1);
        let mut r = Request::new(method, uri, self.cseq).header("User-Agent", &self.user_agent);
        if let Some(auth) = self.auth.header(method, uri) {
            r = r.header("Authorization", &auth);
        }
        if let Some(s) = &self.session {
            r = r.header("Session", s);
        }
        for (name, value) in extra {
            r = r.header(name, value);
        }
        (self.cseq, r.finish())
    }

    /// Reads until a complete item is available.
    async fn item(&mut self) -> Result<Item, String> {
        loop {
            match self.reader.next_item() {
                Ok(Some(item)) => return Ok(item),
                Ok(None) => {}
                Err(e) => return Err(e.to_string()),
            }
            let n = self
                .io
                .read_buf(self.reader.buffer(16 * 1024))
                .await
                .map_err(|e| format!("read failed: {e}"))?;
            if n == 0 {
                return Err("connection closed by server".into());
            }
        }
    }

    /// Sends a request and waits for its response, answering server requests and
    /// authenticating on `401`. Interleaved frames before the response are dropped.
    async fn request(
        &mut self,
        method: &str,
        uri: &str,
        extra: &[(&str, &str)],
        stats: &RtspStats,
    ) -> Result<Response, String> {
        for _ in 0..MAX_AUTH_ROUNDS {
            let had_auth = self.auth.header_ready();
            let (cseq, bytes) = self.build(method, uri, extra);
            self.write(&bytes).await?;
            let response = tokio::time::timeout(self.timeout, self.response(cseq))
                .await
                .map_err(|_| format!("no response to {method} within {:?}", self.timeout))??;
            if response.status != 401 {
                return Ok(response);
            }
            if had_auth {
                stats.auth_failures.inc();
            }
            if self.auth.challenge(response.headers("WWW-Authenticate")) == Retry::No {
                return Err(if self.auth.has_credentials() {
                    format!("{method}: authentication failed (401)")
                } else {
                    format!("{method}: the server requires credentials (401)")
                });
            }
        }
        Err(format!("{method}: authentication failed (401)"))
    }

    async fn response(&mut self, cseq: u32) -> Result<Response, String> {
        loop {
            match self.item().await? {
                Item::Response(r) if r.cseq().is_none_or(|c| c == cseq) => return Ok(r),
                Item::Response(_) | Item::Frame(..) => {}
                Item::Request(q) => self.write(&proto::reply_to(&q)).await?,
            }
        }
    }
}

async fn tls_connect(
    tcp: TcpStream,
    host: &str,
    settings: &Settings,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    use rustls_platform_verifier::ConfigVerifierExt as _;
    let config = if settings.tls_verify {
        rustls::ClientConfig::with_platform_verifier().map_err(|e| format!("TLS setup: {e}"))?
    } else {
        rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify))
            .with_no_client_auth()
    };
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|_| format!("invalid TLS server name {host:?}"))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    tokio::time::timeout(settings.connect_timeout, connector.connect(name, tcp))
        .await
        .map_err(|_| "TLS handshake timed out".to_owned())?
        .map_err(|e| format!("TLS handshake failed: {e}"))
}

/// Accepts any server certificate (`tls_verify: false`).
#[derive(Debug)]
struct NoVerify;

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Resolves a control attribute against the base URL (RFC 2326 C.1.1): absolute URLs stand,
/// `*` is the base itself, anything else is appended as a path segment the way cameras and
/// common clients expect.
fn control_url(base: &str, control: Option<&str>) -> String {
    match control.map(str::trim) {
        None | Some("" | "*") => base.to_owned(),
        Some(c) if c.starts_with("rtsp://") || c.starts_with("rtsps://") => c.to_owned(),
        Some(c) => {
            let (path, query) = match base.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (base, None),
            };
            let mut url = if path.ends_with('/') {
                format!("{path}{}", c.trim_start_matches('/'))
            } else {
                format!("{path}/{}", c.trim_start_matches('/'))
            };
            if let Some(q) = query {
                url.push('?');
                url.push_str(q);
            }
            url
        }
    }
}

/// A selected track and how it is received.
struct Track {
    spec: TrackSpec,
    /// Counted in [`RtspStats::audio`] (else in `video`).
    stats_audio: bool,
    seq: SeqTracker,
    reception: Reception,
    rx: TrackRx,
    /// UDP: where the server sends from (RTP, RTCP).
    server_ports: Option<(u16, u16)>,
}

enum TrackRx {
    Mp2t {
        aligner: TsAligner,
        sync: AlignerSync,
    },
    Video {
        depack: VideoDepack,
        codec: NalCodec,
        mux_track: usize,
        /// Latest parameter sets by NAL unit type.
        params: BTreeMap<u8, Vec<u8>>,
        reorder: Reorder<(Vec<u8>, bool)>,
    },
    Audio {
        depack: AacDepack,
        config: AacConfig,
        mux_track: usize,
    },
}

/// Picks the tracks to receive: an MPEG-TS track alone, otherwise the first supported video
/// and audio tracks (as configured). Returns the tracks and the names of the skipped ones.
fn select_tracks(specs: Vec<TrackSpec>, which: RtspTracks) -> (Vec<TrackSpec>, Vec<String>) {
    if let Some(ts) = specs.iter().find(|s| s.codec == Codec::Mp2t) {
        let skipped = specs
            .iter()
            .filter(|s| s.codec != Codec::Mp2t)
            .map(|s| format!("{} ({})", s.kind, s.codec.name()))
            .collect();
        return (vec![ts.clone()], skipped);
    }
    let mut video = None;
    let mut audio = None;
    let mut skipped = Vec::new();
    for s in specs {
        let is_video = matches!(s.codec, Codec::H264 { .. } | Codec::H265 { .. });
        let is_audio = matches!(s.codec, Codec::Aac { .. });
        if is_video && video.is_none() && which != RtspTracks::Audio {
            video = Some(s);
        } else if is_audio && audio.is_none() && which != RtspTracks::Video {
            audio = Some(s);
        } else if !is_video && !is_audio {
            skipped.push(format!("{} ({})", s.kind, s.codec.name()));
        }
    }
    (video.into_iter().chain(audio).collect(), skipped)
}

/// A session after a successful `PLAY`.
struct Playing {
    conn: Conn,
    play_url: String,
    tracks: Vec<Track>,
    codecs: Vec<EsCodec>,
    /// Interleaved channel -> (track, is RTCP).
    channels: Vec<(u8, usize, bool)>,
    udp: Option<UdpSetup>,
    keepalive_method: &'static str,
    session_timeout: u32,
}

/// The UDP side of a session: socket tasks, their queue and the sockets (RTP, RTCP per
/// track).
struct UdpSetup {
    rx: mpsc::Receiver<(usize, bool, Bytes)>,
    tasks: JoinSet<()>,
    sockets: Vec<Arc<UdpSocket>>,
}

/// One RTSP session from connect to the end. Setting up is abandoned when the source is
/// cancelled; a playing session sends `TEARDOWN` first.
async fn session(settings: &Settings, stats: &RtspStats, ctx: &SourceCtx) -> Ended {
    let playing = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return Ended::Cancelled,
        p = setup(settings, stats, ctx) => match p {
            Ok(p) => p,
            Err(e) => return e,
        },
    };
    play(playing, settings, stats, ctx).await
}

/// Connects and runs `OPTIONS`, `DESCRIBE`, `SETUP` and `PLAY`.
async fn setup(settings: &Settings, stats: &RtspStats, ctx: &SourceCtx) -> Result<Playing, Ended> {
    let mut url = settings.url.clone();
    let mut credentials = settings.credentials.clone();
    let mut redirects = 0;
    let (mut conn, describe, public) = loop {
        let mut conn = match Conn::open(settings, &url, credentials.clone()).await {
            Ok(c) => c,
            Err(e) => return Err(lost(e)),
        };
        let request_url = url.to_string();
        let public = match conn.request("OPTIONS", &request_url, &[], stats).await {
            Ok(r) if r.status == 200 => r.header("Public").unwrap_or("").to_owned(),
            // Some servers refuse OPTIONS but play fine.
            Ok(_) => String::new(),
            Err(e) => return Err(lost(e)),
        };
        let r = match conn
            .request(
                "DESCRIBE",
                &request_url,
                &[("Accept", "application/sdp")],
                stats,
            )
            .await
        {
            Ok(r) => r,
            Err(e) => return Err(lost(e)),
        };
        if matches!(r.status, 301 | 302 | 303 | 305 | 307 | 308) {
            redirects += 1;
            if redirects > MAX_REDIRECTS {
                return Err(lost(format!("more than {MAX_REDIRECTS} redirects")));
            }
            let Some(next) = r.header("Location").and_then(|l| url.join(l).ok()) else {
                return Err(lost(format!(
                    "redirect {} without a usable Location",
                    r.status
                )));
            };
            if !matches!(next.scheme(), "rtsp" | "rtsps") {
                return Err(lost("redirect to a non-RTSP URL"));
            }
            stats.redirects.inc();
            let mut next = next;
            let _ = next.set_username("");
            let _ = next.set_password(None);
            info_on_air!(ctx, source = %ctx.key, "RTSP redirect to {}", SourceKey::new(next.as_str()));
            if next.host_str() != url.host_str()
                || next.port_or_known_default() != url.port_or_known_default()
            {
                // Credentials are for the configured server only.
                credentials = None;
            }
            url = next;
            continue;
        }
        if r.status != 200 {
            return Err(lost(format!("DESCRIBE failed: status {}", r.status)));
        }
        break (conn, r, public);
    };

    let base = describe
        .header("Content-Base")
        .or_else(|| describe.header("Content-Location"))
        .filter(|b| b.starts_with("rtsp://") || b.starts_with("rtsps://"))
        .map_or_else(|| url.to_string(), str::to_owned);
    let sdp = sdp::parse(&String::from_utf8_lossy(&describe.body));
    let specs: Vec<TrackSpec> = sdp.media.iter().filter_map(sdp::track).collect();
    let (selected, skipped) = select_tracks(specs, settings.tracks);
    if !skipped.is_empty() {
        stats.skipped_tracks.add(skipped.len() as u64);
        warn_on_air!(ctx, source = %ctx.key, "RTSP tracks not received (unsupported): {}", skipped.join(", "));
    }
    if selected.is_empty() {
        let found = if skipped.is_empty() {
            "none".to_owned()
        } else {
            skipped.join(", ")
        };
        return Err(lost(format!("no supported track (found: {found})")));
    }

    // Build the receivers and the muxer.
    let mut codecs = Vec::new();
    let mut tracks = Vec::new();
    for spec in selected {
        let rx = match &spec.codec {
            Codec::Mp2t => TrackRx::Mp2t {
                aligner: TsAligner::new(),
                sync: AlignerSync::default(),
            },
            Codec::H264 { params } | Codec::H265 { params, .. } => {
                let (codec, donl) = match &spec.codec {
                    Codec::H265 { donl, .. } => (NalCodec::H265, *donl),
                    _ => (NalCodec::H264, false),
                };
                codecs.push(if codec == NalCodec::H264 {
                    EsCodec::H264
                } else {
                    EsCodec::H265
                });
                let params = params
                    .iter()
                    .filter_map(|p| Some((codec.nal_type(p)?, p.clone())))
                    .filter(|(t, _)| codec.is_parameter_set(*t))
                    .collect();
                TrackRx::Video {
                    depack: VideoDepack::new(codec, donl),
                    codec,
                    mux_track: codecs.len() - 1,
                    params,
                    reorder: Reorder::new(),
                }
            }
            Codec::Aac {
                config,
                size_length,
                index_length,
                index_delta_length,
                frame_samples,
            } => {
                codecs.push(EsCodec::Aac(*config));
                TrackRx::Audio {
                    depack: AacDepack::new(
                        *size_length,
                        *index_length,
                        *index_delta_length,
                        *frame_samples,
                    ),
                    config: *config,
                    mux_track: codecs.len() - 1,
                }
            }
            Codec::Unsupported(_) => continue,
        };
        tracks.push(Track {
            stats_audio: matches!(rx, TrackRx::Audio { .. }),
            spec,
            seq: SeqTracker::default(),
            reception: Reception::default(),
            rx,
            server_ports: None,
        });
    }

    // SETUP every track.
    let udp = settings.transport == RtspTransport::Udp;
    let (udp_tx, udp_rx) = mpsc::channel::<(usize, bool, Bytes)>(UDP_QUEUE);
    let mut udp_tasks = JoinSet::new();
    let mut udp_sockets: Vec<Arc<UdpSocket>> = Vec::new();
    let mut channels: Vec<(u8, usize, bool)> = Vec::new();
    let mut session_timeout = 60;
    for (i, track) in tracks.iter_mut().enumerate() {
        let track_url = control_url(&base, track.spec.control.as_deref());
        let transport;
        let mut pair = None;
        if udp {
            match bind_pair(conn.peer.ip()).await {
                Ok(p) => {
                    transport = format!(
                        "RTP/AVP;unicast;client_port={}-{}",
                        p.0.local_addr().map(|a| a.port()).unwrap_or(0),
                        p.1.local_addr().map(|a| a.port()).unwrap_or(0)
                    );
                    pair = Some(p);
                }
                Err(e) => return Err(lost(format!("cannot bind UDP ports: {e}"))),
            }
        } else {
            let ch = (i * 2) as u8;
            transport = format!("RTP/AVP/TCP;unicast;interleaved={}-{}", ch, ch + 1);
        }
        let r = match conn
            .request("SETUP", &track_url, &[("Transport", &transport)], stats)
            .await
        {
            Ok(r) => r,
            Err(e) => return Err(lost(e)),
        };
        if r.status != 200 {
            let hint = if r.status == 461 && udp {
                " (try transport \"tcp\")"
            } else {
                ""
            };
            return Err(lost(format!("SETUP failed: status {}{hint}", r.status)));
        }
        if let Some((id, timeout)) = r.header("Session").and_then(proto::parse_session) {
            if conn.session.is_none() {
                session_timeout = timeout;
            }
            conn.session = Some(id);
        }
        let t = proto::parse_transport(r.header("Transport").unwrap_or(""));
        if let Some((rtp_sock, rtcp_sock)) = pair {
            track.server_ports = t.server_port;
            let peer_ip = conn.peer.ip();
            for (sock, rtcp) in [(rtp_sock, false), (rtcp_sock, true)] {
                let sock = Arc::new(sock);
                udp_sockets.push(Arc::clone(&sock));
                let tx = udp_tx.clone();
                udp_tasks.spawn(udp_reader(sock, peer_ip, i, rtcp, tx));
            }
        } else {
            let (a, b) = t.interleaved.unwrap_or(((i * 2) as u8, (i * 2 + 1) as u8));
            channels.push((a, i, false));
            channels.push((b, i, true));
        }
    }
    drop(udp_tx);
    if conn.session.is_none() {
        return Err(lost("SETUP response without a session id"));
    }

    let play_url = control_url(&base, sdp.control.as_deref());
    match conn
        .request("PLAY", &play_url, &[("Range", "npt=0.000-")], stats)
        .await
    {
        Ok(r) if r.status == 200 => {}
        Ok(r) => return Err(lost(format!("PLAY failed: status {}", r.status))),
        Err(e) => return Err(lost(e)),
    }
    stats.sessions.inc();
    let names: Vec<&str> = tracks.iter().map(|t| t.spec.codec.name()).collect();
    info_on_air!(ctx, source = %ctx.key, "RTSP session playing: {} over {}", names.join(" + "), if udp { "UDP" } else { "TCP" });

    let keepalive_method = if public.to_ascii_uppercase().contains("GET_PARAMETER") {
        "GET_PARAMETER"
    } else {
        "OPTIONS"
    };
    Ok(Playing {
        conn,
        play_url,
        tracks,
        codecs,
        channels,
        udp: udp.then_some(UdpSetup {
            rx: udp_rx,
            tasks: udp_tasks,
            sockets: udp_sockets,
        }),
        keepalive_method,
        session_timeout,
    })
}

/// Receives media until the session ends or the source is cancelled.
async fn play(p: Playing, settings: &Settings, stats: &RtspStats, ctx: &SourceCtx) -> Ended {
    let Playing {
        mut conn,
        play_url,
        tracks,
        codecs,
        channels,
        udp,
        keepalive_method,
        session_timeout,
    } = p;
    let (mut udp_rx, mut udp_tasks, udp_sockets) = match udp {
        Some(u) => (Some(u.rx), u.tasks, u.sockets),
        None => (None, JoinSet::new(), Vec::new()),
    };
    let udp = udp_rx.is_some();
    let mut player = Player::new(tracks, &codecs, stats, ctx);
    let mut udp_targets = Vec::new();
    if udp {
        // Receiver reports go to each track's RTCP port from its RTCP socket.
        for (i, t) in player.tracks.iter().enumerate() {
            if let (Some((_, rtcp)), Some(sock)) = (t.server_ports, udp_sockets.get(i * 2 + 1)) {
                udp_targets.push((i, Arc::clone(sock), SocketAddr::new(conn.peer.ip(), rtcp)));
            }
        }
    }

    let keepalive_every = Duration::from_millis(u64::from(session_timeout) * 1000 / 2)
        .clamp(Duration::from_secs(2), Duration::from_secs(30));
    let mut keepalive = tokio::time::interval_at(
        tokio::time::Instant::now() + keepalive_every,
        keepalive_every,
    );
    let mut rr = tokio::time::interval(RR_INTERVAL);
    let mut tick = tokio::time::interval(MUX_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut watchdog = tokio::time::interval(Duration::from_millis(500));
    let mut last_data = Instant::now();
    let es = player.mux.is_some();

    let ended = loop {
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => {
                let (_, bytes) = conn.build("TEARDOWN", &play_url, &[]);
                let _ = tokio::time::timeout(Duration::from_millis(500), conn.io.write_all(&bytes)).await;
                break Ended::Cancelled;
            }
            r = conn.io.read_buf(conn.reader.buffer(64 * 1024)) => {
                match r {
                    Ok(0) => break player.lost("connection closed by server"),
                    Err(e) => break player.lost(format!("read failed: {e}")),
                    Ok(_) => {}
                }
                let mut replies = Vec::new();
                let mut fail = None;
                loop {
                    match conn.reader.next_item() {
                        Ok(Some(Item::Frame(ch, data))) => {
                            if let Some(&(_, track, rtcp)) = channels.iter().find(|(c, ..)| *c == ch) {
                                if !rtcp {
                                    last_data = Instant::now();
                                }
                                player.packet(track, rtcp, &data);
                            }
                        }
                        Ok(Some(Item::Response(r))) => {
                            if r.status == 454 {
                                fail = Some("session not found (454)".to_owned());
                            } else if r.status == 401 {
                                // A keepalive needs fresh credentials (nonce expired).
                                let _ = conn.auth.challenge(r.headers("WWW-Authenticate"));
                            }
                        }
                        Ok(Some(Item::Request(q))) => replies.push(proto::reply_to(&q)),
                        Ok(None) => break,
                        Err(e) => {
                            fail = Some(e.to_string());
                            break;
                        }
                    }
                }
                player.flush();
                for reply in replies {
                    if let Err(e) = conn.write(&reply).await {
                        fail = Some(e);
                    }
                }
                if let Some(reason) = fail.or_else(|| player.bye.take()) {
                    break player.lost(reason);
                }
            }
            Some((track, rtcp, data)) = recv_udp(&mut udp_rx), if udp => {
                if !rtcp {
                    last_data = Instant::now();
                }
                player.packet(track, rtcp, &data);
                // Drain what is queued without waiting.
                while let Some(Ok((track, rtcp, data))) = udp_rx.as_mut().map(mpsc::Receiver::try_recv) {
                    if !rtcp {
                        last_data = Instant::now();
                    }
                    player.packet(track, rtcp, &data);
                }
                player.flush();
                if let Some(reason) = player.bye.take() {
                    break player.lost(reason);
                }
            }
            _ = tick.tick(), if es => {
                player.tick();
            }
            _ = keepalive.tick() => {
                stats.keepalives.inc();
                let (_, bytes) = conn.build(keepalive_method, &play_url, &[]);
                if let Err(e) = conn.write(&bytes).await {
                    break player.lost(e);
                }
            }
            _ = rr.tick(), if udp => {
                let now_ms = player.now_ms();
                for (i, sock, target) in &udp_targets {
                    let mut buf = Vec::with_capacity(32);
                    if let Some(t) = player.tracks.get_mut(*i) {
                        t.reception.receiver_report(player.our_ssrc, now_ms, &mut buf);
                    }
                    if !buf.is_empty() {
                        let _ = sock.send_to(&buf, target).await;
                    }
                }
            }
            _ = watchdog.tick() => {
                if last_data.elapsed() > settings.timeout {
                    break player.lost(format!("no media for {:?}", settings.timeout));
                }
            }
        }
    };
    udp_tasks.abort_all();
    if matches!(ended, Ended::Lost { .. }) {
        // Best effort: tell the server the session is over.
        let (_, bytes) = conn.build("TEARDOWN", &play_url, &[]);
        let _ = tokio::time::timeout(Duration::from_millis(300), conn.io.write_all(&bytes)).await;
    }
    ended
}

async fn recv_udp(
    rx: &mut Option<mpsc::Receiver<(usize, bool, Bytes)>>,
) -> Option<(usize, bool, Bytes)> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Binds an even/odd pair of UDP ports (RTP, RTCP) of the server's address family.
async fn bind_pair(peer: IpAddr) -> std::io::Result<(UdpSocket, UdpSocket)> {
    let any: IpAddr = if peer.is_ipv4() {
        std::net::Ipv4Addr::UNSPECIFIED.into()
    } else {
        std::net::Ipv6Addr::UNSPECIFIED.into()
    };
    let mut last = None;
    for _ in 0..32 {
        let rtp = UdpSocket::bind((any, 0)).await?;
        let port = rtp.local_addr()?.port();
        if port % 2 != 0 || port == u16::MAX {
            continue;
        }
        match UdpSocket::bind((any, port + 1)).await {
            Ok(rtcp) => {
                let _ = socket2::SockRef::from(&rtp).set_recv_buffer_size(2 << 20);
                return Ok((rtp, rtcp));
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free even/odd port pair")))
}

/// Forwards datagrams from the server's address to the session.
async fn udp_reader(
    sock: Arc<UdpSocket>,
    peer: IpAddr,
    track: usize,
    rtcp: bool,
    tx: mpsc::Sender<(usize, bool, Bytes)>,
) {
    let mut buf = bytes::BytesMut::with_capacity(UDP_BUFFER);
    loop {
        buf.reserve(UDP_BUFFER);
        buf.resize(UDP_BUFFER, 0);
        let Ok((n, from)) = sock.recv_from(&mut buf).await else {
            return;
        };
        // Only the server may feed the session.
        if from.ip() != peer && !(from.ip().is_loopback() && peer.is_loopback()) {
            continue;
        }
        buf.truncate(n);
        let data = buf.split().freeze();
        if tx.send((track, rtcp, data)).await.is_err() {
            return;
        }
    }
}

/// Turns RTP and RTCP of the selected tracks into TS chunks.
struct Player<'a> {
    tracks: Vec<Track>,
    mux: Option<EsMuxer>,
    clock: SessionClock,
    stats: &'a RtspStats,
    ctx: &'a SourceCtx,
    start: Instant,
    out: Vec<u8>,
    /// Whether a video track waits for its first keyframe (nothing is muxed before).
    waiting_for_keyframe: bool,
    got_data: bool,
    running: bool,
    our_ssrc: u32,
    /// The server said goodbye (RTCP BYE).
    bye: Option<String>,
    scratch_video: Vec<VideoAu>,
    scratch_audio: Vec<AudioAu>,
    rtcp: Vec<Rtcp>,
}

impl<'a> Player<'a> {
    fn new(
        tracks: Vec<Track>,
        codecs: &[EsCodec],
        stats: &'a RtspStats,
        ctx: &'a SourceCtx,
    ) -> Self {
        let rates: Vec<u32> = tracks.iter().map(|t| t.spec.clock_rate).collect();
        let waiting_for_keyframe = tracks.iter().any(|t| matches!(t.rx, TrackRx::Video { .. }));
        let mut ssrc = [0u8; 4];
        let _ = getrandom::fill(&mut ssrc);
        Self {
            mux: (!codecs.is_empty())
                .then(|| EsMuxer::new(codecs).ok())
                .flatten(),
            clock: SessionClock::new(&rates),
            tracks,
            stats,
            ctx,
            start: Instant::now(),
            out: Vec::with_capacity(64 * 1024),
            waiting_for_keyframe,
            got_data: false,
            running: false,
            our_ssrc: u32::from_be_bytes(ssrc),
            bye: None,
            scratch_video: Vec::new(),
            scratch_audio: Vec::new(),
            rtcp: Vec::new(),
        }
    }

    fn lost(&self, reason: impl Into<String>) -> Ended {
        Ended::Lost {
            reason: reason.into(),
            got_data: self.got_data,
        }
    }

    /// The session clock in 90 kHz ticks.
    fn now90(&self) -> i64 {
        i64::try_from(self.start.elapsed().as_micros() * 9 / 100).unwrap_or(i64::MAX)
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn track_stats(&self, audio: bool) -> &'a RtspTrackStats {
        if audio {
            &self.stats.audio
        } else {
            &self.stats.video
        }
    }

    fn packet(&mut self, index: usize, rtcp: bool, data: &Bytes) {
        if index >= self.tracks.len() {
            return;
        }
        if rtcp {
            self.rtcp_packet(index, data);
        } else {
            self.rtp_packet(index, data);
        }
    }

    fn rtcp_packet(&mut self, index: usize, data: &[u8]) {
        self.rtcp.clear();
        clock::parse_rtcp(data, &mut self.rtcp);
        let now_ms = self.now_ms();
        for item in std::mem::take(&mut self.rtcp) {
            match item {
                Rtcp::SenderReport { ssrc, ntp, rtp } => {
                    let track = &mut self.tracks[index];
                    if track.reception.ssrc.is_some_and(|s| s != ssrc) {
                        continue;
                    }
                    track.reception.sender_report(ntp, now_ms);
                    if self.clock.sender_report(index, ntp, rtp) {
                        self.stats.lipsync.inc();
                    }
                }
                Rtcp::Bye => self.bye = Some("the server ended the stream (RTCP BYE)".into()),
            }
        }
    }

    fn rtp_packet(&mut self, index: usize, data: &Bytes) {
        let stats = self.track_stats(self.tracks[index].stats_audio);
        let Ok(h) = rtp::parse(data) else {
            stats.rtp.malformed.inc();
            return;
        };
        let now90 = self.now90();
        let elapsed_us = u64::try_from(self.start.elapsed().as_micros()).unwrap_or(u64::MAX);
        let track = &mut self.tracks[index];
        if h.pt != track.spec.payload_type {
            stats.rtp.malformed.inc();
            return;
        }
        let lost_before = stats.rtp.lost.get() + stats.rtp.resyncs.get();
        let late_before = stats.rtp.out_of_order.get();
        track.seq.observe(&h, &stats.rtp);
        if stats.rtp.out_of_order.get() != late_before {
            // Late or duplicate: the depacketizers want sequence order.
            return;
        }
        let loss = stats.rtp.lost.get() + stats.rtp.resyncs.get() != lost_before;
        let rate = u64::from(track.spec.clock_rate.max(1));
        let arrival =
            i64::try_from(elapsed_us.saturating_mul(rate) / 1_000_000).unwrap_or(i64::MAX);
        track.reception.packet(h.ssrc, h.seq, h.timestamp, arrival);
        stats
            .jitter_us
            .set(u64::from(track.reception.jitter()) * 1_000_000 / rate);
        let payload = &data[h.payload.clone()];
        self.stats.bytes.add(payload.len() as u64);
        let pkt = RtpIn {
            timestamp: h.timestamp,
            marker: h.marker,
            loss,
            payload,
        };
        let produced = match &mut track.rx {
            TrackRx::Mp2t { aligner, sync } => {
                let now = Instant::now();
                let slice = data.slice(h.payload.clone());
                let ctx = self.ctx;
                aligner.push(&slice, |run| {
                    let chunk = match run {
                        Aligned::Input { offset, packets } => {
                            slice.slice(offset..offset + packets.len())
                        }
                        Aligned::Carried(c) => Bytes::copy_from_slice(c),
                    };
                    ctx.publish(TsChunk::new_unchecked(chunk, now));
                });
                sync.sync(aligner, &self.stats.align);
                None
            }
            TrackRx::Video { depack, .. } => {
                let before = depack.malformed;
                depack.push(&pkt, &mut self.scratch_video);
                stats.malformed.add(depack.malformed - before);
                Some(true)
            }
            TrackRx::Audio { depack, .. } => {
                let before = depack.malformed;
                depack.push(&pkt, &mut self.scratch_audio);
                stats.malformed.add(depack.malformed - before);
                Some(false)
            }
        };
        match produced {
            None => self.mark_running(),
            Some(true) => {
                for au in std::mem::take(&mut self.scratch_video) {
                    self.video_au(index, &au, now90);
                }
            }
            Some(false) => {
                for au in std::mem::take(&mut self.scratch_audio) {
                    self.audio_au(index, &au, now90);
                }
            }
        }
    }

    fn video_au(&mut self, index: usize, au: &VideoAu, now90: i64) {
        let (pts, events) = self.clock.map(index, au.timestamp, now90);
        if events.resynced {
            self.stats.resyncs.inc();
        }
        let TrackRx::Video {
            codec,
            mux_track,
            params,
            reorder,
            ..
        } = &mut self.tracks[index].rx
        else {
            return;
        };
        if events.resynced {
            reorder.clear();
        }
        let codec = *codec;
        let mut keyframe = false;
        for nal in &au.nals {
            if let Some(t) = codec.nal_type(nal) {
                if codec.is_parameter_set(t) {
                    params.insert(t, nal.clone());
                }
                keyframe |= codec.is_keyframe(t);
            }
        }
        if keyframe {
            self.stats.keyframes.inc();
            self.waiting_for_keyframe = false;
        } else if self.waiting_for_keyframe {
            return;
        }
        let nals: Vec<&[u8]> = au.nals.iter().map(Vec::as_slice).collect();
        let sets: Vec<&[u8]> = params.values().map(Vec::as_slice).collect();
        let mut data = Vec::with_capacity(au.nals.iter().map(|n| n.len() + 4).sum::<usize>() + 64);
        es_mux::annex_b(codec, &nals, &sets, &mut data);
        let track = *mux_track;
        let Some((pts, dts, (data, keyframe))) = reorder.push(pts, (data, keyframe)) else {
            return;
        };
        self.stats.video.frames.inc();
        self.write(track, pts, dts, keyframe, &data, now90);
    }

    fn audio_au(&mut self, index: usize, au: &AudioAu, now90: i64) {
        let (pts, events) = self.clock.map(index, au.timestamp, now90);
        if events.resynced {
            self.stats.resyncs.inc();
        }
        if self.waiting_for_keyframe {
            return;
        }
        let TrackRx::Audio {
            config, mux_track, ..
        } = &self.tracks[index].rx
        else {
            return;
        };
        let mut data = Vec::with_capacity(au.data.len() + 7);
        if !es_mux::adts(config, &au.data, &mut data) {
            self.stats.audio.malformed.inc();
            return;
        }
        let track = *mux_track;
        self.stats.audio.frames.inc();
        self.write(track, pts, pts, true, &data, now90);
    }

    fn write(&mut self, track: usize, pts: i64, dts: i64, keyframe: bool, data: &[u8], now90: i64) {
        let Some(mux) = self.mux.as_mut() else {
            return;
        };
        let frame = EsFrame {
            track,
            pts: u64::try_from(pts).unwrap_or(0),
            dts: u64::try_from(dts).unwrap_or(0),
            keyframe,
            data,
        };
        if mux.write(
            &frame,
            u64::try_from(now90 + clock::TIMELINE_BASE).unwrap_or(0),
            &mut self.out,
        ) {
            self.mark_running();
        }
    }

    fn mark_running(&mut self) {
        self.got_data = true;
        if !self.running {
            self.running = true;
            self.ctx.set_status(SourceStatus::Running);
        }
    }

    fn tick(&mut self) {
        let now = u64::try_from(self.now90() + clock::TIMELINE_BASE).unwrap_or(0);
        if let Some(mux) = self.mux.as_mut() {
            mux.tick(now, &mut self.out);
        }
        self.flush();
    }

    /// Publishes what the muxer wrote.
    fn flush(&mut self) {
        if self.out.is_empty() {
            return;
        }
        let data = Bytes::from(std::mem::replace(
            &mut self.out,
            Vec::with_capacity(64 * 1024),
        ));
        self.ctx
            .publish(TsChunk::new_unchecked(data, Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(v: serde_json::Value) -> RtspInput {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn key_hides_credentials_and_tracks_settings() {
        let a = RtspFactory::new(&input(serde_json::json!({
            "id": "c", "url": "rtsp://admin:hunter2@cam.example/s1"
        })))
        .unwrap();
        let shown = a.key().to_string();
        assert!(shown.starts_with("rtsp://cam.example/s1 #"), "{shown}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("admin"),
            "{shown}"
        );
        let b = RtspFactory::new(&input(serde_json::json!({
            "id": "c", "url": "rtsp://admin:hunter2@cam.example/s1", "transport": "udp"
        })))
        .unwrap();
        assert_ne!(a.key(), b.key());
    }

    #[test]
    fn rejects_bad_urls() {
        for url in ["http://cam/x", "rtsp://", "not a url"] {
            assert!(
                RtspFactory::new(&input(serde_json::json!({ "id": "c", "url": url }))).is_err(),
                "{url}"
            );
        }
        assert!(
            RtspFactory::new(&input(serde_json::json!({
                "id": "c", "url": "rtsps://cam/x", "transport": "udp"
            })))
            .is_err()
        );
    }

    #[test]
    fn credentials_from_fields_or_url() {
        let url = Url::parse("rtsp://us%40er:p%3Ass@cam/x").unwrap();
        let i = input(serde_json::json!({ "id": "c", "url": url.as_str() }));
        let c = credentials(&url, &i).unwrap().unwrap();
        assert_eq!((c.user.as_str(), c.password.as_str()), ("us@er", "p:ss"));
        let i = input(serde_json::json!({
            "id": "c", "url": url.as_str(), "username": "other", "password": "pw"
        }));
        let c = credentials(&url, &i).unwrap().unwrap();
        assert_eq!((c.user.as_str(), c.password.as_str()), ("other", "pw"));
        let plain = Url::parse("rtsp://cam/x").unwrap();
        let i = input(serde_json::json!({ "id": "c", "url": "rtsp://cam/x" }));
        assert!(credentials(&plain, &i).unwrap().is_none());
        let i = input(serde_json::json!({
            "id": "c", "url": "rtsp://cam/x", "username": "u",
            "password": "${env:GAMMITY_TEST_SURELY_UNSET}"
        }));
        assert!(credentials(&plain, &i).is_err());
    }

    #[test]
    fn control_urls() {
        assert_eq!(control_url("rtsp://h/s", None), "rtsp://h/s");
        assert_eq!(control_url("rtsp://h/s", Some("*")), "rtsp://h/s");
        assert_eq!(
            control_url("rtsp://h/s", Some("trackID=1")),
            "rtsp://h/s/trackID=1"
        );
        assert_eq!(
            control_url("rtsp://h/s/", Some("trackID=1")),
            "rtsp://h/s/trackID=1"
        );
        assert_eq!(
            control_url("rtsp://h/s?a=b", Some("t1")),
            "rtsp://h/s/t1?a=b"
        );
        assert_eq!(control_url("rtsp://h/s", Some("rtsp://o/t")), "rtsp://o/t");
    }

    #[test]
    fn track_selection() {
        let spec = |kind: &str, codec: Codec| TrackSpec {
            kind: kind.into(),
            control: None,
            payload_type: 96,
            clock_rate: 90_000,
            codec,
        };
        let aac = Codec::Aac {
            config: AacConfig::lc(48_000, 2).unwrap(),
            size_length: 13,
            index_length: 3,
            index_delta_length: 3,
            frame_samples: 1024,
        };
        let h264 = Codec::H264 { params: vec![] };
        let all = vec![
            spec("audio", Codec::Unsupported("PCMA".into())),
            spec("audio", aac),
            spec("video", h264.clone()),
            spec(
                "video",
                Codec::H265 {
                    params: vec![],
                    donl: false,
                },
            ),
        ];
        let (sel, skipped) = select_tracks(all.clone(), RtspTracks::All);
        assert_eq!(
            sel.iter().map(|s| s.codec.name()).collect::<Vec<_>>(),
            ["H264", "AAC"]
        );
        assert_eq!(skipped, ["audio (PCMA)"]);
        let (sel, _) = select_tracks(all.clone(), RtspTracks::Video);
        assert_eq!(sel.len(), 1);
        let (sel, _) = select_tracks(all, RtspTracks::Audio);
        assert_eq!(sel[0].codec.name(), "AAC");
        let (sel, skipped) = select_tracks(
            vec![spec("video", h264), spec("video", Codec::Mp2t)],
            RtspTracks::All,
        );
        assert_eq!((sel[0].codec.name(), skipped.len()), ("MP2T", 1));
    }

    /// Random bytes through every parser of the RTSP input: no panic, bounded output.
    #[test]
    fn random_input_never_panics() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..4000 {
            let len = (next() % 600) as usize;
            let mut data: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            if round % 3 == 0 && !data.is_empty() {
                data[0] = b'$';
            }
            let mut reader = proto::Reader::default();
            reader.extend(&data);
            while let Ok(Some(_)) = reader.next_item() {}
            let text = String::from_utf8_lossy(&data);
            for m in &sdp::parse(&text).media {
                let _ = sdp::track(m);
            }
            let _ = proto::parse_transport(&text);
            let _ = proto::parse_session(&text);
            let mut out = Vec::new();
            clock::parse_rtcp(&data, &mut out);
            let _ = rtp::parse(&data);
            let pkt = RtpIn {
                timestamp: next() as u32,
                marker: round % 2 == 0,
                loss: round % 5 == 0,
                payload: &data,
            };
            let mut v = Vec::new();
            VideoDepack::new(NalCodec::H264, false).push(&pkt, &mut v);
            VideoDepack::new(NalCodec::H265, true).push(&pkt, &mut v);
            let mut a = Vec::new();
            AacDepack::new(13, 3, 3, 1024).push(&pkt, &mut a);
            AacDepack::new(6, 2, 2, 1024).push(&pkt, &mut a);
            let _ = AacConfig::parse(&data);
        }
    }
}
