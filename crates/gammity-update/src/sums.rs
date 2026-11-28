//! `SHA256SUMS` as written by `sha256sum`: `<64 hex digits>  <name>` (or ` *<name>` for
//! binary mode), one file per line.

use std::collections::HashMap;

use crate::{Result, UpdateError};

/// The checksums of a release, by file name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sums {
    entries: HashMap<String, [u8; 32]>,
}

impl Sums {
    /// The SHA-256 of `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&[u8; 32]> {
        self.entries.get(name)
    }

    /// Number of files listed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no file is listed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Parses a `SHA256SUMS` file. Blank lines are skipped; any other malformed line, a name listed
/// twice or an empty file is an error (the file is signed, so it has no reason to be odd).
///
/// # Errors
///
/// [`UpdateError::Verification`] on malformed content.
pub fn parse(text: &[u8]) -> Result<Sums> {
    let text = std::str::from_utf8(text)
        .map_err(|_| UpdateError::Verification("SHA256SUMS is not UTF-8 text".to_owned()))?;
    let mut entries = HashMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let bad = || UpdateError::Verification(format!("SHA256SUMS line {} is malformed", n + 1));
        let (hex, rest) = line.split_once(' ').ok_or_else(bad)?;
        let name = rest
            .strip_prefix(' ')
            .or_else(|| rest.strip_prefix('*'))
            .ok_or_else(bad)?;
        if name.is_empty() || name.contains('/') || name.contains('\\') {
            return Err(bad());
        }
        let digest = parse_hex(hex).ok_or_else(bad)?;
        if entries.insert(name.to_owned(), digest).is_some() {
            return Err(UpdateError::Verification(format!(
                "SHA256SUMS lists {name} more than once"
            )));
        }
    }
    if entries.is_empty() {
        return Err(UpdateError::Verification("SHA256SUMS is empty".to_owned()));
    }
    Ok(Sums { entries })
}

fn parse_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Lower-case hex of a digest.
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "faeaf3c7c377cb4351490988d9a1c8fed7d403a5b8066e5103af5d4dd96450fe";
    const B: &str = "7BF54EF24ECBCA3F418E6B74DDC055E3A23B2CBF31FFC0B9A25775189DF344AD";

    #[test]
    fn parses_sha256sum_output() {
        let text = format!(
            "{A}  gammity-1.0.0-x86_64-linux-musl.tar.gz\n{B} *gammity-x86_64-linux-musl\r\n\n"
        );
        let sums = parse(text.as_bytes()).expect("sums");
        assert_eq!(sums.len(), 2);
        let a = sums
            .get("gammity-1.0.0-x86_64-linux-musl.tar.gz")
            .expect("a");
        assert_eq!(to_hex(a), A);
        let b = sums.get("gammity-x86_64-linux-musl").expect("b");
        assert_eq!(to_hex(b), B.to_lowercase());
        assert!(sums.get("other").is_none());
    }

    #[test]
    fn rejects_malformed() {
        for text in [
            String::new(),
            "\n\n".to_owned(),
            format!("{A} name"),
            format!("{A}name"),
            format!("{}  name", &A[..62]),
            format!("{}zz  name", &A[..62]),
            format!("{A}  "),
            format!("{A}  dir/name"),
            format!("{A}  name\n{B}  name"),
            "not a checksum line".to_owned(),
        ] {
            assert!(parse(text.as_bytes()).is_err(), "accepted {text:?}");
        }
        assert!(parse(&[0xff, 0xfe]).is_err());
    }
}
