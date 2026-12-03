//! Saved DVB scan results: every scan that ends with services is kept as
//! `<data_dir>/scans/<adapter>-<UTC time>.json`, so an operator can look back at it later (the
//! manager itself keeps only the last scan of an adapter, in memory, for an hour).
//!
//! A file holds `{ "version": 1, "meta": SavedScanMeta, "scan": AdapterScan }`, written
//! atomically (temporary file, `fsync`, rename) and readable by the owner only. At most
//! [`KEEP`] files are kept; saving one more removes the oldest. Listing reads the files and
//! skips the `scan` part, so it stays cheap; a file that does not parse is ignored (and left
//! alone: it may be a newer version).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gammity_config::model::{Adapter, AdapterType};
use serde::{Deserialize, Serialize, de::IgnoredAny};

use crate::dto::{AdapterScan, SavedScan, SavedScanMeta};
use crate::pairing::store::write_private;

/// The directory below `data_dir` that holds the files.
pub const SUBDIR: &str = "scans";
/// Most saved scans kept per server; the oldest go first.
pub const KEEP: usize = 50;
/// Longest id a request may name.
const MAX_ID: usize = 160;
/// The version of the file format.
const VERSION: u32 = 1;

/// The directory of the saved scans for `data_dir`.
#[must_use]
pub fn dir_of(data_dir: &Path) -> PathBuf {
    data_dir.join(SUBDIR)
}

/// Whether `id` can be the stem of one of our files (and cannot leave the directory).
#[must_use]
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A description of the device an adapter reads from.
#[must_use]
pub fn device_of(adapter: &Adapter) -> String {
    match adapter.kind {
        AdapterType::Linux => format!(
            "/dev/dvb/adapter{}/frontend{}",
            adapter.adapter, adapter.frontend
        ),
        AdapterType::Satip => adapter.satip.as_ref().map_or_else(
            || "satip".to_owned(),
            |s| format!("satip {}:{}", s.host, s.port),
        ),
        AdapterType::Ci => "ci".to_owned(),
    }
}

/// Whether a scan is worth keeping: it is over and found at least one service.
#[must_use]
pub fn worth_saving(scan: &AdapterScan) -> bool {
    scan.state != crate::dto::ScanStateName::Running
        && scan.transponders.iter().any(|t| !t.services.is_empty())
}

/// The metadata of `scan` (without the id; see [`SavedScanStore::save`]).
#[must_use]
pub fn meta_of(
    id: String,
    scan: &AdapterScan,
    adapter_name: Option<String>,
    device: String,
) -> SavedScanMeta {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut min: Option<f64> = None;
    let mut max: Option<f64> = None;
    for t in &scan.transponders {
        let f = t.tune.frequency_mhz();
        min = Some(min.map_or(f, |m| m.min(f)));
        max = Some(max.map_or(f, |m| m.max(f)));
    }
    let delivery_system = scan
        .transponders
        .iter()
        .find(|t| !t.services.is_empty())
        .or_else(|| scan.transponders.first())
        .map_or_else(String::new, |t| t.tune.system().to_owned());
    SavedScanMeta {
        id,
        adapter: scan.adapter.clone(),
        adapter_name,
        device,
        delivery_system,
        mode: scan.mode,
        state: scan.state,
        frequency_min_mhz: min,
        frequency_max_mhz: max,
        started_ms: scan.started_ms,
        finished_ms: scan.finished_ms.unwrap_or(scan.started_ms),
        transponders: count(scan.transponders.len()),
        transponders_with_services: count(
            scan.transponders
                .iter()
                .filter(|t| !t.services.is_empty())
                .count(),
        ),
        services: count(scan.transponders.iter().map(|t| t.services.len()).sum()),
    }
}

/// What a file is written from.
#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    meta: &'a SavedScanMeta,
    scan: &'a AdapterScan,
}

/// What listing reads from a file: the metadata only.
#[derive(Deserialize)]
struct FileMeta {
    meta: SavedScanMeta,
    #[allow(dead_code, reason = "parsed only to be skipped")]
    #[serde(default)]
    scan: IgnoredAny,
}

/// The saved scans of one data directory. Every method blocks: call them from
/// `spawn_blocking`.
#[derive(Debug, Clone)]
pub struct SavedScanStore {
    dir: PathBuf,
    keep: usize,
}

