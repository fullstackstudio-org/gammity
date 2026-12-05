//! SRT source (caller and listener) on the shared [`gammity_srt`] transport (AD-4).
//!
//! - Caller: connects to `host:port`, reconnects with exponential backoff (reset after a
//!   connection that delivered data) and reports the reason of the last failure in the status.
//! - Listener: binds `port` once and serves one sender at a time; a second caller is rejected
//!   during the handshake (SRT reject "overload") while a sender is connected. A caller with
//!   a wrong passphrase or mismatching encryption is rejected by libsrt and reported with a
//!   clear status; the listener keeps running.
//! - Both: a connection without data for `timeout_s` (default 5 s) is dropped.
//! - Publish access (listener): when the factory was given a [`PublishAccess`] (the engine
//!   always does), every sender that completed the handshake is checked by the
//!   [`AccessGate`] with protocol `srt_publish` (its peer address and stream id; the request's
//!   output is the input id) before a single byte of its data is read. A refused sender is
//!   disconnected; the listener keeps waiting. With re-checks (`recheck_s` of the backend) a
//!   refusal later disconnects the sender with the reason `access revoked`.
//!
//! Every wake-up takes all messages that are ready ([`SrtConnection::recv_batch`]); libsrt
//! releases them in bursts (its delivery thread), so a channel costs one wake-up per burst
//! rather than per 1316-byte message. The transport hands out a batch as one zero-copy slice
//! of its receive slab; it is published as zero-copy slices of at most 7 packets, so the
//! source bus (sized in chunks) holds as much data as before.
//!
//! Waiting a few milliseconds between reads to make the bursts larger was measured and
//! dropped: libsrt signals its delivery thread on every message read, so it saved nothing.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{SrtInput, SrtMode};
use gammity_core::access::{AccessGate, AccessProtocol, AccessRequest, supervise_with};
use gammity_core::repeat::{RetryLog, RetryNote};
use gammity_core::stats::Counter;
use gammity_core::{BondPathSnapshot, BondPathState, BondReport, BondSnapshot};
use gammity_core::{
    OutputId, Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, StreamId,
    TsChunk,
};
use gammity_srt::{
    BondMode, BondPath, PathState, RejectKind, SrtConnection, SrtEndpoint, SrtError, SrtLinkStats,
    SrtOptions, SrtRequest, SrtServer,
};
use gammity_ts::aligner::{Aligned, TsAligner};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::{AlignStats, AlignerSync, InputError, net};

/// First wait between two caller attempts.
const MIN_BACKOFF: Duration = Duration::from_millis(500);
/// Largest wait between two caller attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Seconds without data before a connection counts as stalled, when `timeout_s` is unset.
const DEFAULT_STALL_S: u32 = 5;
/// How often the link statistics are copied into [`SrtStats`].
const STATS_INTERVAL: Duration = Duration::from_secs(1);
/// Largest chunk published on the source bus: 7 packets, one SRT message.
const BUS_CHUNK: usize = 7 * gammity_ts::packet::TS_PACKET_SIZE;

/// Where the running SRT listener sources are bound, by source key. Keyed rather than kept
/// in the factory: equal keys share one running source, which may have been created by
/// another factory than the one a stream holds.
static LISTENING: LazyLock<Mutex<HashMap<SourceKey, Vec<SocketAddr>>>> =
    LazyLock::new(Mutex::default);

/// Records the bound addresses of a listener source and forgets them when dropped (the
/// listener closes with the source run, also when that is aborted).
struct ListeningGuard(SourceKey);

impl ListeningGuard {
    fn new(key: &SourceKey, addrs: &[SocketAddr]) -> Self {
        LISTENING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), addrs.to_vec());
        Self(key.clone())
    }
}

