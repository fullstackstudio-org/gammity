//! SRT output (caller and listener) on the shared [`gammity_srt`] transport (AD-4, libsrt).
//!
//! - Caller: connects to `host:port` and pushes the stream; reconnects with exponential
//!   backoff (reset after a connection that carried data) and reports why in the status.
//! - Listener: binds `port` and serves up to `max_clients` callers at the same time. Every
//!   caller is a session in the [`SessionRegistry`] (peer address, stream id in place of a
//!   user agent), so it shows up in the API and can be closed by an administrator. Callers
//!   beyond the limit are refused during the handshake (SRT reject "overload").
//! - Access: every caller that completed the handshake is checked by the
//!   [`gammity_core::AccessGate`] of the session registry (protocol `srt`, with its peer
//!   address and stream id). libsrt's listen callback never waits for that decision: the
//!   caller's connection is accepted at the SRT level and held *pending* (it receives no data)
//!   while the decision runs in a task of its own, so neither the handshake thread nor the
//!   other peers wait for an access backend. A cached decision is there at once; otherwise
//!   the backend answers (or its `timeout_ms` expires and `on_error` applies). A refused
//!   caller is disconnected. At most [`MAX_PENDING`] callers wait for a decision at a time;
//!   further ones are disconnected right away.
//! - Track selection: a caller may ask for some of the programme's streams through its stream
//!   id ([`streamid_selection`]: `#!::r=live,tracks=v1a2,alang=nld` or the plain
//!   `tracks=v1a2&alang=nld`, with the syntax of [`crate::tracks`]). The selection counts over
//!   the programme this output sends (after its own `filter`). A malformed selection is refused
//!   during the handshake with reject code 1400 (bad request); it is never ignored. A caller with
//!   a selection reads the stream through its own component filter state (PAT and PMT rewritten,
//!   continuity counters of the passing streams kept), from the next PAT and PMT on; callers
//!   without one get the shared chunks as they are.
//! - Shared port (`shared: true`): the output binds nothing; it registers its name on the
//!   [`SrtSharedPort`] of the process, which routes callers to it by their stream id (see
//!   [`crate::srt_shared`]). From there a caller is handled as one of its own listener.
//! - One bus chunk (at most 7 packets, 1316 bytes) is one SRT message. Sending never waits:
//!   when libsrt's send buffer of a peer is full the chunk is dropped for that peer and
//!   counted. A peer that keeps falling behind (3 lag episodes within 10 s, or a full buffer
//!   for 5 s; datapath rule 5) is disconnected with the reason `slow_consumer`; the other
//!   peers are not affected. A peer that stops answering is dropped by libsrt after the
//!   peer idle timeout (5 s).
//! - Notice stream (`on_limit: "notice"` of the per-viewer limit): a caller admitted with such a
//!   limit runs its chunks through a [`SourceSwitch`] of its own (only these callers pay that
//!   copy; with a track selection the switch comes after the filter). When the limit picks its
//!   session, the caller leaves the shared fan-out: a task of its own sends the notice stream
//!   ([`crate::notice::switch`]) on the same SRT connection, with continuity counters, PAT/PMT
//!   versions and the PCR/PTS/DTS timeline continued, until the notice ends (`notice_s`), and
//!   then disconnects it. The notice stream is sent whole: a track selection of the caller
//!   counted over the programme it asked for, not over the notice. It keeps the slow-consumer
//!   rule and the link statistics of the output.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_config::model::{SrtMode, SrtOutput};
use gammity_core::access::{
    AccessProtocol, AccessRequest, Decision, NoticeTarget, OnLimit, supervise,
};
use gammity_core::gate::SESSION_STOP;
use gammity_core::session::{
    REASON_CLIENT_CLOSED, REASON_SLOW_CONSUMER, REASON_STREAM_STOPPED, SessionProtocol,
};
use gammity_core::stats::Counter;
use gammity_core::{BondPathSnapshot, BondPathState, BondSnapshot};
use gammity_core::{
    FilterState, NewSession, Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId,
    OutputResolveGate, OutputResolveKind, OutputResolveOutcome, OutputStatus, ResolveReport,
    Session, SessionGuard, SessionRegistry, StreamId, TsChunk,
};
use gammity_srt::{
    BondMode, BondPath, Handshake, HandshakeHook, HandshakeInfo, PathState, RejectKind, Sent,
    SrtConnection, SrtEndpoint, SrtError, SrtLinkStats, SrtOptions, SrtPassphrase, SrtRequest,
    SrtServer,
};
use gammity_ts::SourceSwitch;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::OutputBuildError;
use crate::http_ts::{LagTracker, SlowPolicy};
use crate::net;
use crate::notice::{self, NoticeTs};
use crate::resolve::{Asked, CallerResolving, PushBinding, allowed_addrs};
use crate::srt_shared::{RouteGuard, RouteSpec, SrtSharedPort};
use crate::tracks::{self, TrackError, TrackSelection};

/// First wait between two caller attempts.
const MIN_BACKOFF: Duration = Duration::from_millis(500);
/// Largest wait between two caller attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How often link statistics are copied and closed peers are cleaned up.
const TICK: Duration = Duration::from_secs(1);
/// Most callers waiting for an access decision at the same time.
pub const MAX_PENDING: usize = 64;
/// Longest wait for an access decision (backends time out well before this).
const MAX_DECISION_WAIT: Duration = Duration::from_secs(65);
/// Shortest time between two warnings about callers refused for a malformed selection.
const BAD_SELECTION_LOG_EVERY: Duration = Duration::from_secs(10);
/// SRT reject code of a malformed track selection in the stream id (`SRT_REJX_BAD_REQUEST`).
pub const REJECT_BAD_REQUEST: i32 = 1400;

/// The track selection a caller asks for in its SRT stream id.
///
/// - Access control syntax (`#!::` prefix): the fields `tracks` and `alang`, next to any other
///   field (`r`, `u`, `s`, ...), which is left to the access policy. A field separator `,` inside
///   a value is allowed: a part without `=` that follows `tracks` or `alang` continues that
///   value, so `#!::r=live,tracks=v1,a2,alang=nld,eng` asks for `v1a2` and `alang=nld,eng`.
/// - Any other stream id: the query-string parameters `tracks` and `alang` of the text after
///   the first `?`, or of the whole stream id when it has none (`tracks=v1a2&alang=nld`,
///   `live/one?tracks=v1a2`). Values may be percent-encoded.
///
/// Keys are lower case; when a key is given twice the first one counts (as in an HTTP query).
/// A stream id without either key asks for no selection.
///
/// # Errors
///
/// A malformed `tracks` or `alang` value (see [`tracks::parse`]).
pub fn streamid_selection(raw: &str) -> Result<TrackSelection, TrackError> {
    let Some(body) = raw.strip_prefix("#!::") else {
        let query = raw.split_once('?').map_or(raw, |(_, q)| q);
        return tracks::parse_query(Some(query));
    };
    let mut tracks: Option<String> = None;
    let mut alang: Option<String> = None;
    // Which value a part without `=` continues: 0 none, 1 tracks, 2 alang. A repeated key
    // only continues the value it would have set if it were the first.
    let mut cont: u8 = 0;
    for part in body.split(',') {
        match part.split_once('=') {
            Some((key, value)) => {
                cont = 0;
                let slot = match key.trim() {
                    "tracks" => (&mut tracks, 1),
                    "alang" => (&mut alang, 2),
                    _ => continue,
                };
                if slot.0.is_none() {
                    *slot.0 = Some(value.to_owned());
                    cont = slot.1;
                }
            }
            None if part.is_empty() => {}
            None => {
                let target = match cont {
                    1 => tracks.as_mut(),
                    2 => alang.as_mut(),
                    _ => None,
                };
                if let Some(value) = target {
                    value.push(',');
                    value.push_str(part);
                }
            }
        }
    }
    tracks::parse(tracks.as_deref(), alang.as_deref())
}

