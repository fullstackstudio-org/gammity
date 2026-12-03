//! The files of the built-in ACME client: the listener's `cert`/`key` pair (written
//! atomically, the key first, through [`crate::tls_material::write_private`]), the self-signed
//! placeholder that lets a listener start before its first certificate arrives, the history
//! of attempts next to the certificate (`acme-status.json`), and the ACME accounts in
//! `<data_dir>/acme/` (mode 0600: they hold the account key).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sha2::{Digest as _, Sha256};

use super::schedule::{History, OnDisk};
use crate::tls_material::{self, CertSummary, Expectation, FindingKind, InputFile};

/// The common name of the placeholder certificate.
pub const PLACEHOLDER_CN: &str = "gammity placeholder (waiting for the ACME certificate)";

/// The file next to the certificate that keeps the history of attempts.
pub const STATUS_FILE: &str = "acme-status.json";

/// What the `cert`/`key` pair on disk is, with the leaf when there is one.
#[must_use]
pub fn on_disk(cert: &Path, key: &Path, now: SystemTime) -> (OnDisk, Option<CertSummary>) {
    let expect = Expectation {
        hosts: Vec::new(),
        warn_days: 0,
        now,
    };
    let a = tls_material::inspect_files(cert, key, &expect);
    let leaf = a.leaf().cloned();
    let broken = a.errors.iter().any(|e| {
        !matches!(
            e.kind,
            FindingKind::Expired | FindingKind::NotYetValid | FindingKind::Expiring
        )
    });
    let disk = match &leaf {
        None => OnDisk::Missing,
        Some(_) if broken => OnDisk::Missing,
        Some(l) if l.common_name.as_deref() == Some(PLACEHOLDER_CN) => OnDisk::Placeholder,
        Some(l) => OnDisk::Issued {
            names: l.names.clone(),
            not_after_ms: u64::try_from(l.not_after_unix.max(0))
                .unwrap_or(0)
                .saturating_mul(1000),
        },
    };
    (disk, leaf)
}

