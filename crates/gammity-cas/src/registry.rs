//! [`CasRegistry`]: where the engine publishes the descrambling handles of every running
//! stream and the softcam service, and the API reads them (task 8.7). Only handles to counters
//! and states: never keys (CAS-AD-10).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arc_swap::ArcSwapOption;

use crate::cam::{CamInputStats, CamService};
use crate::status::{DescrambleMode, DescrambleStats};

/// The descrambling of one input of a stream.
#[derive(Debug, Clone)]
pub struct InputCas {
    /// Input id.
    pub input: String,
    /// Mode.
    pub mode: DescrambleMode,
    /// Stage counters.
    pub stats: Arc<DescrambleStats>,
    /// Softcam counters of a `cam` input.
    pub cam: Option<Arc<CamInputStats>>,
    /// Softcam ids of a `cam` input, in order of preference.
    pub cams: Vec<String>,
}

#[derive(Debug, Default)]
struct Inner {
    streams: Mutex<HashMap<String, Arc<[InputCas]>>>,
    service: ArcSwapOption<CamService>,
}

/// See the [module docs](self). Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct CasRegistry {
    inner: Arc<Inner>,
}

impl CasRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    fn streams(&self) -> MutexGuard<'_, HashMap<String, Arc<[InputCas]>>> {
        self.inner
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the descrambling inputs of `stream` (none: the stream is removed).
    pub fn set_stream(&self, stream: &str, inputs: Vec<InputCas>) {
        let mut streams = self.streams();
        if inputs.is_empty() {
            streams.remove(stream);
        } else {
            streams.insert(stream.to_owned(), Arc::from(inputs));
        }
    }

    /// Forgets `stream`.
    pub fn remove_stream(&self, stream: &str) {
        self.streams().remove(stream);
    }

    /// The descrambling inputs of `stream`.
    pub fn stream(&self, stream: &str) -> Option<Arc<[InputCas]>> {
        self.streams().get(stream).cloned()
    }

    /// Every stream with descrambling inputs, in id order.
    pub fn all(&self) -> Vec<(String, Arc<[InputCas]>)> {
        let mut all: Vec<_> = self
            .streams()
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// Sets (or clears) the softcam service.
    pub fn set_service(&self, service: Option<CamService>) {
        self.inner.service.store(service.map(Arc::new));
    }

    /// The softcam service, when the config has softcams.
    pub fn service(&self) -> Option<Arc<CamService>> {
        self.inner.service.load_full()
    }
}
