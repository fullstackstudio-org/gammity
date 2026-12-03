//! RIST transport layer of gammity, shared by the RIST input and the RIST output.
//!
//! The protocol is librist (VideoLAN, built statically from vendored sources by
//! `gammity-rist-sys`, see `docs/decisions/rist.md`). This crate hides it behind a small API,
//! so the input and output drivers know nothing about librist:
//!
//! - [`RistOptions`]: profile, peers, recovery buffer, PSK encryption, bandwidth ceiling.
//! - [`RistReceiver`]: [`RistReceiver::recv_batch`] (cancel-safe) hands out the payloads that
//!   librist released, in order, as one buffer.
//! - [`RistSender`]: [`RistSender::send`] never waits (librist queues and paces internally).
//! - Both: [`RistReceiver::stats`] / [`RistSender::stats`] (cumulative counters plus RTT,
//!   bitrate and the number of connected peers), and `close` to stop librist off the async
//!   threads.
//!
//! # Profiles and peers
//!
//! - **Simple** (VSF TR-06-1): RTP over UDP with RTCP NACKs on the next port. Ports must be
//!   even; no encryption.
//! - **Main** (TR-06-2, default): a GRE tunnel over one UDP port, optional PSK encryption
//!   (AES-128/256 with a passphrase), keep-alives, several peers.
//! - **Advanced** (TR-06-3): as main, with the advanced framing (32-bit sequence numbers).
//!
//! A context has one or more [`Peer`]s. A peer is either a *listener* (binds the address and
//! waits; the remote side connects) or a *caller* (connects to the remote address). With
//! several peers a receiver merges what arrives on all of them (bonding and redundant paths);
//! a sender sends every packet to each peer with weight 0 (redundancy) and spreads the
//! packets over the peers with a weight above 0 in that ratio (bonding).
//!
//! # Behaviour worth knowing
//!
//! - All work happens on librist's own threads. A receiver wakes its task through a pipe
//!   librist writes to when it released data (`rist_receiver_data_notify_fd_set`), so no
//!   thread of ours blocks.
//! - Statistics come once a second from librist's statistics callback (its JSON), and are
//!   accumulated here: librist reports per interval.
//! - librist has no handshake to refuse a peer at the protocol level: a wrong passphrase
//!   shows as packets that cannot be decrypted (logged by librist), not as a rejected
//!   connection.
//! - SRP authentication (main and advanced profile): a caller presents [`SrpUser`] credentials
//!   ([`RistOptions::srp_user`]), a listener checks them against [`RistOptions::srp_users`]
//!   (or the one user of `srp_user`). librist verifies the password (SRP-6a) before the peer
//!   counts as connected; a wrong password or an unknown user delivers nothing.
//! - Publish access: with [`RistOptions::admission`] a receiver hands out no data of a peer
//!   until the caller admitted it ([`RistReceiver::take_events`], [`PeerAccess`]). librist
//!   cannot refuse a peer after the handshake, so a refused peer stays connected at the
//!   protocol level but its data is dropped.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use bytes::{Bytes, BytesMut};

#[allow(unsafe_code)] // The FFI layer: every unsafe block carries a SAFETY comment.
mod ctx;

mod config;
pub use config::options_from_link;

#[allow(unsafe_code)] // The SRP verifier lookup called by librist: SAFETY comment per block.
mod srp;
pub use srp::SrpUser;

/// Largest payload of one RIST data packet that gammity sends: 7 TS packets, as with UDP
/// and SRT.
pub const MAX_PAYLOAD: usize = 1316;
/// Most peers one context may have.
pub const MAX_PEERS: usize = 8;
/// Default recovery buffer (librist's default).
pub const DEFAULT_BUFFER_MS: u32 = 1000;
/// Smallest and largest recovery buffer accepted.
pub const BUFFER_RANGE_MS: (u32, u32) = (50, 30_000);
/// Longest passphrase librist keeps (`RIST_MAX_STRING_SHORT - 1`).
pub const MAX_SECRET_LEN: usize = 127;
/// Most SRP users a listener accepts.
pub const MAX_SRP_USERS: usize = 64;
/// Default ceiling of payload plus retransmissions per peer (librist's default, 100 Mbit/s).
pub const DEFAULT_BANDWIDTH_KBPS: u32 = 100_000;
/// How often librist reports statistics.
const STATS_INTERVAL_MS: i32 = 1000;
/// A peer that has not reported for this long no longer counts for RTT and bitrate.
const PEER_STALE: std::time::Duration = std::time::Duration::from_secs(3);

