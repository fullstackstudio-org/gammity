//! The built-in ACME client (Let's Encrypt): listeners with `tls.acme` get their certificate
//! and its renewals without certbot.
//!
//! - **Issue on save**: a listener with `tls.acme` starts with a self-signed placeholder
//!   ([`store::ensure_placeholder`]) and the client asks the CA at once.
//! - **Renewal**: from 30 days before expiry. The client looks twice a day (with jitter), at
//!   every config change, and when the next renewal or retry is due ([`schedule`]).
//! - **Failures** back off (10 minutes doubling up to a day; longer when the CA answers with
//!   a rate limit), are logged, shown in the status, and alerted as `listener_failed`; a
//!   certificate that still runs out raises `tls_cert_expiring` like any other.
//! - **Challenge**: HTTP-01, answered from memory ([`client::Challenges`]) on every listener
//!   on port 80 and every listener with the `acme` role (the route that also serves
//!   certbot's webroot).
//! - **Install**: the issued pair is checked like an upload and written over the listener's
//!   `cert`/`key` (the key first, each file atomically); the listener's file watcher loads
//!   it, open connections keep the old certificate.
//! - **Cluster**: `http` is never shared between nodes, so every node looks after the
//!   certificates of its own listeners; two nodes never order the same listener's
//!   certificate.
//!
//! The account key and the certificate keys never reach the log or the API.

pub mod client;
pub mod schedule;
pub mod store;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use gammity_config::model::{Config, ListenerRole, TlsAcme};
use serde::Serialize;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::acme::DnsCheck;
use crate::listener_guard::{effective_listeners, now_ms};
use client::{Challenges, Phase};
use schedule::{History, OnDisk};

/// The first look after start.
const FIRST_LOOK: Duration = Duration::from_secs(20);

/// One certificate the client looks after (listeners that share `cert` share it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The certificate file (also the id of the certificate).
    pub cert: PathBuf,
    /// The key file.
    pub key: PathBuf,
    /// What to ask for.
    pub acme: TlsAcme,
    /// The listeners (binds) that use it.
    pub listeners: Vec<String>,
}

/// The certificates of the listeners of `config` that use the ACME client.
#[must_use]
pub fn targets(config: &Config) -> Vec<Target> {
    let mtls_cluster = config.cluster.as_ref().is_some_and(|c| c.tls.is_some());
    let mut out: Vec<Target> = Vec::new();
    for l in effective_listeners(&config.http.listeners) {
        if mtls_cluster && l.roles.contains(&ListenerRole::Cluster) {
            continue;
        }
        let Some(tls) = &l.tls else { continue };
        let Some(acme) = &tls.acme else { continue };
        if tls.cert.is_empty() || tls.key.is_empty() {
            continue;
        }
        let cert = PathBuf::from(&tls.cert);
        if let Some(t) = out.iter_mut().find(|t| t.cert == cert) {
            t.listeners.push(l.bind.to_string());
            continue;
        }
        out.push(Target {
            cert,
            key: PathBuf::from(&tls.key),
            acme: acme.clone(),
            listeners: vec![l.bind.to_string()],
        });
    }
    out
}

/// Writes the placeholder of every ACME listener of `config` that has no files yet, so the
/// listener can start before its first certificate. Blocking.
pub fn ensure_placeholders(config: &Config) {
    for t in targets(config) {
        match store::ensure_placeholder(&t.cert, &t.key, &t.acme.domains) {
            Ok(true) => tracing::info!(
                cert = %t.cert.display(),
                "a self-signed placeholder serves until the ACME certificate arrives"
            ),
            Ok(false) => {}
            Err(e) => tracing::warn!(cert = %t.cert.display(), "{e}"),
        }
    }
}

/// Where a certificate stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// No certificate from the CA yet (the placeholder serves); an order is due or running.
    Pending,
    /// A valid certificate; renewed automatically.
    Valid,
    /// A valid certificate, and its renewal runs now.
    Renewing,
    /// The last attempt failed; retried after a backoff.
    Failed,
}

