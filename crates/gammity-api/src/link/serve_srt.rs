//! SRT as a transport of the link (AD-72 point 6, task 15L.11): the publisher's listener.
//!
//! One SRT listener per process (with `link.srt: auto`, the default), started only while
//! there are `link.peers` (or a cluster): on `link.srt_port`, or, while that is empty, on
//! [`AUTO_SRT_PORT`] (a free port when that one is taken), which the descriptors announce.
//! Every caller is **authorised during the SRT handshake**, before a single byte of the
//! stream moves, in the listener's handshake hook ([`gammity_srt::HandshakeHook`]):
//!
//! - The caller names itself and the stream in the SRT stream id
//!   `#!::r=<stream>,u=<peer>,t=<unix ms>,n=<nonce>,s=<hmac>` ([`SrtStreamId`]): `s` is the
//!   hex HMAC-SHA256, with the `LINK` signing key of that peer (the same key, key ring and
//!   rotation slots as the HTTP requests), of the canonical string
//!   `gammity-link-v1-srt \n <publisher link id> \n <stream> \n <peer> \n <t> \n <n>`. The
//!   first line separates it from every other use of the key; the publisher's link id is the
//!   audience, as for HTTP.
//! - The hook checks, in this order and each refusal costing the same work: the format (at
//!   most 512 bytes, fixed fields), the 30 s time window, the signature (an unknown or
//!   disabled peer is refused after the same HMAC work, as a bad signature), the peer's
//!   `allow` list (against the UDP source address), the nonce (never seen before for this
//!   peer: a replayed stream id is refused), then the grant (`visible` and the `ts` share)
//!   and `max_streams`. The refusal is an SRT reject code: 1401 (unauthorised) for the
//!   first group, 1403 (forbidden) for a stream outside the grant, 1402 (overload) for
//!   `max_streams`. A refused caller learns nothing more, and nothing is ever sent to it.
//! - The connection is encrypted (AES-256) with a passphrase of its own: the hex of
//!   `HKDF(peer key, "gammity/link/v1/srt")` of the slot that verified the signature, set on
//!   the accepted socket from the verified peer id before libsrt reads the caller's key
//!   material. A caller that signed with a key it holds has the matching passphrase, so the
//!   stream is also confidential on the wire, and a passer-by who replays a captured stream
//!   id does not have the key to complete the handshake (and the replay is refused first).
//!   With a link SRT passphrase (`link.srt_passphrase`) that passphrase is mixed in
//!   ([`mix_passphrase`]): the caller needs both.
//!
//! The publisher is the sender and the caller the receiver, as in the HTTP pull: the data
//! path is the same feed as `serve_ts` ([`gammity_output::feed`]: PAT/PMT first, the peer's
//! component filter, the bus is only subscribed while the peer is connected, on-demand
//! streams start with the first pull and stay up while any pull runs), a [`PeerSession`] with
//! transport `srt` and its loss, retransmit and round-trip statistics. A connection never
//! waits for the peer: libsrt's send buffer is the queue, and a peer that cannot take the
//! stream for 5 s in a row is closed with `slow_consumer`.
//!
//! Threat model: see `docs/link.md`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use gammity_config::model::Config;
use gammity_core::session::{REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED};
use gammity_core::{ComponentFilter, StreamId};
use gammity_srt::{
    DroppedHook, Handshake, HandshakeHook, HandshakeInfo, MAX_PAYLOAD, Sent, SrtConnection,
    SrtOptions, SrtPassphrase, SrtRequest, SrtServer,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::sessions::{NewPeerSession, SessionTicket};
use super::{LinkPublisher, grants, serve_ts};
use crate::peer::auth::{
    KeyRing, NONCES_PER_SENDER, NonceCache, SigningKeys, WINDOW, now_ms, parse_nonce,
};

/// The first line of the canonical string a stream id signs.
pub const LABEL: &str = "gammity-link-v1-srt";

/// Longest stream id, in bytes: the limit of SRT itself.
pub const MAX_STREAM_ID_LEN: usize = 512;

/// Longest stream or peer name in a stream id.
const MAX_NAME_LEN: usize = 128;

/// The start of a structured SRT stream id.
const PREFIX: &str = "#!::";

/// SRT reject codes (`access_control.h` of libsrt).
const REJECT_UNAUTHORIZED: i32 = 1401;
const REJECT_OVERLOAD: i32 = 1402;
const REJECT_FORBIDDEN: i32 = 1403;

/// A handshake that passed the hook but has not been accepted yet is forgotten after this.
const PENDING_LIMIT: Duration = Duration::from_secs(30);
/// Most handshakes waiting to be accepted.
const MAX_PENDING: usize = 1024;
/// A peer that drops everything for this long is closed as too slow.
const STALL_LIMIT: Duration = Duration::from_secs(5);
/// How often the handshakes that never completed are forgotten.
const PURGE_EVERY: Duration = Duration::from_secs(5);
/// How often the statistics of a connection are copied into its session.
const STATS_EVERY: Duration = Duration::from_secs(1);
/// Wait before the listener is bound again after it failed.
const BIND_RETRY: Duration = Duration::from_secs(10);
/// The AES key length (bytes) every link connection must run with.
const REQUIRED_KEY_LEN: u8 = 32;
/// The listener's own latency floor: the caller (the receiver) decides.
const LISTENER_LATENCY: Duration = Duration::from_millis(20);

/// Why a stream id cannot be made or read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecError {
    /// Longer than [`MAX_STREAM_ID_LEN`].
    TooLong,
    /// Does not start with `#!::`.
    Prefix,
    /// Not `key=value` pairs, an unknown or repeated key, or a missing one.
    Malformed,
    /// A value has characters or a length that is not allowed.
    Value(&'static str),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => write!(f, "longer than {MAX_STREAM_ID_LEN} bytes"),
            Self::Prefix => write!(f, "does not start with {PREFIX}"),
            Self::Malformed => f.write_str("malformed"),
            Self::Value(which) => write!(f, "invalid {which}"),
        }
    }
}

