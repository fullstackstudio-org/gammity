//! TEST ONLY: a minisign signer for throwaway keys derived from a fixed seed, and a ustar/gzip
//! writer, so tests can build signed fake releases. Never used for real releases; the release
//! key lives in a GitHub Actions secret and only its public half is in the repository.

use std::io::Write;

use blake2::{Blake2b512, Digest};
use ring::signature::{Ed25519KeyPair, KeyPair};

/// A test-only minisign key pair.
#[derive(Debug)]
pub struct TestKey {
    pair: Ed25519KeyPair,
    key_id: [u8; 8],
}

impl Default for TestKey {
    fn default() -> Self {
        Self::new()
    }
}

impl TestKey {
    /// The default test key (seed `[7; 32]`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_seed([7; 32])
    }

    /// A test key from `seed`; its key id is derived from the seed too.
    ///
    /// # Panics
    ///
    /// Never: every 32-byte seed is a valid Ed25519 key.
    #[must_use]
    pub fn with_seed(seed: [u8; 32]) -> Self {
        #[allow(clippy::expect_used)]
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).expect("32-byte seed");
        let mut key_id = *b"TESTKEY0";
        key_id[7] = seed[0];
        Self { pair, key_id }
    }

    /// The public key as a `minisign.pub` file.
    #[must_use]
    pub fn public_key(&self) -> String {
        let mut bin = b"Ed".to_vec();
        bin.extend_from_slice(&self.key_id);
        bin.extend_from_slice(self.pair.public_key().as_ref());
        format!(
            "untrusted comment: TEST ONLY minisign public key\n{}\n",
            base64(&bin)
        )
    }

    /// A prehashed (`ED`) minisign signature of `data`, as a `.minisig` file.
    #[must_use]
    pub fn sign(&self, data: &[u8], trusted_comment: &str) -> String {
        let hash = Blake2b512::digest(data);
        self.signature_file(b"ED", hash.as_slice(), trusted_comment)
    }

    /// A legacy (`Ed`, not prehashed) signature, which the updater refuses.
    #[must_use]
    pub fn sign_legacy(&self, data: &[u8], trusted_comment: &str) -> String {
        self.signature_file(b"Ed", data, trusted_comment)
    }

    fn signature_file(&self, alg: &[u8; 2], message: &[u8], trusted_comment: &str) -> String {
        let sig = self.pair.sign(message);
        let mut line = alg.to_vec();
        line.extend_from_slice(&self.key_id);
        line.extend_from_slice(sig.as_ref());
        let mut global = sig.as_ref().to_vec();
        global.extend_from_slice(trusted_comment.as_bytes());
        let global_sig = self.pair.sign(&global);
        format!(
            "untrusted comment: TEST ONLY signature\n{}\ntrusted comment: {trusted_comment}\n{}\n",
            base64(&line),
            base64(global_sig.as_ref())
        )
    }
}

/// Standard base64 with padding.
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One file of a test tarball.
#[derive(Debug, Clone)]
pub struct TarEntry<'a> {
    /// Path inside the archive.
    pub path: &'a str,
    /// Content.
    pub data: &'a [u8],
    /// Mode bits.
    pub mode: u32,
    /// Type flag (`b'0'` for a regular file, `b'5'` for a directory, `b'2'` for a symlink).
    pub kind: u8,
}

impl<'a> TarEntry<'a> {
    /// A regular file.
    #[must_use]
    pub fn file(path: &'a str, data: &'a [u8], mode: u32) -> Self {
        Self {
            path,
            data,
            mode,
            kind: b'0',
        }
    }
}

/// A gzip-compressed ustar archive of `entries` (paths up to 100 bytes; longer ones get a GNU
/// `L` long-name entry first).
///
/// # Panics
///
/// Never in practice (writing to memory).
#[must_use]
pub fn tar_gz(entries: &[TarEntry<'_>]) -> Vec<u8> {
    let mut tar = Vec::new();
    for e in entries {
        if e.path.len() > 100 {
            let mut name = e.path.as_bytes().to_vec();
            name.push(0);
            push_entry(&mut tar, "././@LongLink", &name, 0o644, b'L');
        }
        push_entry(&mut tar, e.path, e.data, e.mode, e.kind);
    }
    tar.extend_from_slice(&[0u8; 1024]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    #[allow(clippy::expect_used)]
    {
        gz.write_all(&tar).expect("write to memory");
        gz.finish().expect("write to memory")
    }
}

fn push_entry(tar: &mut Vec<u8>, path: &str, data: &[u8], mode: u32, kind: u8) {
    let mut h = [0u8; 512];
    let name = path.as_bytes();
    let n = name.len().min(100);
    h[..n].copy_from_slice(&name[..n]);
    octal(&mut h[100..108], u64::from(mode));
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], data.len() as u64);
    octal(&mut h[136..148], 0);
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].fill(b' ');
    let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
    octal(&mut h[148..155], sum);
    tar.extend_from_slice(&h);
    tar.extend_from_slice(data);
    let pad = (512 - data.len() % 512) % 512;
    tar.extend(std::iter::repeat_n(0u8, pad));
}

/// Zero-padded octal with a terminating NUL, filling `field`.
fn octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = format!("{value:0digits$o}");
    field[..digits].copy_from_slice(&text.as_bytes()[text.len() - digits..]);
    field[digits] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
