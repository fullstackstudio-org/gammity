//! Renamed streams on the link, the subscriber's side: when an upstream (a link upstream or
//! another cluster node) renamed a stream this server pulls, this server changes its own
//! references to the new id.
//!
//! An upstream announces a rename by answering the descriptor of the old id with the renamed
//! stream (its `stream.id` is the new id; see [`super::renames`]). [`plan`] finds what of this
//! server's config refers to the old id at that upstream: the `stream` of `gammity` inputs
//! that pull from it (an input without `stream` pulls the stream of its own id) and the ids
//! of the `include` and `exclude` lists of mirror rules that read it. An input with several
//! providers follows only once every other provider renamed the stream the same way or does
//! not have it: a rename on one origin must not cut an input off its other origins.
//!
//! The [`Follower`] writes the change through the normal config write path (a config version,
//! an audit record by `system` named `link:<upstream>`). It then asks for the new id, which is
//! the publisher's confirmation that this server followed. A change of shared config on a
//! cluster node that is not the controller is left to the controller (which follows the same
//! way).

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::{Config, Input};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::peer::auth::now_ms;

/// The renames each upstream announced: upstream id -> (old id -> new id).
pub type Announced = BTreeMap<String, BTreeMap<String, String>>;

/// One reference that follows a rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// Where in the config, as `streams[sport].inputs[main].stream` or
    /// `link.mirrors[tv].include.ids`.
    pub place: String,
    /// The upstream that renamed the stream.
    pub provider: String,
    /// The old id.
    pub from: String,
    /// The new id.
    pub to: String,
}

/// One reference that does not follow yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    /// Where in the config.
    pub place: String,
    /// The upstream that renamed the stream.
    pub provider: String,
    /// The old id.
    pub from: String,
    /// The new id.
    pub to: String,
    /// The other providers of the input that still offer the old id (or were not heard).
    pub waiting_for: Vec<String>,
}

/// What of `config` follows the renames `announced`, and what waits. `lacks(provider, id)`
/// says whether `provider` answered that it does not have stream `id`.
#[must_use]
pub fn plan(
    config: &Config,
    announced: &Announced,
    lacks: &dyn Fn(&str, &str) -> bool,
) -> (Vec<Change>, Vec<Waiting>) {
    let mut changes = Vec::new();
    let mut waiting = Vec::new();
    for stream in &config.streams {
        for input in &stream.inputs {
            let Input::Gammity(g) = input else {
                continue;
            };
            let target = g.upstream_stream(&stream.id);
            let providers = g.providers_in(&stream.id, config);
            let Some((provider, to)) = providers.iter().find_map(|p| {
                announced
                    .get(p)
                    .and_then(|r| r.get(target))
                    .map(|to| (p.clone(), to.clone()))
            }) else {
                continue;
            };
            let place = format!("streams[{}].inputs[{}].stream", stream.id, g.id);
            let others: Vec<String> = providers
                .iter()
                .filter(|q| {
                    **q != provider
                        && announced.get(*q).and_then(|r| r.get(target)) != Some(&to)
                        && !lacks(q, target)
                })
                .cloned()
                .collect();
            if others.is_empty() {
                changes.push(Change {
                    place,
                    provider,
                    from: target.to_owned(),
                    to,
                });
            } else {
                waiting.push(Waiting {
                    place,
                    provider,
                    from: target.to_owned(),
                    to,
                    waiting_for: others,
                });
            }
        }
    }
    let cluster = crate::cluster::derive::ClusterContext::of(config);
    for rule in &config.link.mirrors {
        let providers = crate::cluster::derive::rule_providers(cluster.as_ref(), rule);
        let lists = [
            ("include", rule.include.as_ref().map(|s| &s.ids)),
            ("exclude", Some(&rule.exclude.ids)),
        ];
        for (name, ids) in lists {
            for id in ids.into_iter().flatten() {
                let found = providers.iter().find_map(|p| {
                    announced
                        .get(p)
                        .and_then(|r| r.get(id))
                        .map(|to| (p.clone(), to.clone()))
                });
                if let Some((provider, to)) = found {
                    changes.push(Change {
                        place: format!("link.mirrors[{}].{name}.ids", rule.id),
                        provider,
                        from: id.clone(),
                        to,
                    });
                }
            }
        }
    }
    (changes, waiting)
}

