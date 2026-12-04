//! RIST source on the shared [`gammity_rist`] transport (librist, see docs/rist.md).
//!
//! - One librist receiver context per running source, with all its paths (the main one and
//!   `peers`): what arrives on any of them is merged by librist (bonding, redundancy).
//! - librist keeps listening and reconnecting on its own, so the context lives as long as
//!   the source. A source without data for `timeout_s` (default 5 s) reports `Failed`, which
//!   lets the stream switch to a backup, and keeps waiting; data turns it `Running` again.
//! - A context that cannot be created (port in use, host not resolvable) is retried with
//!   exponential backoff.
//! - Link figures (peers, RTT, bitrate, missing/recovered/lost packets, retransmission
//!   requests) go to the [`TransportStats`] of the source key, shared by every factory with
//!   that key, so the API sees them whichever stream created the running source.
//! - Publish access (listening paths): when the factory was given a [`PublishAccess`] (the
//!   engine does so for every `rist` input), the receiver holds back the data of each sender
//!   until the access gate admitted it. The gate sees protocol `rist_publish` with the
//!   sender's address and, when SRP is used, the user it authenticated as (the request's
//!   `user`); its policy is the input's `publish`, else `auth.publish`. A refused sender
//!   stays connected at the protocol level (librist cannot refuse after the handshake) but its
//!   data is dropped; a later refusal (re-check, `max_duration`) drops it from then on.
//!   Protect a listener with `secret` and SRP as well: the gate decides who may publish, the
//!   passphrase and SRP keep strangers from being heard at all.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{RistInput, RistMode};
use gammity_core::OutputId;
use gammity_core::access::{AccessProtocol, AccessRequest, supervise_with};
use gammity_core::stats::{ListenAddrs, TransportStats};
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_rist::{
    PeerAccess, PeerEvent, PeerEvents, PeerId, RistOptions, RistReceiver, RistStats,
};
use gammity_ts::aligner::{Aligned, TsAligner};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::srt::PublishAccess;
use crate::{AlignStats, AlignerSync, InputError, net};

/// First wait before creating the context again after a failure.
const MIN_BACKOFF: Duration = Duration::from_millis(500);
/// Largest wait between two attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Seconds without data before the source counts as failed, when `timeout_s` is unset.
const DEFAULT_STALL_S: u32 = 5;
/// How often the link figures are copied into [`TransportStats`].
const STATS_INTERVAL: Duration = Duration::from_secs(1);
/// Largest chunk published on the source bus: 7 packets.
const BUS_CHUNK: usize = 7 * gammity_ts::packet::TS_PACKET_SIZE;

/// What the factories of one source key share: the link figures and the bound addresses.
#[derive(Debug, Default)]
struct Shared {
    transport: Arc<TransportStats>,
    listening: ListenAddrs,
}

/// The [`Shared`] state per source key: equal keys share one running source, which may have
/// been created by another factory than the one a stream holds.
static SHARED: LazyLock<Mutex<HashMap<SourceKey, Weak<Shared>>>> = LazyLock::new(Mutex::default);

fn shared_for(key: &SourceKey) -> Arc<Shared> {
    let mut map = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    map.retain(|_, w| w.strong_count() > 0);
    if let Some(s) = map.get(key).and_then(Weak::upgrade) {
        return s;
    }
    let s = Arc::new(Shared::default());
    let _ = s.transport.protocol.set("rist");
    map.insert(key.clone(), Arc::downgrade(&s));
    s
}

/// Counters of a RIST source besides the link figures; they survive restarts.
#[derive(Debug, Default)]
pub struct RistInputStats {
    /// Payload bytes received.
    pub bytes: gammity_core::stats::Counter,
    /// Times the librist context could not be created.
    pub start_failures: gammity_core::stats::Counter,
    /// Senders the publish access policy refused (or revoked).
    pub rejected: gammity_core::stats::Counter,
    /// TS alignment counters.
    pub align: AlignStats,
}

