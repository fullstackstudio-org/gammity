//! RTMP caller input (AD-24): gammity connects to an RTMP(S) server, plays a stream and turns
//! its H.264/H.265 and AAC into an SPTS with the same [`FlvRemux`](super::remux::FlvRemux)
//! as the listener input.
//!
//! One session is: TCP (and TLS for `rtmps://`, through rustls with the platform verifier),
//! handshake, `connect`, `createStream`, `play`; then media until `timeout_s` passes without
//! any, the server ends the stream or the connection breaks. A session that ended is
//! retried with an exponential backoff that restarts after a session that delivered media;
//! what the logs say about it follows the on-air rules ([`RetryLog`]).
//!
//! The stream name (and with it the key a server may ask for in its query) never appears in
//! a log line, a status or an error: the source key shows `rtmp://host/app/name` without the
//! query, and text a server sends back is cleaned of the stream name before it is reported.

use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_config::model::{RtmpInput, RtmpMode};
use gammity_core::repeat::{RetryLog, RetryNote};
use gammity_core::stats::Counter;
use gammity_core::{Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus};
use gammity_rtmp::{ClientConfig, ClientRole, ClientSession, RtmpUrl, SessionEvent};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use super::{
    DEFAULT_STALL_S, PublisherStats, READ_BUF, WRITE_TIMEOUT, publish, remux, sleep_until,
};
use crate::InputError;

/// Longest TCP connect and TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait between the first byte sent and the start of the playback.
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
/// First wait between two sessions.
const MIN_BACKOFF: Duration = Duration::from_secs(1);
/// Largest wait between two sessions.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Counters of an RTMP caller input; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct RtmpCallerStats {
    /// Connection attempts, successful or not.
    pub attempts: Counter,
    /// Sessions that reached `play`.
    pub sessions: Counter,
    /// Sessions that ended or failed (and were retried).
    pub disconnects: Counter,
    /// Bytes of audio and video tag bodies received.
    pub bytes: Counter,
}

/// Creates RTMP caller sources from an [`RtmpInput`] in `caller` mode.
#[derive(Debug, Clone)]
pub struct RtmpCallerFactory {
    url: RtmpUrl,
    stall: Duration,
    key: SourceKey,
    stats: Arc<RtmpCallerStats>,
}

impl RtmpCallerFactory {
    /// Validates the input and builds the factory.
    pub fn new(input: &RtmpInput) -> Result<Self, InputError> {
        if input.mode != RtmpMode::Caller {
            return Err(InputError::Invalid("not an RTMP caller input".into()));
        }
        let raw = input
            .url
            .as_deref()
            .ok_or_else(|| InputError::Invalid("an RTMP caller input needs a `url`".into()))?;
        let url = RtmpUrl::parse(raw).map_err(|e| InputError::Invalid(format!("RTMP url: {e}")))?;
        if url.stream.is_none() {
            return Err(InputError::Invalid(
                "RTMP url names no stream: rtmp://host/app/stream".into(),
            ));
        }
        if url.tls {
            crate::http_ts::install_crypto_provider();
        }
        let stall =
            Duration::from_secs(u64::from(input.timeout_s.unwrap_or(DEFAULT_STALL_S).max(1)));
        // The identity holds the whole stream name; `SourceKey::new` leaves the query out of
        // the form shown to people. A keyed hash of the query tells two keys apart.
        let (name, query) =
            gammity_rtmp::url::split_stream_name(url.stream.as_deref().unwrap_or(""));
        let mut key = format!("{}/{name}", url.tc_url());
        if let Some(query) = query {
            let mut hasher = crate::secret_hasher();
            query.hash(&mut hasher);
            key.push_str(&format!(" #{:016x}", hasher.finish()));
        }
        key.push_str(&format!(" timeout={}", stall.as_secs()));
        Ok(Self {
            url,
            stall,
            key: SourceKey::new(key),
            stats: Arc::new(RtmpCallerStats::default()),
        })
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<RtmpCallerStats> {
        Arc::clone(&self.stats)
    }
}

impl SourceFactory for RtmpCallerFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(CallerSource {
            url: self.url.clone(),
            stall: self.stall,
            stats: Arc::clone(&self.stats),
        }))
    }
}

struct CallerSource {
    url: RtmpUrl,
    stall: Duration,
    stats: Arc<RtmpCallerStats>,
}

/// How one session ended.
enum Ended {
    Cancelled,
    /// `got_data` tells whether the session delivered media (restarts the backoff).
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
impl Source for CallerSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let mut delay = MIN_BACKOFF;
        let mut retry_log = RetryLog::new();
        loop {
            ctx.set_status(SourceStatus::Connecting);
            self.stats.attempts.inc();
            match self.session(&ctx).await {
                Ended::Cancelled => return Ok(()),
                Ended::Lost { reason, got_data } => {
                    self.stats.disconnects.inc();
                    if got_data {
                        delay = MIN_BACKOFF;
                        retry_log.recovered();
                    }
                    let server = format!("{}:{}", self.url.host, self.url.port);
                    match retry_log.failed(ctx.on_air(), std::time::Instant::now()) {
                        RetryNote::Lost => {
                            tracing::warn!(source = %ctx.key, "RTMP input {server} lost ({reason}), retrying in {delay:?}");
                        }
                        RetryNote::Summary { attempts } => {
                            tracing::warn!(source = %ctx.key, "RTMP input {server} still retrying ({reason}): {attempts} more failed attempts, retrying in {delay:?}");
                        }
                        RetryNote::Quiet => {
                            tracing::debug!(source = %ctx.key, "RTMP input {server} unavailable ({reason}), retrying in {delay:?}");
                        }
                    }
                    ctx.set_status(SourceStatus::Failed { reason });
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return Ok(()),
                        () = tokio::time::sleep(delay) => {}
                    }
                    delay = (delay * 2).min(MAX_BACKOFF);
                }
            }
        }
    }
}

