//! Numeric ids for the Xtream API (AD-32): `<data_dir>/subscribers/xtream-ids.json` maps
//! stream ids and category names to numbers.
//!
//! A number is allocated on first use and never handed to anything else afterwards, also
//! when its stream is removed (a stream that comes back gets its number back). A rename moves
//! the number with the stream. `streams[].xtream_id` pins a number explicitly: the pinned
//! stream gets it, and a stream that held it before gets a fresh one.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::log::{FORMAT_VERSION, OpenError};

/// The file name below the store directory.
pub const IDS_FILE: &str = "xtream-ids.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdsFile {
    version: u32,
    /// The next stream number to allocate; above every number ever used.
    next_stream: u32,
    /// The next category number to allocate.
    next_category: u32,
    streams: BTreeMap<String, u32>,
    categories: BTreeMap<String, u32>,
}

impl Default for IdsFile {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            next_stream: 1,
            next_category: 1,
            streams: BTreeMap::new(),
            categories: BTreeMap::new(),
        }
    }
}

#[derive(Deserialize)]
struct IdsVersion {
    version: u32,
}

/// The persistent number maps. Not shared: the owner wraps it in a lock.
#[derive(Debug)]
pub struct XtreamIds {
    path: PathBuf,
    data: IdsFile,
    stream_by_number: HashMap<u32, String>,
    category_by_number: HashMap<u32, String>,
}

