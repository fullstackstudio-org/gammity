//! The per-binding logic of the cached decision hooks (AD-H17 of the hooks plan, rounds 2 and
//! 3): one implementation for `input.resolve` and `output.resolve`, so neither hook point
//! brings its own cache, rate limit or retry code.
//!
//! A *binding* is one place in the config that asks a hook (a hook, a stream and an input or
//! output, with its configured address and params); its key is chosen by the hook point.
//! Per binding:
//!
//! - **Cache**: a good answer is used while its time-to-live lasts. A request whose
//!   [`Ask::skips_cache`] is set always asks.
//! - **Rate limit**: at most one call per binding per [`RATE_LIMIT`]; a request inside that
//!   time gets the last outcome (unless [`Ask::skips_rate_limit`]).
//! - **Shared call**: concurrent requests of one binding share one call. When the request that
//!   makes the call goes away mid-call (its future is dropped), the call is cleared and a
//!   waiting request asks itself.
//! - **Stale**: when a call fails, the last good answer is used while it is younger than its
//!   time-to-live plus [`Policy::max_stale`], unless the request is [`Ask::rejected`];
//!   otherwise [`Policy::on_error`] decides (`fail`: unavailable; `configured`: the configured
//!   address).
//! - **Rejected**: a rejected request forgets the cached answer and the last outcome first, so
//!   a refused target is never handed out again (not cached, not rate limited, not stale).
//! - **Another caller**: a rebuilt [`HookCaller`] (a changed definition) starts empty.
//! - **Pruning**: when the running config changes, the bindings that left both the file config
//!   and the effective config are dropped.
//!
//! No lock is held across an await.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use gammity_config::ConfigStore;
use gammity_config::model::{Config, ResolveOnError};
use gammity_core::TargetOrigin;
use tokio::sync::watch;
use tokio::time::Instant;

use super::HookCaller;

/// At most one call per binding in this time.
pub const RATE_LIMIT: Duration = Duration::from_secs(1);

/// What a binding hands out: a checked answer of the hook point.
pub(crate) trait BindingTarget: Clone + Send + Sync + 'static {
    /// Marks where this copy comes from (a call, the cache, a stale answer).
    fn set_origin(&mut self, origin: TargetOrigin);
}

/// What a request gets.
#[derive(Debug)]
pub(crate) enum Outcome<T> {
    /// A target of the hook (fresh, cached or stale: see its origin).
    Resolved(Arc<T>),
    /// Use the configured target (no opinion, disabled hook, `on_error: configured`).
    Configured,
    /// No target: the hook refused or failed and nothing else may be used.
    Unavailable { reason: String },
}

// Not derived: `T` itself need not be `Clone` behind the `Arc`.
impl<T> Clone for Outcome<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Resolved(t) => Self::Resolved(Arc::clone(t)),
            Self::Configured => Self::Configured,
            Self::Unavailable { reason } => Self::Unavailable {
                reason: reason.clone(),
            },
        }
    }
}

/// How a request treats the cache, the rate limit and the stale rule (from its reason).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Ask {
    /// Ask the hook even when a fresh answer is cached.
    pub skips_cache: bool,
    /// Ask the hook even within [`RATE_LIMIT`] of the last call.
    pub skips_rate_limit: bool,
    /// The last target was refused by the other side: forget it first, never serve it stale.
    pub rejected: bool,
}

/// The failure policy of the endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    /// How long past its time-to-live a good answer may stand in for a failed call.
    pub max_stale: Duration,
    /// What a failure gives when no good answer may stand in.
    pub on_error: ResolveOnError,
}

/// What one call of the hook gave, as the hook point judged it.
#[derive(Debug)]
pub(crate) enum CallAnswer<T> {
    /// A usable answer (origin [`TargetOrigin::Fresh`]) and how long it is fresh (zero: not
    /// cached, but it may still stand in within `max_stale`).
    Target { target: T, ttl: Duration },
    /// `204`, empty or `{}`: the configured target.
    NoOpinion,
    /// An explicit refusal: unavailable, never replaced by a stale answer.
    Refused { reason: String },
    /// A failure (transport, timeout, breaker, an answer that fails the checks): a stale
    /// answer or the failure policy.
    Failed { reason: String },
}

