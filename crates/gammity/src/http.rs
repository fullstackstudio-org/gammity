//! HTTP listeners from `http.listeners`, with their roles (AD-13), rebound on config changes.
//!
//! Each listener gets a router with only its roles ([`gammity_api::router_with_roles`]). On a
//! config change, listeners whose definition is unchanged keep running (and so do the play
//! sessions on them); changed or removed ones are shut down gracefully before new ones bind,
//! so a listener can move to another role set on the same address.

use std::net::SocketAddr;
use std::time::Duration;

use gammity_api::{ApiState, PlayState, Roles};
use gammity_config::model::{ClusterTls, Listener, ListenerRole};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Address used when the config has no listeners: all interfaces, so a fresh install can be
/// reached from the LAN (the default account must change its password at the first login).
pub const DEFAULT_BIND: &str = "0.0.0.0:8000";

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
    if configured.is_empty() {
        // The constant is a valid address.
        let bind: SocketAddr = DEFAULT_BIND
            .parse()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 8000)));
        vec![Listener {
            bind,
            roles: vec![ListenerRole::Api, ListenerRole::Ui, ListenerRole::Play],
            tls: None,
        }]
    } else {
        configured.to_vec()
    }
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

    /// Brings the listeners in line with `configured`. Returns the listeners that could not
    /// be started (with the reason); the others run. `users` is the number of configured
    /// users. Without users the api and ui roles only serve loopback clients (the router
    /// enforces that, see [`gammity_api::loopback_only`]), and binding them to a non-loopback
    /// address is warned about.
    pub async fn apply(
        &mut self,
        configured: &[Listener],
        users: usize,
    ) -> Vec<(SocketAddr, String)> {
        let wanted = effective(configured);
        let (keep, stop): (Vec<Running>, Vec<Running>) = std::mem::take(&mut self.running)
            .into_iter()
            .partition(|r| wanted.contains(&r.config));
        for r in stop {
            tracing::info!(bind = %r.config.bind, "stopping HTTP listener");
            stop_one(r).await;
        }
        self.running = keep;
        let mut failed = Vec::new();
        for l in wanted {
            if self.running.iter().any(|r| r.config == l) {
                continue;
            }
            // The certificate is read before binding, so a bad pair is reported as the reason
            // this listener did not start.
            let cluster_role = l.roles.contains(&ListenerRole::Cluster);
            let link_role = l.roles.contains(&ListenerRole::Link);
            let mtls = self.cluster_tls.as_ref().filter(|_| cluster_role);
            let tls = match (mtls, &l.tls) {
                (Some(m), _) => {
                    match gammity_api::tls::TlsServer::load_mtls(&m.cert, &m.key, &m.ca) {
                        Ok(server) => Some(server),
                        Err(e) => {
                            let reason = format!("cluster TLS: {e}");
                            tracing::error!(bind = %l.bind, "{reason}");
                            failed.push((l.bind, reason));
                            continue;
                        }
                    }
                }
                (None, Some(t)) => match gammity_api::tls::TlsServer::load(&t.cert, &t.key) {
                    Ok(server) => Some(server),
                    Err(e) => {
                        let reason = format!("TLS: {e}");
                        tracing::error!(bind = %l.bind, "{reason}");
                        failed.push((l.bind, reason));
                        continue;
                    }
                },
                (None, None) => None,
            };
            match tokio::net::TcpListener::bind(l.bind).await {
                Ok(socket) => {
                    let r = roles(&l);
                    tracing::info!(
                        bind = %l.bind, api = r.api, ui = r.ui, play = r.play,
                        cluster = cluster_role, link = link_role, tls = tls.is_some(),
                        mtls = mtls.is_some(),
                        "listening"
                    );
                    if (r.api || r.ui) && !l.bind.ip().to_canonical().is_loopback() {
                        warn_non_loopback(l.bind, users);
                    }
                    let mut router =
                        gammity_api::router_with_api(r, Some(self.play.clone()), self.api.clone());
                    if cluster_role && let Some(api) = &self.api {
                        // Node-to-node routes: only cluster signatures, never sessions or tokens.
                        router = router.merge(gammity_api::cluster::peer_router(api.clone()));
                    }
                    if (link_role || cluster_role)
                        && let Some(api) = &self.api
                    {
                        // Pairing with a join code (task 18.6): unauthenticated except for
                        // the code, cluster joins on cluster listeners, link peering on link
                        // listeners.
                        router = router.merge(gammity_api::pairing::peer_router(
                            api.clone(),
                            gammity_api::pairing::PairListener {
                                cluster: cluster_role,
                                link: link_role,
                            },
                        ));
                        // The gammity link: on a `link` listener only signatures of
                        // `link.peers` (404 while no peer is configured), on a `cluster`
                        // listener only those of the other cluster nodes (task 15.4).
                        router = router.merge(gammity_api::link::peer_router_for(
                            api.clone(),
                            gammity_api::link::LinkListener {
                                link: link_role,
                                cluster: cluster_role,
                            },
                        ));
                    }
                    let cancel = CancellationToken::new();
                    let token = cancel.clone();
                    let bind = l.bind;
                    // A listener that serves only peers (cluster, link) gets a connection cap;
                    // one that also serves viewers or the API keeps the caps of those roles.
                    let peers_only = l
                        .roles
                        .iter()
                        .all(|r| matches!(r, ListenerRole::Cluster | ListenerRole::Link));
                    let cap = peers_only.then_some(gammity_api::peer::MAX_CONNECTIONS);
                    let join = tokio::spawn(async move {
                        let result = match tls {
                            Some(tls) => {
                                gammity_api::tls::serve_tls_limited(socket, token, router, tls, cap)
                                    .await
                            }
                            None => {
                                gammity_api::serve_router_limited(socket, token, router, cap).await
                            }
                        };
                        if let Err(e) = result {
                            tracing::error!(%bind, "HTTP server failed: {e}");
                        }
                    });
                    self.running.push(Running {
                        config: l,
                        cancel,
                        join,
                    });
                }
                Err(e) => {
                    let reason = format!("cannot bind: {e}");
                    tracing::error!(bind = %l.bind, "{reason}");
                    failed.push((l.bind, reason));
                }
            }
        }
        failed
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
