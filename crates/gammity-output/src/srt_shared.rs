//! The shared SRT port (`srt` in the config): one SRT listener of the process on which every
//! `srt` output with `shared: true` serves its callers. A caller picks the output with its SRT
//! stream id, as on Flussonic.
//!
//! - The listener runs while the config has a shared output ([`SrtSharedPort::apply`]). It is
//!   bound once and only rebound when `srt.port` or `srt.interface` changes; adding, changing
//!   or removing outputs never touches it, nor the callers of other outputs.
//! - The routing table is live: an output registers its name ([`srt_route_key`]: its
//!   `streamid`, else the stream id) while it runs and is removed when it stops. A changed
//!   output restarts (its own callers reconnect); the other routes are not touched.
//! - Routing happens in the handshake (libsrt's listen callback, see [`HandshakeHook`]): the
//!   caller's stream id names the output (`#!::r=npo1,...`, or the plain `npo1`, also
//!   `npo1?tracks=v1a2`); without a name, `srt.default_stream` applies. An unknown name is
//!   refused with reject code 1404 (not found), a malformed track selection with 1400, a full
//!   output (`max_clients`) with 1402. The passphrase, latency and bandwidth of the output are
//!   set on the caller's connection before libsrt reads its key material, so every output keeps
//!   its own passphrase on the one port.
//! - A caller that completed the handshake is handed to the output, which treats it as a caller
//!   of its own listener: access policy, track selection, sessions and statistics.
//! - Refusals of unknown names are counted and logged at most once per
//!   [`REFUSAL_LOG_EVERY`] at warning level (the rest at debug), since callers retry many
//!   times a second.
//!
//! [`srt_route_key`]: gammity_config::model::srt_route_key

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use gammity_config::model::{SrtIpVersion, SrtSharedConfig};
use gammity_core::stats::Counter;
use gammity_core::{OutputId, StreamId};
use gammity_srt::{
    AcceptOptions, Handshake, HandshakeHook, HandshakeInfo, SrtOptions, SrtRequest, SrtServer,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::srt::{REJECT_BAD_REQUEST, SrtOutputStats, streamid_selection};

/// SRT reject code of a stream id that names no output on the shared port
/// (`SRT_REJX_NOTFOUND`).
pub const REJECT_NOT_FOUND: i32 = 1404;
/// SRT reject code of a full output (`SRT_REJX_OVERLOAD`).
const REJECT_OVERLOAD: i32 = 1402;
/// Shortest time between two warnings about refused callers.
pub const REFUSAL_LOG_EVERY: Duration = Duration::from_secs(10);
/// Wait before binding again after the port could not be bound.
const RETRY: Duration = Duration::from_secs(10);
/// Callers that completed their handshake and wait for their output, per output.
const QUEUE: usize = 32;

/// The name of the output a caller of the shared port asks for, from its stream id.
///
/// - Access-control syntax (`#!::`): the `r` field (`#!::r=npo1,u=ann,tracks=v1a2`).
/// - Any other stream id: the text before a `?` (`npo1`, `npo1?tracks=v1a2`). A stream id that
///   is only parameters (`tracks=v1a2&alang=nld`) names nothing.
///
/// `None` when the stream id names nothing (then `srt.default_stream` applies).
#[must_use]
pub fn route_name(stream_id: Option<&str>) -> Option<&str> {
    let raw = stream_id?.trim();
    let name = match raw.strip_prefix("#!::") {
        Some(body) => body
            .split(',')
            .find_map(|part| part.split_once('=').filter(|(k, _)| k.trim() == "r"))
            .map(|(_, v)| v.trim())?,
        None => {
            let head = raw.split_once('?').map_or(raw, |(head, _)| head);
            if head.contains('=') || head.contains('&') {
                return None;
            }
            head.trim()
        }
    };
    (!name.is_empty()).then_some(name)
}

/// One output on the shared port.
#[derive(Debug)]
struct Route {
    /// Registration number, so a stale guard never removes a newer route of the same name.
    serial: u64,
    stream: StreamId,
    output: OutputId,
    accept: AcceptOptions,
    max: Option<usize>,
    /// Callers held by the output (connected or waiting for their access decision).
    busy: Arc<AtomicUsize>,
    stats: Arc<SrtOutputStats>,
    tx: mpsc::Sender<SrtRequest>,
}

/// Why an output could not be put on the shared port.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    /// Another running output answers to the same name.
    #[error("the name {name:?} on the shared SRT port is already used by {stream}/{output}")]
    Taken {
        /// The name.
        name: String,
        /// The stream of the output that has it.
        stream: String,
        /// That output.
        output: String,
    },
}