/// The parts of the stream id of an SRT link pull.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtStreamId {
    /// The stream asked for (`r`).
    pub stream: String,
    /// The id the caller has at the publisher (`u`), a `link.peers[].id`.
    pub peer: String,
    /// The caller's clock, Unix milliseconds (`t`).
    pub ts_ms: u64,
    /// 16 random bytes as 32 lowercase hex characters (`n`).
    pub nonce: String,
    /// Hex HMAC-SHA256 of [`SrtStreamId::canonical`] (`s`), 64 lowercase hex characters.
    pub signature: String,
}

/// Whether `name` is a plain stream or peer name: ids are `[a-z0-9_-]`, and the dot and tilde
/// are accepted too; nothing that could end a field (`,`, `=`) or hide in the text.
fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
}

fn hex_ok(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl SrtStreamId {
    /// The text a signature covers: the label, the publisher's link id (the audience), the
    /// stream, the peer, the timestamp and the nonce, one per line.
    #[must_use]
    pub fn canonical(audience: &str, stream: &str, peer: &str, ts_ms: u64, nonce: &str) -> String {
        format!("{LABEL}\n{audience}\n{stream}\n{peer}\n{ts_ms}\n{nonce}")
    }

    /// The stream id text. Refuses what could not be read back.
    pub fn encode(&self) -> Result<String, CodecError> {
        if !name_ok(&self.stream) {
            return Err(CodecError::Value("stream"));
        }
        if !name_ok(&self.peer) {
            return Err(CodecError::Value("peer"));
        }
        if !hex_ok(&self.nonce, 32) {
            return Err(CodecError::Value("nonce"));
        }
        if !hex_ok(&self.signature, 64) {
            return Err(CodecError::Value("signature"));
        }
        let text = format!(
            "{PREFIX}r={},u={},t={},n={},s={}",
            self.stream, self.peer, self.ts_ms, self.nonce, self.signature
        );
        if text.len() > MAX_STREAM_ID_LEN {
            return Err(CodecError::TooLong);
        }
        Ok(text)
    }

    /// Reads a stream id. Never panics, whatever the text; bounded by
    /// [`MAX_STREAM_ID_LEN`].
    pub fn parse(text: &str) -> Result<Self, CodecError> {
        if text.len() > MAX_STREAM_ID_LEN {
            return Err(CodecError::TooLong);
        }
        let body = text.strip_prefix(PREFIX).ok_or(CodecError::Prefix)?;
        let (mut r, mut u, mut t, mut n, mut s) = (None, None, None, None, None);
        for part in body.split(',') {
            let (key, value) = part.split_once('=').ok_or(CodecError::Malformed)?;
            let slot = match key {
                "r" => &mut r,
                "u" => &mut u,
                "t" => &mut t,
                "n" => &mut n,
                "s" => &mut s,
                _ => return Err(CodecError::Malformed),
            };
            if slot.replace(value).is_some() {
                return Err(CodecError::Malformed);
            }
        }
        let (Some(r), Some(u), Some(t), Some(n), Some(s)) = (r, u, t, n, s) else {
            return Err(CodecError::Malformed);
        };
        if !name_ok(r) {
            return Err(CodecError::Value("stream"));
        }
        if !name_ok(u) {
            return Err(CodecError::Value("peer"));
        }
        if t.is_empty() || t.len() > 16 || !t.bytes().all(|b| b.is_ascii_digit()) {
            return Err(CodecError::Value("timestamp"));
        }
        if !hex_ok(n, 32) {
            return Err(CodecError::Value("nonce"));
        }
        if !hex_ok(s, 64) {
            return Err(CodecError::Value("signature"));
        }
        Ok(Self {
            stream: r.to_owned(),
            peer: u.to_owned(),
            ts_ms: t.parse().map_err(|_| CodecError::Value("timestamp"))?,
            nonce: n.to_owned(),
            signature: s.to_owned(),
        })
    }

    /// The signed stream id of a pull: `keys` sign for the publisher `audience`.
    pub fn signed(
        keys: &SigningKeys,
        slot: crate::peer::auth::KeySlot,
        audience: &str,
        stream: &str,
        peer: &str,
        ts_ms: u64,
        nonce: &str,
    ) -> Result<String, CodecError> {
        let signature =
            keys.sign_message(slot, &Self::canonical(audience, stream, peer, ts_ms, nonce));
        Self {
            stream: stream.to_owned(),
            peer: peer.to_owned(),
            ts_ms,
            nonce: nonce.to_owned(),
            signature,
        }
        .encode()
    }
}

// ---- the state the listener keeps ------------------------------------------------------

/// A caller that passed the hook and waits to be accepted.
struct Admitted {
    ticket: SessionTicket,
    stream: String,
    filter: Option<Arc<ComponentFilter>>,
    since: Instant,
}

/// What the listener shows of itself (`GET /api/v1/link`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SrtStatus {
    /// The port of the running listener.
    pub port: Option<u16>,
    /// Why the listener is not running although it should be.
    pub error: Option<String>,
}