/// Creates RIST sources from a [`RistInput`].
#[derive(Debug, Clone)]
pub struct RistFactory {
    input: RistInput,
    key: SourceKey,
    shared: Arc<Shared>,
    stats: Arc<RistInputStats>,
    access: Option<PublishAccess>,
}

impl RistFactory {
    /// Validates the input and builds the factory. The passphrase is resolved on every
    /// (re)start.
    pub fn new(input: &RistInput) -> Result<Self, InputError> {
        input.link().check().map_err(InputError::Invalid)?;
        let key = key_of(input);
        Ok(Self {
            shared: shared_for(&key),
            key,
            input: input.clone(),
            stats: Arc::new(RistInputStats::default()),
            access: None,
        })
    }

    /// Lets `access` decide about senders (listening paths); without it every sender that
    /// gets through the passphrase and SRP is accepted.
    #[must_use]
    pub fn with_publish_access(mut self, access: PublishAccess) -> Self {
        self.access = Some(access);
        self
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<RistInputStats> {
        Arc::clone(&self.stats)
    }
}

/// Key such as `rist://@0.0.0.0:6000?profile=main&buffer=1000` (plus the further paths),
/// and a keyed hash of the passphrase, which never appears itself.
fn key_of(input: &RistInput) -> SourceKey {
    let link = input.link();
    let mut paths = Vec::new();
    for p in link.paths() {
        let at = if p.mode == RistMode::Listener {
            "@"
        } else {
            ""
        };
        let host = p
            .host
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("0.0.0.0");
        let mut s = format!("{at}{host}:{}", p.port);
        if let Some(i) = p.interface {
            s.push('%');
            s.push_str(&net::normalise_interface(i));
        }
        paths.push(s);
    }
    let mut key = format!(
        "rist://{}?profile={}&buffer={}",
        paths.join(","),
        match link.profile {
            gammity_config::model::RistProfile::Simple => "simple",
            gammity_config::model::RistProfile::Main => "main",
            gammity_config::model::RistProfile::Advanced => "advanced",
        },
        link.buffer_ms
    );
    if let Some(bw) = link.bandwidth_kbps {
        key.push_str(&format!("&bandwidth={bw}"));
    }
    // A keyed hash of everything secret (passphrase, SRP accounts): the key shows only that
    // the settings differ.
    let mut hasher = crate::secret_hasher();
    let mut secret_set = false;
    if let Some(secret) = &input.secret {
        secret.raw().hash(&mut hasher);
        link.aes.bits().hash(&mut hasher);
        secret_set = true;
    }
    if let (Some(user), Some(password)) = (&input.username, &input.password) {
        user.hash(&mut hasher);
        password.raw().hash(&mut hasher);
        secret_set = true;
    }
    for u in &input.users {
        u.username.hash(&mut hasher);
        u.password.raw().hash(&mut hasher);
        secret_set = true;
    }
    if secret_set {
        key.push_str(&format!(" #{:016x}", hasher.finish()));
    }
    SourceKey::public(key)
}

impl SourceFactory for RistFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(RistSource {
            input: self.input.clone(),
            stall: Duration::from_secs(u64::from(
                self.input.timeout_s.unwrap_or(DEFAULT_STALL_S).max(1),
            )),
            shared: Arc::clone(&self.shared),
            stats: Arc::clone(&self.stats),
            access: self.access.clone(),
            refusal: Arc::default(),
            aligner: TsAligner::new(),
            aligner_sync: AlignerSync::default(),
        }))
    }

    fn listening(&self) -> Vec<SocketAddr> {
        self.shared.listening.get()
    }

    fn transport_stats(&self) -> Option<Arc<TransportStats>> {
        Some(Arc::clone(&self.shared.transport))
    }
}

struct RistSource {
    input: RistInput,
    stall: Duration,
    shared: Arc<Shared>,
    stats: Arc<RistInputStats>,
    access: Option<PublishAccess>,
    /// Why the last sender was refused (named in the status while no data arrives).
    refusal: Arc<Mutex<Option<String>>>,
    aligner: TsAligner,
    aligner_sync: AlignerSync,
}

