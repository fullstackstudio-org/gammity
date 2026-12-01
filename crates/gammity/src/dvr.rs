//! The DVR of the process (AD-16, AD-18): the [`DvrManager`] that writes every archive, built
//! from `settings.dvr` while the streams already run, and the recorder outputs of the streams.
//!
//! [`DvrService::apply`] looks at the config on every change:
//!
//! - the manager is built once, as soon as a stream records or an archive directory exists
//!   (archives of deleted streams stay on disk and the janitor has to trim them). Building it
//!   recovers every archive, so it runs off the async runtime; the streams do not wait for it
//!   and their recorders pick it up when it is ready (`DvrHandle`);
//! - `settings.dvr` is read when the manager is built; a later change needs a restart
//!   (`restart_required`);
//! - the retention of every archive follows `streams[].dvr` live, also for archives whose
//!   recorder is off.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use gammity_config::Config;
use gammity_config::model::{DvrOnFull, Stream, StreamDvr};
use gammity_dvr::{
    DvrConfig, DvrHandle, DvrManager, OnFull, RecorderConfig, RetentionConfig, StatvfsFreeSpace,
};

/// The output id of the recorder of a stream (reserved, see `docs/dvr.md`).
pub const DVR_OUTPUT_ID: &str = gammity_dvr::OUTPUT_ID;

/// Most threads the default of `settings.dvr.io_threads` picks.
const MAX_DEFAULT_IO_THREADS: usize = 8;

/// Where the archives live: `settings.dvr.dir` (relative to the config file), else `dvr` in the
/// data directory.
#[must_use]
pub fn dvr_root(config: &Config, config_path: &Path) -> PathBuf {
    match &config.settings.dvr.dir {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            if dir.is_absolute() {
                dir
            } else {
                config_path
                    .parent()
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
                    .join(dir)
            }
        }
        None => gammity_api::data_dir(config, config_path).join("dvr"),
    }
}

/// The default number of writer threads: half the cores, at least 2, at most 8.
#[must_use]
pub fn default_io_threads(cores: usize) -> usize {
    (cores / 2).clamp(2, MAX_DEFAULT_IO_THREADS)
}

/// The manager settings of `config`.
#[must_use]
pub fn manager_config(config: &Config, config_path: &Path) -> DvrConfig {
    let s = &config.settings.dvr;
    let mut cfg = DvrConfig::new(dvr_root(config, config_path));
    cfg.io_threads = s.io_threads.map_or_else(
        || default_io_threads(std::thread::available_parallelism().map_or(2, usize::from)),
        |n| usize::try_from(n).unwrap_or(2),
    );
    cfg.global.min_free_bytes = u64::from(s.min_free_gb) << 30;
    cfg.global.max_size_bytes = s.max_size_gb.map(|gb| u64::from(gb) << 30);
    cfg.global.on_full = match s.on_full {
        DvrOnFull::DeleteOldest => OnFull::DeleteOldest,
        DvrOnFull::Pause => OnFull::Pause,
    };
    if let Some(secs) = extent_seconds_override() {
        cfg.writer.roll.max_duration_ms = secs * 1000;
    }
    cfg
}

/// Test knob: `GAMMITY_DVR_EXTENT_S` shortens the extents (10 minutes by default) so the
/// multi-process tests see extents roll and seal within seconds. Only read together with
/// `GAMMITY_TEST=1`, so a stray variable cannot change a production archive.
fn extent_seconds_override() -> Option<i64> {
    if std::env::var("GAMMITY_TEST").ok().as_deref() != Some("1") {
        return None;
    }
    let v: i64 = std::env::var("GAMMITY_DVR_EXTENT_S").ok()?.parse().ok()?;
    (1..=600).contains(&v).then(|| {
        tracing::warn!(
            seconds = v,
            "GAMMITY_DVR_EXTENT_S is set: DVR extents roll early (test knob)"
        );
        v
    })
}

/// The archive of a stream. Stream ids are 1 to 64 characters of `a-z`, `0-9`, `_` and `-`,
/// which the archive engine accepts as they are (a test in `gammity-config` keeps it so).
///
/// Every part of a stream that is transcoded inline (AD-75) records into the archive of its
/// parent: `npo1~source` (with `transcode.record: "source"`) writes the archive `npo1`, like
/// the primary rendition does, so switching transcoding on or off continues one archive.
#[must_use]
pub fn archive_name(stream_id: &str) -> &str {
    gammity_config::inline::owner_id(stream_id)
}

