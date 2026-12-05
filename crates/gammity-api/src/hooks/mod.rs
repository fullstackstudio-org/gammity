//! Hooks (`hooks.endpoints[]`): places where gammity asks an external HTTP endpoint (or, when
//! the operator turned scripts on in the config file, a local script) for a decision or for
//! data. See docs/hooks.md and `.claude/plans/hooks.md`.
//!
//! - [`sign`]: the request signature and the hook headers, shared with the webhook exporter
//!   and the HTTP access backend.
//! - [`call`]: one hook call over a transport: slot, breaker, answer cap, counters, failure log.
//! - `http`: the HTTP transport; `exec`: the script transport.
//! - [`HookSet`]: the callers of the running config; a caller whose definition did not change
//!   is kept across config changes (with its connection pool, breaker and counters).
//! - [`binding`]: the per-binding cache, rate limit, shared call and stale rule of the cached
//!   decision hooks (`input.resolve`, `output.resolve`).
//! - `resolve`, `validate`, `epg`: the hook points `input.resolve`, `config.validate` and
//!   `epg.fetch`.
//! - `output_resolve`: `output.resolve`; `notify` and `spool`: the notify class (queue, batches,
//!   the on-disk spool); `session`: `session.events` over it. Provisioning (`source.discover`)
//!   lives in [`crate::provisioning`].
//! - `select`, `redirect`, `scte35`, `enrich`, `record`, `changed`: the round 3 hook points
//!   (`input.select`, `play.redirect`, `scte35.decide`, `alert.enrich`, `record.done`,
//!   `config.changed`), each in a file of its own.
//! - [`start_background`]: the background tasks of the hooks, started once by the binary.
//!
//! Nothing here runs on a data path, and no lock is held across an await (only the slot
//! permit is). URLs, bodies and header values are never logged or stored.

pub mod binding;
pub mod breaker;
pub mod call;
pub mod changed;
pub mod enrich;
pub mod epg;
pub mod exec;
mod http;
pub mod notify;
pub mod output_resolve;
pub mod record;
pub mod redirect;
pub mod resolve;
pub mod scte35;
pub mod select;
pub mod session;
pub(crate) mod sign;
pub mod spool;
pub mod stats;
pub mod validate;

#[cfg(test)]
mod binding_tests;
#[cfg(test)]
mod exec_tests;
#[cfg(test)]
mod output_resolve_tests;
#[cfg(test)]
mod resolve_tests;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use gammity_config::model::{Config, HookEndpoint};
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::monitoring::{AlertBus, AlertEvent};
pub use call::{
    CallOpts, DEFAULT_ANSWER_CAP, DISCOVER_ANSWER_CAP, EPG_ANSWER_CAP, HookAnswer, HookCaller,
    HookFailure, HookState, RESOLVE_SLOT_WAIT, SlotWait,
};
pub use stats::{CallResult, HookStats, LastCall, LastError, StatsSnapshot};

/// The alert bus the hooks publish `hook_failing` and `hook_recovered` on, set once the
/// monitoring manager exists. Cheap to clone; clones share the slot.
#[derive(Debug, Clone, Default)]
pub(crate) struct AlertSlot(Arc<OnceLock<AlertBus>>);

impl AlertSlot {
    fn set(&self, bus: AlertBus) {
        // A second bus is ignored: there is one per process.
        let _ = self.0.set(bus);
    }

    pub(crate) fn publish(&self, event: AlertEvent) {
        if let Some(bus) = self.0.get() {
            bus.publish(event);
        }
    }
}

/// The hook callers of the current config, rebuilt when `hooks.endpoints` changes. Callers
/// whose definition did not change are kept.
#[derive(Default)]
pub struct HookSet {
    state: Mutex<SetState>,
    alerts: AlertSlot,
    /// The script switch of the process, from the boot settings (`None`: off).
    scripts: Option<Arc<exec::Scripts>>,
    /// The state of the `input.select` tasks, for the status route.
    select: Arc<select::SelectStates>,
}

#[derive(Default)]
struct SetState {
    /// The config the map was last checked against. A `Weak` keeps the allocation, so a
    /// later config can never reuse its address.
    config: Weak<Config>,
    defs: Vec<HookEndpoint>,
    built: HashMap<String, Arc<HookCaller>>,
}