/// Everything that outlives one listener: the nonces (a replay is refused across a restart of
/// the listener), the handshakes waiting to be accepted and the status.
pub(crate) struct SrtShared {
    nonces: Mutex<NonceCache>,
    pending: Mutex<HashMap<String, Admitted>>,
    status: Mutex<SrtStatus>,
    /// Stands in for the keys of an unknown peer, so refusing it costs the same work.
    dummy: SigningKeys,
}

impl fmt::Debug for SrtShared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtShared").finish_non_exhaustive()
    }
}

impl Default for SrtShared {
    fn default() -> Self {
        // Three random secrets in the three slots, so that refusing an unknown peer costs the
        // HMAC work of a known peer in the middle of a key rotation.
        let mut secrets = [[0u8; 32]; 3];
        for secret in &mut secrets {
            let _ = getrandom::fill(secret);
        }
        Self {
            nonces: Mutex::new(NonceCache::new(NONCES_PER_SENDER)),
            pending: Mutex::new(HashMap::new()),
            status: Mutex::new(SrtStatus::default()),
            dummy: SigningKeys::derive(
                crate::peer::auth::LINK,
                crate::peer::auth::Secrets {
                    current: &secrets[0],
                    previous: Some(&secrets[1]),
                    next: Some(&secrets[2]),
                },
            ),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SrtShared {
    /// The listener's status.
    pub(crate) fn status(&self) -> SrtStatus {
        lock(&self.status).clone()
    }

    fn set_status(&self, port: Option<u16>, error: Option<String>) {
        *lock(&self.status) = SrtStatus { port, error };
    }

    /// Takes the admission of the caller that announced `stream_id`.
    fn take(&self, stream_id: &str) -> Option<Admitted> {
        lock(&self.pending).remove(stream_id)
    }

    /// Forgets every admission (the listener stopped; their sessions go with them).
    fn purge_all(&self) {
        lock(&self.pending).clear();
    }

    /// Forgets the admissions whose handshake never completed (their sessions go with them).
    fn purge(&self) {
        let now = Instant::now();
        lock(&self.pending).retain(|_, a| now.saturating_duration_since(a.since) < PENDING_LIMIT);
    }
}

/// A refused caller: the local reason (a name of `REFUSAL_REASONS`, or `None` for a refusal
/// that is not counted), the SRT reject code and the claimed peer id.
#[derive(Debug)]
struct Refuse {
    reason: Option<&'static str>,
    code: i32,
    claimed: String,
}

/// What the hook let through: the passphrase of the connection (wiped when dropped, never
/// shown in `Debug`).
struct Passed {
    passphrase: zeroize::Zeroizing<String>,
}

impl fmt::Debug for Passed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Passed(***)")
    }
}

impl LinkPublisher {
    /// The hook decision for one caller, at `now` (Unix milliseconds).
    fn srt_admit(
        &self,
        info: &HandshakeInfo<'_>,
        now: u64,
    ) -> Result<(Passed, String), Box<Refuse>> {
        let refuse = |reason: Option<&'static str>, code: i32, claimed: &str| {
            Box::new(Refuse {
                reason,
                code,
                claimed: claimed.to_owned(),
            })
        };
        let text = info
            .stream_id
            .ok_or_else(|| refuse(Some("malformed"), REJECT_UNAUTHORIZED, ""))?;
        let id = SrtStreamId::parse(text)
            .map_err(|_| refuse(Some("malformed"), REJECT_UNAUTHORIZED, ""))?;
        let claimed = id.peer.as_str();
        let window = u64::try_from(WINDOW.as_millis()).unwrap_or(u64::MAX);
        if id.ts_ms.abs_diff(now) > window {
            return Err(refuse(Some("stale"), REJECT_UNAUTHORIZED, claimed));
        }
        let config = self.inner.store.config();
        let shared = &self.inner.srt;
        // Who the caller claims to be: another node of this cluster (the keys of the cluster
        // secret, signed to this node's id) or one of `link.peers` (signed to the link id).
        // The two id sets are strictly apart, as at the guard of the HTTP link: a node id is
        // never a peer, and no peer is ever taken for a node.
        let is_node_id = config
            .cluster
            .as_ref()
            .is_some_and(|c| crate::cluster::link_keys::is_other_node(c, claimed));
        let (peer, keys, audience) = if is_node_id {
            let cluster = self.cluster_link();
            let keys = cluster.and_then(|c| c.ring.keys(claimed));
            let audience = config.cluster.as_ref().map(|c| c.id.clone());
            (
                keys.as_ref().and_then(|_| grants::peer(&config, claimed)),
                keys,
                audience.unwrap_or_default(),
            )
        } else if config.link.publishes() {
            self.refresh(&config);
            let ring = self.inner.ring.state.load();
            let peer = config
                .link
                .peer(claimed)
                .filter(|p| p.enabled)
                .map(std::borrow::Cow::Borrowed);
            let keys = peer.as_ref().and_then(|p| ring.keys.get(&p.id).cloned());
            (peer, keys, self.link_id(&config))
        } else {
            (None, None, String::new())
        };
        let canonical =
            SrtStreamId::canonical(&audience, &id.stream, &id.peer, id.ts_ms, &id.nonce);
        // The same HMAC work for an unknown peer as for a known one.
        let slot = keys
            .as_deref()
            .unwrap_or(&shared.dummy)
            .verify_message(&canonical, &id.signature);
        let known = keys.is_some();
        let (Some(peer), Some(keys), Some(slot)) = (peer, keys, slot) else {
            let reason = if !known {
                "unknown_peer"
            } else {
                "bad_signature"
            };
            return Err(refuse(Some(reason), REJECT_UNAUTHORIZED, claimed));
        };
        let peer = &*peer;
        let ip: Option<IpAddr> = info.peer.map(|a| a.ip().to_canonical());
        let allowed =
            peer.allow.is_empty() || ip.is_some_and(|ip| peer.allow.iter().any(|c| c.contains(ip)));
        if !allowed {
            return Err(refuse(Some("address"), REJECT_UNAUTHORIZED, claimed));
        }
        // A peer that reconnects in a loop is slowed down (the bucket of its small routes);
        // the other nodes of the cluster are not limited.
        if !peer.cluster_node && !self.inner.limiter.take(&peer.id, Instant::now()) {
            return Err(refuse(Some("rate_limited"), REJECT_OVERLOAD, claimed));
        }
        // From here on the caller holds the key: a replay is the only thing left to refuse
        // as unauthorised.
        let nonce = parse_nonce(&id.nonce)
            .ok_or_else(|| refuse(Some("malformed"), REJECT_UNAUTHORIZED, claimed))?;
        if let Err(e) =
            lock(&shared.nonces).insert(&peer.id, nonce, id.ts_ms.saturating_add(window), now)
        {
            let reason = match e {
                crate::peer::auth::Refusal::Replay => "replay",
                _ => "busy",
            };
            return Err(refuse(Some(reason), REJECT_UNAUTHORIZED, claimed));
        }
        // The old id of a renamed stream reaches it for a while (see `super::renames`).
        let resolved = self.inner.renames.resolve(&config, &id.stream);
        let stream = config.stream(&resolved);
        let Some(stream) = stream.filter(|s| grants::visible(peer, s)) else {
            tracing::debug!(peer = %peer.id, "SRT link caller asked for a stream outside its grant");
            return Err(refuse(None, REJECT_FORBIDDEN, claimed));
        };
        if !grants::share(peer, stream, grants::facilities(stream))
            .contains(gammity_config::model::LinkShare::Ts)
        {
            tracing::debug!(peer = %peer.id, stream = %stream.id, "SRT link caller asked for a stream whose TS is not shared");
            return Err(refuse(None, REJECT_FORBIDDEN, claimed));
        }
        self.inner
            .renames
            .pulled(&config, &peer.id, &id.stream, &stream.id);
        let filter = serve_ts::effective_filter(peer, stream);
        let max = usize::try_from(peer.max_streams).unwrap_or(usize::MAX);
        let Some(ticket) = self.inner.sessions.open(
            &NewPeerSession {
                peer: &peer.id,
                stream: &stream.id,
                transport: "srt",
                address: ip,
                filter: filter.as_ref().map_or(0, |f| f.fingerprint()),
            },
            max,
        ) else {
            return Err(refuse(Some("max_streams"), REJECT_OVERLOAD, claimed));
        };
        let shared_pass = link_srt_passphrase(&config.link.srt_passphrase);
        let passphrase = mix_passphrase(
            keys.srt_passphrase(slot),
            shared_pass.as_deref().map(String::as_str),
        );
        {
            let mut pending = lock(&shared.pending);
            let now_i = Instant::now();
            pending.retain(|_, a| now_i.saturating_duration_since(a.since) < PENDING_LIMIT);
            if pending.len() >= MAX_PENDING {
                return Err(refuse(Some("busy"), REJECT_OVERLOAD, claimed));
            }
            pending.insert(
                text.to_owned(),
                Admitted {
                    ticket,
                    stream: stream.id.clone(),
                    filter,
                    since: now_i,
                },
            );
        }
        Ok((Passed { passphrase }, text.to_owned()))
    }

