//! Renamed streams on the link, the publisher's side: the old id stays an *alias* of the
//! renamed stream for a grace period, so the servers that pull it keep working until they
//! follow.
//!
//! The link stays read-only: nothing is pushed to a peer. A peer that asks for the old id
//! (`GET /link/v1/streams/{old}`, the TS, SRT) gets the renamed stream, and the descriptor it
//! receives names the new id (`stream.id`). That is the notice: a subscriber that sees a
//! descriptor of another id than the one it asked for rewrites its own references
//! ([`super::follow`]) and asks for the new id from then on, which is its confirmation.
//!
//! Per alias the publisher keeps the peers that depend on it (the peers and cluster nodes that
//! read the old id lately, or pull it now, and every peer that uses the alias later) and
//! whether each has followed. An alias ends when every known dependent followed (and at least
//! [`ALIAS_MIN`] passed, for peers that were offline), after [`ALIAS_GRACE`] at the latest, when
//! a stream takes the old id again, or when the renamed stream is gone. The aliases are kept
//! in `<data_dir>/link/renames.json`, so a restart keeps them.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gammity_config::model::Config;
use serde::{Deserialize, Serialize};

use crate::peer::auth::now_ms;

/// How long an alias lives at most.
pub const ALIAS_GRACE: Duration = Duration::from_secs(24 * 3600);
/// How long an alias lives at least, also when every known dependent followed: a peer that
/// was offline at the rename may still come back and ask for the old id.
pub const ALIAS_MIN: Duration = Duration::from_secs(10 * 60);
/// How long a read of a stream counts: a peer that read a stream in this time depends on it.
const SEEN_KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
/// Most aliases kept (the oldest go first).
const MAX_ALIASES: usize = 256;
/// Most dependents per alias.
const MAX_DEPENDENTS: usize = 1024;

/// What a dependent of an alias is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependentKind {
    /// A `link.peers` entry (another gammity outside the cluster).
    Peer,
    /// Another node of the cluster.
    Node,
}

/// One server that depends on an alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependent {
    /// Peer or node.
    pub kind: DependentKind,
    /// When it asked for the new id after the rename (it followed); absent while pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub followed_ms: Option<u64>,
    /// When it last read the old id through the alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias_used_ms: Option<u64>,
}

/// An old stream id that still reaches the renamed stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alias {
    /// The old id.
    pub from: String,
    /// The id of the stream now.
    pub to: String,
    /// When the stream was renamed (Unix milliseconds).
    pub at_ms: u64,
    /// When the alias ends at the latest (Unix milliseconds).
    pub until_ms: u64,
    /// The servers that depend on it, by peer id.
    #[serde(default)]
    pub dependents: BTreeMap<String, Dependent>,
}

impl Alias {
    /// Whether every known dependent followed (false without dependents).
    #[must_use]
    pub fn all_followed(&self) -> bool {
        !self.dependents.is_empty() && self.dependents.values().all(|d| d.followed_ms.is_some())
    }

    /// Whether the alias still answers at `now`.
    #[must_use]
    pub fn is_live(&self, now: u64) -> bool {
        if now >= self.until_ms {
            return false;
        }
        let min = u64::try_from(ALIAS_MIN.as_millis()).unwrap_or(u64::MAX);
        !(self.all_followed() && now >= self.at_ms.saturating_add(min))
    }
}

/// The file the aliases are kept in.
#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    aliases: Vec<Alias>,
}

/// Records the rename `old` -> `new` at `now` with the servers known to depend on `old`. An
/// alias that pointed at `old` follows to `new` (a chain of renames keeps every old id); an
/// alias of `new` (renamed back) ends.
pub fn record(
    aliases: &mut Vec<Alias>,
    old: &str,
    new: &str,
    now: u64,
    dependents: BTreeMap<String, Dependent>,
) {
    if old == new {
        return;
    }
    aliases.retain(|a| a.from != new && a.from != old);
    for a in aliases.iter_mut() {
        if a.to == old {
            a.to = new.to_owned();
        }
    }
    let grace = u64::try_from(ALIAS_GRACE.as_millis()).unwrap_or(u64::MAX);
    aliases.push(Alias {
        from: old.to_owned(),
        to: new.to_owned(),
        at_ms: now,
        until_ms: now.saturating_add(grace),
        dependents,
    });
    if aliases.len() > MAX_ALIASES {
        let excess = aliases.len() - MAX_ALIASES;
        aliases.drain(..excess);
    }
}

