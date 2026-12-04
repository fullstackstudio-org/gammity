//! The WebSocket endpoint `/api/v1/ws`.
//!
//! Per connection there are two tasks joined by a bounded queue: the *producer* (this module's
//! [`run_connection`] loop) turns hub frames, log lines and config events into messages, and
//! the *writer* pushes them into the socket. The producer never waits for the socket:
//!
//! - `system.stats` and `streams.update` are "latest wins": when the queue is full the message
//!   is dropped, and after a dropped `streams.update` the next tick sends a full
//!   `streams.snapshot` instead, so the client converges without having seen every delta.
//! - log lines are collected in a bounded batch and flushed at most 10 times a second; lines
//!   that do not fit are counted in `dropped`.
//! - `stream.detail` (topic `stream:<id>`) is "latest wins" too; `stream.psi` is sent when a
//!   tree revision differs from the one the client last received, so a dropped tree is sent
//!   again on the next tick; `stream.tr101290` (the ETSI TR 101 290 report of a side) follows
//!   the same rule with the report revision.
//! - `multiplexes.update` follows the same rules as `streams.update` (a dropped update is
//!   followed by a full `multiplexes.snapshot`); `multiplex.detail` (topic `multiplex:<id>`)
//!   is "latest wins" and `multiplex.psi` is sent when the tree revision differs from the one
//!   the client last received.
//! - `align.update` (topic `align`) is "latest wins" like `cluster.update`: the aligned streams
//!   and sets of this server once per second while something changed.
//! - `provisioning.changed` (topic `provisioning`) carries only a revision: it is sent once after
//!   subscribing and whenever a provisioning source changed its state or its proposal, and a
//!   burst of changes can arrive as one message. The client fetches `GET /provisioning` again.
//! - a client whose queue stays full for [`WsLimits::stall_limit`], or whose socket accepts
//!   nothing for [`WsLimits::write_timeout`], is disconnected. A browser that stopped reading
//!   therefore costs a bounded amount of memory and never slows the hub or other clients.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, Utf8Bytes};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use gammity_config::ConfigEvent;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::dto::{
    ClientMessage, ClusterAlign, ClusterLive, ConfigChanged, ConfigInvalid, Hello, LinkOverview,
    LogBatch, LogLine, MuxPsi, NodesOverview, ProvisioningChanged, ServerMessage, StreamDetail,
    StreamEventInfo, StreamPreview, StreamPsi, UserRole, WsError,
};
use crate::logs::LogFilter;
use crate::stats_hub::HubFrame;

/// Largest message a client may send.
pub const MAX_CLIENT_MESSAGE: usize = 16 * 1024;
/// Lines of history sent when a client subscribes to `logs`.
const LOG_BACKLOG: usize = 500;
/// Prefix of the per-stream detail topic (`stream:<id>`).
const STREAM_TOPIC: &str = "stream:";
/// Prefix of the per-adapter topic (`adapter:<id>`).
const ADAPTER_TOPIC: &str = "adapter:";
/// Prefix of the per-multiplex detail topic (`multiplex:<id>`).
const MUX_TOPIC: &str = "multiplex:";
/// Most `stream:<id>` topics one connection may hold.
const MAX_DETAIL_TOPICS: usize = 4;
/// Most `multiplex:<id>` topics one connection may hold.
const MAX_MUX_TOPICS: usize = 4;

/// The update the `link` topic owes a client that last received `last`: the new overview when
/// it differs (and remembered as sent), `None` when nothing changed.
fn link_change(last: &mut Option<LinkOverview>, now: LinkOverview) -> Option<LinkOverview> {
    if last.as_ref() == Some(&now) {
        return None;
    }
    *last = Some(now.clone());
    Some(now)
}

/// The update the `cluster` topic owes a client; same rule as [`link_change`].
fn cluster_change(last: &mut Option<ClusterLive>, now: ClusterLive) -> Option<ClusterLive> {
    if last.as_ref() == Some(&now) {
        return None;
    }
    *last = Some(now.clone());
    Some(now)
}

/// The update the `align` topic owes a client; same rule as [`link_change`].
fn align_change(last: &mut Option<ClusterAlign>, now: ClusterAlign) -> Option<ClusterAlign> {
    if last.as_ref() == Some(&now) {
        return None;
    }
    *last = Some(now.clone());
    Some(now)
}

/// The update the `nodes` topic owes a client; same rule as [`link_change`].
fn nodes_change(last: &mut Option<NodesOverview>, now: NodesOverview) -> Option<NodesOverview> {
    if last.as_ref() == Some(&now) {
        return None;
    }
    *last = Some(now.clone());
    Some(now)
}

/// Tunables of a connection.
#[derive(Debug, Clone, Copy)]
pub struct WsLimits {
    /// Messages that may wait for the socket.
    pub queue_len: usize,
    /// How long the queue may stay full before the client is disconnected.
    pub stall_limit: Duration,
    /// How long one socket write may take.
    pub write_timeout: Duration,
    /// Interval at which collected log lines are flushed.
    pub log_flush: Duration,
    /// Log lines kept for the next flush; more are counted as dropped.
    pub max_pending_logs: usize,
}

impl Default for WsLimits {
    fn default() -> Self {
        Self {
            queue_len: 64,
            stall_limit: Duration::from_secs(10),
            write_timeout: Duration::from_secs(15),
            log_flush: Duration::from_millis(100),
            max_pending_logs: 500,
        }
    }
}

/// Why a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// The client closed or the socket failed on the read side.
    ClientClosed,
    /// The client did not read fast enough.
    SlowClient,
    /// The server is shutting down.
    Shutdown,
    /// Writing to the socket failed.
    WriteFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriterEnd {
    Done,
    Failed,
    Stalled,
}

/// One `stream:<id>` subscription.
#[derive(Debug)]
struct DetailTopic {
    stream: String,
    /// Tree revision the client last received per side (`None` = outgoing stream).
    sent: Vec<(Option<String>, u64)>,
    /// TR 101 290 report revision the client last received per side.
    sent_tr: Vec<(Option<String>, u64)>,
}

