//! Certificate fingerprints: what a join code binds A's listener to, and the TLS client that
//! accepts exactly that certificate.
//!
//! The joining side (B) never trusts a certificate on first sight: it connects to A only with
//! the SHA-256 of A's certificate from the join code, and the handshake fails on any other
//! certificate (no trust on first use without the code). The handshake signatures are still
//! verified, so only the holder of the certificate's private key can complete it.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::DigitallySignedStruct;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};

use crate::auth::crypto::ct_eq;

/// SHA-256 of a DER certificate.
#[must_use]
pub fn der_fingerprint(der: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&Sha256::digest(der));
    out
}

/// SHA-256 of the first (leaf) certificate of a PEM chain file.
pub fn file_fingerprint(path: &Path) -> Result<[u8; 32], String> {
    let first = CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("cannot read the certificate {}: {e}", path.display()))?
        .next()
        .ok_or_else(|| format!("{} holds no certificate", path.display()))?
        .map_err(|e| format!("cannot read the certificate {}: {e}", path.display()))?;
    Ok(der_fingerprint(&first))
}

/// Parses `AA:BB:...` or plain hex (64 digits) into a fingerprint.
#[must_use]
pub fn parse_fingerprint(text: &str) -> Option<[u8; 32]> {
    let hex: String = text.chars().filter(|c| *c != ':').collect();
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Accepts exactly the certificate with one SHA-256 fingerprint, whatever its issuer or names.
#[derive(Debug)]
pub struct PinnedVerifier {
    fingerprint: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl PinnedVerifier {
    /// A verifier for `fingerprint`.
    #[must_use]
    pub fn new(fingerprint: [u8; 32]) -> Self {
        Self {
            fingerprint,
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        }
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if ct_eq(&der_fingerprint(end_entity), &self.fingerprint) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the certificate does not match the fingerprint of the join code".to_owned(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The rustls client config that accepts only the certificate `fingerprint`.
pub fn pinned_config(fingerprint: [u8; 32]) -> Result<rustls::ClientConfig, String> {
    crate::auth::backend::install_crypto_provider();
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("cannot set up TLS: {e}"))?
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(PinnedVerifier::new(fingerprint)))
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// The certificate check of the cluster client without mutual TLS (task 18.6): a certificate
/// whose fingerprint a node entry names (`cluster.nodes[].fingerprint`, read live from the
/// running config) is accepted, any other must be trusted by the system.
pub struct ClusterVerifier {
    store: gammity_config::ConfigStore,
    system: Arc<dyn ServerCertVerifier>,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for ClusterVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClusterVerifier")
    }
}

impl ClusterVerifier {
    fn pinned(&self, der: &[u8]) -> bool {
        let fp = der_fingerprint(der);
        self.store.config().cluster.as_ref().is_some_and(|c| {
            c.nodes
                .iter()
                .filter_map(|n| n.fingerprint.as_deref().and_then(parse_fingerprint))
                .any(|p| ct_eq(&p, &fp))
        })
    }
}

impl ServerCertVerifier for ClusterVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if self.pinned(end_entity) {
            return Ok(ServerCertVerified::assertion());
        }
        self.system
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The rustls client config of the cluster client without mutual TLS: pinned node
/// certificates or the system's trust.
pub fn cluster_config(store: &gammity_config::ConfigStore) -> Result<rustls::ClientConfig, String> {
    crate::auth::backend::install_crypto_provider();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let system = rustls_platform_verifier::Verifier::new(Arc::clone(&provider))
        .map_err(|e| format!("cannot set up TLS: {e}"))?;
    let verifier = ClusterVerifier {
        store: store.clone(),
        system: Arc::new(system),
        provider: Arc::clone(&provider),
    };
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("cannot set up TLS: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// An HTTP client for the pairing request: pinned to `fingerprint` for `https://`, plain for
/// an `http://` URL (only allowed when both sides said so). No redirects, short timeouts.
pub fn client(fingerprint: Option<[u8; 32]>, timeout: Duration) -> Result<reqwest::Client, String> {
    crate::auth::backend::install_crypto_provider();
    let mut builder = reqwest::Client::builder()
        .user_agent(concat!("gammity-pairing/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .http1_only();
    if let Some(fp) = fingerprint {
        builder = builder.tls_backend_preconfigured(pinned_config(fp)?);
    }
    builder
        .build()
        .map_err(|e| format!("cannot build the pairing client: {}", e.without_url()))
}

/// Whether `url` presents a certificate the system trusts (an ordinary TLS client completes a
/// request to it). Then the link upstream needs no pin and survives certificate renewals.
pub async fn trusted_by_system(url: &str) -> bool {
    crate::auth::backend::install_crypto_provider();
    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .build()
    else {
        return false;
    };
    client
        .get(format!("{}/pair/v1/hello", url.trim_end_matches('/')))
        .send()
        .await
        .is_ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_parse_in_both_forms() {
        let fp = [0xabu8; 32];
        let grouped = super::super::code::fingerprint_text(&fp);
        assert_eq!(parse_fingerprint(&grouped), Some(fp));
        assert_eq!(parse_fingerprint(&"ab".repeat(32)), Some(fp));
        assert_eq!(parse_fingerprint("ab:cd"), None);
        assert_eq!(parse_fingerprint(&"zz".repeat(32)), None);
    }

    #[test]
    fn the_verifier_accepts_only_the_pinned_certificate() {
        let cert = CertificateDer::from(vec![1u8, 2, 3]);
        let other = CertificateDer::from(vec![1u8, 2, 4]);
        let v = PinnedVerifier::new(der_fingerprint(&cert));
        let name = ServerName::try_from("example.org").unwrap();
        assert!(
            v.verify_server_cert(&cert, &[], &name, &[], UnixTime::now())
                .is_ok()
        );
        assert!(
            v.verify_server_cert(&other, &[], &name, &[], UnixTime::now())
                .is_err()
        );
    }
}