/// The stream as logs name it: a hidden part of a stream transcoded inline (`tv~sd`) goes by
/// its parent, with the part in brackets (`tv (sd)`), so no internal id reaches the log.
fn log_name(stream_id: &str) -> String {
    match gammity_config::inline::split_part(stream_id) {
        Some((parent, part)) => format!("{parent} ({part})"),
        None => stream_id.to_owned(),
    }
}

/// A caller whose access decision is done.
struct Decided {
    conn: SrtConnection,
    access: AccessRequest,
    decision: Decision,
    selection: TrackSelection,
}

/// Counters of an SRT output; they survive restarts of the output.
///
/// The link counters (`packets` to `send_dropped`) are summed over all connections.
#[derive(Debug, Default)]
pub struct SrtOutputStats {
    /// Connection attempts (caller).
    pub attempts: Counter,
    /// Connections established (caller) or callers accepted (listener).
    pub connections: Counter,
    /// Established connections that ended.
    pub disconnects: Counter,
    /// Callers refused by the listener (full, wrong passphrase, encryption mismatch, a
    /// malformed track selection, the access policy).
    pub rejected: Counter,
    /// Callers refused because of a malformed track selection in their stream id.
    pub bad_selections: Counter,
    /// Callers admitted with a track selection.
    pub selections: Counter,
    /// Handshakes that failed on the passphrase or on encryption settings.
    pub auth_failures: Counter,
    /// Peers disconnected because they could not keep up.
    pub slow_disconnects: Counter,
    /// Chunks handed to libsrt.
    pub chunks: Counter,
    /// Chunks dropped because a peer's send buffer was full (counted per peer).
    pub send_dropped: Counter,
    /// SRT data packets sent, retransmissions included.
    pub packets: Counter,
    /// Packets reported lost by the peers.
    pub lost: Counter,
    /// Packets retransmitted.
    pub retransmitted: Counter,
    /// Packets libsrt dropped because they were too late to send.
    pub dropped: Counter,
    /// Round-trip time in microseconds (gauge: the current peer in caller mode, the largest
    /// over all peers in listener mode; 0 without a peer).
    pub rtt_us: Counter,
    /// Connected peers (gauge).
    pub peers: Counter,
    resolve: std::sync::Mutex<Option<Arc<ResolveReport>>>,
}