/// Clears the bound addresses and the link gauges when the source stops (also when its run
/// is aborted).
struct Stopped<'a>(&'a Shared);

impl Drop for Stopped<'_> {
    fn drop(&mut self) {
        self.0.listening.clear();
        self.0.transport.link_down();
    }
}

#[async_trait]
impl Source for RistSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let shared = Arc::clone(&self.shared);
        let _stopped = Stopped(&shared);
        let mut delay = MIN_BACKOFF;
        loop {
            ctx.set_status(SourceStatus::Connecting);
            let started = match self.start(&ctx).await {
                Ok(rx) => rx,
                Err(reason) => {
                    self.stats.start_failures.inc();
                    warn_on_air!(ctx, source = %ctx.key, "RIST input: {reason}, retrying in {delay:?}");
                    ctx.set_status(SourceStatus::Failed { reason });
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return Ok(()),
                        () = tokio::time::sleep(delay) => {}
                    }
                    delay = (delay * 2).min(MAX_BACKOFF);
                    continue;
                }
            };
            let (rx, addrs) = started;
            self.shared.listening.set(&addrs);
            self.receive(rx, &ctx).await;
            return Ok(());
        }
    }
}

impl RistSource {
    /// Creates and starts the librist context (on a blocking thread: binding and resolving
    /// host names may take a moment).
    async fn start(&self, ctx: &SourceCtx) -> Result<(RistReceiver, Vec<SocketAddr>), String> {
        let mut opts = gammity_rist::options_from_link(
            &self.input.link(),
            ctx.key.display(),
            net::interface_ipv4,
        )
        .map_err(|e| e.to_string())?;
        opts.admission = self.access.is_some() && opts.peers.iter().any(|p| p.listen);
        let addrs = listen_addrs(&opts);
        let started = tokio::task::spawn_blocking(move || RistReceiver::start(&opts));
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => Err("cancelled".into()),
            r = started => match r {
                Ok(Ok(rx)) => Ok((rx, addrs)),
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(format!("RIST start failed: {e}")),
            },
        }
    }

    /// Receives until cancelled. librist reconnects by itself; a stall only changes the
    /// status.
    async fn receive(&mut self, mut rx: RistReceiver, ctx: &SourceCtx) {
        let mut sync = LinkSync::default();
        let mut deadline = Instant::now() + self.stall;
        let mut stalled = false;
        let mut got_data = false;
        let mut senders: HashMap<PeerId, CancellationToken> = HashMap::new();
        let mut events = rx.take_events();
        let mut tick = tokio::time::interval(STATS_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => break,
                event = next_event(&mut events) => match event {
                    Some(PeerEvent::Connected { id, address, username }) => {
                        let token = CancellationToken::new();
                        if let Some(old) = senders.insert(id, token.clone()) {
                            old.cancel();
                        }
                        self.check_sender(rx.access(), id, address, username, token, ctx);
                    }
                    Some(PeerEvent::Gone { id }) => {
                        if let Some(token) = senders.remove(&id) {
                            token.cancel();
                        }
                    }
                    None => events = None,
                },
                batch = rx.recv_batch() => match batch {
                    Ok(payload) => {
                        if !got_data || stalled {
                            info_on_air!(ctx, source = %ctx.key, "RIST input receiving");
                        }
                        got_data = true;
                        stalled = false;
                        deadline = Instant::now() + self.stall;
                        ctx.set_status(SourceStatus::Running);
                        self.handle(&payload, ctx);
                    }
                    Err(e) => {
                        // The wake-up pipe failed: nothing more will arrive on this context.
                        ctx.set_status(SourceStatus::Failed { reason: e.to_string() });
                        warn_on_air!(ctx, source = %ctx.key, "RIST input stopped: {e}");
                        break;
                    }
                },
                _ = tick.tick() => sync.sync(&rx.stats(), &self.shared.transport),
                () = tokio::time::sleep_until(deadline), if !stalled => {
                    stalled = true;
                    let stats = rx.stats();
                    let refusal = self.refusal.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    let reason = if let Some(refusal) = refusal {
                        refusal
                    } else if stats.peers == 0 {
                        format!("no RIST peer connected (no data for {} s)", self.stall.as_secs())
                    } else {
                        format!("no data for {} s", self.stall.as_secs())
                    };
                    if got_data {
                        warn_on_air!(ctx, source = %ctx.key, "RIST input: {reason}");
                    }
                    ctx.set_status(SourceStatus::Failed { reason });
                }
            }
        }
        for token in senders.values() {
            token.cancel();
        }
        sync.sync(&rx.stats(), &self.shared.transport);
        rx.close().await;
    }

    /// Asks the publish access gate about a sender that connected (in a task of its own, so
    /// a slow backend does not hold up the other senders). Its data stays held back until the
    /// answer; `token` is cancelled when the sender goes away.
    fn check_sender(
        &self,
        peers: PeerAccess,
        id: PeerId,
        address: Option<SocketAddr>,
        username: Option<String>,
        token: CancellationToken,
        ctx: &SourceCtx,
    ) {
        let Some(access) = self.access.clone() else {
            return;
        };
        let mut request = AccessRequest::new(
            access.stream.clone(),
            OutputId::new(&access.input),
            AccessProtocol::RistPublish,
        );
        request.ip = address.map(|a| a.ip().to_canonical());
        request.user = username;
        let stats = Arc::clone(&self.stats);
        let refusal = Arc::clone(&self.refusal);
        let key = ctx.key.clone();
        let who = address.map_or_else(|| "unknown address".to_owned(), |a| a.to_string());
        tokio::spawn(async move {
            let decision = access.gate.decide(&request).await;
            if token.is_cancelled() {
                return;
            }
            if !decision.allow {
                let reason = decision
                    .reason
                    .unwrap_or_else(|| "access denied".to_owned());
                stats.rejected.inc();
                tracing::warn!(source = %key, "RIST sender {who} refused by the access policy: {reason}");
                *refusal.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!(
                    "sender {who} refused by the access policy: {reason}"
                ));
                peers.deny(id);
                return;
            }
            refusal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            tracing::info!(source = %key, "RIST sender {who} admitted");
            peers.admit(id);
            let (denier, ended) = (peers, token.clone());
            supervise_with(&access.gate, request, &decision, ended, move |reason| {
                tracing::warn!(source = %key, "RIST sender {who} dropped: {reason}");
                denier.deny(id);
            });
        });
    }

    fn handle(&mut self, payload: &Bytes, ctx: &SourceCtx) {
        let now = std::time::Instant::now();
        self.stats.bytes.add(payload.len() as u64);
        self.aligner.push(payload, |run| {
            let data = match run {
                Aligned::Input { offset, packets } => payload.slice(offset..offset + packets.len()),
                // Straddles two payloads (a sender that does not send whole packets).
                Aligned::Carried(bytes) => Bytes::copy_from_slice(bytes),
            };
            // Bus-sized chunks (zero-copy slices): the source bus counts chunks.
            let mut rest = data;
            while rest.len() > BUS_CHUNK {
                ctx.publish(TsChunk::new_unchecked(rest.split_to(BUS_CHUNK), now));
            }
            ctx.publish(TsChunk::new_unchecked(rest, now));
        });
        self.aligner_sync.sync(&self.aligner, &self.stats.align);
    }
}