impl Drop for ListeningGuard {
    fn drop(&mut self) {
        LISTENING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// The addresses the running listener source of `key` is bound to (empty when none).
fn listening_of(key: &SourceKey) -> Vec<SocketAddr> {
    LISTENING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key)
        .cloned()
        .unwrap_or_default()
}

/// Counters of an SRT source; they survive restarts and reconnects of the source.
///
/// The link counters (`packets` to `decrypt_errors`) are summed over all connections.
#[derive(Debug, Default)]
pub struct SrtStats {
    /// Connection attempts (caller) or accepted handshakes started (listener).
    pub attempts: Counter,
    /// Connections established.
    pub connections: Counter,
    /// Established connections that ended (peer closed, timeout, stall).
    pub disconnects: Counter,
    /// Callers refused by the listener (busy, encryption mismatch, wrong passphrase).
    pub rejected: Counter,
    /// Handshakes that failed on the passphrase or on encryption settings (both modes).
    pub auth_failures: Counter,
    /// Payload bytes received.
    pub bytes: Counter,
    /// SRT data packets received, retransmissions included.
    pub packets: Counter,
    /// Data packets detected as lost (each later recovered by a retransmission or dropped).
    pub lost: Counter,
    /// Loss reports (NAK packets) sent to the sender.
    pub loss_reports: Counter,
    /// Retransmitted packets received (recovered losses).
    pub retransmitted: Counter,
    /// Packets dropped because they could not be recovered within the latency.
    pub dropped: Counter,
    /// Packets that could not be decrypted.
    pub decrypt_errors: Counter,
    /// Round-trip time of the current connection in microseconds (gauge; 0 = no connection).
    pub rtt_us: Counter,
    /// Estimated link bandwidth of the current connection in kbit/s (gauge).
    pub bandwidth_kbps: Counter,
    /// Receive rate of the current connection in kbit/s (gauge).
    pub rate_kbps: Counter,
    /// 1 while a sender is connected, else 0 (gauge).
    pub connected: Counter,
    /// TS alignment counters.
    pub align: AlignStats,
}

/// Who decides about senders publishing to a listener input.
#[derive(Debug, Clone)]
pub struct PublishAccess {
    /// The stream the input belongs to.
    pub stream: StreamId,
    /// The input id (sent as the request's output).
    pub input: String,
    /// The gate that decides.
    pub gate: AccessGate,
}

/// Creates SRT sources from an [`SrtInput`].
///
/// Keep a clone of [`SrtFactory::stats`] to read the counters.
#[derive(Debug, Clone)]
pub struct SrtFactory {
    input: SrtInput,
    endpoint: SrtEndpoint,
    /// Bonded input (`bonding` with `paths`): the mode and the per-path report.
    bond: Option<(BondMode, Arc<BondReport>)>,
    key: SourceKey,
    stats: Arc<SrtStats>,
    access: Option<PublishAccess>,
    t2mi: Option<(gammity_config::model::T2mi, Arc<gammity_core::T2miSlot>)>,
    /// The hook the address comes from (`resolve`, caller mode only).
    resolve: Option<Arc<crate::resolve::Binding>>,
}

impl SrtFactory {
    /// Validates the input and builds the factory.
    ///
    /// The passphrase is resolved on every (re)start, so a changed environment variable is
    /// picked up at the next restart.
    pub fn new(input: &SrtInput) -> Result<Self, InputError> {
        let bond = bond_of(input)?;
        // A bonded input has its addresses in `paths`; the endpoint only tells the mode.
        let endpoint = if bond.is_some() {
            match input.mode {
                SrtMode::Caller => SrtEndpoint::Caller {
                    host: String::new(),
                    port: 0,
                },
                SrtMode::Listener => SrtEndpoint::Listener { port: 0 },
            }
        } else {
            SrtEndpoint::new(input.mode, input.host.as_deref(), input.port)
                .map_err(|e| InputError::Invalid(e.to_string()))?
        };
        let hosts = std::iter::once(input.host.as_ref())
            .chain(input.paths.iter().map(|p| p.host.as_ref()))
            .flatten();
        if input.mode == SrtMode::Listener {
            for host in hosts {
                if host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<IpAddr>()
                    .is_err()
                {
                    return Err(InputError::Invalid(
                        "SRT listener `host` must be a local IP address".into(),
                    ));
                }
            }
        }
        if let Some(len) = input.pbkeylen {
            if !matches!(len, 16 | 24 | 32) {
                return Err(InputError::Invalid("pbkeylen must be 16, 24 or 32".into()));
            }
            if input.passphrase.is_none() {
                return Err(InputError::Invalid("pbkeylen needs a passphrase".into()));
            }
        }
        if let Some(literal) = input.passphrase.as_ref().and_then(|p| p.literal())
            && !(10..=79).contains(&literal.len())
        {
            return Err(InputError::Invalid(
                "SRT passphrase must be 10 to 79 bytes long".into(),
            ));
        }
        Ok(Self {
            key: key_of(input, &endpoint),
            endpoint,
            bond: bond.map(|mode| (mode, Arc::new(BondReport::default()))),
            input: input.clone(),
            stats: Arc::new(SrtStats::default()),
            access: None,
            t2mi: input.t2mi.map(|t| (t, gammity_core::T2miSlot::new())),
            resolve: None,
        })
    }

    /// Binds a caller to the `resolve` hook of its input: every connection attempt asks
    /// `binding` for the address, stream id and passphrase first.
    pub(crate) fn bind(mut self, binding: Arc<crate::resolve::Binding>) -> Self {
        if let (Some(r), SrtEndpoint::Caller { .. }) = (&self.input.resolve, &self.endpoint) {
            self.key = SourceKey::public(format!(
                "{}{}",
                self.key.as_str(),
                crate::resolve::key_suffix(r)
            ));
            self.resolve = Some(binding);
        }
        self
    }

