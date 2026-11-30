//! Types of the gammity link (AD-72, task 15L.2): what `GET /link` shows of the publisher (its
//! peers, their running pulls and the refusal counters). Keys never appear here; peer
//! addresses only as the operator sees them in the session list.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Answer of `GET /link`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkOverview {
    /// Whether this server offers streams over the link (`link.peers` has entries).
    pub publishing: bool,
    /// The link id peers sign their requests to (`link.id`, else `cluster.id`, else the
    /// instance id); `None` while nothing is published and no id is configured.
    pub id: Option<String>,
    /// The instance id of this server (`cluster.id` or `<data_dir>/link/instance.json`);
    /// `None` until the publisher first needed it.
    pub instance: Option<String>,
    /// Version of the link protocol.
    pub protocol: u32,
    /// The configured peers (without their keys).
    pub peers: Vec<LinkPeerView>,
    /// The running pulls of every peer.
    pub sessions: Vec<LinkSessionView>,
    /// Refused requests since the start, per reason.
    pub refusals: Vec<LinkRefusalCount>,
}

/// One peer as `GET /link` shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LinkPeerView {
    /// Peer id.
    pub id: String,
    /// Whether the peer may connect.
    pub enabled: bool,
    /// Whether its keys could be resolved (an `${env:NAME}` that is unset or too short makes
    /// the peer unusable; the reason is in the log).
    pub usable: bool,
    /// Which streams it may see: `linked`, `all` or `selector`.
    pub streams: String,
    /// What it may read of a granted stream.
    pub share: Vec<String>,
    /// Addresses it may connect from (empty: any).
    pub allow: Vec<String>,
    /// Most concurrent TS pulls.
    pub max_streams: u32,
    /// Its running pulls.
    pub sessions: u32,
    /// Bytes sent to it since the start.
    pub bytes_out: u64,
}

/// One running pull of a peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkSessionView {
    /// Session id (for `DELETE /link/sessions/{id}`; not a viewer session id).
    pub id: u64,
    /// Peer id.
    pub peer: String,
    /// Stream id.
    pub stream: String,
    /// `http` (HTTP-TS) or `srt`.
    pub transport: String,
    /// The peer's address (after `http.trusted_proxies`).
    pub address: Option<String>,
    /// Bytes sent.
    pub bytes: u64,
    /// When the pull started, Unix milliseconds.
    pub since_ms: u64,
}

/// Refused requests of one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkRefusalCount {
    /// `unknown_peer`, `bad_signature`, `address`, `stale`, `replay`, `malformed`, `busy`,
    /// `rate_limited` or `max_streams`.
    pub reason: String,
    /// Refusals since the start.
    pub count: u64,
}