/// The status of one certificate (`GET /tls/acme`).
#[derive(Debug, Clone, Serialize)]
pub struct CertStatus {
    /// The certificate file (the id of the certificate).
    pub cert: String,
    /// The key file.
    pub key: String,
    /// The listeners that use it.
    pub listeners: Vec<String>,
    /// The domains asked for.
    pub domains: Vec<String>,
    /// The account address.
    pub email: String,
    /// The staging CA.
    pub staging: bool,
    /// The ACME directory.
    pub directory: String,
    /// The DNS check before an order is off.
    pub skip_dns_check: bool,
    /// Where it stands.
    pub state: State,
    /// What a running order does now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<Phase>,
    /// The issuer of the certificate in use (none for the placeholder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// The names of the certificate in use.
    pub names: Vec<String>,
    /// Its end of validity (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_after_ms: Option<u64>,
    /// Whole days left.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days_left: Option<i64>,
    /// Renewal is automatic (always, while `tls.acme` is set).
    pub auto_renew: bool,
    /// When the client asks the CA next (Unix ms).
    pub next_attempt_ms: u64,
    /// The last attempt began (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_ms: Option<u64>,
    /// The last certificate was installed (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<u64>,
    /// Why the last attempt failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Failed attempts in a row.
    pub failures: u32,
    /// The DNS check of the last attempt.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dns: Vec<DnsCheck>,
}

#[derive(Debug, Clone, Default)]
struct Live {
    running: bool,
    phase: Option<Phase>,
    dns: Vec<DnsCheck>,
}

#[derive(Debug, Default)]
struct Inner {
    challenges: Challenges,
    live: Mutex<HashMap<PathBuf, Live>>,
    forced: Mutex<HashSet<PathBuf>>,
    wake: Notify,
}

/// The built-in ACME client of this node.
#[derive(Debug, Clone, Default)]
pub struct Manager {
    inner: Arc<Inner>,
}

/// Why a request to order now was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// No listener uses the ACME client with this certificate.
    Unknown,
    /// An order for it runs already.
    Running,
}

impl Manager {
    /// The HTTP-01 answers of the orders in progress.
    #[must_use]
    pub fn challenges(&self) -> &Challenges {
        &self.inner.challenges
    }

    /// Asks for the certificate `cert` now, whatever the schedule and the backoff say.
    ///
    /// # Errors
    ///
    /// [`RequestError::Running`] while an order for it runs.
    pub fn request(&self, cert: &Path) -> Result<(), RequestError> {
        if self.live(cert).running {
            return Err(RequestError::Running);
        }
        self.inner
            .forced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(cert.to_path_buf());
        self.inner.wake.notify_one();
        Ok(())
    }

    fn take_forced(&self, cert: &Path) -> bool {
        self.inner
            .forced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(cert)
    }

    fn is_forced(&self, cert: &Path) -> bool {
        self.inner
            .forced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(cert)
    }

    fn live(&self, cert: &Path) -> Live {
        self.inner
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(cert)
            .cloned()
            .unwrap_or_default()
    }

    fn update(&self, cert: &Path, f: impl FnOnce(&mut Live)) {
        let mut map = self
            .inner
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        f(map.entry(cert.to_path_buf()).or_default());
    }