/// Errors of the RIST transport.
#[derive(Debug, thiserror::Error)]
pub enum RistError {
    /// The options are not usable.
    #[error("invalid RIST option: {0}")]
    Invalid(String),
    /// librist refused a call (create, peer, start).
    #[error("RIST: {0}")]
    Library(String),
    /// Pipe or other I/O failure.
    #[error("RIST i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// The RIST profile of a context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Profile {
    /// TR-06-1: RTP over UDP, RTCP on the next port.
    Simple,
    /// TR-06-2: GRE tunnel, PSK encryption, several peers.
    #[default]
    Main,
    /// TR-06-3: main with the advanced framing.
    Advanced,
}

impl Profile {
    /// The lowercase name used in configs and logs.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Main => "main",
            Self::Advanced => "advanced",
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One peer of a context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// Listener (bind `host:port` and wait) or caller (connect to `host:port`).
    pub listen: bool,
    /// Remote host (caller) or local address to bind (listener: an IP address, a multicast
    /// group, or `None` for all IPv4 addresses).
    pub host: Option<String>,
    /// Remote port (caller) or local port (listener).
    pub port: u16,
    /// Network interface (name or index) for a caller's socket or a multicast group.
    pub interface: Option<String>,
    /// Sender only: 0 sends every packet to this peer (redundancy); above 0 spreads the
    /// packets over the weighted peers (bonding).
    pub weight: u32,
}

impl Peer {
    /// `rist://` address of the peer without options, for logs and status.
    #[must_use]
    pub fn address(&self) -> String {
        let host = match self.host.as_deref().map(str::trim) {
            Some(h) if !h.is_empty() => h.trim_start_matches('[').trim_end_matches(']'),
            _ => "0.0.0.0",
        };
        let host = match host.parse::<IpAddr>() {
            Ok(IpAddr::V6(v6)) => format!("[{v6}]"),
            _ => host.to_owned(),
        };
        format!(
            "rist://{}{host}:{}",
            if self.listen { "@" } else { "" },
            self.port
        )
    }
}

/// Settings of a RIST context.
#[derive(Clone, PartialEq, Eq)]
pub struct RistOptions {
    /// Protocol profile.
    pub profile: Profile,
    /// The peers (at least one).
    pub peers: Vec<Peer>,
    /// Recovery buffer in milliseconds: how long the receiver waits for retransmissions and
    /// the sender keeps packets for them. Both sides should use the same value.
    pub buffer_ms: u32,
    /// PSK passphrase (main and advanced profile); `None` = no encryption.
    pub secret: Option<String>,
    /// AES key length with `secret`: 128 or 256.
    pub aes_bits: u16,
    /// Ceiling of payload plus retransmissions per peer in kbit/s; `None` = librist's default
    /// (100 Mbit/s).
    pub bandwidth_kbps: Option<u32>,
    /// Name this side reports in its RTCP packets (CNAME).
    pub cname: Option<String>,
    /// SRP credentials: what caller peers present, and the single user listener peers accept
    /// when `srp_users` is empty. Main and advanced profile only.
    pub srp_user: Option<SrpUser>,
    /// The users listener peers accept with SRP (several accounts). Main and advanced
    /// profile only.
    pub srp_users: Vec<SrpUser>,
    /// Use the SRP wire format of librist before 0.2.16 (`srp-compat=1`), to talk to old
    /// tools, which have no option for it and always use it.
    pub srp_compat: bool,
    /// Receiver: hold back the data of every peer until it is admitted
    /// ([`PeerAccess::admit`]); see [`RistReceiver::take_events`].
    pub admission: bool,
    /// Label in log lines (the input or output this context belongs to).
    pub label: String,
}

impl fmt::Debug for RistOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RistOptions")
            .field("profile", &self.profile)
            .field("peers", &self.peers)
            .field("buffer_ms", &self.buffer_ms)
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .field("aes_bits", &self.aes_bits)
            .field("bandwidth_kbps", &self.bandwidth_kbps)
            .field("cname", &self.cname)
            .field("srp_user", &self.srp_user)
            .field("srp_users", &self.srp_users)
            .field("srp_compat", &self.srp_compat)
            .field("admission", &self.admission)
            .field("label", &self.label)
            .finish()
    }
}

