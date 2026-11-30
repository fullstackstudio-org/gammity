//! The subscriber's side of the mirrored guide (AD-72 point 7, task 15L.6).
//!
//! The derivation of the effective config ([`super::derive`]) adds one EPG source
//! `_link_<upstream>` per upstream that a local stream needs the guide of. That source is an
//! ordinary XMLTV source of `gammity-epg` (parser limits, demand filter, refresh, status),
//! except that its bytes come through [`UpstreamGuides`]: the [`RemoteFetch`] hook of the EPG
//! manager, which fetches `GET /link/v1/epg.xml.gz` through the live connection of the
//! upstream ([`super::client::UpstreamApi::open_epg`]). The request is signed with the
//! upstream's key and the answer is verified before the first byte reaches the parser; this
//! crate's EPG code never sees a key.
//!
//! [`spawn_sync`] keeps those sources fresh: when the guide of an upstream moved (the
//! `epg_revision` of its watch, the `epg.revision` of the descriptors cached from it) it asks
//! the EPG manager to refresh the source, at most once per [`GuideTimings::refresh_min`] per
//! upstream, and once more [`GuideTimings::follow_up`] after the guide last moved (the
//! publisher builds its document at most once a minute, so the first answer can still be the
//! old one). The source refreshes by itself every `refresh_s` as well.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Bytes;
use gammity_epg::{
    EpgManager, RemoteAnswer, RemoteBody, RemoteDocument, RemoteFetch, RemoteFetchers,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::client::TsFeed;
use super::derive::epg_source_id;
use super::state::{LinkState, classify};
use crate::peer::client::FetchError;

/// How long the answer head of the guide may take.
const HEAD_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the body may stay silent.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// The timing of the mirrored guide. The defaults are the protocol's; the environment
/// variables exist so that tests (and operators with a very busy guide) can change them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuideTimings {
    /// Publisher: the shortest time between two builds of one document caused by a changed
    /// guide (`GAMMITY_LINK_EPG_REBUILD_S`, default 60 s).
    pub rebuild_min: Duration,
    /// Subscriber: the shortest time between two refreshes of one upstream's guide caused by
    /// a moved revision (`GAMMITY_LINK_EPG_REFRESH_S`, default 30 s).
    pub refresh_min: Duration,
    /// Subscriber: how long after the guide of an upstream last moved the source is refreshed
    /// once more, for the document the publisher builds at most once a minute
    /// (`GAMMITY_LINK_EPG_FOLLOW_UP_S`, default 62 s).
    pub follow_up: Duration,
}

impl Default for GuideTimings {
    fn default() -> Self {
        Self {
            rebuild_min: super::serve_epg::REBUILD_MIN,
            refresh_min: Duration::from_secs(30),
            follow_up: Duration::from_secs(62),
        }
    }
}

impl GuideTimings {
    /// The defaults, with the values of the environment variables that are set (seconds).
    #[must_use]
    pub fn from_env() -> Self {
        let secs = |name: &str, default: Duration| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map_or(default, Duration::from_secs)
        };
        let d = Self::default();
        Self {
            rebuild_min: secs("GAMMITY_LINK_EPG_REBUILD_S", d.rebuild_min),
            refresh_min: secs("GAMMITY_LINK_EPG_REFRESH_S", d.refresh_min),
            follow_up: secs("GAMMITY_LINK_EPG_FOLLOW_UP_S", d.follow_up),
        }
    }
}

/// The hook that fetches the guide of the upstreams of a [`LinkState`].
#[derive(Debug, Clone)]
pub struct UpstreamGuides {
    state: LinkState,
}

impl UpstreamGuides {
    /// The hook for the upstreams of `state`.
    #[must_use]
    pub fn new(state: LinkState) -> Self {
        Self { state }
    }
}

impl RemoteFetchers for UpstreamGuides {
    fn fetcher(&self, upstream: &str) -> Option<Arc<dyn RemoteFetch>> {
        Some(Arc::new(UpstreamGuide {
            state: self.state.clone(),
            upstream: upstream.to_owned(),
        }))
    }
}

