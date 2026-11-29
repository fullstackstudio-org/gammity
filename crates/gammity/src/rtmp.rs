//! The RTMP server of the process (`rtmp`, AD-23): started, restarted and stopped with the
//! config.
//!
//! [`RtmpService::apply`] compares the `rtmp` section with the one it runs with; a change
//! restarts only the server (its connections and the publishers that came in through it;
//! streams keep running and their listener inputs wait for the publishers to reconnect).
//! The server runs while `rtmp.listeners` has entries. RTMPS listeners load their certificate
//! with the same loader as the HTTP listeners and follow renewals of the files.

use gammity_config::model::RtmpConfig;
use gammity_core::AccessGate;
use gammity_input::rtmp::{RtmpRegistry, RtmpServer, RtmpServerConfig, RtmpServerListener};
use tokio_util::sync::CancellationToken;

/// Runs the RTMP server for the current config; see the module docs.
#[derive(Debug)]
pub struct RtmpService {
    registry: RtmpRegistry,
    gate: AccessGate,
    running: Option<Running>,
    applied: Option<RtmpConfig>,
}

#[derive(Debug)]
struct Running {
    server: RtmpServer,
    /// Ends the certificate watchers of the RTMPS listeners.
    watchers: CancellationToken,
}

impl RtmpService {
    /// A service with nothing running; publishers are checked by `gate` and handed to the
    /// inputs registered in `registry`.
    #[must_use]
    pub fn new(registry: RtmpRegistry, gate: AccessGate) -> Self {
        Self {
            registry,
            gate,
            running: None,
            applied: None,
        }
    }

    /// The registry of the listener inputs.
    #[must_use]
    pub fn registry(&self) -> &RtmpRegistry {
        &self.registry
    }

    /// Brings the server in line with `config`.
    pub async fn apply(&mut self, config: &RtmpConfig) {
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
                        tracing::error!("RTMPS listener {} not started: {e}", l.bind);
                        continue;
                    }
                },
            };
            listeners.push(RtmpServerListener { bind: l.bind, tls });
        }
        let server = RtmpServer::start(
            RtmpServerConfig {
                listeners,
                app: config.app.clone(),
                max_connections: usize::try_from(config.max_connections).unwrap_or(usize::MAX),
                max_connections_per_ip: usize::try_from(config.max_connections_per_ip)
                    .unwrap_or(usize::MAX),
            },
            self.registry.clone(),
            self.gate.clone(),
        )
        .await;
        if restart {
            tracing::info!("RTMP server restarted with the new settings");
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
) -> Result<gammity_input::rtmp::TlsAcceptor, String> {
    let server = gammity_api::tls::TlsServer::load(cert, key)?;
    let acceptor = server.acceptor_without_alpn()?;
    server.watch(watchers.child_token());
    Ok(acceptor)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(json: &str) -> RtmpConfig {
        serde_json::from_str(json).unwrap()
    }

    #[tokio::test]
    async fn starts_restarts_and_stops_with_the_config() {
        let registry = RtmpRegistry::default();
        let mut service = RtmpService::new(registry.clone(), AccessGate::default());
        service.apply(&config("{}")).await;
        assert!(registry.snapshot().listeners.is_empty());
        service
            .apply(&config(r#"{ "listeners": [{ "bind": "127.0.0.1:0" }] }"#))
            .await;
        let snap = registry.snapshot();
        assert_eq!(snap.listeners.len(), 1);
        assert!(snap.listeners[0].local.is_some());
        assert_eq!(snap.app.as_deref(), Some("live"));
        service
            .apply(&config(
                r#"{ "listeners": [{ "bind": "127.0.0.1:0" }], "app": "in" }"#,
            ))
            .await;
        assert_eq!(registry.snapshot().app.as_deref(), Some("in"));
        // A certificate that does not load leaves that listener out.
        service
            .apply(&config(
                r#"{ "listeners": [{ "bind": "127.0.0.1:0",
                     "tls": { "cert": "/nonexistent/c.pem", "key": "/nonexistent/k.pem" } }] }"#,
            ))
            .await;
        assert!(registry.snapshot().listeners.is_empty());
        service.stop().await;
        assert!(registry.snapshot().app.is_none());
    }
}