/// A byte stream to the server: TCP or TLS over TCP.
trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

impl CallerSource {
    /// Text from the server or the stack with the stream name (and so its key) removed.
    fn clean(&self, text: &str) -> String {
        let mut out = text.to_owned();
        if let Some(stream) = &self.url.stream {
            out = out.replace(stream.as_str(), "***");
            if let (_, Some(query)) = gammity_rtmp::url::split_stream_name(stream) {
                out = out.replace(query, "***");
            }
        }
        out
    }

    async fn session(&self, ctx: &SourceCtx) -> Ended {
        let mut io = match connect(&self.url).await {
            Ok(io) => io,
            Err(e) => return lost(self.clean(&e)),
        };
        let config = match ClientConfig::from_url(&self.url, ClientRole::Play) {
            Ok(c) => c,
            Err(e) => return lost(format!("RTMP url: {e}")),
        };
        let mut session = match ClientSession::new(config) {
            Ok(s) => s,
            Err(e) => return lost(format!("RTMP session: {e}")),
        };
        let started = Instant::now();
        let pstats = Arc::new(PublisherStats::default());
        let mut remux = remux::FlvRemux::new(Arc::clone(&pstats), started);
        let mut buf = vec![0u8; READ_BUF];
        let mut playing = false;
        let mut running = false;
        let mut got_data = false;
        let mut bytes_seen = 0u64;
        let mut deadline = tokio::time::Instant::now() + SETUP_TIMEOUT;
        let mut tick = tokio::time::interval(remux::TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let ended = 'session: loop {
            let mut got_media = false;
            while let Some(event) = session.poll_event() {
                match event {
                    SessionEvent::Playing { .. } => {
                        playing = true;
                        self.stats.sessions.inc();
                        deadline = tokio::time::Instant::now() + self.stall;
                    }
                    SessionEvent::Media(m) => {
                        got_media = true;
                        got_data = true;
                        if let Some(notice) =
                            remux.media(m.kind, m.timestamp_ms, &m.data, Instant::now())
                        {
                            warn_on_air!(ctx, source = %ctx.key, "RTMP input: {notice}");
                        }
                    }
                    SessionEvent::Rejected { status } => {
                        let what = self.clean(&format!("{} {}", status.code, status.description));
                        break 'session lost(format!("the server refused: {}", what.trim()));
                    }
                    SessionEvent::StreamEnded { .. } => {
                        break 'session Ended::Lost {
                            reason: "the server ended the stream".into(),
                            got_data,
                        };
                    }
                    _ => {}
                }
            }
            if got_media {
                deadline = tokio::time::Instant::now() + self.stall;
            }
            publish(&mut remux, ctx, &mut running);
            let total = pstats.bytes.get();
            self.stats.bytes.add(total - bytes_seen);
            bytes_seen = total;
            let out = session.take_output();
            if !out.is_empty() {
                match tokio::time::timeout(WRITE_TIMEOUT, io.write_all(&out)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        break Ended::Lost {
                            reason: format!("write failed: {e}"),
                            got_data,
                        };
                    }
                    Err(_) => {
                        break Ended::Lost {
                            reason: "write timed out".into(),
                            got_data,
                        };
                    }
                }
            }
            let wake = remux.next_wake().map(tokio::time::Instant::from_std);
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => break Ended::Cancelled,
                r = io.read(&mut buf) => match r {
                    Ok(0) => break Ended::Lost { reason: "connection closed".into(), got_data },
                    Ok(n) => {
                        if let Err(e) = session.push(&buf[..n]) {
                            break Ended::Lost { reason: format!("protocol error: {e}"), got_data };
                        }
                    }
                    Err(e) => break Ended::Lost { reason: format!("read failed: {e}"), got_data },
                },
                () = sleep_until(wake) => remux.poll(Instant::now()),
                _ = tick.tick() => remux.poll(Instant::now()),
                () = tokio::time::sleep_until(deadline) => {
                    let reason = if playing {
                        format!("no media for {} s", self.stall.as_secs())
                    } else {
                        "the server did not start the stream in time".to_owned()
                    };
                    break Ended::Lost { reason, got_data };
                }
            }
        };
        if matches!(ended, Ended::Lost { .. }) {
            let _ = session.close();
            let out = session.take_output();
            if !out.is_empty() {
                let _ = tokio::time::timeout(Duration::from_millis(200), io.write_all(&out)).await;
            }
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), io.shutdown()).await;
        ended
    }
}

/// Opens the TCP connection (and the TLS session of `rtmps://`).
async fn connect(url: &RtmpUrl) -> Result<Pin<Box<dyn Io>>, String> {
    let tcp = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((url.host.as_str(), url.port)),
    )
    .await
    .map_err(|_| format!("connect timed out after {CONNECT_TIMEOUT:?}"))?
    .map_err(|e| format!("connect failed: {e}"))?;
    let _ = tcp.set_nodelay(true);
    if !url.tls {
        return Ok(Box::pin(tcp));
    }
    use rustls_platform_verifier::ConfigVerifierExt as _;
    let config =
        rustls::ClientConfig::with_platform_verifier().map_err(|e| format!("TLS setup: {e}"))?;
    let name = rustls::pki_types::ServerName::try_from(url.host.clone())
        .map_err(|_| format!("invalid TLS server name {:?}", url.host))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(name, tcp))
        .await
        .map_err(|_| "TLS handshake timed out".to_owned())?
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
    Ok(Box::pin(tls))
}
