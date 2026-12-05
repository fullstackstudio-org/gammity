//! The extents protocol of archive replication (AD-53, task 15L.9), without any HTTP.
//!
//! A publisher offers its archive as a list of extents ([`RemoteExtent`]) and ranged reads of
//! their two files (`.idx` and `.ts`). Only *committed* bytes are offered: of the extent being
//! written, the index up to its last complete record and the data up to the end of the
//! segment that record names, so a reader never sees a record whose data are not written yet.
//! Sealed extents never change, so a copy of one is final.
//!
//! The subscriber side talks to an [`ExtentSource`]; the API crate implements it over the
//! signed link (`/link/v1/streams/{id}/dvr/extents...`), tests implement it over a local
//! archive. The publisher side is [`ArchiveReader::extent_list`],
//! [`ArchiveReader::read_extent`] and [`wait_for_index`].

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::format::{extent_name, parse_day, parse_hms};
use crate::reader::ArchiveReader;

/// Longest a publisher waits for the index of an open extent to grow (the long poll).
pub const MAX_WAIT: Duration = Duration::from_secs(2);
/// Largest range one read answers; a longer request gets a shorter answer.
pub const MAX_READ: u64 = 8 << 20;
/// Most extents one list answers (a week of 10-minute extents is about 1000).
pub const MAX_LIST: usize = 4096;

/// One of the two files of an extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExtentFile {
    /// The index (`.idx`): header and records.
    Index,
    /// The data (`.ts`).
    Data,
}

impl ExtentFile {
    /// The file extension.
    #[must_use]
    pub fn ext(self) -> &'static str {
        match self {
            Self::Index => "idx",
            Self::Data => "ts",
        }
    }
}

/// Parses the two path segments of an extent file, `YYYY-MM-DD` and `HHMMSS.idx` or
/// `HHMMSS.ts`: digits (and the fixed separators) only, so nothing else can name a file.
#[must_use]
pub fn parse_extent_path(day: &str, file: &str) -> Option<(i64, ExtentFile)> {
    let (stem, ext) = file.split_once('.')?;
    let kind = match ext {
        "idx" => ExtentFile::Index,
        "ts" => ExtentFile::Data,
        _ => return None,
    };
    Some((parse_day(day)? * 86_400 + parse_hms(stem)?, kind))
}

/// The path of an extent file below `.../dvr/extents/`: `YYYY-MM-DD/HHMMSS.ext`.
#[must_use]
pub fn extent_path(name_secs: i64, file: ExtentFile) -> String {
    let (day, stem) = extent_name(name_secs);
    format!("{day}/{stem}.{}", file.ext())
}

/// One extent of a publisher's archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteExtent {
    /// The day directory (`YYYY-MM-DD`, UTC).
    pub day: String,
    /// The file stem (`HHMMSS`).
    pub name: String,
    /// Start of the first segment, Unix ms.
    pub start_ms: i64,
    /// End of the last segment, Unix ms.
    pub end_ms: i64,
    /// Sequence of the first segment.
    pub first_seq: u64,
    /// Sequence of the last segment.
    pub last_seq: u64,
    /// The extent is sealed: it never changes again.
    pub sealed: bool,
    /// Committed length of the data file.
    pub data_len: u64,
    /// Committed length of the index file (header, records and, when sealed, the seal).
    pub index_len: u64,
    /// Segment records.
    pub records: u32,
    /// SHA-256 of the data file (hex), for sealed extents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl RemoteExtent {
    /// The extent name in Unix seconds, when `day` and `name` are valid.
    #[must_use]
    pub fn name_secs(&self) -> Option<i64> {
        Some(parse_day(&self.day)? * 86_400 + parse_hms(&self.name)?)
    }
}