    /// The status of every certificate of `config`. Blocking: reads the files.
    #[must_use]
    pub fn status(&self, config: &Config, now: SystemTime) -> Vec<CertStatus> {
        let now_ms = unix_ms(now);
        targets(config)
            .into_iter()
            .map(|t| {
                let (disk, leaf) = store::on_disk(&t.cert, &t.key, now);
                let history = store::load_history(&t.cert);
                let live = self.live(&t.cert);
                let next = if live.running || self.is_forced(&t.cert) {
                    now_ms
                } else {
                    schedule::next_attempt_ms(&disk, &t.acme.domains, &history, now_ms)
                };
                let valid =
                    matches!(&disk, OnDisk::Issued { not_after_ms, .. } if *not_after_ms > now_ms);
                let state = if live.running || self.is_forced(&t.cert) {
                    if valid {
                        State::Renewing
                    } else {
                        State::Pending
                    }
                } else if history.failures > 0 {
                    State::Failed
                } else if valid {
                    State::Valid
                } else {
                    State::Pending
                };
                let real = matches!(disk, OnDisk::Issued { .. });
                CertStatus {
                    cert: t.cert.display().to_string(),
                    key: t.key.display().to_string(),
                    listeners: t.listeners,
                    domains: t.acme.domains.clone(),
                    email: t.acme.email.clone(),
                    staging: t.acme.staging,
                    directory: t.acme.directory_url().to_owned(),
                    skip_dns_check: t.acme.skip_dns_check,
                    state,
                    phase: live.phase.filter(|_| live.running),
                    issuer: leaf.as_ref().filter(|_| real).map(|l| l.issuer.clone()),
                    names: leaf
                        .as_ref()
                        .filter(|_| real)
                        .map(|l| l.names.clone())
                        .unwrap_or_default(),
                    not_after_ms: match disk {
                        OnDisk::Issued { not_after_ms, .. } => Some(not_after_ms),
                        _ => None,
                    },
                    days_left: leaf.as_ref().filter(|_| real).map(|l| l.days_left),
                    auto_renew: true,
                    next_attempt_ms: next,
                    last_attempt_ms: history.last_attempt_ms,
                    last_success_ms: history.last_success_ms,
                    last_error: history.last_error.clone(),
                    failures: history.failures,
                    dns: live.dns,
                }
            })
            .collect()
    }

