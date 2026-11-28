//! Takes one file out of a `.tar.gz` (ustar/GNU/pax), in memory. The archive was already
//! checked against the signed `SHA256SUMS`; this only reads the one regular file we want and
//! never writes paths from the archive to disk.

use std::io::Read;

use crate::{Result, UpdateError};

const BLOCK: usize = 512;

/// Returns the content of the regular file at `wanted` (exact path) in the gzip-compressed tar
/// archive `gz`. At most `max` decompressed bytes are read.
///
/// # Errors
///
/// [`UpdateError::Verification`] when the archive is malformed, too large or has no such file.
pub fn extract_file(gz: &[u8], wanted: &str, max: u64) -> Result<Vec<u8>> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(gz)
        .take(max.saturating_add(1))
        .read_to_end(&mut tar)
        .map_err(|e| UpdateError::Verification(format!("the tarball is not valid gzip: {e}")))?;
    if tar.len() as u64 > max {
        return Err(UpdateError::Verification(format!(
            "the tarball unpacks to more than {max} bytes"
        )));
    }
    let bad = |what: &str| UpdateError::Verification(format!("the tarball is malformed: {what}"));
    let mut pos = 0usize;
    let mut long_name: Option<String> = None;
    while pos + BLOCK <= tar.len() {
        let header = &tar[pos..pos + BLOCK];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let size = usize::try_from(parse_octal(&header[124..136]).ok_or_else(|| bad("size"))?)
            .map_err(|_| bad("size"))?;
        let data_start = pos + BLOCK;
        let data_end = data_start.checked_add(size).ok_or_else(|| bad("size"))?;
        if data_end > tar.len() {
            return Err(bad("truncated entry"));
        }
        let data = &tar[data_start..data_end];
        let kind = header[156];
        let header_name = || {
            let name = cstr(&header[0..100]);
            let prefix = cstr(&header[345..500]);
            if &header[257..262] == b"ustar" && !prefix.is_empty() && header[262] == 0 {
                format!("{prefix}/{name}")
            } else {
                name
            }
        };
        match kind {
            // GNU long name: the next entry's path.
            b'L' => long_name = Some(cstr(data)),
            // pax extended header: may carry the next entry's path.
            b'x' => {
                if let Some(path) = pax_path(data) {
                    long_name = Some(path);
                }
            }
            // pax global header: ignored.
            b'g' => {}
            _ => {
                let path = long_name.take().unwrap_or_else(header_name);
                if (kind == b'0' || kind == 0) && path == wanted {
                    return Ok(data.to_vec());
                }
            }
        }
        pos = data_start + size.div_ceil(BLOCK) * BLOCK;
    }
    Err(UpdateError::Verification(format!(
        "the tarball has no file {wanted}"
    )))
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn parse_octal(field: &[u8]) -> Option<u64> {
    // Base-256 sizes (high bit set) are for files above 8 GiB: never a gammity binary.
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        return None;
    }
    let text = cstr(field);
    let text = text.trim_matches(|c: char| c == ' ' || c == '\0');
    if text.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(text, 8).ok()
}

/// The `path` record of a pax extended header (`<len> path=<value>\n` records).
fn pax_path(data: &[u8]) -> Option<String> {
    let mut rest = data;
    let mut found = None;
    while !rest.is_empty() {
        let space = rest.iter().position(|&b| b == b' ')?;
        let len: usize = std::str::from_utf8(&rest[..space]).ok()?.parse().ok()?;
        if len <= space || len > rest.len() {
            return None;
        }
        let record = &rest[space + 1..len];
        let record = record.strip_suffix(b"\n").unwrap_or(record);
        if let Some(value) = record.strip_prefix(b"path=") {
            found = Some(String::from_utf8_lossy(value).into_owned());
        }
        rest = &rest[len..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{TarEntry, tar_gz};

    #[test]
    fn extracts_the_wanted_file() {
        let gz = tar_gz(&[
            TarEntry {
                path: "gammity-1.0.0-x86_64-linux-musl/",
                data: b"",
                mode: 0o755,
                kind: b'5',
            },
            TarEntry::file(
                "gammity-1.0.0-x86_64-linux-musl/README.md",
                b"readme",
                0o644,
            ),
            TarEntry::file(
                "gammity-1.0.0-x86_64-linux-musl/gammity",
                &[1u8; 1300],
                0o755,
            ),
            TarEntry::file("gammity-1.0.0-x86_64-linux-musl/LICENSE-MIT", b"mit", 0o644),
        ]);
        let bin =
            extract_file(&gz, "gammity-1.0.0-x86_64-linux-musl/gammity", 1 << 20).expect("found");
        assert_eq!(bin, vec![1u8; 1300]);
        let readme =
            extract_file(&gz, "gammity-1.0.0-x86_64-linux-musl/README.md", 1 << 20).expect("found");
        assert_eq!(readme, b"readme");
    }

    #[test]
    fn long_names() {
        let long = format!("{}/gammity", "d".repeat(120));
        let gz = tar_gz(&[TarEntry::file(&long, b"bin", 0o755)]);
        assert_eq!(extract_file(&gz, &long, 1 << 20).expect("found"), b"bin");
    }

    #[test]
    fn missing_or_non_regular_or_oversized() {
        let gz = tar_gz(&[
            TarEntry {
                path: "x/gammity",
                data: b"",
                mode: 0o777,
                kind: b'2',
            },
            TarEntry::file("y/gammity", b"bin", 0o755),
        ]);
        // A symlink with the wanted path is not the binary.
        assert!(extract_file(&gz, "x/gammity", 1 << 20).is_err());
        assert!(extract_file(&gz, "gammity", 1 << 20).is_err());
        assert!(extract_file(&gz, "y/gammity", 1 << 20).is_ok());
        assert!(extract_file(&gz, "y/gammity", 600).is_err());
        assert!(extract_file(b"not gzip", "y/gammity", 1 << 20).is_err());
    }

    #[test]
    fn pax_path_records() {
        assert_eq!(pax_path(b"13 path=a/bc\n").as_deref(), Some("a/bc"));
        assert_eq!(
            pax_path(b"20 mtime=1700000000\n13 path=a/bc\n").as_deref(),
            Some("a/bc")
        );
        assert_eq!(pax_path(b"99 path=a\n"), None);
    }
}
