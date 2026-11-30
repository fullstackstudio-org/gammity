//! On-disk format of an extent index (`.idx`) and the extent file names (AD-17).
//!
//! Header, 32 bytes, little endian:
//!
//! | offset | size | field                                   |
//! |-------:|-----:|-----------------------------------------|
//! | 0      | 4    | magic `GDVR`                            |
//! | 4      | 2    | format version                          |
//! | 6      | 2    | header flags ([`HEADER_FLAG_IMPORTED`]) |
//! | 8      | 8    | stream id hash                          |
//! | 16     | 8    | extent start, Unix ms (`i64`)           |
//! | 24     | 4    | reserved (zero)                         |
//! | 28     | 4    | CRC-32 of bytes 0..28                   |
//!
//! Record, 64 bytes, little endian, one per segment:
//!
//! | offset | size | field                                         |
//! |-------:|-----:|-----------------------------------------------|
//! | 0      | 8    | `sequence`                                    |
//! | 8      | 8    | `start_unix_ms` (`i64`)                       |
//! | 16     | 8    | `start_pts` ([`NO_PTS`] when unknown)         |
//! | 24     | 4    | `duration_90k`                                |
//! | 28     | 8    | `offset` of the segment in the data file      |
//! | 36     | 4    | `len` of the segment                          |
//! | 40     | 2    | `flags` ([`flags`])                           |
//! | 42     | 18   | reserved (zero)                               |
//! | 60     | 4    | CRC-32 of bytes 0..60                         |
//!
//! The seal record (flag [`flags::SEAL`]) closes an extent: `offset` is the final data length,
//! `len` the number of segment records, `sequence` the last sequence, `start_unix_ms` the end
//! of the last segment. Its [`flags::GAP_BEFORE`] / [`flags::DISCONTINUITY`] bits summarise
//! whether any record of the extent has them, so the extent table knows without reading the
//! index.

use sha2::{Digest, Sha256};

/// Magic at the start of every index file.
pub const MAGIC: [u8; 4] = *b"GDVR";
/// Current format version.
pub const FORMAT_VERSION: u16 = 1;
/// Length of the index header.
pub const HEADER_LEN: usize = 32;
/// Length of one index record.
pub const RECORD_LEN: usize = 64;
/// Header flag: the extent was imported (not recorded by this node). Reserved for replication.
pub const HEADER_FLAG_IMPORTED: u16 = 1;
/// `start_pts` value for "unknown".
pub const NO_PTS: u64 = u64::MAX;
/// Largest index file accepted from disk (1 M records); anything larger is treated as corrupt.
pub const MAX_INDEX_LEN: u64 = (HEADER_LEN + RECORD_LEN * (1 << 20)) as u64;

/// Record flags.
pub mod flags {
    /// The segment starts a new timeline (input switch, source discontinuity).
    pub const DISCONTINUITY: u16 = 1 << 0;
    /// The segment starts with a video keyframe.
    pub const KEYFRAME: u16 = 1 << 1;
    /// Data are missing before this segment (dropped segments, recorder down, time jump).
    pub const GAP_BEFORE: u16 = 1 << 2;
    /// The seal record closing the extent.
    pub const SEAL: u16 = 1 << 15;
}

/// A header or record that cannot be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// Not enough bytes.
    #[error("truncated")]
    Short,
    /// The header magic is wrong.
    #[error("bad magic")]
    BadMagic,
    /// A format version this build does not understand.
    #[error("unsupported format version {0}")]
    UnsupportedVersion(u16),
    /// The CRC does not match.
    #[error("CRC mismatch")]
    BadCrc,
}

/// The index header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Format version.
    pub version: u16,
    /// Header flags.
    pub flags: u16,
    /// Hash of the stream id that recorded the extent ([`stream_hash`]).
    pub stream_hash: u64,
    /// Start of the extent (the first segment), Unix ms.
    pub start_unix_ms: i64,
}

impl Header {
    /// A header of the current version.
    #[must_use]
    pub fn new(stream_hash: u64, start_unix_ms: i64) -> Self {
        Self {
            version: FORMAT_VERSION,
            flags: 0,
            stream_hash,
            start_unix_ms,
        }
    }

    /// True for an imported extent.
    #[must_use]
    pub fn imported(&self) -> bool {
        self.flags & HEADER_FLAG_IMPORTED != 0
    }

    /// Encodes the header.
    #[must_use]
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[0..4].copy_from_slice(&MAGIC);
        b[4..6].copy_from_slice(&self.version.to_le_bytes());
        b[6..8].copy_from_slice(&self.flags.to_le_bytes());
        b[8..16].copy_from_slice(&self.stream_hash.to_le_bytes());
        b[16..24].copy_from_slice(&self.start_unix_ms.to_le_bytes());
        let crc = crc32fast::hash(&b[0..28]);
        b[28..32].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// Decodes and checks a header (magic, CRC, version).
    pub fn decode(b: &[u8]) -> Result<Self, FormatError> {
        let b = b.get(..HEADER_LEN).ok_or(FormatError::Short)?;
        if b[0..4] != MAGIC {
            return Err(FormatError::BadMagic);
        }
        if crc32fast::hash(&b[0..28]) != le_u32(&b[28..32]) {
            return Err(FormatError::BadCrc);
        }
        let version = le_u16(&b[4..6]);
        if version != FORMAT_VERSION {
            return Err(FormatError::UnsupportedVersion(version));
        }
        Ok(Self {
            version,
            flags: le_u16(&b[6..8]),
            stream_hash: le_u64(&b[8..16]),
            start_unix_ms: le_u64(&b[16..24]) as i64,
        })
    }
}

