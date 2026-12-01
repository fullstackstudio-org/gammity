//! HLS AES-128 segment encryption (AD-25, AD-26).
//!
//! Keys are derived, never stored: one 32-byte secret per installation
//! (`<data_dir>/keys/hls.key`, created on first use with mode 0600) and
//!
//! ```text
//! key(stream, output, period) = HMAC-SHA256(secret, "gammity-hls-key\0" stream "\0" output "\0" period_be)[0..16]
//! ```
//!
//! where `period_be` is the period as an unsigned 64-bit big-endian number and
//! `period = floor(segment_start_unix / rotate_s)` (`rotate_s: 0` means one key, period 0).
//! A restart, a reload or a second instance with the same secret derives the same keys.
//!
//! Live HLS encrypts whole segments with AES-128-CBC and PKCS#7 padding. The IV is the
//! RFC 8216 default: the media sequence number as a 128-bit big-endian number (zeros in
//! the high 8 bytes), so playlists need no `IV` attribute. The DVR will use explicit IVs
//! derived per recorded segment, see [`KeyDeriver::dvr_iv`].
//!
//! Key bytes never appear in `Debug` output: [`HlsKey`], [`KeyDeriver`] and
//! [`SegmentCipher`] redact them.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use aes::Aes128;
use bytes::Bytes;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeEncrypt, KeyIvInit};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use zeroize::Zeroize;

/// AES block size in bytes.
pub const BLOCK: usize = 16;
/// Length of the installation secret.
pub const SECRET_LEN: usize = 32;
/// File name of the secret below the key directory.
pub const SECRET_FILE: &str = "hls.key";
/// Domain separation prefix of the live key derivation.
const KEY_LABEL: &[u8] = b"gammity-hls-key\0";
/// Domain separation prefix of the DVR IV derivation.
const IV_LABEL: &[u8] = b"gammity-hls-iv\0";

type Aes128CbcEnc = cbc::Encryptor<Aes128>;
type HmacSha256 = Hmac<Sha256>;

/// A 16-byte AES-128 key. Its `Debug` output never shows the bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct HlsKey([u8; BLOCK]);

impl HlsKey {
    /// The key bytes (what the key endpoint sends).
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; BLOCK] {
        &self.0
    }
}

impl fmt::Debug for HlsKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HlsKey(..)")
    }
}

impl Drop for HlsKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Derives the HLS keys from the installation secret; see the module documentation.
pub struct KeyDeriver {
    secret: [u8; SECRET_LEN],
}

impl fmt::Debug for KeyDeriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyDeriver(..)")
    }
}

impl Drop for KeyDeriver {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl KeyDeriver {
    /// A deriver with this secret (tests, or a secret kept elsewhere).
    #[must_use]
    pub fn from_secret(secret: [u8; SECRET_LEN]) -> Self {
        Self { secret }
    }

    /// The path of the secret below the key directory `dir` (`<data_dir>/keys`).
    #[must_use]
    pub fn secret_path(dir: &Path) -> PathBuf {
        dir.join(SECRET_FILE)
    }

