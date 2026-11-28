//! [`CasRegistry`]: where the engine publishes the descrambling handles of every running
//! stream, the Simulcrypt scrambling of streams, the softcam service and the Simulcrypt
//! service, and the API reads them (task 8.7). Only handles to counters and states: never keys
//! (CAS-AD-10).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arc_swap::ArcSwapOption;

use crate::cam::{CamInputStats, CamService};
use crate::scramble::{ScrambleStats, SimulcryptService};
use crate::status::{DescrambleMode, DescrambleStats};

/// The Simulcrypt scrambling of one stream.
#[derive(Debug, Clone)]
pub struct StreamScramble {
    /// Timeline and packet counters.
    pub stats: Arc<ScrambleStats>,
    /// Per CA system: id, ECM PID and EMM PID.
    pub cas: Vec<(String, u16, Option<u16>)>,
}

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
    scrambles: Mutex<HashMap<String, StreamScramble>>,
    simulcrypt: ArcSwapOption<SimulcryptService>,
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

    /// Forgets `stream` (descrambling and scrambling).
    pub fn remove_stream(&self, stream: &str) {
        self.streams().remove(stream);
        self.set_scramble(stream, None);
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

    /// Sets (or clears, `None`) the Simulcrypt scrambling of `stream`.
    pub fn set_scramble(&self, stream: &str, scramble: Option<StreamScramble>) {
        let mut all = self
            .inner
            .scrambles
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match scramble {
            Some(s) => {
                all.insert(stream.to_owned(), s);
            }
            None => {
                all.remove(stream);
            }
        }
    }

    /// The Simulcrypt scrambling of `stream`.
    pub fn scramble(&self, stream: &str) -> Option<StreamScramble> {
        self.inner
            .scrambles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(stream)
            .cloned()
    }

    /// Ids of the streams with Simulcrypt scrambling, sorted.
    pub fn scrambled_streams(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .inner
            .scrambles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    /// Sets (or clears) the Simulcrypt service.
    pub fn set_simulcrypt(&self, service: Option<SimulcryptService>) {
        self.inner.simulcrypt.store(service.map(Arc::new));
    }

    /// The Simulcrypt service, when the config has CA systems.
    pub fn simulcrypt(&self) -> Option<Arc<SimulcryptService>> {
        self.inner.simulcrypt.load_full()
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
