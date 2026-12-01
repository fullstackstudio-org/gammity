//! Archive replication (AD-53): `dvr.sync.mode: "mirror"` (task 15L.9), a byte-identical,
//! crash-safe copy of an upstream's archive that this server serves catch-up from, and
//! `dvr.sync.mode: "repair"` (task 15L.10), a recorded archive whose holes are filled from an
//! upstream.
//!
//! - [`protocol`]: what a publisher offers (the extent list and ranged reads of committed
//!   bytes) and the [`ExtentSource`] trait a mirror copies through. No HTTP here: the API
//!   crate implements the trait over the signed link.
//! - [`mirror`]: [`MirrorWriter`], the disk side (placement of verified downloads, the live
//!   tail in the recorder's write order).
//! - [`worker`]: [`MirrorWorker`], the copy loop of one stream (provider choice, the plan of
//!   missing extents, resumable downloads, the live tail, status).
//! - [`repair`]: [`RepairWorker`] and [`Importer`], the gap repair of a recorded archive
//!   (holes, clipping, sequence numbers from the block the recorder skipped, imports placed
//!   like the mirror's downloads).
//! - [`throttle`]: the bandwidth cap and the transfer limit per upstream (shared by both).
//!
//! The pure planning functions ([`plan`], [`tail_start`]) decide what is missing by comparing
//! the local extent table with the upstream's list; they are what the tests drive.

pub mod mirror;
pub mod protocol;
pub mod repair;
pub mod throttle;
pub mod worker;

use std::fmt;

pub use mirror::{Expected, MirrorWriter, PartPaths, TailPosition};
pub use protocol::{ExtentFile, ExtentList, ExtentSource, RemoteExtent, SourceError};
pub use repair::{Importer, RepairOptions, RepairState, RepairStatus, RepairWorker};
pub use throttle::Throttle;
pub use worker::{MirrorOptions, MirrorWorker, ProviderSource, Providers};

use crate::index::ExtentInfo;
use mirror::conflicts;

/// What a mirror does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MirrorState {
    /// Not started yet (the archive is being loaded).
    #[default]
    Starting,
    /// Copying: missing extents are downloaded, or the tail is behind.
    Syncing,
    /// Complete within the local retention and following the upstream's open extent.
    Live,
    /// No upstream shares its raw archive with this server (share `dvr_mirror`). Nothing is
    /// copied, and catch-up is not relayed instead.
    NotShared,
    /// No upstream can be reached (or none offers the stream's archive).
    Unavailable,
    /// Writing the copy failed (the disk); retried.
    Error,
    /// The archive takes no writes now (paused by the operator, disk pressure, disabled):
    /// nothing is copied until it does again.
    Paused,
    /// Every upstream that offers the archive holds another recording of the stream (lower
    /// sequence numbers than the copy): nothing is copied from it.
    ProviderIncompatible,
}

impl MirrorState {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Syncing => "syncing",
            Self::Live => "live",
            Self::NotShared => "not_shared",
            Self::Unavailable => "unavailable",
            Self::Error => "error",
            Self::Paused => "paused",
            Self::ProviderIncompatible => "provider_incompatible",
        }
    }
}

impl fmt::Display for MirrorState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The status of one mirror.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MirrorStatus {
    /// What it does.
    pub state: MirrorState,
    /// The upstream it copies from now.
    pub provider: Option<String>,
    /// How far the copy is behind the upstream's newest data, in milliseconds.
    pub lag_ms: Option<i64>,
    /// Bytes still to copy (missing extents within the retention and the tail).
    pub bytes_behind: u64,
    /// Bytes copied since the mirror started.
    pub bytes_total: u64,
    /// The last problem, for people.
    pub last_error: Option<String>,
    /// Byte-identical copies whose checksum turned out to differ from the upstream's after
    /// they were sealed (kept, never rewritten; should stay 0).
    pub diverged: u64,
}

/// One download the plan asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// A sealed upstream extent this archive has nothing of: copied whole, same name.
    Whole {
        /// The upstream's entry.
        remote: RemoteExtent,
        /// Its name (Unix seconds).
        name: i64,
    },
    /// The records of a sealed upstream extent after what this archive has of it (or all of
    /// them, when its name is taken here), as a new local extent.
    Suffix {
        /// The upstream's entry.
        remote: RemoteExtent,
        /// Its name (Unix seconds).
        name: i64,
        /// Only records with a higher sequence.
        after_seq: Option<u64>,
        /// Only records starting at or after this time.
        after_ms: i64,
        /// The local extent holding the upstream extent's first records, when the suffix
        /// continues exactly it (the checksum is then checked over both).
        prefix: Option<i64>,
        /// Bytes of the upstream extent already here.
        have_bytes: u64,
    },
}

impl Job {
    /// The upstream entry.
    #[must_use]
    pub fn remote(&self) -> &RemoteExtent {
        match self {
            Self::Whole { remote, .. } | Self::Suffix { remote, .. } => remote,
        }
    }

