//! HTTP listeners from `http.listeners`, with their roles (AD-13), rebound on config changes.
//!
//! Each listener gets a router with only its roles ([`gammity_api::router_with_roles`]). On a
//! config change, listeners whose definition is unchanged keep running (and so do the play
//! sessions on them). A changed or new listener is prepared first (its certificate loaded);
//! only then is the listener it replaces (the same port on an overlapping address) shut down
//! gracefully and the new one bound, so a listener can move to another role set on the same
//! address. Lock-out protection: when the certificate of a changed listener does not load,
//! the previous listener keeps running untouched; when the new one cannot bind, the previous
//! one is started again. Either way the failure is reported and alerted (`listener_failed`).
//! Listeners that were removed stop last.

use std::net::SocketAddr;
use std::time::Duration;

use gammity_api::{ApiState, PlayState, Roles};
use gammity_config::model::{ClusterTls, Listener, ListenerRole};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Address used when the config has no listeners: all interfaces, so a fresh install can be
/// reached from the LAN (the default account must change its password at the first login).
pub const DEFAULT_BIND: &str = gammity_api::listener_guard::DEFAULT_BIND;

/// Base URL of the API of [`DEFAULT_BIND`] as a local client reaches it.
pub const DEFAULT_API_URL: &str = "http://127.0.0.1:8000";

/// Upper bound for a listener to finish after cancellation (its own grace is 3 s).
const STOP_WAIT: Duration = Duration::from_secs(4);

#[derive(Debug)]
struct Running {
    config: Listener,
    cancel: CancellationToken,
    join: JoinHandle<()>,
}

/// The running HTTP listeners.
#[derive(Debug)]
pub struct Listeners {
    play: PlayState,
    api: Option<ApiState>,
    running: Vec<Running>,
    /// `cluster.tls` of the boot config: listeners with the cluster role speak mutual TLS.
    cluster_tls: Option<ClusterTls>,
}

/// Roles of a listener as the API crate understands them.
fn roles(listener: &Listener) -> Roles {
    Roles {
        api: listener.roles.contains(&ListenerRole::Api),
        ui: listener.roles.contains(&ListenerRole::Ui),
        play: listener.roles.contains(&ListenerRole::Play),
    }
}

/// The listeners to run for `configured` (the default listener when there are none).
#[must_use]
pub fn effective(configured: &[Listener]) -> Vec<Listener> {
    gammity_api::listener_guard::effective_listeners(configured)
}

/// Whether two binds compete for the same socket: the same port on the same address, or on
/// a wildcard address of the same family (or any wildcard, for a dual-stack `[::]`).
fn conflicts(a: SocketAddr, b: SocketAddr) -> bool {
    if a.port() != b.port() {
        return false;
    }
    let (ia, ib) = (a.ip().to_canonical(), b.ip().to_canonical());
    ia == ib || ia.is_unspecified() || ib.is_unspecified()
}

impl Listeners {
    /// No listeners yet; `play` serves the HTTP-TS outputs on listeners with the play role
    /// and `api` the REST API and WebSocket on listeners with the api role.
    pub fn new(play: PlayState, api: Option<ApiState>) -> Self {
        Self {
            play,
            api,
            running: Vec::new(),
            cluster_tls: None,
        }
    }

    /// Listeners with the `cluster` role present the certificate of `tls` and demand client
    /// certificates that chain to its CA (`cluster.tls`, fixed at start-up).
    pub fn set_cluster_tls(&mut self, tls: Option<ClusterTls>) {
        self.cluster_tls = tls;
    }

    /// Addresses currently served.
    pub fn bound(&self) -> Vec<SocketAddr> {
        self.running.iter().map(|r| r.config.bind).collect()
    }

    /// The definitions of the listeners that run (an old one kept after a failed change
    /// among them).
    pub fn running(&self) -> Vec<Listener> {
        self.running.iter().map(|r| r.config.clone()).collect()
    }

