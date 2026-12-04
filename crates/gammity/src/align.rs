//! The aligned streams of this node as the cluster sees them: the bridge between the stream
//! registry (the [`AlignHandle`] of every stream with `align`) and the cluster's alignment
//! ([`gammity_api::cluster::align`]).
//!
//! The engine refreshes the table after every config apply; the cluster service holds it for
//! the life of the process, so a config reload that adds, removes or changes aligned streams
//! needs nothing else. A plan from the decider goes to every stream with the plan's key.

use std::sync::{Arc, PoisonError, RwLock};

use gammity_api::cluster::align::plan::Policy;
use gammity_api::cluster::align::{AlignStreams, LocalStream};
use gammity_config::model::{AlignRetarget, EffectiveAlign};
use gammity_core::align::{AlignHandle, Schedule};

#[derive(Debug, Clone)]
struct Entry {
    stream: String,
    key: String,
    handle: AlignHandle,
    policy: Policy,
}

/// The aligned streams of this node. Cheap to share; see the module documentation.
#[derive(Debug, Default)]
pub struct AlignRegistry {
    entries: RwLock<Vec<Entry>>,
}

/// The decider's view of the policy of a stream.
#[must_use]
pub fn policy_of(align: &EffectiveAlign) -> Policy {
    Policy {
        auto: align.retarget == AlignRetarget::Auto,
        raise_after_s: align.raise_after_s,
        tolerance_ms: align.tolerance_ms,
    }
}

impl AlignRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Replaces the table: `(stream id, effective align, handle)` of every aligned stream.
    pub fn set(&self, streams: impl IntoIterator<Item = (String, EffectiveAlign, AlignHandle)>) {
        let mut entries: Vec<Entry> = streams
            .into_iter()
            .map(|(stream, align, handle)| Entry {
                policy: policy_of(&align),
                key: align.key,
                stream,
                handle,
            })
            .collect();
        entries.sort_by(|a, b| a.stream.cmp(&b.stream));
        *self.entries.write().unwrap_or_else(PoisonError::into_inner) = entries;
    }
}

impl AlignStreams for AlignRegistry {
    fn streams(&self) -> Vec<LocalStream> {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|e| LocalStream {
                key: e.key.clone(),
                stream: e.stream.clone(),
                status: e.handle.status(),
                schedule: e.handle.schedule(),
                policy: e.policy,
            })
            .collect()
    }

    fn apply(&self, key: &str, schedule: Option<Schedule>) {
        for e in self
            .entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|e| e.key == key)
        {
            e.handle.set_schedule(schedule);
        }
    }
}