/// The retention of a stream's archive.
#[must_use]
pub fn retention_of(dvr: &StreamDvr) -> RetentionConfig {
    RetentionConfig {
        retention_ms: dvr.retention_h.map(|h| i64::from(h) * 3_600_000),
        max_size_bytes: dvr.max_size_gb.map(|gb| u64::from(gb) << 30),
    }
}

/// The recorder settings of a stream.
#[must_use]
pub fn recorder_config(stream: &Stream, dvr: &StreamDvr) -> RecorderConfig {
    RecorderConfig {
        archive: archive_name(&stream.id).to_owned(),
        segment_s: dvr.segment_s,
        retention: retention_of(dvr),
    }
}

/// Owns the manager of the process; see the module docs.
#[derive(Debug)]
pub struct DvrService {
    handle: DvrHandle,
    config_path: Option<PathBuf>,
    started: bool,
    /// The retention of every configured archive, read by the task that builds the manager.
    retention: Arc<Mutex<BTreeMap<String, RetentionConfig>>>,
    building: Option<tokio::task::JoinHandle<()>>,
}

impl DvrService {
    /// A service with nothing running.
    #[must_use]
    pub fn new() -> Self {
        Self {
            handle: DvrHandle::new(),
            config_path: None,
            started: false,
            retention: Arc::new(Mutex::new(BTreeMap::new())),
            building: None,
        }
    }

    /// The handle the recorders and the API reach the manager through.
    #[must_use]
    pub fn handle(&self) -> &DvrHandle {
        &self.handle
    }

    /// The config file the relative paths of `settings` are resolved against.
    pub fn set_config_path(&mut self, path: &Path) {
        self.config_path = Some(path.to_path_buf());
    }

    fn config_path(&self) -> PathBuf {
        self.config_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("gammity.json"))
    }

    /// Follows `config`: builds the manager when it is first needed and hands every archive
    /// its retention.
    pub fn apply(&mut self, config: &Config) {
        let table: BTreeMap<String, RetentionConfig> = config
            .streams
            .iter()
            .filter_map(|s| {
                s.dvr
                    .as_ref()
                    .map(|d| (archive_name(&s.id).to_owned(), retention_of(d)))
            })
            .collect();
        *self
            .retention
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = table.clone();
        if let Some(manager) = self.handle.get() {
            for (name, retention) in &table {
                // An archive that was never opened has nothing to trim.
                let _ = manager.set_retention(name, *retention);
            }
        }
        if self.started {
            return;
        }
        let cfg = manager_config(config, &self.config_path());
        let records = config
            .streams
            .iter()
            .any(|s| s.enabled && s.dvr.as_ref().is_some_and(|d| d.enabled));
        if !records && !cfg.root.is_dir() {
            return;
        }
        self.started = true;
        let handle = self.handle.clone();
        let retention = Arc::clone(&self.retention);
        self.building = Some(tokio::task::spawn_blocking(move || {
            build(cfg, &handle, &retention);
        }));
    }

    /// Seals every archive and stops the writer threads (shutdown, after the streams).
    pub async fn shutdown(&mut self) {
        if let Some(building) = self.building.take() {
            let _ = building.await;
        }
        if let Some(manager) = self.handle.get() {
            // Sealing hashes the open extents: not on the runtime.
            let _ = tokio::task::spawn_blocking(move || manager.shutdown()).await;
        }
        self.handle.set(None);
        self.started = false;
    }
}

impl Default for DvrService {
    fn default() -> Self {
        Self::new()
    }
}

/// Builds the manager and recovers every archive (blocking).
fn build(
    cfg: DvrConfig,
    handle: &DvrHandle,
    retention: &Arc<Mutex<BTreeMap<String, RetentionConfig>>>,
) {
    let root = cfg.root.clone();
    let started = std::time::Instant::now();
    let manager = match DvrManager::new(cfg) {
        Ok(m) => m,
        Err(e) => {
            tracing::error!(dir = %root.display(), "the DVR archive directory cannot be used: {e}");
            handle.fail(format!("{}: {e}", root.display()));
            return;
        }
    };
    match manager.scan() {
        Ok(names) => tracing::info!(
            dir = %root.display(),
            archives = names.len(),
            took_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "DVR archives recovered"
        ),
        Err(e) => {
            // One archive that cannot be read must not stop the others from recording.
            tracing::error!(dir = %root.display(), "scanning the DVR archives failed: {e}");
        }
    }
    let table = retention
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    for (name, r) in table {
        let _ = manager.set_retention(&name, r);
    }
    handle.set(Some(Arc::new(manager)));
}

