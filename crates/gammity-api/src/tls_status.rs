//! What the TLS listeners serve (`GET /tls`) and the expiry alert (`tls_cert_expiring`).
//!
//! The status reads the `cert`/`key` files of every listener with TLS: names, issuer, expiry,
//! fingerprint, and what is wrong with them. The watcher looks at them every hour and raises
//! `tls_cert_expiring` once per certificate when it enters the last
//! `monitoring.tls_expiry_days` days, and once more when it expired, so a renewal that did not
//! happen (certbot's timer, a manual upload) is noticed in time.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, SystemTime};

use gammity_config::model::{Config, ListenerRole};
use gammity_core::{StreamEvent, StreamEventKind, StreamId};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::listener_guard::effective_listeners;
use crate::tls_material::{CertSummary, Expectation, Finding, inspect_files};

/// How often the watcher looks at the certificates.
const WATCH_EVERY: Duration = Duration::from_secs(3600);
/// The first look after start.
const FIRST_LOOK: Duration = Duration::from_secs(30);

/// Where a listener's certificate comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Uploaded in the dashboard or through the API (`<data_dir>/tls/<name>`).
    Uploaded,
    /// Let's Encrypt through certbot (copied by the deploy hook, or in `/etc/letsencrypt`).
    Letsencrypt,
    /// The built-in ACME client (`tls.acme`): issued and renewed by gammity.
    Acme,
    /// Files the configuration names.
    File,
}

/// The TLS of one listener.
#[derive(Debug, Clone, Serialize)]
pub struct ListenerTls {
    /// The bound address.
    pub bind: String,
    /// Its roles.
    pub roles: Vec<String>,
    /// The certificate file.
    pub cert: String,
    /// The key file.
    pub key: String,
    /// Where the certificate comes from.
    pub source: Source,
    /// The chain as the files hold it, leaf first.
    pub chain: Vec<CertSummary>,
    /// The type of the key.
    pub key_type: Option<String>,
    /// Problems: a changed listener with these files would not start.
    pub errors: Vec<Finding>,
    /// Doubts: expiring soon, an incomplete chain, a name that does not match.
    pub warnings: Vec<Finding>,
}

/// A listener without TLS (it can get a certificate).
#[derive(Debug, Clone, Serialize)]
pub struct PlainListener {
    /// The bound address.
    pub bind: String,
    /// Its roles.
    pub roles: Vec<String>,
}

/// `GET /tls`.
#[derive(Debug, Clone, Serialize)]
pub struct TlsOverview {
    /// Listeners with TLS.
    pub listeners: Vec<ListenerTls>,
    /// Listeners without TLS.
    pub plain: Vec<PlainListener>,
    /// `monitoring.tls_expiry_days`.
    pub expiry_days: u32,
    /// The directory uploads are stored in (`<data_dir>/tls`).
    pub tls_dir: String,
    /// The directory certbot's webroot plugin writes to (`<data_dir>/acme-webroot`).
    pub acme_webroot: String,
    /// The listener that serves the ACME challenge (port 80 or the `acme` role), if any.
    pub challenge_listener: Option<String>,
    /// Where certbot is, as far as this process can see.
    pub certbot: Option<String>,
}

fn role_names(roles: &[ListenerRole]) -> Vec<String> {
    roles
        .iter()
        .map(|r| {
            serde_json::to_value(r)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        })
        .collect()
}

fn source_of(cert: &str, data_dir: &Path) -> Source {
    let path = Path::new(cert);
    if path.starts_with("/etc/letsencrypt") {
        return Source::Letsencrypt;
    }
    if path.starts_with(data_dir.join("tls")) {
        let marker = path.parent().map(|d| d.join("source"));
        if marker
            .and_then(|m| std::fs::read_to_string(m).ok())
            .is_some_and(|s| s.trim() == "letsencrypt")
        {
            return Source::Letsencrypt;
        }
        return Source::Uploaded;
    }
    Source::File
}

/// The hosts a listener is reached under, as far as its address says.
fn bind_hosts(ip: IpAddr) -> Vec<String> {
    let ip = ip.to_canonical();
    if ip.is_unspecified() || ip.is_loopback() {
        Vec::new()
    } else {
        vec![ip.to_string()]
    }
}