/// The state of the shared listener, for the API.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SrtSharedStatus {
    /// Whether the config wants the listener (an output is on the shared port).
    pub enabled: bool,
    /// Whether it is bound.
    pub running: bool,
    /// The configured port.
    pub port: u16,
    /// The configured interface.
    pub interface: Option<String>,
    /// The bound addresses.
    pub addresses: Vec<String>,
    /// Why it is not bound (it retries every 10 s).
    pub error: Option<String>,
    /// The name for callers without a stream id.
    pub default_stream: Option<String>,
    /// The outputs on the port, by name.
    pub routes: Vec<SrtSharedRoute>,
    /// Callers refused because their stream id named no output.
    pub not_found: u64,
}

/// One output on the shared port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtSharedRoute {
    /// The name callers ask for.
    pub name: String,
    /// The stream.
    pub stream: String,
    /// The output.
    pub output: String,
    /// Whether callers need a passphrase.
    pub passphrase: bool,
    /// Connected callers.
    pub peers: u64,
}

#[derive(Debug, Default)]
struct Inner {
    routes: RwLock<HashMap<String, Route>>,
    default_stream: RwLock<Option<String>>,
    serial: AtomicU64,
    state: Mutex<State>,
    not_found: Counter,
    /// Seconds since `started` of the last warning about a refused caller (`u64::MAX`: none).
    last_warn: AtomicU64,
    started: std::sync::OnceLock<Instant>,
}

#[derive(Debug, Default)]
struct State {
    /// The port and interface the listener runs with, and how to stop it.
    running: Option<(u16, Bind, CancellationToken)>,
    status: SrtSharedStatus,
}

/// The shared SRT port of the process; see the module docs. Cheap to clone; clones share it.
#[derive(Debug, Clone, Default)]
pub struct SrtSharedPort {
    inner: Arc<Inner>,
}

/// Keeps an output on the shared port; dropping it removes the route (callers already
/// connected stay with their output until it ends them).
#[derive(Debug)]
pub struct RouteGuard {
    port: SrtSharedPort,
    name: String,
    serial: u64,
    rx: mpsc::Receiver<SrtRequest>,
    busy: Arc<AtomicUsize>,
}

impl RouteGuard {
    /// The next caller of this output that completed its handshake (or that libsrt refused
    /// afterwards, for the counters). Cancel-safe.
    pub async fn next_request(&mut self) -> Option<SrtRequest> {
        self.rx.recv().await
    }

    /// Records how many callers the output holds, for `max_clients` in the handshake.
    pub fn set_busy(&self, n: usize) {
        self.busy.store(n, Ordering::Relaxed);
    }

    /// The name callers ask for.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Why the shared listener is not bound, if it is not.
    pub fn listener_error(&self) -> Option<String> {
        self.port.lock().status.error.clone()
    }
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        let mut routes = self
            .port
            .inner
            .routes
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if routes
            .get(&self.name)
            .is_some_and(|r| r.serial == self.serial)
        {
            routes.remove(&self.name);
        }
    }
}

/// What an output registers on the shared port.
#[derive(Debug, Clone)]
pub struct RouteSpec {
    /// The name callers ask for.
    pub name: String,
    /// Its stream.
    pub stream: StreamId,
    /// The output.
    pub output: OutputId,
    /// The output's connection options (passphrase, latency, bandwidth).
    pub options: SrtOptions,
    /// `max_clients`.
    pub max: Option<usize>,
    /// The output's counters (refusals in the handshake are counted there).
    pub stats: Arc<SrtOutputStats>,
}

impl SrtSharedPort {
    /// A shared port with nothing registered and no listener.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts an output on the port under `spec.name`.
    ///
    /// # Errors
    ///
    /// [`RouteError::Taken`] when another running output has the name.
    pub fn register(&self, spec: RouteSpec) -> Result<RouteGuard, RouteError> {
        let (tx, rx) = mpsc::channel(QUEUE);
        let busy = Arc::new(AtomicUsize::new(0));
        let serial = self.inner.serial.fetch_add(1, Ordering::Relaxed);
        let mut routes = self
            .inner
            .routes
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(other) = routes.get(&spec.name)
            && !other.tx.is_closed()
        {
            return Err(RouteError::Taken {
                name: spec.name,
                stream: other.stream.to_string(),
                output: other.output.to_string(),
            });
        }
        routes.insert(
            spec.name.clone(),
            Route {
                serial,
                stream: spec.stream,
                output: spec.output,
                accept: AcceptOptions::from_options(&spec.options),
                max: spec.max,
                busy: Arc::clone(&busy),
                stats: spec.stats,
                tx,
            },
        );
        Ok(RouteGuard {
            port: self.clone(),
            name: spec.name,
            serial,
            rx,
            busy,
        })
    }

