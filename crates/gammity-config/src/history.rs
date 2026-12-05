//! Config versions (AD-42): a full copy of the config file for every accepted change.
//!
//! ```text
//! <data_dir>/config-history/
//!   index.jsonl                      one line per version (the metadata)
//!   1764500000000-0123456789abcdef.json   the exact bytes of the config file of that version
//! ```
//!
//! The [`crate::ConfigStore`] saves a version after every successful swap (API mutation, file
//! reload, restore) and when it starts. The file name is `<unix_ms>-<revision16>.json`, so the
//! files alone are enough to rebuild the index: a missing or damaged `index.jsonl` is repaired
//! the next time the history is read ([`ConfigHistory::list`]); what the index knew about a
//! version that still has its file is kept.
//!
//! - A version whose revision is the newest one in the history is not saved again (the same
//!   file seen twice), but an older revision is: restoring version A after B is a new version.
//! - `settings.config_history.keep` (default 50, `0` = off) prunes the oldest versions.
//! - Versions hold secrets exactly as the config file does: files are `0600`, the directory
//!   `0700`. Nothing here redacts; the API does that for what it shows.
//! - Writing a version never fails the change that caused it: the store logs the error.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::diff::ConfigDiff;
use crate::model::Config;
use crate::store::Revision;

/// The directory below the data directory that holds the versions.
pub const SUBDIR: &str = "config-history";
/// The metadata file inside it.
const INDEX: &str = "index.jsonl";
/// Length of the revision in a file name (the short revision).
const REV_LEN: usize = 16;

/// Distinguishes temporary files of one process.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// `settings.data_dir`, resolved: relative to the directory of the config file; `data` next to
/// the config file by default.
#[must_use]
pub fn data_dir(config: &Config, config_path: &Path) -> PathBuf {
    let base = config_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    match config.settings.data_dir.as_deref() {
        Some(dir) if Path::new(dir).is_absolute() => PathBuf::from(dir),
        Some(dir) => base.join(dir),
        None => base.join("data"),
    }
}

/// What caused a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionSource {
    /// The config that gammity started with.
    Start,
    /// A change made through the API.
    #[default]
    Api,
    /// An edit of the config file (watcher, `SIGHUP`, `POST /config/reload`).
    File,
    /// An earlier version was restored.
    Restore,
    /// The shared config of the cluster was applied (AD-55, task 15.3).
    Cluster,
    /// A provisioning proposal was applied (`provisioning.sources`).
    Provision,
    /// An imported config (another restreamer's) was saved: `PUT /config?origin=import`.
    Import,
    /// Found as a file without index line (the index was rebuilt).
    Unknown,
}

impl VersionSource {
    /// The name used by the API and the index.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Api => "api",
            Self::File => "file",
            Self::Restore => "restore",
            Self::Cluster => "cluster",
            Self::Provision => "provision",
            Self::Import => "import",
            Self::Unknown => "unknown",
        }
    }
}

/// How much a version changed compared with the one before it, counted from the config diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VersionSummary {
    /// Streams that were added, removed or changed.
    pub streams: u32,
    /// Multiplexes that were added, removed or changed.
    pub multiplexes: u32,
    /// DVB adapters that were added, removed or changed.
    pub adapters: u32,
    /// Global sections that changed (settings, http, auth, ...).
    pub sections: u32,
}

impl VersionSummary {
    /// The counts of `diff`.
    #[must_use]
    pub fn of(diff: &ConfigDiff) -> Self {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            streams: count(diff.changed_streams().count()),
            multiplexes: count(diff.changed_multiplexes().count()),
            adapters: count(diff.adapters.len()),
            sections: count(diff.sections.len()),
        }
    }

    /// Whether nothing changed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One saved version: a line of `index.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// When it was saved, in milliseconds since the Unix epoch.
    pub time: u64,
    /// The short revision (16 hex characters) of the saved bytes.
    pub revision: String,
    /// What caused it.
    pub source: VersionSource,
    /// Who: the user or token name, `loopback`, `file` or `system`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// What changed compared with the version before; absent for the first version and for
    /// versions found without an index line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<VersionSummary>,
    /// The revision of the shared cluster config (`<term>.<seq>`) the version carries, when
    /// it came from the cluster (AD-55) or changed shared config on the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<String>,
}

impl Version {
    /// The name of the file of this version.
    #[must_use]
    pub fn file_name(&self) -> String {
        format!("{}-{}.json", self.time, self.revision)
    }
}

