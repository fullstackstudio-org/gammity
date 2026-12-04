//! The crypto backend of the WebRTC stack: pure Rust, no OpenSSL and no aws-lc (AD-66).
//!
//! str0m takes its crypto from a [`CryptoProvider`]. Its own `rust-crypto` backend
//! (`str0m-rust-crypto`) switches on the `rcgen` feature of the `dimpl` DTLS stack, and that
//! feature pulls `aws-lc-sys` (C) into the build. This module is that backend without it:
//!
//! - **DTLS**: `dimpl` with its RustCrypto primitives only (DTLS 1.2 and 1.3).
//! - **Certificate**: one self-signed ECDSA P-256 certificate per process, made with `rcgen`
//!   on `ring` (already the TLS backend of gammity). Its fingerprint goes into every SDP answer.
//! - **SRTP**: AES-128-CM with HMAC-SHA1-80 and AEAD AES-GCM (128 and 256) from RustCrypto.
//! - **STUN integrity and fingerprints**: HMAC-SHA1, SHA-1 and SHA-256 from RustCrypto.
//!
//! The SRTP, hash and DTLS wrappers follow `str0m-rust-crypto` 0.7 (MIT OR Apache-2.0,
//! Martin Algesten and the str0m contributors).

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use aes::cipher::consts::{U12, U16};
use aes::cipher::{Array, BlockCipherEncrypt, BlockSizeUser, KeyIvInit, StreamCipher};
use aes_gcm::aead::{Aead, AeadCore, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};
use sha1::{Digest, Sha1};
use str0m::crypto::dtls::{
    DtlsCert, DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, DtlsVersion, ProtocolVersion,
};
use str0m::crypto::{
    AeadAes128Gcm, AeadAes128GcmCipher, AeadAes256Gcm, AeadAes256GcmCipher, Aes128CmSha1_80Cipher,
    CryptoError, CryptoProvider, Sha1HmacProvider, Sha1Provider, Sha256Provider, SrtpProvider,
    SupportedAeadAes128Gcm, SupportedAeadAes256Gcm, SupportedAes128CmSha1_80,
};

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;
type HmacSha1 = Hmac<Sha1>;

/// The provider every `Rtc` of gammity uses.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    Arc::clone(PROVIDER.get_or_init(|| {
        static SRTP: Srtp = Srtp;
        static SHA1_HMAC: Sha1HmacImpl = Sha1HmacImpl;
        static SHA1: Sha1Impl = Sha1Impl;
        static SHA256: Sha256Impl = Sha256Impl;
        static DTLS: Dtls = Dtls;
        Arc::new(CryptoProvider {
            srtp_provider: &SRTP,
            sha1_hmac_provider: &SHA1_HMAC,
            sha1_provider: &SHA1,
            sha256_provider: &SHA256,
            dtls_provider: &DTLS,
        })
    }))
}

/// The DTLS certificate of this process (made at the first call). `None` when it could not
/// be made, which only a broken random source causes.
pub(crate) fn certificate() -> Option<DtlsCert> {
    static CERT: OnceLock<Option<DtlsCert>> = OnceLock::new();
    CERT.get_or_init(self_signed).clone()
}

/// A self-signed ECDSA P-256 certificate with a random serial number (browsers keep the
/// serial per issuer name, so it must differ between processes and machines).
fn self_signed() -> Option<DtlsCert> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).ok()?;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).ok()?;
    let mut name = rcgen::DistinguishedName::new();
    name.push(rcgen::DnType::CommonName, "gammity WebRTC");
    params.distinguished_name = name;
    params.is_ca = rcgen::IsCa::NoCa;
    let mut serial = [0u8; 16];
    getrandom::fill(&mut serial).ok()?;
    serial[0] &= 0x7F;
    params.serial_number = Some(serial.to_vec().into());
    let now = std::time::SystemTime::now();
    params.not_before = (now - std::time::Duration::from_secs(86_400)).into();
    params.not_after = (now + std::time::Duration::from_secs(30 * 86_400)).into();
    let cert = params.self_signed(&key).ok()?;
    Some(DtlsCert {
        certificate: cert.der().to_vec(),
        private_key: key.serialize_der(),
    })
}

// ---- hashes -----------------------------------------------------------------------------

#[derive(Debug)]
struct Sha1Impl;

impl Sha1Provider for Sha1Impl {
    fn sha1(&self, data: &[u8]) -> [u8; 20] {
        Sha1::digest(data).into()
    }
}

#[derive(Debug)]
struct Sha256Impl;

impl Sha256Provider for Sha256Impl {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        sha2::Sha256::digest(data).into()
    }
}

#[derive(Debug)]
struct Sha1HmacImpl;

impl Sha1HmacProvider for Sha1HmacImpl {
    fn sha1_hmac(&self, key: &[u8], payloads: &[&[u8]]) -> [u8; 20] {
        let Ok(mut mac) = <HmacSha1 as KeyInit>::new_from_slice(key) else {
            // HMAC takes keys of any length; this cannot happen.
            return [0; 20];
        };
        for payload in payloads {
            mac.update(payload);
        }
        mac.finalize().into_bytes().into()
    }
}