    /// The state of the listener and the outputs on it.
    #[must_use]
    pub fn status(&self) -> SrtSharedStatus {
        let mut status = self.lock().status.clone();
        let routes = self
            .inner
            .routes
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut list: Vec<SrtSharedRoute> = routes
            .iter()
            .map(|(name, r)| SrtSharedRoute {
                name: name.clone(),
                stream: r.stream.to_string(),
                output: r.output.to_string(),
                passphrase: r.accept.passphrase.is_some(),
                peers: r.stats.peers.get(),
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        status.routes = list;
        status.not_found = self.inner.not_found.get();
        status.default_stream = self
            .inner
            .default_stream
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        status
    }

    /// Brings the listener in line with the config: it runs while `in_use` (an output is on
    /// the shared port) with `cfg.port`, `cfg.interface`, `cfg.ip_version` and `cfg.link_local`. Only a change of those binds
    /// it again; `default_stream` and the routes change without touching it.
    pub fn apply(&self, cfg: &SrtSharedConfig, in_use: bool) {
        *self
            .inner
            .default_stream
            .write()
            .unwrap_or_else(PoisonError::into_inner) = cfg.default_stream.clone();
        let mut state = self.lock();
        let want = in_use.then(|| {
            (
                cfg.port,
                Bind {
                    iface: cfg.interface.clone(),
                    ip_version: cfg.ip_version.unwrap_or_default(),
                    link_local: cfg.link_local,
                },
            )
        });
        let have = state
            .running
            .as_ref()
            .map(|(port, bind, _)| (*port, bind.clone()));
        if want == have {
            return;
        }
        if let Some((_, _, cancel)) = state.running.take() {
            cancel.cancel();
        }
        state.status = SrtSharedStatus {
            enabled: in_use,
            port: cfg.port,
            interface: cfg.interface.clone(),
            ..SrtSharedStatus::default()
        };
        let Some((port, bind)) = want else {
            return;
        };
        let cancel = CancellationToken::new();
        state.running = Some((port, bind.clone(), cancel.clone()));
        drop(state);
        let this = self.clone();
        tokio::spawn(async move { this.serve(port, bind, cancel).await });
    }

    /// Stops the listener (shutdown).
    pub fn stop(&self) {
        let mut state = self.lock();
        if let Some((_, _, cancel)) = state.running.take() {
            cancel.cancel();
        }
        state.status.running = false;
        state.status.enabled = false;
        state.status.addresses.clear();
    }

    /// Binds the listener (retrying every [`RETRY`]) and hands its callers to their outputs
    /// until `cancel`.
    async fn serve(self, port: u16, bind: Bind, cancel: CancellationToken) {
        loop {
            let bound =
                match listen_options(bind.iface.as_deref(), bind.ip_version, bind.link_local) {
                    Ok(opts) => SrtServer::bind_with_hook(port, &opts, None, Some(self.hook()))
                        .await
                        .map_err(|e| e.to_string()),
                    Err(e) => Err(e),
                };
            let mut server = match bound {
                Ok(server) => server,
                Err(e) => {
                    tracing::error!("shared SRT port {port} not bound: {e}; retrying in 10 s");
                    self.set_state(&cancel, |s| {
                        s.running = false;
                        s.addresses.clear();
                        s.error = Some(e.clone());
                    });
                    tokio::select! {
                        () = cancel.cancelled() => return,
                        () = tokio::time::sleep(RETRY) => continue,
                    }
                }
            };
            let addresses: Vec<String> = server
                .local_addrs()
                .iter()
                .map(ToString::to_string)
                .collect();
            tracing::info!("shared SRT port listening on {}", addresses.join(", "));
            self.set_state(&cancel, |s| {
                s.running = true;
                s.addresses = addresses.clone();
                s.error = None;
            });
            loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        tracing::info!("shared SRT port {port} closed");
                        return;
                    }
                    request = server.next_request() => match request {
                        Some(request) => self.dispatch(request),
                        None => break,
                    },
                }
            }
            tracing::warn!("shared SRT port {port} stopped; binding again");
        }
    }

    /// Updates the status, unless `cancel` (a listener that was replaced) is cancelled.
    fn set_state(&self, cancel: &CancellationToken, f: impl FnOnce(&mut SrtSharedStatus)) {
        let mut state = self.lock();
        if !cancel.is_cancelled() {
            f(&mut state.status);
        }
    }

    /// The route a stream id leads to (`None`: no name and no default, or an unknown name).
    fn resolve(&self, stream_id: Option<&str>) -> Option<String> {
        if let Some(name) = route_name(stream_id) {
            return Some(name.to_owned());
        }
        self.inner
            .default_stream
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Hands a caller to its output. A caller whose output is gone, or whose queue is full,
    /// is dropped (which closes its connection).
    fn dispatch(&self, request: SrtRequest) {
        let stream_id = request.stream_id();
        let Some(name) = self.resolve(stream_id.as_deref()) else {
            return;
        };
        let tx = {
            let routes = self
                .inner
                .routes
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            routes.get(&name).map(|r| r.tx.clone())
        };
        if let Some(tx) = tx
            && let Err(e) = tx.try_send(request)
        {
            tracing::debug!("shared SRT port: caller for {name:?} dropped: {e}");
        }
    }

    /// The handshake decision; see the module docs. Runs on a libsrt thread.
    fn hook(&self) -> HandshakeHook {
        let this = self.clone();
        let _ = this.inner.started.set(Instant::now());
        this.inner.last_warn.store(u64::MAX, Ordering::Relaxed);
        Arc::new(move |info: &HandshakeInfo<'_>| this.decide(info))
    }

    fn decide(&self, info: &HandshakeInfo<'_>) -> Handshake {
        let peer = info.peer.map_or_else(|| "?".to_owned(), |p| p.to_string());
        let Some(name) = self.resolve(info.stream_id) else {
            self.inner.not_found.inc();
            self.refusal(format_args!(
                "SRT caller {peer} on the shared port refused: its stream id names no stream and there is no srt.default_stream (reject code {REJECT_NOT_FOUND})"
            ));
            return Handshake::Reject(REJECT_NOT_FOUND);
        };
        let routes = self
            .inner
            .routes
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(route) = routes.get(&name) else {
            self.inner.not_found.inc();
            self.refusal(format_args!(
                "SRT caller {peer} on the shared port refused: no stream {name:?} on it (reject code {REJECT_NOT_FOUND})"
            ));
            return Handshake::Reject(REJECT_NOT_FOUND);
        };
        if let Some(raw) = info.stream_id
            && let Err(e) = streamid_selection(raw)
        {
            route.stats.rejected.inc();
            route.stats.bad_selections.inc();
            self.refusal(format_args!(
                "SRT caller {peer} of {}/{} refused: {e} in its stream id (reject code {REJECT_BAD_REQUEST})",
                route.stream, route.output
            ));
            return Handshake::Reject(REJECT_BAD_REQUEST);
        }
        if route
            .max
            .is_some_and(|max| route.busy.load(Ordering::Relaxed) >= max)
        {
            route.stats.rejected.inc();
            return Handshake::Reject(REJECT_OVERLOAD);
        }
        Handshake::AcceptWith(Box::new(route.accept.clone()))
    }

    /// Logs a refusal: a warning at most once per [`REFUSAL_LOG_EVERY`], the rest at debug.
    fn refusal(&self, msg: std::fmt::Arguments<'_>) {
        let now = self
            .inner
            .started
            .get()
            .map_or(0, |s| s.elapsed().as_secs());
        let last = self.inner.last_warn.load(Ordering::Relaxed);
        if last == u64::MAX || now.saturating_sub(last) >= REFUSAL_LOG_EVERY.as_secs() {
            self.inner.last_warn.store(now, Ordering::Relaxed);
            tracing::warn!("{msg}");
        } else {
            tracing::debug!("{msg}");
        }
    }
}

/// What the shared listener binds to; a change of any part binds it again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Bind {
    iface: Option<String>,
    ip_version: SrtIpVersion,
    link_local: bool,
}