    /// Lets `access` decide about senders (listener mode); without it every sender that
    /// passes the handshake is accepted.
    #[must_use]
    pub fn with_publish_access(mut self, access: PublishAccess) -> Self {
        self.access = Some(access);
        self
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<SrtStats> {
        Arc::clone(&self.stats)
    }
}

/// Key such as `srt://example.net:9000?mode=caller` or `srt://0.0.0.0:9000?mode=listener`,
/// plus a hash of everything else that changes the session. Passphrase and stream id may be
/// credentials, so only a keyed hash ([`crate::secret_hasher`]) of their raw (unresolved)
/// values goes into the key.
fn key_of(input: &SrtInput, endpoint: &SrtEndpoint) -> SourceKey {
    let mut key = match (input.bonding, endpoint) {
        (Some(bonding), _) => {
            let mode = match input.mode {
                SrtMode::Caller => "caller",
                SrtMode::Listener => "listener",
            };
            let paths: Vec<String> = input
                .paths
                .iter()
                .map(|p| {
                    let mut s = p.address();
                    if let Some(iface) = &p.interface {
                        s.push('%');
                        s.push_str(&net::normalise_interface(iface));
                    }
                    if let Some(w) = p.weight {
                        s.push_str(&format!("/{w}"));
                    }
                    s
                })
                .collect();
            format!(
                "srt://{}?mode={mode}&bonding={}",
                paths.join(","),
                BondMode::from(bonding).as_str()
            )
        }
        (None, endpoint) => single_key(input, endpoint),
    };
    if let Some(iface) = &input.interface {
        key.push_str("&iface=");
        key.push_str(&net::normalise_interface(iface));
    }
    key.push_str(&format!("&latency={}", input.latency_ms));
    if let Some(t2mi) = &input.t2mi {
        key.push_str(&format!("&t2mi={}", t2mi.key()));
    }
    if input.guard.is_some() {
        // A guarded input never shares a source with an unguarded one.
        key.push_str("&guarded");
    }
    let mut hasher = crate::secret_hasher();
    let mut custom = false;
    if let Some(p) = &input.passphrase {
        p.raw().hash(&mut hasher);
        input.pbkeylen.hash(&mut hasher);
        custom = true;
    }
    if let Some(sid) = &input.streamid {
        sid.hash(&mut hasher);
        custom = true;
    }
    if custom {
        key.push_str(&format!(" #{:016x}", hasher.finish()));
    }
    // Addresses and options only; the secrets are behind a keyed hash.
    SourceKey::public(key)
}

/// The address part of the key of an input that is not bonded.
fn single_key(input: &SrtInput, endpoint: &SrtEndpoint) -> String {
    match endpoint {
        SrtEndpoint::Caller { .. } => format!(
            "srt://{}?mode=caller",
            endpoint.remote().unwrap_or_default()
        ),
        SrtEndpoint::Listener { port } => {
            let host = input.host.as_deref().unwrap_or("0.0.0.0");
            let host = host.trim_start_matches('[').trim_end_matches(']');
            let addr = match host.parse::<IpAddr>() {
                Ok(ip) => std::net::SocketAddr::new(ip, *port).to_string(),
                Err(_) => format!("{host}:{port}"),
            };
            format!("srt://{addr}?mode=listener")
        }
    }
}

/// The bonding mode of `input`, checked against its paths.
fn bond_of(input: &SrtInput) -> Result<Option<BondMode>, InputError> {
    match (input.bonding, input.paths.is_empty()) {
        (None, true) => Ok(None),
        (None, false) => Err(InputError::Invalid("SRT `paths` need `bonding`".into())),
        (Some(_), true) => Err(InputError::Invalid(
            "SRT bonding needs `paths` (at least two)".into(),
        )),
        (Some(mode), false) => {
            if input.paths.iter().any(|p| p.port == 0) {
                return Err(InputError::Invalid("every SRT path needs a port".into()));
            }
            if input.mode == SrtMode::Caller && input.paths.iter().any(|p| p.host.is_none()) {
                return Err(InputError::Invalid(
                    "every SRT path of a caller needs a host".into(),
                ));
            }
            Ok(Some(mode.into()))
        }
    }
}

/// The paths of a bonded input with their local addresses resolved: a caller path leaves from
/// the address of its `interface`; a listener path listens on its `host`, else on the
/// addresses of its `interface` (see `ip_version`), else on all IPv4 addresses.
fn bond_paths(input: &SrtInput) -> Result<Vec<BondPath>, SourceError> {
    input
        .paths
        .iter()
        .map(|p| {
            let mut local_scope = 0;
            let local_ips = match (input.mode, &p.host, &p.interface) {
                (SrtMode::Listener, Some(host), _) => {
                    let host = host.trim_start_matches('[').trim_end_matches(']');
                    vec![host.parse().map_err(|_| {
                        SourceError::Other(format!("invalid listener address `{host}`"))
                    })?]
                }
                (SrtMode::Listener, None, Some(iface)) => match iface.parse::<IpAddr>() {
                    Ok(ip) => vec![ip],
                    Err(_) => {
                        let found = gammity_srt::interface_listen_addrs(
                            iface,
                            input.ip_version.unwrap_or_default(),
                            input.link_local,
                        )
                        .map_err(|e| SourceError::Other(e.to_string()))?;
                        local_scope = found.scope;
                        found.ips
                    }
                },
                (SrtMode::Caller, _, Some(iface)) => match iface.parse::<IpAddr>() {
                    Ok(ip) => vec![ip],
                    Err(_) => vec![IpAddr::V4(net::interface_ipv4(iface)?)],
                },
                _ => Vec::new(),
            };
            Ok(BondPath {
                host: p.host.clone(),
                port: p.port,
                local_ips,
                local_scope,
                weight: p.weight.unwrap_or(0),
            })
        })
        .collect()
}

impl SourceFactory for SrtFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        let mut opts =
            SrtOptions::from_input(&self.input).map_err(|e| SourceError::Other(e.to_string()))?;
        let bond = match &self.bond {
            Some((mode, report)) => Some(Bond {
                mode: *mode,
                paths: bond_paths(&self.input)?,
                config: self.input.paths.clone(),
                report: Arc::clone(report),
            }),
            None => {
                let (ips, scope) = listen_ips(&self.input)?;
                if ips.is_empty() {
                    opts.local_ip = local_ip(&self.input)?;
                }
                opts.listen_ips = ips;
                opts.listen_scope = scope;
                None
            }
        };
        Ok(Box::new(SrtSource {
            endpoint: self.endpoint.clone(),
            bond,
            opts,
            stall: Duration::from_secs(u64::from(
                self.input.timeout_s.unwrap_or(DEFAULT_STALL_S).max(1),
            )),
            stats: Arc::clone(&self.stats),
            aligner: TsAligner::new(),
            aligner_sync: AlignerSync::default(),
            access: self.access.clone(),
            t2mi: self
                .t2mi
                .as_ref()
                .map(|(t, slot)| gammity_core::T2miStage::new(t.pid, t.plp, Arc::clone(slot))),
            trust: self
                .input
                .guard
                .as_ref()
                .map(|g| gammity_core::HostTrust::new(&g.allowed_hosts)),
            resolve: self
                .resolve
                .as_ref()
                .map(|b| crate::resolve::CallerResolving::new(Arc::clone(b))),
        }))
    }