    /// The handshake hook of the listener.
    fn srt_hook(&self) -> HandshakeHook {
        let this = self.clone();
        Arc::new(
            move |info: &HandshakeInfo<'_>| match this.srt_admit(info, now_ms()) {
                Ok((passed, _)) => match SrtPassphrase::new(passed.passphrase.as_str()) {
                    Ok(passphrase) => Handshake::Accept {
                        passphrase: Some(passphrase),
                    },
                    // Cannot happen (64 hex characters); never let a caller in unencrypted.
                    Err(_) => Handshake::Reject(REJECT_UNAUTHORIZED),
                },
                Err(refused) => {
                    if let Some(reason) = refused.reason {
                        this.refused(
                            &refused.claimed,
                            reason,
                            info.peer.map(|a| a.ip().to_canonical()),
                        );
                    }
                    Handshake::Reject(refused.code)
                }
            },
        )
    }

    /// What the SRT listener shows of itself.
    pub(crate) fn srt_status(&self) -> SrtStatus {
        self.inner.srt.status()
    }

    /// The SRT port the descriptors announce under `config`: `link.srt_port`, else the port
    /// the automatic listener runs on; `None` while there is no listener to offer.
    #[must_use]
    pub fn announced_srt_port(&self, config: &Config) -> Option<u16> {
        match srt_port_wanted(config)? {
            SrtPort::Fixed(port) => Some(port),
            SrtPort::Auto => self.inner.srt.status().port,
        }
    }

    /// Runs the SRT listener of the link until `cancel`: starts it while there are
    /// `link.peers` or a cluster (on `link.srt_port`, or on an automatic port while that is
    /// empty), restarts only it when the port changes, and binds again every 10 s while the
    /// port cannot be bound.
    pub fn spawn_srt(&self, cancel: CancellationToken) {
        let this = self.clone();
        tokio::spawn(async move { this.manage_srt(cancel).await });
    }

    async fn manage_srt(&self, cancel: CancellationToken) {
        let mut events = self.inner.store.subscribe();
        // The wanted port and the port the listener runs on.
        let mut running: Option<(SrtPort, u16, CancellationToken, tokio::task::JoinHandle<()>)> =
            None;
        let mut retry: Option<tokio::time::Instant> = None;
        loop {
            let config = self.inner.store.config();
            let want = srt_port_wanted(&config);
            // An automatic port that a configured SRT listener now wants is given up.
            let keep = running.as_ref().is_some_and(|r| {
                Some(r.0) == want
                    && (r.0 != SrtPort::Auto || !configured_srt_ports(&config).contains(&r.1))
            });
            if !keep && (running.is_some() || want.is_some() && retry.is_none()) {
                if let Some((_, _, stop, task)) = running.take() {
                    stop.cancel();
                    let _ = task.await;
                }
                self.inner.srt.purge_all();
                self.inner.srt.set_status(None, None);
                retry = None;
                if let Some(wanted) = want {
                    match self.bind_wanted(&config, wanted).await {
                        Ok(server) => {
                            let port = server.local_addr().port();
                            tracing::info!(
                                port,
                                automatic = wanted == SrtPort::Auto,
                                "the link SRT listener is up"
                            );
                            self.inner.srt.set_status(Some(port), None);
                            let stop = cancel.child_token();
                            let task = tokio::spawn(self.clone().accept_loop(server, stop.clone()));
                            running = Some((wanted, port, stop, task));
                        }
                        Err(e) => {
                            tracing::error!("cannot start the link SRT listener: {e}");
                            self.inner.srt.set_status(None, Some(e));
                            retry = Some(tokio::time::Instant::now() + BIND_RETRY);
                        }
                    }
                }
            } else if want.is_none() {
                retry = None;
            }
            tokio::select! {
                () = cancel.cancelled() => break,
                event = events.recv() => {
                    if matches!(event, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        break;
                    }
                    // A changed config is looked at again at once, a failed bind included.
                    retry = None;
                }
                () = async {
                    match retry {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    retry = None;
                }
            }
        }
        if let Some((_, _, stop, task)) = running {
            stop.cancel();
            let _ = task.await;
        }
        self.inner.srt.purge_all();
        self.inner.srt.set_status(None, None);
    }

    /// Binds the listener for `wanted`: the configured port, or for an automatic one
    /// [`AUTO_SRT_PORT`] when no configured SRT listener uses it and it is free, else a port
    /// the system picks.
    async fn bind_wanted(&self, config: &Config, wanted: SrtPort) -> Result<SrtServer, String> {
        match wanted {
            SrtPort::Fixed(port) => self
                .bind_srt(port)
                .await
                .map_err(|e| format!("port {port}: {e}")),
            SrtPort::Auto => {
                if !configured_srt_ports(config).contains(&AUTO_SRT_PORT)
                    && udp_port_free(AUTO_SRT_PORT)
                    && let Ok(server) = self.bind_srt(AUTO_SRT_PORT).await
                {
                    return Ok(server);
                }
                self.bind_srt(0)
                    .await
                    .map_err(|e| format!("an automatic port: {e}"))
            }
        }
    }

    async fn bind_srt(&self, port: u16) -> Result<SrtServer, String> {
        let opts = SrtOptions {
            latency: LISTENER_LATENCY,
            ..SrtOptions::default()
        };
        // A caller that passed the hook but whose connection never reaches the loop (a full
        // queue, a handshake that failed afterwards) releases its session.
        let this = self.clone();
        let dropped: DroppedHook = Arc::new(move |stream_id: Option<&str>| {
            if let Some(id) = stream_id {
                drop(this.inner.srt.take(id));
            }
        });
        SrtServer::bind_with_hooks(port, &opts, None, Some(self.srt_hook()), Some(dropped))
            .await
            .map_err(|e| e.to_string())
    }

    /// Takes the callers the listener lets through, until `stop`.
    async fn accept_loop(self, mut server: SrtServer, stop: CancellationToken) {
        let mut purge = tokio::time::interval(PURGE_EVERY);
        loop {
            let request = tokio::select! {
                biased;
                () = stop.cancelled() => return,
                _ = purge.tick() => {
                    self.inner.srt.purge();
                    continue;
                }
                r = server.next_request() => r,
            };
            let Some(request) = request else { return };
            self.srt_connected(request).await;
        }
    }

    async fn srt_connected(&self, request: SrtRequest) {
        let stream_id = request.stream_id();
        let admitted = stream_id.as_deref().and_then(|s| self.inner.srt.take(s));
        if let Err(kind) = request.check() {
            // Refused during the handshake (by the hook, already counted, or by libsrt: a
            // passphrase that did not match). The ticket of the session goes with `admitted`.
            tracing::debug!("a link SRT caller was refused: {kind}");
            return;
        }
        let Some(admitted) = admitted else {
            // Verified too long ago (or never): not served.
            return;
        };
        match request.accept().await {
            Ok(conn) => {
                // The caller picks the AES key length and the listener takes it: only
                // AES-256 is served, and nothing has been sent yet.
                if conn.key_len() != Some(REQUIRED_KEY_LEN) {
                    tracing::warn!(
                        peer = %admitted.ticket.session().peer(),
                        "a link SRT caller does not use AES-256 (set pbkeylen 32): closed"
                    );
                    conn.close().await;
                    return;
                }
                tokio::spawn(connection(self.clone(), admitted, conn));
            }
            Err(e) => tracing::debug!("a link SRT caller was lost before it was accepted: {e}"),
        }
    }
}