    /// Runs the client until `cancel` fires.
    pub fn spawn(&self, api: ApiState, cancel: CancellationToken) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut events = api.config().subscribe();
            let mut wait_until = now_ms().saturating_add(ms(FIRST_LOOK));
            loop {
                let wait = Duration::from_millis(wait_until.saturating_sub(now_ms()));
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(wait) => {}
                    () = this.inner.wake.notified() => {}
                    r = events.recv() => {
                        if matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                            // No more config events: keep going on the timer alone.
                            events = tokio::sync::broadcast::channel(1).1;
                        }
                    }
                }
                wait_until = this.round(&api, &cancel).await;
            }
        });
    }

    /// One look at every certificate: orders what is due (one at a time). Returns when to
    /// look next.
    async fn round(&self, api: &ApiState, cancel: &CancellationToken) -> u64 {
        let config = api.config().config();
        let data_dir = gammity_config::history::data_dir(&config, api.config().path());
        let list = targets(&config);
        {
            let config = Arc::clone(&config);
            let _ = tokio::task::spawn_blocking(move || ensure_placeholders(&config)).await;
        }
        let mut next = schedule::regular_check(now_ms(), jitter());
        for t in list {
            if cancel.is_cancelled() {
                break;
            }
            let probe = t.clone();
            let (disk, history) = tokio::task::spawn_blocking(move || {
                (
                    store::on_disk(&probe.cert, &probe.key, SystemTime::now()).0,
                    store::load_history(&probe.cert),
                )
            })
            .await
            .unwrap_or((OnDisk::Missing, History::default()));
            let now = now_ms();
            let forced = self.take_forced(&t.cert);
            let need = schedule::needs_certificate(&disk, &t.acme.domains, now);
            let due = schedule::next_attempt_ms(&disk, &t.acme.domains, &history, now);
            if forced || (need && due <= now) {
                if forced {
                    // A request from the dashboard comes with a config change: give the
                    // listeners (the challenge listener on port 80 among them) a moment.
                    self.update(&t.cert, |l| {
                        l.running = true;
                        l.phase = Some(Phase::CheckingDns);
                    });
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                let outcome = self.order(api, &data_dir, &t, history).await;
                if let Err(e) = outcome {
                    // The retry comes after the backoff the history now holds.
                    let h = store::load_history(&t.cert);
                    next = next.min(schedule::next_attempt_ms(
                        &disk,
                        &t.acme.domains,
                        &h,
                        now_ms(),
                    ));
                    tracing::debug!(cert = %t.cert.display(), "next ACME attempt after: {e}");
                }
            } else {
                next = next.min(due);
            }
        }
        next
    }

    /// Orders the certificate of `t` and installs it; keeps the history. Returns the error
    /// message of a failure.
    async fn order(
        &self,
        api: &ApiState,
        data_dir: &Path,
        t: &Target,
        mut history: History,
    ) -> Result<(), String> {
        let started = now_ms();
        self.update(&t.cert, |l| {
            l.running = true;
            l.phase = Some(Phase::CheckingDns);
            l.dns = Vec::new();
        });
        history.last_attempt_ms = Some(started);
        if !schedule::same_names(&history.domains, &t.acme.domains) {
            history.failures = 0;
            history.retry_not_before_ms = None;
        }
        history.domains = t.acme.domains.clone();
        let names = t.acme.domains.join(", ");
        tracing::info!(domains = %names, directory = t.acme.directory_url(), "requesting a certificate (ACME)");
        let result = self.attempt(data_dir, t).await;
        match &result {
            Ok(()) => {
                history.failures = 0;
                history.last_error = None;
                history.retry_not_before_ms = None;
                history.last_success_ms = Some(now_ms());
                tracing::info!(domains = %names, cert = %t.cert.display(), "ACME certificate installed");
            }
            Err(e) => {
                history.failures = history.failures.saturating_add(1);
                history.last_error = Some(e.message.clone());
                history.retry_not_before_ms =
                    e.rate_limited.map(|d| now_ms().saturating_add(ms(d)));
                let retry = schedule::next_attempt_ms(
                    &OnDisk::Missing,
                    &t.acme.domains,
                    &history,
                    now_ms(),
                );
                let reason = format!(
                    "Let's Encrypt (ACME) could not get a certificate for {names}: {}; next attempt in {} minute(s)",
                    e.message,
                    retry.saturating_sub(now_ms()) / 60_000
                );
                tracing::warn!(cert = %t.cert.display(), "{reason}");
                for bind in &t.listeners {
                    crate::listener_guard::notify(api, bind, reason.clone());
                }
            }
        }
        let cert = t.cert.clone();
        let saved = tokio::task::spawn_blocking(move || store::save_history(&cert, &history)).await;
        if let Ok(Err(e)) = saved {
            tracing::warn!("{e}");
        }
        self.update(&t.cert, |l| {
            l.running = false;
            l.phase = None;
        });
        result.map_err(|e| e.message)
    }

    async fn attempt(&self, data_dir: &Path, t: &Target) -> Result<(), client::IssueError> {
        if !t.acme.skip_dns_check {
            let domains = t.acme.domains.clone();
            let dns = tokio::task::spawn_blocking(move || {
                crate::acme::dns_check(&domains, &crate::acme::host_addresses())
            })
            .await
            .unwrap_or_default();
            self.update(&t.cert, |l| l.dns = dns.clone());
            let wrong: Vec<String> = dns
                .iter()
                .filter(|c| !c.ok)
                .map(|c| format!("{} {}", c.domain, c.verdict))
                .collect();
            if !wrong.is_empty() {
                return Err(client::IssueError {
                    message: format!(
                        "DNS does not point here: {} (behind a NAT or proxy gammity cannot see \
                         through? turn on skip_dns_check)",
                        wrong.join("; ")
                    ),
                    rate_limited: None,
                });
            }
        }
        let account = store::account_path(data_dir, t.acme.directory_url());
        let this = self.clone();
        let id = t.cert.clone();
        let phase = move |p: Phase| this.update(&id, |l| l.phase = Some(p));
        let issued = client::issue(
            t.acme.directory_url(),
            t.acme.email.trim(),
            &t.acme.domains,
            &account,
            self.challenges(),
            &phase,
        )
        .await?;
        phase(Phase::Installing);
        let (cert, key) = (t.cert.clone(), t.key.clone());
        tokio::task::spawn_blocking(move || {
            store::install(
                &cert,
                &key,
                &issued.chain_pem,
                &issued.key_pem,
                SystemTime::now(),
            )
        })
        .await
        .map_err(|_| client::IssueError {
            message: "the certificate could not be written".to_owned(),
            rate_limited: None,
        })?
        .map(|_| ())
        .map_err(|message| client::IssueError {
            message,
            rate_limited: None,
        })
    }
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, ms)
}

/// A number in `0..=1` for the jitter of the regular check.
fn jitter() -> f64 {
    let mut b = [0u8; 2];
    if getrandom::fill(&mut b).is_err() {
        return 0.5;
    }
    f64::from(u16::from_le_bytes(b)) / f64::from(u16::MAX)
}

#[cfg(test)]
mod tests;
