//! Common encryption of CMAF fragments (ISO/IEC 23001-7, AD-67): the `cenc` scheme
//! (AES-128-CTR) and the `cbcs` scheme (AES-128-CBC with a pattern and a constant IV).
//!
//! - **Video** (H.264, HEVC) uses subsample encryption: every sample is a sequence of
//!   length-prefixed NAL units; the 4-byte length, the NAL unit header and the slice header
//!   stay clear, the rest of a VCL NAL unit is protected. The slice header is measured
//!   bit-exact with the SPS and PPS of the track ([`super::slice_header`]); a slice whose
//!   header cannot be measured keeps [`FALLBACK_CLEAR`] bytes clear (counted in
//!   [`EncryptionStats::header_fallbacks`]). Non-VCL NAL units (SEI) stay clear. With `cenc` the protected part of a NAL
//!   unit is a whole number of 16-byte blocks (the remainder moves to the clear part in
//!   front of it); with `cbcs` the protected part is encrypted in the 1:9 pattern (one block
//!   encrypted, nine clear, a partial last block clear) and the CBC chain restarts with the
//!   constant IV at every subsample. The `saiz` entry of a sample is one byte, so a sample
//!   has at most [`max_subsamples`] subsamples (40 with `cenc`, 42 with `cbcs`); further VCL
//!   NAL units of such a sample stay clear (counted in [`EncryptionStats::clear_slices`]).
//! - **Audio** is encrypted as a whole sample (`cenc`: every byte; `cbcs`: every whole
//!   16-byte block, a partial last block stays clear, as the scheme defines).
//! - **IVs**: `cenc` uses 8-byte per-sample IVs from a counter that starts at a random value
//!   for every track and counts up per sample (the low 8 bytes of the counter block count
//!   the 16-byte blocks within a sample), so no counter block is used twice with one key.
//!   `cbcs` uses one random constant IV per [`Encryptor`] (`tenc` / `seig`).
//! - **Keys** come from a key provider ([`CencConfig::keys`]; the `static` provider of the
//!   configuration in this version). With `rotate_s` and more than one key, the key period
//!   of a segment is its start on the media timeline divided by `rotate_s`, and period `p`
//!   uses key `p % keys`. Every fragment then names its key in a `seig` sample group and
//!   carries the `pssh` boxes of that key; without rotation the init segment's `tenc` and
//!   `pssh` are all there is.
//!
//! Key bytes never appear in `Debug` output and are zeroised when dropped (the AES key
//! schedules too).

use std::fmt;

use aes::Aes128;
use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use zeroize::Zeroize;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::boxes::{FragmentProtection, InitProtection, SampleAux, SeigEntry, Subsample, pssh_box};
use super::slice_header::SliceParams;

/// Bytes of a content key and of a key id.
pub const KEY_LEN: usize = 16;
/// AES block size.
const BLOCK: usize = 16;
/// Per-sample IV size of `cenc`.
pub const CENC_IV_SIZE: u8 = 8;
/// The `cbcs` pattern of video: one block encrypted, nine clear.
pub const VIDEO_PATTERN: (u8, u8) = (1, 9);
/// Bytes of NAL unit data (header included) that stay clear when a slice header cannot be
/// measured: more than any slice header of a broadcast stream (an HEVC header with hundreds
/// of entry points included).
pub const FALLBACK_CLEAR: usize = 1024;

/// Most subsamples of one sample with per-sample IVs of `iv_size` bytes: its `saiz` entry
/// (one byte) must hold `iv + 2 + 6 * subsamples`.
#[must_use]
pub const fn max_subsamples(iv_size: usize) -> usize {
    (255 - 2 - iv_size) / 6
}
/// Largest `BytesOfClearData` of one subsample.
const MAX_CLEAR: usize = 0xFFFF;

/// The protection scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    /// `cenc`: AES-128-CTR, 8-byte per-sample IVs.
    Cenc,
    /// `cbcs`: AES-128-CBC, 1:9 pattern for video, a constant IV.
    Cbcs,
}

