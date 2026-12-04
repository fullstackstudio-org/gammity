//! The WebRTC server of the process (`webrtc`, AD-66): started, restarted and stopped with the
//! config.
//!
//! [`WebRtcService::apply`] runs the server while at least one stream has an enabled
//! `webrtc` output, and restarts it when the `webrtc` section changes (its viewers reconnect;
//! streams and their `webrtc` outputs keep running). A port that cannot be bound is logged
//! and leaves the server off; the WHEP endpoints then answer `503`.

use std::time::Duration;

use gammity_config::Config;
use gammity_config::model::{IceServer, Output, WebRtcConfig};
use gammity_output::{IceServerConfig, WebRtcRegistry, WebRtcServer, WebRtcServerConfig};

/// Runs the WebRTC server for the current config; see the module docs.
#[derive(Debug)]
pub struct WebRtcService {
    registry: WebRtcRegistry,
    running: Option<WebRtcServer>,
    /// The section the server runs with (`None`: not running).
    applied: Option<WebRtcConfig>,
}

impl WebRtcService {
    /// A service with nothing running; the server installs itself in `registry`, where the
    /// `webrtc` outputs register their WHEP endpoints.
    #[must_use]
    pub fn new(registry: WebRtcRegistry) -> Self {
        Self {
            registry,
            running: None,
            applied: None,
        }
    }

    /// The bound UDP address of the running server.
    #[must_use]
    pub fn local_addr(&self) -> Option<std::net::SocketAddr> {
        self.running.as_ref().map(WebRtcServer::local_addr)
    }

    /// Brings the server in line with `config`.
    pub async fn apply(&mut self, config: &Config) {
        let used = config.streams.iter().any(|s| {
            s.enabled
                && s.outputs
                    .iter()
                    .any(|o| matches!(o, Output::WebRtc(_)) && o.enabled())
        });
        let want = used.then_some(&config.webrtc);
        if self.applied.as_ref() == want {
            return;
        }
        let restart = self.running.is_some() && want.is_some();
        self.stop().await;
        let Some(section) = want else { return };
        self.applied = Some(section.clone());
        let server = WebRtcServer::start(
            WebRtcServerConfig {
                listen: section.listen,
                public_ips: section.public_ips.clone(),
                stun_server: section.stun_server.clone(),
                max_sessions: usize::try_from(section.max_sessions).unwrap_or(usize::MAX),
                max_sessions_per_ip: usize::try_from(section.max_sessions_per_ip)
                    .unwrap_or(usize::MAX),
                tcp_listen: section.tcp_listen,
                ice_servers: section
                    .ice_servers
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| ice_server(i, s))
                    .collect(),
            },
            self.registry.clone(),
        )
        .await;
        match server {
            Ok(server) => {
                if restart {
                    tracing::info!("WebRTC server restarted with the new settings");
                }
                self.running = Some(server);
            }
            Err(e) => match section.tcp_listen {
                Some(tcp) => tracing::error!(
                    "WebRTC server not started on udp {} and tcp {tcp}: {e}",
                    section.listen
                ),
                None => {
                    tracing::error!("WebRTC server not started on udp {}: {e}", section.listen);
                }
            },
        }
    }

    /// Stops the server (shutdown, or no `webrtc` output left).
    pub async fn stop(&mut self) {
        if let Some(server) = self.running.take() {
            server.stop().await;
        }
        self.applied = None;
    }
}

/// `webrtc.ice_servers[i]` with its secrets resolved; `None` (logged) when a secret cannot
/// be resolved (an environment variable that is not set).
fn ice_server(i: usize, s: &IceServer) -> Option<IceServerConfig> {
    let resolve = |what: &str, secret: &gammity_config::Secret| match secret.resolve() {
        Ok(v) => Some(v.into_owned()),
        Err(e) => {
            tracing::error!("webrtc.ice_servers[{i}].{what}: {e}; viewers do not get this server");
            None
        }
    };
    let fixed = match (&s.username, &s.password) {
        (Some(user), Some(pass)) => Some((user.clone(), resolve("password", pass)?)),
        _ => None,
    };
    let secret = match &s.secret {
        Some(secret) => Some(resolve("secret", secret)?),
        None => None,
    };
    Some(IceServerConfig {
        urls: s.urls.clone(),
        fixed,
        secret,
        ttl: Duration::from_secs(u64::from(s.credential_ttl_s)),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(json: &str) -> Config {
        gammity_config::parse_str(json).unwrap()
    }

    const WITH: &str = r#"{ "version": 1, "webrtc": { "listen": "127.0.0.1:0" }, "streams": [ { "id": "tv",
        "inputs": [ { "type": "udp", "id": "in", "address": "239.255.1.1", "port": 5000 } ],
        "outputs": [ { "type": "webrtc", "id": "w" } ] } ] }"#;
    const WITHOUT: &str = r#"{ "version": 1, "webrtc": { "listen": "127.0.0.1:0" }, "streams": [ { "id": "tv",
        "inputs": [ { "type": "udp", "id": "in", "address": "239.255.1.1", "port": 5000 } ],
        "outputs": [ { "type": "http_ts", "id": "h" } ] } ] }"#;

    #[tokio::test]
    async fn runs_while_a_stream_has_a_webrtc_output() {
        let registry = WebRtcRegistry::new();
        let mut service = WebRtcService::new(registry.clone());
        service.apply(&config(WITHOUT)).await;
        assert!(service.local_addr().is_none());
        assert!(!registry.server_running());
        service.apply(&config(WITH)).await;
        let first = service.local_addr().unwrap();
        assert!(registry.server_running());
        // The same section: nothing restarts.
        service.apply(&config(WITH)).await;
        assert_eq!(service.local_addr(), Some(first));
        service.apply(&config(WITHOUT)).await;
        assert!(service.local_addr().is_none());
        assert!(!registry.server_running());
        service.apply(&config(WITH)).await;
        service.stop().await;
        assert!(!registry.server_running());
    }
}
