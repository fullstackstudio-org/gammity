//! `<data_dir>/align/plans.json`: what a node remembers of the plans it received, so a
//! restart or a change of controller loses nothing the decider needs.
//!
//! Every node writes it (not only the controller): a plan carries the group target and the
//! lag table of the whole set, absent members included, so a node that becomes controller later
//! can bring the offsets of members that are away back ([`super::decider::Restored`]). The file
//! is read at the start, written at most once a minute and on shutdown, atomically and `0600`.
//! A table that has not been refreshed for a day is not used.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::decider::{Restored, RestoredMember};
use super::exchange::WirePlan;

/// The file name under `<data_dir>/align/`.
pub const FILE: &str = "plans.json";
/// The file is written at most this often (a final write on shutdown ignores it).
pub const WRITE_EVERY: Duration = Duration::from_secs(60);
/// A key not refreshed for this long is not restored.
pub const MAX_AGE_MS: u64 = 24 * 3600 * 1000;
/// The format of the file.
const VERSION: u32 = 1;

/// One member of a saved table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMember {
    /// The node.
    pub node: String,
    /// How much later than the earliest member it received the content, microseconds.
    pub lag_us: i64,
    /// Its smallest buffer, microseconds.
    pub floor_us: i64,
    /// Its largest buffer, microseconds.
    pub max_us: i64,
}

/// The last plan of one align key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedKey {
    /// Its generation.
    pub generation: u64,
    /// The group target behind the earliest member, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_us: Option<i64>,
    /// When a plan for the key last came in (Unix milliseconds).
    pub seen_ms: u64,
    /// The members of the set.
    #[serde(default)]
    pub members: Vec<SavedMember>,
}

/// The content of the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The format.
    pub version: u32,
    /// Per align key.
    #[serde(default)]
    pub keys: BTreeMap<String, SavedKey>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            version: VERSION,
            keys: BTreeMap::new(),
        }
    }
}

impl Saved {
    /// The saved form of a plan received at `seen_ms`; `None` for a plan without a table.
    #[must_use]
    pub fn of_plan(plan: &WirePlan, seen_ms: u64) -> Option<SavedKey> {
        if plan.members.is_empty() && plan.target_us.is_none() {
            return None;
        }
        Some(SavedKey {
            generation: plan.generation,
            target_us: plan.target_us,
            seen_ms,
            members: plan
                .members
                .iter()
                .filter_map(|m| {
                    Some(SavedMember {
                        node: m.node.clone(),
                        lag_us: m.lag_us?,
                        floor_us: m.floor_us?,
                        max_us: m.max_us?,
                    })
                })
                .collect(),
        })
    }

    /// What the decider is given for `key` at `now_ms`; `None` when there is nothing or it is
    /// too old.
    #[must_use]
    pub fn restored(&self, key: &str, now_ms: u64) -> Option<Restored> {
        let k = self.keys.get(key)?;
        if now_ms.saturating_sub(k.seen_ms) > MAX_AGE_MS {
            return None;
        }
        Some(Restored {
            generation: k.generation,
            target_us: k.target_us,
            members: k
                .members
                .iter()
                .map(|m| RestoredMember {
                    node: m.node.clone(),
                    lag_us: m.lag_us,
                    floor_us: m.floor_us,
                    max_us: m.max_us,
                })
                .collect(),
        })
    }
}

#[derive(Debug, Default)]
struct State {
    /// What was written last.
    written: Option<Saved>,
    last_write: Option<Instant>,
}

/// The file of one node.
#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    state: Mutex<State>,
}