impl Scheme {
    /// The `schm` scheme type.
    #[must_use]
    pub fn fourcc(self) -> [u8; 4] {
        match self {
            Self::Cenc => *b"cenc",
            Self::Cbcs => *b"cbcs",
        }
    }

    /// The name (`cenc`, `cbcs`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cenc => "cenc",
            Self::Cbcs => "cbcs",
        }
    }

    /// The `METHOD` of an HLS `EXT-X-KEY` (`SAMPLE-AES-CTR`, `SAMPLE-AES`).
    #[must_use]
    pub fn hls_method(self) -> &'static str {
        match self {
            Self::Cenc => "SAMPLE-AES-CTR",
            Self::Cbcs => "SAMPLE-AES",
        }
    }
}

/// A DRM system that the packager signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DrmSystem {
    /// W3C ClearKey (the key in the clear from a licence endpoint; for tests).
    ClearKey,
    /// Google Widevine.
    Widevine,
    /// Microsoft PlayReady.
    PlayReady,
}

/// System id of the W3C common `pssh` format (ClearKey).
pub const COMMON_SYSTEM_ID: [u8; 16] = [
    0x10, 0x77, 0xef, 0xec, 0xc0, 0xb2, 0x4d, 0x02, 0xac, 0xe3, 0x3c, 0x1e, 0x52, 0xe2, 0xfb, 0x4b,
];
/// Widevine system id.
pub const WIDEVINE_SYSTEM_ID: [u8; 16] = [
    0xed, 0xef, 0x8b, 0xa9, 0x79, 0xd6, 0x4a, 0xce, 0xa3, 0xc8, 0x27, 0xdc, 0xd5, 0x1d, 0x21, 0xed,
];
/// PlayReady system id.
pub const PLAYREADY_SYSTEM_ID: [u8; 16] = [
    0x9a, 0x04, 0xf0, 0x79, 0x98, 0x40, 0x42, 0x86, 0xab, 0x92, 0xe6, 0x5b, 0xe0, 0x88, 0x5f, 0x95,
];
/// The DASH-IF scheme of ClearKey in an MPD (`urn:uuid:e2719d58-...`).
pub const DASHIF_CLEARKEY_SCHEME: &str = "urn:uuid:e2719d58-a985-b3c9-781a-b030af78d30e";

impl DrmSystem {
    /// The system id of its `pssh` boxes.
    #[must_use]
    pub fn system_id(self) -> [u8; 16] {
        match self {
            Self::ClearKey => COMMON_SYSTEM_ID,
            Self::Widevine => WIDEVINE_SYSTEM_ID,
            Self::PlayReady => PLAYREADY_SYSTEM_ID,
        }
    }

    /// The name in the configuration (`clearkey`, `widevine`, `playready`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClearKey => "clearkey",
            Self::Widevine => "widevine",
            Self::PlayReady => "playready",
        }
    }

    /// The `schemeIdUri` of its MPD `ContentProtection` element.
    #[must_use]
    pub fn dash_scheme(self) -> String {
        match self {
            Self::ClearKey => DASHIF_CLEARKEY_SCHEME.to_owned(),
            other => format!("urn:uuid:{}", uuid(&other.system_id())),
        }
    }

    /// The `value` of its MPD `ContentProtection` element.
    #[must_use]
    pub fn dash_value(self) -> &'static str {
        match self {
            Self::ClearKey => "ClearKey1.0",
            Self::Widevine => "Widevine",
            Self::PlayReady => "MSPR 2.0",
        }
    }

    /// The `KEYFORMAT` of its HLS `EXT-X-KEY`.
    #[must_use]
    pub fn hls_keyformat(self) -> String {
        match self {
            Self::ClearKey => "identity".to_owned(),
            Self::Widevine => format!("urn:uuid:{}", uuid(&WIDEVINE_SYSTEM_ID)),
            Self::PlayReady => "com.microsoft.playready".to_owned(),
        }
    }
}

