//! Lock-out protection: the TLS files of the HTTP listeners are loaded and checked before a
//! config that uses them is accepted (`gammity check`, every reload and every API change, see
//! [`gammity_config::ConfigStore::set_extra_check`]).
//!
//! A listener whose definition is new or changed must point at a usable pair: readable files,
//! a chain that parses and starts with the server certificate, the private key of that
//! certificate, and a certificate that is valid now. Anything else is an error, so the change
//! is refused and the running listener keeps serving. A listener that did not change is only
//! warned about (its running certificate stays in use; an unrelated change must not be refused
//! because a certificate expired). A certificate that expires within
//! `monitoring.tls_expiry_days` is a warning either way.

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use gammity_config::model::{Config, Listener, ListenerRole};
use gammity_config::{ExtraCheck, Issue};

use crate::tls_material::{Expectation, FindingKind, inspect_files};

/// The findings for the listeners of `next`; `running` is the config that runs now (`None`
/// for `gammity check`: everything counts as new).
#[must_use]
pub fn check(running: Option<&Config>, next: &Config) -> Vec<Issue> {
    check_at(running, next, SystemTime::now())
}

/// [`check`] at a given time.
#[must_use]
pub fn check_at(running: Option<&Config>, next: &Config, now: SystemTime) -> Vec<Issue> {
    let mut out = Vec::new();
    let mtls_cluster = next.cluster.as_ref().is_some_and(|c| c.tls.is_some());
    for (i, l) in next.http.listeners.iter().enumerate() {
        let Some(tls) = &l.tls else {
            continue;
        };
        // A cluster listener under `cluster.tls` uses the cluster's certificate (validation
        // refuses a `tls` of its own there).
        if mtls_cluster && l.roles.contains(&ListenerRole::Cluster) {
            continue;
        }
        if tls.cert.is_empty() || tls.key.is_empty() {
            continue;
        }
        // The built-in ACME client writes a placeholder before the listener starts and the
        // certificate after: files that do not exist yet are expected.
        if tls.acme.is_some() && !(Path::new(&tls.cert).exists() && Path::new(&tls.key).exists()) {
            out.push(Issue::warning(
                format!("http.listeners[{i}].tls"),
                format!(
                    "listener {}: no certificate yet; a self-signed placeholder serves until the \
                     ACME CA issues one",
                    l.bind
                ),
            ));
            continue;
        }
        let changed = running.is_none_or(|r| !unchanged(l, &r.http.listeners));
        let expect = Expectation {
            hosts: Vec::new(),
            warn_days: next.monitoring.tls_expiry_days,
            now,
        };
        let analysis = inspect_files(Path::new(&tls.cert), Path::new(&tls.key), &expect);
        let base = format!("http.listeners[{i}].tls");
        for e in &analysis.errors {
            let path = match e.kind {
                FindingKind::NoKey | FindingKind::KeyMismatch => format!("{base}.key"),
                FindingKind::Unreadable if e.message.contains("private key") => {
                    format!("{base}.key")
                }
                _ => format!("{base}.cert"),
            };
            let message = format!("listener {}: {}", l.bind, e.message);
            if changed {
                out.push(Issue::error(path, message));
            } else {
                out.push(Issue::warning(
                    path,
                    format!("{message} (the running certificate stays in use)"),
                ));
            }
        }
        if analysis.errors.is_empty() {
            for w in analysis
                .warnings
                .iter()
                .filter(|w| w.kind == FindingKind::Expiring)
            {
                out.push(Issue::warning(
                    format!("{base}.cert"),
                    format!("listener {}: {}", l.bind, w.message),
                ));
            }
        }
    }
    out
}

/// Whether `l` runs unchanged: the same definition is in `running`.
fn unchanged(l: &Listener, running: &[Listener]) -> bool {
    running.iter().any(|r| r == l)
}