impl Default for RistOptions {
    fn default() -> Self {
        Self {
            profile: Profile::Main,
            peers: Vec::new(),
            buffer_ms: DEFAULT_BUFFER_MS,
            secret: None,
            aes_bits: 128,
            bandwidth_kbps: None,
            cname: None,
            srp_user: None,
            srp_users: Vec::new(),
            srp_compat: false,
            admission: false,
            label: String::new(),
        }
    }
}

impl RistOptions {
    /// Checks the options; the same rules as the config validation.
    pub fn validate(&self) -> Result<(), RistError> {
        let invalid = |m: String| Err(RistError::Invalid(m));
        if self.peers.is_empty() {
            return invalid("at least one peer is needed".into());
        }
        if self.peers.len() > MAX_PEERS {
            return invalid(format!("at most {MAX_PEERS} peers"));
        }
        let (lo, hi) = BUFFER_RANGE_MS;
        if !(lo..=hi).contains(&self.buffer_ms) {
            return invalid(format!("buffer must be {lo} to {hi} ms"));
        }
        for peer in &self.peers {
            if peer.port == 0 {
                return invalid("a peer needs a port".into());
            }
            if self.profile == Profile::Simple && peer.port % 2 != 0 {
                return invalid(format!(
                    "the simple profile needs an even port (RTCP uses the next one), not {}",
                    peer.port
                ));
            }
            match peer.host.as_deref().map(str::trim) {
                None | Some("") if !peer.listen => {
                    return invalid("a caller peer needs a host".into());
                }
                Some(h) if !url_safe(h) => {
                    return invalid(format!("host `{h}` contains characters RIST cannot carry"));
                }
                _ => {}
            }
            if let Some(i) = &peer.interface
                && (i.is_empty() || !url_safe(i))
            {
                return invalid(format!("interface `{i}` is not valid"));
            }
        }
        if let Some(secret) = &self.secret {
            if self.profile == Profile::Simple {
                return invalid(
                    "the simple profile has no encryption; use main or advanced for a passphrase"
                        .into(),
                );
            }
            if secret.is_empty() || secret.len() > MAX_SECRET_LEN {
                return invalid(format!(
                    "the passphrase must be 1 to {MAX_SECRET_LEN} bytes long"
                ));
            }
            // librist splits the options on `&` and keeps everything else as it is.
            if secret.chars().any(|c| c == '&' || c.is_control()) {
                return invalid("the passphrase must not contain `&` or control characters".into());
            }
            if !matches!(self.aes_bits, 128 | 256) {
                return invalid("the AES key length must be 128 or 256".into());
            }
        }
        if self.srp_user.is_some() || !self.srp_users.is_empty() {
            if self.profile == Profile::Simple {
                return invalid(
                    "the simple profile has no authentication; use main or advanced for SRP".into(),
                );
            }
            if self.srp_users.len() > MAX_SRP_USERS {
                return invalid(format!("at most {MAX_SRP_USERS} SRP users"));
            }
            for user in self.srp_user.iter().chain(&self.srp_users) {
                user.validate()?;
            }
            let mut names: Vec<&str> = self.srp_users.iter().map(|u| u.username.as_str()).collect();
            names.sort_unstable();
            if names.windows(2).any(|w| w[0] == w[1]) {
                return invalid("two SRP users have the same username".into());
            }
            if !self.srp_users.is_empty() && !self.peers.iter().any(|p| p.listen) {
                return invalid("SRP `users` need a listening path".into());
            }
        }
        if let Some(cname) = &self.cname
            && (cname.len() > MAX_SECRET_LEN || !url_safe(cname))
        {
            return invalid(
                "the cname must be at most 127 characters without `&` or spaces".into(),
            );
        }
        if self.bandwidth_kbps == Some(0) {
            return invalid("bandwidth must be above 0".into());
        }
        Ok(())
    }

    /// The librist URL of `peer` (with the secret: never log it).
    fn peer_url(&self, peer: &Peer, sender: bool) -> String {
        let mut url = peer.address();
        let mut params: Vec<String> = vec![format!("buffer={}", self.buffer_ms)];
        if let Some(secret) = &self.secret {
            params.push(format!("secret={secret}"));
            params.push(format!("aes-type={}", self.aes_bits));
        }
        if self.srp_compat && (self.srp_user.is_some() || !self.srp_users.is_empty()) {
            params.push("srp-compat=1".to_owned());
        }
        if let Some(bw) = self.bandwidth_kbps {
            params.push(format!("bandwidth={bw}"));
        }
        if let Some(cname) = &self.cname {
            params.push(format!("cname={cname}"));
        }
        if let Some(iface) = &peer.interface {
            params.push(format!("miface={iface}"));
        }
        if sender && self.peers.len() > 1 {
            params.push(format!("weight={}", peer.weight));
        }
        url.push('?');
        url.push_str(&params.join("&"));
        url
    }
}