/// A key id as a UUID (`8-4-4-4-12` lowercase hex), as `cenc:default_KID` writes it.
#[must_use]
pub fn uuid(id: &[u8; 16]) -> String {
    let h = hex(id);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Lowercase hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Parses 32 hex digits (dashes, as in a UUID, are ignored) into 16 bytes.
#[must_use]
pub fn parse_hex16(text: &str) -> Option<[u8; 16]> {
    let digits: Vec<u8> = text.bytes().filter(|b| *b != b'-').collect();
    if digits.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, pair) in digits.chunks(2).enumerate() {
        let s = std::str::from_utf8(pair).ok()?;
        out[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64_with(data: &[u8], table: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(c.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(c.get(2).copied().unwrap_or(0));
        for i in 0..=c.len() {
            out.push(char::from(table[((n >> (18 - 6 * i)) & 0x3F) as usize]));
        }
        if pad {
            for _ in c.len()..3 {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64 with padding.
#[must_use]
pub fn base64(data: &[u8]) -> String {
    b64_with(data, B64, true)
}

/// URL-safe base64 without padding (the key ids and keys of a ClearKey licence, RFC 7517).
#[must_use]
pub fn base64url(data: &[u8]) -> String {
    b64_with(data, B64URL, false)
}

/// Decodes base64 (standard or URL-safe, padding optional). `None` for anything else.
#[must_use]
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    // Leftover bits must be padding zeros, and a single leftover character is invalid.
    if bits >= 6 || acc & ((1 << bits) - 1) != 0 {
        return None;
    }
    Some(out)
}

/// A content key and its key id. `Debug` shows the key id only; the key is zeroised when
/// dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct ContentKey {
    kid: [u8; KEY_LEN],
    key: [u8; KEY_LEN],
}

impl ContentKey {
    /// A key with its id.
    #[must_use]
    pub fn new(kid: [u8; KEY_LEN], key: [u8; KEY_LEN]) -> Self {
        Self { kid, key }
    }

    /// The key id.
    #[must_use]
    pub fn kid(&self) -> &[u8; KEY_LEN] {
        &self.kid
    }

    /// The key bytes (what a ClearKey licence sends). Never log them.
    #[must_use]
    pub fn key(&self) -> &[u8; KEY_LEN] {
        &self.key
    }
}

impl fmt::Debug for ContentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentKey({}, ..)", uuid(&self.kid))
    }
}

impl Drop for ContentKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// System-specific data of a `pssh` box (Widevine, PlayReady), as the key provider gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsshData {
    /// The system.
    pub system: DrmSystem,
    /// The data inside the `pssh` box.
    pub data: Vec<u8>,
}

/// What an [`Encryptor`] is made from.
#[derive(Debug, Clone)]
pub struct CencConfig {
    /// The scheme.
    pub scheme: Scheme,
    /// The keys (at least one); key period `p` uses key `p % len`.
    pub keys: Vec<ContentKey>,
    /// Seconds of media per key period (0: one key).
    pub rotate_s: u32,
    /// The DRM systems to signal, in order.
    pub systems: Vec<DrmSystem>,
    /// `pssh` data of the systems that need it (Widevine, PlayReady); ClearKey's `pssh` is
    /// made from the key id.
    pub pssh_data: Vec<PsshData>,
}

/// The media type of a track, as encryption sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleCodec {
    /// H.264: NAL units with a one-byte header, VCL types 1 to 5.
    Avc,
    /// HEVC: NAL units with a two-byte header, VCL types 0 to 31.
    Hevc,
    /// Audio: whole-sample encryption.
    Audio,
}

impl SampleCodec {
    fn is_video(self) -> bool {
        !matches!(self, Self::Audio)
    }
}

/// Encrypts the samples of the tracks of one output and describes the protection for the
/// boxes, the MPD and the playlists; see the module documentation.
pub struct Encryptor {
    scheme: Scheme,
    keys: Vec<ContentKey>,
    ciphers: Vec<Aes128>,
    rotate_s: u32,
    systems: Vec<DrmSystem>,
    pssh_data: Vec<PsshData>,
    constant_iv: [u8; BLOCK],
    /// Random start of the `cenc` IV counters ([`Self::iv_start`]).
    iv_seed: u64,
    header_fallbacks: AtomicU64,
    clear_slices: AtomicU64,
    warned: AtomicBool,
}

/// Counters of an [`Encryptor`] (for the output status).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncryptionStats {
    /// Slices whose header could not be measured: they kept [`FALLBACK_CLEAR`] bytes clear.
    pub header_fallbacks: u64,
    /// Slices left wholly clear because their sample had no room for another subsample.
    pub clear_slices: u64,
}