/// [`check`] as the store's extra check.
#[must_use]
pub fn extra_check() -> Arc<ExtraCheck> {
    Arc::new(check)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, KeyPair, date_time_ymd};

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("gammity-lc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn pair(d: &Path, name: &str, expired: bool) -> (String, String) {
        let key = KeyPair::generate().unwrap();
        let mut p = CertificateParams::new(vec![format!("{name}.example.com")]).unwrap();
        if expired {
            p.not_before = date_time_ymd(2020, 1, 1);
            p.not_after = date_time_ymd(2021, 1, 1);
        }
        let cert = p.self_signed(&key).unwrap();
        let c = d.join(format!("{name}.pem"));
        let k = d.join(format!("{name}.key"));
        std::fs::write(&c, cert.pem()).unwrap();
        std::fs::write(&k, key.serialize_pem()).unwrap();
        (c.display().to_string(), k.display().to_string())
    }

    fn config(listeners: &str) -> Config {
        gammity_config::parse_str(&format!(
            r#"{{ "version": 1, "http": {{ "listeners": [{listeners}] }}, "streams": [] }}"#
        ))
        .unwrap()
    }

    fn listener(bind: &str, cert: &str, key: &str) -> String {
        format!(r#"{{ "bind": "{bind}", "tls": {{ "cert": "{cert}", "key": "{key}" }} }}"#)
    }

    #[test]
    fn an_acme_listener_without_files_yet_is_only_a_warning() {
        let d = dir("acme");
        let c = d.join("acme/fullchain.pem");
        let k = d.join("acme/privkey.pem");
        let next = config(&format!(
            r#"{{ "bind": "0.0.0.0:8443", "tls": {{ "cert": "{}", "key": "{}",
                "acme": {{ "domains": ["tv.example.com"], "email": "ops@example.com" }} }} }}"#,
            c.display(),
            k.display()
        ));
        let issues = check(None, &next);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(!issues[0].is_error(), "{issues:?}");
        // Without `acme` the same listener is refused.
        let plain = config(&listener(
            "0.0.0.0:8443",
            &c.display().to_string(),
            &k.display().to_string(),
        ));
        assert!(check(None, &plain).iter().any(Issue::is_error));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_good_pair_passes_and_a_mismatched_key_is_an_error() {
        let d = dir("mismatch");
        let (c1, k1) = pair(&d, "a", false);
        let (_, k2) = pair(&d, "b", false);
        let good = config(&listener("127.0.0.1:8443", &c1, &k1));
        assert!(check(None, &good).is_empty(), "{:?}", check(None, &good));
        let bad = config(&listener("127.0.0.1:8443", &c1, &k2));
        let issues = check(Some(&good), &bad);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].is_error());
        assert_eq!(issues[0].path, "http.listeners[0].tls.key");
        assert!(
            issues[0].message.contains("does not belong"),
            "{}",
            issues[0].message
        );
    }

    #[test]
    fn unreadable_and_expired_are_errors_for_new_listeners_only() {
        let d = dir("expired");
        let (c, k) = pair(&d, "old", true);
        let next = config(&listener("127.0.0.1:8443", &c, &k));
        let issues = check(None, &next);
        assert!(
            issues
                .iter()
                .any(|i| i.is_error() && i.message.contains("expired"))
        );
        // The same listener already runs: a warning, so other changes still go through.
        let issues = check(Some(&next), &next);
        assert!(!issues.is_empty());
        assert!(issues.iter().all(|i| !i.is_error()), "{issues:?}");

        let missing = config(&listener("127.0.0.1:8443", "/nonexistent/c.pem", &k));
        let issues = check(None, &missing);
        assert!(issues[0].is_error());
        assert_eq!(issues[0].path, "http.listeners[0].tls.cert");
        assert!(issues[0].message.contains("cannot read the certificate"));
    }

    #[test]
    fn expiring_soon_is_a_warning() {
        let d = dir("soon");
        let (c, k) = pair(&d, "soon", false);
        let next = config(&listener("127.0.0.1:8443", &c, &k));
        // rcgen's default validity ends in 4096: look from 5 days before.
        let end = crate::tls_material::summarize_der(
            &std::fs::read(&c)
                .map(|pem| {
                    rustls::pki_types::CertificateDer::from_pem_slice(&pem)
                        .unwrap()
                        .to_vec()
                })
                .unwrap(),
            SystemTime::now(),
        )
        .unwrap()
        .not_after_unix;
        let now = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(u64::try_from(end).unwrap() - 5 * 86_400);
        let issues = check_at(None, &next, now);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(!issues[0].is_error());
        assert!(issues[0].message.contains("expires in 5 day(s)"));
    }

    use rustls::pki_types::pem::PemObject;
}