/// Free space of the archive disk, for the API.
#[must_use]
pub fn free_bytes(manager: &DvrManager) -> Option<u64> {
    use gammity_dvr::FreeSpace as _;
    StatvfsFreeSpace.free_bytes(manager.root()).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(json: &str) -> Config {
        gammity_config::load_str(json).unwrap().config
    }

    #[test]
    fn every_part_of_an_inline_stream_records_into_the_archive_of_its_parent() {
        assert_eq!(archive_name("npo1"), "npo1");
        assert_eq!(archive_name("npo1~source"), "npo1");
        assert_eq!(archive_name("npo1~sd"), "npo1");
        for record in ["output", "source"] {
            let c = gammity_config::load_str(&format!(
                r#"{{ "version": 1, "streams": [{{ "id": "tv",
                    "inputs": [{{ "type": "file", "id": "f", "path": "/a.ts" }}],
                    "dvr": {{ "retention_h": 2 }},
                    "transcode": {{ "record": "{record}", "renditions": [
                      {{ "id": "hd", "video": {{ "codec": "h264", "height": 720, "bitrate_kbps": 2000 }} }}
                    ] }} }}] }}"#
            ))
            .unwrap()
            .config;
            let lowered = gammity_config::Effective::of_file(std::sync::Arc::new(c)).config;
            let recorders: Vec<String> = lowered
                .streams
                .iter()
                .filter_map(|s| s.dvr.as_ref().map(|d| recorder_config(s, d).archive))
                .collect();
            assert_eq!(recorders, ["tv"], "record {record}");
        }
    }

    #[test]
    fn the_default_directory_is_dvr_in_the_data_directory() {
        let c = config(r#"{ "version": 1 }"#);
        assert_eq!(
            dvr_root(&c, Path::new("/etc/gammity/gammity.json")),
            PathBuf::from("/etc/gammity/data/dvr")
        );
        let c = config(r#"{ "version": 1, "settings": { "data_dir": "/var/lib/g" } }"#);
        assert_eq!(
            dvr_root(&c, Path::new("/etc/g.json")),
            PathBuf::from("/var/lib/g/dvr")
        );
        let c = config(r#"{ "version": 1, "settings": { "dvr": { "dir": "/srv/dvr" } } }"#);
        assert_eq!(
            dvr_root(&c, Path::new("/etc/g.json")),
            PathBuf::from("/srv/dvr")
        );
        let c = config(r#"{ "version": 1, "settings": { "dvr": { "dir": "archive" } } }"#);
        assert_eq!(
            dvr_root(&c, Path::new("/etc/g/g.json")),
            PathBuf::from("/etc/g/archive")
        );
    }

    #[test]
    fn the_writer_threads_default_to_half_the_cores_between_2_and_8() {
        assert_eq!(default_io_threads(1), 2);
        assert_eq!(default_io_threads(4), 2);
        assert_eq!(default_io_threads(8), 4);
        assert_eq!(default_io_threads(16), 8);
        assert_eq!(default_io_threads(128), 8);
    }

    #[test]
    fn settings_map_onto_the_manager() {
        let c = config(
            r#"{ "version": 1, "settings": { "dvr": { "dir": "/srv/dvr", "io_threads": 3,
                 "min_free_gb": 10, "max_size_gb": 500, "on_full": "pause" } } }"#,
        );
        let m = manager_config(&c, Path::new("/etc/g.json"));
        assert_eq!(m.root, PathBuf::from("/srv/dvr"));
        assert_eq!(m.io_threads, 3);
        assert_eq!(m.global.min_free_bytes, 10 << 30);
        assert_eq!(m.global.max_size_bytes, Some(500 << 30));
        assert_eq!(m.global.on_full, OnFull::Pause);
        let m = manager_config(&config(r#"{ "version": 1 }"#), Path::new("/etc/g.json"));
        assert_eq!(m.global.min_free_bytes, 5 << 30);
        assert_eq!(m.global.max_size_bytes, None);
        assert_eq!(m.global.on_full, OnFull::DeleteOldest);
        assert!((2..=8).contains(&m.io_threads));
    }

    #[test]
    fn retention_hours_and_gigabytes_become_milliseconds_and_bytes() {
        let dvr = StreamDvr {
            retention_h: Some(168),
            max_size_gb: Some(200),
            ..StreamDvr::default()
        };
        let r = retention_of(&dvr);
        assert_eq!(r.retention_ms, Some(168 * 3_600_000));
        assert_eq!(r.max_size_bytes, Some(200 << 30));
        assert_eq!(
            retention_of(&StreamDvr::default()),
            RetentionConfig::default()
        );
    }
}