impl fmt::Debug for Encryptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encryptor")
            .field("scheme", &self.scheme)
            .field("keys", &self.keys)
            .field("rotate_s", &self.rotate_s)
            .field("systems", &self.systems)
            .finish_non_exhaustive()
    }
}

impl Encryptor {
    /// An encryptor for `cfg`, with a random constant IV (`cbcs`).
    ///
    /// # Errors
    ///
    /// No key, two keys with one key id, or the random source fails.
    pub fn new(cfg: CencConfig) -> Result<Self, String> {
        let mut iv = [0u8; BLOCK];
        getrandom::fill(&mut iv).map_err(|e| format!("random source failed: {e}"))?;
        let mut seed = [0u8; 8];
        getrandom::fill(&mut seed).map_err(|e| format!("random source failed: {e}"))?;
        let mut enc = Self::with_constant_iv(cfg, iv)?;
        enc.iv_seed = u64::from_be_bytes(seed);
        Ok(enc)
    }

    /// [`Self::new`] with a given constant IV (tests).
    ///
    /// # Errors
    ///
    /// No key, or two keys with one key id.
    pub fn with_constant_iv(cfg: CencConfig, constant_iv: [u8; BLOCK]) -> Result<Self, String> {
        if cfg.keys.is_empty() {
            return Err("no content key".into());
        }
        for (i, k) in cfg.keys.iter().enumerate() {
            if cfg.keys[..i].iter().any(|o| o.kid == k.kid) {
                return Err(format!("key id {} appears twice", uuid(&k.kid)));
            }
        }
        let ciphers = cfg
            .keys
            .iter()
            .map(|k| Aes128::new(&Array::from(k.key)))
            .collect();
        Ok(Self {
            scheme: cfg.scheme,
            keys: cfg.keys,
            ciphers,
            rotate_s: cfg.rotate_s,
            systems: cfg.systems,
            pssh_data: cfg.pssh_data,
            constant_iv,
            iv_seed: 0,
            header_fallbacks: AtomicU64::new(0),
            clear_slices: AtomicU64::new(0),
            warned: AtomicBool::new(false),
        })
    }

