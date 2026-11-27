//! File watcher for the [`ConfigStore`]: reloads after the config file was quiet for a while.
//!
//! The watcher observes the parent directory, not the file: many editors save by writing a
//! temporary file and renaming it over the original, which replaces the inode a file watch
//! would be attached to. Every event that names the config file (by file name, so symlinked
//! or canonicalised directory paths do not matter) restarts the debounce timer; when no event
//! arrived for the debounce time, [`ConfigStore::reload`] runs on the watcher's own thread.
//! The reload itself decides whether anything changed (same hash: nothing happens).

use std::ffi::OsString;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::store::ConfigStore;

/// Default quiet time before a reload.
pub const DEBOUNCE: Duration = Duration::from_millis(500);

/// A running config file watcher; dropping it stops watching.
#[derive(Debug)]
pub struct ConfigWatcher {
    // Dropping the watcher drops its event callback and with it the channel sender, which
    // ends the debounce thread.
    _watcher: RecommendedWatcher,
}

/// Why the watcher could not be started.
#[derive(Debug)]
pub struct WatchError(notify::Error);

impl std::fmt::Display for WatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot watch the config file: {}", self.0)
    }
}

impl std::error::Error for WatchError {}

impl ConfigStore {
    /// Starts watching the config file with the default debounce of 500 ms.
    pub fn watch(&self) -> Result<ConfigWatcher, WatchError> {
        self.watch_with(DEBOUNCE)
    }

    /// Starts watching the config file; reloads after `debounce` without events.
    pub fn watch_with(&self, debounce: Duration) -> Result<ConfigWatcher, WatchError> {
        let path = self.path();
        let name: OsString = path.file_name().map(OsString::from).unwrap_or_default();
        let dir = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => Path::new(".").to_path_buf(),
        };
        let (tx, rx) = mpsc::channel::<()>();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<Event>| match res {
                Ok(event) => {
                    let ours = event.need_rescan()
                        || event
                            .paths
                            .iter()
                            .any(|p| p.file_name() == Some(name.as_os_str()));
                    if ours {
                        let _ = tx.send(());
                    }
                }
                Err(e) => tracing::warn!("config watcher: {e}"),
            })
            .map_err(WatchError)?;
        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(WatchError)?;

        let store = self.clone();
        std::thread::Builder::new()
            .name("gammity-config-watch".to_owned())
            .spawn(move || debounce_loop(&rx, debounce, &store))
            .map_err(|e| WatchError(notify::Error::io(e)))?;
        tracing::info!(dir = %dir.display(), "watching config file");
        Ok(ConfigWatcher { _watcher: watcher })
    }
}

fn debounce_loop(rx: &mpsc::Receiver<()>, debounce: Duration, store: &ConfigStore) {
    // Wait for the first event of a burst, then until the burst is over.
    while rx.recv().is_ok() {
        loop {
            match rx.recv_timeout(debounce) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        store.reload();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ConfigEvent;
    use std::path::PathBuf;

    const ONE: &str = r#"{ "version": 1 }"#;
    const TWO: &str = r#"{ "version": 1, "streams": [
        { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }] }
    ] }"#;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gammity-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// Waits for the next event, polling (no tokio runtime in this test).
    fn next_event(
        rx: &mut tokio::sync::broadcast::Receiver<ConfigEvent>,
        timeout: Duration,
    ) -> Option<ConfigEvent> {
        let end = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < end {
            if let Ok(ev) = rx.try_recv() {
                return Some(ev);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    #[test]
    fn rename_over_the_file_triggers_one_debounced_reload() {
        let dir = temp_dir();
        let file = dir.join("gammity.json");
        std::fs::write(&file, ONE).expect("write");
        let store = ConfigStore::open(&file).expect("open");
        let mut rx = store.subscribe();
        let _watcher = store.watch_with(Duration::from_millis(200)).expect("watch");
        // Give the backend a moment to start (FSEvents on macOS is asynchronous).
        std::thread::sleep(Duration::from_millis(300));

        // Save like an editor: write a temp file, then rename it over the original; touch an
        // unrelated file in the same directory too.
        let tmp = dir.join(".gammity.json.swp");
        std::fs::write(&tmp, TWO).expect("write tmp");
        std::fs::write(dir.join("other.txt"), "x").expect("write other");
        std::fs::rename(&tmp, &file).expect("rename");

        let ev = next_event(&mut rx, Duration::from_secs(10)).expect("reload event");
        assert!(matches!(ev, ConfigEvent::Changed { .. }), "{ev:?}");
        assert_eq!(store.config().streams.len(), 1);
        // One burst, one reload.
        assert!(next_event(&mut rx, Duration::from_millis(600)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