/// The overview of `config` (whose file is `config_path`). Blocking: reads the files.
#[must_use]
pub fn overview(config: &Config, config_path: &Path, now: SystemTime) -> TlsOverview {
    let data_dir = gammity_config::history::data_dir(config, config_path);
    let mut listeners = Vec::new();
    let mut plain = Vec::new();
    for l in effective_listeners(&config.http.listeners) {
        let Some(tls) = &l.tls else {
            plain.push(PlainListener {
                bind: l.bind.to_string(),
                roles: role_names(&l.roles),
            });
            continue;
        };
        let expect = Expectation {
            hosts: bind_hosts(l.bind.ip()),
            warn_days: config.monitoring.tls_expiry_days,
            now,
        };
        let a = inspect_files(Path::new(&tls.cert), Path::new(&tls.key), &expect);
        listeners.push(ListenerTls {
            bind: l.bind.to_string(),
            roles: role_names(&l.roles),
            cert: tls.cert.clone(),
            key: tls.key.clone(),
            source: if tls.acme.is_some() {
                Source::Acme
            } else {
                source_of(&tls.cert, &data_dir)
            },
            chain: a.chain.clone(),
            key_type: a.key_type,
            errors: a.errors,
            warnings: a.warnings,
        });
    }
    TlsOverview {
        listeners,
        plain,
        expiry_days: config.monitoring.tls_expiry_days,
        tls_dir: data_dir.join("tls").display().to_string(),
        acme_webroot: data_dir.join("acme-webroot").display().to_string(),
        challenge_listener: crate::acme::challenge_listener(config).map(|l| l.bind.to_string()),
        certbot: crate::acme::find_certbot(std::env::var_os("PATH").as_deref())
            .or_else(|| {
                [
                    "/usr/bin/certbot",
                    "/snap/bin/certbot",
                    "/usr/local/bin/certbot",
                ]
                .iter()
                .map(std::path::PathBuf::from)
                .find(|p| p.is_file())
            })
            .map(|p| p.display().to_string()),
    }
}

/// One alert the watcher raises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiryAlert {
    /// The listener.
    pub bind: String,
    /// The certificate.
    pub fingerprint: String,
    /// Expired already (else: expiring).
    pub expired: bool,
    /// For people.
    pub reason: String,
}

/// The certificates of `config` that are in their last `monitoring.tls_expiry_days` days or
/// expired. Blocking: reads the files.
#[must_use]
pub fn expiry_alerts(config: &Config, config_path: &Path, now: SystemTime) -> Vec<ExpiryAlert> {
    let days = config.monitoring.tls_expiry_days;
    if days == 0 {
        return Vec::new();
    }
    let overview = overview(config, config_path, now);
    let mut out = Vec::new();
    for l in overview.listeners {
        let Some(leaf) = l.chain.first() else {
            continue;
        };
        if leaf.days_left >= i64::from(days) {
            continue;
        }
        let names = leaf.names.join(", ");
        let expired = leaf.days_left < 0
            || l.errors
                .iter()
                .any(|e| e.kind == crate::tls_material::FindingKind::Expired);
        let mut reason = if expired {
            format!(
                "the TLS certificate of listener {} ({names}) expired on {}",
                l.bind, leaf.not_after
            )
        } else {
            format!(
                "the TLS certificate of listener {} ({names}) expires in {} day(s), on {}",
                l.bind, leaf.days_left, leaf.not_after
            )
        };
        if l.source == Source::Acme {
            reason.push_str(
                "; the built-in ACME client did not renew it in time: see Settings, HTTPS for \
                 its last error, or choose Renew now",
            );
        } else if l.source == Source::Letsencrypt {
            reason.push_str(
                "; certbot did not renew it in time: check `systemctl list-timers certbot` and \
                 `journalctl -u certbot`, or run `certbot renew` as root",
            );
        } else {
            reason.push_str("; upload a renewed certificate");
        }
        out.push(ExpiryAlert {
            bind: l.bind,
            fingerprint: leaf.fingerprint_sha256.clone(),
            expired,
            reason,
        });
    }
    out
}

/// Remembers which alerts were raised, so each certificate alerts once per state.
#[derive(Debug, Default)]
pub struct ExpiryTracker {
    raised: HashSet<(String, String, bool)>,
}

impl ExpiryTracker {
    /// The alerts of `found` that were not raised yet.
    pub fn due(&mut self, found: Vec<ExpiryAlert>) -> Vec<ExpiryAlert> {
        found
            .into_iter()
            .filter(|a| {
                self.raised
                    .insert((a.bind.clone(), a.fingerprint.clone(), a.expired))
            })
            .collect()
    }
}