/// The stream `id` reaches through a live alias at `now`, when `id` itself is no stream
/// (`exists`).
#[must_use]
pub fn resolve<'a>(
    aliases: &'a [Alias],
    id: &str,
    now: u64,
    exists: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    if exists(id) {
        return None;
    }
    aliases
        .iter()
        .find(|a| a.from == id && a.is_live(now) && exists(&a.to))
        .map(|a| a.to.as_str())
}

/// Notes that `peer` read `requested` (which is the stream `resolved`) at `now`: a read through
/// an alias makes the peer a dependent of it, a read of the new id of an alias the peer
/// depends on is its confirmation. Returns whether an alias changed.
pub fn note(
    aliases: &mut [Alias],
    peer: &str,
    kind: DependentKind,
    requested: &str,
    resolved: &str,
    now: u64,
) -> bool {
    let mut changed = false;
    for a in aliases.iter_mut().filter(|a| a.to == resolved) {
        if requested == resolved {
            if let Some(d) = a.dependents.get_mut(peer)
                && d.followed_ms.is_none()
            {
                d.followed_ms = Some(now);
                changed = true;
            }
        } else if a.from == requested {
            if !a.dependents.contains_key(peer) && a.dependents.len() >= MAX_DEPENDENTS {
                continue;
            }
            let d = a.dependents.entry(peer.to_owned()).or_insert(Dependent {
                kind,
                followed_ms: None,
                alias_used_ms: None,
            });
            // A peer that asks for the old id again has not followed (after all).
            let was = (d.followed_ms, d.alias_used_ms.is_none());
            d.followed_ms = None;
            d.alias_used_ms = Some(now);
            // Only a change of the follow state is worth keeping on disk.
            changed |= was.0.is_some() || was.1;
        }
    }
    changed
}