    /// The scheme.
    #[must_use]
    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The first `cenc` IV of a packager: the random seed of this encryptor (drawn in
    /// [`Self::new`], which fails rather than encrypt with predictable IVs). A packager counts
    /// one IV per sample over all its tracks, so no counter block repeats with one key.
    #[must_use]
    pub fn iv_start(&self) -> u64 {
        self.iv_seed
    }

    /// What encryption had to leave clearer than it should (see [`EncryptionStats`]).
    #[must_use]
    pub fn stats(&self) -> EncryptionStats {
        EncryptionStats {
            header_fallbacks: self.header_fallbacks.load(Ordering::Relaxed),
            clear_slices: self.clear_slices.load(Ordering::Relaxed),
        }
    }

    /// The signalled systems.
    #[must_use]
    pub fn systems(&self) -> &[DrmSystem] {
        &self.systems
    }

    /// Whether the key changes: `rotate_s` set and more than one key.
    #[must_use]
    pub fn rotates(&self) -> bool {
        self.rotate_s > 0 && self.keys.len() > 1
    }

    /// The key period of a segment that starts at `start_90k` on the media timeline.
    #[must_use]
    pub fn key_period(&self, start_90k: u64) -> u64 {
        if self.rotates() {
            start_90k / crate::cutter::PTS_HZ / u64::from(self.rotate_s)
        } else {
            0
        }
    }

    fn index(&self, period: u64) -> usize {
        (period % self.keys.len() as u64) as usize
    }

    /// The key id of `period`.
    #[must_use]
    pub fn kid(&self, period: u64) -> [u8; KEY_LEN] {
        self.keys[self.index(period)].kid
    }

    /// The key with id `kid`, if it is one of this encryptor's.
    #[must_use]
    pub fn key_by_kid(&self, kid: &[u8; KEY_LEN]) -> Option<&ContentKey> {
        self.keys.iter().find(|k| &k.kid == kid)
    }

    /// The `pssh` box of `system` for `period`: the W3C common format with the key id for
    /// ClearKey, the provider's data for the others (`None` when it has none).
    #[must_use]
    pub fn pssh(&self, system: DrmSystem, period: u64) -> Option<Vec<u8>> {
        match system {
            DrmSystem::ClearKey => Some(pssh_box(&COMMON_SYSTEM_ID, &[self.kid(period)], &[])),
            other => self
                .pssh_data
                .iter()
                .find(|d| d.system == other)
                .map(|d| pssh_box(&other.system_id(), &[], &d.data)),
        }
    }

    /// The system-specific data of `system`, if the provider gave some.
    #[must_use]
    pub fn system_data(&self, system: DrmSystem) -> Option<&[u8]> {
        self.pssh_data
            .iter()
            .find(|d| d.system == system)
            .map(|d| d.data.as_slice())
    }

    /// The `pssh` boxes of every signalled system for `period`, back to back.
    #[must_use]
    pub fn pssh_boxes(&self, period: u64) -> Vec<u8> {
        self.systems
            .iter()
            .filter_map(|s| self.pssh(*s, period))
            .flatten()
            .collect()
    }

    fn pattern(&self, codec: SampleCodec) -> (u8, u8) {
        match (self.scheme, codec.is_video()) {
            (Scheme::Cbcs, true) => VIDEO_PATTERN,
            (Scheme::Cbcs, false) => (1, 0),
            _ => (0, 0),
        }
    }

    fn iv_size(&self) -> u8 {
        match self.scheme {
            Scheme::Cenc => CENC_IV_SIZE,
            Scheme::Cbcs => 0,
        }
    }

    /// The protection of the init segment of a track whose first segment is in `period`.
    #[must_use]
    pub fn init_protection(&self, codec: SampleCodec, period: u64) -> InitProtection {
        InitProtection {
            scheme: self.scheme.fourcc(),
            kid: self.kid(period),
            iv_size: self.iv_size(),
            pattern: (self.scheme == Scheme::Cbcs).then(|| self.pattern(codec)),
            constant_iv: (self.scheme == Scheme::Cbcs).then_some(self.constant_iv),
            pssh: self.pssh_boxes(period),
        }
    }

    /// Encrypts the samples of one fragment of a track, in place, with the key of `period`,
    /// and returns what the fragment's boxes need. `counter` is the track's IV counter
    /// (`cenc`), `params` its parameter sets (video: to measure the slice headers).
    pub fn protect(
        &self,
        period: u64,
        codec: SampleCodec,
        samples: &mut [Vec<u8>],
        counter: &mut u64,
        params: Option<&SliceParams>,
    ) -> FragmentProtection {
        let aux = samples
            .iter_mut()
            .map(|s| self.encrypt_sample(period, codec, s, counter, params))
            .collect();
        let rotates = self.rotates();
        FragmentProtection {
            aux,
            subsamples: codec.is_video(),
            seig: rotates.then(|| SeigEntry {
                pattern: self.pattern(codec),
                iv_size: self.iv_size(),
                kid: self.kid(period),
                constant_iv: (self.scheme == Scheme::Cbcs).then_some(self.constant_iv),
            }),
            pssh: if rotates {
                self.pssh_boxes(period)
            } else {
                Vec::new()
            },
        }
    }

    /// Encrypts one sample in place with the key of `period`.
    pub fn encrypt_sample(
        &self,
        period: u64,
        codec: SampleCodec,
        data: &mut [u8],
        counter: &mut u64,
        params: Option<&SliceParams>,
    ) -> SampleAux {
        let cipher = &self.ciphers[self.index(period)];
        let subsamples = if codec.is_video() {
            let (subsamples, counts) = video_subsamples(data, codec, self.scheme, params);
            self.count(counts);
            subsamples
        } else {
            Vec::new()
        };
        match self.scheme {
            Scheme::Cenc => {
                let iv = counter.to_be_bytes();
                *counter = counter.wrapping_add(1);
                let mut ctr = Ctr::new(cipher, &iv);
                if subsamples.is_empty() {
                    ctr.apply(data);
                } else {
                    for_protected(data, &subsamples, |range| ctr.apply(range));
                }
                SampleAux {
                    iv: iv.to_vec(),
                    subsamples,
                }
            }
            Scheme::Cbcs => {
                if subsamples.is_empty() {
                    cbc_pattern(cipher, &self.constant_iv, data, 0, 0);
                } else {
                    let (crypt, skip) = VIDEO_PATTERN;
                    for_protected(data, &subsamples, |range| {
                        cbc_pattern(
                            cipher,
                            &self.constant_iv,
                            range,
                            usize::from(crypt),
                            usize::from(skip),
                        );
                    });
                }
                SampleAux {
                    iv: Vec::new(),
                    subsamples,
                }
            }
        }
    }
}

impl Encryptor {
    fn count(&self, c: SliceCounts) {
        if c.fallbacks == 0 && c.clear_slices == 0 {
            return;
        }
        self.header_fallbacks
            .fetch_add(u64::from(c.fallbacks), Ordering::Relaxed);
        self.clear_slices
            .fetch_add(u64::from(c.clear_slices), Ordering::Relaxed);
        if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                header_fallbacks = c.fallbacks,
                clear_slices = c.clear_slices,
                "DRM: some slices are encrypted less than they should be (an unmeasurable slice \
                 header keeps a safe clear margin, or a picture has more slices than a sample \
                 can describe); see the output status"
            );
        }
    }
}