/// The answer of an extent list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtentList {
    /// The extents, oldest first.
    pub extents: Vec<RemoteExtent>,
    /// More than [`MAX_LIST`] extents are in the window: only the newest are listed; ask
    /// again with `to` set to the start of the first one for older ones.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Why an [`ExtentSource`] could not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// The publisher gives us no raw archive: the share `dvr_mirror` is missing, or the
    /// publisher has `storage_sync` off (both answer 403).
    NotShared,
    /// The extent (or the archive) does not exist (any more).
    NotFound,
    /// The publisher is busy; try again shortly.
    Busy,
    /// Anything else: connection, timeout, a bad answer. The text is for people and the log.
    Unavailable(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotShared => f.write_str("the raw archive is not given to this server (share dvr_mirror, or storage_sync is off there)"),
            Self::NotFound => f.write_str("not found"),
            Self::Busy => f.write_str("the upstream is busy"),
            Self::Unavailable(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for SourceError {}

/// Where a mirror copies an archive from.
#[async_trait]
pub trait ExtentSource: Send + Sync + fmt::Debug {
    /// A name for status, logs and the per-upstream transfer limit.
    fn id(&self) -> &str;

    /// The extents overlapping `[from_ms, to_ms)` (unbounded where `None`), oldest first.
    async fn list(
        &self,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    ) -> Result<Vec<RemoteExtent>, SourceError>;

    /// At most `len` committed bytes of `file` of extent `name` from `offset`; empty when
    /// `offset` is at or past the committed length.
    async fn read(
        &self,
        name: i64,
        file: ExtentFile,
        offset: u64,
        len: u64,
    ) -> Result<Bytes, SourceError>;

    /// The committed index bytes of extent `name` from `offset`, waiting up to [`MAX_WAIT`]
    /// for the index to grow when there are none yet; empty when it did not.
    async fn wait_index(&self, name: i64, offset: u64) -> Result<Bytes, SourceError>;
}

/// Waits until the committed index of extent `name` is longer than `offset` (or the extent is
/// sealed), at most `max_wait` (capped at [`MAX_WAIT`]). Returns the committed length and
/// whether the extent is sealed, or `None` when it does not exist.
pub async fn wait_for_index(
    reader: &ArchiveReader,
    name: i64,
    offset: u64,
    max_wait: Duration,
) -> Option<(u64, bool)> {
    let deadline = tokio::time::Instant::now() + max_wait.min(MAX_WAIT);
    loop {
        let (len, sealed) = reader.committed_len(name, ExtentFile::Index)?;
        if len > offset || sealed || tokio::time::Instant::now() >= deadline {
            return Some((len, sealed));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Lower-case hex of `bytes`.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extent_paths_are_digits_only() {
        // 2026-11-30 13:45:07 UTC
        let t = 1_796_046_307;
        assert_eq!(extent_path(t, ExtentFile::Index), "2026-11-30/134507.idx");
        assert_eq!(
            parse_extent_path("2026-11-30", "134507.ts"),
            Some((t, ExtentFile::Data))
        );
        assert_eq!(
            parse_extent_path("2026-11-30", "134507.idx"),
            Some((t, ExtentFile::Index))
        );
        for (day, file) in [
            ("2026-11-30", "134507.sum"),
            ("2026-11-30", "134507"),
            ("2026-11-30", "../x.ts"),
            ("..", "134507.ts"),
            ("2026-11-30", "13450.ts"),
            ("2026-11-3a", "134507.ts"),
            ("2026-11-30", "134507.ts.part"),
            ("2026-11-30", "+13450.ts"),
            ("2026-11-30", "246000.ts"),
            ("2026-02-30", "000000.ts"),
            ("2026-11-30", ".ts"),
        ] {
            assert_eq!(parse_extent_path(day, file), None, "{day}/{file}");
        }
    }

    #[test]
    fn the_list_round_trips() {
        let e = RemoteExtent {
            day: "2026-11-30".into(),
            name: "134507".into(),
            start_ms: 1_796_046_307_000,
            end_ms: 1_796_046_907_000,
            first_seq: 10,
            last_seq: 109,
            sealed: true,
            data_len: 1000,
            index_len: 32 + 101 * 64,
            records: 100,
            sha256: Some("ab".repeat(32)),
        };
        assert_eq!(e.name_secs(), Some(1_796_046_307));
        let list = ExtentList {
            extents: vec![e.clone()],
            truncated: false,
        };
        let text = serde_json::to_string(&list).expect("json");
        assert!(!text.contains("truncated"));
        let back: ExtentList = serde_json::from_str(&text).expect("parse");
        assert_eq!(back, list);
        let open = RemoteExtent {
            sealed: false,
            sha256: None,
            ..e
        };
        assert!(
            !serde_json::to_string(&open)
                .expect("json")
                .contains("sha256")
        );
    }
}