/// Drops the aliases that ended at `now`: expired, the old id is a stream again, or the
/// renamed stream is gone. Returns whether any went.
pub fn prune(aliases: &mut Vec<Alias>, now: u64, exists: impl Fn(&str) -> bool) -> bool {
    let before = aliases.len();
    aliases.retain(|a| a.is_live(now) && !exists(&a.from) && exists(&a.to));
    aliases.len() != before
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The kind of the reader `peer` in `config`.
#[must_use]
pub fn kind_of(config: &Config, peer: &str) -> DependentKind {
    if config
        .cluster
        .as_ref()
        .is_some_and(|c| c.nodes.iter().any(|n| n.id == peer))
    {
        DependentKind::Node
    } else {
        DependentKind::Peer
    }
}

/// The aliases of this publisher and who read which stream lately.
#[derive(Debug, Default)]
pub struct Renames {
    file: Mutex<Option<PathBuf>>,
    aliases: Mutex<Vec<Alias>>,
    /// Per stream id: the peers that read it, with when they read it last.
    seen: Mutex<HashMap<String, HashMap<String, u64>>>,
}

impl Renames {
    /// Keeps the aliases in `<data_dir>/link/renames.json` of `config`; the first call reads
    /// what the file holds. Drops the aliases that ended.
    pub fn attach(&self, data_dir: &Path, config: &Config) {
        let path = data_dir.join("link").join("renames.json");
        {
            let mut file = lock(&self.file);
            if file.as_ref() != Some(&path) {
                let loaded = std::fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<File>(&b).ok())
                    .map(|f| f.aliases)
                    .unwrap_or_default();
                let mut aliases = lock(&self.aliases);
                // Aliases recorded before the file was known (none in practice) stay.
                for a in loaded {
                    if !aliases.iter().any(|b| b.from == a.from) {
                        aliases.push(a);
                    }
                }
                *file = Some(path);
            }
        }
        self.prune(config);
    }

    /// Drops the aliases that ended (see [`prune`]) and writes the file when any went.
    pub fn prune(&self, config: &Config) {
        let changed = {
            let mut aliases = lock(&self.aliases);
            prune(&mut aliases, now_ms(), |id| config.stream(id).is_some())
        };
        if changed {
            self.save();
        }
    }

    /// Records that stream `old` is now `new` (see [`record`]): the dependents are the
    /// readers of `old` in the last [`SEEN_KEEP`] and `pulling` (the peers that pull it now).
    pub fn renamed(&self, config: &Config, old: &str, new: &str, pulling: &[String]) {
        let dependents = self.dependents_of(config, old, pulling);
        {
            let mut aliases = lock(&self.aliases);
            record(&mut aliases, old, new, now_ms(), dependents);
        }
        // The readers of the old id are now readers of the new one.
        {
            let mut seen = lock(&self.seen);
            if let Some(readers) = seen.remove(old) {
                seen.entry(new.to_owned()).or_default().extend(readers);
            }
        }
        tracing::info!(from = %old, to = %new, "the old stream id stays reachable on the link until its readers followed");
        self.save();
    }

    /// The servers known to depend on stream `id`: the readers of the last [`SEEN_KEEP`] and
    /// `pulling`, as pending dependents.
    #[must_use]
    pub fn dependents_of(
        &self,
        config: &Config,
        id: &str,
        pulling: &[String],
    ) -> BTreeMap<String, Dependent> {
        let keep = u64::try_from(SEEN_KEEP.as_millis()).unwrap_or(u64::MAX);
        let since = now_ms().saturating_sub(keep);
        let seen = lock(&self.seen);
        seen.get(id)
            .into_iter()
            .flat_map(|readers| readers.iter())
            .filter(|(_, at)| **at >= since)
            .map(|(peer, _)| peer.clone())
            .chain(pulling.iter().cloned())
            .map(|peer| {
                let kind = kind_of(config, &peer);
                (
                    peer,
                    Dependent {
                        kind,
                        followed_ms: None,
                        alias_used_ms: None,
                    },
                )
            })
            .collect()
    }

    /// The stream `id` reaches now: itself, or the renamed stream when `id` is a live alias.
    #[must_use]
    pub fn resolve(&self, config: &Config, id: &str) -> String {
        let aliases = lock(&self.aliases);
        resolve(&aliases, id, now_ms(), |s| config.stream(s).is_some())
            .unwrap_or(id)
            .to_owned()
    }

    /// Notes that `peer` pulls `requested`, which is stream `resolved`: a pull through an
    /// alias makes the peer a dependent of it (see [`note`]); a pull of the new id is no
    /// confirmation yet (the descriptor request of a subscriber that followed is).
    pub fn pulled(&self, config: &Config, peer: &str, requested: &str, resolved: &str) {
        if requested == resolved {
            lock(&self.seen)
                .entry(resolved.to_owned())
                .or_default()
                .insert(peer.to_owned(), now_ms());
        } else {
            self.read(config, peer, requested, resolved);
        }
    }

    /// Notes that `peer` read `requested`, which is stream `resolved` (see [`note`]).
    pub fn read(&self, config: &Config, peer: &str, requested: &str, resolved: &str) {
        let now = now_ms();
        lock(&self.seen)
            .entry(resolved.to_owned())
            .or_default()
            .insert(peer.to_owned(), now);
        let changed = {
            let mut aliases = lock(&self.aliases);
            if aliases.is_empty() {
                return;
            }
            note(
                &mut aliases,
                peer,
                kind_of(config, peer),
                requested,
                resolved,
                now,
            )
        };
        if changed {
            self.save();
        }
    }

    /// The live aliases.
    #[must_use]
    pub fn list(&self) -> Vec<Alias> {
        let now = now_ms();
        lock(&self.aliases)
            .iter()
            .filter(|a| a.is_live(now))
            .cloned()
            .collect()
    }

    /// Forgets the readers that did not read anything for [`SEEN_KEEP`].
    pub fn forget_old_readers(&self) {
        let keep = u64::try_from(SEEN_KEEP.as_millis()).unwrap_or(u64::MAX);
        let since = now_ms().saturating_sub(keep);
        let mut seen = lock(&self.seen);
        for readers in seen.values_mut() {
            readers.retain(|_, at| *at >= since);
        }
        seen.retain(|_, readers| !readers.is_empty());
    }

    /// Writes the aliases to the file (when it is known); a failure is logged.
    fn save(&self) {
        let Some(path) = lock(&self.file).clone() else {
            return;
        };
        let body = {
            let aliases = lock(&self.aliases);
            serde_json::to_vec_pretty(&File {
                aliases: aliases.clone(),
            })
        };
        let Ok(body) = body else {
            return;
        };
        if let Err(e) = write_atomic(&path, &body) {
            tracing::warn!(file = %path.display(), "cannot keep the stream aliases of the link: {e}");
        }
    }
}