/// The bindings of one hook point.
pub(crate) struct BindingTable<T> {
    store: ConfigStore,
    /// Whether the binding with this key is still in this config.
    keep: fn(&Config, &str) -> bool,
    bindings: Mutex<Bindings<T>>,
}

struct Bindings<T> {
    /// The config the entries were last pruned against.
    config: Weak<Config>,
    map: HashMap<String, Arc<Binding<T>>>,
}

struct Binding<T> {
    state: Mutex<BindingState<T>>,
}

struct BindingState<T> {
    /// The caller the cache belongs to: a rebuilt caller (changed definition) starts empty.
    caller: Weak<HookCaller>,
    /// The last good answer and when it stops being fresh.
    good: Option<Good<T>>,
    /// The last call: when, and what it gave.
    last: Option<(Instant, Outcome<T>)>,
    /// A call in flight; other requests wait for its outcome.
    flight: Option<watch::Receiver<Option<Outcome<T>>>>,
}

impl<T> Default for BindingState<T> {
    fn default() -> Self {
        Self {
            caller: Weak::new(),
            good: None,
            last: None,
            flight: None,
        }
    }
}

struct Good<T> {
    target: Arc<T>,
    /// Fresh until (equal to the time of the call when the answer is not cacheable).
    fresh_until: Instant,
}

impl<T> Clone for Good<T> {
    fn clone(&self) -> Self {
        Self {
            target: Arc::clone(&self.target),
            fresh_until: self.fresh_until,
        }
    }
}

impl<T> std::fmt::Debug for BindingTable<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the keys: they hold configured addresses and params.
        f.debug_struct("BindingTable").finish_non_exhaustive()
    }
}

enum Step<T> {
    Done(Outcome<T>),
    Wait(watch::Receiver<Option<Outcome<T>>>),
    Call(watch::Sender<Option<Outcome<T>>>),
}

impl<T: BindingTarget> BindingTable<T> {
    /// The bindings of a hook point over `store`'s configs; `keep` says whether a binding key
    /// still names a binding of a config (asked for the file and the effective config).
    pub(crate) fn new(store: ConfigStore, keep: fn(&Config, &str) -> bool) -> Self {
        Self {
            store,
            keep,
            bindings: Mutex::new(Bindings {
                config: Weak::new(),
                map: HashMap::new(),
            }),
        }
    }

    /// The binding `key`, dropping the bindings that left the config when `config` is not the
    /// one the table was last pruned against.
    fn binding(&self, config: &Arc<Config>, key: String) -> Arc<Binding<T>> {
        let mut bindings = self.bindings.lock().unwrap_or_else(PoisonError::into_inner);
        let current = Arc::downgrade(config);
        if !Weak::ptr_eq(&bindings.config, &current) {
            bindings.config = current;
            let effective = self.store.effective();
            let keep = self.keep;
            bindings
                .map
                .retain(|key, _| keep(&effective, key) || keep(config, key));
        }
        Arc::clone(bindings.map.entry(key).or_insert_with(|| {
            Arc::new(Binding {
                state: Mutex::new(BindingState::default()),
            })
        }))
    }

