//! HTTP-TS push (`type: "http_push"`, task 16.7): the stream is sent to a server as one long
//! chunked `POST` (or `PUT`) of MPEG-TS, and the connection is made again when it ends.
//!
//! The output copies chunks from the stream bus into a bounded channel that feeds the request
//! body; when the server does not take the data for `timeout_s` seconds the connection is
//! closed and made again (the chunks that did not fit meanwhile are dropped and counted, so
//! the stream and its other outputs never wait). Between attempts the wait doubles from
//! `reconnect_s` up to 30 seconds. The status shows in the output list through the
//! [`PushRegistry`](crate::PushRegistry): last success, failures, drops and the backlog.
//!
//! In a cluster (task 15.7) the output follows its send gate: it connects only while the gate
//! is open, the request body ends with an error (the upload is abandoned) the moment the gate
//! closes, and the connection is closed once the gate has been closed for
//! [`SESSION_STOP`], so a node whose fence ended never holds a second upload.
//!
//! Authentication is `none`, `basic`, `bearer` or `sigv4` (signed with an unsigned payload
//! hash, which S3-compatible stores accept over https). Redirects are followed only within the
//! same host. Header values and credentials never reach a log line.
//!
//! With `resolve` (`output.resolve`) the destination, headers and credentials come from a hook
//! before every connection (`start`, then `reconnect`; `rejected` after the server refused
//! the credentials with `401`, `403` or an expired S3 token). When the answer has an expiry,
//! a refresh runs shortly before it beside the connection; its answer is used at the next
//! reconnect (a working connection is never cut for it). A hook without a destination makes
//! the attempt fail with its reason, and the normal backoff applies.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::HttpPushOutput;
use gammity_core::gate::{SESSION_STOP, SendGate};
use gammity_core::{
    Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId, OutputResolveOutcome,
    OutputStatus, StreamId,
};
use http_body::Frame;
use reqwest::header::CONTENT_TYPE;
use tokio::sync::mpsc;

use crate::push::{
    PushConfig, PushRegistry, PushStats, Uploader, display_target, error_chain, sigv4, uploader_for,
};
use crate::resolve::{Asked, CallerResolving, REJECT_BODY_LIMIT, Refresh, push_rejects};
use crate::{OutputBuildError, PlayRegistry};

/// Chunks that may wait for the connection (a chunk is a few dozen KiB at most).
const BACKLOG_CHUNKS: usize = 512;
/// Largest wait between two attempts, unless `reconnect_s` is larger.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How often the counters are refreshed.
const TICK: Duration = Duration::from_secs(1);

/// The body of the request: the chunks the output sends, until it drops the sender. Every
/// frame is checked against the send gate right before it leaves: once the gate is closed the
/// body fails, which abandons the request (task 15.7).
#[derive(Debug)]
struct ChannelBody {
    rx: mpsc::Receiver<Bytes>,
    gate: SendGate,
}

impl http_body::Body for ChannelBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let gate = self.gate.clone();
        self.rx.poll_recv(cx).map(|chunk| {
            chunk.map(|b| {
                if gate.is_open() {
                    Ok(Frame::data(b))
                } else {
                    Err(std::io::Error::other("the send gate closed"))
                }
            })
        })
    }
}

/// Creates HTTP-TS push outputs from an [`HttpPushOutput`] of stream `stream_id`.
#[derive(Debug, Clone)]
pub struct HttpPushFactory {
    cfg: PushConfig,
    stream: StreamId,
    output: OutputId,
    base_delay: Duration,
    stats: Arc<PushStats>,
    registry: PushRegistry,
}

impl HttpPushFactory {
    /// Validates the output configuration and builds the factory.
    ///
    /// # Errors
    ///
    /// The URL or a header name is not valid.
    pub fn new(
        stream_id: &str,
        cfg: &HttpPushOutput,
        registry: &PlayRegistry,
    ) -> Result<Self, OutputBuildError> {
        Ok(Self {
            cfg: PushConfig::from_output(cfg)?,
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            base_delay: Duration::from_secs(u64::from(cfg.reconnect_s.max(1))),
            stats: Arc::default(),
            registry: registry.pushes().clone(),
        })
    }

    /// Binds the output to its `resolve` hook (`output.resolve`) through `gate`; nothing
    /// without `resolve`.
    #[must_use]
    pub fn with_resolve(mut self, gate: &gammity_core::OutputResolveGate) -> Self {
        self.cfg.bind(
            gate,
            self.stream.as_str(),
            self.output.as_str(),
            gammity_core::OutputResolveKind::HttpPush,
            &self.stats,
        );
        self
    }