/// Makes the `changes` of [`plan`] in `config`. Returns whether anything changed.
pub fn apply(config: &mut Config, changes: &[Change]) -> bool {
    let mut changed = false;
    for stream in &mut config.streams {
        let own = stream.id.clone();
        for input in &mut stream.inputs {
            let Input::Gammity(g) = input else {
                continue;
            };
            let place = format!("streams[{own}].inputs[{}].stream", g.id);
            let Some(c) = changes.iter().find(|c| c.place == place) else {
                continue;
            };
            if g.upstream_stream(&own) != c.from {
                continue;
            }
            // The stream of the input's own id needs no `stream`.
            g.stream = (c.to != own).then(|| c.to.clone());
            changed = true;
        }
    }
    for rule in &mut config.link.mirrors {
        let include = format!("link.mirrors[{}].include.ids", rule.id);
        let exclude = format!("link.mirrors[{}].exclude.ids", rule.id);
        for c in changes {
            let ids = if c.place == include {
                rule.include.as_mut().map(|s| &mut s.ids)
            } else if c.place == exclude {
                Some(&mut rule.exclude.ids)
            } else {
                None
            };
            for id in ids.into_iter().flatten() {
                if *id == c.from {
                    id.clone_from(&c.to);
                    changed = true;
                }
            }
        }
    }
    changed
}

/// What this server did with the renames of its upstreams (`GET /api/v1/link/renames`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct FollowStatus {
    /// The references that followed lately, newest last.
    pub followed: Vec<Followed>,
    /// The references that wait, with the reason.
    pub pending: Vec<Pending>,
}

/// A reference that followed a rename.
#[derive(Debug, Clone, Serialize)]
pub struct Followed {
    /// When (Unix milliseconds).
    pub at_ms: u64,
    /// What changed.
    #[serde(flatten)]
    pub change: Change,
}

/// A reference that waits.
#[derive(Debug, Clone, Serialize)]
pub struct Pending {
    /// Where in the config.
    pub place: String,
    /// The upstream that renamed the stream.
    pub provider: String,
    /// The old id.
    pub from: String,
    /// The new id.
    pub to: String,
    /// Why it waits.
    pub reason: String,
}

/// How many followed references are remembered.
const KEEP_FOLLOWED: usize = 50;
/// How soon a failed or refused write is tried again.
const RETRY: Duration = Duration::from_secs(60);
/// How long the follower waits for the upstreams to settle after a change.
const SETTLE: Duration = Duration::from_millis(500);