    fn t2mi_slot(&self) -> Option<Arc<gammity_core::T2miSlot>> {
        self.t2mi.as_ref().map(|(_, slot)| Arc::clone(slot))
    }

    fn listening(&self) -> Vec<SocketAddr> {
        listening_of(&self.key)
    }

    fn resolve_report(&self) -> Option<Arc<gammity_core::ResolveReport>> {
        self.resolve.as_ref().map(|b| b.report())
    }

    fn bond_report(&self) -> Option<Arc<BondReport>> {
        self.bond.as_ref().map(|(_, report)| Arc::clone(report))
    }
}

/// The remote address and options of the next attempt of a bound caller: `None` for the
/// configured ones. Only an address the target's guard allows is used. `Err` is why there is
/// no address.
async fn resolved_target(
    configured: &SrtOptions,
    outcome: gammity_core::ResolveOutcome,
) -> Result<Option<(String, SrtOptions)>, String> {
    use gammity_core::ResolveOutcome;
    let t = match outcome {
        ResolveOutcome::Configured => return Ok(None),
        ResolveOutcome::Unavailable { reason } => return Err(reason),
        ResolveOutcome::Resolved(t) => t,
    };
    let invalid = || "the hook gave an invalid address".to_owned();
    let rest = t.url.strip_prefix("srt://").ok_or_else(invalid)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = authority.rsplit_once(':').ok_or_else(invalid)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port: u16 = port.parse().map_err(|_| invalid())?;
    let addrs = crate::resolve::allowed_addrs(host, port, t.guard).await?;
    let remote = addrs[0].to_string();
    let mut opts = configured.clone();
    if !t.use_configured_credentials {
        opts.passphrase = None;
        opts.streamid = None;
    }
    if let Some(sid) = &t.credentials.streamid {
        opts.streamid = Some(sid.clone());
    }
    if let Some(p) = &t.credentials.passphrase {
        opts.passphrase = Some(
            gammity_srt::SrtPassphrase::new(p.clone())
                .map_err(|_| "the hook gave a passphrase that is not 10 to 79 bytes long")?,
        );
    }
    Ok(Some((remote, opts)))
}

/// Local address to bind: the listener's `host`, else the address of `interface`.
fn local_ip(input: &SrtInput) -> Result<Option<IpAddr>, SourceError> {
    if input.mode == gammity_config::model::SrtMode::Listener
        && let Some(host) = &input.host
    {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        return host
            .parse()
            .map(Some)
            .map_err(|_| SourceError::Other(format!("invalid listener address `{host}`")));
    }
    match &input.interface {
        Some(iface) => match iface.parse::<IpAddr>() {
            Ok(ip) => Ok(Some(ip)),
            Err(_) => Ok(Some(IpAddr::V4(net::interface_ipv4(iface)?))),
        },
        None => Ok(None),
    }
}

/// A listener with `interface: <name>` and no `host` binds every address of the interface
/// that `ip_version` asks for (default: its IPv4 addresses, as Astra does), with the scope id
/// of the interface for link-local ones; an IP address in `interface` or `host` pins one
/// address.
fn listen_ips(input: &SrtInput) -> Result<(Vec<IpAddr>, u32), SourceError> {
    match &input.interface {
        Some(iface)
            if input.mode == gammity_config::model::SrtMode::Listener
                && input.host.is_none()
                && iface.parse::<IpAddr>().is_err() =>
        {
            gammity_srt::interface_listen_addrs(
                iface,
                input.ip_version.unwrap_or_default(),
                input.link_local,
            )
            .map(|f| (f.ips, f.scope))
            .map_err(|e| SourceError::Other(e.to_string()))
        }
        _ => Ok((Vec::new(), 0)),
    }
}

struct SrtSource {
    endpoint: SrtEndpoint,
    /// Set for a bonded input.
    bond: Option<Bond>,
    opts: SrtOptions,
    stall: Duration,
    stats: Arc<SrtStats>,
    aligner: TsAligner,
    aligner_sync: AlignerSync,
    access: Option<PublishAccess>,
    /// Decapsulates T2-MI before publishing; `None` without a `t2mi` setting.
    t2mi: Option<gammity_core::T2miStage>,
    resolve: Option<crate::resolve::CallerResolving>,
    /// The input's own `guard` (an input a provisioning hook wrote), per host.
    trust: Option<gammity_core::HostTrust>,
}

/// A bonded input: its mode, its paths and where their state goes.
struct Bond {
    mode: BondMode,
    paths: Vec<BondPath>,
    config: Vec<gammity_config::model::SrtPath>,
    report: Arc<BondReport>,
}