/// One index record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    /// Archive sequence number of the segment.
    pub sequence: u64,
    /// Wall-clock start of the segment, Unix ms (non-decreasing within an archive).
    pub start_unix_ms: i64,
    /// PTS of the first frame, [`NO_PTS`] when unknown.
    pub start_pts: u64,
    /// Duration on the 90 kHz clock.
    pub duration_90k: u32,
    /// Offset of the segment in the data file.
    pub offset: u64,
    /// Length of the segment in bytes.
    pub len: u32,
    /// [`flags`].
    pub flags: u16,
}

impl Record {
    /// The seal record of an extent with `records` segment records and `data_len` bytes.
    #[must_use]
    pub fn seal(
        records: u32,
        data_len: u64,
        last_sequence: u64,
        end_unix_ms: i64,
        summary: u16,
    ) -> Self {
        Self {
            sequence: last_sequence,
            start_unix_ms: end_unix_ms,
            start_pts: NO_PTS,
            duration_90k: 0,
            offset: data_len,
            len: records,
            flags: flags::SEAL | (summary & (flags::GAP_BEFORE | flags::DISCONTINUITY)),
        }
    }

    /// True for the seal record.
    #[must_use]
    pub fn is_seal(&self) -> bool {
        self.flags & flags::SEAL != 0
    }

    /// The duration in milliseconds.
    #[must_use]
    pub fn duration_ms(&self) -> i64 {
        i64::from(self.duration_90k) / 90
    }

    /// End of the segment (start + duration), Unix ms.
    #[must_use]
    pub fn end_unix_ms(&self) -> i64 {
        self.start_unix_ms.saturating_add(self.duration_ms())
    }

    /// End of the segment data in the data file.
    #[must_use]
    pub fn data_end(&self) -> u64 {
        self.offset.saturating_add(u64::from(self.len))
    }

    /// The PTS, if known.
    #[must_use]
    pub fn pts(&self) -> Option<u64> {
        (self.start_pts != NO_PTS).then_some(self.start_pts)
    }

    /// Encodes the record.
    #[must_use]
    pub fn encode(&self) -> [u8; RECORD_LEN] {
        let mut b = [0u8; RECORD_LEN];
        b[0..8].copy_from_slice(&self.sequence.to_le_bytes());
        b[8..16].copy_from_slice(&self.start_unix_ms.to_le_bytes());
        b[16..24].copy_from_slice(&self.start_pts.to_le_bytes());
        b[24..28].copy_from_slice(&self.duration_90k.to_le_bytes());
        b[28..36].copy_from_slice(&self.offset.to_le_bytes());
        b[36..40].copy_from_slice(&self.len.to_le_bytes());
        b[40..42].copy_from_slice(&self.flags.to_le_bytes());
        let crc = crc32fast::hash(&b[0..60]);
        b[60..64].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// Decodes a record and checks its CRC.
    pub fn decode(b: &[u8]) -> Result<Self, FormatError> {
        let b = b.get(..RECORD_LEN).ok_or(FormatError::Short)?;
        if crc32fast::hash(&b[0..60]) != le_u32(&b[60..64]) {
            return Err(FormatError::BadCrc);
        }
        Ok(Self {
            sequence: le_u64(&b[0..8]),
            start_unix_ms: le_u64(&b[8..16]) as i64,
            start_pts: le_u64(&b[16..24]),
            duration_90k: le_u32(&b[24..28]),
            offset: le_u64(&b[28..36]),
            len: le_u32(&b[36..40]),
            flags: le_u16(&b[40..42]),
        })
    }
}

/// Stable 64-bit hash of a stream id (the first 8 bytes of its SHA-256).
#[must_use]
pub fn stream_hash(id: &str) -> u64 {
    let d = Sha256::digest(id.as_bytes());
    le_u64(&d[0..8])
}

fn le_u16(b: &[u8]) -> u16 {
    let mut a = [0u8; 2];
    a.copy_from_slice(b);
    u16::from_le_bytes(a)
}

fn le_u32(b: &[u8]) -> u32 {
    let mut a = [0u8; 4];
    a.copy_from_slice(b);
    u32::from_le_bytes(a)
}

fn le_u64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(b);
    u64::from_le_bytes(a)
}

// ---- extent names ----------------------------------------------------------------------------

/// File name parts of an extent named after `name_secs` (Unix seconds, UTC): the day directory
/// (`YYYY-MM-DD`) and the file stem (`HHMMSS`).
#[must_use]
pub fn extent_name(name_secs: i64) -> (String, String) {
    let days = name_secs.div_euclid(86_400);
    let secs = name_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{:02}{:02}{:02}", secs / 3600, (secs / 60) % 60, secs % 60),
    )
}