// ---- SRTP ciphers -----------------------------------------------------------------------

struct CmCipher {
    key: [u8; 16],
}

impl std::fmt::Debug for CmCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CmCipher").finish_non_exhaustive()
    }
}

impl Aes128CmSha1_80Cipher for CmCipher {
    fn encrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let out = output
            .get_mut(..input.len())
            .ok_or_else(|| CryptoError::Other("SRTP output buffer too small".to_owned()))?;
        out.copy_from_slice(input);
        Aes128Ctr::new(&self.key.into(), iv.into()).apply_keystream(out);
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        // Counter mode is its own inverse.
        self.encrypt(iv, input, output)
    }
}

/// AEAD encryption shared by both key sizes.
fn gcm_encrypt<C: Aead + AeadCore<NonceSize = U12>>(
    cipher: &C,
    iv: &[u8; 12],
    aad: &[u8],
    input: &[u8],
    output: &mut [u8],
) -> Result<(), CryptoError> {
    let sealed = cipher
        .encrypt(&Nonce::from(*iv), Payload { msg: input, aad })
        .map_err(|e| CryptoError::Other(format!("AES-GCM encrypt failed: {e:?}")))?;
    output
        .get_mut(..sealed.len())
        .ok_or_else(|| CryptoError::Other("SRTP output buffer too small".to_owned()))?
        .copy_from_slice(&sealed);
    Ok(())
}

/// AEAD decryption shared by both key sizes.
fn gcm_decrypt<C: Aead + AeadCore<NonceSize = U12>>(
    cipher: &C,
    iv: &[u8; 12],
    aads: &[&[u8]],
    input: &[u8],
    output: &mut [u8],
) -> Result<usize, CryptoError> {
    let joined;
    let aad = if let [one] = aads {
        *one
    } else {
        joined = aads.concat();
        &joined
    };
    let plain = cipher
        .decrypt(&Nonce::from(*iv), Payload { msg: input, aad })
        .map_err(|e| CryptoError::Other(format!("AES-GCM decrypt failed: {e:?}")))?;
    output
        .get_mut(..plain.len())
        .ok_or_else(|| CryptoError::Other("SRTP output buffer too small".to_owned()))?
        .copy_from_slice(&plain);
    Ok(plain.len())
}

struct Gcm128(Aes128Gcm);

impl std::fmt::Debug for Gcm128 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gcm128").finish_non_exhaustive()
    }
}

impl AeadAes128GcmCipher for Gcm128 {
    fn encrypt(
        &mut self,
        iv: &[u8; AeadAes128Gcm::IV_LEN],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        gcm_encrypt(&self.0, iv, aad, input, output)
    }

    fn decrypt(
        &mut self,
        iv: &[u8; AeadAes128Gcm::IV_LEN],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        gcm_decrypt(&self.0, iv, aads, input, output)
    }
}

struct Gcm256(Aes256Gcm);

impl std::fmt::Debug for Gcm256 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gcm256").finish_non_exhaustive()
    }
}

impl AeadAes256GcmCipher for Gcm256 {
    fn encrypt(
        &mut self,
        iv: &[u8; AeadAes256Gcm::IV_LEN],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        gcm_encrypt(&self.0, iv, aad, input, output)
    }

    fn decrypt(
        &mut self,
        iv: &[u8; AeadAes256Gcm::IV_LEN],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        gcm_decrypt(&self.0, iv, aads, input, output)
    }
}

#[derive(Debug)]
struct Cm;

impl SupportedAes128CmSha1_80 for Cm {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn Aes128CmSha1_80Cipher> {
        Box::new(CmCipher { key })
    }
}

#[derive(Debug)]
struct Aead128;

impl SupportedAeadAes128Gcm for Aead128 {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn AeadAes128GcmCipher> {
        Box::new(Gcm128(Aes128Gcm::new(&key.into())))
    }
}

#[derive(Debug)]
struct Aead256;

impl SupportedAeadAes256Gcm for Aead256 {
    fn create_cipher(&self, key: [u8; 32], _encrypt: bool) -> Box<dyn AeadAes256GcmCipher> {
        Box::new(Gcm256(Aes256Gcm::new(&key.into())))
    }
}

#[derive(Debug)]
struct Srtp;

/// One AES block of `input` and one of PKCS#7 padding, as the SRTP key derivation of str0m
/// asks for.
fn ecb_round<C: BlockCipherEncrypt + BlockSizeUser<BlockSize = U16>>(
    cipher: &C,
    input: &[u8],
    output: &mut [u8],
) {
    let (Ok(block), Some(out)) = (<[u8; 16]>::try_from(input), output.get_mut(..32)) else {
        return;
    };
    let mut first = Array::from(block);
    cipher.encrypt_block(&mut first);
    let mut pad = Array::from([0x10u8; 16]);
    cipher.encrypt_block(&mut pad);
    out[..16].copy_from_slice(&first);
    out[16..].copy_from_slice(&pad);
}