impl fmt::Debug for HookSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("HookSet")
            .field(
                "hooks",
                &state.defs.iter().map(HookEndpoint::id).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// One hook as the status page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSnapshot {
    pub id: String,
    /// `input_resolve`, `config_validate`, `epg_fetch`.
    pub kind: &'static str,
    /// `http` or `script`.
    pub transport: &'static str,
    pub enabled: bool,
    pub state: HookState,
    /// Why it is `broken`.
    pub error: Option<String>,
    pub stats: StatsSnapshot,
}

impl HookSet {
    /// A set whose script endpoints run only when `boot.enabled` (the switch of the boot
    /// settings; nothing at runtime changes it).
    #[must_use]
    pub fn new(boot: &gammity_config::model::HookScripts) -> Self {
        Self {
            scripts: exec::Scripts::from_settings(boot),
            ..Self::default()
        }
    }

    /// The script switch as this process runs it.
    #[must_use]
    pub fn scripts(&self) -> Option<&Arc<exec::Scripts>> {
        self.scripts.as_ref()
    }

    /// The state of the `input.select` task of every stream that carries the binding.
    #[must_use]
    pub fn select_states(&self) -> &Arc<select::SelectStates> {
        &self.select
    }

    /// Publishes `hook_failing` and `hook_recovered` on `bus` from now on.
    pub fn set_alerts(&self, bus: AlertBus) {
        self.alerts.set(bus);
    }

    /// Publishes `event` on the alert bus of the hooks (nothing before it is set): the
    /// `provisioning_pending` event of the provisioning runner.
    pub(crate) fn publish_alert(&self, event: AlertEvent) {
        self.alerts.publish(event);
    }

    /// The caller of hook `id` in `config`, building or rebuilding the set when the config
    /// changed. Disabled endpoints have a caller too; whoever calls decides what `enabled:
    /// false` means for its hook point.
    #[must_use]
    pub fn get(&self, config: &Arc<Config>, id: &str) -> Option<Arc<HookCaller>> {
        self.sync(config);
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .built
            .get(id)
            .cloned()
    }

    /// Brings the callers in line with `config` (also logs definitions that cannot be used).
    pub fn sync(&self, config: &Arc<Config>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let current = Arc::downgrade(config);
        if Weak::ptr_eq(&state.config, &current) {
            return;
        }
        state.config = current;
        if state.defs == config.hooks.endpoints {
            return;
        }
        let mut built = HashMap::new();
        for def in &config.hooks.endpoints {
            let caller = match state.built.get(def.id()) {
                Some(old) if old.def() == def => Arc::clone(old),
                _ => Arc::new(HookCaller::build(
                    def,
                    self.alerts.clone(),
                    self.scripts.as_ref(),
                )),
            };
            built.insert(def.id().to_owned(), caller);
        }
        state.built = built;
        state.defs.clone_from(&config.hooks.endpoints);
    }

    /// Every hook of `config`, in config order, with what it did since it was built.
    #[must_use]
    pub fn snapshot(&self, config: &Arc<Config>) -> Vec<HookSnapshot> {
        self.sync(config);
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .defs
            .iter()
            .filter_map(|def| state.built.get(def.id()))
            .map(|caller| HookSnapshot {
                id: caller.id().to_owned(),
                kind: caller.def().kind(),
                transport: caller.transport_name(),
                enabled: caller.def().enabled(),
                state: caller.state(),
                error: caller.broken(),
                stats: caller.stats().snapshot(),
            })
            .collect()
    }
}

/// Starts the background work of the hooks: the notify deliveries of the session hooks and
/// the provisioning schedule. Called once by the binary, after the alert bus is set; every
/// task ends with `cancel`.
pub fn start_background(state: &ApiState, cancel: CancellationToken) {
    state.hook_notify().start(state, cancel.child_token());
    session::start(state, cancel.child_token());
    select::start(state, cancel.child_token());
    redirect::start(state, cancel.child_token());
    scte35::start(state, cancel.child_token());
    enrich::start(state, cancel.child_token());
    record::start(state, cancel.child_token());
    changed::start(state, cancel.child_token());
    crate::provisioning::start(state, cancel);
}

/// Unix milliseconds now.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