/// What the store says about a version it saves.
#[derive(Debug, Clone)]
pub struct NewVersion {
    /// What caused it.
    pub source: VersionSource,
    /// Who.
    pub actor: Option<String>,
    /// What changed.
    pub summary: Option<VersionSummary>,
    /// The revision of the shared cluster config, when the change carried one.
    pub shared: Option<String>,
}

/// The versions in one directory. Cheap to build; every call reads the directory (a few dozen
/// small files), so there is no state to keep in step.
#[derive(Debug, Clone)]
pub struct ConfigHistory {
    dir: PathBuf,
}

impl ConfigHistory {
    /// The history in `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The history of the config at `config_path`, below its `settings.data_dir`.
    #[must_use]
    pub fn for_config(config: &Config, config_path: &Path) -> Self {
        Self::new(data_dir(config, config_path).join(SUBDIR))
    }

    /// The directory of the versions.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The versions, newest first. A missing directory is an empty history; a missing or
    /// damaged index is rebuilt from the files first.
    pub fn list(&self) -> io::Result<Vec<Version>> {
        let mut versions = self.load()?;
        versions.reverse();
        Ok(versions)
    }

    /// The newest version with this revision (the short form or longer, any case).
    pub fn find(&self, revision: &str) -> io::Result<Option<Version>> {
        let Some(short) = revision.get(..REV_LEN) else {
            return Ok(None);
        };
        Ok(self
            .list()?
            .into_iter()
            .find(|v| v.revision.eq_ignore_ascii_case(short)))
    }

    /// The bytes of a version.
    pub fn read(&self, version: &Version) -> io::Result<Vec<u8>> {
        fs::read(self.dir.join(version.file_name()))
    }

    /// Saves `bytes` (the content of the config file with this `revision`) as a new version
    /// and keeps at most `keep` versions (`0` saves nothing). Returns the new version, or
    /// `None` when `keep` is `0` or the newest version already has this revision.
    pub fn save(
        &self,
        bytes: &[u8],
        revision: &Revision,
        new: NewVersion,
        keep: u32,
    ) -> io::Result<Option<Version>> {
        if keep == 0 {
            return Ok(None);
        }
        let mut versions = self.load()?;
        let short = revision.short();
        if versions.last().is_some_and(|v| v.revision == short) {
            return Ok(None);
        }
        create_private_dir(&self.dir)?;
        // Strictly later than the newest version, so the order of the list is the order of
        // saving even when two versions land in the same millisecond (or the clock stepped
        // back).
        let mut time = now_ms();
        if let Some(last) = versions.last() {
            time = time.max(last.time + 1);
        }
        let mut version = Version {
            time,
            revision: short.to_owned(),
            source: new.source,
            actor: new.actor,
            summary: new.summary,
            shared: new.shared,
        };
        while self.dir.join(version.file_name()).exists() {
            version.time += 1;
        }
        write_private(&self.dir.join(version.file_name()), bytes)?;
        versions.push(version.clone());
        let keep = usize::try_from(keep).unwrap_or(usize::MAX);
        if versions.len() > keep {
            let excess = versions.len() - keep;
            for old in versions.drain(..excess) {
                let _ = fs::remove_file(self.dir.join(old.file_name()));
            }
            self.write_index(&versions)?;
        } else {
            self.append_index(&version)?;
        }
        Ok(Some(version))
    }