/// The next peer event; never completes without a gate.
async fn next_event(events: &mut Option<PeerEvents>) -> Option<PeerEvent> {
    match events {
        Some(events) => events.next().await,
        None => std::future::pending().await,
    }
}

/// The local addresses the listening paths bind (unicast ones with an explicit address or
/// all IPv4 addresses).
fn listen_addrs(opts: &RistOptions) -> Vec<SocketAddr> {
    opts.peers
        .iter()
        .filter(|p| p.listen)
        .filter_map(|p| {
            let host = p.host.as_deref().unwrap_or("0.0.0.0");
            let ip = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .ok()?;
            Some(SocketAddr::new(ip, p.port))
        })
        .collect()
}

/// Copies the cumulative figures of one context into [`TransportStats`] as deltas.
#[derive(Debug, Default)]
struct LinkSync {
    last: RistStats,
}

impl LinkSync {
    fn sync(&mut self, now: &RistStats, t: &TransportStats) {
        let last = &self.last;
        t.packets.add(now.packets.saturating_sub(last.packets));
        t.missing.add(now.missing.saturating_sub(last.missing));
        t.recovered
            .add(now.recovered.saturating_sub(last.recovered));
        t.lost.add(now.lost.saturating_sub(last.lost));
        t.retransmitted
            .add(now.retransmitted.saturating_sub(last.retransmitted));
        t.peers.set(u64::from(now.peers));
        t.rtt_us.set(now.rtt_us);
        t.bitrate_bps.set(now.bitrate_bps);
        t.buffer_ms.set(now.buffer_ms);
        t.quality_centi
            .set((now.quality * 100.0).clamp(0.0, 10_000.0) as u64);
        self.last = *now;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::needless_pass_by_value)]
