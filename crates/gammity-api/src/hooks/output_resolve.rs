//! `output.resolve`: the address and credentials of a push output at connect time, asked from
//! an `output_resolve` endpoint over the shared per-binding logic of [`super::binding`]
//! (rounds 2 and 3 of the hooks plan, "output.resolve"; AD-H18, AD-H19).
//!
//! Filled in by the `output.resolve` task: the resolver implements the core
//! `OutputResolver` trait; the API state already holds it.

use std::sync::Arc;

use gammity_config::ConfigStore;

use super::HookSet;

/// The resolver of the `output_resolve` hooks of the running config.
pub struct HookOutputResolver {
    #[allow(dead_code, reason = "used once output.resolve is implemented")]
    store: ConfigStore,
    #[allow(dead_code, reason = "used once output.resolve is implemented")]
    hooks: Arc<HookSet>,
}

impl std::fmt::Debug for HookOutputResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookOutputResolver").finish_non_exhaustive()
    }
}

impl HookOutputResolver {
    /// A resolver over the hooks of `store`'s running config.
    #[must_use]
    pub fn new(store: ConfigStore, hooks: Arc<HookSet>) -> Self {
        Self { store, hooks }
    }
}