/// One `multiplex:<id>` subscription.
#[derive(Debug)]
struct MuxDetailTopic {
    mux: String,
    /// Tree revision the client last received (0: none).
    sent_rev: u64,
}

#[derive(Debug, Default)]
struct Topics {
    streams: bool,
    multiplexes: bool,
    system: bool,
    sessions: bool,
    logs: bool,
    history: bool,
    cas: bool,
    link: bool,
    cluster: bool,
    align: bool,
    provisioning: bool,
    nodes: bool,
}

/// State of one connection.
struct Conn<'a> {
    api: &'a ApiState,
    role: UserRole,
    out: mpsc::Sender<Message>,
    limits: WsLimits,
    topics: Topics,
    /// Frames up to this sequence number are covered by the last snapshot.
    streams_seq: u64,
    /// The next `streams.*` message must be a full snapshot.
    streams_resync: bool,
    /// Frames up to this sequence number are covered by the last `multiplexes.snapshot`.
    muxes_seq: u64,
    /// The next `multiplexes.*` message must be a full snapshot.
    muxes_resync: bool,
    /// Frames up to this sequence number are covered by the last `sessions.snapshot`.
    sessions_seq: u64,
    /// The next `sessions.*` message must be a full snapshot.
    sessions_resync: bool,
    /// Log lines up to this id were part of the backlog.
    log_floor: u64,
    pending_logs: Vec<Arc<LogLine>>,
    dropped_logs: u64,
    full_since: Option<Instant>,
    /// `stream:<id>` subscriptions.
    details: Vec<DetailTopic>,
    /// The `adapters` and `adapter:<id>` topics.
    adapters: crate::adapters::WsAdapters,
    /// `multiplex:<id>` subscriptions.
    mux_details: Vec<MuxDetailTopic>,
    /// The softcams and CA systems last sent on the `cas` topic.
    cas_last: Option<(Vec<crate::dto::SoftcamInfo>, Vec<crate::dto::CasSystemInfo>)>,
    /// What the `link` topic last sent (`None` before the snapshot).
    link_last: Option<LinkOverview>,
    /// What the `cluster` topic last sent (`None` before the snapshot).
    cluster_last: Option<ClusterLive>,
    /// What the `align` topic last sent (`None` before the snapshot).
    align_last: Option<ClusterAlign>,
    /// What the `nodes` topic last sent (`None` before the snapshot).
    nodes_last: Option<NodesOverview>,
}