/// Writes a self-signed placeholder for `domains` when `cert` or `key` does not exist yet, so
/// the listener can start (browsers warn until the real certificate replaces it). Returns
/// whether it wrote one.
///
/// # Errors
///
/// The directory or the files cannot be written, or the certificate cannot be made.
pub fn ensure_placeholder(cert: &Path, key: &Path, domains: &[String]) -> Result<bool, String> {
    if cert.exists() && key.exists() {
        return Ok(false);
    }
    let pair = rcgen::KeyPair::generate().map_err(|e| format!("cannot make a key: {e}"))?;
    let names: Vec<String> = if domains.is_empty() {
        vec!["localhost".to_owned()]
    } else {
        domains.to_vec()
    };
    let mut params = rcgen::CertificateParams::new(names)
        .map_err(|e| format!("cannot make the placeholder: {e}"))?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, PLACEHOLDER_CN);
    let now = SystemTime::now();
    params.not_before = (now - Duration::from_secs(24 * 3600)).into();
    params.not_after = (now + Duration::from_secs(365 * 24 * 3600)).into();
    let made = params
        .self_signed(&pair)
        .map_err(|e| format!("cannot make the placeholder: {e}"))?;
    for path in [cert, key] {
        if let Some(dir) = path.parent() {
            tls_material::create_private_dir(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
    }
    tls_material::write_private(key, pair.serialize_pem().as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", key.display()))?;
    tls_material::write_private(cert, made.pem().as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", cert.display()))?;
    Ok(true)
}

/// Checks the issued chain and key like an upload (the key belongs to the leaf, the chain
/// starts with it and is valid now) and writes them over `cert` and `key`, the key first.
/// The listener's file watcher loads the new pair within seconds; open connections keep the
/// old certificate.
///
/// # Errors
///
/// The pair is not usable (nothing is written) or cannot be written.
pub fn install(
    cert: &Path,
    key: &Path,
    chain_pem: &str,
    key_pem: &str,
    now: SystemTime,
) -> Result<CertSummary, String> {
    let files = [
        InputFile {
            name: "fullchain.pem".to_owned(),
            data: chain_pem.as_bytes().to_vec(),
        },
        InputFile {
            name: "privkey.pem".to_owned(),
            data: key_pem.as_bytes().to_vec(),
        },
    ];
    let expect = Expectation {
        hosts: Vec::new(),
        warn_days: 0,
        now,
    };
    let analysis = tls_material::analyze(&files, None, &expect);
    let (Some(material), Some(leaf)) = (analysis.material(), analysis.leaf()) else {
        return Err(format!(
            "the CA sent a certificate that cannot be used: {}",
            analysis.error_text()
        ));
    };
    for path in [cert, key] {
        if let Some(dir) = path.parent() {
            tls_material::create_private_dir(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
    }
    tls_material::write_private(key, material.key_pem().as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", key.display()))?;
    tls_material::write_private(cert, material.fullchain_pem().as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", cert.display()))?;
    Ok(leaf.clone())
}

/// Where the history of the certificate `cert` is kept.
#[must_use]
pub fn status_path(cert: &Path) -> PathBuf {
    cert.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(STATUS_FILE)
}

/// The history of `cert` (empty when there is none or it cannot be read).
#[must_use]
pub fn load_history(cert: &Path) -> History {
    std::fs::read(status_path(cert))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Stores the history of `cert`.
///
/// # Errors
///
/// The file cannot be written.
pub fn save_history(cert: &Path, history: &History) -> Result<(), String> {
    let path = status_path(cert);
    if let Some(dir) = path.parent() {
        tls_material::create_private_dir(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(history).map_err(|e| e.to_string())?;
    tls_material::write_private(&path, &bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The directory of the ACME accounts: `<data_dir>/acme`.
#[must_use]
pub fn acme_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("acme")
}

/// The account file for the CA at `directory_url`: one account per CA and node.
#[must_use]
pub fn account_path(data_dir: &Path, directory_url: &str) -> PathBuf {
    let digest = Sha256::digest(directory_url.as_bytes());
    let tag: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    acme_dir(data_dir).join(format!("account-{tag}.json"))
}

/// Where a listener's certificate goes when the dashboard sets up the ACME client:
/// `<data_dir>/acme/<first domain>/fullchain.pem` and `privkey.pem`.
#[must_use]
pub fn cert_paths(data_dir: &Path, first_domain: &str) -> (PathBuf, PathBuf) {
    let name = tls_material::dir_name(None, first_domain);
    let dir = acme_dir(data_dir).join(name);
    (dir.join("fullchain.pem"), dir.join("privkey.pem"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("gammity-acme-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_placeholder_is_written_once_and_recognised() {
        let d = dir("placeholder");
        let (cert, key) = cert_paths(&d, "tv.example.com");
        let names = vec!["tv.example.com".to_owned()];
        assert_eq!(on_disk(&cert, &key, SystemTime::now()).0, OnDisk::Missing);
        assert!(ensure_placeholder(&cert, &key, &names).unwrap());
        assert!(
            !ensure_placeholder(&cert, &key, &names).unwrap(),
            "only once"
        );
        assert_eq!(
            on_disk(&cert, &key, SystemTime::now()).0,
            OnDisk::Placeholder
        );
        #[cfg(unix)]
        {
            assert_eq!(mode(&key), 0o600);
            assert_eq!(mode(cert.parent().unwrap()), 0o700);
        }
        // The listener can load it.
        crate::tls::TlsServer::load(&cert, &key).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn install_checks_the_pair_and_replaces_the_files() {
        let d = dir("install");
        let (cert, key) = cert_paths(&d, "tv.example.com");
        let names = vec!["tv.example.com".to_owned()];
        ensure_placeholder(&cert, &key, &names).unwrap();
        let pair = rcgen::KeyPair::generate().unwrap();
        let issued = rcgen::CertificateParams::new(names.clone())
            .unwrap()
            .self_signed(&pair)
            .unwrap();
        let other = rcgen::KeyPair::generate().unwrap();
        // A key that does not belong to the certificate: refused, nothing written.
        let before = std::fs::read(&cert).unwrap();
        let err = install(
            &cert,
            &key,
            &issued.pem(),
            &other.serialize_pem(),
            SystemTime::now(),
        )
        .unwrap_err();
        assert!(err.contains("cannot be used"), "{err}");
        assert_eq!(std::fs::read(&cert).unwrap(), before);
        let leaf = install(
            &cert,
            &key,
            &issued.pem(),
            &pair.serialize_pem(),
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(leaf.names, names);
        match on_disk(&cert, &key, SystemTime::now()).0 {
            OnDisk::Issued { names: n, .. } => assert_eq!(n, names),
            other => panic!("{other:?}"),
        }
        // No temporary files are left behind.
        let left: Vec<_> = std::fs::read_dir(cert.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left.is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn history_round_trips_and_accounts_are_per_ca() {
        let d = dir("history");
        let (cert, _) = cert_paths(&d, "tv.example.com");
        assert_eq!(load_history(&cert), History::default());
        let h = History {
            failures: 2,
            last_error: Some("rate limited".into()),
            ..History::default()
        };
        save_history(&cert, &h).unwrap();
        assert_eq!(load_history(&cert), h);
        let a = account_path(&d, "https://a.example/directory");
        let b = account_path(&d, "https://b.example/directory");
        assert_ne!(a, b);
        assert!(a.starts_with(d.join("acme")));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
