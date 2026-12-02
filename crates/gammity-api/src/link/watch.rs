//! `GET /link/v1/watch?cursor=<n>&wait=25` (AD-72 point 5): the long-poll a subscriber runs
//! once per upstream.
//!
//! The answer comes at once when something the peer may see changed after cursor `n`, else
//! after `wait` seconds (at most [`WAIT_MAX_S`]; default [`WAIT_DEFAULT_S`]). It wakes on the
//! cursor of the generation registry, so an idle publisher costs nothing per waiting peer.
//! At most [`WAITS_PER_PEER`] waits run per peer. An answer holds at most
//! [`super::catalogue::PAGE_MAX`] streams; `more` says to ask again at once.
//!
//! The request is signed like any other and so is the answer, which is bound to the request:
//! a lost answer costs nothing, the cursor is simply sent again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Extension;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::catalogue::PAGE_MAX;
use super::generation::{Delta, Generations};
use super::not_found;
use crate::ApiState;
use crate::dto::{LinkWatchAnswer, LinkWatchEntry};
use crate::peer::{PeerSender, refuse};

/// Longest wait of one request, in seconds.
pub const WAIT_MAX_S: u64 = 30;
/// Wait when the request names none, in seconds.
pub const WAIT_DEFAULT_S: u64 = 25;
/// Concurrent waits of one peer.
pub const WAITS_PER_PEER: u32 = 4;

/// The waits running now, per peer.
#[derive(Debug, Clone, Default)]
pub(crate) struct Waits {
    running: Arc<Mutex<HashMap<String, u32>>>,
}

/// One running wait; ends with the request.
#[derive(Debug)]
pub(crate) struct WaitGuard {
    running: Arc<Mutex<HashMap<String, u32>>>,
    peer: String,
}

impl Waits {
    /// Registers a wait of `peer`, or `None` when it has [`WAITS_PER_PEER`] already.
    pub(crate) fn acquire(&self, peer: &str) -> Option<WaitGuard> {
        let mut map = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let n = map.entry(peer.to_owned()).or_insert(0);
        if *n >= WAITS_PER_PEER {
            return None;
        }
        *n += 1;
        Some(WaitGuard {
            running: Arc::clone(&self.running),
            peer: peer.to_owned(),
        })
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        let mut map = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = map.get_mut(&self.peer) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.peer);
            }
        }
    }
}

/// The query of the watch.
#[derive(Debug, Deserialize)]
pub(crate) struct WatchQuery {
    /// The cursor of the last answer (or of the first catalogue page). Without one the
    /// answer is a `reset`.
    cursor: Option<u64>,
    /// Seconds to wait for a change.
    wait: Option<u64>,
    /// The guide revision the peer has; a different one ends the wait too.
    epg: Option<String>,
}

fn answer(delta: Delta, catalogue_generation: u64, epg_revision: String) -> LinkWatchAnswer {
    LinkWatchAnswer {
        cursor: delta.cursor,
        reset: delta.reset,
        streams: delta
            .streams
            .into_iter()
            .map(|(id, generation)| LinkWatchEntry {
                removed: generation.is_none(),
                id,
                generation,
            })
            .collect(),
        more: delta.more,
        catalogue_generation,
        epg_revision,
    }
}

/// `GET /link/v1/watch`.
pub(crate) async fn watch(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    Query(query): Query<WatchQuery>,
) -> Response {
    let link = api.link();
    let config = link.served_now(&api);
    link.ensure_current(&config);
    if super::grants::peer(&config, &sender.0).is_none() {
        return not_found();
    }
    let Some(_wait) = link.inner.waits.acquire(&sender.0) else {
        link.refused(&sender.0, "busy", None);
        let mut r = refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "too many waits at once for this peer",
        );
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return r;
    };
    let wait = Duration::from_secs(query.wait.unwrap_or(WAIT_DEFAULT_S).min(WAIT_MAX_S));
    let gens = link.generations();
    let epg_moved = || {
        query
            .epg
            .as_deref()
            .is_some_and(|r| r != link.epg_revision(&api))
    };
    let delta = await_changes(gens, &sender.0, query.cursor.unwrap_or(0), wait, &epg_moved).await;
    let epg = link.epg_revision(&api);
    Json(answer(delta, gens.catalogue_generation(&sender.0), epg)).into_response()
}