    /// Bytes still to copy.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        match self {
            Self::Whole { remote, .. } => remote.data_len,
            Self::Suffix {
                remote, have_bytes, ..
            } => remote.data_len.saturating_sub(*have_bytes),
        }
    }
}

/// How local extents relate to an upstream extent covering `[start, end)` and the sequences
/// `first..=last`: the ones that conflict with it, and whether they all come from the same
/// archive (their sequences inside the upstream extent's).
fn related(
    local: &[ExtentInfo],
    start: i64,
    end: i64,
    first: u64,
    last: u64,
) -> (Vec<&ExtentInfo>, bool) {
    let hits: Vec<&ExtentInfo> = local
        .iter()
        .filter(|e| conflicts(e, start, end, first, last))
        .collect();
    let same = hits
        .iter()
        .all(|e| e.first_seq >= first && e.last_seq <= last);
    (hits, same)
}

/// The downloads that make the local archive (`local`) hold every sealed upstream extent of
/// `remote` that ends after `keep_from_ms`, oldest first. Extents at or after `tail_from`
/// (the extent the live tail copies) are left to the tail. An upstream extent whose time is
/// covered by local data of another archive (other sequences) is skipped: the copy never
/// overlaps what it has.
#[must_use]
pub fn plan(
    local: &[ExtentInfo],
    remote: &[RemoteExtent],
    keep_from_ms: Option<i64>,
    tail_from: Option<i64>,
) -> Vec<Job> {
    let mut jobs = Vec::new();
    for r in remote {
        let Some(name) = r.name_secs() else { continue };
        if !r.sealed
            || r.records == 0
            || tail_from.is_some_and(|t| name >= t)
            || keep_from_ms.is_some_and(|k| r.end_ms <= k)
        {
            continue;
        }
        let (hits, same) = related(local, r.start_ms, r.end_ms, r.first_seq, r.last_seq);
        if hits.is_empty() {
            if local.iter().any(|e| e.name_secs == name) {
                jobs.push(Job::Suffix {
                    remote: r.clone(),
                    name,
                    after_seq: None,
                    after_ms: i64::MIN,
                    prefix: None,
                    have_bytes: 0,
                });
            } else {
                jobs.push(Job::Whole {
                    remote: r.clone(),
                    name,
                });
            }
            continue;
        }
        if !same {
            continue;
        }
        let covered = hits.iter().map(|e| e.last_seq).max().unwrap_or(0);
        if covered >= r.last_seq {
            continue;
        }
        let prefix = match hits.as_slice() {
            [only] if only.name_secs == name && only.first_seq == r.first_seq => {
                Some(only.name_secs)
            }
            _ => None,
        };
        jobs.push(Job::Suffix {
            remote: r.clone(),
            name,
            after_seq: Some(covered),
            after_ms: hits.iter().map(|e| e.start_ms).max().unwrap_or(i64::MIN),
            prefix,
            have_bytes: hits.iter().map(|e| e.data_len).sum(),
        });
    }
    jobs
}

/// Where the live tail of the upstream's open extent `open` starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailStart {
    /// At its first record (nothing of it is here).
    First,
    /// At the first record with a higher sequence (when given) that starts at or after the
    /// time.
    After {
        /// Only records with a higher sequence.
        seq: Option<u64>,
        /// Only records starting at or after this time.
        ms: i64,
    },
}

/// Where the tail of `open` starts, given the local extents.
#[must_use]
pub fn tail_start(local: &[ExtentInfo], open: &RemoteExtent) -> TailStart {
    let (hits, _) = related(local, open.start_ms, i64::MAX, open.first_seq, u64::MAX);
    // The open extent grows: what it holds is known up to its listed last sequence.
    let same = hits
        .iter()
        .all(|e| (open.first_seq..=open.last_seq).contains(&e.first_seq));
    if hits.is_empty() {
        return TailStart::First;
    }
    if same {
        TailStart::After {
            seq: hits.iter().map(|e| e.last_seq).max(),
            ms: hits.iter().map(|e| e.start_ms).max().unwrap_or(i64::MIN),
        }
    } else {
        TailStart::After {
            seq: None,
            ms: hits.iter().map(|e| e.end_ms).max().unwrap_or(i64::MIN),
        }
    }
}

/// The start of the upstream extents worth copying under `retention`: the time retention
/// would delete before (with a minute of margin, so nothing is copied only to be deleted at
/// once) and, under a size limit, the newest extents that fit in 90 % of it.
#[must_use]
pub fn keep_from(
    remote: &[RemoteExtent],
    retention: &crate::RetentionConfig,
    now_ms: i64,
) -> Option<i64> {
    let by_time = retention
        .retention_ms
        .map(|r| now_ms.saturating_sub(r).saturating_add(60_000));
    let by_size = retention.max_size_bytes.and_then(|max| {
        let budget = max / 10 * 9;
        let mut total = 0u64;
        for r in remote.iter().rev() {
            total = total.saturating_add(r.data_len);
            if total > budget {
                return Some(r.end_ms);
            }
        }
        None
    });
    match (by_time, by_size) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod plan_tests;

#[cfg(test)]
#[path = "mirror_tests.rs"]
mod mirror_tests;