/// Writes `body` to `path` through a temporary file in the same directory.
fn write_atomic(path: &Path, body: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const H: u64 = 3_600_000;

    fn pending(kind: DependentKind) -> Dependent {
        Dependent {
            kind,
            followed_ms: None,
            alias_used_ms: None,
        }
    }

    fn deps(peers: &[&str]) -> BTreeMap<String, Dependent> {
        peers
            .iter()
            .map(|p| ((*p).to_owned(), pending(DependentKind::Peer)))
            .collect()
    }

    #[test]
    fn an_alias_resolves_the_old_id_while_it_is_live_and_no_stream_has_it() {
        let mut aliases = Vec::new();
        record(&mut aliases, "sport", "sport-hd", 1_000, deps(&["edge"]));
        let streams = ["sport-hd", "news"];
        let exists = |s: &str| streams.contains(&s);
        assert_eq!(resolve(&aliases, "sport", 2_000, exists), Some("sport-hd"));
        assert_eq!(
            resolve(&aliases, "news", 2_000, exists),
            None,
            "a real stream wins"
        );
        assert_eq!(resolve(&aliases, "other", 2_000, exists), None);
        // After the grace period the old id is gone.
        assert_eq!(resolve(&aliases, "sport", 1_000 + 24 * H, exists), None);
        // A new stream with the old id wins over the alias.
        let taken = |s: &str| s == "sport" || s == "sport-hd";
        assert_eq!(resolve(&aliases, "sport", 2_000, taken), None);
        // The renamed stream is gone: the alias reaches nothing.
        assert_eq!(resolve(&aliases, "sport", 2_000, |s| s == "news"), None);
    }

    #[test]
    fn a_chain_of_renames_keeps_every_old_id_and_renaming_back_ends_the_alias() {
        let mut aliases = Vec::new();
        record(&mut aliases, "a", "b", 1, deps(&[]));
        record(&mut aliases, "b", "c", 2, deps(&[]));
        let exists = |s: &str| s == "c";
        assert_eq!(resolve(&aliases, "a", 3, exists), Some("c"));
        assert_eq!(resolve(&aliases, "b", 3, exists), Some("c"));
        // c is renamed back to a: the alias a -> c ends, c becomes an alias of a.
        record(&mut aliases, "c", "a", 4, deps(&[]));
        let exists = |s: &str| s == "a";
        assert_eq!(resolve(&aliases, "a", 5, exists), None);
        assert_eq!(resolve(&aliases, "b", 5, exists), Some("a"));
        assert_eq!(resolve(&aliases, "c", 5, exists), Some("a"));
        assert_eq!(aliases.len(), 2);
    }

    #[test]
    fn a_dependent_follows_by_asking_for_the_new_id_and_the_alias_then_ends() {
        let mut aliases = Vec::new();
        record(
            &mut aliases,
            "sport",
            "sport-hd",
            0,
            deps(&["edge", "node-b"]),
        );
        // The edge still reads the old id: it stays pending.
        assert!(note(
            &mut aliases,
            "edge",
            DependentKind::Peer,
            "sport",
            "sport-hd",
            10
        ));
        assert!(aliases[0].dependents["edge"].followed_ms.is_none());
        // Another peer that reads the old id later becomes a dependent too.
        note(
            &mut aliases,
            "late",
            DependentKind::Peer,
            "sport",
            "sport-hd",
            20,
        );
        assert!(aliases[0].dependents.contains_key("late"));
        // Each asks for the new id: followed.
        for p in ["edge", "node-b", "late"] {
            assert!(note(
                &mut aliases,
                p,
                DependentKind::Peer,
                "sport-hd",
                "sport-hd",
                30
            ));
        }
        assert!(aliases[0].all_followed());
        // Asking again changes nothing.
        assert!(!note(
            &mut aliases,
            "edge",
            DependentKind::Peer,
            "sport-hd",
            "sport-hd",
            40
        ));
        // Everybody followed, but a peer that was offline gets ALIAS_MIN to come back.
        let min = u64::try_from(ALIAS_MIN.as_millis()).unwrap();
        assert!(aliases[0].is_live(min - 1));
        assert!(!aliases[0].is_live(min));
        assert!(prune(&mut aliases, min, |s| s == "sport-hd"));
        assert!(aliases.is_empty());
    }

    #[test]
    fn without_known_dependents_the_alias_lives_the_whole_grace_period() {
        let mut aliases = Vec::new();
        record(&mut aliases, "a", "b", 0, deps(&[]));
        assert!(aliases[0].is_live(23 * H));
        assert!(!aliases[0].is_live(24 * H));
    }

    #[test]
    fn the_aliases_are_kept_on_disk() {
        let dir = std::env::temp_dir().join(format!("gammity-link-renames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config: Config =
            serde_json::from_str(r#"{ "version": 1, "streams": [{ "id": "new", "inputs": [] }] }"#)
                .unwrap();
        let renames = Renames::default();
        renames.attach(&dir, &config);
        renames.read(&config, "edge", "old", "old");
        renames.renamed(&config, "old", "new", &[]);
        assert_eq!(renames.resolve(&config, "old"), "new");
        let again = Renames::default();
        again.attach(&dir, &config);
        assert_eq!(again.resolve(&config, "old"), "new");
        let list = again.list();
        assert_eq!(list.len(), 1);
        assert!(list[0].dependents.contains_key("edge"), "{list:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