impl SrtOutputStats {
    /// The `output.resolve` state of a caller bound to a hook (`resolve`), for the status.
    #[must_use]
    pub fn resolve_report(&self) -> Option<Arc<ResolveReport>> {
        self.resolve
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Creates SRT outputs from an [`SrtOutput`] of stream `stream_id`.
///
/// Keep a clone of [`SrtOutputFactory::stats`] to read the counters.
#[derive(Debug, Clone)]
pub struct SrtOutputFactory {
    cfg: SrtOutput,
    endpoint: SrtEndpoint,
    /// Set for a bonded output (`bonding` with `paths`).
    bond: Option<BondMode>,
    stream: StreamId,
    output: OutputId,
    sessions: SessionRegistry,
    stats: Arc<SrtOutputStats>,
    /// The stream as logs name it ([`log_name`]).
    log_stream: Arc<str>,
    /// The shared SRT port of the process (for an output with `shared: true`).
    shared: Option<SrtSharedPort>,
    /// The hook binding of a caller with `resolve` (see [`Self::with_resolve`]).
    binding: Option<Arc<PushBinding>>,
}

impl SrtOutputFactory {
    /// Validates the output configuration and builds the factory. Listener sessions are
    /// recorded in `sessions`.
    pub fn new(
        stream_id: &str,
        cfg: &SrtOutput,
        sessions: SessionRegistry,
    ) -> Result<Self, OutputBuildError> {
        let bond = bond_of(cfg)?;
        let endpoint = if cfg.shared {
            if cfg.mode != SrtMode::Listener {
                return Err(OutputBuildError::Invalid(
                    "`shared` is only possible in listener mode".into(),
                ));
            }
            if bond.is_some() {
                return Err(OutputBuildError::Invalid(
                    "SRT bonding is not possible on the shared SRT port".into(),
                ));
            }
            SrtEndpoint::Listener { port: 0 }
        } else if bond.is_some() {
            // A bonded output has its addresses in `paths`; the endpoint only tells the mode.
            match cfg.mode {
                SrtMode::Caller => SrtEndpoint::Caller {
                    host: String::new(),
                    port: 0,
                },
                SrtMode::Listener => SrtEndpoint::Listener { port: 0 },
            }
        } else {
            SrtEndpoint::new(cfg.mode, cfg.host.as_deref(), cfg.port)
                .map_err(|e| OutputBuildError::Invalid(e.to_string()))?
        };
        if cfg.mode == SrtMode::Listener {
            let hosts = std::iter::once(cfg.host.as_ref())
                .chain(cfg.paths.iter().map(|p| p.host.as_ref()))
                .flatten();
            for host in hosts {
                if host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<IpAddr>()
                    .is_err()
                {
                    return Err(OutputBuildError::Invalid(
                        "SRT listener `host` must be a local IP address".into(),
                    ));
                }
            }
        }
        if let Some(len) = cfg.pbkeylen {
            if !matches!(len, 16 | 24 | 32) {
                return Err(OutputBuildError::Invalid(
                    "pbkeylen must be 16, 24 or 32".into(),
                ));
            }
            if cfg.passphrase.is_none() {
                return Err(OutputBuildError::Invalid(
                    "pbkeylen needs a passphrase".into(),
                ));
            }
        }
        if let Some(literal) = cfg.passphrase.as_ref().and_then(|p| p.literal())
            && !(10..=79).contains(&literal.len())
        {
            return Err(OutputBuildError::Invalid(
                "SRT passphrase must be 10 to 79 bytes long".into(),
            ));
        }
        if cfg.max_clients == Some(0) {
            return Err(OutputBuildError::Invalid(
                "`max_clients` must be at least 1".into(),
            ));
        }
        Ok(Self {
            cfg: cfg.clone(),
            endpoint,
            bond,
            stream: StreamId::new(stream_id),
            output: OutputId::new(&cfg.id),
            sessions,
            stats: Arc::new(SrtOutputStats::default()),
            log_stream: log_name(stream_id).into(),
            shared: None,
            binding: None,
        })
    }

    /// Binds a caller to its `resolve` hook (`output.resolve`) through `gate`: every
    /// connection attempt asks for the address, stream id and passphrase. Nothing without
    /// `resolve` (or in listener mode).
    #[must_use]
    pub fn with_resolve(mut self, gate: &OutputResolveGate) -> Self {
        self.binding = match (&self.cfg.resolve, &self.endpoint) {
            (Some(r), SrtEndpoint::Caller { host, port }) => {
                let host = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                Some(PushBinding::new(
                    gate,
                    self.stream.as_str(),
                    self.output.as_str(),
                    r,
                    OutputResolveKind::Srt,
                    &format!("srt://{host}:{port}"),
                ))
            }
            _ => None,
        };
        *self
            .stats
            .resolve
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            self.binding.as_ref().map(|b| b.report());
        self
    }

    /// The same factory with the shared SRT port of the process, which an output with
    /// `shared: true` serves its callers on.
    #[must_use]
    pub fn with_shared_port(mut self, port: SrtSharedPort) -> Self {
        self.shared = Some(port);
        self
    }

    /// Counters shared by every output this factory creates.
    pub fn stats(&self) -> Arc<SrtOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for SrtOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        // The passphrase is resolved on every (re)start, so a changed environment variable is
        // picked up at the next restart.
        let mut opts =
            SrtOptions::from_output(&self.cfg).map_err(|e| OutputError::Other(e.to_string()))?;
        let paths = if self.bond.is_some() {
            bond_paths(&self.cfg)?
        } else {
            if !self.cfg.shared {
                let (ips, scope) = listen_ips(&self.cfg)?;
                if ips.is_empty() {
                    opts.local_ip = local_ip(&self.cfg)?;
                }
                opts.listen_ips = ips;
                opts.listen_scope = scope;
            }
            Vec::new()
        };
        Ok(Box::new(SrtOutputTask {
            factory: self.clone(),
            opts,
            paths,
        }))
    }
}

/// The bonding mode of `cfg`, checked against its paths.
fn bond_of(cfg: &SrtOutput) -> Result<Option<BondMode>, OutputBuildError> {
    match (cfg.bonding, cfg.paths.is_empty()) {
        (None, true) => Ok(None),
        (None, false) => Err(OutputBuildError::Invalid(
            "SRT `paths` need `bonding`".into(),
        )),
        (Some(_), true) => Err(OutputBuildError::Invalid(
            "SRT bonding needs `paths` (at least two)".into(),
        )),
        (Some(mode), false) => {
            if cfg.paths.iter().any(|p| p.port == 0) {
                return Err(OutputBuildError::Invalid(
                    "every SRT path needs a port".into(),
                ));
            }
            if cfg.mode == SrtMode::Caller && cfg.paths.iter().any(|p| p.host.is_none()) {
                return Err(OutputBuildError::Invalid(
                    "every SRT path of a caller needs a host".into(),
                ));
            }
            Ok(Some(mode.into()))
        }
    }
}

/// The paths of a bonded output with their local addresses resolved: a caller path leaves
/// from the address of its `interface`; a listener path listens on its `host`, else on the
/// addresses of its `interface` (see `ip_version`), else on all IPv4 addresses.
pub(crate) fn bond_paths(cfg: &SrtOutput) -> Result<Vec<BondPath>, OutputError> {
    cfg.paths
        .iter()
        .map(|p| {
            let mut local_scope = 0;
            let local_ips = match (cfg.mode, &p.host, &p.interface) {
                (SrtMode::Listener, Some(host), _) => {
                    let host = host.trim_start_matches('[').trim_end_matches(']');
                    vec![host.parse().map_err(|_| {
                        OutputError::Other(format!("invalid listener address `{host}`"))
                    })?]
                }
                (SrtMode::Listener, None, Some(iface)) => match iface.parse::<IpAddr>() {
                    Ok(ip) => vec![ip],
                    Err(_) => {
                        let found = gammity_srt::interface_listen_addrs(
                            iface,
                            cfg.ip_version.unwrap_or_default(),
                            cfg.link_local,
                        )
                        .map_err(|e| OutputError::Other(e.to_string()))?;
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

/// The paths of a bonded output in the order of the config, `conn` the connection whose links
/// are shown (`None` while there is none).
fn bond_snapshot(cfg: &SrtOutput, mode: BondMode, conn: Option<&SrtConnection>) -> BondSnapshot {
    let links = conn.map_or_else(Vec::new, |c| {
        gammity_srt::links_by_path(c.paths(), cfg.paths.len())
    });
    let paths = cfg
        .paths
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let link = links.get(i).and_then(Option::as_ref);
            BondPathSnapshot {
                address: p.address(),
                interface: p.interface.clone(),
                state: link.map_or(BondPathState::Down, |l| match l.state {
                    PathState::Active => BondPathState::Active,
                    PathState::Standby => BondPathState::Standby,
                    PathState::Connecting => BondPathState::Connecting,
                    PathState::Broken => BondPathState::Broken,
                }),
                peer: link.and_then(|l| l.peer).map(|a| a.to_string()),
                rtt_us: link
                    .and_then(|l| l.link.rtt)
                    .map(|d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
                rate_kbps: link.map_or(0, |l| l.link.tx_rate_kbps),
                packets: link.map_or(0, |l| l.link.tx_packets),
                lost: link.map_or(0, |l| l.link.tx_lost),
                retransmitted: link.map_or(0, |l| l.link.tx_retransmitted),
                dropped: link.map_or(0, |l| l.link.tx_dropped),
                bytes: link.map_or(0, |l| l.link.tx_bytes),
            }
        })
        .collect();
    BondSnapshot {
        mode: mode.as_str(),
        paths,
    }
}

/// Local address to bind: the listener's `host`, else the address of `interface`.
fn local_ip(cfg: &SrtOutput) -> Result<Option<IpAddr>, OutputError> {
    if cfg.mode == SrtMode::Listener
        && let Some(host) = &cfg.host
    {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        return host
            .parse()
            .map(Some)
            .map_err(|_| OutputError::Other(format!("invalid listener address `{host}`")));
    }
    match &cfg.interface {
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
fn listen_ips(cfg: &SrtOutput) -> Result<(Vec<IpAddr>, u32), OutputError> {
    match &cfg.interface {
        Some(iface)
            if cfg.mode == SrtMode::Listener
                && cfg.host.is_none()
                && iface.parse::<IpAddr>().is_err() =>
        {
            gammity_srt::interface_listen_addrs(
                iface,
                cfg.ip_version.unwrap_or_default(),
                cfg.link_local,
            )
            .map(|f| (f.ips, f.scope))
            .map_err(|e| OutputError::Other(e.to_string()))
        }
        _ => Ok((Vec::new(), 0)),
    }
}

#[derive(Debug)]
struct SrtOutputTask {
    factory: SrtOutputFactory,
    opts: SrtOptions,
    /// The paths of a bonded output (empty otherwise).
    paths: Vec<BondPath>,
}

#[async_trait]
impl Output for SrtOutputTask {
    async fn run(self: Box<Self>, ctx: OutputCtx) -> Result<(), OutputError> {
        match self.factory.endpoint.clone() {
            SrtEndpoint::Caller { .. } => self.run_caller(ctx).await,
            SrtEndpoint::Listener { .. } if self.factory.cfg.shared => self.run_shared(ctx).await,
            SrtEndpoint::Listener { port } => self.run_listener(port, ctx).await,
        }
    }
}

/// Clears the bound addresses of a listening output when its run ends (or is aborted).
struct ClearOnDrop<'a>(&'a gammity_core::stats::ListenAddrs);

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

/// How the caller's connection ended.
enum CallerEnd {
    /// Cancelled or the stream stopped: the output ends.
    Stop,
    /// The connection was lost; `carried` tells whether it delivered data.
    Lost { reason: String, carried: bool },
    /// The send gate stayed closed for [`SESSION_STOP`]: the session was ended on purpose.
    Gated,
}

impl SrtOutputTask {
    async fn run_caller(&self, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let stats = &self.factory.stats;
        let remote = if self.factory.bond.is_some() {
            self.factory
                .cfg
                .paths
                .iter()
                .map(gammity_config::model::SrtPath::address)
                .collect::<Vec<_>>()
                .join(" + ")
        } else {
            self.factory.endpoint.remote().unwrap_or_default()
        };
        let mut delay = MIN_BACKOFF;
        let mut repeated = gammity_core::repeat::RepeatedFailure::new();
        let mut resolving = self
            .factory
            .binding
            .as_ref()
            .map(|b| CallerResolving::new(Arc::clone(b)));
        loop {
            // Call only while the send gate is open (task 15.7): a node waiting for its
            // cluster fence never holds a second session at a single-caller destination.
            if !ctx.may_send() {
                ctx.set_status(OutputStatus::Idle);
                let gate = ctx.gate.clone();
                loop {
                    tokio::select! {
                        biased;
                        () = gate.opened() => break,
                        ev = ctx.next() => if matches!(ev, OutputEvent::Closed | OutputEvent::Cancelled) {
                            return Ok(());
                        },
                    }
                }
            }
            ctx.set_status(OutputStatus::Starting);
            // `output.resolve`: the hook decides where the next attempt goes.
            let outcome = match resolving.as_mut() {
                None => None,
                Some(r) => match r.next(&ctx.cancel, &ctx.gate).await {
                    Asked::Cancelled => return Ok(()),
                    // The gate closed meanwhile: wait for it again, nothing was used.
                    Asked::Gated => continue,
                    Asked::Outcome(o) => Some(o),
                },
            };
            stats.attempts.inc();
            self.report_bond(&ctx, None);
            let connect = async {
                match self.factory.bond {
                    Some(mode) => gammity_srt::connect_bonded(mode, &self.paths, &self.opts).await,
                    // Validation keeps `resolve` off a bonded output, so only a single
                    // destination asks the hook.
                    None => self.call(&remote, outcome).await,
                }
            };
            let attempt = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                r = connect => r,
            };
            let mut carried_data = false;
            let refused = matches!(&attempt, Err(SrtError::Rejected(_)));
            let reason = match attempt {
                Ok(conn) => {
                    // A resolved destination is never shown: the configured one stands for it.
                    if resolving.is_some() {
                        tracing::info!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT output connected to {remote}");
                    } else {
                        tracing::info!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT output connected to {}", conn.peer());
                    }
                    stats.connections.inc();
                    stats.peers.set(1);
                    ctx.set_status(OutputStatus::Running);
                    let end = self.push(&conn, &mut ctx).await;
                    self.report_bond(&ctx, None);
                    stats.peers.set(0);
                    stats.rtt_us.set(0);
                    match end {
                        CallerEnd::Stop => return Ok(()),
                        CallerEnd::Gated => {
                            tracing::info!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT output to {remote} closed: the cluster fence closed its gate");
                            continue;
                        }
                        CallerEnd::Lost { reason, carried } => {
                            stats.disconnects.inc();
                            carried_data = carried;
                            if carried {
                                delay = MIN_BACKOFF;
                                repeated.clear();
                            }
                            reason
                        }
                    }
                }
                Err(e) => {
                    if matches!(&e, SrtError::Rejected(kind) if kind.is_auth()) {
                        stats.auth_failures.inc();
                    }
                    e.to_string()
                }
            };
            if let Some(r) = resolving.as_mut() {
                // A refused handshake has no status of its own.
                r.ended(carried_data, refused.then_some(0));
            }
            if repeated.is_new(&reason) {
                tracing::warn!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT output to {remote} lost ({reason}), retrying in {delay:?}");
            } else {
                tracing::debug!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT output to {remote} still unavailable ({reason}), retrying in {delay:?}");
            }
            ctx.set_status(OutputStatus::Failed { reason });
            // Chunks that arrive while we wait are of no use: skip them, but notice a stop.
            let wait = tokio::time::sleep(delay);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    biased;
                    () = &mut wait => break,
                    ev = ctx.next() => if matches!(ev, OutputEvent::Closed | OutputEvent::Cancelled) {
                        return Ok(());
                    },
                }
            }
            delay = (delay * 2).min(MAX_BACKOFF);
        }
    }

    /// One connection attempt: to the configured address, or where the hook says (only to the
    /// addresses the answer's guard allows, with its stream id and passphrase; the configured
    /// ones only for the configured host).
    async fn call(
        &self,
        remote: &str,
        outcome: Option<OutputResolveOutcome>,
    ) -> Result<SrtConnection, SrtError> {
        let t = match outcome {
            None | Some(OutputResolveOutcome::Configured) => {
                return gammity_srt::connect(remote, &self.opts).await;
            }
            Some(OutputResolveOutcome::Unavailable { reason }) => return Err(SrtError::Io(reason)),
            Some(OutputResolveOutcome::Resolved(t)) => t,
        };
        let invalid = || SrtError::Io("the hook gave an invalid address".to_owned());
        let (host, port) = match &t.url {
            Some(url) => {
                let rest = url.strip_prefix("srt://").ok_or_else(invalid)?;
                let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
                let (host, port) = authority.rsplit_once(':').ok_or_else(invalid)?;
                let host = host.trim_start_matches('[').trim_end_matches(']');
                (host.to_owned(), port.parse::<u16>().map_err(|_| invalid())?)
            }
            None => match &self.factory.endpoint {
                SrtEndpoint::Caller { host, port } => (host.clone(), *port),
                SrtEndpoint::Listener { .. } => return Err(invalid()),
            },
        };
        let addrs = allowed_addrs(&host, port, t.guard)
            .await
            .map_err(SrtError::Io)?;
        let mut opts = self.opts.clone();
        if !t.same_host {
            opts.passphrase = None;
            opts.streamid = None;
        }
        if let Some(sid) = &t.streamid {
            opts.streamid = Some(sid.clone());
        }
        if let Some(p) = &t.passphrase {
            opts.passphrase = Some(SrtPassphrase::new(p.clone()).map_err(|_| {
                SrtError::Io("the hook gave a passphrase that is not 10 to 79 bytes long".into())
            })?);
        }
        let mut last = SrtError::Io("address not allowed".to_owned());
        for addr in addrs {
            match gammity_srt::connect(&addr.to_string(), &opts).await {
                Ok(conn) => return Ok(conn),
                // The peer answered: another address of the same name will not change it.
                Err(e @ SrtError::Rejected(_)) => return Err(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Pushes the stream into one caller connection until it ends.
    async fn push(&self, conn: &SrtConnection, ctx: &mut OutputCtx) -> CallerEnd {
        let stats = &self.factory.stats;
        let mut lag = LagTracker::new(SlowPolicy::default());
        let mut link = LinkSync::default();
        let mut carried = false;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let gate = ctx.gate.clone();
        // Made once: the other branches of the loop must not restart its clock.
        let gated = gate.closed_for(SESSION_STOP);
        tokio::pin!(gated);
        let end = loop {
            tokio::select! {
                biased;
                () = conn.closed() => break CallerEnd::Lost { reason: "connection closed".into(), carried },
                // Closed longer than the stop budget: end the session (what libsrt still
                // holds would otherwise be sent, and the destination keeps this caller).
                () = &mut gated => break CallerEnd::Gated,
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(_) if !gate.is_open() => {}
                    OutputEvent::Chunk(chunk) => match send(conn, &chunk, stats) {
                        Ok(Sent::Queued) => {
                            carried = true;
                            lag.on_delivered();
                        }
                        Ok(Sent::Dropped) => {
                            if lag.on_full(Instant::now()) {
                                stats.slow_disconnects.inc();
                                break CallerEnd::Lost { reason: "peer too slow (send buffer full)".into(), carried };
                            }
                        }
                        Err(e) => break CallerEnd::Lost { reason: e.to_string(), carried },
                    },
                    // The output task itself fell behind the bus; nothing to repair.
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed | OutputEvent::Cancelled => break CallerEnd::Stop,
                },
                _ = tick.tick() => {
                    link.sync(conn.stats(), stats);
                    stats.rtt_us.set(link.rtt_us());
                    self.report_bond(ctx, Some(conn));
                }
            }
        };
        link.sync(conn.stats(), stats);
        end
    }

    /// Writes the per-path report of a bonded output (`conn`: the connection whose links are
    /// shown, `None` while there is none).
    fn report_bond(&self, ctx: &OutputCtx, conn: Option<&SrtConnection>) {
        if let Some(mode) = self.factory.bond {
            ctx.stats
                .bond
                .set(bond_snapshot(&self.factory.cfg, mode, conn));
        }
    }

    async fn run_listener(&self, port: u16, ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        ctx.set_status(OutputStatus::Starting);
        let max = f.cfg.max_clients.map(|n| n as usize);
        let bound = match f.bond {
            Some(mode) => {
                self.report_bond(&ctx, None);
                SrtServer::bind_bonded(
                    mode,
                    &self.paths,
                    &self.opts,
                    max,
                    Some(self.selection_hook()),
                    None,
                )
                .await
            }
            None => {
                SrtServer::bind_with_hook(port, &self.opts, max, Some(self.selection_hook())).await
            }
        };
        let ports = if self.paths.is_empty() {
            port.to_string()
        } else {
            self.paths
                .iter()
                .map(|p| p.port.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let server = bound
            .map_err(|e| OutputError::Other(format!("cannot listen on SRT port {ports}: {e}")))?;
        let bound: Vec<String> = server
            .local_addrs()
            .iter()
            .map(ToString::to_string)
            .collect();
        tracing::info!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT output listening on {}", bound.join(", "));
        // Shown in the output status while the listener is open.
        let stats = Arc::clone(&ctx.stats);
        stats.listening.set(server.local_addrs());
        let _listening = ClearOnDrop(&stats.listening);
        ctx.set_status(OutputStatus::Running);
        self.serve(Callers::Own(Box::new(server)), ctx).await
    }

    /// Registers the output on the shared SRT port and serves the callers it routes here.
    async fn run_shared(&self, ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        ctx.set_status(OutputStatus::Starting);
        let Some(port) = &f.shared else {
            return Err(OutputError::Other(
                "no shared SRT port in this process".into(),
            ));
        };
        let guard = port
            .register(RouteSpec {
                name: gammity_config::model::srt_route_key(f.stream.as_str(), &f.cfg),
                stream: f.stream.clone(),
                output: f.output.clone(),
                options: self.opts.clone(),
                max: f.cfg.max_clients.map(|n| n as usize),
                stats: Arc::clone(&f.stats),
            })
            .map_err(|e| OutputError::Other(e.to_string()))?;
        tracing::info!(stream = %f.log_stream, output = %ctx.output_id, "SRT output on the shared SRT port as {:?}", guard.name());
        self.serve(Callers::Shared(guard), ctx).await
    }

    /// Serves the callers of a listener (its own or the shared port) until the output stops.
    async fn serve(&self, mut callers: Callers, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let stats = &self.factory.stats;
        // The last status set for an output on the shared port (`Some(true)`: running).
        let mut shared_ok = None;
        if let Callers::Shared(guard) = &callers {
            shared_ok = Some(set_shared_status(guard, &ctx, None));
        }
        let mut peers: Vec<Peer> = Vec::new();
        // Callers switched to a notice stream: they run in tasks of their own.
        let noticed = Arc::new(AtomicUsize::new(0));
        let held = |peers: &Vec<Peer>| peers.len() + noticed.load(AtomicOrdering::Relaxed);
        // Callers waiting for their access decision; dropping the set disconnects them.
        let mut pending: JoinSet<Decided> = JoinSet::new();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let reason = loop {
            tokio::select! {
                biased;
                request = callers.next_request() => match request {
                    Some(request) => {
                        self.admit(request, &mut pending, &ctx).await;
                        callers.set_busy(held(&peers) + pending.len());
                    }
                    None => break Err(OutputError::Other("SRT listener stopped".into())),
                },
                Some(decided) = pending.join_next(), if !pending.is_empty() => {
                    if let Ok(decided) = decided {
                        self.open_peer(decided, &mut peers, &ctx);
                    }
                    callers.set_busy(held(&peers) + pending.len());
                }
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => {
                        self.switch_noticed(&mut peers, &noticed, &ctx.cancel);
                        let now = Instant::now();
                        peers.retain_mut(|p| p.deliver(&chunk, now, stats));
                    }
                    OutputEvent::Lagged(n) => {
                        let now = Instant::now();
                        peers.retain_mut(|p| p.bus_lag(n, now, stats));
                    }
                    OutputEvent::Closed | OutputEvent::Cancelled => break Ok(()),
                },
                _ = tick.tick() => {
                    self.switch_noticed(&mut peers, &noticed, &ctx.cancel);
                    peers.retain_mut(|p| p.check(stats));
                    // A bonded listener shows the paths of its first caller.
                    self.report_bond(&ctx, peers.first().map(|p| &p.conn));
                    let rtt = peers.iter().map(|p| p.link.rtt_us()).max().unwrap_or(0);
                    stats.rtt_us.set(rtt);
                    stats.peers.set(held(&peers) as u64);
                    callers.set_busy(held(&peers) + pending.len());
                    if let Callers::Shared(guard) = &callers {
                        shared_ok = Some(set_shared_status(guard, &ctx, shared_ok));
                    }
                }
            }
        };
        for mut p in peers {
            p.end(REASON_STREAM_STOPPED, stats);
        }
        self.report_bond(&ctx, None);
        stats.peers.set(0);
        stats.rtt_us.set(0);
        reason
    }

    /// The handshake hook of the listener: refuses a caller whose stream id carries a malformed
    /// track selection (reject code [`REJECT_BAD_REQUEST`]), before any data moves.
    fn selection_hook(&self) -> HandshakeHook {
        let stats = Arc::clone(&self.factory.stats);
        let log_stream = Arc::clone(&self.factory.log_stream);
        let output = self.factory.output.clone();
        // Callers retry a refused connect many times a second: one warning per
        // [`BAD_SELECTION_LOG_EVERY`], the rest at debug level (all are counted).
        let started = Instant::now();
        let last_warn = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        Arc::new(move |info: &HandshakeInfo<'_>| {
            let Some(raw) = info.stream_id else {
                return Handshake::Accept { passphrase: None };
            };
            match streamid_selection(raw) {
                Ok(_) => Handshake::Accept { passphrase: None },
                Err(e) => {
                    stats.rejected.inc();
                    stats.bad_selections.inc();
                    let peer = info.peer.map_or_else(|| "?".to_owned(), |p| p.to_string());
                    let now = started.elapsed().as_secs();
                    let last = last_warn.load(std::sync::atomic::Ordering::Relaxed);
                    let warn = last == u64::MAX
                        || now.saturating_sub(last) >= BAD_SELECTION_LOG_EVERY.as_secs();
                    if warn {
                        last_warn.store(now, std::sync::atomic::Ordering::Relaxed);
                        tracing::warn!(stream = %log_stream, output = %output, "SRT caller {peer} refused: {e} in its stream id (reject code {REJECT_BAD_REQUEST})");
                    } else {
                        tracing::debug!(stream = %log_stream, output = %output, "SRT caller {peer} refused: {e} in its stream id (reject code {REJECT_BAD_REQUEST})");
                    }
                    Handshake::Reject(REJECT_BAD_REQUEST)
                }
            }
        })
    }

    /// Takes a caller that completed the handshake and starts its access decision (see the
    /// module docs), or counts a caller that libsrt refused.
    async fn admit(&self, request: SrtRequest, pending: &mut JoinSet<Decided>, ctx: &OutputCtx) {
        let f = &self.factory;
        let stats = &f.stats;
        let peer = request.peer();
        let stream_id = request.stream_id();
        if request.check().is_ok() && pending.len() >= MAX_PENDING {
            stats.rejected.inc();
            tracing::warn!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT caller {peer} refused: too many callers waiting for an access decision");
            request.reject(RejectKind::Busy).await;
            return;
        }
        let conn = match request.accept().await {
            Ok(conn) => conn,
            Err(SrtError::Rejected(kind)) => {
                stats.rejected.inc();
                if kind.is_auth() {
                    stats.auth_failures.inc();
                }
                tracing::warn!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT caller {peer} refused: {kind}");
                return;
            }
            Err(e) => {
                tracing::warn!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT caller {peer}: {e}");
                return;
            }
        };
        // The handshake hook refused a malformed selection already; this reads it again.
        let selection = match stream_id.as_deref().map(streamid_selection) {
            None => TrackSelection::default(),
            Some(Ok(selection)) => selection,
            Some(Err(e)) => {
                stats.rejected.inc();
                stats.bad_selections.inc();
                tracing::warn!(stream = %f.log_stream, output = %ctx.output_id, "SRT caller {peer} refused: {e} in its stream id");
                drop(conn);
                return;
            }
        };
        let mut access =
            AccessRequest::new(f.stream.clone(), f.output.clone(), AccessProtocol::Srt)
                .with_srt_streamid(stream_id);
        access.ip = Some(peer.ip().to_canonical());
        let gate = f.sessions.access().clone();
        pending.spawn(async move {
            let decision = tokio::time::timeout(MAX_DECISION_WAIT, gate.decide(&access))
                .await
                .unwrap_or_else(|_| Decision::forbidden("access decision timed out"));
            Decided {
                conn,
                access,
                decision,
                selection,
            }
        });
    }

    /// Opens a session for a caller whose access was decided, or disconnects a refused one.
    fn open_peer(&self, decided: Decided, peers: &mut Vec<Peer>, ctx: &OutputCtx) {
        let f = &self.factory;
        let stats = &f.stats;
        let Decided {
            conn,
            access,
            decision,
            selection,
        } = decided;
        let peer = conn.peer();
        if !decision.allow {
            stats.rejected.inc();
            let reason = decision.reason.as_deref().unwrap_or("access denied");
            tracing::warn!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT caller {peer} refused by the access policy: {reason}");
            // Dropping the connection disconnects the caller.
            drop(conn);
            return;
        }
        let stream_id = access.srt_streamid.clone();
        let opened = f.sessions.open(
            NewSession {
                stream: f.stream.clone(),
                output: f.output.clone(),
                remote: Some(peer),
                user_agent: None,
                protocol: SessionProtocol::Srt,
                // The `s` field of an access-control stream id is a token or password.
                peer_info: stream_id.map(|id| {
                    format!(
                        "streamid={}",
                        gammity_core::access::redact_srt_streamid(&id)
                    )
                }),
                user: decision.user.clone(),
                // The selection shows in the session record as the parameters that give it.
                query: selection.params(),
                parent_cancel: ctx.cancel.clone(),
            },
            f.cfg.max_clients.map(|n| n as usize),
        );
        match opened {
            Ok(guard) => {
                stats.connections.inc();
                // A session the per-viewer limit may switch to a notice stream says so before
                // the limit is enforced (in `supervise`).
                let notice = notice_capable(&decision).then(|| PeerNotice {
                    requests: guard.session().notice_requests(),
                    splice: SourceSwitch::new(),
                    target: None,
                });
                supervise(f.sessions.access(), &access, &decision, guard.session());
                let filter = selection.filter().map(FilterState::new);
                if filter.is_some() {
                    stats.selections.inc();
                    tracing::info!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT caller {peer} connected, tracks {}", selection.canonical());
                } else {
                    tracing::info!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT caller {peer} connected");
                }
                peers.push(Peer {
                    session: Arc::clone(guard.session()),
                    _guard: guard,
                    conn,
                    lag: LagTracker::new(SlowPolicy::default()),
                    link: LinkSync::default(),
                    filter,
                    filtered: Vec::new(),
                    notice,
                });
            }
            Err(e) => {
                stats.rejected.inc();
                tracing::warn!(stream = %self.factory.log_stream, output = %ctx.output_id, "SRT caller {peer} refused: {e}");
            }
        }
    }

    /// Takes the peers the per-viewer limit picked for the notice stream out of the shared
    /// fan-out and switches each to the notice on its own connection (see the module docs).
    /// Without the notice stream on air the peer's session just ends (`kill_oldest`).
    fn switch_noticed(
        &self,
        peers: &mut Vec<Peer>,
        noticed: &Arc<AtomicUsize>,
        cancel: &CancellationToken,
    ) {
        let f = &self.factory;
        let stats = &f.stats;
        for peer in peers.extract_if(.., Peer::notice_due) {
            let Peer {
                conn,
                session,
                _guard,
                mut link,
                notice,
                ..
            } = peer;
            let Some(PeerNotice {
                mut splice,
                target: Some(target),
                ..
            }) = notice
            else {
                continue;
            };
            let Some(feed) = notice::switch(&f.sessions, &session, &target) else {
                // The old session is closed (`replaced_by_newer_session`); the caller goes.
                link.sync(conn.stats(), stats);
                stats.disconnects.inc();
                continue;
            };
            tracing::info!(stream = %f.log_stream, output = %f.output, session = %session.id(), notice_session = %feed.session().id(), "SRT caller {} switched to the notice stream {}", conn.peer(), target.stream);
            splice.switch();
            noticed.fetch_add(1, AtomicOrdering::Relaxed);
            tokio::spawn(serve_notice(NoticePeer {
                conn,
                feed,
                splice,
                link,
                stats: Arc::clone(stats),
                cancel: cancel.clone(),
                noticed: Arc::clone(noticed),
            }));
        }
    }
}

/// Whether the per-viewer limit of `decision` may switch the session to a notice stream.
fn notice_capable(decision: &Decision) -> bool {
    decision
        .grant
        .as_ref()
        .and_then(|g| g.limit.as_ref())
        .is_some_and(|l| l.on_limit == OnLimit::Notice && l.notice.is_some())
}

/// What a peer needs to be switched to a notice stream.
struct PeerNotice {
    /// Where the per-viewer limit names the notice stream.
    requests: watch::Receiver<Option<NoticeTarget>>,
    /// Keeps the caller's stream continuous across the switch.
    splice: SourceSwitch,
    /// The notice stream once the limit picked the session.
    target: Option<NoticeTarget>,
}

/// A caller switched to a notice stream, served by a task of its own.
struct NoticePeer {
    conn: SrtConnection,
    feed: NoticeTs,
    splice: SourceSwitch,
    link: LinkSync,
    stats: Arc<SrtOutputStats>,
    /// The output's token: the notice ends with the output.
    cancel: CancellationToken,
    /// Callers on a notice stream, counted with the output's peers.
    noticed: Arc<AtomicUsize>,
}

/// Sends the notice stream to a switched caller until the notice ends (its `notice_s`, the
/// notice stream stops, an administrator), the caller goes or is too slow, or the output
/// stops; then disconnects the caller.
async fn serve_notice(mut p: NoticePeer) {
    let session = Arc::clone(p.feed.session());
    let stats = Arc::clone(&p.stats);
    let mut lag = LagTracker::new(SlowPolicy::default());
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut data = Vec::new();
    loop {
        tokio::select! {
            biased;
            () = p.cancel.cancelled() => {
                session.close(REASON_STREAM_STOPPED);
                break;
            }
            () = p.conn.closed() => {
                session.close(REASON_CLIENT_CLOSED);
                break;
            }
            chunk = p.feed.recv() => {
                let Some(chunk) = chunk else { break };
                data.clear();
                data.extend_from_slice(&chunk);
                p.splice.process(&mut data);
                match p.conn.send(&data) {
                    Ok(Sent::Queued) => {
                        stats.chunks.inc();
                        lag.on_delivered();
                    }
                    Ok(Sent::Dropped) => {
                        stats.send_dropped.inc();
                        session.dropped_chunks.inc();
                        if lag.on_full(Instant::now()) {
                            session.lag_events.inc();
                            stats.slow_disconnects.inc();
                            tracing::warn!(session = %session.id(), "SRT caller {} too slow, disconnecting", p.conn.peer());
                            session.close(REASON_SLOW_CONSUMER);
                            break;
                        }
                    }
                    Err(_) => {
                        session.close(REASON_CLIENT_CLOSED);
                        break;
                    }
                }
            }
            _ = tick.tick() => p.link.sync(p.conn.stats(), &stats),
        }
    }
    p.link.sync(p.conn.stats(), &stats);
    stats.disconnects.inc();
    p.noticed.fetch_sub(1, AtomicOrdering::Relaxed);
    // Dropping the connection disconnects the caller.
}

/// Where the callers of a listener output come from.
enum Callers {
    /// A listener of its own.
    Own(Box<SrtServer>),
    /// The shared SRT port.
    Shared(RouteGuard),
}

impl Callers {
    async fn next_request(&mut self) -> Option<SrtRequest> {
        match self {
            Self::Own(server) => server.next_request().await,
            Self::Shared(guard) => guard.next_request().await,
        }
    }

    /// The callers held (connected or waiting for a decision): `max_clients` of the shared
    /// port counts them in the handshake (an own listener counts in libsrt).
    fn set_busy(&self, n: usize) {
        if let Self::Shared(guard) = self {
            guard.set_busy(n);
        }
    }
}

/// An output on the shared port runs while the port is bound and fails with its reason while
/// it is not (the port retries by itself). The status is only set when it changes from
/// `last`; returns whether the port is bound.
fn set_shared_status(guard: &RouteGuard, ctx: &OutputCtx, last: Option<bool>) -> bool {
    let error = guard.listener_error();
    let ok = error.is_none();
    if last != Some(ok) {
        match error {
            Some(e) => ctx.set_status(OutputStatus::Failed {
                reason: format!("shared SRT port not bound: {e}"),
            }),
            None => ctx.set_status(OutputStatus::Running),
        }
    }
    ok
}

fn send(conn: &SrtConnection, chunk: &TsChunk, stats: &SrtOutputStats) -> Result<Sent, SrtError> {
    send_bytes(conn, chunk.data(), stats)
}

fn send_bytes(conn: &SrtConnection, data: &[u8], stats: &SrtOutputStats) -> Result<Sent, SrtError> {
    let sent = conn.send(data)?;
    match sent {
        Sent::Queued => stats.chunks.inc(),
        Sent::Dropped => stats.send_dropped.inc(),
    }
    Ok(sent)
}

/// One caller of the listener.
struct Peer {
    conn: SrtConnection,
    session: Arc<Session>,
    // Keeps the session registered; dropping it removes the session.
    _guard: SessionGuard,
    lag: LagTracker,
    link: LinkSync,
    /// The caller's own track selection (`None`: the shared chunks as they are).
    filter: Option<FilterState>,
    /// What the filter made of the current chunk (kept to reuse its allocation).
    filtered: Vec<TsChunk>,
    /// Set when the per-viewer limit may switch the caller to a notice stream.
    notice: Option<PeerNotice>,
}

impl Peer {
    /// Sends one chunk (through the caller's filter, if it has one); returns false when the
    /// peer must go.
    fn deliver(&mut self, chunk: &TsChunk, now: Instant, stats: &SrtOutputStats) -> bool {
        if self.session.is_closed() {
            self.end(REASON_CLIENT_CLOSED, stats);
            return false;
        }
        let Some(filter) = self.filter.as_mut() else {
            return self.send_one(chunk, now, stats);
        };
        let mut out = std::mem::take(&mut self.filtered);
        out.clear();
        filter.apply(chunk.clone(), |c| out.push(c));
        let mut alive = true;
        for c in &out {
            if !self.send_one(c, now, stats) {
                alive = false;
                break;
            }
        }
        out.clear();
        self.filtered = out;
        alive
    }

    /// Whether the per-viewer limit picked this caller for its notice stream (the target is
    /// kept for the switch).
    fn notice_due(&mut self) -> bool {
        let Some(n) = self.notice.as_mut() else {
            return false;
        };
        if n.target.is_none() && n.requests.has_changed().unwrap_or(false) {
            n.target = n.requests.borrow_and_update().clone();
        }
        n.target.is_some()
    }

    fn send_one(&mut self, chunk: &TsChunk, now: Instant, stats: &SrtOutputStats) -> bool {
        let sent = match self.notice.as_mut() {
            None => send(&self.conn, chunk, stats),
            Some(n) => {
                // Watched by the caller's own switch, so the notice can continue it.
                let mut data = chunk.data().to_vec();
                n.splice.process(&mut data);
                send_bytes(&self.conn, &data, stats)
            }
        };
        match sent {
            Ok(Sent::Queued) => {
                self.session.bytes_sent.add(chunk.len() as u64);
                self.session.chunks_sent.inc();
                self.lag.on_delivered();
                true
            }
            Ok(Sent::Dropped) => {
                self.session.dropped_chunks.inc();
                if self.lag.on_full(now) {
                    self.slow(stats);
                    false
                } else {
                    true
                }
            }
            Err(_) => {
                self.end(REASON_CLIENT_CLOSED, stats);
                false
            }
        }
    }

    /// The output missed `n` chunks on the bus; they are missing for every peer.
    fn bus_lag(&mut self, n: u64, now: Instant, stats: &SrtOutputStats) -> bool {
        self.session.dropped_chunks.add(n);
        if let Some(filter) = self.filter.as_mut() {
            filter.discontinuity();
        }
        if self.lag.on_bus_lag(now) {
            self.slow(stats);
            false
        } else {
            true
        }
    }

    /// Periodic check: statistics, closed by an administrator, connection gone.
    fn check(&mut self, stats: &SrtOutputStats) -> bool {
        self.link.sync(self.conn.stats(), stats);
        if self.session.is_closed() || self.conn.is_broken() {
            self.end(REASON_CLIENT_CLOSED, stats);
            return false;
        }
        true
    }

    fn slow(&mut self, stats: &SrtOutputStats) {
        self.session.lag_events.inc();
        stats.slow_disconnects.inc();
        tracing::warn!(session = %self.session.id(), "SRT caller {} too slow, disconnecting", self.conn.peer());
        self.end(REASON_SLOW_CONSUMER, stats);
    }

    /// Closes the session (the first reason wins) and counts the disconnect.
    fn end(&mut self, reason: &str, stats: &SrtOutputStats) {
        self.link.sync(self.conn.stats(), stats);
        self.session.close(reason);
        stats.disconnects.inc();
    }
}

/// Copies the cumulative link statistics of one connection into [`SrtOutputStats`] as deltas.
#[derive(Debug, Default)]
struct LinkSync {
    last: SrtLinkStats,
}

impl LinkSync {
    fn sync(&mut self, now: Option<SrtLinkStats>, stats: &SrtOutputStats) {
        let Some(now) = now else { return };
        let last = &self.last;
        stats
            .packets
            .add(now.tx_packets.saturating_sub(last.tx_packets));
        stats.lost.add(now.tx_lost.saturating_sub(last.tx_lost));
        stats
            .retransmitted
            .add(now.tx_retransmitted.saturating_sub(last.tx_retransmitted));
        stats
            .dropped
            .add(now.tx_dropped.saturating_sub(last.tx_dropped));
        self.last = now;
    }

    fn rtt_us(&self) -> u64 {
        self.last
            .rtt
            .map_or(0, |rtt| u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn cfg(v: serde_json::Value) -> SrtOutput {
        let mut base = serde_json::json!({ "id": "o", "mode": "listener", "port": 9000 });
        for (k, val) in v.as_object().into_iter().flatten() {
            base[k] = val.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    fn build(v: serde_json::Value) -> Result<SrtOutputFactory, OutputBuildError> {
        SrtOutputFactory::new("s", &cfg(v), SessionRegistry::new())
    }

    #[test]
    fn bonded_outputs_need_paths_and_a_port_of_their_own() {
        let paths = serde_json::json!([
            { "host": "10.0.0.1", "port": 9000 }, { "host": "10.0.1.1", "port": 9000 }
        ]);
        let ok = build(serde_json::json!({
            "mode": "caller", "port": 0, "bonding": "broadcast", "paths": paths
        }))
        .unwrap();
        assert_eq!(ok.bond, Some(BondMode::Broadcast));
        let snap = bond_snapshot(&ok.cfg, BondMode::Broadcast, None);
        assert_eq!(snap.mode, "broadcast");
        assert_eq!(snap.paths.len(), 2);
        assert!(snap.paths.iter().all(|p| p.state == BondPathState::Down));
        assert_eq!(snap.paths[1].address, "10.0.1.1:9000");
        // Bonding without paths, paths without bonding, bonding on the shared port.
        assert!(build(serde_json::json!({ "bonding": "backup" })).is_err());
        assert!(build(serde_json::json!({ "port": 0, "paths": paths })).is_err());
        assert!(
            build(serde_json::json!({
                "port": 0, "shared": true, "bonding": "broadcast",
                "paths": [{ "port": 9000 }, { "port": 9001 }]
            }))
            .is_err()
        );
        // A caller path needs a host.
        assert!(
            build(serde_json::json!({
                "mode": "caller", "port": 0, "bonding": "broadcast",
                "paths": [{ "port": 9000 }, { "host": "a", "port": 9001 }]
            }))
            .is_err()
        );
    }

    #[test]
    fn validates_config() {
        assert!(build(serde_json::json!({})).is_ok());
        assert!(build(serde_json::json!({"mode": "caller", "host": "example.net"})).is_ok());
        assert!(build(serde_json::json!({"mode": "caller"})).is_err());
        assert!(build(serde_json::json!({"port": 0})).is_err());
        assert!(build(serde_json::json!({"host": "not-an-ip"})).is_err());
        assert!(build(serde_json::json!({"pbkeylen": 16})).is_err());
        assert!(build(serde_json::json!({"passphrase": "short"})).is_err());
        assert!(build(serde_json::json!({"max_clients": 0})).is_err());
    }

    fn sel(raw: &str) -> String {
        streamid_selection(raw).unwrap().canonical()
    }

    #[test]
    fn access_control_stream_ids_carry_a_selection_next_to_other_fields() {
        assert_eq!(
            sel("#!::r=live/one,tracks=v1a2,alang=nld"),
            "v1a2&alang=nld"
        );
        assert_eq!(sel("#!::r=live,u=ann,s=secret,m=request,tracks=a2"), "a2");
        // A `,` inside a value continues it.
        assert_eq!(
            sel("#!::r=live,tracks=v1,a2,alang=nld,eng,u=ann"),
            "v1a2&alang=nld,eng"
        );
        assert_eq!(sel("#!::tracks=v1a2l1t1"), "v1a2l1t1");
        // Without the keys there is no selection; other parts without `=` are left alone.
        assert_eq!(sel("#!::r=live,u=ann,stray"), "");
        assert_eq!(sel("#!::tracks="), "");
        // The first key counts, and a repeat does not continue it.
        assert_eq!(sel("#!::tracks=a1,tracks=v1,a2"), "a1");
        // The other fields still reach the access policy as before.
        let access =
            AccessRequest::new(StreamId::new("s"), OutputId::new("o"), AccessProtocol::Srt)
                .with_srt_streamid(Some("#!::r=live,s=tok,tracks=v1".into()));
        assert_eq!(access.token.as_deref(), Some("tok"));
    }

    #[test]
    fn plain_stream_ids_use_query_parameters() {
        assert_eq!(sel("tracks=v1a2&alang=nld"), "v1a2&alang=nld");
        assert_eq!(sel("live/one?token=x&tracks=a2%2Cv1"), "a2v1");
        assert_eq!(sel("alang=eng"), "alang=eng");
        assert_eq!(sel("live/one"), "");
        assert_eq!(sel("viewer-a"), "");
        assert_eq!(sel(""), "");
        // The path-style form is not a selection.
        assert_eq!(sel("live/tracks-v1a2"), "");
    }

    #[test]
    fn malformed_selections_are_errors() {
        for bad in [
            "#!::r=live,tracks=x1",
            "#!::tracks=a0",
            "#!::tracks=v1,zz",
            "#!::alang=nl",
            "#!::alang=nld,e",
            "tracks=a",
            "live?tracks=v1a2&alang=english",
            "tracks=a%zz",
        ] {
            assert!(streamid_selection(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn logs_name_inline_parts_by_their_parent() {
        assert_eq!(log_name("tv~sd"), "tv (sd)");
        assert_eq!(log_name("tv"), "tv");
    }
}
