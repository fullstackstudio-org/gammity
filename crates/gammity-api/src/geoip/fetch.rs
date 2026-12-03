//! Getting the database file: the address to download from, the download itself and what
//! comes out of the archive (`.mmdb`, `.mmdb.gz` or a `.tar.gz` that holds a `.mmdb`).

use std::io::Read;
use std::time::Duration;

use flate2::read::GzDecoder;

/// Largest download, as sent over the wire. The DB-IP country file is about 4 MiB.
const MAX_DOWNLOAD: u64 = 128 * 1024 * 1024;
/// Largest database after unpacking.
const MAX_DATABASE: u64 = 512 * 1024 * 1024;
/// The whole download, from the first byte of the request to the last of the answer.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The monthly file of DB-IP "IP to Country Lite" (CC BY 4.0) for `year` and `month`.
#[must_use]
pub fn dbip_url(year: i64, month: i64) -> String {
    format!("https://download.db-ip.com/free/dbip-country-lite-{year:04}-{month:02}.mmdb.gz")
}

/// The DB-IP addresses to try at `now_ms` (Unix milliseconds): this month's file, then last
/// month's, because the new file appears a day or so into the month.
#[must_use]
pub fn dbip_candidates(now_ms: i64) -> Vec<String> {
    let (year, month, _) =
        crate::session_stats::record::civil_from_days(crate::session_stats::record::day_of(now_ms));
    let (py, pm) = if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    };
    vec![dbip_url(year, month), dbip_url(py, pm)]
}

/// An address that is safe to log: the host only, never the path or query (which may hold a
/// licence key) or user info.
#[must_use]
pub fn log_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "the configured address".to_owned())
}

/// Why a download failed.
#[derive(Debug, PartialEq, Eq)]
pub struct FetchError {
    /// For people; holds no address.
    pub message: String,
    /// The server answered 404: the file is not there (yet).
    pub not_found: bool,
}

impl FetchError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            not_found: false,
        }
    }
}