mod tests {
    use super::*;

    fn input(extra: serde_json::Value) -> RistInput {
        let mut base = serde_json::json!({ "id": "r", "mode": "listener", "port": 6000 });
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn keys_are_canonical_and_hide_the_secret() {
        let plain = RistFactory::new(&input(serde_json::json!({}))).unwrap();
        assert_eq!(
            plain.key().as_str(),
            "rist://@0.0.0.0:6000?profile=main&buffer=1000"
        );
        let bonded = RistFactory::new(&input(serde_json::json!({
            "profile": "simple", "peers": [{ "mode": "caller", "host": "192.0.2.4", "port": 7000 }]
        })))
        .unwrap();
        assert_eq!(
            bonded.key().as_str(),
            "rist://@0.0.0.0:6000,192.0.2.4:7000?profile=simple&buffer=1000"
        );
        let secret = RistFactory::new(&input(serde_json::json!({ "secret": "psk-1" }))).unwrap();
        assert!(!secret.key().as_str().contains("psk-1"));
        assert!(secret.key().as_str().contains(" #"));
        let same = RistFactory::new(&input(serde_json::json!({ "secret": "psk-1" }))).unwrap();
        assert_eq!(same.key(), secret.key());
        let other = RistFactory::new(&input(serde_json::json!({ "secret": "psk-2" }))).unwrap();
        assert_ne!(other.key(), secret.key());
    }

    #[test]
    fn factories_with_one_key_share_the_link_figures() {
        let a = RistFactory::new(&input(serde_json::json!({ "port": 6100 }))).unwrap();
        let b = RistFactory::new(&input(serde_json::json!({ "port": 6100 }))).unwrap();
        let (ta, tb) = (a.transport_stats().unwrap(), b.transport_stats().unwrap());
        assert!(Arc::ptr_eq(&ta, &tb));
        assert_eq!(ta.snapshot().protocol, "rist");
    }

    #[test]
    fn rejects_bad_config() {
        assert!(RistFactory::new(&input(serde_json::json!({ "mode": "caller" }))).is_err());
        assert!(
            RistFactory::new(&input(
                serde_json::json!({ "profile": "simple", "port": 6001 })
            ))
            .is_err()
        );
    }

    #[test]
    fn link_figures_are_added_as_deltas() {
        let t = TransportStats::default();
        let mut sync = LinkSync::default();
        let mut s = RistStats {
            peers: 1,
            packets: 10,
            missing: 2,
            recovered: 2,
            rtt_us: 900,
            quality: 99.5,
            ..RistStats::default()
        };
        sync.sync(&s, &t);
        s.packets = 15;
        sync.sync(&s, &t);
        // A new context starts from zero again.
        let mut sync = LinkSync::default();
        sync.sync(
            &RistStats {
                packets: 4,
                ..RistStats::default()
            },
            &t,
        );
        let snap = t.snapshot();
        assert_eq!(snap.packets, 19);
        assert_eq!(snap.missing, 2);
        assert_eq!(snap.peers, 0);
        assert_eq!(snap.rtt_us, 0);
    }
}
