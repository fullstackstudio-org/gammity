//! Tests of [`BindingTable`] on its own: a fake call stands in for the hook, and tokio's
//! paused clock for the time.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gammity_config::ConfigStore;
use gammity_config::model::{Config, HookEndpoint, ResolveOnError};
use gammity_core::TargetOrigin;
use serde_json::json;

use super::binding::{Ask, BindingTable, BindingTarget, CallAnswer, Outcome, Policy, RATE_LIMIT};
use super::{AlertSlot, HookCaller};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    n: usize,
    origin: TargetOrigin,
}

impl BindingTarget for Target {
    fn set_origin(&mut self, origin: TargetOrigin) {
        self.origin = origin;
    }
}

/// A binding key is kept while the config has a stream of that id.
fn keep(config: &Config, key: &str) -> bool {
    config.stream(key).is_some()
}

struct Setup {
    dir: std::path::PathBuf,
    store: ConfigStore,
    table: BindingTable<Target>,
    caller: Arc<HookCaller>,
    calls: Arc<AtomicUsize>,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn config_with(streams: &[&str]) -> String {
    let streams: Vec<_> = streams
        .iter()
        .map(|id| {
            json!({ "id": id, "inputs": [
                { "type": "hls", "id": "main", "url": format!("https://origin.example.net/{id}.m3u8") }
            ] })
        })
        .collect();
    json!({ "version": 1, "streams": streams }).to_string()
}

fn setup(tag: &str) -> Setup {
    let dir = std::env::temp_dir().join(format!("gammity-binding-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gammity.json");
    std::fs::write(&path, config_with(&["a", "b"])).unwrap();
    let store = ConfigStore::open(&path).unwrap();
    caller_setup(dir, store)
}

fn caller_setup(dir: std::path::PathBuf, store: ConfigStore) -> Setup {
    Setup {
        dir,
        table: BindingTable::new(store.clone(), keep),
        store,
        caller: new_caller(),
        calls: Arc::new(AtomicUsize::new(0)),
    }
}

fn new_caller() -> Arc<HookCaller> {
    let def: HookEndpoint = serde_json::from_value(
        json!({ "type": "input_resolve", "id": "p", "url": "http://hook.example.net/" }),
    )
    .unwrap();
    Arc::new(HookCaller::build(&def, AlertSlot::default(), None))
}

const NORMAL: Ask = Ask {
    skips_cache: false,
    skips_rate_limit: false,
    rejected: false,
};
const REJECTED: Ask = Ask {
    skips_cache: true,
    skips_rate_limit: false,
    rejected: true,
};

fn policy(max_stale_s: u64, on_error: ResolveOnError) -> Policy {
    Policy {
        max_stale: Duration::from_secs(max_stale_s),
        on_error,
    }
}

fn fail() -> Policy {
    policy(30, ResolveOnError::Fail)
}

impl Setup {
    /// One request of binding `key` whose call (if made) gives `answer` (with the number of
    /// the call as the target).
    async fn ask(&self, key: &str, ask: Ask, policy: Policy, answer: Answer) -> Outcome<Target> {
        let config = self.store.config();
        let calls = Arc::clone(&self.calls);
        self.table
            .decide(
                &config,
                &self.caller,
                key.to_owned(),
                ask,
                policy,
                || async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    match answer {
                        Answer::Good(ttl_s) => CallAnswer::Target {
                            target: Target {
                                n,
                                origin: TargetOrigin::Fresh,
                            },
                            ttl: Duration::from_secs(ttl_s),
                        },
                        Answer::Fail => CallAnswer::Failed {
                            reason: "down".to_owned(),
                        },
                        Answer::Refuse => CallAnswer::Refused {
                            reason: "no".to_owned(),
                        },
                        Answer::NoOpinion => CallAnswer::NoOpinion,
                    }
                },
            )
            .await
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy)]
enum Answer {
    Good(u64),
    Fail,
    Refuse,
    NoOpinion,
}

fn target(outcome: &Outcome<Target>) -> (usize, TargetOrigin) {
    match outcome {
        Outcome::Resolved(t) => (t.n, t.origin),
        other => panic!("expected a target, got {other:?}"),
    }
}

fn is_unavailable(outcome: &Outcome<Target>) -> bool {
    matches!(outcome, Outcome::Unavailable { .. })
}

#[tokio::test(start_paused = true)]
async fn a_cached_answer_is_served_until_it_expires() {
    let s = setup("hit");
    let first = s.ask("a", NORMAL, fail(), Answer::Good(10)).await;
    assert_eq!(target(&first), (1, TargetOrigin::Fresh));
    tokio::time::advance(Duration::from_secs(5)).await;
    let hit = s.ask("a", NORMAL, fail(), Answer::Good(10)).await;
    assert_eq!(target(&hit), (1, TargetOrigin::Cached));
    assert_eq!(s.calls(), 1);
    assert_eq!(s.caller.stats().snapshot().cache_hits, 1);
    // Another binding has a cache of its own.
    let other = s.ask("b", NORMAL, fail(), Answer::Good(10)).await;
    assert_eq!(target(&other), (2, TargetOrigin::Fresh));
    // Expired: asked again.
    tokio::time::advance(Duration::from_secs(5)).await;
    let again = s.ask("a", NORMAL, fail(), Answer::Good(10)).await;
    assert_eq!(target(&again), (3, TargetOrigin::Fresh));
    // A request that skips the cache asks (past the rate limit).
    tokio::time::advance(RATE_LIMIT).await;
    let skip = Ask {
        skips_cache: true,
        ..NORMAL
    };
    let fresh = s.ask("a", skip, fail(), Answer::Good(10)).await;
    assert_eq!(target(&fresh), (4, TargetOrigin::Fresh));
}

#[tokio::test(start_paused = true)]
async fn one_call_per_binding_per_second() {
    let s = setup("rate");
    // Not cacheable, so only the rate limit stands between two calls.
    assert!(is_unavailable(
        &s.ask("a", NORMAL, fail(), Answer::Fail).await
    ));
    assert!(is_unavailable(
        &s.ask("a", NORMAL, fail(), Answer::Good(0)).await
    ));
    assert_eq!(s.calls(), 1, "the second request got the last outcome");
    // A request that skips the rate limit asks at once.
    let probe = Ask {
        skips_cache: true,
        skips_rate_limit: true,
        rejected: false,
    };
    assert_eq!(
        target(&s.ask("a", probe, fail(), Answer::Good(0)).await),
        (2, TargetOrigin::Fresh)
    );
    tokio::time::advance(RATE_LIMIT).await;
    assert_eq!(
        target(&s.ask("a", NORMAL, fail(), Answer::Good(0)).await),
        (3, TargetOrigin::Fresh)
    );
}

#[tokio::test(start_paused = true)]
async fn concurrent_requests_share_one_call() {
    let s = Arc::new(setup("shared"));
    let (release, wait) = tokio::sync::watch::channel(false);
    let first = {
        let s = Arc::clone(&s);
        let mut wait = wait.clone();
        tokio::spawn(async move {
            let config = s.store.config();
            let calls = Arc::clone(&s.calls);
            s.table
                .decide(
                    &config,
                    &s.caller,
                    "a".into(),
                    NORMAL,
                    fail(),
                    || async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = wait.wait_for(|go| *go).await;
                        CallAnswer::Target {
                            target: Target {
                                n,
                                origin: TargetOrigin::Fresh,
                            },
                            ttl: Duration::ZERO,
                        }
                    },
                )
                .await
        })
    };
    tokio::task::yield_now().await;
    let others: Vec<_> = (0..3)
        .map(|_| {
            let s = Arc::clone(&s);
            tokio::spawn(async move { s.ask("a", NORMAL, fail(), Answer::Good(0)).await })
        })
        .collect();
    tokio::task::yield_now().await;
    release.send(true).unwrap();
    assert_eq!(target(&first.await.unwrap()), (1, TargetOrigin::Fresh));
    for other in others {
        assert_eq!(target(&other.await.unwrap()), (1, TargetOrigin::Fresh));
    }
    assert_eq!(s.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_caller_lets_a_waiting_request_ask_itself() {
    let s = Arc::new(setup("dropped"));
    let stuck = {
        let s = Arc::clone(&s);
        tokio::spawn(async move {
            let config = s.store.config();
            s.table
                .decide(&config, &s.caller, "a".into(), NORMAL, fail(), || {
                    std::future::pending::<CallAnswer<Target>>()
                })
                .await
        })
    };
    tokio::task::yield_now().await;
    let waiter = {
        let s = Arc::clone(&s);
        tokio::spawn(async move { s.ask("a", NORMAL, fail(), Answer::Good(0)).await })
    };
    tokio::task::yield_now().await;
    assert!(
        !waiter.is_finished(),
        "the request waits for the call in flight"
    );
    stuck.abort();
    let outcome = waiter.await.unwrap();
    assert_eq!(target(&outcome), (1, TargetOrigin::Fresh));
    assert_eq!(s.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failure_serves_the_old_answer_within_max_stale_only() {
    let s = setup("stale");
    let p = policy(30, ResolveOnError::Fail);
    assert_eq!(
        target(&s.ask("a", NORMAL, p, Answer::Good(5)).await),
        (1, TargetOrigin::Fresh)
    );
    // Past the TTL, inside TTL + max_stale.
    tokio::time::advance(Duration::from_secs(6)).await;
    assert_eq!(
        target(&s.ask("a", NORMAL, p, Answer::Fail).await),
        (1, TargetOrigin::Stale)
    );
    assert_eq!(s.caller.stats().snapshot().stale_served, 1);
    // Still inside: 34 s after the answer.
    tokio::time::advance(Duration::from_secs(28)).await;
    assert_eq!(
        target(&s.ask("a", NORMAL, p, Answer::Fail).await),
        (1, TargetOrigin::Stale)
    );
    // Beyond TTL + max_stale (35 s): the failure policy.
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(is_unavailable(&s.ask("a", NORMAL, p, Answer::Fail).await));
    tokio::time::advance(RATE_LIMIT).await;
    let configured = policy(30, ResolveOnError::Configured);
    assert!(matches!(
        s.ask("a", NORMAL, configured, Answer::Fail).await,
        Outcome::Configured
    ));
    // A refusal is never replaced by a stale answer; no opinion is the configured target.
    tokio::time::advance(RATE_LIMIT).await;
    assert_eq!(
        target(&s.ask("a", NORMAL, p, Answer::Good(0)).await),
        (6, TargetOrigin::Fresh)
    );
    tokio::time::advance(RATE_LIMIT).await;
    assert!(is_unavailable(&s.ask("a", NORMAL, p, Answer::Refuse).await));
    tokio::time::advance(RATE_LIMIT).await;
    assert!(matches!(
        s.ask("a", NORMAL, p, Answer::NoOpinion).await,
        Outcome::Configured
    ));
}

#[tokio::test(start_paused = true)]
async fn a_rejected_target_is_forgotten() {
    let s = setup("rejected");
    let p = policy(300, ResolveOnError::Fail);
    assert_eq!(
        target(&s.ask("a", NORMAL, p, Answer::Good(60)).await),
        (1, TargetOrigin::Fresh)
    );
    // Rejected within the rate limit and the TTL: asked anyway, and a failure is not
    // covered by the refused answer.
    assert!(is_unavailable(&s.ask("a", REJECTED, p, Answer::Fail).await));
    assert_eq!(s.calls(), 2);
    // The cache is gone too: the next request does not get the refused target.
    tokio::time::advance(RATE_LIMIT).await;
    assert!(is_unavailable(&s.ask("a", NORMAL, p, Answer::Fail).await));
    assert_eq!(s.calls(), 3);
    // A rejected request that succeeds gives the new answer, which is cached again.
    assert_eq!(
        target(&s.ask("a", REJECTED, p, Answer::Good(60)).await),
        (4, TargetOrigin::Fresh)
    );
    assert_eq!(
        target(&s.ask("a", NORMAL, p, Answer::Good(60)).await),
        (4, TargetOrigin::Cached)
    );
}

#[tokio::test(start_paused = true)]
async fn a_rebuilt_caller_starts_empty() {
    let mut s = setup("caller");
    assert_eq!(
        target(&s.ask("a", NORMAL, fail(), Answer::Good(60)).await),
        (1, TargetOrigin::Fresh)
    );
    s.caller = new_caller();
    assert_eq!(
        target(&s.ask("a", NORMAL, fail(), Answer::Good(60)).await),
        (2, TargetOrigin::Fresh)
    );
}

#[tokio::test(start_paused = true)]
async fn bindings_that_left_the_config_are_pruned() {
    let s = setup("prune");
    s.ask("a", NORMAL, fail(), Answer::Good(60)).await;
    s.ask("b", NORMAL, fail(), Answer::Good(60)).await;
    // Pruning runs when the config changes; this key was never configured.
    s.ask("gone", NORMAL, fail(), Answer::Good(60)).await;
    assert_eq!(s.table.keys(), ["a", "b", "gone"]);
    std::fs::write(s.dir.join("gammity.json"), config_with(&["a"])).unwrap();
    assert!(matches!(
        s.store.reload(),
        gammity_config::ReloadOutcome::Changed { .. }
    ));
    // The kept binding keeps its cache.
    assert_eq!(
        target(&s.ask("a", NORMAL, fail(), Answer::Good(60)).await),
        (1, TargetOrigin::Cached)
    );
    assert_eq!(s.table.keys(), ["a"]);
}