    /// Loads the secret from `<dir>/hls.key`, or creates it (32 random bytes, mode 0600,
    /// the directory mode 0700) when the file does not exist yet. A file of another length
    /// is an error: rotating every key by accident would break every player. A secret file
    /// that the group or others may read, or a key directory they may enter, is logged as
    /// a warning (the modes are not changed: the operator may have reasons).
    ///
    /// # Errors
    ///
    /// The directory or file cannot be created or read, the random source fails or the
    /// file is not 32 bytes long.
    pub fn load_or_create(dir: &Path) -> io::Result<Self> {
        let path = Self::secret_path(dir);
        match read_secret(&path) {
            Ok(secret) => {
                warn_if_exposed(dir, &path);
                return Ok(Self { secret });
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        create_dir(dir)?;
        warn_if_exposed(dir, &path);
        let mut secret = [0u8; SECRET_LEN];
        getrandom::fill(&mut secret)
            .map_err(|e| io::Error::other(format!("random source failed: {e}")))?;
        // Write a temporary file, then link it into place: a crash never leaves a short
        // secret behind, and a concurrent creator wins cleanly (we then read its secret).
        let written = write_temporary(dir, &secret).and_then(|tmp| {
            let linked = std::fs::hard_link(&tmp, &path);
            let _ = std::fs::remove_file(&tmp);
            linked
        });
        match written {
            Ok(()) => Ok(Self { secret }),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                secret.zeroize();
                Ok(Self {
                    secret: read_secret(&path)?,
                })
            }
            Err(e) => {
                secret.zeroize();
                Err(e)
            }
        }
    }

    fn mac(&self) -> HmacSha256 {
        // HMAC accepts keys of any length; 32 bytes cannot fail.
        <HmacSha256 as KeyInit>::new_from_slice(&self.secret)
            .unwrap_or_else(|_| unreachable!("HMAC takes keys of any length"))
    }

    /// The key of `output` of `stream` for `period`.
    #[must_use]
    pub fn key(&self, stream: &str, output: &str, period: u64) -> HlsKey {
        let mut mac = self.mac();
        mac.update(KEY_LABEL);
        mac.update(stream.as_bytes());
        mac.update(b"\0");
        mac.update(output.as_bytes());
        mac.update(b"\0");
        mac.update(&period.to_be_bytes());
        let out = mac.finalize().into_bytes();
        let mut key = [0u8; BLOCK];
        key.copy_from_slice(&out[..BLOCK]);
        HlsKey(key)
    }

    /// The explicit IV of a DVR segment of `stream` that starts at `start_ms` (Unix time in
    /// milliseconds): `HMAC-SHA256(secret, "gammity-hls-iv\0" stream "\0" start_ms_be)[0..16]`
    /// with `start_ms_be` an unsigned 64-bit big-endian number. Not used by live HLS (which
    /// uses the media sequence number); recorded segments are renumbered per playlist, so
    /// they carry their IV in the playlist instead.
    #[must_use]
    pub fn dvr_iv(&self, stream: &str, start_ms: u64) -> [u8; BLOCK] {
        let mut mac = self.mac();
        mac.update(IV_LABEL);
        mac.update(stream.as_bytes());
        mac.update(b"\0");
        mac.update(&start_ms.to_be_bytes());
        let out = mac.finalize().into_bytes();
        let mut iv = [0u8; BLOCK];
        iv.copy_from_slice(&out[..BLOCK]);
        iv
    }
}

fn read_secret(path: &Path) -> io::Result<[u8; SECRET_LEN]> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::with_capacity(SECRET_LEN + 1);
    file.take(SECRET_LEN as u64 + 1).read_to_end(&mut buf)?;
    let result = <[u8; SECRET_LEN]>::try_from(buf.as_slice()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} must hold exactly {SECRET_LEN} bytes (delete it to create a new secret, \
                 which changes every HLS key)",
                path.display()
            ),
        )
    });
    buf.zeroize();
    result
}

/// Attempts at a temporary file name before giving up.
const TEMP_ATTEMPTS: usize = 8;

/// Writes `data` to a new private file with a random name in `dir` and returns its path.
///
/// The name is random, not the process id: in a container every start is PID 1, so a file
/// left behind by a crash would collide with the next start's. A name that exists (left
/// behind, or a concurrent creator) is skipped for another one.
fn write_temporary(dir: &Path, data: &[u8]) -> io::Result<PathBuf> {
    for _ in 0..TEMP_ATTEMPTS {
        let mut suffix = [0u8; 8];
        getrandom::fill(&mut suffix)
            .map_err(|e| io::Error::other(format!("random source failed: {e}")))?;
        let suffix: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        let tmp = dir.join(format!("{SECRET_FILE}.{suffix}.tmp"));
        match write_private(&tmp, data) {
            Ok(()) => return Ok(tmp),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free temporary file name in {}", dir.display()),
    ))
}

/// Logs a warning when the key directory or the secret is open to the group or others.
fn warn_if_exposed(dir: &Path, secret: &Path) {
    for warning in exposure(dir, secret) {
        tracing::warn!("{warning}");
    }
}

/// What is wrong with the modes of the key directory and the secret, if anything.
#[cfg(unix)]
fn exposure(dir: &Path, secret: &Path) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| {
        std::fs::metadata(p)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
            .filter(|m| m & 0o077 != 0)
    };
    let mut warnings = Vec::new();
    if let Some(m) = mode(dir) {
        warnings.push(format!(
            "the HLS key directory {} has mode {m:03o}: other users can reach the key \
             secret; chmod 700 it",
            dir.display()
        ));
    }
    if let Some(m) = mode(secret) {
        warnings.push(format!(
            "the HLS key secret {} has mode {m:03o}: other users can read every HLS key; \
             chmod 600 it",
            secret.display()
        ));
    }
    warnings
}

