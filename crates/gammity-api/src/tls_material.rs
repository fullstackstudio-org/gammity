//! Certificate material for the TLS of HTTP listeners: recognising uploaded files, assembling
//! the chain, and checking a certificate/key pair before a listener uses it.
//!
//! [`analyze`] takes any number of files (PEM with any mix of blocks, a DER certificate, a DER
//! PKCS#8 key, or a PKCS#12/PFX archive with its password) and works out what each holds:
//! the server (leaf) certificate, intermediates, a root, the private key. It assembles the
//! chain leaf first, checks that the key belongs to the leaf, and reports what is wrong
//! ([`Analysis::errors`], the set must not be used) or doubtful ([`Analysis::warnings`]).
//!
//! [`inspect_files`] does the same for the `cert`/`key` files a listener points at, and
//! additionally refuses a certificate file that does not start with the server certificate
//! (rustls serves the first certificate as the leaf).
//!
//! Everything here is pure Rust: PEM through `rustls-pki-types`, X.509 through `x509-parser`,
//! PKCS#12 through `p12-keystore`, and the key check through rustls (ring).

use std::fmt::Write as _;
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::crypto::ring::default_provider;
use rustls::pki_types::pem::{PemObject, SectionKind};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
};
use rustls::sign::CertifiedKey;
use serde::Serialize;
use sha2::{Digest, Sha256};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

/// Default number of days before expiry from which a certificate is reported as expiring.
pub const DEFAULT_WARN_DAYS: u32 = 14;

/// Largest file accepted by [`analyze`] (a PEM bundle or PFX is a few KiB).
pub const MAX_FILE_BYTES: usize = 256 * 1024;

const DAY: u64 = 86_400;

/// One uploaded file.
#[derive(Clone)]
pub struct InputFile {
    /// The file name as the client gave it (only used in messages).
    pub name: String,
    /// The content.
    pub data: Vec<u8>,
}

impl std::fmt::Debug for InputFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputFile")
            .field("name", &self.name)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// What the checks compare against.
#[derive(Debug, Clone)]
pub struct Expectation {
    /// Host names or addresses clients use for the listener; empty: no name check.
    pub hosts: Vec<String>,
    /// Report a certificate that expires within this many days.
    pub warn_days: u32,
    /// The current time.
    pub now: SystemTime,
}

impl Default for Expectation {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            warn_days: DEFAULT_WARN_DAYS,
            now: SystemTime::now(),
        }
    }
}

/// What a file or a part of it was recognised as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// The server certificate.
    Leaf,
    /// A CA certificate between the leaf and the root.
    Intermediate,
    /// A self-signed CA certificate.
    Root,
    /// A certificate that does not belong to the chain of the leaf.
    Unrelated,
    /// A private key.
    PrivateKey,
    /// A PKCS#12 / PFX archive (its content is listed as further items).
    Pkcs12,
}

/// One recognised part of the upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    /// The file it came from.
    pub file: String,
    /// What it is.
    pub kind: ItemKind,
    /// For people: the subject of a certificate, the type of a key.
    pub detail: String,
}

/// Why a finding was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// A file or block could not be read.
    Unreadable,
    /// No server certificate.
    NoCertificate,
    /// No private key.
    NoKey,
    /// The key does not belong to the server certificate.
    KeyMismatch,
    /// More than one candidate where one is needed.
    Ambiguous,
    /// The certificate expired.
    Expired,
    /// The certificate is not valid yet.
    NotYetValid,
    /// The certificate expires soon.
    Expiring,
    /// The chain stops before a CA that clients know.
    IncompleteChain,
    /// The certificate does not name the host clients use.
    NameMismatch,
    /// A certificate of the upload is not part of the chain and is left out.
    Ignored,
    /// The certificate file does not start with the server certificate.
    Order,
    /// A PKCS#12 archive needs a (different) password.
    Password,
}

/// One problem or warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The kind.
    pub kind: FindingKind,
    /// For people.
    pub message: String,
}

