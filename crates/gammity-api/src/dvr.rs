//! The DVR as the API shows it (task 10.2): states, rows, statuses and the totals, built from
//! the archive writer's statistics and the config.

use gammity_config::model::{DvrOnFull, Stream};
use gammity_dvr::{ArchiveState, ArchiveStats, DvrHandle, DvrManager};

use crate::dto::{
    DvrArchiveEntry, DvrBadge, DvrOverview, DvrRange, DvrState, DvrStatus, StreamDvrInfo,
};

/// The state to show for an archive. A recorder that is not attached is `starting` while the
/// stream is configured to record (the recorder is set up, or waits for its stream) and
/// `disabled` otherwise.
#[must_use]
pub fn state_of(stats: &ArchiveStats, recording_configured: bool) -> DvrState {
    if !stats.recorder_attached {
        return if recording_configured {
            DvrState::Starting
        } else {
            DvrState::Disabled
        };
    }
    match stats.state {
        ArchiveState::Recording => DvrState::Recording,
        ArchiveState::DiskFull => DvrState::DiskFull,
        ArchiveState::Error => DvrState::Error,
        ArchiveState::Paused => DvrState::Paused,
        ArchiveState::Disabled => DvrState::Disabled,
    }
}

/// Whether the config makes `stream` record.
#[must_use]
pub fn records(stream: &Stream) -> bool {
    stream.enabled && stream.dvr.as_ref().is_some_and(|d| d.enabled)
}

/// The badge of a stream in the table: none for a stream that never recorded.
#[must_use]
pub fn badge(handle: Option<&DvrHandle>, stream: &Stream) -> Option<DvrBadge> {
    let configured = records(stream);
    let manager = handle.and_then(DvrHandle::get);
    let stats = manager.as_ref().and_then(|m| m.stats(&stream.id));
    match stats {
        Some(s) => {
            let from_ms = s.first_ms.filter(|_| s.bytes > 0);
            if !configured && from_ms.is_none() {
                return None;
            }
            Some(DvrBadge {
                state: state_of(&s, configured),
                from_ms,
            })
        }
        None if configured => Some(DvrBadge {
            state: if handle.is_some_and(|h| h.error().is_some()) {
                DvrState::Error
            } else {
                DvrState::Starting
            },
            from_ms: None,
        }),
        None => None,
    }
}

/// The DVR block of the stream status.
#[must_use]
pub fn status(handle: Option<&DvrHandle>, stream: &Stream) -> Option<DvrStatus> {
    let b = badge(handle, stream)?;
    let stats = handle
        .and_then(DvrHandle::get)
        .and_then(|m| m.stats(&stream.id));
    Some(DvrStatus {
        state: b.state,
        from_ms: b.from_ms,
        to_ms: stats.as_ref().and_then(|s| s.last_ms),
        bytes: stats.as_ref().map_or(0, |s| s.bytes),
        dropped_segments: stats.as_ref().map_or(0, |s| s.dropped_segments),
    })
}