impl SavedScanStore {
    /// The store below `data_dir`, keeping [`KEEP`] scans.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self::with_keep(data_dir, KEEP)
    }

    /// Like [`Self::new`] with another limit (at least 1).
    #[must_use]
    pub fn with_keep(data_dir: &Path, keep: usize) -> Self {
        Self {
            dir: dir_of(data_dir),
            keep: keep.max(1),
        }
    }

    fn path_of(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Saves `scan` and drops the oldest scans beyond the limit; returns what was saved.
    ///
    /// # Errors
    ///
    /// The file could not be written.
    pub fn save(
        &self,
        scan: &AdapterScan,
        adapter_name: Option<String>,
        device: String,
    ) -> io::Result<SavedScanMeta> {
        let finished = scan.finished_ms.unwrap_or(scan.started_ms);
        let stamp = i64::try_from(finished)
            .ok()
            .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
            .map_or_else(
                || "unknown".to_owned(),
                |t| t.strftime("%Y%m%dT%H%M%SZ").to_string(),
            );
        let base = format!("{}-{stamp}", scan.adapter);
        let mut id = base.clone();
        let mut n = 1_u32;
        while self.path_of(&id).exists() {
            n += 1;
            id = format!("{base}-{n}");
        }
        let meta = meta_of(id, scan, adapter_name, device);
        let body = serde_json::to_vec(&FileOut {
            version: VERSION,
            meta: &meta,
            scan,
        })
        .map_err(io::Error::other)?;
        write_private(&self.path_of(&meta.id), &body)?;
        self.prune();
        Ok(meta)
    }

    /// The metadata of every saved scan, newest first; `adapter` limits it to one adapter.
    #[must_use]
    pub fn list(&self, adapter: Option<&str>) -> Vec<SavedScanMeta> {
        let mut out: Vec<SavedScanMeta> = self
            .files()
            .into_iter()
            .filter_map(|(id, path)| {
                let bytes = fs::read(path).ok()?;
                let mut file: FileMeta = serde_json::from_slice(&bytes).ok()?;
                // The name is the id: a renamed file answers to its new name.
                file.meta.id = id;
                Some(file.meta)
            })
            .filter(|m| adapter.is_none_or(|a| m.adapter == a))
            .collect();
        out.sort_by(|a, b| {
            b.finished_ms
                .cmp(&a.finished_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        out
    }

    /// One saved scan; `None` when there is none (or the id is not one of ours).
    #[must_use]
    pub fn get(&self, id: &str) -> Option<SavedScan> {
        if !valid_id(id) {
            return None;
        }
        let bytes = fs::read(self.path_of(id)).ok()?;
        let mut saved: SavedScan = serde_json::from_slice(&bytes).ok()?;
        saved.meta.id = id.to_owned();
        Some(saved)
    }

    /// Removes one saved scan; false when there is none.
    ///
    /// # Errors
    ///
    /// The file exists but could not be removed.
    pub fn delete(&self, id: &str) -> io::Result<bool> {
        if !valid_id(id) {
            return Ok(false);
        }
        match fs::remove_file(self.path_of(id)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `(id, path)` of the files, in no order.
    fn files(&self) -> Vec<(String, PathBuf)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".json")?;
                valid_id(id).then(|| (id.to_owned(), e.path()))
            })
            .collect()
    }

    /// Removes the oldest scans beyond the limit.
    fn prune(&self) {
        let all = self.list(None);
        for old in all.iter().skip(self.keep) {
            if let Err(e) = fs::remove_file(self.path_of(&old.id)) {
                tracing::warn!(scan = %old.id, "cannot remove an old saved scan: {e}");
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::dto::{
        ScanModeName, ScanOrigin, ScanServiceInfo, ScanStateName, ScanTransponderInfo,
    };
    use gammity_config::model::Tune;

    fn tune(mhz: f64) -> Tune {
        serde_json::from_value(serde_json::json!({
            "system": "dvbs2", "frequency_mhz": mhz, "polarization": "h", "symbol_rate": 27500
        }))
        .unwrap()
    }

    fn service(pnr: u16) -> ScanServiceInfo {
        ScanServiceInfo {
            pnr,
            pmt_pid: 100 + pnr,
            name: Some(format!("Service {pnr}")),
            provider: None,
            service_type: Some(1),
            scrambled: false,
            ca_system_ids: Vec::new(),
            lcn: None,
            video: 1,
            audio: 1,
        }
    }

    fn transponder(mhz: f64, services: u16) -> ScanTransponderInfo {
        ScanTransponderInfo {
            tune: tune(mhz),
            summary: format!("{mhz}"),
            origin: ScanOrigin::List,
            configured: false,
            locked: true,
            complete: true,
            error: None,
            signal: None,
            transport_stream_id: Some(1),
            original_network_id: Some(1),
            network_id: None,
            network_name: None,
            services: (1..=services).map(service).collect(),
        }
    }

    fn scan(adapter: &str, finished_ms: u64, services: u16) -> AdapterScan {
        AdapterScan {
            scan_id: 1,
            adapter: adapter.to_owned(),
            mode: ScanModeName::List,
            state: ScanStateName::Completed,
            started_ms: finished_ms - 5_000,
            finished_ms: Some(finished_ms),
            current: 2,
            total: 2,
            transponder: None,
            services_found: u32::from(services) * 2,
            transponders: vec![
                transponder(11_778.0, services),
                transponder(12_188.0, services),
            ],
            announced: Vec::new(),
            error: None,
        }
    }

    #[test]
    fn save_list_get_delete() {
        let dir = tempdir();
        let store = SavedScanStore::new(&dir);
        assert!(store.list(None).is_empty());

        let a = store
            .save(
                &scan("tuner1", 1_800_000_000_000, 3),
                Some("Tuner 1".into()),
                "/dev/dvb/adapter0/frontend0".into(),
            )
            .unwrap();
        let b = store
            .save(&scan("tuner2", 1_800_000_100_000, 1), None, "ci".into())
            .unwrap();
        assert_eq!(a.services, 6);
        assert_eq!(a.transponders, 2);
        assert_eq!(a.transponders_with_services, 2);
        assert_eq!(a.delivery_system, "dvbs2");
        assert_eq!(a.frequency_min_mhz, Some(11_778.0));
        assert_eq!(a.frequency_max_mhz, Some(12_188.0));
        assert!(a.id.starts_with("tuner1-2027"), "{}", a.id);
        assert!(a.id.ends_with('Z'));

        // Newest first, and the adapter filter.
        let all = store.list(None);
        assert_eq!(
            all.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            [b.id.as_str(), a.id.as_str()]
        );
        assert_eq!(store.list(Some("tuner1")).len(), 1);
        assert!(store.list(Some("nope")).is_empty());

        // The whole result comes back.
        let got = store.get(&a.id).unwrap();
        assert_eq!(got.meta, a);
        assert_eq!(got.scan.transponders.len(), 2);
        assert_eq!(got.scan.transponders[0].services.len(), 3);

        // The file is private to the owner.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("scans").join(format!("{}.json", a.id)))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        assert!(store.delete(&a.id).unwrap());
        assert!(!store.delete(&a.id).unwrap());
        assert!(store.get(&a.id).is_none());
        assert_eq!(store.list(None).len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn same_second_gets_a_suffix() {
        let dir = tempdir();
        let store = SavedScanStore::new(&dir);
        let one = store
            .save(&scan("t", 1_800_000_000_000, 1), None, "ci".into())
            .unwrap();
        let two = store
            .save(&scan("t", 1_800_000_000_000, 1), None, "ci".into())
            .unwrap();
        assert_ne!(one.id, two.id);
        assert!(two.id.ends_with("-2"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_only_the_newest() {
        let dir = tempdir();
        let store = SavedScanStore::with_keep(&dir, 3);
        for i in 0..5_u64 {
            store
                .save(
                    &scan("t", 1_800_000_000_000 + i * 60_000, 1),
                    None,
                    "ci".into(),
                )
                .unwrap();
        }
        let list = store.list(None);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].finished_ms, 1_800_000_000_000 + 4 * 60_000);
        assert_eq!(list[2].finished_ms, 1_800_000_000_000 + 2 * 60_000);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ids_cannot_leave_the_directory() {
        let dir = tempdir();
        let store = SavedScanStore::new(&dir);
        for bad in ["", "../x", "a/b", ".hidden", "a\\b"] {
            assert!(!valid_id(bad), "{bad}");
            assert!(store.get(bad).is_none());
            assert!(!store.delete(bad).unwrap());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_files_are_skipped_and_scans_without_services_are_not_worth_saving() {
        let dir = tempdir();
        let store = SavedScanStore::new(&dir);
        fs::create_dir_all(dir.join("scans")).unwrap();
        fs::write(dir.join("scans").join("junk.json"), b"{not json").unwrap();
        fs::write(dir.join("scans").join("x.json.tmp"), b"{}").unwrap();
        assert!(store.list(None).is_empty());

        let mut empty = scan("t", 1_800_000_000_000, 0);
        assert!(!worth_saving(&empty));
        empty.transponders[0].services.push(service(1));
        assert!(worth_saving(&empty));
        empty.state = ScanStateName::Running;
        assert!(!worth_saving(&empty));
        fs::remove_dir_all(dir).unwrap();
    }

    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gammity-saved-scans-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