impl Bond {
    /// The paths of this input in the order of the config, `conn` its connection (`None`
    /// while not connected).
    fn snapshot(&self, conn: Option<&SrtConnection>) -> BondSnapshot {
        let links = conn.map_or_else(Vec::new, |c| {
            gammity_srt::links_by_path(c.paths(), self.config.len())
        });
        let paths = self
            .config
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let link = links.get(i).and_then(Option::as_ref);
                BondPathSnapshot {
                    address: p.address(),
                    interface: p.interface.clone(),
                    state: link.map_or(BondPathState::Down, |l| path_state(l.state)),
                    peer: link.and_then(|l| l.peer).map(|a| a.to_string()),
                    rtt_us: link
                        .and_then(|l| l.link.rtt)
                        .map(|d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
                    rate_kbps: link.map_or(0, |l| l.link.rx_rate_kbps),
                    packets: link.map_or(0, |l| l.link.rx_packets),
                    lost: link.map_or(0, |l| l.link.rx_lost),
                    retransmitted: link.map_or(0, |l| l.link.rx_retransmitted),
                    dropped: link.map_or(0, |l| l.link.rx_dropped),
                    bytes: link.map_or(0, |l| l.link.rx_bytes),
                }
            })
            .collect();
        BondSnapshot {
            mode: self.mode.as_str(),
            paths,
        }
    }

    fn report(&self, conn: Option<&SrtConnection>) -> BondSnapshot {
        let snap = self.snapshot(conn);
        self.report.set(snap.clone());
        snap
    }
}

fn path_state(s: PathState) -> BondPathState {
    match s {
        PathState::Active => BondPathState::Active,
        PathState::Standby => BondPathState::Standby,
        PathState::Connecting => BondPathState::Connecting,
        PathState::Broken => BondPathState::Broken,
    }
}

/// How one connection ended.
enum Ended {
    Cancelled,
    /// `got_data` tells whether the connection delivered anything (resets the backoff).
    Lost {
        reason: String,
        got_data: bool,
    },
    /// The listener task died; the source must restart (and bind again).
    ListenerGone,
}

#[async_trait]
impl Source for SrtSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        match self.endpoint.clone() {
            SrtEndpoint::Caller { .. } => self.run_caller(&ctx).await,
            SrtEndpoint::Listener { port } => self.run_listener(port, &ctx).await,
        }
    }
}