#[cfg(not(unix))]
fn exposure(_dir: &Path, _secret: &Path) -> Vec<String> {
    Vec::new()
}

#[cfg(unix)]
fn create_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.sync_all()
}

/// The RFC 8216 default IV of a segment: its media sequence number, big-endian in the low
/// 8 bytes of 16.
#[must_use]
pub fn sequence_iv(sequence: u64) -> [u8; BLOCK] {
    let mut iv = [0u8; BLOCK];
    iv[8..].copy_from_slice(&sequence.to_be_bytes());
    iv
}

/// The key period of a segment that starts at `start_unix_s`: `floor(start / rotate_s)`, or
/// 0 for `rotate_s: 0` (one key).
#[must_use]
pub fn period_of(start_unix_s: u64, rotate_s: u32) -> u64 {
    if rotate_s == 0 {
        0
    } else {
        start_unix_s / u64::from(rotate_s)
    }
}

/// Encrypts the concatenation of `parts` with AES-128-CBC and PKCS#7 padding. The result is
/// 1 to 16 bytes longer than the input (always a multiple of 16).
#[must_use]
pub fn encrypt_segment(key: &HlsKey, iv: &[u8; BLOCK], parts: &[Bytes]) -> Bytes {
    let len: usize = parts.iter().map(Bytes::len).sum();
    let padded = (len / BLOCK + 1) * BLOCK;
    let mut buf = Vec::with_capacity(padded);
    for part in parts {
        buf.extend_from_slice(part);
    }
    buf.resize(padded, 0);
    let cipher = Aes128CbcEnc::new(key.as_bytes().into(), iv.into());
    let out = cipher
        .encrypt_padded::<Pkcs7>(&mut buf, len)
        .map(<[u8]>::len)
        .unwrap_or_else(|_| unreachable!("the buffer has room for the padding"));
    debug_assert_eq!(out, padded);
    Bytes::from(buf)
}

/// Decrypts what [`encrypt_segment`] produced (tests); `None` when the padding is wrong
/// (wrong key or IV, or not a multiple of 16 bytes).
#[cfg(any(test, feature = "test-util"))]
#[must_use]
pub fn decrypt_segment(key: &[u8; BLOCK], iv: &[u8; BLOCK], data: &[u8]) -> Option<Vec<u8>> {
    use cbc::cipher::BlockModeDecrypt;
    let mut buf = data.to_vec();
    let len = cbc::Decryptor::<Aes128>::new(key.into(), iv.into())
        .decrypt_padded::<Pkcs7>(&mut buf)
        .ok()?
        .len();
    buf.truncate(len);
    Some(buf)
}

/// Keys of an external key server for AES-128 (`encryption.keyserver`, task 16.4): the key
/// of a period, from memory (fetched ahead), and the URI players fetch it from.
pub trait AesKeySource: Send + Sync + fmt::Debug {
    /// The key of `period`.
    ///
    /// # Errors
    ///
    /// The key server has no key for the period (yet): nothing is published (fail closed).
    fn key(&self, period: u64) -> Result<[u8; BLOCK], crate::cmaf::encrypt::KeyMissing>;

    /// The URI of the key of `period` that the playlists name.
    fn uri(&self, period: u64) -> String;
}

/// Where the keys of a [`SegmentCipher`] come from.
enum CipherKeys {
    /// Derived from the installation secret.
    Derived(Arc<KeyDeriver>),
    /// An external key server, pinned per period on first use.
    External {
        source: Arc<dyn AesKeySource>,
        pinned: Mutex<BTreeMap<u64, HlsKey>>,
    },
}

/// Most key periods an external cipher remembers.
const MAX_PINNED: usize = 512;

/// The encryption of one HLS output: which keys it uses and how often they change.
pub struct SegmentCipher {
    keys: CipherKeys,
    stream: String,
    output: String,
    rotate_s: u32,
}

impl fmt::Debug for SegmentCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("SegmentCipher");
        match &self.keys {
            CipherKeys::Derived(deriver) => d.field("deriver", deriver),
            CipherKeys::External { source, .. } => d.field("source", source),
        };
        d.field("stream", &self.stream)
            .field("output", &self.output)
            .field("rotate_s", &self.rotate_s)
            .finish()
    }
}

impl SegmentCipher {
    /// The cipher of `output` of `stream`, with a new key every `rotate_s` seconds (0: one
    /// key).
    #[must_use]
    pub fn new(deriver: Arc<KeyDeriver>, stream: &str, output: &str, rotate_s: u32) -> Self {
        Self {
            keys: CipherKeys::Derived(deriver),
            stream: stream.to_owned(),
            output: output.to_owned(),
            rotate_s,
        }
    }