/// An [`Encryptor`] shared by the periods and segments of an output; two are equal when
/// they are the same encryptor.
#[derive(Debug, Clone)]
pub struct SharedEncryptor(pub std::sync::Arc<Encryptor>);

impl PartialEq for SharedEncryptor {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SharedEncryptor {}

impl std::ops::Deref for SharedEncryptor {
    type Target = Encryptor;

    fn deref(&self) -> &Encryptor {
        &self.0
    }
}

/// Calls `f` with every protected range of `data` in order.
fn for_protected(data: &mut [u8], subsamples: &[Subsample], mut f: impl FnMut(&mut [u8])) {
    let mut at = 0usize;
    for s in subsamples {
        at += usize::from(s.clear);
        let end = (at + s.protected as usize).min(data.len());
        if at < end {
            f(&mut data[at..end]);
        }
        at = end;
    }
}

/// What [`video_subsamples`] found in one sample.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SliceCounts {
    /// Slices whose header could not be measured (they kept [`FALLBACK_CLEAR`] bytes clear).
    pub fallbacks: u32,
    /// Slices left clear because the sample had no room for another subsample.
    pub clear_slices: u32,
}

/// The subsamples of a length-prefixed video sample with the slice headers measured with
/// `params` (the track's parameter sets); see the module documentation.
#[must_use]
pub fn video_subsamples(
    data: &[u8],
    codec: SampleCodec,
    scheme: Scheme,
    params: Option<&SliceParams>,
) -> (Vec<Subsample>, SliceCounts) {
    let max = max_subsamples(match scheme {
        Scheme::Cenc => usize::from(CENC_IV_SIZE),
        Scheme::Cbcs => 0,
    });
    let mut counts = SliceCounts::default();
    let mut out = Vec::new();
    let mut clear = 0usize;
    let mut at = 0usize;
    while at + 4 <= data.len() {
        let len = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        let end = at + 4 + len;
        if len == 0 || end > data.len() {
            break;
        }
        let nal = &data[at + 4..end];
        let vcl = match codec {
            SampleCodec::Avc => (1..=5).contains(&(nal[0] & 0x1F)),
            SampleCodec::Hevc => (nal[0] >> 1) & 0x3F <= 31,
            SampleCodec::Audio => false,
        };
        let mut protected = 0;
        if vcl {
            let header = params.and_then(|p| match codec {
                SampleCodec::Avc => p.avc_header_len(nal),
                _ => p.hevc_header_len(nal),
            });
            let header = header.unwrap_or_else(|| {
                counts.fallbacks += 1;
                FALLBACK_CLEAR
            });
            protected = len.saturating_sub(header);
            if scheme == Scheme::Cenc {
                protected -= protected % BLOCK;
            }
            // Protect it only if the entries it takes, plus the most the rest of the sample
            // can take in clear entries, still fit.
            let entries = 1 + (clear + 4 + len - protected) / MAX_CLEAR;
            let rest = 1 + (data.len() - end) / MAX_CLEAR;
            if protected > 0 && out.len() + entries + rest > max {
                protected = 0;
                counts.clear_slices += 1;
            }
        }
        clear += 4 + len - protected;
        if protected > 0 {
            push_subsample(&mut out, clear, protected);
            clear = 0;
        }
        at = end;
    }
    clear += data.len() - at;
    if clear > 0 || out.is_empty() {
        push_subsample(&mut out, clear, 0);
    }
    (out, counts)
}