    /// Brings the listeners in line with `configured`. Returns the listeners that could not
    /// be started (with the reason); the others run, and so does every previous listener a
    /// failed one would have replaced. `users` is the number of configured users. Without
    /// users the api and ui roles only serve loopback clients (the router enforces that, see
    /// [`gammity_api::loopback_only`]), and binding them to a non-loopback address is warned
    /// about.
    pub async fn apply(
        &mut self,
        configured: &[Listener],
        users: usize,
    ) -> Vec<(SocketAddr, String)> {
        let wanted = effective(configured);
        let (keep, mut stop): (Vec<Running>, Vec<Running>) = std::mem::take(&mut self.running)
            .into_iter()
            .partition(|r| wanted.contains(&r.config));
        self.running = keep;
        let mut failed = Vec::new();
        // 1. The certificates of the new listeners, before anything is stopped.
        let mut prepared: Vec<(Listener, Option<gammity_api::tls::TlsServer>)> = Vec::new();
        for l in wanted {
            if self.running.iter().any(|r| r.config == l) {
                continue;
            }
            match self.load_tls(&l) {
                Ok(tls) => prepared.push((l, tls)),
                Err(reason) => {
                    tracing::error!(bind = %l.bind, "{reason}");
                    let kept = stop.iter().position(|r| conflicts(r.config.bind, l.bind));
                    let note = if let Some(pos) = kept {
                        let old = stop.remove(pos);
                        tracing::warn!(
                            bind = %old.config.bind,
                            "the changed listener did not start: the previous one keeps running"
                        );
                        self.running.push(old);
                        format!("{reason}; the previous listener on this address keeps running")
                    } else {
                        reason.clone()
                    };
                    self.notify(l.bind, &note);
                    failed.push((l.bind, reason));
                }
            }
        }
        // 2. The listeners the prepared ones replace stop now (they need the port).
        let mut replaced: Vec<(SocketAddr, Listener)> = Vec::new();
        for (l, _) in &prepared {
            while let Some(pos) = stop.iter().position(|r| conflicts(r.config.bind, l.bind)) {
                let old = stop.remove(pos);
                tracing::info!(bind = %old.config.bind, "stopping HTTP listener");
                replaced.push((l.bind, old.config.clone()));
                stop_one(old).await;
            }
        }
        // 3. Bind the new ones; on failure start the previous one again.
        for (l, tls) in prepared {
            let bind = l.bind;
            match self.spawn(l, tls, users).await {
                Ok(running) => self.running.push(running),
                Err(reason) => {
                    tracing::error!(%bind, "{reason}");
                    let mut note = reason.clone();
                    for (_, old) in replaced.iter().filter(|(b, _)| *b == bind) {
                        if self
                            .running
                            .iter()
                            .any(|r| conflicts(r.config.bind, old.bind))
                        {
                            continue;
                        }
                        let restarted = match self.load_tls(old) {
                            Ok(tls) => self.spawn(old.clone(), tls, users).await,
                            Err(e) => Err(e),
                        };
                        match restarted {
                            Ok(running) => {
                                tracing::warn!(
                                    bind = %old.bind,
                                    "the changed listener did not start: the previous one runs again"
                                );
                                note = format!("{reason}; the previous listener runs again");
                                self.running.push(running);
                            }
                            Err(e) => {
                                tracing::error!(bind = %old.bind, "the previous listener could not start again either: {e}");
                            }
                        }
                    }
                    self.notify(bind, &note);
                    failed.push((bind, reason));
                }
            }
        }
        // 4. Listeners that were removed. When a new listener failed, the removed ones that
        //    serve the dashboard or the API stay: the failed one may have been meant to replace
        //    them on another address, and stopping them would lock everybody out.
        for r in stop {
            let dashboard = r
                .config
                .roles
                .iter()
                .any(|role| matches!(role, ListenerRole::Api | ListenerRole::Ui));
            if !failed.is_empty() && dashboard {
                tracing::warn!(
                    bind = %r.config.bind,
                    "a new listener did not start: this removed listener keeps serving the dashboard"
                );
                self.notify(
                    r.config.bind,
                    "a new listener did not start: this removed listener keeps running so the dashboard stays reachable",
                );
                self.running.push(r);
                continue;
            }
            tracing::info!(bind = %r.config.bind, "stopping HTTP listener");
            stop_one(r).await;
        }
        failed
    }

    /// Raises `listener_failed` for `bind`.
    fn notify(&self, bind: SocketAddr, reason: &str) {
        if let Some(api) = &self.api {
            gammity_api::listener_guard::notify(api, &bind.to_string(), reason.to_owned());
        }
    }

    /// The certificate of `l` (mutual TLS for a cluster listener under `cluster.tls`). The
    /// error is the reason the listener does not start.
    fn load_tls(&self, l: &Listener) -> Result<Option<gammity_api::tls::TlsServer>, String> {
        let cluster_role = l.roles.contains(&ListenerRole::Cluster);
        let mtls = self.cluster_tls.as_ref().filter(|_| cluster_role);
        let server = match (mtls, &l.tls) {
            (Some(m), _) => gammity_api::tls::TlsServer::load_mtls(&m.cert, &m.key, &m.ca)
                .map_err(|e| format!("cluster TLS: {e}"))?,
            (None, Some(t)) => {
                if let Some(acme) = &t.acme {
                    // The built-in ACME client: a placeholder until the first certificate.
                    gammity_api::letsencrypt::store::ensure_placeholder(
                        std::path::Path::new(&t.cert),
                        std::path::Path::new(&t.key),
                        &acme.domains,
                    )
                    .map_err(|e| format!("TLS: {e}"))?;
                }
                gammity_api::tls::TlsServer::load(&t.cert, &t.key)
                    .map_err(|e| format!("TLS: {e}"))?
            }
            (None, None) => return Ok(None),
        };
        let server = match &self.api {
            Some(api) => {
                let api = api.clone();
                let bind = l.bind.to_string();
                server.with_reload_hook(move |e| {
                    gammity_api::listener_guard::notify(
                        &api,
                        &bind,
                        format!("a renewed certificate was not loaded, the previous one stays in use: {e}"),
                    );
                })
            }
            None => server,
        };
        Ok(Some(server))
    }