    /// Counters shared by every output this factory creates.
    #[must_use]
    pub fn stats(&self) -> Arc<PushStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for HttpPushFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(HttpPushTask {
            factory: self.clone(),
        }))
    }
}

#[derive(Debug)]
struct HttpPushTask {
    factory: HttpPushFactory,
}

/// How one connection ended.
enum End {
    /// Cancelled or the stream stopped: the output ends.
    Stop,
    /// The connection could not be made or was lost; `carried` tells whether it took data,
    /// `rejected` the status with which the server refused the credentials.
    Lost {
        reason: String,
        carried: bool,
        rejected: Option<u16>,
    },
    /// The send gate stayed closed for [`SESSION_STOP`]: the upload was ended on purpose.
    Gated,
}

#[async_trait]
impl Output for HttpPushTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        let _registration =
            f.registry
                .register(f.stream.as_str(), f.output.as_str(), Arc::clone(&f.stats));
        let target = f.cfg.target();
        let mut delay = f.base_delay;
        // `output.resolve`: the hook binding and the refresh beside the connection.
        let mut resolving = f
            .cfg
            .binding()
            .map(|b| (CallerResolving::new(Arc::clone(b)), Refresh::default()));
        loop {
            // Connect only while the send gate is open: a node waiting for its fence never
            // opens a second upload at the destination.
            if !ctx.may_send() {
                ctx.set_status(OutputStatus::Idle);
                let gate = ctx.gate.clone();
                loop {
                    tokio::select! {
                        biased;
                        () = gate.opened() => break,
                        ev = ctx.next() => match ev {
                            OutputEvent::Chunk(_) | OutputEvent::Lagged(_) => {}
                            OutputEvent::Closed | OutputEvent::Cancelled => return Ok(()),
                        },
                    }
                }
            }
            ctx.set_status(OutputStatus::Starting);
            let (reason, carried) = match self.connection(&mut ctx, resolving.as_mut()).await {
                End::Stop => return Ok(()),
                End::Gated => {
                    tracing::info!(stream = %f.stream, output = %f.output, "HTTP push to {target} ended: the cluster fence closed its gate");
                    continue;
                }
                End::Lost {
                    reason,
                    carried,
                    rejected,
                } => {
                    if let Some((r, _)) = resolving.as_mut() {
                        r.ended(carried, rejected);
                    }
                    (reason, carried)
                }
            };
            if carried {
                delay = f.base_delay;
            }
            f.stats.failure(&reason);
            tracing::warn!(stream = %f.stream, output = %f.output, "HTTP push to {target} lost ({reason}), retrying in {delay:?}");
            ctx.set_status(OutputStatus::Failed { reason });
            // The stream goes on while we wait; take its chunks off the bus and send nothing.
            let wait = tokio::time::sleep(delay);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    biased;
                    () = &mut wait => break,
                    ev = ctx.next() => match ev {
                        OutputEvent::Chunk(_) | OutputEvent::Lagged(_) => {}
                        OutputEvent::Closed | OutputEvent::Cancelled => return Ok(()),
                    },
                }
            }
            delay = (delay * 2).min(MAX_BACKOFF.max(f.base_delay));
        }
    }
}

/// Whether a refreshed `outcome` may still be used at `now`: not a resolved answer whose
/// lifetime has run out (or that has none: such an answer is asked for at every connect).
fn still_valid(outcome: &OutputResolveOutcome, now: Instant) -> bool {
    match outcome {
        OutputResolveOutcome::Resolved(t) => t.valid_until.is_some_and(|until| until > now),
        OutputResolveOutcome::Configured | OutputResolveOutcome::Unavailable { .. } => true,
    }
}

impl HttpPushTask {
    /// The client of the next connection: the configured one, or what the hook says.
    async fn uploader(
        &self,
        ctx: &OutputCtx,
        resolving: Option<&mut (CallerResolving, Refresh)>,
    ) -> Result<Uploader, End> {
        let f = &self.factory;
        let lost = |reason: String| End::Lost {
            reason,
            carried: false,
            rejected: None,
        };
        let Some((r, refresh)) = resolving else {
            // Resolved on every attempt, so a changed environment variable is picked up.
            return Uploader::new(&f.cfg).map_err(lost);
        };
        // A refresh that answered during the last connection is used now, unless the server
        // refused the credentials since or the answer expired meanwhile (a long connection):
        // then the hook is asked again.
        let fresh = refresh
            .take()
            .filter(|_| !r.rejected_pending())
            .filter(|o| still_valid(o, Instant::now()));
        let outcome = match fresh {
            Some(o) => o,
            None => match r.next(&ctx.cancel, &ctx.gate).await {
                Asked::Outcome(o) => o,
                Asked::Gated => return Err(End::Gated),
                Asked::Cancelled => return Err(End::Stop),
            },
        };
        match uploader_for(&f.cfg, &outcome) {
            Ok((uploader, until)) => {
                refresh.plan(&r.binding, &ctx.cancel, &ctx.gate, Instant::now(), until);
                Ok(uploader)
            }
            Err(reason) => {
                refresh.stop();
                Err(lost(reason))
            }
        }
    }