fn push_subsample(out: &mut Vec<Subsample>, mut clear: usize, protected: usize) {
    while clear > MAX_CLEAR {
        out.push(Subsample {
            clear: MAX_CLEAR as u16,
            protected: 0,
        });
        clear -= MAX_CLEAR;
    }
    out.push(Subsample {
        clear: clear as u16,
        protected: u32::try_from(protected).unwrap_or(u32::MAX),
    });
}

/// AES-CTR keystream that continues across calls (the protected ranges of one sample).
struct Ctr<'a> {
    cipher: &'a Aes128,
    counter: [u8; BLOCK],
    stream: [u8; BLOCK],
    used: usize,
}

impl<'a> Ctr<'a> {
    /// The counter block is the 8-byte IV followed by a 64-bit block counter from 0.
    fn new(cipher: &'a Aes128, iv: &[u8; 8]) -> Self {
        let mut counter = [0u8; BLOCK];
        counter[..8].copy_from_slice(iv);
        Self::with_counter(cipher, counter)
    }

    fn with_counter(cipher: &'a Aes128, counter: [u8; BLOCK]) -> Self {
        Self {
            cipher,
            counter,
            stream: [0u8; BLOCK],
            used: BLOCK,
        }
    }

    fn next_block(&mut self) {
        let mut block = Array::from(self.counter);
        self.cipher.encrypt_block(&mut block);
        self.stream.copy_from_slice(&block);
        let low = u64::from_be_bytes(self.counter[8..].try_into().unwrap_or([0; 8]));
        self.counter[8..].copy_from_slice(&low.wrapping_add(1).to_be_bytes());
        self.used = 0;
    }

    fn apply(&mut self, data: &mut [u8]) {
        for b in data {
            if self.used == BLOCK {
                self.next_block();
            }
            *b ^= self.stream[self.used];
            self.used += 1;
        }
    }
}

impl Drop for Ctr<'_> {
    fn drop(&mut self) {
        self.stream.zeroize();
    }
}

/// AES-CBC encryption in a pattern: `crypt` blocks encrypted, then `skip` blocks clear,
/// repeated; a partial block at the end stays clear. `crypt == 0` encrypts every whole
/// block. The chain starts with `iv`.
fn cbc_pattern(cipher: &Aes128, iv: &[u8; BLOCK], data: &mut [u8], crypt: usize, skip: usize) {
    let mut chain = *iv;
    let mut at = 0;
    let crypt = if crypt == 0 { usize::MAX } else { crypt };
    loop {
        let mut n = 0;
        while n < crypt {
            let Some(block) = data.get_mut(at..at + BLOCK) else {
                return;
            };
            for (b, c) in block.iter_mut().zip(&chain) {
                *b ^= c;
            }
            let mut a = Array::try_from(&*block).unwrap_or_default();
            cipher.encrypt_block(&mut a);
            block.copy_from_slice(&a);
            chain.copy_from_slice(&a);
            at += BLOCK;
            n += 1;
        }
        at += skip * BLOCK;
        if at >= data.len() {
            return;
        }
    }
}