/// librist splits URL options on `&` and does not decode escapes; spaces and control
/// characters have no place in these values either.
fn url_safe(s: &str) -> bool {
    !s.chars()
        .any(|c| c == '&' || c == '?' || c.is_whitespace() || c.is_control())
}

/// Cumulative figures of one context, since it was started.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RistStats {
    /// Peers connected right now.
    pub peers: u32,
    /// Round-trip time in microseconds (average over the peers that reported recently; 0 =
    /// unknown).
    pub rtt_us: u64,
    /// Bitrate in bit/s: what arrives (receiver) or what is sent to all peers, retransmissions
    /// included (sender).
    pub bitrate_bps: u64,
    /// Data packets received (receiver, per flow) or sent (sender, over all peers).
    pub packets: u64,
    /// Receiver: packets detected missing (each later recovered or lost).
    pub missing: u64,
    /// Receiver: missing packets recovered by a retransmission.
    pub recovered: u64,
    /// Receiver: packets lost for good (not recovered within the buffer).
    pub lost: u64,
    /// Sender: packets retransmitted. Receiver: retransmission requests sent.
    pub retransmitted: u64,
    /// Receiver: duplicate packets (redundant paths) that were dropped.
    pub duplicates: u64,
    /// Receiver: average time packets spent in the recovery buffer, in milliseconds.
    pub buffer_ms: u64,
    /// Link quality of the last interval in percent (100 = nothing missing / retransmitted).
    pub quality: f64,
    /// Receiver: payloads librist marked as following a discontinuity (lost packets).
    pub discontinuities: u64,
    /// Receiver: times the output queue overflowed (the reader was too slow).
    pub overflows: u64,
}

/// Per-peer figures of the last report.
#[derive(Debug, Clone, Copy)]
struct PeerFigures {
    rtt_ms: f64,
    bitrate_bps: f64,
    at: Instant,
}

/// What a [`PeerEvent`] and [`PeerAccess`] call a peer: the librist peer (main and advanced
/// profile) or, for the simple profile, whose RTP and RTCP legs are separate librist peers,
/// the sender's IP address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerId(PeerKey);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PeerKey {
    Peer(usize),
    Ip(IpAddr),
}

/// Something that happened to a sender (receiver with [`RistOptions::admission`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerEvent {
    /// A sender connected (and, with SRP, authenticated). Its data is held back until
    /// [`PeerAccess::admit`]; [`PeerAccess::deny`] keeps it held back for good.
    Connected {
        /// The peer.
        id: PeerId,
        /// Where it sends from (`None` when librist did not tell).
        address: Option<SocketAddr>,
        /// The SRP user name it authenticated with, if SRP is used.
        username: Option<String>,
    },
    /// The peer went away (timed out or removed); decisions about it are void.
    Gone {
        /// The peer.
        id: PeerId,
    },
}

/// The events of a receiver's peers ([`RistReceiver::take_events`]).
#[derive(Debug)]
pub struct PeerEvents(tokio::sync::mpsc::UnboundedReceiver<PeerEvent>);

impl PeerEvents {
    /// The next event; `None` once the receiver is closed. Cancel-safe.
    pub async fn next(&mut self) -> Option<PeerEvent> {
        self.0.recv().await
    }
}

/// Admits or refuses the peers of a receiver. Cheap to clone; usable from any task.
#[derive(Debug, Clone)]
pub struct PeerAccess {
    shared: Arc<Shared>,
}

impl PeerAccess {
    /// Lets the data of `id` through.
    pub fn admit(&self, id: PeerId) {
        self.shared.set_admitted(id, true);
    }

    /// Keeps the data of `id` out (it was refused, or its access ended).
    pub fn deny(&self, id: PeerId) {
        self.shared.set_admitted(id, false);
    }
}