impl Finding {
    fn new(kind: FindingKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// What a certificate is, for people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CertSummary {
    /// The subject (RFC 4514 form).
    pub subject: String,
    /// The common name of the subject, when there is one.
    pub common_name: Option<String>,
    /// The issuer (RFC 4514 form).
    pub issuer: String,
    /// DNS names and addresses of the subject alternative names (the common name when the
    /// certificate has none).
    pub names: Vec<String>,
    /// Start of validity (RFC 3339, UTC).
    pub not_before: String,
    /// End of validity (RFC 3339, UTC).
    pub not_after: String,
    /// End of validity, Unix seconds.
    pub not_after_unix: i64,
    /// Whole days until `not_after` (negative once expired).
    pub days_left: i64,
    /// SHA-256 of the DER, uppercase hex with colons.
    pub fingerprint_sha256: String,
    /// A CA certificate (basic constraints).
    pub is_ca: bool,
    /// Subject equals issuer.
    pub self_signed: bool,
}

/// An assembled pair ready to be stored.
pub struct Material {
    /// The chain, leaf first, without a self-signed root.
    pub chain: Vec<CertificateDer<'static>>,
    /// The private key of the leaf.
    pub key: PrivateKeyDer<'static>,
}

impl std::fmt::Debug for Material {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Material")
            .field("chain", &self.chain.len())
            .finish_non_exhaustive()
    }
}

impl Clone for Material {
    fn clone(&self) -> Self {
        Self {
            chain: self.chain.clone(),
            key: self.key.clone_key(),
        }
    }
}

impl Material {
    /// The chain as PEM (`fullchain.pem`).
    #[must_use]
    pub fn fullchain_pem(&self) -> String {
        let mut out = String::new();
        for cert in &self.chain {
            out.push_str(&pem_block("CERTIFICATE", cert.as_ref()));
        }
        out
    }

    /// The key as PEM in its own format (`privkey.pem`).
    #[must_use]
    pub fn key_pem(&self) -> String {
        let (label, der) = match &self.key {
            PrivateKeyDer::Pkcs1(k) => ("RSA PRIVATE KEY", k.secret_pkcs1_der()),
            PrivateKeyDer::Sec1(k) => ("EC PRIVATE KEY", k.secret_sec1_der()),
            PrivateKeyDer::Pkcs8(k) => ("PRIVATE KEY", k.secret_pkcs8_der()),
            _ => ("PRIVATE KEY", &[][..]),
        };
        pem_block(label, der)
    }
}

/// The result of [`analyze`] or [`inspect_files`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct Analysis {
    /// What was found in the files.
    pub items: Vec<Item>,
    /// The chain that would be served, leaf first.
    pub chain: Vec<CertSummary>,
    /// The type of the key (`RSA`, `ECDSA`, `ED25519`).
    pub key_type: Option<String>,
    /// Problems: the set cannot be used.
    pub errors: Vec<Finding>,
    /// Doubts: the set can be used.
    pub warnings: Vec<Finding>,
    #[serde(skip)]
    material: Option<Material>,
}

impl Analysis {
    /// The server certificate, when one was found.
    #[must_use]
    pub fn leaf(&self) -> Option<&CertSummary> {
        self.chain.first()
    }

