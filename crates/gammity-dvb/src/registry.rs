//! Which adapter of the config holds which frontend right now, and the last driver error each
//! frontend reported.
//!
//! The kernel lets one process open a frontend for writing; a second open fails with `EBUSY`.
//! Two adapters of one config that end up on the same frontend (a `device_path` of a
//! multi-tuner card, say) would otherwise only learn that from the kernel, without knowing who
//! holds it. Claiming the frontend here first gives the second adapter a clear "in use by
//! adapter X" and keeps it from knocking on the device at all.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

use crate::backend::DeviceRef;

/// The last error a frontend reported (a failed open, tune or status read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceError {
    /// What failed, as the adapter logged it.
    pub message: String,
    /// When.
    pub at: SystemTime,
    /// The adapter that saw it.
    pub adapter: String,
}

#[derive(Debug, Default)]
struct State {
    claims: HashMap<DeviceRef, String>,
    errors: HashMap<DeviceRef, DeviceError>,
}

/// See the [module documentation](self).
#[derive(Debug, Default)]
pub(crate) struct DeviceRegistry {
    state: Mutex<State>,
}

impl DeviceRegistry {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Claims `dev` for adapter `id`; the id of the other adapter when it holds it already.
    pub fn claim(&self, dev: DeviceRef, id: &str) -> Result<(), String> {
        let mut state = self.lock();
        match state.claims.get(&dev) {
            Some(holder) if holder != id => Err(holder.clone()),
            _ => {
                state.claims.insert(dev, id.to_owned());
                Ok(())
            }
        }
    }

    /// Gives `dev` up, if `id` holds it.
    pub fn release(&self, dev: DeviceRef, id: &str) {
        let mut state = self.lock();
        if state.claims.get(&dev).is_some_and(|holder| holder == id) {
            state.claims.remove(&dev);
        }
    }

    /// The adapter that holds `dev`.
    pub fn holder(&self, dev: DeviceRef) -> Option<String> {
        self.lock().claims.get(&dev).cloned()
    }

    /// Remembers a driver error of `dev`.
    pub fn record_error(&self, dev: DeviceRef, adapter: &str, message: String) {
        self.lock().errors.insert(
            dev,
            DeviceError {
                message,
                at: SystemTime::now(),
                adapter: adapter.to_owned(),
            },
        );
    }

    /// The last driver error of `dev`.
    pub fn last_error(&self, dev: DeviceRef) -> Option<DeviceError> {
        self.lock().errors.get(&dev).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frontend_has_one_holder() {
        let reg = DeviceRegistry::default();
        let dev = DeviceRef {
            adapter: 24,
            frontend: 0,
        };
        assert_eq!(reg.claim(dev, "dvbc-1"), Ok(()));
        // Claiming again is fine for the holder, refused for the others.
        assert_eq!(reg.claim(dev, "dvbc-1"), Ok(()));
        assert_eq!(reg.claim(dev, "dvbc-26"), Err("dvbc-1".to_owned()));
        // Only the holder can release it.
        reg.release(dev, "dvbc-26");
        assert_eq!(reg.holder(dev).as_deref(), Some("dvbc-1"));
        reg.release(dev, "dvbc-1");
        assert_eq!(reg.holder(dev), None);
        assert_eq!(reg.claim(dev, "dvbc-26"), Ok(()));
    }

    #[test]
    fn the_last_error_is_kept() {
        let reg = DeviceRegistry::default();
        let dev = DeviceRef {
            adapter: 3,
            frontend: 0,
        };
        assert_eq!(reg.last_error(dev), None);
        reg.record_error(dev, "a", "tune failed: one".to_owned());
        reg.record_error(dev, "a", "tune failed: two".to_owned());
        let e = reg.last_error(dev).unwrap();
        assert_eq!(e.message, "tune failed: two");
        assert_eq!(e.adapter, "a");
    }
}