    /// Binds `l` and starts serving it.
    async fn spawn(
        &self,
        l: Listener,
        tls: Option<gammity_api::tls::TlsServer>,
        users: usize,
    ) -> Result<Running, String> {
        let socket = tokio::net::TcpListener::bind(l.bind)
            .await
            .map_err(|e| format!("cannot bind: {e}"))?;
        let cluster_role = l.roles.contains(&ListenerRole::Cluster);
        let link_role = l.roles.contains(&ListenerRole::Link);
        let mtls = self.cluster_tls.is_some() && cluster_role;
        let r = roles(&l);
        tracing::info!(
            bind = %l.bind, api = r.api, ui = r.ui, play = r.play,
            cluster = cluster_role, link = link_role, tls = tls.is_some(),
            mtls,
            "listening"
        );
        if (r.api || r.ui) && !l.bind.ip().to_canonical().is_loopback() {
            warn_non_loopback(l.bind, users);
        }
        let mut router = gammity_api::router_with_api(r, Some(self.play.clone()), self.api.clone());
        if cluster_role && let Some(api) = &self.api {
            // Node-to-node routes: only cluster signatures, never sessions or tokens.
            router = router.merge(gammity_api::cluster::peer_router(api.clone()));
        }
        if (link_role || cluster_role)
            && let Some(api) = &self.api
        {
            // Pairing with a join code (task 18.6): unauthenticated except for the code,
            // cluster joins on cluster listeners, link peering on link listeners.
            router = router.merge(gammity_api::pairing::peer_router(
                api.clone(),
                gammity_api::pairing::PairListener {
                    cluster: cluster_role,
                    link: link_role,
                },
            ));
            // The gammity link: on a `link` listener only signatures of `link.peers` (404
            // while no peer is configured), on a `cluster` listener only those of the other
            // cluster nodes (task 15.4).
            router = router.merge(gammity_api::link::peer_router_for(
                api.clone(),
                gammity_api::link::LinkListener {
                    link: link_role,
                    cluster: cluster_role,
                },
            ));
        }
        if gammity_api::acme::serves_challenge(&l)
            && let Some(api) = &self.api
        {
            // The HTTP-01 challenge files of certbot's webroot plugin (Let's Encrypt).
            router = router.merge(gammity_api::acme::challenge_router(api.clone()));
        }
        // Every request knows its listener (lock-out protection of listener changes).
        let router = gammity_api::listener_guard::with_serving_listener(router, l.clone());
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let bind = l.bind;
        // A listener that serves only peers (cluster, link) gets a connection cap; one that
        // also serves viewers or the API keeps the caps of those roles.
        let peers_only = l
            .roles
            .iter()
            .all(|r| matches!(r, ListenerRole::Cluster | ListenerRole::Link));
        let cap = peers_only.then_some(gammity_api::peer::MAX_CONNECTIONS);
        let join = tokio::spawn(async move {
            let result = match tls {
                Some(tls) => {
                    gammity_api::tls::serve_tls_limited(socket, token, router, tls, cap).await
                }
                None => gammity_api::serve_router_limited(socket, token, router, cap).await,
            };
            if let Err(e) = result {
                tracing::error!(%bind, "HTTP server failed: {e}");
            }
        });
        Ok(Running {
            config: l,
            cancel,
            join,
        })
    }

    /// Stops every listener (graceful, at most the API's shutdown grace).
    pub async fn shutdown(&mut self) {
        let all = std::mem::take(&mut self.running);
        for r in &all {
            r.cancel.cancel();
        }
        for r in all {
            stop_one(r).await;
        }
    }
}

/// Warns that an api/ui listener on a non-loopback address refuses non-loopback clients while
/// the API is loopback-only ([`gammity_api::loopback_only`]).
fn warn_non_loopback(bind: SocketAddr, users: usize) {
    if gammity_api::loopback_only(users) {
        tracing::warn!(
            %bind,
            "no users are configured: the api/ui roles of this listener only accept \
             connections from localhost until users are added"
        );
    }
}

async fn stop_one(r: Running) {
    r.cancel.cancel();
    let mut join = r.join;
    if tokio::time::timeout(STOP_WAIT, &mut join).await.is_err() {
        join.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::conflicts;

    #[test]
    fn binds_conflict_on_the_same_port_of_overlapping_addresses() {
        let a = |s: &str| s.parse().unwrap();
        assert!(conflicts(a("0.0.0.0:8000"), a("127.0.0.1:8000")));
        assert!(conflicts(a("127.0.0.1:8000"), a("127.0.0.1:8000")));
        assert!(conflicts(a("[::]:8000"), a("127.0.0.1:8000")));
        assert!(!conflicts(a("127.0.0.1:8000"), a("127.0.0.2:8000")));
        assert!(!conflicts(a("0.0.0.0:8000"), a("0.0.0.0:8001")));
    }
}