/// Looks at the certificates every hour and raises `tls_cert_expiring`.
pub fn spawn_expiry_watch(api: ApiState, cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut tracker = ExpiryTracker::default();
        let mut wait = FIRST_LOOK;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            wait = WATCH_EVERY;
            let store = api.config().clone();
            let found = tokio::task::spawn_blocking(move || {
                expiry_alerts(&store.config(), store.path(), SystemTime::now())
            })
            .await
            .unwrap_or_default();
            for alert in tracker.due(found) {
                tracing::warn!(bind = %alert.bind, "{}", alert.reason);
                api.runtime().events().send(StreamEvent {
                    stream: StreamId::new(""),
                    kind: StreamEventKind::TlsCertExpiring,
                    input: Some(alert.bind.clone()),
                    from: None,
                    reason: alert.reason,
                    at_ms: crate::listener_guard::now_ms(),
                    switch: None,
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, KeyPair, date_time_ymd};

    fn setup(tag: &str, expired: bool) -> (std::path::PathBuf, Config) {
        let d = std::env::temp_dir().join(format!("gammity-ts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("data/tls/x")).unwrap();
        let key = KeyPair::generate().unwrap();
        let mut p = CertificateParams::new(vec!["tv.example.com".to_owned()]).unwrap();
        p.not_before = date_time_ymd(2025, 1, 1);
        p.not_after = if expired {
            date_time_ymd(2026, 1, 1)
        } else {
            date_time_ymd(2099, 1, 1)
        };
        let cert = p.self_signed(&key).unwrap();
        let c = d.join("data/tls/x/fullchain.pem");
        let k = d.join("data/tls/x/privkey.pem");
        std::fs::write(&c, cert.pem()).unwrap();
        std::fs::write(&k, key.serialize_pem()).unwrap();
        let text = format!(
            r#"{{ "version": 1, "http": {{ "listeners": [
                {{ "bind": "0.0.0.0:8443", "tls": {{ "cert": "{}", "key": "{}" }} }},
                {{ "bind": "127.0.0.1:8000" }} ] }}, "streams": [] }}"#,
            c.display(),
            k.display()
        );
        (
            d.join("gammity.json"),
            gammity_config::parse_str(&text).unwrap(),
        )
    }

    #[test]
    fn the_overview_shows_names_expiry_fingerprint_and_source() {
        let (path, config) = setup("overview", false);
        let o = overview(&config, &path, SystemTime::now());
        assert_eq!(o.listeners.len(), 1);
        assert_eq!(o.plain.len(), 1);
        let l = &o.listeners[0];
        assert_eq!(l.source, Source::Uploaded);
        assert_eq!(l.chain[0].names, vec!["tv.example.com"]);
        assert_eq!(l.chain[0].fingerprint_sha256.len(), 95);
        assert!(l.chain[0].not_after.starts_with("2099-01-01"));
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(o.expiry_days, 14);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn expiring_and_expired_certificates_alert_once_each() {
        let (path, config) = setup("expiry", false);
        // 2098-12-25: the certificate ends on 2099-01-01, 7 days later.
        let late = SystemTime::UNIX_EPOCH + Duration::from_secs(4_070_304_000);
        let alerts = expiry_alerts(&config, &path, late);
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(!alerts[0].expired);
        assert!(
            alerts[0].reason.contains("expires in 7 day(s)"),
            "{}",
            alerts[0].reason
        );
        let mut tracker = ExpiryTracker::default();
        assert_eq!(tracker.due(alerts.clone()).len(), 1);
        assert!(tracker.due(alerts).is_empty(), "raised once");
        assert!(expiry_alerts(&config, &path, SystemTime::now()).is_empty());

        let (path2, old) = setup("expired", true);
        let alerts = expiry_alerts(&old, &path2, SystemTime::now());
        assert!(alerts[0].expired);
        assert!(alerts[0].reason.contains("expired on 2026-01-01"));
        assert_eq!(tracker.due(alerts).len(), 1);
        let mut off = old;
        off.monitoring.tls_expiry_days = 0;
        assert!(expiry_alerts(&off, &path2, SystemTime::now()).is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(path2.parent().unwrap()).unwrap();
    }
}