/// Downloads `url` and returns what the server sent.
pub async fn download(url: &str) -> Result<Vec<u8>, FetchError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| FetchError::new("the address is invalid"))?;
    let loopback_http = parsed.scheme() == "http"
        && matches!(
            parsed.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        );
    if parsed.scheme() != "https" && !loopback_http {
        return Err(FetchError::new("the address must use https://"));
    }
    crate::auth::backend::install_crypto_provider();
    let client = reqwest::Client::builder()
        .user_agent(gammity_core::USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TOTAL_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| {
            FetchError::new(format!("cannot build the HTTP client: {}", e.without_url()))
        })?;
    let host = log_host(url);
    let mut response = client.get(parsed).send().await.map_err(|e| {
        FetchError::new(format!(
            "cannot reach {host}: {}",
            crate::geoip::describe(e)
        ))
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(FetchError {
            message: format!("{host} answered {status}"),
            not_found: status == reqwest::StatusCode::NOT_FOUND,
        });
    }
    if response.content_length().is_some_and(|n| n > MAX_DOWNLOAD) {
        return Err(FetchError::new("the download is too large"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        FetchError::new(format!(
            "the download from {host} broke off: {}",
            crate::geoip::describe(e)
        ))
    })? {
        if (body.len() + chunk.len()) as u64 > MAX_DOWNLOAD {
            return Err(FetchError::new("the download is too large"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The database inside a download: the bytes themselves, the content of a gzip file, or the
/// first `.mmdb` file of a tar archive (MaxMind serves `.tar.gz`).
pub fn unpack(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .take(MAX_DATABASE + 1)
            .read_to_end(&mut out)
            .map_err(|e| format!("the download is not a valid gzip file: {e}"))?;
        if out.len() as u64 > MAX_DATABASE {
            return Err("the database is too large".to_owned());
        }
        out
    } else {
        bytes
    };
    if is_tar(&bytes) {
        return first_mmdb_of_tar(&bytes);
    }
    Ok(bytes)
}

fn is_tar(bytes: &[u8]) -> bool {
    bytes.len() >= 512 && &bytes[257..262] == b"ustar"
}

/// The content of the first regular file named `*.mmdb` in a tar archive (ustar and GNU
/// headers; pax extension records are skipped).
fn first_mmdb_of_tar(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut at = 0usize;
    while at + 512 <= bytes.len() {
        let header = &bytes[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let name_end = header[..100].iter().position(|b| *b == 0).unwrap_or(100);
        let name = String::from_utf8_lossy(&header[..name_end]).into_owned();
        let size_text: String = header[124..136]
            .iter()
            .take_while(|b| **b != 0 && **b != b' ')
            .map(|b| char::from(*b))
            .collect();
        let size = usize::from_str_radix(size_text.trim(), 8)
            .map_err(|_| "the archive is damaged (bad entry size)".to_owned())?;
        let kind = header[156];
        let start = at + 512;
        let end = start
            .checked_add(size)
            .filter(|e| *e <= bytes.len())
            .ok_or_else(|| "the archive is cut off".to_owned())?;
        if (kind == b'0' || kind == 0) && name.to_ascii_lowercase().ends_with(".mmdb") {
            return Ok(bytes[start..end].to_vec());
        }
        at = start + size.div_ceil(512) * 512;
    }
    Err("the archive holds no .mmdb file".to_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;

    pub(crate) fn gzip(data: &[u8]) -> Vec<u8> {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    /// A one-file tar archive, with a directory entry before it.
    pub(crate) fn tar(name: &str, data: &[u8]) -> Vec<u8> {
        fn entry(out: &mut Vec<u8>, name: &str, kind: u8, data: &[u8]) {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            h[156] = kind;
            h[257..262].copy_from_slice(b"ustar");
            out.extend_from_slice(&h);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        let mut out = Vec::new();
        entry(&mut out, "GeoLite2-Country_20261201/", b'5', &[]);
        entry(
            &mut out,
            "GeoLite2-Country_20261201/COPYRIGHT.txt",
            b'0',
            b"text",
        );
        entry(&mut out, name, b'0', data);
        out.extend_from_slice(&[0u8; 1024]);
        out
    }

    #[test]
    fn dbip_files_are_named_by_month_and_fall_back_to_the_previous_one() {
        // 2026-12-03 and 2027-01-02.
        let dec = 1_796_300_000_000;
        assert_eq!(
            dbip_candidates(dec),
            [
                "https://download.db-ip.com/free/dbip-country-lite-2026-12.mmdb.gz",
                "https://download.db-ip.com/free/dbip-country-lite-2026-11.mmdb.gz"
            ]
        );
        let jan = 1_798_900_000_000;
        assert_eq!(
            dbip_candidates(jan),
            [
                "https://download.db-ip.com/free/dbip-country-lite-2027-01.mmdb.gz",
                "https://download.db-ip.com/free/dbip-country-lite-2026-12.mmdb.gz"
            ]
        );
    }

    #[test]
    fn logging_an_address_never_shows_a_key() {
        assert_eq!(
            log_host("https://u:secret@download.example.com/x?license_key=abc"),
            "download.example.com"
        );
        assert_eq!(log_host("not a url"), "the configured address");
    }

    #[test]
    fn raw_gzip_and_tar_downloads_unpack_to_the_database() {
        let db = b"\xAB\xCD\xEFMaxMind.com-not-really".to_vec();
        assert_eq!(unpack(db.clone()).unwrap(), db);
        assert_eq!(unpack(gzip(&db)).unwrap(), db);
        let archive = tar("GeoLite2-Country_20261201/GeoLite2-Country.mmdb", &db);
        assert_eq!(unpack(archive.clone()).unwrap(), db);
        assert_eq!(unpack(gzip(&archive)).unwrap(), db);
    }

    #[test]
    fn broken_downloads_are_errors() {
        assert!(unpack(vec![0x1f, 0x8b, 1, 2, 3]).is_err());
        let archive = tar("readme.txt", b"hello");
        assert_eq!(
            unpack(archive).unwrap_err(),
            "the archive holds no .mmdb file"
        );
        let mut cut = tar("a/b.mmdb", &[7u8; 2000]);
        cut.truncate(1600);
        assert!(unpack(cut).is_err());
    }
}