/// Parses a day directory name (`YYYY-MM-DD`) to days since the epoch.
#[must_use]
pub fn parse_day(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = parse_digits(&b[0..4])?;
    let m = parse_digits(&b[5..7])?;
    let d = parse_digits(&b[8..10])?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m as u32, d as u32);
    // Reject dates like 2026-02-31 that normalise to another day.
    (civil_from_days(days) == (y, m as u32, d as u32)).then_some(days)
}

/// Parses an extent file stem (`HHMMSS`) to seconds of the day.
#[must_use]
pub fn parse_hms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 6 {
        return None;
    }
    let h = parse_digits(&b[0..2])?;
    let m = parse_digits(&b[2..4])?;
    let sec = parse_digits(&b[4..6])?;
    (h < 24 && m < 60 && sec < 60).then_some(h * 3600 + m * 60 + sec)
}

fn parse_digits(b: &[u8]) -> Option<i64> {
    let mut v = 0i64;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + i64::from(c - b'0');
    }
    Some(v)
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar
/// (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Record {
        Record {
            sequence: 123_456_789,
            start_unix_ms: 1_764_000_000_123,
            start_pts: 8_589_934_000,
            duration_90k: 540_000,
            offset: 5_000_000_000,
            len: 6_000_000,
            flags: flags::KEYFRAME | flags::GAP_BEFORE,
        }
    }

    #[test]
    fn record_round_trip() {
        let r = sample();
        let b = r.encode();
        assert_eq!(b.len(), RECORD_LEN);
        assert_eq!(Record::decode(&b), Ok(r));
        assert_eq!(r.end_unix_ms(), r.start_unix_ms + 6000);
        assert_eq!(r.data_end(), 5_006_000_000);
        let none = Record {
            start_pts: NO_PTS,
            start_unix_ms: -5,
            ..r
        };
        let d = Record::decode(&none.encode()).expect("decodes");
        assert_eq!(d.pts(), None);
        assert_eq!(d.start_unix_ms, -5);
    }

    #[test]
    fn every_bit_flip_fails_the_crc() {
        let b = sample().encode();
        for bit in 0..RECORD_LEN * 8 {
            let mut c = b;
            c[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(Record::decode(&c), Err(FormatError::BadCrc), "bit {bit}");
        }
        assert_eq!(Record::decode(&b[..63]), Err(FormatError::Short));
        // An all-zero record (a zero-filled tail after a crash) is never valid.
        assert_eq!(Record::decode(&[0u8; RECORD_LEN]), Err(FormatError::BadCrc));
    }

    #[test]
    fn seal_record() {
        let s = Record::seal(
            100,
            600_000_000,
            99,
            1_000_600_000,
            flags::GAP_BEFORE | flags::KEYFRAME,
        );
        assert!(s.is_seal());
        assert_eq!(s.flags, flags::SEAL | flags::GAP_BEFORE);
        assert_eq!(Record::decode(&s.encode()), Ok(s));
    }

    #[test]
    fn header_round_trip_and_checks() {
        let mut h = Header::new(stream_hash("news"), 1_764_000_000_000);
        h.flags = HEADER_FLAG_IMPORTED;
        let b = h.encode();
        assert_eq!(Header::decode(&b), Ok(h));
        assert!(Header::decode(&b).expect("ok").imported());

        let mut bad = b;
        bad[0] = b'X';
        assert_eq!(Header::decode(&bad), Err(FormatError::BadMagic));
        let mut bad = b;
        bad[20] ^= 1;
        assert_eq!(Header::decode(&bad), Err(FormatError::BadCrc));
        let mut v2 = Header::new(1, 2);
        v2.version = 2;
        assert_eq!(
            Header::decode(&v2.encode()),
            Err(FormatError::UnsupportedVersion(2))
        );
        assert_eq!(Header::decode(&b[..31]), Err(FormatError::Short));
    }

    #[test]
    fn stream_hash_is_stable() {
        assert_eq!(stream_hash("a"), stream_hash("a"));
        assert_ne!(stream_hash("a"), stream_hash("b"));
    }

    #[test]
    fn extent_names() {
        // 2026-11-30 13:45:07 UTC
        let t = 1_796_046_307;
        assert_eq!(extent_name(t), ("2026-11-30".into(), "134507".into()));
        let day = parse_day("2026-11-30").expect("day");
        let hms = parse_hms("134507").expect("hms");
        assert_eq!(day * 86_400 + hms, t);
        assert_eq!(extent_name(0), ("1970-01-01".into(), "000000".into()));
        assert_eq!(
            parse_day("2024-02-29").map(civil_from_days),
            Some((2024, 2, 29))
        );
        assert_eq!(parse_day("2026-02-29"), None);
        assert_eq!(parse_day("2026-13-01"), None);
        assert_eq!(parse_day("2026-1-001"), None);
        assert_eq!(parse_hms("240000"), None);
        assert_eq!(parse_hms("12a000"), None);
        for d in [-1000i64, -1, 0, 1, 365, 20_000, 60_000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
    }
}