/// The receiver's bookkeeping for [`RistOptions::admission`].
struct Gate {
    /// The simple profile identifies a sender by its address.
    by_ip: bool,
    /// Where each librist peer sends from (from the connect callback).
    addrs: HashMap<usize, SocketAddr>,
    /// Peers whose [`PeerEvent::Connected`] was sent.
    announced: std::collections::HashSet<PeerId>,
    /// Peers the caller admitted.
    admitted: std::collections::HashSet<PeerId>,
    events: tokio::sync::mpsc::UnboundedSender<PeerEvent>,
}

impl Gate {
    fn id_of(&self, peer: usize) -> PeerId {
        match (self.by_ip, self.addrs.get(&peer)) {
            (true, Some(addr)) => PeerId(PeerKey::Ip(addr.ip())),
            _ => PeerId(PeerKey::Peer(peer)),
        }
    }
}

/// State the callbacks write and the API reads.
struct Shared {
    label: String,
    state: Mutex<State>,
    gate: Option<Mutex<Gate>>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct State {
    totals: RistStats,
    /// Connected peers, by their librist handle.
    connected: std::collections::HashSet<usize>,
    /// Latest RTT and bitrate per reporting peer id.
    figures: HashMap<u32, PeerFigures>,
    /// Receiver flow bitrate of the last report.
    flow_bitrate_bps: Option<f64>,
}

impl Shared {
    fn new(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            state: Mutex::default(),
            gate: None,
        }
    }