/// The listener options of the shared port: a name in `interface` listens on the addresses
/// of it that `ip_version` asks for (default IPv4), an IP address on that one, nothing on
/// all IPv4 addresses.
fn listen_options(
    iface: Option<&str>,
    ip_version: SrtIpVersion,
    link_local: bool,
) -> Result<SrtOptions, String> {
    let mut opts = SrtOptions {
        stats_label: Some("srt-shared".to_owned()),
        ..SrtOptions::default()
    };
    match iface {
        None => {}
        Some(iface) => match iface.parse::<IpAddr>() {
            Ok(ip) => opts.local_ip = Some(ip),
            Err(_) => {
                let found = gammity_srt::interface_listen_addrs(iface, ip_version, link_local)
                    .map_err(|e| e.to_string())?;
                opts.listen_ips = found.ips;
                opts.listen_scope = found.scope;
            }
        },
    }
    Ok(opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_names_from_stream_ids() {
        assert_eq!(route_name(Some("npo1")), Some("npo1"));
        assert_eq!(route_name(Some(" npo1 ")), Some("npo1"));
        assert_eq!(route_name(Some("npo1?tracks=v1a2")), Some("npo1"));
        assert_eq!(route_name(Some("#!::r=npo1")), Some("npo1"));
        assert_eq!(
            route_name(Some("#!::u=ann,r=npo1,a=live,tracks=v1,a2")),
            Some("npo1")
        );
        assert_eq!(route_name(Some("#!::r=tv~sd,s=secret")), Some("tv~sd"));
        // Nothing named: the default stream applies.
        assert_eq!(route_name(None), None);
        assert_eq!(route_name(Some("")), None);
        assert_eq!(route_name(Some("#!::u=ann")), None);
        assert_eq!(route_name(Some("#!::r=")), None);
        assert_eq!(route_name(Some("tracks=v1a2&alang=nld")), None);
        assert_eq!(route_name(Some("?tracks=v1")), None);
    }

    fn spec(name: &str) -> RouteSpec {
        RouteSpec {
            name: name.to_owned(),
            stream: StreamId::new(name),
            output: OutputId::new("srt"),
            options: SrtOptions::default(),
            max: Some(1),
            stats: Arc::default(),
        }
    }

    fn info(stream_id: Option<&str>) -> HandshakeInfo<'_> {
        HandshakeInfo {
            peer: None,
            stream_id,
        }
    }

    #[test]
    fn routes_are_unique_and_removed_with_their_guard() {
        let port = SrtSharedPort::new();
        let a = port.register(spec("a")).unwrap();
        assert!(matches!(
            port.register(spec("a")),
            Err(RouteError::Taken { .. })
        ));
        let b = port.register(spec("b")).unwrap();
        assert_eq!(port.status().routes.len(), 2);
        drop(a);
        assert_eq!(port.status().routes.len(), 1);
        // A new route of the same name; the old guard is gone and the new one stays.
        let a2 = port.register(spec("a")).unwrap();
        drop(b);
        assert_eq!(port.status().routes[0].name, "a");
        drop(a2);
        assert!(port.status().routes.is_empty());
    }

    #[test]
    fn handshake_decisions() {
        let port = SrtSharedPort::new();
        let guard = port.register(spec("npo1")).unwrap();
        assert!(matches!(
            port.decide(&info(Some("#!::r=npo1"))),
            Handshake::AcceptWith(_)
        ));
        assert!(matches!(
            port.decide(&info(Some("npo1?tracks=v1"))),
            Handshake::AcceptWith(_)
        ));
        assert_eq!(
            port.decide(&info(Some("npo2"))),
            Handshake::Reject(REJECT_NOT_FOUND)
        );
        assert_eq!(
            port.decide(&info(None)),
            Handshake::Reject(REJECT_NOT_FOUND)
        );
        assert_eq!(
            port.decide(&info(Some("#!::r=npo1,tracks=x9"))),
            Handshake::Reject(REJECT_BAD_REQUEST)
        );
        // `max_clients` 1 and one caller held.
        guard.set_busy(1);
        assert_eq!(
            port.decide(&info(Some("npo1"))),
            Handshake::Reject(REJECT_OVERLOAD)
        );
        guard.set_busy(0);
        // The default stream serves callers without a name.
        port.apply(
            &SrtSharedConfig {
                default_stream: Some("npo1".into()),
                ..SrtSharedConfig::default()
            },
            false,
        );
        assert!(matches!(port.decide(&info(None)), Handshake::AcceptWith(_)));
        // Two refusals counted: the unknown stream "npo2" and the nameless caller (no default yet).
        assert_eq!(port.status().not_found, 2);
    }
}
