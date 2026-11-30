//! The standalone provider resolver (AD-72 point 6): the upstreams of a `gammity` input in
//! their configured order, skipping the ones that are unreachable, unauthorized, that do not
//! have the stream, whose descriptor says off air (unless the stream starts on demand) or
//! whose stream already passed through this server.
//!
//! The ranking itself is [`LinkState::rank`]; this type is the [`ProviderResolver`] a source
//! holds. The cluster resolver (task 15.4) replaces it where the providers are cluster nodes.

use gammity_core::{ProviderChoice, ProviderResolver};
use tokio::sync::watch;

use super::state::LinkState;

/// Ranks the upstreams named in `from` by what [`LinkState`] knows of them.
#[derive(Debug, Clone)]
pub struct StandaloneResolver {
    state: LinkState,
}

impl StandaloneResolver {
    /// A resolver over `state`.
    #[must_use]
    pub fn new(state: LinkState) -> Self {
        Self { state }
    }
}

impl ProviderResolver for StandaloneResolver {
    fn rank(&self, stream: &str, from: &[String]) -> Vec<ProviderChoice> {
        self.state.rank(stream, from)
    }

    fn changes(&self) -> watch::Receiver<u64> {
        self.state.changes()
    }
}