    /// A cipher with the keys of an external key server.
    #[must_use]
    pub fn external(
        source: Arc<dyn AesKeySource>,
        stream: &str,
        output: &str,
        rotate_s: u32,
    ) -> Self {
        Self {
            keys: CipherKeys::External {
                source,
                pinned: Mutex::new(BTreeMap::new()),
            },
            stream: stream.to_owned(),
            output: output.to_owned(),
            rotate_s,
        }
    }

    /// Seconds per key period (0: one key).
    #[must_use]
    pub fn rotate_s(&self) -> u32 {
        self.rotate_s
    }

    /// The period of a segment that starts at `start_unix_s`.
    #[must_use]
    pub fn period_at(&self, start_unix_s: u64) -> u64 {
        period_of(start_unix_s, self.rotate_s)
    }

    fn pinned(
        pinned: &Mutex<BTreeMap<u64, HlsKey>>,
    ) -> std::sync::MutexGuard<'_, BTreeMap<u64, HlsKey>> {
        pinned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Makes sure the key of `period` is known before a segment is encrypted with it.
    ///
    /// # Errors
    ///
    /// An external key server has no key for the period.
    pub fn prepare(&self, period: u64) -> Result<(), crate::cmaf::encrypt::KeyMissing> {
        let CipherKeys::External { source, pinned } = &self.keys else {
            return Ok(());
        };
        if Self::pinned(pinned).contains_key(&period) {
            return Ok(());
        }
        let key = HlsKey(source.key(period)?);
        let mut map = Self::pinned(pinned);
        map.entry(period).or_insert(key);
        while map.len() > MAX_PINNED {
            let Some(&oldest) = map.keys().next() else {
                break;
            };
            if oldest == period {
                break;
            }
            map.remove(&oldest);
        }
        Ok(())
    }

    /// The key of `period`; `None` for an external key that was never prepared.
    #[must_use]
    pub fn key(&self, period: u64) -> Option<HlsKey> {
        match &self.keys {
            CipherKeys::Derived(d) => Some(d.key(&self.stream, &self.output, period)),
            CipherKeys::External { pinned, .. } => Self::pinned(pinned).get(&period).cloned(),
        }
    }

    /// The URI of the key of `period` when it is served by an external key server (players
    /// fetch it there); `None` for gammity's own key route.
    #[must_use]
    pub fn key_uri(&self, period: u64) -> Option<String> {
        match &self.keys {
            CipherKeys::Derived(_) => None,
            CipherKeys::External { source, .. } => Some(source.uri(period)),
        }
    }