/// The resolved SRT passphrase of the link (`link.srt_passphrase`, or an upstream's), `None`
/// when it is empty or cannot be resolved.
pub(crate) fn link_srt_passphrase(
    pass: &Option<gammity_config::Secret>,
) -> Option<zeroize::Zeroizing<String>> {
    let pass = pass.as_ref()?.resolve().ok()?;
    (!pass.is_empty()).then(|| zeroize::Zeroizing::new(pass.into_owned()))
}

/// The passphrase of one SRT connection of the link listener: the one derived from the
/// caller's link key, mixed with the link SRT passphrase when there is one, so a caller needs
/// both (the hex of an HMAC-SHA256 keyed with the derived passphrase: 64 characters).
pub(crate) fn mix_passphrase(derived: &str, shared: Option<&str>) -> zeroize::Zeroizing<String> {
    let Some(shared) = shared else {
        return zeroize::Zeroizing::new(derived.to_owned());
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, derived.as_bytes());
    let mut message = zeroize::Zeroizing::new(Vec::with_capacity(40 + shared.len()));
    message.extend_from_slice(b"gammity/link/v1/srt-passphrase\n");
    message.extend_from_slice(shared.as_bytes());
    let tag = ring::hmac::sign(&key, &message);
    zeroize::Zeroizing::new(crate::peer::auth::hex(tag.as_ref()))
}