impl SrtSource {
    async fn run_caller(&mut self, ctx: &SourceCtx) -> Result<(), SourceError> {
        let remote = match &self.bond {
            Some(bond) => bond
                .config
                .iter()
                .map(gammity_config::model::SrtPath::address)
                .collect::<Vec<_>>()
                .join(" + "),
            None => self.endpoint.remote().unwrap_or_default(),
        };
        let mut delay = MIN_BACKOFF;
        let mut retry_log = RetryLog::new();
        loop {
            ctx.set_status(SourceStatus::Connecting);
            self.stats.attempts.inc();
            if let Some(bond) = &self.bond {
                bond.report(None);
            }
            let target = match self.resolve.as_mut() {
                None => Ok(None),
                Some(r) => match r.next(&ctx.cancel).await {
                    None => return Ok(()),
                    Some(outcome) => resolved_target(&self.opts, outcome).await,
                },
            };
            // The configured address of a guarded single-path caller: only the addresses its
            // guard allows, resolved at every attempt.
            let target = match (target, &self.trust, &self.bond, &self.endpoint) {
                (Ok(None), Some(trust), None, SrtEndpoint::Caller { host, port }) => {
                    let host = host.trim_start_matches('[').trim_end_matches(']');
                    crate::resolve::allowed_addrs(host, *port, trust.guard_for(host))
                        .await
                        .map(|addrs| Some((addrs[0].to_string(), self.opts.clone())))
                }
                (target, ..) => target,
            };
            let attempt = match &target {
                Err(reason) => Err(SrtError::Io(reason.clone())),
                Ok(target) => {
                    let (remote_now, opts_now) = match target {
                        Some((r, o)) => (r.as_str(), o),
                        None => (remote.as_str(), &self.opts),
                    };
                    // A bonded input connects over its configured paths; a resolved address
                    // only applies to a single-path caller.
                    let connect = async {
                        match &self.bond {
                            Some(bond) => {
                                gammity_srt::connect_bonded(bond.mode, &bond.paths, &self.opts)
                                    .await
                            }
                            None => gammity_srt::connect(remote_now, opts_now).await,
                        }
                    };
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return Ok(()),
                        r = connect => r,
                    }
                }
            };
            let mut refused = matches!(&attempt, Err(SrtError::Rejected(_)));
            let mut delivered = false;
            let reason = match attempt {
                Ok(conn) => {
                    info_on_air!(ctx, source = %ctx.key, "SRT connected to {}", conn.peer());
                    match self.receive(conn, None, None, ctx).await {
                        Ended::Cancelled => return Ok(()),
                        // Only reported when `receive` was given a listener.
                        Ended::ListenerGone => "listener gone".to_owned(),
                        Ended::Lost { reason, got_data } => {
                            if got_data {
                                delay = MIN_BACKOFF;
                                retry_log.recovered();
                            }
                            delivered = got_data;
                            reason
                        }
                    }
                }
                Err(e) => {
                    if matches!(&e, SrtError::Rejected(kind) if kind.is_auth()) {
                        self.stats.auth_failures.inc();
                        refused = true;
                    }
                    e.to_string()
                }
            };
            if let Some(r) = self.resolve.as_mut() {
                // A refused handshake: no status of its own.
                r.ended(delivered, refused.then_some(0));
            }
            match retry_log.failed(ctx.on_air(), std::time::Instant::now()) {
                RetryNote::Lost => {
                    tracing::warn!(source = %ctx.key, "SRT input to {remote} lost ({reason}), retrying in {delay:?}");
                }
                RetryNote::Summary { attempts } => {
                    tracing::warn!(source = %ctx.key, "SRT input to {remote} still retrying ({reason}): {attempts} more failed attempts, retrying in {delay:?}");
                }
                RetryNote::Quiet => {
                    tracing::debug!(source = %ctx.key, "SRT input to {remote} unavailable ({reason}), retrying in {delay:?}");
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

    async fn run_listener(&mut self, port: u16, ctx: &SourceCtx) -> Result<(), SourceError> {
        ctx.set_status(SourceStatus::Connecting);
        // One sender at a time: libsrt refuses further callers during the handshake.
        let bound = match &self.bond {
            Some(bond) => {
                bond.report(None);
                SrtServer::bind_bonded(bond.mode, &bond.paths, &self.opts, Some(1), None, None)
                    .await
            }
            None => SrtServer::bind(port, &self.opts, Some(1)).await,
        };
        let mut server = bound.map_err(|e| {
            SourceError::Other(format!("cannot listen on SRT port {}: {e}", self.ports()))
        })?;
        let bound: Vec<String> = server
            .local_addrs()
            .iter()
            .map(ToString::to_string)
            .collect();
        tracing::info!(source = %ctx.key, "SRT listening on {}", bound.join(", "));
        let _listening = ListeningGuard::new(&ctx.key, server.local_addrs());
        loop {
            let request = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                r = server.next_request() => r,
            };
            let Some(request) = request else {
                return Err(SourceError::Other("SRT listener stopped".into()));
            };
            let peer = request.peer();
            self.stats.attempts.inc();
            let accepted = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                r = request.accept() => r,
            };
            let reason = match accepted {
                Ok(conn) => {
                    let Some(admitted) = self.check_publisher(&conn, ctx).await else {
                        return Ok(());
                    };
                    match admitted {
                        Err(reason) => {
                            self.stats.rejected.inc();
                            conn.close().await;
                            format!("sender {peer} refused by the access policy: {reason}")
                        }
                        Ok(revoked) => {
                            info_on_air!(ctx, source = %ctx.key, "SRT sender {peer} connected");
                            let ended = self
                                .receive(conn, Some(&mut server), revoked.as_ref(), ctx)
                                .await;
                            if let Some(revoked) = &revoked {
                                // Ends the re-check task.
                                revoked.cancel();
                            }
                            match ended {
                                Ended::Cancelled => return Ok(()),
                                Ended::ListenerGone => {
                                    return Err(SourceError::Other("SRT listener stopped".into()));
                                }
                                Ended::Lost { reason, .. } => format!("sender {peer}: {reason}"),
                            }
                        }
                    }
                }
                Err(SrtError::Rejected(kind)) => {
                    self.stats.rejected.inc();
                    if kind.is_auth() {
                        self.stats.auth_failures.inc();
                    }
                    format!("rejected caller {peer}: {kind}")
                }
                Err(e) => format!("handshake with {peer} failed: {e}"),
            };
            warn_on_air!(ctx, source = %ctx.key, "SRT input on port {}: {reason}", self.ports());
            // The listener keeps waiting; the status tells why there is no sender.
            ctx.set_status(SourceStatus::Failed { reason });
        }
    }

    /// The listening port, or the ports of every path of a bonded listener.
    fn ports(&self) -> String {
        match (&self.bond, &self.endpoint) {
            (Some(bond), _) => bond
                .paths
                .iter()
                .map(|p| p.port.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            (None, SrtEndpoint::Listener { port }) => port.to_string(),
            (None, SrtEndpoint::Caller { port, .. }) => port.to_string(),
        }
    }

    /// Asks the publish access gate about a sender (when there is one). `None` when the
    /// source was cancelled meanwhile; `Some(Err(reason))` for a refused sender;
    /// `Some(Ok(revoked))` for an admitted one, where `revoked` (when re-checks run) is
    /// cancelled once a re-check refuses it.
    async fn check_publisher(
        &self,
        conn: &SrtConnection,
        ctx: &SourceCtx,
    ) -> Option<Result<Option<CancellationToken>, String>> {
        let Some(access) = &self.access else {
            return Some(Ok(None));
        };
        let mut request = AccessRequest::new(
            access.stream.clone(),
            OutputId::new(&access.input),
            AccessProtocol::SrtPublish,
        )
        .with_srt_streamid(conn.stream_id());
        request.ip = Some(conn.peer().ip().to_canonical());
        let decision = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return None,
            d = access.gate.decide(&request) => d,
        };
        if !decision.allow {
            return Some(Err(decision
                .reason
                .unwrap_or_else(|| "access denied".to_owned())));
        }
        if decision.recheck.is_none() && decision.max_duration.is_none() {
            return Some(Ok(None));
        }
        let revoked = CancellationToken::new();
        let closer = revoked.clone();
        supervise_with(
            &access.gate,
            request,
            &decision,
            revoked.clone(),
            move |_reason| closer.cancel(),
        );
        Some(Ok(Some(revoked)))
    }

    /// Receives from one connection until it ends. In listener mode `server` is polled too,
    /// so that further callers are rejected while this sender is connected. A cancelled
    /// `revoked` ends the connection (publish access revoked or expired).
    async fn receive(
        &mut self,
        mut conn: SrtConnection,
        mut server: Option<&mut SrtServer>,
        revoked: Option<&CancellationToken>,
        ctx: &SourceCtx,
    ) -> Ended {
        self.stats.connections.inc();
        self.stats.connected.set(1);
        ctx.set_status(SourceStatus::Running);
        let mut got_data = false;
        let mut link = LinkSync::default();
        let mut deadline = Instant::now() + self.stall;
        let mut tick = tokio::time::interval(STATS_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

        let ended = loop {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => break Ended::Cancelled,
                () = cancelled(revoked) => break Ended::Lost { reason: "access ended by the access policy".into(), got_data },
                data = conn.recv_batch() => match data {
                    Some(payload) => {
                        got_data = true;
                        deadline = Instant::now() + self.stall;
                        self.handle(&payload, ctx);
                    }
                    None => break Ended::Lost { reason: "connection closed".into(), got_data },
                },
                request = next_request(&mut server) => match request {
                    Some(request) => self.reject_busy(request, ctx).await,
                    None => break Ended::ListenerGone,
                },
                _ = tick.tick() => {
                    link.sync(conn.stats(), &self.stats);
                    self.sync_bond(&conn);
                }
                () = tokio::time::sleep_until(deadline) => {
                    break Ended::Lost {
                        reason: format!("no data for {} s", self.stall.as_secs()),
                        got_data,
                    };
                }
            }
        };
        link.sync(conn.stats(), &self.stats);
        if let Some(bond) = &self.bond {
            bond.report(None);
        }
        self.stats.connected.set(0);
        self.stats.rtt_us.set(0);
        self.stats.bandwidth_kbps.set(0);
        self.stats.rate_kbps.set(0);
        if !matches!(ended, Ended::Cancelled) {
            self.stats.disconnects.inc();
        }
        conn.close().await;
        ended
    }

    /// Writes the per-path report of a bonded input; the link gauges then follow the paths
    /// that carry (the group's own figures have no round-trip time).
    fn sync_bond(&self, conn: &SrtConnection) {
        let Some(bond) = &self.bond else { return };
        let snap = bond.report(Some(conn));
        let carrying = snap
            .paths
            .iter()
            .filter(|p| p.state == BondPathState::Active);
        if let Some(rtt) = carrying.clone().filter_map(|p| p.rtt_us).min() {
            self.stats.rtt_us.set(rtt);
        }
        self.stats
            .rate_kbps
            .set(carrying.map(|p| p.rate_kbps).max().unwrap_or(0));
    }

    /// Handles a further caller while a sender is connected. libsrt normally refuses it in
    /// the handshake already (listener limit 1); this counts and logs it either way.
    async fn reject_busy(&self, request: SrtRequest, ctx: &SourceCtx) {
        let kind = request.check().err().unwrap_or(RejectKind::Busy);
        if kind.is_auth() {
            self.stats.auth_failures.inc();
        }
        warn_on_air!(ctx, source = %ctx.key, "SRT caller {} rejected: {kind} (a sender is already connected)", request.peer());
        self.stats.rejected.inc();
        request.reject(kind).await;
    }

    fn handle(&mut self, payload: &Bytes, ctx: &SourceCtx) {
        let now = std::time::Instant::now();
        self.stats.bytes.add(payload.len() as u64);
        let t2mi = &mut self.t2mi;
        self.aligner.push(payload, |run| {
            if let Some(stage) = t2mi {
                stage.push_chunks(run.packets(), |inner| {
                    ctx.publish(TsChunk::new_unchecked(inner, now));
                });
                return;
            }
            let data = match run {
                Aligned::Input { offset, packets } => payload.slice(offset..offset + packets.len()),
                // Straddles two messages (a sender that does not send whole packets).
                Aligned::Carried(bytes) => Bytes::copy_from_slice(bytes),
            };
            // Bus-sized chunks (zero-copy slices): the source bus counts chunks, so larger
            // ones would make its ring hold (and keep in memory) far more data.
            let mut rest = data;
            while rest.len() > BUS_CHUNK {
                ctx.publish(TsChunk::new_unchecked(rest.split_to(BUS_CHUNK), now));
            }
            ctx.publish(TsChunk::new_unchecked(rest, now));
        });
        self.aligner_sync.sync(&self.aligner, &self.stats.align);
    }
}

/// Waits until `token` is cancelled, or forever without one.
async fn cancelled(token: Option<&CancellationToken>) {
    match token {
        Some(token) => token.cancelled().await,
        None => std::future::pending().await,
    }
}

/// Waits for the next caller on the listener, or forever in caller mode.
async fn next_request(server: &mut Option<&mut SrtServer>) -> Option<SrtRequest> {
    match server {
        Some(server) => server.next_request().await,
        None => std::future::pending().await,
    }
}

/// Copies the cumulative link statistics of one connection into [`SrtStats`] as deltas.
#[derive(Debug, Default)]
struct LinkSync {
    last: SrtLinkStats,
}

impl LinkSync {
    fn sync(&mut self, now: Option<SrtLinkStats>, stats: &SrtStats) {
        let Some(now) = now else { return };
        let last = &self.last;
        stats
            .packets
            .add(now.rx_packets.saturating_sub(last.rx_packets));
        stats.lost.add(now.rx_lost.saturating_sub(last.rx_lost));
        stats
            .loss_reports
            .add(now.rx_loss_reports.saturating_sub(last.rx_loss_reports));
        stats
            .retransmitted
            .add(now.rx_retransmitted.saturating_sub(last.rx_retransmitted));
        stats
            .dropped
            .add(now.rx_dropped.saturating_sub(last.rx_dropped));
        stats
            .decrypt_errors
            .add(now.rx_decrypt_errors.saturating_sub(last.rx_decrypt_errors));
        stats.rtt_us.set(
            now.rtt
                .map_or(0, |rtt| u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX)),
        );
        stats.bandwidth_kbps.set(now.bandwidth_kbps);
        stats.rate_kbps.set(now.rx_rate_kbps);
        self.last = now;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::needless_pass_by_value)]