/// The answer of `GET /streams/{id}/dvr` for an archive that exists.
pub async fn stream_info(
    manager: &DvrManager,
    stream_id: &str,
    stream: Option<&Stream>,
) -> Option<StreamDvrInfo> {
    let stats = manager.stats(stream_id);
    let reader = manager.reader(stream_id);
    if stats.is_none() && stream.is_none() {
        return None;
    }
    let configured = stream.is_some_and(|s| s.dvr.is_some());
    let enabled = stream.is_some_and(records);
    let ranges = match reader {
        Some(r) => r.ranges_async().await.unwrap_or_default(),
        None => Vec::new(),
    };
    let dvr = stream.and_then(|s| s.dvr.as_ref());
    let seconds: f64 = ranges
        .iter()
        .map(|r| (r.end_ms - r.start_ms) as f64 / 1000.0)
        .sum();
    let state = stats.as_ref().map_or(
        if enabled {
            DvrState::Starting
        } else {
            DvrState::Disabled
        },
        |s| state_of(s, enabled),
    );
    Some(StreamDvrInfo {
        stream: stream_id.to_owned(),
        configured,
        enabled,
        state,
        last_error: stats
            .as_ref()
            .filter(|_| matches!(state, DvrState::Error | DvrState::DiskFull))
            .and_then(|s| s.last_error.clone()),
        from_ms: ranges.first().map(|r| r.start_ms),
        to_ms: ranges.last().map(|r| r.end_ms),
        ranges: ranges
            .iter()
            .map(|r| DvrRange {
                from_ms: r.start_ms,
                to_ms: r.end_ms,
            })
            .collect(),
        bytes: stats.as_ref().map_or(0, |s| s.bytes),
        seconds,
        extents: stats
            .as_ref()
            .map_or(0, |s| u32::try_from(s.extents).unwrap_or(u32::MAX)),
        dropped_segments: stats.as_ref().map_or(0, |s| s.dropped_segments),
        queue_depth: stats
            .as_ref()
            .map_or(0, |s| u32::try_from(s.queue_depth).unwrap_or(u32::MAX)),
        retention_h: dvr.and_then(|d| d.retention_h),
        max_size_gb: dvr.and_then(|d| d.max_size_gb),
        segment_s: dvr.map(|d| d.segment_s),
        sync: None,
        remote_ranges: Vec::new(),
    })
}

/// Adds the catch-up a stream relays from its link upstreams (`remote`) to `info`: the
/// `sync` block and the upstreams' ranges, merged into `ranges` (task 15L.8).
pub fn add_remote(
    info: &mut StreamDvrInfo,
    dvr: &gammity_config::model::StreamDvr,
    remote: &crate::link::dvr_proxy::RemoteArchive,
) {
    let Some(sync) = &dvr.sync else { return };
    info.sync = Some(crate::dto::DvrSyncInfo {
        mode: sync.mode.as_str().to_owned(),
        provider: remote.provider.clone(),
        state: None,
        lag_s: None,
        bytes_behind: None,
        error: None,
        diverged: None,
        holes: None,
        pending: None,
        unfillable: None,
        repaired: None,
        segments: None,
    });
    if !dvr.proxies() {
        return;
    }
    info.remote_ranges = remote
        .ranges
        .iter()
        .map(|(from_ms, to_ms)| DvrRange {
            from_ms: *from_ms,
            to_ms: *to_ms,
        })
        .collect();
    let all = info
        .ranges
        .iter()
        .map(|r| (r.from_ms, r.to_ms))
        .chain(remote.ranges.iter().copied())
        .collect();
    info.ranges = crate::link::dvr_proxy::merge(all)
        .into_iter()
        .map(|(from_ms, to_ms)| DvrRange { from_ms, to_ms })
        .collect();
    info.from_ms = info.ranges.first().map(|r| r.from_ms);
    info.to_ms = info.ranges.last().map(|r| r.to_ms);
    info.seconds = info
        .ranges
        .iter()
        .map(|r| (r.to_ms - r.from_ms) as f64 / 1000.0)
        .sum();
}

/// Adds the status of the mirror of a stream with `dvr.sync.mode: "mirror"` (task 15L.9) to
/// its `sync` block: state, the provider it copies from, lag and bytes behind.
pub fn add_mirror(info: &mut StreamDvrInfo, status: Option<&gammity_dvr::sync::MirrorStatus>) {
    let Some(sync) = info.sync.as_mut() else {
        return;
    };
    let Some(s) = status else {
        sync.state = Some("starting".to_owned());
        return;
    };
    sync.state = Some(s.state.as_str().to_owned());
    sync.provider = s.provider.clone().or(sync.provider.take());
    sync.lag_s = s.lag_ms.map(|ms| ms as f64 / 1000.0);
    sync.bytes_behind = Some(s.bytes_behind);
    sync.error = s.last_error.clone();
    sync.diverged = Some(s.diverged);
}