impl SrtpProvider for Srtp {
    fn aes_128_cm_sha1_80(&self) -> &'static dyn SupportedAes128CmSha1_80 {
        &Cm
    }

    fn aead_aes_128_gcm(&self) -> &'static dyn SupportedAeadAes128Gcm {
        &Aead128
    }

    fn aead_aes_256_gcm(&self) -> &'static dyn SupportedAeadAes256Gcm {
        &Aead256
    }

    fn srtp_aes_128_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        if let Ok(cipher) = aes::Aes128::new_from_slice(key) {
            ecb_round(&cipher, input, output);
        }
    }

    fn srtp_aes_256_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        if let Ok(cipher) = aes::Aes256::new_from_slice(key) {
            ecb_round(&cipher, input, output);
        }
    }
}

// ---- DTLS -------------------------------------------------------------------------------

#[derive(Debug)]
struct Dtls;

impl DtlsProvider for Dtls {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        certificate()
    }

    fn new_dtls(
        &self,
        cert: &DtlsCert,
        now: Instant,
        dtls_version: DtlsVersion,
        mtu: Option<usize>,
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        // ICE checks the return path before DTLS starts, so the server cookie adds nothing.
        let mut builder = dimpl::Config::builder().use_server_cookie(false);
        if let Some(mtu) = mtu {
            builder = builder.mtu(mtu);
        }
        let config = Arc::new(
            builder
                .build()
                .map_err(|e| CryptoError::Other(format!("DTLS configuration failed: {e}")))?,
        );
        let cert = dimpl::DtlsCertificate {
            certificate: cert.certificate.clone(),
            private_key: cert.private_key.clone(),
        };
        let dtls = match dtls_version {
            DtlsVersion::Dtls12 => dimpl::Dtls::new_12(config, cert, now),
            DtlsVersion::Dtls13 => dimpl::Dtls::new_13(config, cert, now),
            DtlsVersion::Auto => dimpl::Dtls::new_auto(config, cert, now),
            other => {
                return Err(CryptoError::Other(format!(
                    "unsupported DTLS version {other}"
                )));
            }
        };
        Ok(Box::new(DtlsSession(dtls)))
    }
}

struct DtlsSession(dimpl::Dtls);

impl std::fmt::Debug for DtlsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DtlsSession").finish_non_exhaustive()
    }
}

impl DtlsInstance for DtlsSession {
    fn set_active(&mut self, active: bool) {
        self.0.set_active(active);
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.0.handle_packet(packet)
    }

    fn poll_output<'a>(&mut self, buf: &'a mut [u8]) -> DtlsOutput<'a> {
        self.0.poll_output(buf)
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.0.handle_timeout(now)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.0.send_application_data(data)
    }

    fn is_active(&self) -> bool {
        self.0.is_active()
    }

    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.0.protocol_version()
    }

    fn is_closing(&self) -> bool {
        self.0.is_closing()
    }

    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.0.close()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_certificate_is_made_once_per_process() {
        let a = certificate().unwrap();
        let b = certificate().unwrap();
        assert_eq!(a.certificate, b.certificate);
        assert!(!a.private_key.is_empty());
    }

    #[test]
    fn counter_mode_is_its_own_inverse() {
        let mut c = CmCipher { key: [7; 16] };
        let iv = [1; 16];
        let mut sealed = [0u8; 40];
        c.encrypt(
            &iv,
            b"0123456789abcdef0123456789abcdef01234567",
            &mut sealed,
        )
        .unwrap();
        let mut plain = [0u8; 40];
        c.decrypt(&iv, &sealed, &mut plain).unwrap();
        assert_eq!(&plain, b"0123456789abcdef0123456789abcdef01234567");
    }

    #[test]
    fn gcm_round_trip() {
        let mut c = Gcm128(Aes128Gcm::new(&[3u8; 16].into()));
        let iv = [9; 12];
        let aad = [0u8; 12];
        let mut sealed = [0u8; 21];
        c.encrypt(&iv, &aad, b"hello", &mut sealed).unwrap();
        let mut plain = [0u8; 21];
        let n = c.decrypt(&iv, &[&aad], &sealed, &mut plain).unwrap();
        assert_eq!(&plain[..n], b"hello");
        sealed[0] ^= 1;
        assert!(c.decrypt(&iv, &[&aad], &sealed, &mut plain).is_err());
    }

    #[test]
    fn hmac_sha1_matches_rfc_2202() {
        // RFC 2202 test case 2.
        let mac = Sha1HmacImpl.sha1_hmac(b"Jefe", &[b"what do ya want ", b"for nothing?"]);
        assert_eq!(
            mac,
            [
                0xef, 0xfc, 0xdf, 0x6a, 0xe5, 0xeb, 0x2f, 0xa2, 0xd2, 0x74, 0x16, 0xd5, 0xf1, 0x84,
                0xdf, 0x9c, 0x25, 0x9a, 0x7c, 0x79
            ]
        );
    }
}