/// The port the link SRT listener prefers while `link.srt_port` is empty.
pub const AUTO_SRT_PORT: u16 = 8890;

/// Which port the link SRT listener wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SrtPort {
    /// `link.srt_port`.
    Fixed(u16),
    /// [`AUTO_SRT_PORT`], or a free port when that one is taken.
    Auto,
}

/// The port the link SRT listener wants under `config`: none without peers and cluster
/// (nobody may connect), and none unless `link.srt` is `auto` (`srt_port: 0` is `off`).
pub(crate) fn srt_port_wanted(config: &Config) -> Option<SrtPort> {
    if !config.link.publishes() && config.cluster.is_none() {
        return None;
    }
    if config.link.srt_mode() != gammity_config::model::LinkSrt::Auto {
        return None;
    }
    match config.link.srt_port {
        Some(0) => None,
        Some(port) => Some(SrtPort::Fixed(port)),
        None => Some(SrtPort::Auto),
    }
}

/// The UDP ports of the SRT listeners the config names (`srt` inputs and outputs in listener
/// mode, the shared SRT port): an automatic port never takes one of them.
pub(crate) fn configured_srt_ports(config: &Config) -> HashSet<u16> {
    use gammity_config::model::{Input, Output, SrtMode};
    let outputs = config
        .streams
        .iter()
        .flat_map(|s| s.outputs.iter())
        .chain(config.multiplexes.iter().flat_map(|m| m.outputs.iter()));
    let inputs = config.streams.iter().flat_map(|s| s.inputs.iter());
    // A bonded listener listens on the port of every path.
    let ports = |port: u16, paths: &[gammity_config::model::SrtPath]| -> Vec<u16> {
        if paths.is_empty() {
            vec![port]
        } else {
            paths.iter().map(|p| p.port).collect()
        }
    };
    outputs
        .flat_map(|o| match o {
            Output::Srt(srt) if srt.mode == SrtMode::Listener && !srt.shared => {
                ports(srt.port, &srt.paths)
            }
            _ => Vec::new(),
        })
        // The shared SRT port, while an output uses it.
        .chain(config.shared_srt_in_use().then_some(config.srt.port))
        .chain(inputs.flat_map(|i| match i {
            Input::Srt(srt) if srt.mode == SrtMode::Listener => ports(srt.port, &srt.paths),
            _ => Vec::new(),
        }))
        .collect()
}

