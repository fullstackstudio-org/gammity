//! EPG wiring: the [`EpgManager`] that keeps the EPG sources of the config loaded.
//!
//! It lives next to the [`Engine`](crate::engine::Engine), not inside it: sources have their
//! own lifecycle (they load and refresh without touching any stream), and a config reload
//! reaches them through [`apply`], which reloads only the sources whose settings changed.
//! The store the manager fills is what the API serves (`/api/v1/epg/...`) and what the EIT
//! generator and the XMLTV exports will read.

use gammity_config::Config;
use gammity_epg::{EpgManager, EpgStore};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Creates the manager with an empty store. Source tasks run on `tracker` and stop with
/// `cancel`.
#[must_use]
pub fn start(tracker: &TaskTracker, cancel: &CancellationToken) -> EpgManager {
    EpgManager::new(EpgStore::new(), tracker.clone(), cancel.child_token())
}

/// Brings the EPG sources in line with `config`. Call it inside the runtime, after every
/// config change that reaches the engine.
pub fn apply(epg: &EpgManager, config: &Config) {
    epg.apply(config);
}