impl XtreamIds {
    /// Loads `path` (empty maps when it does not exist yet).
    pub fn open(path: &Path) -> Result<Self, OpenError> {
        let data = match fs::read(path) {
            Ok(bytes) => {
                let version: IdsVersion = serde_json::from_slice(&bytes)
                    .map_err(|e| OpenError::Corrupt(format!("{IDS_FILE}: {e}")))?;
                if version.version > FORMAT_VERSION {
                    return Err(OpenError::NewerVersion {
                        file: IDS_FILE,
                        found: version.version,
                    });
                }
                serde_json::from_slice(&bytes)
                    .map_err(|e| OpenError::Corrupt(format!("{IDS_FILE}: {e}")))?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => IdsFile::default(),
            Err(e) => return Err(e.into()),
        };
        let mut ids = Self {
            path: path.to_path_buf(),
            data,
            stream_by_number: HashMap::new(),
            category_by_number: HashMap::new(),
        };
        ids.reindex();
        Ok(ids)
    }

    fn reindex(&mut self) {
        let d = &mut self.data;
        d.next_stream = d
            .streams
            .values()
            .map(|n| n.saturating_add(1))
            .fold(d.next_stream.max(1), u32::max);
        d.next_category = d
            .categories
            .values()
            .map(|n| n.saturating_add(1))
            .fold(d.next_category.max(1), u32::max);
        self.stream_by_number = d.streams.iter().map(|(k, v)| (*v, k.clone())).collect();
        self.category_by_number = d.categories.iter().map(|(k, v)| (*v, k.clone())).collect();
    }

    /// The number of stream `id`, if it has one.
    #[must_use]
    pub fn stream_number(&self, id: &str) -> Option<u32> {
        self.data.streams.get(id).copied()
    }

    /// The stream that has `number`.
    #[must_use]
    pub fn stream_for(&self, number: u32) -> Option<&str> {
        self.stream_by_number.get(&number).map(String::as_str)
    }

    /// The number of category `name`, if it has one.
    #[must_use]
    pub fn category_number(&self, name: &str) -> Option<u32> {
        self.data.categories.get(name).copied()
    }

    /// The category that has `number`.
    #[must_use]
    pub fn category_for(&self, number: u32) -> Option<&str> {
        self.category_by_number.get(&number).map(String::as_str)
    }

    /// Gives every stream of `streams` (`(id, pinned number)`) and every category of
    /// `categories` a number: pins first, then the existing numbers, then new ones. Writes
    /// the file once when anything changed; returns whether it did.
    pub fn assign(
        &mut self,
        streams: &[(&str, Option<u32>)],
        categories: &[&str],
    ) -> io::Result<bool> {
        let before = self.data.clone();
        for &(id, pin) in streams {
            let Some(number) = pin.filter(|n| *n > 0) else {
                continue;
            };
            if self.data.streams.get(id) == Some(&number) {
                continue;
            }
            // Whoever held the pinned number loses it (and gets a fresh one below if listed).
            self.data.streams.retain(|_, n| *n != number);
            self.data.streams.insert(id.to_owned(), number);
            self.data.next_stream = self.data.next_stream.max(number.saturating_add(1));
        }
        for &(id, _) in streams {
            if !self.data.streams.contains_key(id) {
                let number = self.data.next_stream;
                self.data.next_stream = number.saturating_add(1);
                self.data.streams.insert(id.to_owned(), number);
            }
        }
        for &name in categories {
            if !self.data.categories.contains_key(name) {
                let number = self.data.next_category;
                self.data.next_category = number.saturating_add(1);
                self.data.categories.insert(name.to_owned(), number);
            }
        }
        if self.data == before {
            return Ok(false);
        }
        if let Err(e) = self.save() {
            self.data = before;
            self.reindex();
            return Err(e);
        }
        self.reindex();
        Ok(true)
    }

    /// Moves the number of stream `old` to `new` (the rename API). Returns whether `old`
    /// had a number. A number `new` had before is retired.
    pub fn rename_stream(&mut self, old: &str, new: &str) -> io::Result<bool> {
        if old == new || !self.data.streams.contains_key(old) {
            return Ok(false);
        }
        let before = self.data.clone();
        if let Some(number) = self.data.streams.remove(old) {
            self.data.streams.insert(new.to_owned(), number);
        }
        if let Err(e) = self.save() {
            self.data = before;
            self.reindex();
            return Err(e);
        }
        self.reindex();
        Ok(true)
    }

    /// Writes the file atomically (temporary file, sync, rename), mode 0600.
    fn save(&self) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            super::log::create_dir(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let result = (|| {
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&tmp)?;
            let mut text = serde_json::to_vec_pretty(&self.data)?;
            text.push(b'\n');
            file.write_all(&text)?;
            file.sync_all()?;
            fs::rename(&tmp, &self.path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscribers::tests::temp_dir;

    fn open(dir: &Path) -> XtreamIds {
        XtreamIds::open(&dir.join(IDS_FILE)).unwrap()
    }

    #[test]
    fn numbers_are_allocated_once_and_persist() {
        let dir = temp_dir("ids-alloc");
        let mut ids = open(&dir);
        assert!(
            ids.assign(&[("a", None), ("b", None)], &["News", "Sport"])
                .unwrap()
        );
        assert_eq!(ids.stream_number("a"), Some(1));
        assert_eq!(ids.stream_number("b"), Some(2));
        assert_eq!(ids.category_number("Sport"), Some(2));
        assert!(!ids.assign(&[("b", None), ("a", None)], &["News"]).unwrap());
        // A removed stream keeps its number; new streams never get it.
        assert!(ids.assign(&[("c", None)], &[]).unwrap());
        assert_eq!(ids.stream_number("c"), Some(3));
        let ids = open(&dir);
        assert_eq!(ids.stream_number("a"), Some(1));
        assert_eq!(ids.stream_for(3), Some("c"));
        assert_eq!(ids.category_for(1), Some("News"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.join(IDS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn pins_win_and_the_displaced_stream_gets_a_fresh_number() {
        let dir = temp_dir("ids-pin");
        let mut ids = open(&dir);
        ids.assign(&[("a", None), ("b", None)], &[]).unwrap();
        ids.assign(&[("a", None), ("b", Some(1))], &[]).unwrap();
        assert_eq!(ids.stream_number("b"), Some(1));
        assert_eq!(ids.stream_number("a"), Some(3));
        assert_eq!(ids.stream_for(2), None, "b's old number is retired");
        ids.assign(&[("z", Some(100))], &[]).unwrap();
        ids.assign(&[("y", None)], &[]).unwrap();
        assert_eq!(ids.stream_number("y"), Some(101));
    }

    #[test]
    fn renames_move_the_number() {
        let dir = temp_dir("ids-rename");
        let mut ids = open(&dir);
        ids.assign(&[("a", None)], &[]).unwrap();
        assert!(ids.rename_stream("a", "b").unwrap());
        assert!(!ids.rename_stream("a", "c").unwrap());
        assert_eq!(ids.stream_number("b"), Some(1));
        assert_eq!(ids.stream_number("a"), None);
        assert_eq!(open(&dir).stream_for(1), Some("b"));
    }

    #[test]
    fn a_newer_file_is_refused() {
        let dir = temp_dir("ids-newer");
        fs::write(
            dir.join(IDS_FILE),
            r#"{"version":9,"next_stream":1,"next_category":1,"streams":{},"categories":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            XtreamIds::open(&dir.join(IDS_FILE)),
            Err(OpenError::NewerVersion { found: 9, .. })
        ));
    }
}
