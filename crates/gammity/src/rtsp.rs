//! The RTSP playback server of the process (`rtsp`, AD-69): started, restarted and stopped
//! with the config.
//!
//! [`RtspService::apply`] compares the `rtsp` section with the one it runs with; a change
//! restarts only the server (its players reconnect; streams and their `rtsp` outputs keep
//! running). The server runs while `rtsp.listeners` has entries. RTSPS listeners load their
//! certificate with the same loader as the HTTP listeners and follow renewals of the files.

use std::time::Duration;

use gammity_config::model::RtspConfig;
use gammity_core::AccessGate;
use gammity_output::{RtspRegistry, RtspServer, RtspServerConfig, RtspServerListener};
use tokio_util::sync::CancellationToken;

/// Runs the RTSP server for the current config; see the module docs.
#[derive(Debug)]
pub struct RtspService {
    registry: RtspRegistry,
    gate: AccessGate,
    running: Option<Running>,
    applied: Option<RtspConfig>,
}

#[derive(Debug)]
struct Running {
    server: RtspServer,
    /// Ends the certificate watchers of the RTSPS listeners.
    watchers: CancellationToken,
}

impl RtspService {
    /// A service with nothing running; players are checked by `gate` and handed to the
    /// outputs registered in `registry`.
    #[must_use]
    pub fn new(registry: RtspRegistry, gate: AccessGate) -> Self {
        Self {
            registry,
            gate,
            running: None,
            applied: None,
        }
    }

    /// The listeners of the running server (empty when it does not run).
    #[must_use]
    pub fn listeners(&self) -> &[gammity_output::RtspListenerStatus] {
        self.running.as_ref().map_or(&[], |r| r.server.listeners())
    }

    /// Brings the server in line with `config`.
    pub async fn apply(&mut self, config: &RtspConfig) {
        if self.applied.as_ref() == Some(config) {
            return;
        }
        let restart = self.running.is_some();
        self.stop().await;
        self.applied = Some(config.clone());
        if config.listeners.is_empty() {
            return;
        }
        let watchers = CancellationToken::new();
        let mut listeners = Vec::with_capacity(config.listeners.len());
        for l in &config.listeners {
            let tls = match &l.tls {
                None => None,
                Some(tls) => match load_tls(&tls.cert, &tls.key, &watchers) {
                    Ok(acceptor) => Some(acceptor),
                    Err(e) => {
                        tracing::error!("RTSPS listener {} not started: {e}", l.bind);
                        continue;
                    }
                },
            };
            listeners.push(RtspServerListener { bind: l.bind, tls });
        }
        let server = RtspServer::start(
            RtspServerConfig {
                listeners,
                max_connections: usize::try_from(config.max_connections).unwrap_or(usize::MAX),
                max_connections_per_ip: usize::try_from(config.max_connections_per_ip)
                    .unwrap_or(usize::MAX),
                udp_ports: (config.udp_port_min, config.udp_port_max),
                session_timeout: Duration::from_secs(u64::from(config.session_timeout_s)),
            },
            self.registry.clone(),
            self.gate.clone(),
        )
        .await;
        if restart {
            tracing::info!("RTSP server restarted with the new settings");
        }
        self.running = Some(Running { server, watchers });
    }

    /// Stops the server (shutdown).
    pub async fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.watchers.cancel();
            running.server.stop().await;
        }
        self.applied = None;
    }
}

fn load_tls(
    cert: &str,
    key: &str,
    watchers: &CancellationToken,
) -> Result<gammity_output::RtspTlsAcceptor, String> {
    let server = gammity_api::tls::TlsServer::load(cert, key)?;
    let acceptor = server.acceptor_without_alpn()?;
    server.watch(watchers.child_token());
    Ok(acceptor)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(json: &str) -> RtspConfig {
        serde_json::from_str(json).unwrap()
    }

    #[tokio::test]
    async fn starts_restarts_and_stops_with_the_config() {
        let mut service = RtspService::new(RtspRegistry::new(), AccessGate::default());
        service.apply(&config("{}")).await;
        assert!(service.listeners().is_empty());
        service
            .apply(&config(r#"{ "listeners": [{ "bind": "127.0.0.1:0" }] }"#))
            .await;
        assert_eq!(service.listeners().len(), 1);
        assert!(service.listeners()[0].local.is_some());
        // A certificate that does not load leaves that listener out.
        service
            .apply(&config(
                r#"{ "listeners": [{ "bind": "127.0.0.1:0",
                     "tls": { "cert": "/nonexistent/c.pem", "key": "/nonexistent/k.pem" } }] }"#,
            ))
            .await;
        assert!(service.listeners().is_empty());
        service.stop().await;
        assert!(service.listeners().is_empty());
    }
}