impl Store {
    /// The store under `data_dir`.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("align").join(FILE),
            state: Mutex::new(State::default()),
        }
    }

    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file; a missing, unreadable or foreign one gives an empty table (the decider
    /// then starts from what the members report).
    #[must_use]
    pub fn load(&self) -> Saved {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Saved::default(),
            Err(e) => {
                tracing::warn!(path = %self.path.display(), "cannot read the alignment plans: {e}");
                return Saved::default();
            }
        };
        match serde_json::from_slice::<Saved>(&bytes) {
            Ok(s) if s.version == VERSION => {
                self.state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .written = Some(s.clone());
                s
            }
            Ok(s) => {
                tracing::warn!(
                    path = %self.path.display(),
                    version = s.version,
                    "the alignment plans file has another format version; ignored"
                );
                Saved::default()
            }
            Err(e) => {
                tracing::warn!(path = %self.path.display(), "the alignment plans file is not valid: {e}");
                Saved::default()
            }
        }
    }

    /// Writes `saved` when it differs from what was written and, unless `force`, at least
    /// [`WRITE_EVERY`] after the last write. Blocking (a small file). Returns whether it wrote.
    pub fn save(&self, saved: &Saved, now: Instant, force: bool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.written.as_ref() == Some(saved) {
            return false;
        }
        if !force
            && state
                .last_write
                .is_some_and(|t| now.saturating_duration_since(t) < WRITE_EVERY)
        {
            return false;
        }
        let bytes = match serde_json::to_vec_pretty(saved) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("cannot encode the alignment plans: {e}");
                return false;
            }
        };
        match crate::pairing::store::write_private(&self.path, &bytes) {
            Ok(()) => {
                state.written = Some(saved.clone());
                state.last_write = Some(now);
                true
            }
            Err(e) => {
                // Try again at the next write window, not every second.
                state.last_write = Some(now);
                tracing::warn!(path = %self.path.display(), "cannot write the alignment plans: {e}");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::align::exchange::WireMember;

    fn plan(generation: u64, target: i64) -> WirePlan {
        WirePlan {
            key: "news".to_owned(),
            generation,
            anchor: None,
            next: None,
            pts_shift: 0,
            state: "aligned".to_owned(),
            reason: None,
            reason_ms: None,
            target_us: Some(target),
            members: vec![
                WireMember {
                    node: "n0".to_owned(),
                    state: "aligned".to_owned(),
                    reason: None,
                    lag_us: Some(0),
                    delay_us: Some(11_000_000),
                    error_us: None,
                    floor_us: Some(2_000_000),
                    max_us: Some(30_000_000),
                    present: true,
                    clock_bound_us: None,
                },
                WireMember {
                    node: "n2".to_owned(),
                    state: "aligned".to_owned(),
                    reason: None,
                    lag_us: Some(9_000_000),
                    delay_us: Some(2_000_000),
                    error_us: None,
                    floor_us: None,
                    max_us: None,
                    present: false,
                    clock_bound_us: None,
                },
            ],
        }
    }

    fn dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("gammity-align-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_plan_is_saved_with_the_members_whose_window_is_known() {
        let key = Saved::of_plan(&plan(7, 11_000_000), 1_000).unwrap();
        assert_eq!(key.generation, 7);
        assert_eq!(key.target_us, Some(11_000_000));
        assert_eq!(key.members.len(), 1);
        assert_eq!(key.members[0].node, "n0");
        assert!(
            Saved::of_plan(
                &WirePlan {
                    members: Vec::new(),
                    target_us: None,
                    ..plan(1, 0)
                },
                1
            )
            .is_none()
        );
    }

    #[test]
    fn a_table_round_trips_and_goes_stale_after_a_day() {
        let d = dir("round");
        let store = Store::new(&d);
        assert_eq!(store.load(), Saved::default());
        let mut saved = Saved::default();
        saved.keys.insert(
            "news".to_owned(),
            Saved::of_plan(&plan(7, 11_000_000), 5_000).unwrap(),
        );
        assert!(store.save(&saved, Instant::now(), false));
        let loaded = Store::new(&d).load();
        assert_eq!(loaded, saved);
        let r = loaded.restored("news", 6_000).unwrap();
        assert_eq!(r.generation, 7);
        assert_eq!(r.members[0].max_us, 30_000_000);
        assert!(loaded.restored("news", 5_000 + MAX_AGE_MS + 1).is_none());
        assert!(loaded.restored("other", 6_000).is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test(start_paused = true)]
    async fn the_file_is_written_at_most_once_a_minute_and_on_demand() {
        let d = dir("rate");
        let store = Store::new(&d);
        let mut saved = Saved::default();
        saved
            .keys
            .insert("news".to_owned(), Saved::of_plan(&plan(1, 1), 1).unwrap());
        assert!(store.save(&saved, Instant::now(), false));
        // Unchanged: nothing to write.
        assert!(!store.save(&saved, Instant::now(), true));
        saved.keys.get_mut("news").unwrap().generation = 2;
        tokio::time::advance(Duration::from_secs(30)).await;
        assert!(
            !store.save(&saved, Instant::now(), false),
            "within a minute"
        );
        assert!(store.save(&saved, Instant::now(), true), "shutdown writes");
        saved.keys.get_mut("news").unwrap().generation = 3;
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(store.save(&saved, Instant::now(), false));
        assert_eq!(Store::new(&d).load().keys["news"].generation, 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_broken_file_gives_an_empty_table() {
        let d = dir("broken");
        std::fs::create_dir_all(d.join("align")).unwrap();
        std::fs::write(d.join("align").join(FILE), b"{ nope").unwrap();
        assert_eq!(Store::new(&d).load(), Saved::default());
        let _ = std::fs::remove_dir_all(&d);
    }
}
