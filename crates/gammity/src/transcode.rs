//! The transcoders of the engine (AD-35): the [`TranscoderManager`] and how it sees the
//! streams it transcodes.
//!
//! [`EngineSources`] is the manager's [`SourceLookup`]: the bus and PSI snapshot of a running
//! stream from the supervisor, the source facts from the PAT/PMT its output analyzer saw while
//! it is on air, the service name and provider from the config (the SDT the stream writes),
//! and for on-demand source streams the keep-awake that makes a transcoder count as a viewer.

use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use gammity_config::model::Config;
use gammity_core::{RuntimeRegistry, StreamId};
use gammity_transcode::{SourceLookup, SourceView, facts_from_psi};

/// The environment variable that replaces ffmpeg with fake workers: `fake:<json>` (see
/// [`gammity_transcode::testing::FakeBackend`]). Like `GAMMITY_DVB_BACKEND` it is deliberately
/// not part of the config or the API: the cluster tests use it to give a node GPUs and
/// workers without ffmpeg.
pub const BACKEND_ENV: &str = "GAMMITY_TRANSCODE_BACKEND";

/// The fake backend the environment asks for, if any.
///
/// # Errors
///
/// A message for people when the value is not `fake:<json>` with a valid scenario.
pub fn fake_backend_from_env() -> Result<Option<gammity_transcode::testing::FakeBackend>, String> {
    let Ok(spec) = std::env::var(BACKEND_ENV) else {
        return Ok(None);
    };
    let Some(json) = spec.trim().strip_prefix("fake:") else {
        return Err(format!("{BACKEND_ENV}: expected `fake:<json>`"));
    };
    let backend = gammity_transcode::testing::FakeBackend::parse(json)
        .map_err(|e| format!("{BACKEND_ENV}: {e}"))?;
    tracing::warn!(
        backend = %spec.trim(),
        "the fake transcoding backend is active: transcoders echo their source instead of running ffmpeg"
    );
    Ok(Some(backend))
}

/// Service identity of a stream, as its SDT carries it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Identity {
    name: Option<String>,
    provider: Option<String>,
}

/// The [`SourceLookup`] of the engine; see the module docs.
#[derive(Debug)]
pub struct EngineSources {
    runtime: RuntimeRegistry,
    identity: ArcSwap<HashMap<String, Identity>>,
}

impl EngineSources {
    /// A lookup over the streams of `runtime`.
    #[must_use]
    pub fn new(runtime: RuntimeRegistry) -> Arc<Self> {
        Arc::new(Self {
            runtime,
            identity: ArcSwap::from_pointee(HashMap::new()),
        })
    }

    /// Takes the service names and providers of the streams from `config`.
    pub fn apply(&self, config: &Config) {
        let map = config
            .streams
            .iter()
            .map(|s| {
                (
                    s.id.clone(),
                    Identity {
                        name: s
                            .processing
                            .service
                            .name
                            .clone()
                            .or_else(|| s.name.clone())
                            .or_else(|| crate::wiring::inline_part_name(config, s)),
                        provider: s
                            .processing
                            .service
                            .provider_or(&config.settings.service)
                            .map(str::to_owned),
                    },
                )
            })
            .collect();
        self.identity.store(Arc::new(map));
    }
}

impl EngineSources {
    /// Whether stream `sid` is on its main input: the active input has the best priority of
    /// the usable inputs (true when that cannot be told).
    fn on_main(&self, sid: &StreamId) -> bool {
        let Some(rt) = self.runtime.get(sid) else {
            return true;
        };
        let best = rt
            .inputs
            .iter()
            .filter(|i| i.enabled && i.error.is_none())
            .map(|i| i.priority)
            .min();
        match (self.runtime.active_input(sid), best) {
            (Some(active), Some(best)) => active.priority <= best,
            _ => true,
        }
    }
}

impl SourceLookup for EngineSources {
    fn lookup(&self, id: &str) -> Option<SourceView> {
        let sid = StreamId::new(id);
        let info = self.runtime.view().stream(&sid)?;
        let facts = self.runtime.get(&sid).and_then(|rt| {
            let snap = rt.output_analyzer.snapshot();
            if !snap.onair {
                return None;
            }
            let mut facts = facts_from_psi(snap.psi.as_deref()?, None)?;
            if let Some(identity) = self.identity.load().get(id) {
                facts.service_name.clone_from(&identity.name);
                facts.service_provider.clone_from(&identity.provider);
            }
            Some(facts)
        });
        Some(SourceView {
            bus: info.bus.clone(),
            psi: info.psi.chunks(),
            facts,
            primary: self.on_main(&sid),
        })
    }

    fn keep_awake(&self, id: &str) {
        let on_demand = self.runtime.on_demand().clone();
        let sid = StreamId::new(id);
        if on_demand.is_on_demand(&sid) {
            // `ensure` returns at once for a running stream and starts an idle one.
            tokio::spawn(async move {
                on_demand.ensure(&sid).await;
            });
        }
    }
}

/// Fetches the fallback pictures given as `url` (AD-75a) with the HTTP client of the image
/// input (task 13.12).
#[derive(Debug, Default, Clone, Copy)]
pub struct HttpPictures;

#[async_trait::async_trait]
impl gammity_transcode::fallback::PictureFetcher for HttpPictures {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        gammity_input::fetch_picture_bytes(url).await
    }
}

/// The source of the internal `fallback` input of a rendition stream (AD-75a): the loop the
/// manager rendered for the rendition, played as a loop on a continuous timeline. While the loop is not
/// rendered (yet, or the render failed) the source fails and is retried with the usual
/// backoff, so the stream simply has no fallback meanwhile.
#[derive(Debug)]
pub struct FallbackFactory {
    manager: gammity_transcode::TranscoderManager,
    transcoder: String,
    rendition: String,
    key: gammity_core::SourceKey,
}

impl FallbackFactory {
    /// The fallback of `rendition` of `transcoder`.
    #[must_use]
    pub fn new(
        manager: &gammity_transcode::TranscoderManager,
        transcoder: &str,
        rendition: &str,
    ) -> Self {
        Self {
            manager: manager.clone(),
            transcoder: transcoder.to_owned(),
            rendition: rendition.to_owned(),
            key: gammity_core::SourceKey::public(format!("fallback://{transcoder}/{rendition}")),
        }
    }
}

impl gammity_core::SourceFactory for FallbackFactory {
    fn key(&self) -> gammity_core::SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn gammity_core::Source>, gammity_core::SourceError> {
        let Some(path) = self
            .manager
            .fallback_file(&self.transcoder, &self.rendition)
        else {
            return Err(gammity_core::SourceError::Other(
                "the fallback is not rendered (yet)".to_owned(),
            ));
        };
        // A continuous timeline across the wraps of the loop, as the image input plays.
        gammity_core::SourceFactory::create(&gammity_input::LoopFileFactory::new(
            &path,
            self.key.clone(),
        ))
    }
}