    /// The versions, oldest first, reconciled with the files: what the index knows about a
    /// version whose file exists is kept, files without a line are added (source `unknown`),
    /// lines without a file are dropped. When the index was wrong it is written again.
    fn load(&self) -> io::Result<Vec<Version>> {
        let files = match self.files() {
            Ok(files) => files,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let (mut known, mut intact) = self.read_index();
        let mut versions = Vec::with_capacity(files.len());
        for (time, revision) in &files {
            let found = known
                .iter()
                .position(|v| v.time == *time && v.revision == *revision);
            match found {
                Some(i) => versions.push(known.swap_remove(i)),
                None => {
                    intact = false;
                    versions.push(Version {
                        time: *time,
                        revision: revision.clone(),
                        source: VersionSource::Unknown,
                        actor: None,
                        summary: None,
                        shared: None,
                    });
                }
            }
        }
        // Lines left over name files that are gone.
        if !known.is_empty() {
            intact = false;
        }
        versions.sort_by(|a, b| {
            a.time
                .cmp(&b.time)
                .then_with(|| a.revision.cmp(&b.revision))
        });
        if !intact && !versions.is_empty() {
            // Best effort: a read-only directory still gets an answer.
            if let Err(e) = self.write_index(&versions) {
                tracing::warn!(dir = %self.dir.display(), "cannot rebuild the config history index: {e}");
            }
        }
        Ok(versions)
    }

    /// The version files in the directory as `(time, revision)`, oldest first.
    fn files(&self) -> io::Result<Vec<(u64, String)>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(parsed) = name.to_str().and_then(parse_name) {
                out.push(parsed);
            }
        }
        out.sort();
        Ok(out)
    }

    /// The lines of the index that parse, and whether every non-blank line did.
    fn read_index(&self) -> (Vec<Version>, bool) {
        let Ok(text) = fs::read_to_string(self.dir.join(INDEX)) else {
            return (Vec::new(), false);
        };
        let mut out = Vec::new();
        let mut intact = true;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str::<Version>(line) {
                Ok(v) if v.revision.len() == REV_LEN => out.push(v),
                _ => intact = false,
            }
        }
        (out, intact)
    }

    fn append_index(&self, version: &Version) -> io::Result<()> {
        let mut line = serde_json::to_string(version).map_err(io::Error::other)?;
        line.push('\n');
        let mut file = open_append(&self.dir.join(INDEX))?;
        file.write_all(line.as_bytes())?;
        file.sync_all()
    }

    fn write_index(&self, versions: &[Version]) -> io::Result<()> {
        let mut text = String::new();
        for v in versions {
            text.push_str(&serde_json::to_string(v).map_err(io::Error::other)?);
            text.push('\n');
        }
        write_private(&self.dir.join(INDEX), text.as_bytes())
    }
}

/// `<unix_ms>-<revision16>.json` as `(unix_ms, revision16)`.
fn parse_name(name: &str) -> Option<(u64, String)> {
    let stem = name.strip_suffix(".json")?;
    let (time, revision) = stem.split_once('-')?;
    if revision.len() != REV_LEN || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((time.parse().ok()?, revision.to_ascii_lowercase()))
}

fn now_ms() -> u64 {
    u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or(0)
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
fn open_append(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).create(true).open(path)
}