    /// Whether the set can be used.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.errors.is_empty() && self.material.is_some()
    }

    /// The assembled pair, when the set can be used.
    #[must_use]
    pub fn material(&self) -> Option<&Material> {
        if self.errors.is_empty() {
            self.material.as_ref()
        } else {
            None
        }
    }

    /// All messages of the errors, joined.
    #[must_use]
    pub fn error_text(&self) -> String {
        self.errors
            .iter()
            .map(|f| f.message.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn error(&mut self, kind: FindingKind, message: impl Into<String>) {
        self.errors.push(Finding::new(kind, message));
    }

    fn warn(&mut self, kind: FindingKind, message: impl Into<String>) {
        self.warnings.push(Finding::new(kind, message));
    }
}

/// A parsed certificate with where it came from.
struct Cert {
    file: String,
    der: CertificateDer<'static>,
    subject_raw: Vec<u8>,
    issuer_raw: Vec<u8>,
    summary: CertSummary,
}

struct Key {
    file: String,
    der: PrivateKeyDer<'static>,
}

/// Recognises the files, assembles the chain leaf first and checks it. `password` opens
/// PKCS#12 archives (empty when absent).
#[must_use]
pub fn analyze(files: &[InputFile], password: Option<&str>, expect: &Expectation) -> Analysis {
    let mut out = Analysis::default();
    let mut certs: Vec<Cert> = Vec::new();
    let mut keys: Vec<Key> = Vec::new();
    for file in files {
        read_file(file, password, expect, &mut certs, &mut keys, &mut out);
    }
    assemble(&certs, &keys, expect, &mut out);
    out
}

/// [`analyze`] for the `cert` and `key` files of a listener. Also refuses a certificate file
/// whose first certificate is not the server certificate.
#[must_use]
pub fn inspect_files(cert: &Path, key: &Path, expect: &Expectation) -> Analysis {
    let mut files = Vec::new();
    let mut unreadable = Analysis::default();
    for (path, what) in [(cert, "certificate"), (key, "private key")] {
        match std::fs::read(path) {
            Ok(data) => files.push(InputFile {
                name: path.display().to_string(),
                data,
            }),
            Err(e) => unreadable.error(
                FindingKind::Unreadable,
                format!("cannot read the {what} {}: {e}", path.display()),
            ),
        }
    }
    if !unreadable.errors.is_empty() {
        return unreadable;
    }
    let first_in_file = files
        .first()
        .and_then(|f| CertificateDer::pem_slice_iter(&f.data).next())
        .and_then(Result::ok);
    let mut analysis = analyze(&files, None, expect);
    if let (Some(first), Some(leaf)) = (first_in_file, analysis.material.as_ref()) {
        let served = leaf.chain.first();
        if served.is_some_and(|s| s.as_ref() != first.as_ref()) {
            analysis.error(
                FindingKind::Order,
                format!(
                    "{} does not start with the server certificate (the certificate the key \
                     belongs to must come first, then the intermediates)",
                    cert.display()
                ),
            );
        }
    }
    // A key file must hold the key; a certificate file must not be the only place of it.
    analysis
}

fn read_file(
    file: &InputFile,
    password: Option<&str>,
    expect: &Expectation,
    certs: &mut Vec<Cert>,
    keys: &mut Vec<Key>,
    out: &mut Analysis,
) {
    if file.data.len() > MAX_FILE_BYTES {
        out.error(
            FindingKind::Unreadable,
            format!(
                "{}: larger than {} KiB, not a certificate or key file",
                file.name,
                MAX_FILE_BYTES / 1024
            ),
        );
        return;
    }
    if contains(&file.data, b"-----BEGIN ") {
        read_pem(file, expect, certs, keys, out);
    } else {
        read_der(file, password, expect, certs, keys, out);
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn read_pem(
    file: &InputFile,
    expect: &Expectation,
    certs: &mut Vec<Cert>,
    keys: &mut Vec<Key>,
    out: &mut Analysis,
) {
    for (label, hint) in [
        (
            &b"-----BEGIN ENCRYPTED PRIVATE KEY"[..],
            "an encrypted private key: decrypt it first (openssl pkey -in key.pem -out plain.pem)",
        ),
        (
            &b"Proc-Type: 4,ENCRYPTED"[..],
            "an encrypted private key: decrypt it first (openssl pkey -in key.pem -out plain.pem)",
        ),
        (
            &b"-----BEGIN CERTIFICATE REQUEST"[..],
            "a certificate request (CSR), not a certificate: upload the certificate the CA sent back",
        ),
        (
            &b"-----BEGIN PKCS7"[..],
            "a PKCS#7 bundle: convert it (openssl pkcs7 -print_certs -in file.p7b -out chain.pem)",
        ),
    ] {
        if contains(&file.data, label) {
            out.error(FindingKind::Unreadable, format!("{}: {hint}", file.name));
        }
    }
    let mut found = 0usize;
    for section in <(SectionKind, Vec<u8>)>::pem_slice_iter(&file.data) {
        let (kind, der) = match section {
            Ok(s) => s,
            Err(e) => {
                out.error(
                    FindingKind::Unreadable,
                    format!("{}: not valid PEM: {e}", file.name),
                );
                return;
            }
        };
        found += 1;
        match kind {
            SectionKind::Certificate => add_cert(file, der, expect, certs, out),
            SectionKind::PrivateKey => keys.push(Key {
                file: file.name.clone(),
                der: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der)),
            }),
            SectionKind::RsaPrivateKey => keys.push(Key {
                file: file.name.clone(),
                der: PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(der)),
            }),
            SectionKind::EcPrivateKey => keys.push(Key {
                file: file.name.clone(),
                der: PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(der)),
            }),
            // Public keys, CRLs, CSRs and the like are not part of a server's TLS material.
            _ => found -= 1,
        }
    }
    if found == 0 && out.errors.is_empty() {
        out.error(
            FindingKind::Unreadable,
            format!(
                "{}: no certificate or private key in this PEM file",
                file.name
            ),
        );
    }
}