    /// Encrypts the segment numbered `sequence` with the key of `period`; `None` when the key
    /// is not known ([`Self::prepare`] first).
    #[must_use]
    pub fn encrypt(&self, period: u64, sequence: u64, parts: &[Bytes]) -> Option<Bytes> {
        let key = self.key(period)?;
        Some(encrypt_segment(&key, &sequence_iv(sequence), parts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cbc::cipher::BlockModeDecrypt;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn secret() -> [u8; SECRET_LEN] {
        core::array::from_fn(|i| i as u8)
    }

    #[test]
    fn key_derivation_matches_known_answers() {
        // Computed independently with Python's hmac module:
        // hmac.new(bytes(range(32)), b"gammity-hls-key\0tv1\0hls\0" + struct.pack(">Q", p),
        //          hashlib.sha256).hexdigest()[:32]
        let d = KeyDeriver::from_secret(secret());
        assert_eq!(
            d.key("tv1", "hls", 491_666).as_bytes().to_vec(),
            hex("1801cbee8fbcd817a38fd035cfb1f33e")
        );
        assert_eq!(
            d.key("tv1", "hls", 491_667).as_bytes().to_vec(),
            hex("8ff9d7da9e23a86e95e009885b22a19e")
        );
        assert_eq!(
            d.dvr_iv("tv1", 1_764_300_000_123).to_vec(),
            hex("933d6fb85c75a1654887bc060c9b50a9")
        );
        // Stream and output are separated, so ("tv1", "hls") never collides with others.
        assert_ne!(d.key("tv1", "hls", 1), d.key("tv1h", "ls", 1));
    }

    #[test]
    fn aes_cbc_matches_the_nist_vector() {
        // NIST SP 800-38A, F.2.1 CBC-AES128.Encrypt.
        let key = HlsKey(hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap());
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let plain = hex(concat!(
            "6bc1bee22e409f96e93d7e117393172a",
            "ae2d8a571e03ac9c9eb76fac45af8e51",
            "30c81c46a35ce411e5fbc1191a0a52ef",
            "f69f2445df4f9b17ad2b417be66c3710"
        ));
        let expected = hex(concat!(
            "7649abac8119b246cee98e9b12e9197d",
            "5086cb9b507219ee95db113a917678b2",
            "73bed6b8e3c1743b7116e69e22229516",
            "3ff1caa1681fac09120eca307586e1a7"
        ));
        // Split in uneven parts: the result is the same as for one buffer.
        let parts = vec![
            Bytes::copy_from_slice(&plain[..5]),
            Bytes::copy_from_slice(&plain[5..40]),
            Bytes::copy_from_slice(&plain[40..]),
        ];
        let ct = encrypt_segment(&key, &iv, &parts);
        assert_eq!(ct.len(), 80, "a full block of PKCS#7 padding");
        assert_eq!(&ct[..64], expected.as_slice());
        let mut buf = ct.to_vec();
        let pt = cbc::Decryptor::<Aes128>::new(key.as_bytes().into(), (&iv).into())
            .decrypt_padded::<Pkcs7>(&mut buf)
            .unwrap();
        assert_eq!(pt, plain.as_slice());
    }

    #[test]
    fn iv_and_period() {
        let iv = sequence_iv(0x0102_0304_0506_0708);
        assert_eq!(&iv[..8], &[0; 8]);
        assert_eq!(&iv[8..], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(period_of(1_764_300_007, 10), 176_430_000);
        assert_eq!(period_of(1_764_300_007, 0), 0);
    }

    #[test]
    fn debug_never_shows_key_material() {
        let d = Arc::new(KeyDeriver::from_secret([0xAB; 32]));
        let c = SegmentCipher::new(Arc::clone(&d), "s", "o", 10);
        let text = format!("{d:?} {c:?} {:?}", c.key(1));
        assert!(!text.to_lowercase().contains("ab, "), "{text}");
        assert!(!text.contains("171"), "{text}");
        assert!(text.contains("KeyDeriver(..)") && text.contains("HlsKey(..)"));
    }

    #[test]
    fn a_stale_temporary_file_does_not_break_the_start() {
        let dir = std::env::temp_dir().join(format!(
            "gammity-hls-stale-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // What the old naming left behind after a crash of PID 1 in a container.
        let stale = dir.join(format!("{SECRET_FILE}.{}.tmp", std::process::id()));
        std::fs::write(&stale, b"partial").unwrap();
        let deriver = KeyDeriver::load_or_create(&dir).unwrap();
        let again = KeyDeriver::load_or_create(&dir).unwrap();
        assert_eq!(deriver.key("s", "o", 1), again.key("s", "o", 1));
        // Only the secret and the stale file are there: our temporary file is gone.
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let mut expected = vec![
            SECRET_FILE.to_owned(),
            stale.file_name().unwrap().to_string_lossy().into_owned(),
        ];
        expected.sort();
        assert_eq!(names, expected);
        // A directory other users may enter is reported (the modes are left alone).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let secret = KeyDeriver::secret_path(&dir);
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(exposure(&dir, &secret).is_empty());
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o644)).unwrap();
            let warnings = exposure(&dir, &secret);
            assert_eq!(warnings.len(), 2, "{warnings:?}");
            assert!(warnings[0].contains("755") && warnings[1].contains("644"));
        }
        // Temporary names are random and never reused.
        let a = write_temporary(&dir, b"x").unwrap();
        let b = write_temporary(&dir, b"x").unwrap();
        assert_ne!(a, b);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn secret_is_created_once_with_private_permissions() {
        let dir = std::env::temp_dir().join(format!(
            "gammity-hls-key-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let keys = dir.join("keys");
        let a = KeyDeriver::load_or_create(&keys).unwrap();
        let b = KeyDeriver::load_or_create(&keys).unwrap();
        assert_eq!(a.key("s", "o", 1), b.key("s", "o", 1), "same secret");
        let path = KeyDeriver::secret_path(&keys);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Only the secret is left in the directory.
        let names: Vec<_> = std::fs::read_dir(&keys).unwrap().collect();
        assert_eq!(names.len(), 1);
        std::fs::write(&path, b"short").unwrap();
        let err = KeyDeriver::load_or_create(&keys).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