/// Fetches the guide of one upstream, through whatever connection it has when asked.
#[derive(Debug)]
struct UpstreamGuide {
    state: LinkState,
    upstream: String,
}

/// A message for people; never holds a key.
fn describe(e: &FetchError) -> String {
    match e.signed_status() {
        Some(404) => "the upstream has no guide for this server".to_owned(),
        Some(code) => format!("the upstream answered HTTP {code}"),
        None => classify(e).1,
    }
}

#[async_trait]
impl RemoteFetch for UpstreamGuide {
    async fn fetch(&self, etag: Option<&str>) -> Result<RemoteAnswer, String> {
        let up = self
            .state
            .upstream(&self.upstream)
            .ok_or_else(|| format!("the upstream \"{}\" is not configured", self.upstream))?;
        let Some(api) = up.api() else {
            let (state, error) = up.state();
            return Err(error.unwrap_or_else(|| format!("the upstream is {}", state.as_str())));
        };
        match api
            .open_epg(etag, HEAD_TIMEOUT, IDLE_TIMEOUT)
            .await
            .map_err(|e| describe(&e))?
        {
            None => Ok(RemoteAnswer::NotModified),
            Some(doc) => Ok(RemoteAnswer::Document(RemoteDocument {
                etag: doc.etag,
                length: doc.length,
                body: Box::new(GuideBody(doc.body)),
            })),
        }
    }
}

/// The body of an answer whose head was verified.
struct GuideBody(Box<dyn TsFeed>);

#[async_trait]
impl RemoteBody for GuideBody {
    async fn next_chunk(&mut self) -> Result<Option<Bytes>, String> {
        self.0.next_chunk().await.map_err(|e| describe(&e))
    }
}

/// What the sync task remembers of one upstream.
#[derive(Debug)]
struct Seen {
    /// The token the source was last refreshed for.
    token: String,
    /// When it was.
    refreshed: Instant,
    /// A refresh caused by a moved token that was held back by the rate limit.
    held: bool,
    /// When the guide is refreshed once more (`follow_up` after the token last moved).
    follow_up: Option<Instant>,
}

/// The decisions of the sync task, apart from the clock and the manager.
#[derive(Debug, Default)]
pub struct GuideSync {
    seen: HashMap<String, Seen>,
}

impl GuideSync {
    /// Compares `tokens` (per upstream that has a derived guide source) with what was seen
    /// and returns the upstreams to refresh now and when to look again.
    pub fn step(
        &mut self,
        tokens: &BTreeMap<String, String>,
        timings: &GuideTimings,
        now: Instant,
    ) -> (Vec<String>, Option<Instant>) {
        self.seen.retain(|up, _| tokens.contains_key(up));
        let mut refresh = Vec::new();
        let mut next: Option<Instant> = None;
        let mut soonest = |at: Instant| next = Some(next.map_or(at, |n| n.min(at)));
        for (up, token) in tokens {
            let Some(seen) = self.seen.get_mut(up) else {
                // First sight: the source loads by itself when it starts.
                self.seen.insert(
                    up.clone(),
                    Seen {
                        token: token.clone(),
                        refreshed: now,
                        held: false,
                        follow_up: None,
                    },
                );
                continue;
            };
            if seen.token != *token {
                seen.token.clone_from(token);
                seen.held = true;
                seen.follow_up = Some(now + timings.follow_up);
            }
            let due = seen.refreshed + timings.refresh_min;
            if seen.held {
                if now >= due {
                    seen.refreshed = now;
                    seen.held = false;
                    refresh.push(up.clone());
                } else {
                    soonest(due);
                }
            }
            if let Some(at) = seen.follow_up {
                if now < at {
                    soonest(at);
                } else {
                    seen.follow_up = None;
                    if !refresh.contains(up) {
                        seen.refreshed = now;
                        refresh.push(up.clone());
                    }
                }
            }
        }
        (refresh, next)
    }
}