/// Follows the renames of the upstreams of this server.
#[derive(Debug, Default)]
pub struct Follower {
    status: Mutex<(VecDeque<Followed>, Vec<Pending>)>,
    /// The last write that failed, and when: not tried again before [`RETRY`].
    failed: Mutex<Option<(Vec<Change>, Instant, String)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Follower {
    /// What was followed lately and what waits.
    #[must_use]
    pub fn status(&self) -> FollowStatus {
        let s = lock(&self.status);
        FollowStatus {
            followed: s.0.iter().cloned().collect(),
            pending: s.1.clone(),
        }
    }

    fn set_pending(&self, pending: Vec<Pending>) {
        lock(&self.status).1 = pending;
    }

    fn add_followed(&self, changes: &[Change]) {
        let mut s = lock(&self.status);
        let at_ms = now_ms();
        for c in changes {
            s.0.push_back(Followed {
                at_ms,
                change: c.clone(),
            });
        }
        while s.0.len() > KEEP_FOLLOWED {
            s.0.pop_front();
        }
    }

    /// Looks at the announced renames once and follows what can follow.
    pub async fn check(&self, api: &ApiState) {
        let state = api.link().state();
        let announced = state.announced_renames();
        if announced.is_empty() {
            self.set_pending(Vec::new());
            return;
        }
        let config = api.config().config();
        let lacks = |p: &str, s: &str| state.lacks(p, s);
        let (changes, waiting) = plan(&config, &announced, &lacks);
        let mut pending: Vec<Pending> = waiting
            .into_iter()
            .map(|w| Pending {
                reason: format!(
                    "waits until {} renamed the stream too or no longer has it",
                    w.waiting_for.join(", ")
                ),
                place: w.place,
                provider: w.provider,
                from: w.from,
                to: w.to,
            })
            .collect();
        if changes.is_empty() {
            self.set_pending(pending);
            return;
        }
        {
            let failed = lock(&self.failed);
            if let Some((last, at, reason)) = failed.as_ref()
                && *last == changes
                && at.elapsed() < RETRY
            {
                pending.extend(changes.iter().map(|c| Pending {
                    place: c.place.clone(),
                    provider: c.provider.clone(),
                    from: c.from.clone(),
                    to: c.to.clone(),
                    reason: reason.clone(),
                }));
                drop(failed);
                self.set_pending(pending);
                return;
            }
        }
        let providers: Vec<String> = {
            let mut p: Vec<String> = changes.iter().map(|c| c.provider.clone()).collect();
            p.dedup();
            p
        };
        let name = format!("link:{}", providers.join(","));
        let detail = serde_json::json!({
            "renamed_by": providers,
            "changes": changes,
        });
        let planned = changes.clone();
        let result = crate::pairing::write_config(
            api,
            &name,
            "link.rename_followed",
            detail,
            move |config| {
                // Planned again on the config of the write: another change may have come first.
                let (now, _) = plan(config, &announced, &|_, _| true);
                let now: Vec<Change> = now
                    .into_iter()
                    .filter(|c| planned.iter().any(|p| p.place == c.place && p.to == c.to))
                    .collect();
                apply(config, &now);
                Ok(())
            },
        )
        .await;
        match result {
            Ok(()) => {
                for c in &changes {
                    tracing::info!(
                        upstream = %c.provider, from = %c.from, to = %c.to, place = %c.place,
                        "followed a stream rename of an upstream"
                    );
                }
                *lock(&self.failed) = None;
                self.add_followed(&changes);
            }
            Err(e) => {
                let reason = if crate::pairing::is_not_controller(&e) {
                    "shared config: the controller of the cluster follows".to_owned()
                } else {
                    format!("the config could not be changed: {e}")
                };
                tracing::warn!(
                    changes = changes.len(),
                    "cannot follow a stream rename of an upstream: {reason}"
                );
                pending.extend(changes.iter().map(|c| Pending {
                    place: c.place.clone(),
                    provider: c.provider.clone(),
                    from: c.from.clone(),
                    to: c.to.clone(),
                    reason: reason.clone(),
                }));
                *lock(&self.failed) = Some((changes, Instant::now(), reason));
            }
        }
        self.set_pending(pending);
    }

    /// Follows the renames of the upstreams until `cancel`: looks again whenever the state of
    /// an upstream changed (and every [`RETRY`]).
    pub fn spawn(self: &Arc<Self>, api: ApiState, cancel: CancellationToken) {
        let this = Arc::clone(self);
        let mut changes = api.link().state().changes();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    changed = changes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    () = tokio::time::sleep(RETRY) => {}
                }
                // Several upstreams usually tell the same rename within moments.
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(SETTLE) => {}
                }
                changes.borrow_and_update();
                this.check(&api).await;
            }
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(json: &str) -> Config {
        serde_json::from_str(json).unwrap()
    }

    fn announced(list: &[(&str, &str, &str)]) -> Announced {
        let mut out = Announced::new();
        for (p, from, to) in list {
            out.entry((*p).to_owned())
                .or_default()
                .insert((*from).to_owned(), (*to).to_owned());
        }
        out
    }

    fn gammity(c: &Config, stream: &str, input: &str) -> gammity_config::model::GammityInput {
        let s = c.streams.iter().find(|s| s.id == stream).unwrap();
        s.inputs
            .iter()
            .find_map(|i| match i {
                Input::Gammity(g) if g.id == input => Some(g.clone()),
                _ => None,
            })
            .unwrap()
    }

    const EDGE: &str = r#"{ "version": 1,
        "link": {
            "upstreams": [
                { "id": "a", "url": "https://a.example:8443", "peer": "edge", "key": "k" },
                { "id": "c", "url": "https://c.example:8443", "peer": "edge", "key": "k" }
            ],
            "mirrors": [{ "id": "tv", "from": ["a"], "include": { "ids": ["sport", "news"] },
                          "exclude": { "ids": ["sport"] }, "outputs": [] }]
        },
        "streams": [
            { "id": "sport", "inputs": [{ "type": "gammity", "id": "main", "from": ["a"] }] },
            { "id": "local", "inputs": [
                { "type": "gammity", "id": "up", "from": ["a"], "stream": "sport" },
                { "type": "gammity", "id": "both", "from": ["a", "c"], "stream": "sport" },
                { "type": "gammity", "id": "other", "from": ["c"], "stream": "sport" }
            ] }
        ] }"#;

    #[test]
    fn inputs_and_mirror_rules_that_read_the_old_id_follow() {
        let mut c = config(EDGE);
        let renames = announced(&[("a", "sport", "sport-hd")]);
        let (changes, waiting) = plan(&c, &renames, &|_, _| false);
        let places: Vec<&str> = changes.iter().map(|c| c.place.as_str()).collect();
        assert_eq!(
            places,
            vec![
                "streams[sport].inputs[main].stream",
                "streams[local].inputs[up].stream",
                "link.mirrors[tv].include.ids",
                "link.mirrors[tv].exclude.ids",
            ]
        );
        // The input with a second provider that still offers `sport` waits for it; the input
        // that only pulls from `c` is no business of `a`.
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].place, "streams[local].inputs[both].stream");
        assert_eq!(waiting[0].waiting_for, vec!["c".to_owned()]);

        assert!(apply(&mut c, &changes));
        // The input that pulled its own id now names the new one.
        assert_eq!(
            gammity(&c, "sport", "main").stream.as_deref(),
            Some("sport-hd")
        );
        assert_eq!(
            gammity(&c, "local", "up").stream.as_deref(),
            Some("sport-hd")
        );
        assert_eq!(
            gammity(&c, "local", "both").stream.as_deref(),
            Some("sport")
        );
        assert_eq!(
            gammity(&c, "local", "other").stream.as_deref(),
            Some("sport")
        );
        let rule = &c.link.mirrors[0];
        assert_eq!(rule.include.as_ref().unwrap().ids, vec!["sport-hd", "news"]);
        assert_eq!(rule.exclude.ids, vec!["sport-hd"]);
        // Followed: nothing is left to do.
        let (again, _) = plan(&c, &renames, &|_, _| false);
        assert!(
            again.iter().all(|c| !c.place.starts_with("streams[sport]")),
            "{again:?}"
        );
    }

    #[test]
    fn an_input_with_several_providers_follows_once_they_all_agree() {
        let c = config(EDGE);
        // Both origins renamed it the same way.
        let both = announced(&[("a", "sport", "sport-hd"), ("c", "sport", "sport-hd")]);
        let (changes, waiting) = plan(&c, &both, &|_, _| false);
        assert!(
            changes
                .iter()
                .any(|c| c.place == "streams[local].inputs[both].stream")
        );
        assert!(waiting.is_empty(), "{waiting:?}");
        // Or the other origin does not have the stream at all.
        let one = announced(&[("a", "sport", "sport-hd")]);
        let (changes, _) = plan(&c, &one, &|p, s| p == "c" && s == "sport");
        assert!(
            changes
                .iter()
                .any(|c| c.place == "streams[local].inputs[both].stream")
        );
        // Two origins that disagree: the input of both does not follow (an input of only one
        // of them does).
        let split = announced(&[("a", "sport", "sport-hd"), ("c", "sport", "sport-sd")]);
        let (changes, waiting) = plan(&c, &split, &|_, _| false);
        assert!(
            !changes
                .iter()
                .any(|c| c.place == "streams[local].inputs[both].stream")
        );
        assert!(
            changes
                .iter()
                .any(|c| c.place == "streams[local].inputs[other].stream" && c.to == "sport-sd")
        );
        assert_eq!(waiting.len(), 1, "{waiting:?}");
    }

    #[test]
    fn renaming_to_the_inputs_own_stream_id_drops_the_stream_field() {
        let mut c = config(
            r#"{ "version": 1,
                "link": { "upstreams": [{ "id": "a", "url": "https://a.example:8443", "peer": "e", "key": "k" }] },
                "streams": [{ "id": "news", "inputs": [
                    { "type": "gammity", "id": "main", "from": ["a"], "stream": "news-old" }
                ] }] }"#,
        );
        let renames = announced(&[("a", "news-old", "news")]);
        let (changes, _) = plan(&c, &renames, &|_, _| false);
        assert!(apply(&mut c, &changes));
        assert_eq!(gammity(&c, "news", "main").stream, None);
    }

    #[test]
    fn a_rename_inside_a_cluster_follows_for_inputs_that_name_a_group() {
        let c = config(
            r#"{ "version": 1,
                "cluster": { "id": "edge", "secret": "s",
                    "nodes": [
                        { "id": "origin1", "url": "http://127.0.0.1:1" },
                        { "id": "origin2", "url": "http://127.0.0.1:2" },
                        { "id": "edge", "url": "http://127.0.0.1:3" }
                    ],
                    "groups": [{ "id": "origins", "nodes": ["origin1", "origin2"] }] },
                "streams": [{ "id": "ch1", "inputs": [
                    { "type": "gammity", "id": "main", "from": ["origins"] }
                ] }] }"#,
        );
        let one = announced(&[("origin1", "ch1", "ch-one")]);
        let (changes, waiting) = plan(&c, &one, &|_, _| false);
        assert!(changes.is_empty());
        assert_eq!(waiting[0].waiting_for, vec!["origin2".to_owned()]);
        let both = announced(&[("origin1", "ch1", "ch-one"), ("origin2", "ch1", "ch-one")]);
        let (changes, _) = plan(&c, &both, &|_, _| false);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].to, "ch-one");
    }
}
