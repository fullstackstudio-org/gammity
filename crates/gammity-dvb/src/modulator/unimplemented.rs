//! A backend for a modulator family whose interface is not implemented: it only exists so the
//! configuration (`backend: "hides"` or `"tbs"`) is accepted and the output reports why it
//! cannot run.

use super::{ModulatorBackend, ModulatorDevice, ModulatorError, ModulatorParams};

/// Reports every attempt to open the device as [`ModulatorError::NotSupported`].
#[derive(Debug, Clone)]
pub struct UnimplementedBackend {
    name: &'static str,
    reason: &'static str,
}

impl UnimplementedBackend {
    /// A backend called `name` that cannot be opened because of `reason`.
    #[must_use]
    pub fn new(name: &'static str, reason: &'static str) -> Self {
        Self { name, reason }
    }
}

impl ModulatorBackend for UnimplementedBackend {
    fn name(&self) -> &'static str {
        self.name
    }

    fn open(&self, _params: &ModulatorParams) -> Result<Box<dyn ModulatorDevice>, ModulatorError> {
        Err(ModulatorError::NotSupported(self.reason.to_owned()))
    }
}