    /// A shared state that holds data back until peers are admitted, and the event stream.
    fn with_gate(
        label: &str,
        by_ip: bool,
    ) -> (Self, tokio::sync::mpsc::UnboundedReceiver<PeerEvent>) {
        let (events, rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Self {
            gate: Some(Mutex::new(Gate {
                by_ip,
                addrs: HashMap::new(),
                announced: std::collections::HashSet::new(),
                admitted: std::collections::HashSet::new(),
                events,
            })),
            ..Self::new(label)
        };
        (shared, rx)
    }

    fn gate(&self) -> Option<std::sync::MutexGuard<'_, Gate>> {
        self.gate
            .as_ref()
            .map(|g| g.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn set_admitted(&self, id: PeerId, admitted: bool) {
        if let Some(mut gate) = self.gate() {
            if admitted {
                gate.admitted.insert(id);
            } else {
                gate.admitted.remove(&id);
            }
        }
    }

    /// Whether the data of librist peer `peer` may pass (always, without a gate).
    fn passes(&self, peer: usize) -> bool {
        match self.gate() {
            None => true,
            Some(gate) => gate.admitted.contains(&gate.id_of(peer)),
        }
    }

    /// Connect callback: remembers where the peer sends from.
    fn peer_arrived(&self, peer: usize, addr: Option<SocketAddr>) {
        if let (Some(mut gate), Some(addr)) = (self.gate(), addr) {
            gate.addrs.insert(peer, addr);
        }
    }

    /// Disconnect callback: forgets the peer.
    fn peer_removed(&self, peer: usize) {
        if let Some(mut gate) = self.gate() {
            let id = gate.id_of(peer);
            gate.addrs.remove(&peer);
            // A simple-profile sender has two librist peers: it is gone with the last.
            let still = gate.by_ip && gate.addrs.values().any(|a| PeerKey::Ip(a.ip()) == id.0);
            if !still && (gate.announced.remove(&id) | gate.admitted.remove(&id)) {
                let _ = gate.events.send(PeerEvent::Gone { id });
            }
        }
    }

    /// Status callback of a sender that connected: announces it once.
    fn client_connected(&self, peer: usize, username: Option<String>) {
        if let Some(mut gate) = self.gate() {
            let id = gate.id_of(peer);
            if gate.announced.insert(id) {
                let address = gate.addrs.get(&peer).copied();
                let _ = gate.events.send(PeerEvent::Connected {
                    id,
                    address,
                    username,
                });
            }
        }
    }

    /// Status callback of a sender that went quiet: it has to be announced again when it
    /// returns.
    fn client_timed_out(&self, peer: usize) {
        if let Some(mut gate) = self.gate() {
            let id = gate.id_of(peer);
            if gate.announced.remove(&id) {
                gate.admitted.remove(&id);
                let _ = gate.events.send(PeerEvent::Gone { id });
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn snapshot(&self) -> RistStats {
        let mut s = self.lock();
        let now = Instant::now();
        s.figures
            .retain(|_, f| now.duration_since(f.at) < PEER_STALE);
        let mut out = s.totals;
        out.peers = u32::try_from(s.connected.len()).unwrap_or(u32::MAX);
        let n = s.figures.len();
        if n > 0 {
            let rtt_ms = s.figures.values().map(|f| f.rtt_ms).sum::<f64>() / n as f64;
            out.rtt_us = (rtt_ms * 1000.0).max(0.0) as u64;
        }
        out.bitrate_bps = match s.flow_bitrate_bps {
            Some(b) => b.max(0.0) as u64,
            None => s
                .figures
                .values()
                .map(|f| f.bitrate_bps)
                .sum::<f64>()
                .max(0.0) as u64,
        };
        if out.peers == 0 {
            out.rtt_us = 0;
            out.bitrate_bps = 0;
        }
        out
    }

    fn peer_connected(&self, handle: usize, connected: bool) {
        let mut s = self.lock();
        if connected {
            s.connected.insert(handle);
        } else {
            s.connected.remove(&handle);
        }
    }

    /// Folds one statistics report (librist's JSON) into the totals.
    fn apply_report(&self, json: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
            return;
        };
        let now = Instant::now();
        let num = |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_f64);
        let count = |v: &serde_json::Value, k: &str| num(v, k).map_or(0, |n| n.max(0.0) as u64);
        let mut s = self.lock();
        if let Some(flow) = v.pointer("/receiver-stats/flowinstant") {
            let Some(st) = flow.get("stats") else { return };
            s.totals.packets += count(st, "received");
            s.totals.missing += count(st, "missing");
            s.totals.recovered += count(st, "recovered_total");
            s.totals.lost += count(st, "lost");
            s.totals.retransmitted += count(st, "retries");
            s.totals.duplicates += count(st, "duplicates");
            s.totals.buffer_ms = count(st, "avg_buffer_time");
            if let Some(q) = num(st, "quality") {
                s.totals.quality = q;
            }
            s.flow_bitrate_bps = num(st, "bitrate");
            for peer in flow
                .get("peers")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
            {
                let id = num(peer, "id").unwrap_or(0.0) as u32;
                let dead = num(peer, "dead").unwrap_or(0.0) != 0.0;
                let Some(ps) = peer.get("stats") else {
                    continue;
                };
                if dead {
                    s.figures.remove(&id);
                    continue;
                }
                s.figures.insert(
                    id,
                    PeerFigures {
                        rtt_ms: num(ps, "rtt").unwrap_or(0.0),
                        bitrate_bps: num(ps, "bitrate").unwrap_or(0.0),
                        at: now,
                    },
                );
            }
        } else if let Some(peers) = v
            .pointer("/sender-stats/peers")
            .and_then(serde_json::Value::as_array)
        {
            for peer in peers {
                let id = num(peer, "id").unwrap_or(0.0) as u32;
                let Some(ps) = peer.get("stats") else {
                    continue;
                };
                s.totals.packets += count(ps, "sent");
                s.totals.retransmitted += count(ps, "retransmitted");
                if let Some(q) = num(ps, "quality") {
                    s.totals.quality = q;
                }
                s.figures.insert(
                    id,
                    PeerFigures {
                        rtt_ms: num(ps, "rtt").unwrap_or(0.0),
                        bitrate_bps: num(ps, "bandwidth").unwrap_or(0.0) * 8.0,
                        at: now,
                    },
                );
            }
        }
    }

    fn data_flags(&self, flags: u32) {
        use gammity_rist_sys as ffi;
        if flags & (ffi::RIST_DATA_FLAGS_DISCONTINUITY | ffi::RIST_DATA_FLAGS_OVERFLOW) == 0 {
            return;
        }
        let mut s = self.lock();
        if flags & ffi::RIST_DATA_FLAGS_DISCONTINUITY != 0 {
            s.totals.discontinuities += 1;
        }
        if flags & ffi::RIST_DATA_FLAGS_OVERFLOW != 0 {
            s.totals.overflows += 1;
        }
    }
}

/// Receive slab size: one allocation per this many bytes, not per payload.
const RECV_SLAB: usize = 64 * 1024;
/// Payloads one [`RistReceiver::recv_batch`] takes at most.
pub const MAX_BATCH: usize = 64;

/// The receiving side of RIST: one librist receiver context with its peers.
pub struct RistReceiver {
    ctx: ctx::Ctx,
    notify: ctx::Notify,
    events: Option<tokio::sync::mpsc::UnboundedReceiver<PeerEvent>>,
    slab: BytesMut,
    /// The last batch stopped at [`MAX_BATCH`]: more may be queued without a new wake-up.
    more: bool,
}

impl fmt::Debug for RistReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RistReceiver")
            .field("label", &self.ctx.shared().label)
            .finish_non_exhaustive()
    }
}

impl RistReceiver {
    /// Creates the receiver, its peers, and starts it. Listener peers are bound when this
    /// returns. Must run inside a tokio runtime (the wake-up pipe is registered with it).
    pub fn start(opts: &RistOptions) -> Result<Self, RistError> {
        opts.validate()?;
        let notify = ctx::Notify::new()?;
        let (ctx, events) = ctx::Ctx::receiver(opts, &notify)?;
        Ok(Self {
            ctx,
            notify,
            events,
            slab: BytesMut::new(),
            more: false,
        })
    }