/// Decrypts what [`Encryptor::encrypt_sample`] made (tests and diagnostics): `key` is the
/// content key, `constant_iv` the `cbcs` constant IV.
#[cfg(any(test, feature = "test-util"))]
#[must_use]
pub fn decrypt_sample(
    scheme: Scheme,
    key: &[u8; KEY_LEN],
    constant_iv: &[u8; BLOCK],
    aux: &SampleAux,
    data: &[u8],
    video: bool,
) -> Vec<u8> {
    use aes::cipher::BlockCipherDecrypt;
    let cipher = Aes128::new(&Array::from(*key));
    let mut out = data.to_vec();
    match scheme {
        Scheme::Cenc => {
            let iv: [u8; 8] = aux.iv.as_slice().try_into().unwrap_or([0; 8]);
            let mut ctr = Ctr::new(&cipher, &iv);
            if aux.subsamples.is_empty() {
                ctr.apply(&mut out);
            } else {
                for_protected(&mut out, &aux.subsamples, |r| ctr.apply(r));
            }
        }
        Scheme::Cbcs => {
            let decrypt = |range: &mut [u8], crypt: usize, skip: usize| {
                let mut chain = *constant_iv;
                let mut at = 0;
                let crypt = if crypt == 0 { usize::MAX } else { crypt };
                'outer: loop {
                    for _ in 0..crypt {
                        let Some(block) = range.get_mut(at..at + BLOCK) else {
                            break 'outer;
                        };
                        let mut a = Array::try_from(&*block).unwrap_or_default();
                        let next: [u8; BLOCK] = block.try_into().unwrap_or([0; BLOCK]);
                        cipher.decrypt_block(&mut a);
                        for ((b, x), c) in block.iter_mut().zip(a.iter()).zip(&chain) {
                            *b = x ^ c;
                        }
                        chain = next;
                        at += BLOCK;
                    }
                    at += skip * BLOCK;
                    if at >= range.len() {
                        break;
                    }
                }
            };
            if video && !aux.subsamples.is_empty() {
                for_protected(&mut out, &aux.subsamples, |r| decrypt(r, 1, 9));
            } else {
                decrypt(&mut out, 0, 0);
            }
        }
    }
    out
}

/// An encryptor for tests: key ids `01..01`, `02..02` (`keys` of them, keys `11..11`,
/// `22..22`), all three systems (Widevine data `08 01`, PlayReady object `aa bb`), a zero
/// constant IV.
#[cfg(any(test, feature = "test-util"))]
#[must_use]
pub fn test_encryptor(scheme: Scheme, keys: usize, rotate_s: u32) -> Encryptor {
    let keys = (1..=keys as u8)
        .map(|i| ContentKey::new([i; KEY_LEN], [i * 0x11; KEY_LEN]))
        .collect();
    Encryptor::with_constant_iv(
        CencConfig {
            scheme,
            keys,
            rotate_s,
            systems: vec![
                DrmSystem::ClearKey,
                DrmSystem::Widevine,
                DrmSystem::PlayReady,
            ],
            pssh_data: vec![
                PsshData {
                    system: DrmSystem::Widevine,
                    data: vec![0x08, 0x01],
                },
                PsshData {
                    system: DrmSystem::PlayReady,
                    data: vec![0xaa, 0xbb],
                },
            ],
        },
        [0; BLOCK],
    )
    .unwrap_or_else(|e| unreachable!("{e}"))
}

#[cfg(test)]
#[path = "encrypt_tests.rs"]
mod tests;