    /// One connection: the request with the stream as its body, until it ends.
    async fn connection(
        &self,
        ctx: &mut OutputCtx,
        resolving: Option<&mut (CallerResolving, Refresh)>,
    ) -> End {
        let f = &self.factory;
        let uploader = match self.uploader(ctx, resolving).await {
            Ok(u) => u,
            Err(end) => return end,
        };
        let url = uploader.exact_url().clone();
        let verb = uploader.method().clone();
        let (tx, rx) = mpsc::channel::<Bytes>(BACKLOG_CHUNKS);
        let mut req = uploader
            .request(&verb, &url)
            .header(CONTENT_TYPE, "video/mp2t");
        req = uploader.authenticate(
            req,
            &verb,
            &url,
            Some("video/mp2t"),
            sigv4::UNSIGNED_PAYLOAD,
        );
        let mut send = Box::pin(
            req.body(reqwest::Body::wrap(ChannelBody {
                rx,
                gate: ctx.gate.clone(),
            }))
            .send(),
        );
        let gate = ctx.gate.clone();
        // Made once: the other branches of the loop must not restart its clock.
        let gated = gate.closed_for(SESSION_STOP);
        tokio::pin!(gated);
        // A resolved destination is never shown: the configured one stands for it.
        let shown = if f.cfg.binding().is_some() {
            f.cfg.target()
        } else {
            display_target(&url)
        };
        tracing::info!(stream = %f.stream, output = %f.output, "HTTP push sending to {shown}");
        ctx.set_status(OutputStatus::Running);

        let timeout = f.cfg.timeout();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut sent: u64 = 0;
        let mut pending_bytes: u64 = 0;
        let mut full_since: Option<Instant> = None;
        loop {
            tokio::select! {
                biased;
                answer = &mut send => {
                    f.stats.success(pending_bytes);
                    let carried = sent > 0;
                    let mut rejected = None;
                    let reason = match answer {
                        Ok(resp) if resp.status().is_success() => {
                            format!("the server ended the request (HTTP {})", resp.status())
                        }
                        Ok(resp) if resp.status().is_redirection() => format!(
                            "HTTP {}: a redirect to another host (or too many) is not followed",
                            resp.status()
                        ),
                        Ok(mut resp) => {
                            let status = resp.status();
                            // The start of a `400` tells an expired S3 token.
                            let mut head: Vec<u8> = Vec::new();
                            if status.as_u16() == 400 {
                                while head.len() < REJECT_BODY_LIMIT {
                                    match resp.chunk().await {
                                        Ok(Some(c)) => head.extend_from_slice(&c),
                                        _ => break,
                                    }
                                }
                            }
                            rejected = push_rejects(status.as_u16(), &head)
                                .then_some(status.as_u16());
                            format!("HTTP {status}")
                        }
                        Err(e) => error_chain(&e),
                    };
                    return End::Lost { reason, carried, rejected };
                }
                () = &mut gated => return End::Gated,
                _ = tick.tick() => {
                    f.stats.success(pending_bytes);
                    pending_bytes = 0;
                    f.stats.set_queued(BACKLOG_CHUNKS - tx.capacity());
                }
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => match tx.try_send(chunk.data().clone()) {
                        Ok(()) => {
                            full_since = None;
                            sent += chunk.len() as u64;
                            pending_bytes += chunk.len() as u64;
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            f.stats.drop_one();
                            let since = *full_since.get_or_insert_with(Instant::now);
                            if since.elapsed() >= timeout {
                                return End::Lost {
                                    reason: "the server does not take the data".to_owned(),
                                    carried: sent > 0,
                                    rejected: None,
                                };
                            }
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            // The request ended; the answer arrives through `send`.
                        }
                    },
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed | OutputEvent::Cancelled => return End::Stop,
                },
            }
        }
    }
}

#[cfg(test)]
#[path = "http_push_tests.rs"]
mod tests;