fn read_der(
    file: &InputFile,
    password: Option<&str>,
    expect: &Expectation,
    certs: &mut Vec<Cert>,
    keys: &mut Vec<Key>,
    out: &mut Analysis,
) {
    // A DER certificate?
    if X509Certificate::from_der(&file.data).is_ok() {
        add_cert(file, file.data.clone(), expect, certs, out);
        return;
    }
    // A PKCS#12 archive?
    match p12_keystore::Pkcs12Archive::from_pkcs12(&file.data, password.unwrap_or("")) {
        Ok(archive) => {
            out.items.push(Item {
                file: file.name.clone(),
                kind: ItemKind::Pkcs12,
                detail: format!(
                    "{} certificate(s), {} key(s)",
                    archive.certs.len(),
                    archive.keys.len()
                ),
            });
            for bag in archive.certs {
                add_cert(file, bag.cert.as_der().to_vec(), expect, certs, out);
            }
            for bag in archive.keys {
                keys.push(Key {
                    file: file.name.clone(),
                    der: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(bag.key.as_der().to_vec())),
                });
            }
            return;
        }
        Err(p12_keystore::error::Error::MacError(_)) => {
            let message = if password.unwrap_or("").is_empty() {
                format!("{}: a PKCS#12/PFX file that needs its password", file.name)
            } else {
                format!("{}: wrong password for this PKCS#12/PFX file", file.name)
            };
            out.error(FindingKind::Password, message);
            return;
        }
        Err(p12_keystore::error::Error::DerError(_)) => {}
        Err(e) => {
            out.error(
                FindingKind::Unreadable,
                format!("{}: cannot open this PKCS#12/PFX file: {e}", file.name),
            );
            return;
        }
    }
    // A DER PKCS#8 key?
    let pkcs8 = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(file.data.clone()));
    if default_provider()
        .key_provider
        .load_private_key(pkcs8.clone_key())
        .is_ok()
    {
        keys.push(Key {
            file: file.name.clone(),
            der: pkcs8,
        });
        return;
    }
    out.error(
        FindingKind::Unreadable,
        format!(
            "{}: not recognised (expected PEM, a DER certificate or key, or PKCS#12/PFX)",
            file.name
        ),
    );
}

fn add_cert(
    file: &InputFile,
    der: Vec<u8>,
    expect: &Expectation,
    certs: &mut Vec<Cert>,
    out: &mut Analysis,
) {
    let parsed = match X509Certificate::from_der(&der) {
        Ok((_, c)) => c,
        Err(e) => {
            out.error(
                FindingKind::Unreadable,
                format!("{}: a certificate that does not parse: {e}", file.name),
            );
            return;
        }
    };
    let summary = summarize(&parsed, &der, expect.now);
    let subject_raw = parsed.subject().as_raw().to_vec();
    let issuer_raw = parsed.issuer().as_raw().to_vec();
    drop(parsed);
    // The same certificate twice (a fullchain next to the leaf file) counts once.
    if certs.iter().any(|c| c.der.as_ref() == der.as_slice()) {
        return;
    }
    certs.push(Cert {
        file: file.name.clone(),
        der: CertificateDer::from(der),
        subject_raw,
        issuer_raw,
        summary,
    });
}

/// The summary of a DER certificate.
pub fn summarize_der(der: &[u8], now: SystemTime) -> Result<CertSummary, String> {
    let (_, parsed) = X509Certificate::from_der(der).map_err(|e| e.to_string())?;
    Ok(summarize(&parsed, der, now))
}