#[cfg(unix)]
fn create_new_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_new_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Writes `bytes` to `path` (mode 0600) through a temporary file and a rename, so a reader or
/// a crash never sees half a file.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".{name}.tmp-{}-{n}", std::process::id()));
    let result = (|| {
        let mut file = create_new_private(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "gammity-history-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }

        fn history(&self) -> ConfigHistory {
            ConfigHistory::new(self.0.join(SUBDIR))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn new(source: VersionSource) -> NewVersion {
        NewVersion {
            source,
            actor: Some("tester".to_owned()),
            summary: Some(VersionSummary {
                streams: 1,
                ..VersionSummary::default()
            }),
            shared: None,
        }
    }

    fn save(h: &ConfigHistory, text: &str, keep: u32) -> Option<Version> {
        h.save(
            text.as_bytes(),
            &Revision::of(text.as_bytes()),
            new(VersionSource::Api),
            keep,
        )
        .expect("save")
    }

    #[test]
    fn names_round_trip() {
        assert_eq!(
            parse_name("1764500000000-0123456789abcdef.json"),
            Some((1_764_500_000_000, "0123456789abcdef".to_owned()))
        );
        assert_eq!(parse_name("index.jsonl"), None);
        assert_eq!(parse_name("1-xyz.json"), None);
        assert_eq!(parse_name("1-0123456789abcdeg.json"), None);
    }

    #[test]
    fn a_missing_directory_is_an_empty_history() {
        let dir = TempDir::new("empty");
        assert!(dir.history().list().expect("list").is_empty());
    }

    #[test]
    fn saves_a_version_with_its_bytes_and_an_index_line() {
        let dir = TempDir::new("save");
        let h = dir.history();
        let v = save(&h, r#"{ "version": 1 }"#, 50).expect("saved");
        assert_eq!(v.revision, Revision::of(br#"{ "version": 1 }"#).short());
        assert_eq!(h.read(&v).expect("read"), br#"{ "version": 1 }"#);
        let listed = h.list().expect("list");
        assert_eq!(listed, vec![v.clone()]);
        let index = fs::read_to_string(h.dir().join(INDEX)).expect("index");
        assert_eq!(index.lines().count(), 1);
        assert!(index.contains("\"source\":\"api\""), "{index}");
        assert!(index.contains("\"actor\":\"tester\""), "{index}");
        assert_eq!(h.find(&v.revision).expect("find"), Some(v));
    }

    #[cfg(unix)]
    #[test]
    fn versions_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("perm");
        let h = dir.history();
        let v = save(&h, "{}", 50).expect("saved");
        let mode = |p: PathBuf| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(h.dir().to_path_buf()), 0o700);
        assert_eq!(mode(h.dir().join(v.file_name())), 0o600);
        assert_eq!(mode(h.dir().join(INDEX)), 0o600);
    }

    #[test]
    fn the_newest_revision_is_not_saved_twice_but_an_older_one_is() {
        let dir = TempDir::new("dedupe");
        let h = dir.history();
        assert!(save(&h, "A", 50).is_some());
        assert!(save(&h, "A", 50).is_none(), "same as the newest");
        assert!(save(&h, "B", 50).is_some());
        assert!(save(&h, "A", 50).is_some(), "an older revision again");
        let list = h.list().expect("list");
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].revision, list[2].revision);
        assert!(list[0].time > list[1].time && list[1].time > list[2].time);
        // The newest one with that revision is found.
        assert_eq!(
            h.find(&list[0].revision).expect("find"),
            Some(list[0].clone())
        );
    }

    #[test]
    fn keep_prunes_the_oldest_and_zero_saves_nothing() {
        let dir = TempDir::new("prune");
        let h = dir.history();
        for text in ["1", "2", "3", "4"] {
            save(&h, text, 3);
        }
        let list = h.list().expect("list");
        assert_eq!(list.len(), 3);
        let newest = Revision::of(b"4");
        assert_eq!(list[0].revision, newest.short());
        // The pruned file and its index line are gone.
        let files = fs::read_dir(h.dir())
            .expect("dir")
            .filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".json"))
            })
            .count();
        assert_eq!(files, 3);
        let index = fs::read_to_string(h.dir().join(INDEX)).expect("index");
        assert_eq!(index.lines().count(), 3);
        assert!(!index.contains(Revision::of(b"1").short()));

        assert!(save(&h, "5", 0).is_none());
        assert_eq!(h.list().expect("list").len(), 3);
        // A smaller keep prunes on the next save.
        save(&h, "6", 2);
        assert_eq!(h.list().expect("list").len(), 2);
    }

    #[test]
    fn a_missing_index_is_rebuilt_from_the_files() {
        let dir = TempDir::new("rebuild");
        let h = dir.history();
        save(&h, "A", 50);
        save(&h, "B", 50);
        fs::remove_file(h.dir().join(INDEX)).expect("remove index");
        let list = h.list().expect("list");
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|v| v.source == VersionSource::Unknown));
        assert_eq!(list[0].revision, Revision::of(b"B").short());
        // And it was written again.
        let index = fs::read_to_string(h.dir().join(INDEX)).expect("index");
        assert_eq!(index.lines().count(), 2);
    }

    #[test]
    fn a_damaged_index_keeps_what_it_can() {
        let dir = TempDir::new("damaged");
        let h = dir.history();
        save(&h, "A", 50);
        save(&h, "B", 50);
        let index = h.dir().join(INDEX);
        let good = fs::read_to_string(&index).expect("index");
        let first = good.lines().next().expect("first line");
        fs::write(&index, format!("{first}\n{{ not json\n\u{0}garbage")).expect("damage");
        let list = h.list().expect("list");
        assert_eq!(list.len(), 2);
        // The intact line kept its metadata; the other version was rediscovered.
        assert_eq!(list[1].source, VersionSource::Api);
        assert_eq!(list[1].actor.as_deref(), Some("tester"));
        assert_eq!(list[0].source, VersionSource::Unknown);
        assert_eq!(
            fs::read_to_string(&index).expect("index").lines().count(),
            2
        );
    }

    #[test]
    fn an_index_line_without_a_file_is_dropped() {
        let dir = TempDir::new("orphan");
        let h = dir.history();
        let a = save(&h, "A", 50).expect("a");
        save(&h, "B", 50);
        fs::remove_file(h.dir().join(a.file_name())).expect("remove");
        let list = h.list().expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].revision, Revision::of(b"B").short());
    }

    #[test]
    fn find_only_matches_whole_revisions() {
        let dir = TempDir::new("find");
        let h = dir.history();
        save(&h, "A", 50);
        assert_eq!(h.find("0123").expect("find"), None);
        assert_eq!(h.find("0000000000000000").expect("find"), None);
        assert_eq!(h.find("../../etc/passwd-of-length-16").expect("find"), None);
    }
}