    /// The outcome of the binding `key` for a request: from the cache, the last call, a call
    /// in flight, or a new call made with `call`. `config` is the running config, `caller` the
    /// (enabled) hook of the binding.
    pub(crate) async fn decide<F, Fut>(
        &self,
        config: &Arc<Config>,
        caller: &Arc<HookCaller>,
        key: String,
        ask: Ask,
        policy: Policy,
        call: F,
    ) -> Outcome<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = CallAnswer<T>>,
    {
        let binding = self.binding(config, key);
        let mut call = Some(call);
        loop {
            let step = {
                let mut state = binding.state.lock().unwrap_or_else(PoisonError::into_inner);
                if !Weak::ptr_eq(&state.caller, &Arc::downgrade(caller)) {
                    *state = BindingState {
                        caller: Arc::downgrade(caller),
                        ..BindingState::default()
                    };
                }
                // The target was refused: neither the cache, nor the rate limit, nor a stale
                // answer may hand it out again.
                if ask.rejected {
                    state.good = None;
                    state.last = None;
                }
                let now = Instant::now();
                if !ask.skips_cache
                    && let Some(good) = &state.good
                    && now < good.fresh_until
                {
                    caller.stats().note_cache_hit();
                    let mut target = (*good.target).clone();
                    target.set_origin(TargetOrigin::Cached);
                    Step::Done(Outcome::Resolved(Arc::new(target)))
                } else if let Some(rx) = &state.flight {
                    Step::Wait(rx.clone())
                } else if !ask.skips_rate_limit
                    && let Some((at, outcome)) = &state.last
                    && now.duration_since(*at) < RATE_LIMIT
                {
                    Step::Done(outcome.clone())
                } else {
                    let (tx, rx) = watch::channel(None);
                    state.flight = Some(rx);
                    Step::Call(tx)
                }
            };
            match step {
                Step::Done(outcome) => return outcome,
                Step::Call(tx) => {
                    // A request makes at most one call: it returns right after.
                    let Some(call) = call.take() else {
                        return Outcome::Unavailable {
                            reason: "internal error: a second call for one request".to_owned(),
                        };
                    };
                    // Clears the flight should this future be dropped mid-call.
                    let mut flight = FlightGuard {
                        binding: &binding,
                        armed: true,
                    };
                    let answer = call().await;
                    flight.armed = false;
                    let outcome = Self::settle(&binding, caller, ask, policy, answer);
                    let _ = tx.send(Some(outcome.clone()));
                    return outcome;
                }
                Step::Wait(mut rx) => {
                    // The call of another request; when its owner went away, ask ourselves.
                    if let Ok(outcome) = rx.wait_for(Option::is_some).await
                        && let Some(outcome) = outcome.clone()
                    {
                        return outcome;
                    }
                }
            }
        }
    }

    /// What `answer` means for the request that made the call; records the good answer and
    /// the last outcome and ends the flight.
    fn settle(
        binding: &Binding<T>,
        caller: &HookCaller,
        ask: Ask,
        policy: Policy,
        answer: CallAnswer<T>,
    ) -> Outcome<T> {
        let mut state = binding.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let outcome = match answer {
            CallAnswer::Target { target, ttl } => {
                let target = Arc::new(target);
                state.good = Some(Good {
                    target: Arc::clone(&target),
                    fresh_until: now + ttl,
                });
                Outcome::Resolved(target)
            }
            CallAnswer::NoOpinion => Outcome::Configured,
            CallAnswer::Refused { reason } => Outcome::Unavailable { reason },
            CallAnswer::Failed { reason } => {
                // A failure: an old answer, else the failure policy.
                let stale = if ask.rejected {
                    None
                } else {
                    state
                        .good
                        .as_ref()
                        .filter(|good| now < good.fresh_until + policy.max_stale)
                        .map(|good| Arc::clone(&good.target))
                };
                if let Some(old) = stale {
                    caller.stats().note_stale();
                    let mut target = (*old).clone();
                    target.set_origin(TargetOrigin::Stale);
                    Outcome::Resolved(Arc::new(target))
                } else {
                    match policy.on_error {
                        ResolveOnError::Fail => Outcome::Unavailable { reason },
                        ResolveOnError::Configured => Outcome::Configured,
                    }
                }
            }
        };
        state.flight = None;
        state.last = Some((now, outcome.clone()));
        outcome
    }

    /// The keys of the bindings the table holds (tests).
    #[cfg(test)]
    pub(crate) fn keys(&self) -> Vec<String> {
        let bindings = self.bindings.lock().unwrap_or_else(PoisonError::into_inner);
        let mut keys: Vec<String> = bindings.map.keys().cloned().collect();
        keys.sort();
        keys
    }
}

/// Clears the call in flight of a binding when the calling request goes away.
struct FlightGuard<'a, T> {
    binding: &'a Binding<T>,
    armed: bool,
}

impl<T> Drop for FlightGuard<'_, T> {
    fn drop(&mut self) {
        if self.armed {
            self.binding
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .flight = None;
        }
    }
}