    /// The stream of peer events (only with [`RistOptions::admission`]; `None` without it or
    /// when taken already). A separate value, so it can be awaited next to
    /// [`RistReceiver::recv_batch`].
    pub fn take_events(&mut self) -> Option<PeerEvents> {
        self.events.take().map(PeerEvents)
    }

    /// A handle to admit or refuse peers.
    #[must_use]
    pub fn access(&self) -> PeerAccess {
        PeerAccess {
            shared: self.ctx.shared_arc(),
        }
    }

    /// Waits until librist released data and returns all payloads that are ready (at most
    /// [`MAX_BATCH`]), concatenated in order. Cancel-safe: nothing is taken before the
    /// returned future completes its last await.
    pub async fn recv_batch(&mut self) -> Result<Bytes, RistError> {
        loop {
            if !self.more {
                self.notify.wait().await?;
            }
            let mut taken = 0;
            while taken < MAX_BATCH {
                let got = self.ctx.read(|payload, flags, peer| {
                    if !self.ctx.shared().passes(peer) {
                        return;
                    }
                    self.ctx.shared().data_flags(flags);
                    // Keeps what this batch holds already (a fresh slab when the
                    // old one was handed out completely).
                    if self.slab.capacity() - self.slab.len() < payload.len() {
                        self.slab.reserve(RECV_SLAB.max(payload.len()));
                    }
                    self.slab.extend_from_slice(payload);
                });
                if !got {
                    break;
                }
                taken += 1;
            }
            self.more = taken == MAX_BATCH;
            if !self.slab.is_empty() {
                return Ok(self.slab.split().freeze());
            }
        }
    }

    /// The figures so far.
    #[must_use]
    pub fn stats(&self) -> RistStats {
        self.ctx.shared().snapshot()
    }

    /// Stops librist on a blocking thread (it joins its threads), so the caller's runtime
    /// thread is not held up.
    pub async fn close(self) {
        let Self { ctx, notify, .. } = self;
        let _ = tokio::task::spawn_blocking(move || {
            drop(ctx);
            drop(notify);
        })
        .await;
    }
}

/// The sending side of RIST: one librist sender context with its peers.
pub struct RistSender {
    ctx: ctx::Ctx,
}

impl fmt::Debug for RistSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RistSender")
            .field("label", &self.ctx.shared().label)
            .finish_non_exhaustive()
    }
}

impl RistSender {
    /// Creates the sender, its peers, and starts it. Listener peers are bound when this
    /// returns.
    pub fn start(opts: &RistOptions) -> Result<Self, RistError> {
        opts.validate()?;
        Ok(Self {
            ctx: ctx::Ctx::sender(opts)?,
        })
    }

    /// Queues `data` for sending, in payloads of at most [`MAX_PAYLOAD`] bytes. Never waits.
    /// Returns how many payloads librist refused (normally 0).
    pub fn send(&self, data: &[u8]) -> usize {
        data.chunks(MAX_PAYLOAD)
            .filter(|chunk| !self.ctx.write(chunk))
            .count()
    }

    /// The figures so far.
    #[must_use]
    pub fn stats(&self) -> RistStats {
        self.ctx.shared().snapshot()
    }

    /// Stops librist on a blocking thread (see [`RistReceiver::close`]).
    pub async fn close(self) {
        let ctx = self.ctx;
        let _ = tokio::task::spawn_blocking(move || drop(ctx)).await;
    }
}

/// The version of the linked librist, such as `v0.2.20`.
#[must_use]
pub fn library_version() -> String {
    ctx::library_version()
}

#[cfg(test)]
mod tests;