/// Whether nothing on this machine holds UDP `port` on the IPv4 wildcard address.
fn udp_port_free(port: u16) -> bool {
    std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).is_ok()
}

// ---- one connection --------------------------------------------------------------------

/// Serves one verified caller until it goes, is closed, or the stream stops.
async fn connection(link: LinkPublisher, admitted: Admitted, conn: SrtConnection) {
    let Admitted {
        ticket,
        stream,
        filter,
        ..
    } = admitted;
    let session = Arc::clone(ticket.session());
    let sid = StreamId::new(&stream);
    let runtime = link.runtime();
    // An on-demand stream starts with its first pull and stays up while any pull runs.
    let on_demand = runtime.on_demand();
    let hold = on_demand.is_on_demand(&sid).then(|| on_demand.hold(&sid));
    if hold.is_some() {
        on_demand.ensure(&sid).await;
    }
    let Some(publisher) = runtime.view().publisher(&sid).filter(|p| !p.mux) else {
        tracing::info!(
            peer = %session.peer(), stream = %stream,
            "link peer asked for a stream that is not running over SRT"
        );
        conn.close().await;
        return;
    };
    let queue = gammity_output::feed(
        &publisher.bus,
        &publisher.psi,
        gammity_output::http_ts::queue_chunks(4096),
        filter,
        serve_ts::LinkFeed::new(Arc::clone(&session)),
    );
    tracing::info!(
        peer = %session.peer(), stream = %stream, session = session.id(),
        "link peer started a pull over SRT"
    );
    let reason = pump(&conn, queue, &session).await;
    tracing::info!(
        peer = %session.peer(), stream = %stream, session = session.id(),
        bytes = session.bytes.load(Ordering::Relaxed), reason,
        "link peer pull over SRT ended"
    );
    conn.close().await;
    drop(hold);
    drop(ticket);
}