/// Runs the sync until `cancel`: refreshes the derived guide sources of `epg` when the guide
/// of their upstream moved.
pub fn spawn_sync(
    state: LinkState,
    store: gammity_config::ConfigStore,
    epg: EpgManager,
    timings: GuideTimings,
    cancel: CancellationToken,
) {
    let mut changes = state.changes();
    tokio::spawn(async move {
        let mut sync = GuideSync::default();
        loop {
            // Only the upstreams that a derived guide source exists for count.
            let effective = store.effective_state();
            let mut tokens = state.epg_tokens();
            tokens.retain(|up, _| {
                effective
                    .markers
                    .epg_sources
                    .contains_key(&epg_source_id(up))
            });
            let (refresh, next) = sync.step(&tokens, &timings, Instant::now());
            for up in refresh {
                let id = epg_source_id(&up);
                if epg.refresh(&id) {
                    tracing::debug!(upstream = %up, source = %id, "the guide of the upstream moved, refreshing it");
                }
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = sleep_until(next) => {}
            }
        }
    });
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn tokens(t: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("hq".to_owned(), t.to_owned())])
    }

    #[test]
    fn a_moved_guide_refreshes_at_most_once_per_interval_and_once_more_later() {
        let timings = GuideTimings::default();
        let mut sync = GuideSync::default();
        let t0 = Instant::now();
        // First sight: nothing to do, the source loads when it starts.
        assert_eq!(
            sync.step(&tokens("a"), &timings, t0).0,
            Vec::<String>::new()
        );
        // Unchanged: nothing.
        let (r, next) = sync.step(&tokens("a"), &timings, t0 + Duration::from_secs(5));
        assert!(r.is_empty() && next.is_none());
        // Moved too soon after the start: held until the interval is over.
        let (r, next) = sync.step(&tokens("b"), &timings, t0 + Duration::from_secs(10));
        assert!(r.is_empty());
        assert_eq!(next, Some(t0 + timings.refresh_min));
        let (r, _) = sync.step(&tokens("b"), &timings, t0 + Duration::from_secs(31));
        assert_eq!(r, vec!["hq".to_owned()]);
        // A burst of moves: one refresh per interval.
        let t1 = t0 + Duration::from_secs(31);
        let (r, _) = sync.step(&tokens("c"), &timings, t1 + Duration::from_secs(1));
        assert!(r.is_empty());
        let last_move = t1 + Duration::from_secs(2);
        let (r, _) = sync.step(&tokens("d"), &timings, last_move);
        assert!(r.is_empty());
        let (r, _) = sync.step(&tokens("d"), &timings, t1 + timings.refresh_min);
        assert_eq!(r, vec!["hq".to_owned()]);
        // The guide is refreshed once more `follow_up` after it last moved, however late the
        // refresh of the move itself was held back.
        let (r, next) = sync.step(
            &tokens("d"),
            &timings,
            t1 + timings.refresh_min + Duration::from_secs(1),
        );
        assert!(r.is_empty());
        assert_eq!(next, Some(last_move + timings.follow_up));
        let (r, next) = sync.step(&tokens("d"), &timings, last_move + timings.follow_up);
        assert_eq!(r, vec!["hq".to_owned()]);
        assert!(next.is_none(), "once, not for ever");
    }

    #[test]
    fn upstreams_without_a_derived_source_are_forgotten() {
        let timings = GuideTimings::default();
        let mut sync = GuideSync::default();
        let t0 = Instant::now();
        sync.step(&tokens("a"), &timings, t0);
        sync.step(&BTreeMap::new(), &timings, t0);
        // Seen again: it is a first sight again, not a move.
        let (r, _) = sync.step(&tokens("z"), &timings, t0 + Duration::from_secs(100));
        assert!(r.is_empty());
    }

    #[test]
    fn the_timings_have_the_protocol_defaults() {
        let t = GuideTimings::default();
        assert_eq!(t.rebuild_min, Duration::from_secs(60));
        assert_eq!(t.refresh_min, Duration::from_secs(30));
        assert!(
            t.follow_up > t.rebuild_min,
            "after the document can be built again"
        );
    }
}