mod tests {
    use super::*;

    fn input(extra: serde_json::Value) -> SrtInput {
        let mut base = serde_json::json!({ "id": "s", "port": 9000 });
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn keys_are_canonical_and_hide_credentials() {
        let caller = SrtFactory::new(&input(serde_json::json!({
            "mode": "caller", "host": "example.net"
        })))
        .unwrap();
        assert_eq!(
            caller.key().as_str(),
            "srt://example.net:9000?mode=caller&latency=120"
        );

        let listener = SrtFactory::new(&input(serde_json::json!({ "mode": "listener" }))).unwrap();
        assert_eq!(
            listener.key().as_str(),
            "srt://0.0.0.0:9000?mode=listener&latency=120"
        );

        let secret = SrtFactory::new(&input(serde_json::json!({
            "mode": "listener", "host": "::1", "passphrase": "0123456789ab", "streamid": "x"
        })))
        .unwrap();
        let key = secret.key();
        assert!(
            key.as_str()
                .starts_with("srt://[::1]:9000?mode=listener&latency=120 #")
        );
        assert!(!key.as_str().contains("0123456789ab"));

        // The hash is keyed per process: equal secrets share a source, different ones do
        // not, and the token is not the unkeyed (offline brute-forceable) DefaultHasher one.
        let same = SrtFactory::new(&input(serde_json::json!({
            "mode": "listener", "host": "::1", "passphrase": "0123456789ab", "streamid": "x"
        })))
        .unwrap();
        assert_eq!(same.key(), key);
        let other = SrtFactory::new(&input(serde_json::json!({
            "mode": "listener", "host": "::1", "passphrase": "0123456789ac", "streamid": "x"
        })))
        .unwrap();
        assert_ne!(other.key(), key);
        let mut unkeyed = std::hash::DefaultHasher::new();
        gammity_config::Secret::new("0123456789ab")
            .raw()
            .hash(&mut unkeyed);
        None::<u8>.hash(&mut unkeyed);
        "x".to_owned().hash(&mut unkeyed);
        assert!(
            !key.as_str()
                .ends_with(&format!("{:016x}", unkeyed.finish()))
        );
    }

    #[test]
    fn bonded_inputs_have_every_path_in_their_key() {
        let bonded = |mode: &str| {
            let mut i = input(serde_json::json!({
                "mode": mode, "bonding": "backup",
                "paths": [
                    { "host": "10.0.0.1", "port": 9000, "weight": 10 },
                    { "host": "10.0.1.1", "port": 9001, "interface": "eth1" }
                ]
            }));
            i.port = 0;
            i
        };
        let caller = SrtFactory::new(&bonded("caller")).unwrap();
        assert_eq!(
            caller.key().as_str(),
            "srt://10.0.0.1:9000/10,10.0.1.1:9001%eth1?mode=caller&bonding=backup&latency=120"
        );
        assert!(caller.bond_report().is_some());
        let listener = SrtFactory::new(&bonded("listener")).unwrap();
        assert!(
            listener
                .key()
                .as_str()
                .contains("mode=listener&bonding=backup")
        );
        // Plain inputs have no bonding report.
        let plain = SrtFactory::new(&input(serde_json::json!({ "mode": "listener" }))).unwrap();
        assert!(plain.bond_report().is_none());
        // Paths need bonding, bonding needs paths.
        let mut no_mode = bonded("caller");
        no_mode.bonding = None;
        assert!(SrtFactory::new(&no_mode).is_err());
        let mut no_paths =
            input(serde_json::json!({ "mode": "caller", "host": "a", "bonding": "broadcast" }));
        no_paths.paths.clear();
        assert!(SrtFactory::new(&no_paths).is_err());
    }

    #[test]
    fn rejects_bad_config() {
        assert!(SrtFactory::new(&input(serde_json::json!({ "mode": "caller" }))).is_err());
        assert!(
            SrtFactory::new(&input(serde_json::json!({
                "mode": "listener", "host": "not-an-ip"
            })))
            .is_err()
        );
        assert!(
            SrtFactory::new(&input(serde_json::json!({
                "mode": "listener", "pbkeylen": 16
            })))
            .is_err()
        );
        assert!(
            SrtFactory::new(&input(serde_json::json!({
                "mode": "listener", "passphrase": "short"
            })))
            .is_err()
        );
    }
}