/// Waits up to `wait` for a change `peer` may be told about after `cursor`: returns at once
/// with a `reset`, with changes, with `more`, or when `epg_moved` says so; else after `wait`
/// with an empty answer and the current cursor.
pub(crate) async fn await_changes(
    gens: &Generations,
    peer: &str,
    cursor: u64,
    wait: Duration,
    epg_moved: &(dyn Fn() -> bool + Send + Sync),
) -> Delta {
    let deadline = tokio::time::Instant::now() + wait;
    let mut woken = gens.subscribe();
    loop {
        // Mark the cursor seen first, so a change after the read below wakes the next wait.
        woken.borrow_and_update();
        let delta = gens.changes(peer, cursor, PAGE_MAX);
        let ready = delta.reset || delta.more || !delta.streams.is_empty() || epg_moved();
        if ready || wait.is_zero() {
            return delta;
        }
        match tokio::time::timeout_at(deadline, woken.changed()).await {
            Ok(Ok(())) => {}
            // Time is up (or the registry is gone): an empty answer with the current cursor.
            Ok(Err(_)) | Err(_) => return gens.changes(peer, cursor, PAGE_MAX),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::link::descriptor::DynamicFacts;
    use crate::link::generation::testing::{PEER_A, PEER_B, config, observe, up};

    const NEVER: &(dyn Fn() -> bool + Send + Sync) = &|| false;

    fn started() -> (Arc<Generations>, Arc<gammity_config::model::Config>) {
        let g = Arc::new(Generations::new(1_000));
        let c = config(4, &format!("{PEER_A},{PEER_B}"));
        g.apply(&c, observe(&c, up(1)), Instant::now());
        (g, c)
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_change_is_answered_at_once() {
        let (g, c) = started();
        let before = g.cursor();
        g.apply(&c, observe(&c, |_| DynamicFacts::default()), Instant::now());
        let t0 = tokio::time::Instant::now();
        let d = await_changes(&g, "a", before, Duration::from_secs(25), NEVER).await;
        assert_eq!(d.streams.len(), 4);
        assert_eq!(t0.elapsed(), Duration::ZERO, "no waiting");
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_change_the_answer_comes_after_the_wait() {
        let (g, _) = started();
        let t0 = tokio::time::Instant::now();
        let d = await_changes(&g, "a", g.cursor(), Duration::from_secs(25), NEVER).await;
        assert!(d.streams.is_empty() && !d.reset && !d.more);
        assert_eq!(d.cursor, g.cursor());
        assert_eq!(t0.elapsed(), Duration::from_secs(25));
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_during_the_wait_ends_it() {
        let (g, c) = started();
        let cursor = g.cursor();
        let waiter = {
            let g = Arc::clone(&g);
            tokio::spawn(async move {
                await_changes(&g, "a", cursor, Duration::from_secs(25), NEVER).await
            })
        };
        tokio::time::sleep(Duration::from_secs(3)).await;
        let t0 = tokio::time::Instant::now();
        g.apply(&c, observe(&c, |_| DynamicFacts::default()), Instant::now());
        let d = waiter.await.unwrap();
        assert_eq!(d.streams.len(), 4);
        assert_eq!(
            t0.elapsed(),
            Duration::ZERO,
            "woken by the change, not by the timer"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_cursor_is_reset_at_once() {
        let (g, _) = started();
        let t0 = tokio::time::Instant::now();
        assert!(
            await_changes(&g, "a", 0, Duration::from_secs(25), NEVER)
                .await
                .reset
        );
        assert!(
            await_changes(&g, "a", u64::MAX, Duration::from_secs(25), NEVER)
                .await
                .reset
        );
        assert_eq!(t0.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn the_changes_of_other_streams_do_not_end_the_wait() {
        let (g, c) = started();
        let cursor = g.cursor();
        // b sees category c0 (s0000 and s0003); only s0001 changes.
        let only_s0001 = |id: &str| DynamicFacts {
            on_air: id != "s0001",
            bitrate_kbps: 1,
            ..DynamicFacts::default()
        };
        let waiter = {
            let g = Arc::clone(&g);
            tokio::spawn(async move {
                await_changes(&g, "b", cursor, Duration::from_secs(10), NEVER).await
            })
        };
        tokio::time::sleep(Duration::from_secs(2)).await;
        g.apply(&c, observe(&c, only_s0001), Instant::now());
        let t0 = tokio::time::Instant::now();
        let d = waiter.await.unwrap();
        assert!(d.streams.is_empty(), "{d:?}");
        assert_eq!(
            t0.elapsed(),
            Duration::from_secs(8),
            "the wait ran to its end"
        );
        // A peer that sees the stream is told at once.
        let d = await_changes(&g, "a", cursor, Duration::from_secs(10), NEVER).await;
        assert_eq!(d.streams.len(), 1);
        assert_eq!(d.streams[0].0, "s0001");
    }

    #[tokio::test(start_paused = true)]
    async fn the_guide_revision_ends_the_wait_too() {
        let (g, _) = started();
        let t0 = tokio::time::Instant::now();
        let moved: &(dyn Fn() -> bool + Send + Sync) = &|| true;
        let d = await_changes(&g, "a", g.cursor(), Duration::from_secs(25), moved).await;
        assert!(d.streams.is_empty());
        assert_eq!(t0.elapsed(), Duration::ZERO);
    }

    #[test]
    fn a_peer_has_a_few_waits_at_a_time() {
        let waits = Waits::default();
        let guards: Vec<_> = (0..WAITS_PER_PEER)
            .map(|_| waits.acquire("edge").expect("within the limit"))
            .collect();
        assert!(waits.acquire("edge").is_none(), "one too many");
        assert!(waits.acquire("other").is_some(), "per peer");
        drop(guards);
        assert!(waits.acquire("edge").is_some(), "the waits ended");
    }

    #[test]
    fn removals_have_no_generation() {
        let a = answer(
            Delta {
                streams: vec![("a".into(), Some(3)), ("b".into(), None)],
                cursor: 9,
                ..Delta::default()
            },
            2,
            "e".into(),
        );
        let json = serde_json::to_value(&a).unwrap();
        assert_eq!(
            json["streams"][0],
            serde_json::json!({ "id": "a", "generation": 3 })
        );
        assert_eq!(
            json["streams"][1],
            serde_json::json!({ "id": "b", "removed": true })
        );
        assert!(json.get("reset").is_none() && json.get("more").is_none());
    }
}