/// Sends the feed to the connection; returns why it ended.
async fn pump(
    conn: &SrtConnection,
    mut queue: mpsc::Receiver<Bytes>,
    session: &Arc<super::sessions::PeerSession>,
) -> &'static str {
    let cancel = session.cancel_token().clone();
    let mut stats = tokio::time::interval(STATS_EVERY);
    let mut last_ok = Instant::now();
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return session.reason().unwrap_or(REASON_CLIENT_CLOSED);
            }
            () = conn.closed() => return REASON_CLIENT_CLOSED,
            _ = stats.tick() => copy_stats(conn, session),
            chunk = queue.recv() => {
                let Some(bytes) = chunk else {
                    return session.reason().unwrap_or(REASON_STREAM_STOPPED);
                };
                for piece in bytes.chunks(MAX_PAYLOAD) {
                    match conn.send(piece) {
                        Ok(Sent::Queued) => {
                            last_ok = Instant::now();
                            session.bytes.fetch_add(piece.len() as u64, Ordering::Relaxed);
                        }
                        Ok(Sent::Dropped) => {
                            session.dropped.fetch_add(1, Ordering::Relaxed);
                            if last_ok.elapsed() > STALL_LIMIT {
                                session.ended(REASON_SLOW_CONSUMER);
                                return REASON_SLOW_CONSUMER;
                            }
                        }
                        Err(_) => return REASON_CLIENT_CLOSED,
                    }
                }
            }
        }
    }
}

/// Copies the connection's statistics (as the sender sees them) into the session.
fn copy_stats(conn: &SrtConnection, session: &super::sessions::PeerSession) {
    if let Some(s) = conn.stats() {
        session.set_net(
            s.rtt
                .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
            s.tx_lost,
            s.tx_retransmitted,
        );
    }
}

#[cfg(test)]
#[path = "serve_srt_tests.rs"]
mod tests;