fn summarize(cert: &X509Certificate<'_>, der: &[u8], now: SystemTime) -> CertSummary {
    let common_name = cert
        .subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .map(str::to_owned);
    let mut names = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            match name {
                GeneralName::DNSName(d) => names.push((*d).to_owned()),
                GeneralName::IPAddress(bytes) => {
                    if let Some(ip) = ip_of(bytes) {
                        names.push(ip.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    if names.is_empty()
        && let Some(cn) = &common_name
    {
        names.push(cn.clone());
    }
    let not_before = cert.validity().not_before.timestamp();
    let not_after = cert.validity().not_after.timestamp();
    let now_s = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let days_left = (not_after - now_s).div_euclid(i64::try_from(DAY).unwrap_or(86_400));
    CertSummary {
        subject: cert.subject().to_string(),
        common_name,
        issuer: cert.issuer().to_string(),
        names,
        not_before: rfc3339(not_before),
        not_after: rfc3339(not_after),
        not_after_unix: not_after,
        days_left,
        fingerprint_sha256: fingerprint(der),
        is_ca: cert.is_ca(),
        self_signed: cert.subject().as_raw() == cert.issuer().as_raw(),
    }
}

fn ip_of(bytes: &[u8]) -> Option<IpAddr> {
    match bytes.len() {
        4 => <[u8; 4]>::try_from(bytes).ok().map(IpAddr::from),
        16 => <[u8; 16]>::try_from(bytes).ok().map(IpAddr::from),
        _ => None,
    }
}

fn rfc3339(unix: i64) -> String {
    let t = if unix >= 0 {
        UNIX_EPOCH + Duration::from_secs(u64::try_from(unix).unwrap_or(0))
    } else {
        UNIX_EPOCH
    };
    crate::monitoring::rfc3339_utc(t)
}

/// SHA-256 of a DER blob, uppercase hex with colons.
#[must_use]
pub fn fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let mut out = String::with_capacity(95);
    for (i, b) in digest.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        let _ = write!(out, "{b:02X}");
    }
    out
}

fn key_type(key: &PrivateKeyDer<'_>) -> Option<String> {
    let signing = default_provider()
        .key_provider
        .load_private_key(key.clone_key())
        .ok()?;
    Some(match signing.algorithm() {
        rustls::SignatureAlgorithm::RSA => "RSA".to_owned(),
        rustls::SignatureAlgorithm::ECDSA => "ECDSA".to_owned(),
        rustls::SignatureAlgorithm::ED25519 => "ED25519".to_owned(),
        other => format!("{other:?}"),
    })
}

/// Whether `key` is the private key of `cert`: `Some(true)`/`Some(false)`, `None` when the key
/// cannot be used at all.
fn key_matches(cert: &CertificateDer<'static>, key: &PrivateKeyDer<'static>) -> Option<bool> {
    let certified =
        CertifiedKey::from_der(vec![cert.clone()], key.clone_key(), &default_provider()).ok()?;
    Some(certified.keys_match().is_ok())
}

fn assemble(certs: &[Cert], keys: &[Key], expect: &Expectation, out: &mut Analysis) {
    if certs.is_empty() {
        out.error(FindingKind::NoCertificate, "no certificate was found");
    }
    if keys.is_empty() {
        out.error(FindingKind::NoKey, "no private key was found");
    }
    let usable_keys: Vec<&Key> = keys
        .iter()
        .filter(|k| match key_type(&k.der) {
            Some(_) => true,
            None => {
                out.error(
                    FindingKind::Unreadable,
                    format!("{}: a private key that cannot be used", k.file),
                );
                false
            }
        })
        .collect();
    // The leaf: the certificate a key belongs to.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (ki, key) in usable_keys.iter().enumerate() {
        for (ci, cert) in certs.iter().enumerate() {
            if key_matches(&cert.der, &key.der) == Some(true) {
                pairs.push((ci, ki));
            }
        }
    }
    let leaf = match pairs.as_slice() {
        [] => {
            if !certs.is_empty() && !usable_keys.is_empty() {
                let subject = candidate_leaf(certs).map_or_else(
                    || "any of the certificates".to_owned(),
                    |c| format!("the certificate {}", display_name(&c.summary)),
                );
                out.error(
                    FindingKind::KeyMismatch,
                    format!("the private key does not belong to {subject}"),
                );
            }
            // Still show the chain of the most likely leaf.
            candidate_leaf(certs).map(|c| (c, None))
        }
        [(ci, ki)] => Some((&certs[*ci], Some(*ki))),
        many => {
            let leaves: Vec<usize> = many
                .iter()
                .map(|(ci, _)| *ci)
                .filter(|ci| !certs[*ci].summary.is_ca)
                .collect();
            match leaves.as_slice() {
                [ci] => {
                    let ki = many.iter().find(|(c, _)| c == ci).map(|(_, k)| *k);
                    Some((&certs[*ci], ki))
                }
                _ => {
                    out.error(
                        FindingKind::Ambiguous,
                        "more than one certificate with its key: upload one server certificate \
                         and its key at a time",
                    );
                    None
                }
            }
        }
    };
    let Some((leaf, key_index)) = leaf else {
        list_items(certs, &[], &usable_keys, out);
        return;
    };
    // The chain: follow the issuers, verifying each signature.
    let mut chain: Vec<&Cert> = vec![leaf];
    let mut root: Option<&Cert> = None;
    loop {
        let current = chain[chain.len() - 1];
        if current.summary.self_signed {
            break;
        }
        let next = certs.iter().find(|c| {
            c.subject_raw == current.issuer_raw
                && !chain.iter().any(|x| std::ptr::eq(*x, *c))
                && signed_by(current, c)
        });
        match next {
            Some(c) if c.summary.self_signed => {
                root = Some(c);
                break;
            }
            Some(c) => chain.push(c),
            None => break,
        }
    }
    let served: Vec<&Cert> = if leaf.summary.self_signed {
        vec![leaf]
    } else {
        chain.clone()
    };
    let mut in_chain: Vec<&Cert> = served.clone();
    if let Some(r) = root {
        in_chain.push(r);
    }
    list_items(certs, &in_chain, &usable_keys, out);
    for c in certs {
        if !in_chain.iter().any(|x| std::ptr::eq(*x, c)) {
            out.warn(
                FindingKind::Ignored,
                format!(
                    "{}: the certificate {} is not part of the chain of the server certificate \
                     and is left out",
                    c.file,
                    display_name(&c.summary)
                ),
            );
        }
    }
    out.chain = served.iter().map(|c| c.summary.clone()).collect();
    // Checks of the leaf.
    let summary = &leaf.summary;
    let now_s = expect
        .now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    if summary.not_after_unix <= now_s {
        out.error(
            FindingKind::Expired,
            format!(
                "the certificate {} expired on {}",
                display_name(summary),
                summary.not_after
            ),
        );
    } else if summary.days_left < i64::from(expect.warn_days) {
        out.warn(
            FindingKind::Expiring,
            format!(
                "the certificate {} expires in {} day(s), on {}",
                display_name(summary),
                summary.days_left,
                summary.not_after
            ),
        );
    }
    if let Ok((_, parsed)) = X509Certificate::from_der(leaf.der.as_ref())
        && parsed.validity().not_before.timestamp() > now_s
    {
        out.error(
            FindingKind::NotYetValid,
            format!(
                "the certificate {} is not valid before {}",
                display_name(summary),
                summary.not_before
            ),
        );
    }
    for c in served.iter().skip(1) {
        if c.summary.not_after_unix <= now_s {
            out.error(
                FindingKind::Expired,
                format!(
                    "the intermediate certificate {} expired on {}",
                    display_name(&c.summary),
                    c.summary.not_after
                ),
            );
        }
    }
    if !summary.self_signed && served.len() == 1 {
        out.warn(
            FindingKind::IncompleteChain,
            format!(
                "only the server certificate, no intermediate: clients may not trust it unless \
                 the CA's intermediate certificate (issuer {}) is added",
                summary.issuer
            ),
        );
    } else if let Some(last) = served.last()
        && !last.summary.self_signed
        && root.is_none()
        && !last.summary.is_ca
        && served.len() > 1
    {
        out.warn(
            FindingKind::IncompleteChain,
            format!("the chain stops at {}", display_name(&last.summary)),
        );
    }
    if summary.self_signed {
        out.warn(
            FindingKind::IncompleteChain,
            "a self-signed certificate: browsers warn unless it is trusted on the client",
        );
    }
    check_names(summary, &expect.hosts, out);
    if let Some(ki) = key_index {
        let key = usable_keys[ki];
        out.key_type = key_type(&key.der);
        out.material = Some(Material {
            chain: served.iter().map(|c| c.der.clone()).collect(),
            key: key.der.clone_key(),
        });
    }
}

/// The most likely server certificate when no key matched: one that issued no other.
fn candidate_leaf(certs: &[Cert]) -> Option<&Cert> {
    certs
        .iter()
        .find(|c| !c.summary.is_ca && !certs.iter().any(|o| o.issuer_raw == c.subject_raw))
        .or_else(|| certs.first())
}

fn signed_by(child: &Cert, issuer: &Cert) -> bool {
    let (Ok((_, c)), Ok((_, i))) = (
        X509Certificate::from_der(child.der.as_ref()),
        X509Certificate::from_der(issuer.der.as_ref()),
    ) else {
        return false;
    };
    c.verify_signature(Some(i.public_key())).is_ok()
}

fn list_items(certs: &[Cert], chain: &[&Cert], keys: &[&Key], out: &mut Analysis) {
    for c in certs {
        let pos = chain.iter().position(|x| std::ptr::eq(*x, c));
        let kind = match pos {
            Some(0) => ItemKind::Leaf,
            Some(_) if c.summary.self_signed => ItemKind::Root,
            Some(_) => ItemKind::Intermediate,
            None if chain.is_empty() && !c.summary.is_ca => ItemKind::Leaf,
            None if chain.is_empty() && c.summary.self_signed => ItemKind::Root,
            None if chain.is_empty() => ItemKind::Intermediate,
            None => ItemKind::Unrelated,
        };
        out.items.push(Item {
            file: c.file.clone(),
            kind,
            detail: display_name(&c.summary),
        });
    }
    for k in keys {
        let format = match k.der {
            PrivateKeyDer::Pkcs1(_) => "PKCS#1",
            PrivateKeyDer::Sec1(_) => "SEC1",
            _ => "PKCS#8",
        };
        out.items.push(Item {
            file: k.file.clone(),
            kind: ItemKind::PrivateKey,
            detail: format!(
                "{} key ({format})",
                key_type(&k.der).unwrap_or_else(|| "unknown".to_owned())
            ),
        });
    }
}

fn display_name(summary: &CertSummary) -> String {
    summary
        .common_name
        .clone()
        .or_else(|| summary.names.first().cloned())
        .unwrap_or_else(|| summary.subject.clone())
}

fn check_names(summary: &CertSummary, hosts: &[String], out: &mut Analysis) {
    let wanted: Vec<&str> = hosts
        .iter()
        .map(|h| h.trim().trim_end_matches('.'))
        .filter(|h| !h.is_empty())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let missing: Vec<&str> = wanted
        .iter()
        .copied()
        .filter(|h| !summary.names.iter().any(|n| name_matches(n, h)))
        .collect();
    if !missing.is_empty() {
        out.warn(
            FindingKind::NameMismatch,
            format!(
                "the certificate is for {} but clients use {}: browsers will warn",
                summary.names.join(", "),
                missing.join(", ")
            ),
        );
    }
}

/// Whether the certificate name `pattern` (a DNS name, `*.example.com`, or an address)
/// covers `host`.
#[must_use]
pub fn name_matches(pattern: &str, host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let (Ok(a), Ok(b)) = (pattern.parse::<IpAddr>(), host.parse::<IpAddr>()) {
        return a == b;
    }
    let pattern = pattern.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if let Some(rest) = pattern.strip_prefix("*.") {
        return host
            .split_once('.')
            .is_some_and(|(label, domain)| !label.is_empty() && domain == rest);
    }
    pattern == host
}

fn pem_block(label: &str, der: &[u8]) -> String {
    let b64 = data_encoding::BASE64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push('\n');
    }
    let _ = writeln!(out, "-----END {label}-----");
    out
}