/// Adds the status of the gap repair of a stream with `dvr.sync.mode: "repair"` (task 15L.10)
/// to its `sync` block: state, the provider of the last import, holes found, pending and
/// repaired, segments imported.
pub fn add_repair(info: &mut StreamDvrInfo, status: Option<&gammity_dvr::sync::RepairStatus>) {
    let Some(sync) = info.sync.as_mut() else {
        return;
    };
    let Some(s) = status else {
        sync.state = Some("starting".to_owned());
        return;
    };
    sync.state = Some(s.state.as_str().to_owned());
    sync.provider = s.provider.clone().or(sync.provider.take());
    sync.error = s.last_error.clone();
    sync.holes = Some(s.holes);
    sync.pending = Some(s.pending);
    sync.unfillable = Some(s.unfillable);
    sync.repaired = Some(s.repaired);
    sync.segments = Some(s.segments);
}

/// The answer of `GET /dvr`.
#[must_use]
pub fn overview(
    handle: Option<&DvrHandle>,
    streams: &[Stream],
    on_full: DvrOnFull,
    min_free_gb: u32,
) -> DvrOverview {
    let manager = handle.and_then(DvrHandle::get);
    let mut archives: Vec<DvrArchiveEntry> = manager
        .as_ref()
        .map(|m| m.all_stats())
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let stream = streams.iter().find(|c| c.id == s.name);
            let configured = stream.is_some_and(|c| c.dvr.is_some());
            DvrArchiveEntry {
                state: state_of(&s, stream.is_some_and(records)),
                bytes: s.bytes,
                seconds: s.seconds,
                from_ms: s.first_ms.filter(|_| s.bytes > 0),
                to_ms: s.last_ms.filter(|_| s.bytes > 0),
                dropped_segments: s.dropped_segments,
                configured,
                stream: s.name,
            }
        })
        .collect();
    archives.sort_by(|a, b| a.stream.cmp(&b.stream));
    DvrOverview {
        running: manager.is_some(),
        error: handle.and_then(DvrHandle::error),
        disk_free_bytes: manager.as_ref().and_then(|m| m.disk_free_bytes()),
        min_free_bytes: manager
            .as_ref()
            .map_or(u64::from(min_free_gb) << 30, |m| m.global().min_free_bytes),
        total_bytes: archives.iter().map(|a| a.bytes).sum(),
        on_full: match on_full {
            DvrOnFull::DeleteOldest => "delete_oldest",
            DvrOnFull::Pause => "pause",
        }
        .to_owned(),
        archives,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn stats(state: ArchiveState, attached: bool) -> ArchiveStats {
        ArchiveStats {
            name: "a".into(),
            state,
            bytes: 10,
            seconds: 1.0,
            extents: 1,
            first_ms: Some(1),
            last_ms: Some(2),
            segments_written: 1,
            dropped_segments: 0,
            last_error: None,
            queue_depth: 0,
            recorder_attached: attached,
        }
    }

    #[test]
    fn a_recorder_that_is_not_attached_is_starting_or_disabled() {
        let s = stats(ArchiveState::Recording, false);
        assert_eq!(state_of(&s, true), DvrState::Starting);
        assert_eq!(state_of(&s, false), DvrState::Disabled);
    }

    #[test]
    fn an_attached_recorder_shows_the_state_of_the_archive() {
        for (from, to) in [
            (ArchiveState::Recording, DvrState::Recording),
            (ArchiveState::DiskFull, DvrState::DiskFull),
            (ArchiveState::Error, DvrState::Error),
            (ArchiveState::Paused, DvrState::Paused),
            (ArchiveState::Disabled, DvrState::Disabled),
        ] {
            assert_eq!(state_of(&stats(from, true), true), to);
        }
    }

    #[test]
    fn state_names_are_unique() {
        let mut names: Vec<_> = DvrState::ALL.iter().map(|s| s.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), DvrState::ALL.len());
    }
}