impl Conn<'_> {
    /// Queues a message; false when the queue is full (or the writer is gone).
    fn send_text(&mut self, text: Utf8Bytes) -> bool {
        match self.out.try_send(Message::Text(text)) {
            Ok(()) => {
                self.full_since = None;
                true
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.full_since.get_or_insert_with(Instant::now);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    fn send(&mut self, message: &ServerMessage) -> bool {
        // The messages are plain data; serialization cannot fail.
        let text = serde_json::to_string(message).unwrap_or_default();
        self.send_text(Utf8Bytes::from(text))
    }

    fn stalled(&self) -> bool {
        self.full_since
            .is_some_and(|since| since.elapsed() >= self.limits.stall_limit)
    }

    fn error(&mut self, code: &str, message: String) {
        self.send(&ServerMessage::Error(WsError {
            code: code.to_owned(),
            message,
        }));
    }

    fn hello(&mut self) {
        let config = self.api.config_status();
        let hello = Hello {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            revision: config.revision.clone(),
            server_time_ms: now_ms(),
            role: serde_json::to_value(self.role)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            config,
        };
        self.send(&ServerMessage::Hello(hello));
    }

    fn send_snapshot(&mut self) {
        let snapshot = self.api.hub().snapshot();
        let seq = snapshot.seq;
        if self.send(&ServerMessage::StreamsSnapshot(snapshot)) {
            self.streams_seq = seq;
            self.streams_resync = false;
        } else {
            self.streams_resync = true;
        }
    }

    fn send_mux_snapshot(&mut self) {
        let snapshot = self.api.hub().mux_snapshot();
        let seq = snapshot.seq;
        if self.send(&ServerMessage::MuxesSnapshot(snapshot)) {
            self.muxes_seq = seq;
            self.muxes_resync = false;
        } else {
            self.muxes_resync = true;
        }
    }

    /// Sends `multiplex.detail` for subscription `i`; false when the multiplex left the
    /// config.
    fn send_mux_detail(&mut self, i: usize) -> bool {
        let Some(mux) = self.mux_details.get(i).map(|d| d.mux.clone()) else {
            return false;
        };
        let Some(detail) = self.api.hub().mux_detail(&mux) else {
            return false;
        };
        // Latest wins: a dropped detail is replaced by the next one.
        self.send(&ServerMessage::MuxDetail(Box::new(detail)));
        true
    }

    /// Sends `multiplex.psi` for subscription `i` when its tree revision differs from the one
    /// the client has.
    fn sync_mux_psi(&mut self, i: usize) {
        let Some(topic) = self.mux_details.get(i) else {
            return;
        };
        let (mux, known) = (topic.mux.clone(), topic.sent_rev);
        let tree = self.api.hub().mux_tree(&mux);
        let revision = tree.as_ref().map_or(0, |t| t.revision);
        if revision == known {
            return;
        }
        let message = MuxPsi {
            multiplex: mux,
            tree: tree.map(|t| (*t).clone()),
        };
        if self.send(&ServerMessage::MuxPsi(Box::new(message)))
            && let Some(topic) = self.mux_details.get_mut(i)
        {
            topic.sent_rev = revision;
        }
    }

    fn subscribe_mux_detail(&mut self, mux: &str) {
        if self.api.config().config().multiplex(mux).is_none() {
            self.error(
                "unknown_multiplex",
                format!("multiplex '{mux}' does not exist"),
            );
            return;
        }
        let i = match self.mux_details.iter().position(|d| d.mux == mux) {
            Some(i) => {
                // Subscribing again sends everything again.
                if let Some(d) = self.mux_details.get_mut(i) {
                    d.sent_rev = 0;
                }
                i
            }
            None if self.mux_details.len() >= MAX_MUX_TOPICS => {
                self.error(
                    "too_many_topics",
                    format!("at most {MAX_MUX_TOPICS} multiplex topics per connection"),
                );
                return;
            }
            None => {
                self.mux_details.push(MuxDetailTopic {
                    mux: mux.to_owned(),
                    sent_rev: 0,
                });
                self.mux_details.len() - 1
            }
        };
        self.send_mux_detail(i);
        self.sync_mux_psi(i);
    }

    fn send_sessions_snapshot(&mut self) {
        let snapshot = self.api.hub().sessions_snapshot();
        let seq = snapshot.seq;
        if self.send(&ServerMessage::SessionsSnapshot(snapshot)) {
            self.sessions_seq = seq;
            self.sessions_resync = false;
        } else {
            self.sessions_resync = true;
        }
    }

    /// Sends `stream.detail` for subscription `i`; false when the stream left the config.
    fn send_detail(&mut self, i: usize) -> bool {
        let Some(stream) = self.details.get(i).map(|d| d.stream.clone()) else {
            return false;
        };
        let Some(status) = self.api.hub().stream_detail_status(&stream) else {
            return false;
        };
        // Latest wins: a dropped detail is replaced by the next one.
        self.send(&ServerMessage::StreamDetail(Box::new(StreamDetail {
            stream,
            time_ms: now_ms(),
            status,
        })));
        true
    }

    /// Sends `stream.psi` for every side of subscription `i` whose tree revision differs from
    /// the one the client has.
    fn sync_psi(&mut self, i: usize) {
        let Some(topic) = self.details.get_mut(i) else {
            return;
        };
        let stream = topic.stream.clone();
        let mut sent = std::mem::take(&mut topic.sent);
        let sides = self.api.hub().analyzer_sides(&stream);
        // Sides that stopped: their tree is cleared.
        for (input, rev) in &mut sent {
            if *rev != 0 && !sides.iter().any(|(side, _)| side == input) {
                let message = StreamPsi {
                    stream: stream.clone(),
                    input: input.clone(),
                    tree: None,
                };
                if self.send(&ServerMessage::StreamPsi(Box::new(message))) {
                    *rev = 0;
                }
            }
        }
        for (input, handle) in sides {
            let rev = handle.psi_tree_revision();
            let known = sent.iter().position(|(side, _)| *side == input);
            if known.and_then(|k| sent.get(k)).map_or(0, |(_, r)| *r) == rev {
                continue;
            }
            let tree = handle
                .psi_tree()
                .map(|t| crate::psi_detail::psi_detail(&t, handle.stream_time_unix()));
            let message = StreamPsi {
                stream: stream.clone(),
                input: input.clone(),
                tree,
            };
            if self.send(&ServerMessage::StreamPsi(Box::new(message))) {
                match known.and_then(|k| sent.get_mut(k)) {
                    Some(entry) => entry.1 = rev,
                    None => sent.push((input, rev)),
                }
            }
        }
        sent.retain(|(_, rev)| *rev != 0);
        if let Some(topic) = self.details.get_mut(i) {
            topic.sent = sent;
        }
    }

    /// Sends `stream.tr101290` for every side of subscription `i` whose report revision
    /// differs from the one the client has; same rules as [`Self::sync_psi`].
    fn sync_tr101290(&mut self, i: usize) {
        let Some(topic) = self.details.get_mut(i) else {
            return;
        };
        let stream = topic.stream.clone();
        let mut sent = std::mem::take(&mut topic.sent_tr);
        let sides = self.api.hub().analyzer_sides(&stream);
        for (input, rev) in &mut sent {
            if *rev != 0 && !sides.iter().any(|(side, _)| side == input) {
                let message = crate::dto::StreamTr101290 {
                    stream: stream.clone(),
                    input: input.clone(),
                    report: None,
                };
                if self.send(&ServerMessage::StreamTr101290(Box::new(message))) {
                    *rev = 0;
                }
            }
        }
        for (input, handle) in sides {
            let rev = handle.tr101290_revision();
            let known = sent.iter().position(|(side, _)| *side == input);
            if known.and_then(|k| sent.get(k)).map_or(0, |(_, r)| *r) == rev {
                continue;
            }
            let message = crate::dto::StreamTr101290 {
                stream: stream.clone(),
                input: input.clone(),
                report: handle
                    .tr101290()
                    .map(|r| crate::dto::Tr101290Report::of(&r)),
            };
            if self.send(&ServerMessage::StreamTr101290(Box::new(message))) {
                match known.and_then(|k| sent.get_mut(k)) {
                    Some(entry) => entry.1 = rev,
                    None => sent.push((input, rev)),
                }
            }
        }
        sent.retain(|(_, rev)| *rev != 0);
        if let Some(topic) = self.details.get_mut(i) {
            topic.sent_tr = sent;
        }
    }

    fn subscribe_detail(&mut self, stream: &str) {
        if self.api.config().effective().stream(stream).is_none() {
            self.error(
                "unknown_stream",
                format!("stream '{stream}' does not exist"),
            );
            return;
        }
        let i = match self.details.iter().position(|d| d.stream == stream) {
            Some(i) => {
                // Subscribing again sends everything again.
                if let Some(d) = self.details.get_mut(i) {
                    d.sent.clear();
                    d.sent_tr.clear();
                }
                i
            }
            None if self.details.len() >= MAX_DETAIL_TOPICS => {
                self.error(
                    "too_many_topics",
                    format!("at most {MAX_DETAIL_TOPICS} stream topics per connection"),
                );
                return;
            }
            None => {
                self.details.push(DetailTopic {
                    stream: stream.to_owned(),
                    sent: Vec::new(),
                    sent_tr: Vec::new(),
                });
                self.details.len() - 1
            }
        };
        self.send_detail(i);
        self.sync_psi(i);
        self.sync_tr101290(i);
    }

    /// The adapter hub, or an error to the client when this server runs no adapters.
    fn adapter_hub(&mut self) -> Option<crate::AdapterHub> {
        let hub = self.api.adapters().cloned();
        if hub.is_none() {
            self.error(
                "unknown_adapter",
                "this server runs no DVB adapters".to_owned(),
            );
        }
        hub
    }

    /// Runs `f` on the adapter topics with a way to send messages.
    fn with_adapters<R>(
        &mut self,
        f: impl FnOnce(&mut crate::adapters::WsAdapters, &mut dyn FnMut(&ServerMessage) -> bool) -> R,
    ) -> R {
        let mut topics = std::mem::take(&mut self.adapters);
        let result = f(&mut topics, &mut |m| self.send(m));
        self.adapters = topics;
        result
    }

    fn subscribe_adapter(&mut self, id: &str) {
        let Some(hub) = self.adapter_hub() else {
            return;
        };
        match self.with_adapters(|a, send| a.subscribe_detail(&hub, id, send)) {
            Ok(()) => {}
            Err(crate::adapters::TopicError::Unknown) => {
                self.error("unknown_adapter", format!("adapter '{id}' does not exist"));
            }
            Err(crate::adapters::TopicError::TooMany) => self.error(
                "too_many_topics",
                format!(
                    "at most {} adapter topics per connection",
                    crate::adapters::MAX_DETAIL_TOPICS
                ),
            ),
        }
    }

    /// Once per second: changed adapter rows and adapter details.
    /// Sends `cas.update` when the softcams or CA systems changed since the last message.
    fn cas_tick(&mut self) {
        if !self.topics.cas {
            return;
        }
        let Some(hub) = self.api.cas() else {
            return;
        };
        let snapshot = hub.snapshot();
        let now = (snapshot.softcams.clone(), snapshot.systems.clone());
        if self.cas_last.as_ref() != Some(&now) {
            self.cas_last = Some(now);
            self.send(&ServerMessage::CasUpdate(snapshot));
        }
    }

    /// Sends `link.update` when the link (peers, sessions, upstreams, inputs, mirror rules)
    /// changed since the last message. Latest wins: nothing is queued for a slow client.
    fn link_tick(&mut self) {
        if !self.topics.link {
            return;
        }
        let now = self.api.link().overview();
        if let Some(update) = link_change(&mut self.link_last, now) {
            self.send(&ServerMessage::LinkUpdate(Box::new(update)));
        }
    }

    /// Sends `cluster.update` when the cluster view changed since the last message. Latest
    /// wins, like the link topic.
    fn cluster_tick(&mut self) {
        if !self.topics.cluster {
            return;
        }
        let now = crate::routes::cluster::live(self.api);
        if let Some(update) = cluster_change(&mut self.cluster_last, now) {
            self.send(&ServerMessage::ClusterUpdate(Box::new(update)));
        }
    }

    /// Sends `align.update` when the aligned streams or their sets changed since the last
    /// message. Latest wins, like the cluster topic.
    fn align_tick(&mut self) {
        if !self.topics.align {
            return;
        }
        let now = crate::routes::cluster::align_view(self.api, None);
        if let Some(update) = align_change(&mut self.align_last, now) {
            self.send(&ServerMessage::AlignUpdate(Box::new(update)));
        }
    }

    /// Sends `nodes.update` when the list of other servers changed since the last message.
    /// Latest wins, like the link topic; the managed servers are read from the cache the
    /// servers overview keeps (refreshed in the background).
    fn nodes_tick(&mut self) {
        if !self.topics.nodes {
            return;
        }
        let now = crate::routes::nodes::live(self.api);
        if let Some(update) = nodes_change(&mut self.nodes_last, now) {
            self.send(&ServerMessage::NodesUpdate(Box::new(update)));
        }
    }

    fn adapters_tick(&mut self) {
        let Some(hub) = self.api.adapters().cloned() else {
            return;
        };
        let gone = self.with_adapters(|a, send| a.tick(&hub, send));
        for id in gone {
            self.error("unknown_adapter", format!("adapter '{id}' was removed"));
        }
    }

    fn subscribe(&mut self, topics: &[String]) {
        for topic in topics {
            if let Some(stream) = topic.strip_prefix(STREAM_TOPIC) {
                self.subscribe_detail(stream);
                continue;
            }
            if let Some(adapter) = topic.strip_prefix(ADAPTER_TOPIC) {
                self.subscribe_adapter(adapter);
                continue;
            }
            if let Some(mux) = topic.strip_prefix(MUX_TOPIC) {
                self.subscribe_mux_detail(mux);
                continue;
            }
            match topic.as_str() {
                "cas" => match self.api.cas() {
                    Some(hub) => {
                        let snapshot = hub.snapshot();
                        self.topics.cas = true;
                        self.cas_last = Some((snapshot.softcams.clone(), snapshot.systems.clone()));
                        self.send(&ServerMessage::CasSnapshot(snapshot));
                    }
                    None => self.error(
                        "cas_unavailable",
                        "this server publishes no conditional access".to_owned(),
                    ),
                },
                "link" => {
                    let overview = self.api.link().overview();
                    self.topics.link = true;
                    self.link_last = Some(overview.clone());
                    self.send(&ServerMessage::LinkSnapshot(Box::new(overview)));
                }
                "cluster" => {
                    let live = crate::routes::cluster::live(self.api);
                    self.topics.cluster = true;
                    self.cluster_last = Some(live.clone());
                    self.send(&ServerMessage::ClusterSnapshot(Box::new(live)));
                }
                "align" => {
                    let view = crate::routes::cluster::align_view(self.api, None);
                    self.topics.align = true;
                    self.align_last = Some(view.clone());
                    self.send(&ServerMessage::AlignSnapshot(Box::new(view)));
                }
                "provisioning" => {
                    self.topics.provisioning = true;
                    let revision = *self.api.provisioning().subscribe().borrow();
                    self.send(&ServerMessage::ProvisioningChanged(ProvisioningChanged {
                        revision,
                    }));
                }
                "nodes" => {
                    let overview = crate::routes::nodes::live(self.api);
                    self.topics.nodes = true;
                    self.nodes_last = Some(overview.clone());
                    self.send(&ServerMessage::NodesSnapshot(Box::new(overview)));
                }
                "adapters" => {
                    if let Some(hub) = self.adapter_hub() {
                        self.with_adapters(|a, send| a.subscribe_list(&hub, send));
                    }
                }
                "streams" => {
                    self.topics.streams = true;
                    self.send_snapshot();
                }
                "multiplexes" => {
                    self.topics.multiplexes = true;
                    self.send_mux_snapshot();
                }
                "system" => {
                    self.topics.system = true;
                    let stats = self.api.hub().system_stats();
                    self.send(&ServerMessage::SystemStats(stats));
                }
                "sessions" => {
                    self.topics.sessions = true;
                    self.send_sessions_snapshot();
                }
                // No backlog: the client fetches `GET /history` and appends the ticks.
                "history" => self.topics.history = true,
                "logs" => {
                    self.topics.logs = true;
                    let lines = self.api.logs().tail(&LogFilter::default(), LOG_BACKLOG);
                    self.log_floor = lines.last().map_or(self.log_floor, |l| l.id);
                    self.pending_logs.clear();
                    self.dropped_logs = 0;
                    let batch = LogBatch {
                        lines: lines.iter().map(|l| (**l).clone()).collect(),
                        dropped: 0,
                        backlog: true,
                    };
                    self.send(&ServerMessage::Log(batch));
                }
                other => self.error("unknown_topic", format!("unknown topic '{other}'")),
            }
        }
    }

    fn unsubscribe(&mut self, topics: &[String]) {
        for topic in topics {
            if let Some(stream) = topic.strip_prefix(STREAM_TOPIC) {
                self.details.retain(|d| d.stream != stream);
                continue;
            }
            if let Some(adapter) = topic.strip_prefix(ADAPTER_TOPIC) {
                self.adapters.unsubscribe_detail(adapter);
                continue;
            }
            if let Some(mux) = topic.strip_prefix(MUX_TOPIC) {
                self.mux_details.retain(|d| d.mux != mux);
                continue;
            }
            match topic.as_str() {
                "adapters" => self.adapters.unsubscribe_list(),
                "cas" => {
                    self.topics.cas = false;
                    self.cas_last = None;
                }
                "link" => {
                    self.topics.link = false;
                    self.link_last = None;
                }
                "cluster" => {
                    self.topics.cluster = false;
                    self.cluster_last = None;
                }
                "align" => {
                    self.topics.align = false;
                    self.align_last = None;
                }
                "provisioning" => self.topics.provisioning = false,
                "nodes" => {
                    self.topics.nodes = false;
                    self.nodes_last = None;
                }
                "streams" => self.topics.streams = false,
                "multiplexes" => self.topics.multiplexes = false,
                "system" => self.topics.system = false,
                "sessions" => self.topics.sessions = false,
                "history" => self.topics.history = false,
                "logs" => {
                    self.topics.logs = false;
                    self.pending_logs.clear();
                    self.dropped_logs = 0;
                }
                other => self.error("unknown_topic", format!("unknown topic '{other}'")),
            }
        }
    }

    fn on_text(&mut self, text: &str) {
        match serde_json::from_str::<ClientMessage>(text) {
            Ok(ClientMessage::Subscribe { topics }) => self.subscribe(&topics),
            Ok(ClientMessage::Unsubscribe { topics }) => self.unsubscribe(&topics),
            Ok(ClientMessage::Ping) => {
                self.send(&ServerMessage::Pong);
            }
            Err(e) => self.error("bad_message", format!("invalid message: {e}")),
        }
    }

    fn on_frame(&mut self, frame: &HubFrame) {
        if self.topics.streams && frame.seq > self.streams_seq {
            if self.streams_resync {
                // The snapshot covers this frame.
                self.send_snapshot();
            } else if self.send_text(frame.streams.clone()) {
                self.streams_seq = frame.seq;
            } else {
                // A delta was lost: the next frame carries a full snapshot instead.
                self.streams_resync = true;
            }
        }
        if self.topics.multiplexes && frame.seq > self.muxes_seq {
            if self.muxes_resync {
                self.send_mux_snapshot();
            } else if self.send_text(frame.muxes.clone()) {
                self.muxes_seq = frame.seq;
            } else {
                // A delta was lost: the next frame carries a full snapshot instead.
                self.muxes_resync = true;
            }
        }
        if self.topics.sessions && frame.seq > self.sessions_seq {
            if self.sessions_resync {
                self.send_sessions_snapshot();
            } else if let Some(update) = &frame.sessions
                && !self.send_text(update.clone())
            {
                // A delta was lost: the next frame carries a full snapshot instead.
                self.sessions_resync = true;
            }
        }
        if self.topics.history
            && let Some(history) = &frame.history
        {
            // One message a minute; losing one leaves a gap the next `GET /history` fills.
            self.send_text(history.clone());
        }
        if self.topics.system {
            // Latest wins: a dropped sample is replaced by the next one.
            self.send_text(frame.system.clone());
        }
        let mut i = 0;
        while i < self.details.len() {
            if self.send_detail(i) {
                self.sync_psi(i);
                self.sync_tr101290(i);
                i += 1;
            } else {
                let gone = self.details.remove(i).stream;
                self.error("unknown_stream", format!("stream '{gone}' was removed"));
            }
        }
        let mut i = 0;
        while i < self.mux_details.len() {
            if self.send_mux_detail(i) {
                self.sync_mux_psi(i);
                i += 1;
            } else {
                let gone = self.mux_details.remove(i).mux;
                self.error(
                    "unknown_multiplex",
                    format!("multiplex '{gone}' was removed"),
                );
            }
        }
    }

    fn on_log(&mut self, line: Arc<LogLine>) {
        if !self.topics.logs || line.id <= self.log_floor {
            return;
        }
        if self.pending_logs.len() >= self.limits.max_pending_logs {
            self.dropped_logs += 1;
        } else {
            self.pending_logs.push(line);
        }
    }

    fn flush_logs(&mut self) {
        if self.pending_logs.is_empty() && self.dropped_logs == 0 {
            return;
        }
        let batch = LogBatch {
            lines: self.pending_logs.iter().map(|l| (**l).clone()).collect(),
            dropped: self.dropped_logs,
            backlog: false,
        };
        if self.send(&ServerMessage::Log(batch)) {
            self.pending_logs.clear();
            self.dropped_logs = 0;
        }
    }

    /// Sends a `stream.event` to a connection that watches the streams or the stream of the
    /// event. The event is told in the words of the operator: a part of a stream that is
    /// transcoded inline is the stream, with the part (AD-75).
    fn send_stream_event(&mut self, event: StreamEventInfo) {
        let Some(event) =
            crate::convert::scope_event(event, &crate::inline_facade::Facade::of(self.api))
        else {
            return;
        };
        if self.topics.streams || self.details.iter().any(|d| d.stream == event.stream) {
            self.send(&ServerMessage::StreamEvent(event));
        }
    }

    fn on_config_event(&mut self, event: &ConfigEvent) {
        let message = match event {
            ConfigEvent::Changed {
                revision,
                diff,
                source,
            } => ServerMessage::ConfigChanged(ConfigChanged {
                revision: revision.short().to_owned(),
                source: source.as_str().to_owned(),
                streams: diff.changed_streams().map(|s| s.id.clone()).collect(),
                multiplexes: diff.changed_multiplexes().map(|m| m.id.clone()).collect(),
            }),
            ConfigEvent::Invalid { revision, problems } => {
                ServerMessage::ConfigInvalid(ConfigInvalid {
                    revision: revision.as_ref().map(|r| r.short().to_owned()),
                    problems: problems.iter().map(crate::convert::problem).collect(),
                })
            }
        };
        self.send(&message);
    }
}

/// The next picture event; `None` when events were missed (the receiver catches up with the
/// next call). Without a registry, or once it is gone, this never completes.
async fn next_preview(
    rx: &mut Option<broadcast::Receiver<gammity_output::PreviewEvent>>,
) -> Option<gammity_output::PreviewEvent> {
    let Some(receiver) = rx.as_mut() else {
        return std::future::pending().await;
    };
    match receiver.recv().await {
        Ok(event) => Some(event),
        Err(broadcast::error::RecvError::Lagged(_)) => None,
        Err(broadcast::error::RecvError::Closed) => {
            *rx = None;
            None
        }
    }
}

/// The next adapter event; `None` when events were missed. Without a hub, or once it is gone,
/// this never completes.
/// The next change of the provisioning registry (its revision); `None` once it is gone.
async fn next_provisioning(rx: &mut Option<tokio::sync::watch::Receiver<u64>>) -> Option<u64> {
    let Some(receiver) = rx.as_mut() else {
        return std::future::pending().await;
    };
    if receiver.changed().await.is_err() {
        *rx = None;
        return None;
    }
    Some(*receiver.borrow_and_update())
}

async fn next_cas_event(
    rx: &mut Option<broadcast::Receiver<Arc<crate::dto::StreamEventInfo>>>,
) -> Option<Arc<crate::dto::StreamEventInfo>> {
    let Some(receiver) = rx.as_mut() else {
        return std::future::pending().await;
    };
    match receiver.recv().await {
        Ok(event) => Some(event),
        Err(broadcast::error::RecvError::Lagged(_)) => None,
        Err(broadcast::error::RecvError::Closed) => {
            *rx = None;
            None
        }
    }
}

async fn next_adapter_event(
    rx: &mut Option<broadcast::Receiver<Arc<crate::dto::AdapterEventInfo>>>,
) -> Option<Arc<crate::dto::AdapterEventInfo>> {
    let Some(receiver) = rx.as_mut() else {
        return std::future::pending().await;
    };
    match receiver.recv().await {
        Ok(event) => Some(event),
        Err(broadcast::error::RecvError::Lagged(_)) => None,
        Err(broadcast::error::RecvError::Closed) => {
            *rx = None;
            None
        }
    }
}

/// The next scan update; `None` when updates were missed (the next one carries the whole
/// state anyway). Without a hub this never completes.
async fn next_scan_update(
    rx: &mut Option<broadcast::Receiver<Arc<gammity_dvb::ScanProgress>>>,
) -> Option<Arc<gammity_dvb::ScanProgress>> {
    let Some(receiver) = rx.as_mut() else {
        return std::future::pending().await;
    };
    match receiver.recv().await {
        Ok(update) => Some(update),
        Err(broadcast::error::RecvError::Lagged(_)) => None,
        Err(broadcast::error::RecvError::Closed) => {
            *rx = None;
            None
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Pushes queued messages into the socket until the queue is closed.
async fn writer<K>(
    mut sink: impl Sink<Message, Error = K> + Unpin,
    mut rx: mpsc::Receiver<Message>,
    write_timeout: Duration,
) -> WriterEnd {
    while let Some(message) = rx.recv().await {
        match tokio::time::timeout(write_timeout, sink.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return WriterEnd::Failed,
            Err(_) => return WriterEnd::Stalled,
        }
    }
    let _ = tokio::time::timeout(write_timeout, sink.close()).await;
    WriterEnd::Done
}

/// Serves one WebSocket connection of an administrator until it ends; see the module docs.
///
/// `socket` is any message stream and sink (an axum `WebSocket`, or a fake in tests).
pub async fn run_connection<S, E, K>(
    socket: S,
    api: &ApiState,
    limits: WsLimits,
    cancel: CancellationToken,
) -> CloseReason
where
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = K> + Send + Unpin + 'static,
    E: Send + 'static,
    K: Send + 'static,
{
    run_connection_as(socket, api, limits, cancel, UserRole::Admin).await
}

/// Like [`run_connection`], for a client with `role` (announced in `hello`).
pub async fn run_connection_as<S, E, K>(
    socket: S,
    api: &ApiState,
    limits: WsLimits,
    cancel: CancellationToken,
    role: UserRole,
) -> CloseReason
where
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = K> + Send + Unpin + 'static,
    E: Send + 'static,
    K: Send + 'static,
{
    let (sink, mut incoming) = socket.split();
    let (out, out_rx) = mpsc::channel(limits.queue_len.max(1));
    let mut writer = tokio::spawn(writer(sink, out_rx, limits.write_timeout));
    let mut writer_done = false;

    let mut frames = api.hub().subscribe();
    let mut logs = api.logs().subscribe();
    let mut config_events = api.config().subscribe();
    let mut stream_events = api.runtime().events().subscribe();
    let mut previews = api
        .previews()
        .map(gammity_output::PreviewRegistry::subscribe);
    let mut adapter_events = api.adapters().map(crate::AdapterHub::subscribe);
    let mut cas_events = api.cas().map(crate::CasHub::subscribe);
    let mut scte35_events = Some(api.scte35().subscribe());
    let mut scan_updates = api.adapters().map(crate::AdapterHub::subscribe_scans);
    let mut provisioning_events = Some(api.provisioning().subscribe());
    let mut adapter_tick = tokio::time::interval(Duration::from_secs(1));
    adapter_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut flush = tokio::time::interval(limits.log_flush);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut check = tokio::time::interval((limits.stall_limit / 4).max(Duration::from_millis(10)));
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut conn = Conn {
        api,
        role,
        out,
        limits,
        topics: Topics::default(),
        streams_seq: 0,
        streams_resync: false,
        muxes_seq: 0,
        muxes_resync: false,
        sessions_seq: 0,
        sessions_resync: false,
        log_floor: 0,
        pending_logs: Vec::new(),
        dropped_logs: 0,
        full_since: None,
        details: Vec::new(),
        adapters: crate::adapters::WsAdapters::default(),
        mux_details: Vec::new(),
        cas_last: None,
        link_last: None,
        cluster_last: None,
        align_last: None,
        nodes_last: None,
    };
    conn.hello();

    let reason = loop {
        tokio::select! {
            () = cancel.cancelled() => break CloseReason::Shutdown,
            ended = &mut writer => {
                writer_done = true;
                break match ended {
                    Ok(WriterEnd::Stalled) => CloseReason::SlowClient,
                    Ok(WriterEnd::Done) => CloseReason::ClientClosed,
                    Ok(WriterEnd::Failed) | Err(_) => CloseReason::WriteFailed,
                };
            }
            message = incoming.next() => match message {
                None | Some(Err(_) | Ok(Message::Close(_))) => break CloseReason::ClientClosed,
                Some(Ok(Message::Text(text))) => conn.on_text(text.as_str()),
                Some(Ok(_)) => {}
            },
            frame = frames.recv() => match frame {
                Ok(frame) => conn.on_frame(&frame),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    conn.streams_resync = true;
                    conn.muxes_resync = true;
                    conn.sessions_resync = true;
                }
                Err(broadcast::error::RecvError::Closed) => {}
            },
            line = logs.recv() => match line {
                Ok(line) => conn.on_log(line),
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    if conn.topics.logs {
                        conn.dropped_logs += n;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {}
            },
            _ = flush.tick() => conn.flush_logs(),
            event = config_events.recv() => {
                if let Ok(event) = event {
                    conn.on_config_event(&event);
                }
            }
            event = stream_events.recv() => {
                if let Ok(event) = event {
                    conn.send_stream_event(crate::convert::stream_event(&event));
                }
            }
            event = next_preview(&mut previews) => {
                if let Some(event) = event
                    && conn.topics.streams
                {
                    // Latest wins: a lost message is made up for by the next row update.
                    conn.send(&ServerMessage::StreamPreview(StreamPreview {
                        stream: event.stream.to_string(),
                        etag: event.etag,
                        time_ms: event.time_ms,
                    }));
                }
            }
            event = next_adapter_event(&mut adapter_events) => {
                if let Some(event) = event
                    && conn.adapters.wants(&event.adapter)
                {
                    conn.send(&ServerMessage::AdapterEvent((*event).clone()));
                }
            }
            event = next_cas_event(&mut scte35_events) => {
                if let Some(event) = event {
                    conn.send_stream_event((*event).clone());
                }
            }
            event = next_cas_event(&mut cas_events) => {
                if let Some(event) = event {
                    conn.send_stream_event((*event).clone());
                }
            }
            update = next_scan_update(&mut scan_updates) => {
                if let Some(update) = update
                    && conn.adapters.wants_detail(&update.adapter)
                {
                    conn.send(&ServerMessage::AdapterScan(Box::new(
                        crate::adapters::scan_info(&update),
                    )));
                }
            }
            revision = next_provisioning(&mut provisioning_events) => {
                if let Some(revision) = revision
                    && conn.topics.provisioning
                {
                    conn.send(&ServerMessage::ProvisioningChanged(ProvisioningChanged {
                        revision,
                    }));
                }
            }
            _ = adapter_tick.tick() => {
                conn.adapters_tick();
                conn.cas_tick();
                conn.link_tick();
                conn.cluster_tick();
                conn.align_tick();
                conn.nodes_tick();
            }
            _ = check.tick() => {}
        }
        if conn.stalled() {
            break CloseReason::SlowClient;
        }
    };

    if !writer_done {
        match reason {
            CloseReason::SlowClient | CloseReason::WriteFailed => writer.abort(),
            _ => {
                // Let the writer flush a close frame, but never wait long for it.
                let _ = conn.out.try_send(Message::Close(None));
                drop(conn);
                if tokio::time::timeout(Duration::from_millis(500), &mut writer)
                    .await
                    .is_err()
                {
                    writer.abort();
                }
            }
        }
    }
    reason
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overview(peers: u32) -> LinkOverview {
        LinkOverview {
            publishing: peers > 0,
            id: Some("origin".to_owned()),
            default_id: "origin".to_owned(),
            advertise: None,
            default_advertise: None,
            srt_mode: "auto".to_owned(),
            instance: None,
            protocol: 1,
            srt: None,
            peers: (0..peers)
                .map(|n| crate::dto::LinkPeerView {
                    id: format!("peer{n}"),
                    enabled: true,
                    usable: true,
                    streams: "linked".to_owned(),
                    share: vec!["ts".to_owned()],
                    allow: Vec::new(),
                    max_streams: 1000,
                    sessions: 0,
                    bytes_out: 0,
                    rotating: false,
                })
                .collect(),
            sessions: Vec::new(),
            refusals: Vec::new(),
            upstreams: Vec::new(),
            inputs: Vec::new(),
            mirrors: Vec::new(),
            derived_warnings: Vec::new(),
        }
    }

    #[test]
    fn the_link_topic_sends_only_what_changed_and_the_latest_state() {
        let mut last = Some(overview(1));
        // Nothing changed: nothing is sent.
        assert_eq!(link_change(&mut last, overview(1)), None);
        // A change is sent once; the same state again is not.
        let two = overview(2);
        assert_eq!(link_change(&mut last, two.clone()), Some(two.clone()));
        assert_eq!(link_change(&mut last, two), None);
        // Several changes between ticks collapse into the newest state (last wins).
        assert_eq!(link_change(&mut last, overview(3)), Some(overview(3)));
        assert_eq!(link_change(&mut last, overview(0)), Some(overview(0)));
        // Before a snapshot (after an unsubscribe) the first state is always sent.
        let mut none = None;
        assert_eq!(link_change(&mut none, overview(0)), Some(overview(0)));
    }

    #[test]
    fn the_cluster_topic_sends_only_what_changed_and_the_latest_state() {
        let state = |term: u64| {
            let mut live = crate::routes::cluster::empty_live();
            live.jobs.term = term;
            live
        };
        let mut last = Some(state(1));
        assert_eq!(cluster_change(&mut last, state(1)), None);
        assert_eq!(cluster_change(&mut last, state(2)), Some(state(2)));
        assert_eq!(cluster_change(&mut last, state(2)), None);
        // Several changes between ticks collapse into the newest state (last wins).
        assert_eq!(cluster_change(&mut last, state(3)), Some(state(3)));
        assert_eq!(cluster_change(&mut last, state(4)), Some(state(4)));
        // After an unsubscribe the first state is always sent.
        let mut none = None;
        assert_eq!(cluster_change(&mut none, state(0)), Some(state(0)));
    }

    #[test]
    fn the_cluster_messages_are_named_like_the_other_topics() {
        let live = crate::routes::cluster::empty_live();
        let snapshot = serde_json::to_value(ServerMessage::ClusterSnapshot(Box::new(live.clone())))
            .expect("serialises");
        assert_eq!(snapshot["type"], "cluster.snapshot");
        assert_eq!(snapshot["overview"]["enabled"], false);
        assert_eq!(snapshot["jobs"]["enabled"], false);
        assert_eq!(snapshot["dvr"]["enabled"], false);
        let update =
            serde_json::to_value(ServerMessage::ClusterUpdate(Box::new(live))).expect("serialises");
        assert_eq!(update["type"], "cluster.update");
    }

    fn nodes(legacy_peers: u32) -> NodesOverview {
        NodesOverview {
            this: crate::dto::NodesSelf {
                id: None,
                cluster: false,
                link_id: None,
            },
            legacy: crate::dto::NodesLegacy {
                peers: legacy_peers,
                ..crate::dto::NodesLegacy::default()
            },
            nodes: Vec::new(),
        }
    }

    #[test]
    fn the_nodes_topic_sends_only_what_changed_and_the_latest_state() {
        let mut last = Some(nodes(1));
        assert_eq!(nodes_change(&mut last, nodes(1)), None);
        assert_eq!(nodes_change(&mut last, nodes(2)), Some(nodes(2)));
        assert_eq!(nodes_change(&mut last, nodes(2)), None);
        // Several changes between ticks collapse into the newest state (last wins).
        assert_eq!(nodes_change(&mut last, nodes(3)), Some(nodes(3)));
        assert_eq!(nodes_change(&mut last, nodes(4)), Some(nodes(4)));
        // After an unsubscribe the first state is always sent.
        let mut none = None;
        assert_eq!(nodes_change(&mut none, nodes(0)), Some(nodes(0)));
    }

    #[test]
    fn the_nodes_messages_are_named_like_the_other_topics() {
        let snapshot = serde_json::to_value(ServerMessage::NodesSnapshot(Box::new(nodes(1))))
            .expect("serialises");
        assert_eq!(snapshot["type"], "nodes.snapshot");
        assert_eq!(snapshot["legacy"]["peers"], 1);
        assert_eq!(snapshot["self"]["cluster"], false);
        let update = serde_json::to_value(ServerMessage::NodesUpdate(Box::new(nodes(0))))
            .expect("serialises");
        assert_eq!(update["type"], "nodes.update");
    }

    #[test]
    fn the_align_topic_sends_the_first_view_and_then_only_changes() {
        let view = |controller: &str| ClusterAlign {
            node: Some("n0".to_owned()),
            controller: Some(controller.to_owned()),
            decider: false,
            streams: Vec::new(),
            sets: Vec::new(),
        };
        let mut last = Some(view("n0"));
        assert_eq!(align_change(&mut last, view("n0")), None);
        assert_eq!(align_change(&mut last, view("n1")), Some(view("n1")));
        assert_eq!(align_change(&mut last, view("n1")), None);
        // After an unsubscribe the first view is always sent.
        let mut none = None;
        assert_eq!(align_change(&mut none, view("n1")), Some(view("n1")));
        let snapshot = serde_json::to_value(ServerMessage::AlignSnapshot(Box::new(view("n0"))))
            .expect("serialises");
        assert_eq!(snapshot["type"], "align.snapshot");
        assert_eq!(snapshot["controller"], "n0");
        assert_eq!(snapshot["streams"], serde_json::json!([]));
        let update = serde_json::to_value(ServerMessage::AlignUpdate(Box::new(view("n0"))))
            .expect("serialises");
        assert_eq!(update["type"], "align.update");
    }

    #[test]
    fn the_link_messages_are_named_like_the_other_topics() {
        let snapshot = serde_json::to_value(ServerMessage::LinkSnapshot(Box::new(overview(1))))
            .expect("serialises");
        assert_eq!(snapshot["type"], "link.snapshot");
        assert_eq!(snapshot["peers"][0]["id"], "peer0");
        let update = serde_json::to_value(ServerMessage::LinkUpdate(Box::new(overview(0))))
            .expect("serialises");
        assert_eq!(update["type"], "link.update");
    }
}