/// Writes `fullchain.pem` and `privkey.pem` of `material` into `dir` (created with mode
/// 0700), each with mode 0600, atomically (a temporary file renamed into place). Returns the
/// two paths.
pub fn store(
    dir: &Path,
    material: &Material,
) -> std::io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    create_private_dir(dir)?;
    let cert = dir.join("fullchain.pem");
    let key = dir.join("privkey.pem");
    // The key first: the listener's watcher refuses a new certificate with the old key and
    // takes the pair once both changed.
    write_private(&key, material.key_pem().as_bytes())?;
    write_private(&cert, material.fullchain_pem().as_bytes())?;
    Ok((cert, key))
}

/// Creates `dir` and its parents; `dir` itself gets mode 0700.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes `bytes` to `path` with mode 0600 through a temporary file in the same directory.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let temp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// A directory name for certificate material: the leaf's first DNS name, else `fallback`;
/// only `[A-Za-z0-9._-]` stay (a wildcard becomes `wildcard.`).
#[must_use]
pub fn dir_name(leaf: Option<&CertSummary>, fallback: &str) -> String {
    let raw = leaf
        .and_then(|l| {
            l.names
                .iter()
                .find(|n| n.parse::<IpAddr>().is_err())
                .cloned()
        })
        .unwrap_or_else(|| fallback.to_owned());
    let raw = raw.replace("*.", "wildcard.");
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_matches('.').to_owned();
    if clean.is_empty() || clean == ".." {
        fallback.replace([':', '[', ']'], "_")
    } else {
        clean
    }
}

#[cfg(test)]
#[path = "tls_material_tests.rs"]
mod tests;
