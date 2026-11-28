//! [`DvbSourceFactory`] and [`DvbSource`]: the thin bridge between the
//! [`SourceRegistry`](gammity_core::SourceRegistry) and an adapter (DVB-AD-2).
//!
//! The key is `dvb://<adapter-id>`, without tuning parameters: every stream input of one
//! adapter shares one source, and a retune does not change the key. While it runs, the source
//! hands its bus, demand and stats to the adapter ("attach") and mirrors the adapter state as
//! its [`SourceStatus`]; no lock is no error (the registry would restart it for nothing):
//! `Connecting` while tuning, `Running` when locked, `Failed` while there is no lock or no
//! device. It only returns an error when the adapter does not exist or is removed.

use std::sync::Arc;

use async_trait::async_trait;
use gammity_core::{Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus};

use crate::{adapter::Shared, manager::ManagerInner, status::AdapterStatus, tune::AdapterState};

/// The source key of adapter `id`.
#[must_use]
pub fn source_key(id: &str) -> SourceKey {
    SourceKey::public(format!("dvb://{id}"))
}

/// The source status that mirrors an adapter status.
#[must_use]
pub fn source_status(status: &AdapterStatus) -> SourceStatus {
    let reason = |default: &str| status.error.clone().unwrap_or_else(|| default.to_owned());
    match status.state {
        AdapterState::Locked => SourceStatus::Running,
        AdapterState::Tuning | AdapterState::Scanning => SourceStatus::Connecting,
        AdapterState::NoLock => SourceStatus::Failed {
            reason: reason("no lock"),
        },
        AdapterState::NoDevice => SourceStatus::Failed {
            reason: reason("device not found"),
        },
        AdapterState::Error => SourceStatus::Failed {
            reason: reason("adapter error"),
        },
        AdapterState::Disabled => SourceStatus::Failed {
            reason: "adapter disabled".to_owned(),
        },
    }
}

/// Creates the source of one adapter.
pub struct DvbSourceFactory {
    manager: Arc<ManagerInner>,
    adapter: String,
    key: SourceKey,
}

impl std::fmt::Debug for DvbSourceFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DvbSourceFactory")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl DvbSourceFactory {
    pub(crate) fn new(manager: Arc<ManagerInner>, adapter: &str) -> Self {
        Self {
            manager,
            adapter: adapter.to_owned(),
            key: source_key(adapter),
        }
    }
}

impl SourceFactory for DvbSourceFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(DvbSource {
            manager: Arc::clone(&self.manager),
            adapter: self.adapter.clone(),
        }))
    }
}

/// The source of one adapter. See the [module documentation](self).
pub struct DvbSource {
    manager: Arc<ManagerInner>,
    adapter: String,
}

impl std::fmt::Debug for DvbSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DvbSource")
            .field("adapter", &self.adapter)
            .finish_non_exhaustive()
    }
}

/// Detaches on drop, also when the source task is aborted.
struct Detach {
    shared: Arc<Shared>,
    id: u64,
}

impl Drop for Detach {
    fn drop(&mut self) {
        self.shared.detach(self.id);
    }
}

#[async_trait]
impl Source for DvbSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let Some(shared) = self.manager.shared(&self.adapter) else {
            return Err(SourceError::Other(format!(
                "adapter {} is not running",
                self.adapter
            )));
        };
        let mut status = shared.status.subscribe();
        let id = shared.attach(ctx.bus.clone(), ctx.demand.clone(), Arc::clone(&ctx.stats));
        let _detach = Detach {
            shared: Arc::clone(&shared),
            id,
        };
        loop {
            ctx.set_status(source_status(&status.borrow_and_update()));
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return Ok(()),
                () = shared.stopped.cancelled() => {
                    return Err(SourceError::Other(format!("adapter {} was removed", self.adapter)));
                }
                changed = status.changed() => {
                    if changed.is_err() {
                        return Err(SourceError::Other(format!("adapter {} stopped", self.adapter)));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_carry_only_the_adapter_id() {
        assert_eq!(source_key("a1").as_str(), "dvb://a1");
        assert_eq!(source_key("a1").to_string(), "dvb://a1");
    }

    #[test]
    fn states_map_to_source_states() {
        let mut s = AdapterStatus::starting("a1");
        assert_eq!(source_status(&s), SourceStatus::Connecting);
        s.state = AdapterState::Locked;
        assert_eq!(source_status(&s), SourceStatus::Running);
        s.state = AdapterState::NoLock;
        s.error = Some("lock lost".to_owned());
        assert_eq!(
            source_status(&s),
            SourceStatus::Failed {
                reason: "lock lost".to_owned()
            }
        );
        s.state = AdapterState::NoDevice;
        s.error = None;
        assert_eq!(
            source_status(&s),
            SourceStatus::Failed {
                reason: "device not found".to_owned()
            }
        );
    }
}
