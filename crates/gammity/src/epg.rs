//! EPG wiring: the [`EpgManager`] that keeps the EPG sources of the config loaded, and the
//! [`EitGenerators`] that turn the EPG of each stream into its EIT.
//!
//! Both live next to the [`Engine`], not inside it: sources have their own lifecycle (they
//! load and refresh without touching any stream), and a config reload reaches them through
//! [`apply`], which reloads only the sources whose settings changed, and [`apply_eit`], which
//! points every EIT generator at its stream's current `epg` settings. The store the manager
//! fills is what the API serves (`/api/v1/epg/...`) and what the EIT generators read.
//!
//! EIT generation: every enabled stream with an `epg` section (and `psi.mode` "regenerate")
//! gets one generator task that follows `epg.source` / `epg.channel` in the store and writes
//! the tables into the stream's live EIT handle; the running pipeline carousels them. New EPG
//! data, another channel or other `epg` settings never restart the stream. Adding or removing
//! the `epg` section of a stream does restart it (its EIT handling changes between passing
//! the input's EIT and generating one).

use std::collections::HashMap;
use std::sync::Arc;

use gammity_config::model::{PsiMode, Stream, StreamEpg};
use gammity_config::{Config, ConfigStore};
use gammity_core::{LiveEit, RuntimeRegistry, SectionTaps, SourceRegistry, StreamId};
use gammity_epg::{
    AdapterSources, Clock, EitGenerator, EitInputs, EitSettings, EitTarget, EpgManager, EpgStore,
    SystemClock,
};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::engine::Engine;

/// The titles of the Icecast outputs' `StreamTitle` metadata: the programme on air in the EPG
/// channel of the stream's `epg` section. The config is read on every call, so a reload
/// reaches the titles at once.
#[derive(Debug)]
pub struct RadioTitles {
    config: ConfigStore,
    store: EpgStore,
}

impl RadioTitles {
    /// Titles from `store`, with the streams of `config`.
    #[must_use]
    pub fn new(config: ConfigStore, store: EpgStore) -> Self {
        Self { config, store }
    }
}

impl gammity_output::TitleSource for RadioTitles {
    fn now_playing(&self, stream: &str) -> Option<String> {
        let config = self.config.effective();
        let epg = config.stream(stream)?.epg.as_ref()?;
        let at = SystemClock.now_ms() / 1000;
        let now_next = self.store.now_next(&epg.source, &epg.channel, at)?;
        now_next
            .now
            .as_ref()
            .and_then(|p| p.primary_title())
            .map(str::to_owned)
    }
}

/// Creates the manager with an empty store. Source tasks run on `tracker` and stop with
/// `cancel`; sources of type `eit` read the streams in `runtime` through section taps on
/// `sources` (the engine's source registry, so a tapped input shares the stream's source).
#[must_use]
pub fn start(
    tracker: &TaskTracker,
    cancel: &CancellationToken,
    sources: &SourceRegistry,
    runtime: &RuntimeRegistry,
) -> EpgManager {
    start_with_adapters(tracker, cancel, sources, runtime, None)
}

/// Like [`start`]; sources of type `eit` with an `adapter` read the transponder of that DVB
/// adapter of `adapters` (its registry source `dvb://<id>`).
#[must_use]
pub fn start_with_adapters(
    tracker: &TaskTracker,
    cancel: &CancellationToken,
    sources: &SourceRegistry,
    runtime: &RuntimeRegistry,
    adapters: Option<&gammity_dvb::AdapterManager>,
) -> EpgManager {
    let cancel = cancel.child_token();
    let adapters = adapters.cloned().map(|manager| {
        AdapterSources::new(move |id| {
            manager
                .ids()
                .iter()
                .any(|a| a == id)
                .then(|| manager.source_factory_for(id))
        })
    });
    let inputs = EitInputs {
        runtime: runtime.clone(),
        taps: SectionTaps::new(sources.clone(), tracker.clone(), cancel.child_token()),
        adapters,
    };
    EpgManager::with_eit(EpgStore::new(), tracker.clone(), cancel, inputs)
}

/// Brings the EPG sources in line with `config`. Call it inside the runtime, after every
/// config change that reaches the engine.
pub fn apply(epg: &EpgManager, config: &Config) {
    epg.apply(&inline_taps(config));
}

/// Like [`apply`] for the effective config of the store: the internal parts of streams that
/// are transcoded inline (AD-75) are left out of the channel lists of the XMLTV exports; the
/// stream is the channel, its parts only carry the guide for the EIT they generate.
pub fn apply_effective(epg: &EpgManager, state: &gammity_config::effective::Effective) {
    let hidden: std::collections::HashSet<String> = state
        .inline
        .hidden_ids()
        .into_iter()
        .map(str::to_owned)
        .collect();
    epg.apply_excluding(&inline_taps(&state.config), &hidden);
}

/// `config` with every `eit` source that reads a stream transcoded inline (AD-75) pointed at
/// the stream's source part: the EIT of the input does not survive the transcoder, so it is
/// collected in front of it (`npo1` -> `npo1~source`, with the same `input`). The config
/// itself when no source reads such a stream.
fn inline_taps(config: &Config) -> std::borrow::Cow<'_, Config> {
    use gammity_config::inline::{SOURCE, part_id};
    let source_of = |stream: &str| {
        let id = part_id(stream, SOURCE);
        config.stream(&id).is_some().then_some(id)
    };
    if !config
        .epg
        .sources
        .iter()
        .any(|s| s.stream.as_deref().and_then(source_of).is_some())
    {
        return std::borrow::Cow::Borrowed(config);
    }
    let mut config = config.clone();
    let rewritten: Vec<Option<String>> = config
        .epg
        .sources
        .iter()
        .map(|s| s.stream.as_deref().and_then(source_of))
        .collect();
    for (source, part) in config.epg.sources.iter_mut().zip(rewritten) {
        if let Some(part) = part {
            source.stream = Some(part);
        }
    }
    std::borrow::Cow::Owned(config)
}

/// Brings the EIT generators in line with `config`. Call it after the engine applied `config`
/// (the generators write into the stream handles the engine just built).
pub fn apply_eit(generators: &mut EitGenerators, engine: &Engine, config: &Config) {
    generators.apply(config, |id| engine.live_eit(id));
}

/// The EIT generator tasks, one per stream that generates EIT.
#[derive(Debug)]
pub struct EitGenerators {
    store: EpgStore,
    tracker: TaskTracker,
    cancel: CancellationToken,
    clock: Arc<dyn Clock>,
    running: HashMap<StreamId, EitGenerator>,
}

/// Whether `stream` gets an EIT generator: enabled, with an `epg` section that generates EIT
/// (not one with `present_following` and `schedule` both off) and `psi.mode` "regenerate". A
/// multiplex service of such a stream with `eit: auto` takes the generator's feed directly.
#[must_use]
pub fn generates_eit(stream: &Stream) -> bool {
    stream.epg.as_ref().is_some_and(StreamEpg::generates_eit)
        && stream.enabled
        && stream.processing.psi.mode != PsiMode::Passthrough
}

/// What the generator of `stream` follows, if the stream generates EIT.
fn target(config: &Config, stream: &Stream) -> Option<EitTarget> {
    if !generates_eit(stream) {
        return None;
    }
    let epg = stream.epg.as_ref()?;
    Some(EitTarget {
        source: epg.source.clone(),
        channel: epg.channel.clone(),
        settings: EitSettings::from_config(&epg.resolve(&config.epg.defaults)),
    })
}

impl EitGenerators {
    /// No generators yet; tasks will run on `tracker` and stop with `cancel`.
    #[must_use]
    pub fn new(store: EpgStore, tracker: &TaskTracker, cancel: &CancellationToken) -> Self {
        Self::with_clock(store, tracker, cancel, Arc::new(SystemClock))
    }

    /// As [`EitGenerators::new`] with another clock.
    #[must_use]
    pub fn with_clock(
        store: EpgStore,
        tracker: &TaskTracker,
        cancel: &CancellationToken,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            tracker: tracker.clone(),
            cancel: cancel.child_token(),
            clock,
            running: HashMap::new(),
        }
    }

    /// Starts, updates or stops generators so every stream of `config` that generates EIT has
    /// one writing into its handle (`handle` looks the handle up by stream id).
    pub fn apply(&mut self, config: &Config, handle: impl Fn(&StreamId) -> Option<LiveEit>) {
        let mut wanted: HashMap<StreamId, (EitTarget, LiveEit)> = HashMap::new();
        for stream in &config.streams {
            let id = StreamId::new(&stream.id);
            if let (Some(t), Some(h)) = (target(config, stream), handle(&id)) {
                wanted.insert(id, (t, h));
            }
        }
        self.running.retain(|id, g| {
            let keep = wanted
                .get(id)
                .is_some_and(|(_, h)| g.output().same_handle(h));
            if !keep {
                g.stop();
            }
            keep
        });
        for (id, (target, handle)) in wanted {
            match self.running.get(&id) {
                Some(g) => g.update(target),
                None => {
                    tracing::debug!(stream = %id, source = %target.source, channel = %target.channel, "starting EIT generator");
                    let g = EitGenerator::spawn(
                        self.store.clone(),
                        target,
                        handle,
                        Arc::clone(&self.clock),
                        &self.tracker,
                        self.cancel.child_token(),
                    );
                    self.running.insert(id, g);
                }
            }
        }
    }

    /// Number of running generators.
    #[must_use]
    pub fn len(&self) -> usize {
        self.running.len()
    }

    /// Whether no generator runs.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    /// Stops every generator.
    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        self.running.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> Config {
        gammity_config::load_str(json).expect("valid").config
    }

    const BASE: &str = r#"{ "version": 1,
        "epg": { "sources": [{ "id": "x", "path": "/nonexistent.xml" }] },
        "streams": [
          { "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }],
            "epg": { "source": "x", "channel": "one" } },
          { "id": "b", "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] },
          { "id": "c", "inputs": [{ "type": "file", "id": "f", "path": "/c.ts" }],
            "processing": { "psi": { "mode": "passthrough" } },
            "epg": { "source": "x", "channel": "two" } }
        ] }"#;

    /// A stream transcoded inline (AD-75): its guide is collected from the input in front of
    /// the transcoder and generated on every rendition.
    const INLINE: &str = r#"{ "version": 1,
        "epg": { "sources": [
          { "id": "x", "path": "/nonexistent.xml" },
          { "id": "air", "type": "eit", "stream": "tv", "input": "f" },
          { "id": "plain", "type": "eit", "stream": "b" }
        ] },
        "streams": [
          { "id": "tv", "inputs": [{ "type": "file", "id": "f", "path": "/a.ts" }],
            "epg": { "source": "x", "channel": "one" },
            "transcode": { "renditions": [
              { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
              { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 600 } }
            ] },
            "outputs": [{ "type": "hls", "id": "hls" }] },
          { "id": "b", "inputs": [{ "type": "file", "id": "f", "path": "/b.ts" }] }
        ] }"#;

    fn lowered(json: &str) -> Config {
        let file = std::sync::Arc::new(config(json));
        Config::clone(&gammity_config::Effective::of_file(file).config)
    }

    #[test]
    fn eit_sources_of_an_inline_stream_tap_its_source_part() {
        let c = lowered(INLINE);
        let tapped = inline_taps(&c);
        let stream_of = |id: &str| {
            tapped
                .epg
                .sources
                .iter()
                .find(|s| s.id == id)
                .and_then(|s| s.stream.clone())
        };
        assert_eq!(stream_of("air").as_deref(), Some("tv~source"));
        assert_eq!(stream_of("plain").as_deref(), Some("b"));
        assert_eq!(
            tapped
                .epg
                .sources
                .iter()
                .find(|s| s.id == "air")
                .unwrap()
                .input
                .as_deref(),
            Some("f")
        );
        // Nothing to rewrite: the config itself.
        let plain = config(BASE);
        assert!(matches!(inline_taps(&plain), std::borrow::Cow::Borrowed(_)));
    }

    #[tokio::test]
    async fn every_rendition_of_an_inline_stream_generates_eit() {
        let c = lowered(INLINE);
        let tracker = TaskTracker::new();
        let cancel = CancellationToken::new();
        let mut g = EitGenerators::new(EpgStore::new(), &tracker, &cancel);
        let handles: HashMap<StreamId, LiveEit> = ["tv", "tv~sd", "tv~source", "b"]
            .iter()
            .map(|id| (StreamId::new(id), LiveEit::new()))
            .collect();
        g.apply(&c, |id| handles.get(id).cloned());
        assert_eq!(g.len(), 2, "the primary and the sd rendition");
        assert!(handles[&StreamId::new("tv")].get().present_following);
        assert!(handles[&StreamId::new("tv~sd")].get().present_following);
        assert!(!handles[&StreamId::new("tv~source")].get().present_following);
        g.shutdown();
        tracker.close();
        tracker.wait().await;
    }

    #[tokio::test]
    async fn one_generator_per_generating_stream_and_handle() {
        let tracker = TaskTracker::new();
        let cancel = CancellationToken::new();
        let mut g = EitGenerators::new(EpgStore::new(), &tracker, &cancel);
        let handles: HashMap<StreamId, LiveEit> = ["a", "b", "c"]
            .iter()
            .map(|id| (StreamId::new(id), LiveEit::new()))
            .collect();
        let lookup = |h: &HashMap<StreamId, LiveEit>| {
            let h = h.clone();
            move |id: &StreamId| h.get(id).cloned()
        };
        g.apply(&config(BASE), lookup(&handles));
        // Only "a": "b" has no epg, "c" passes PSI through.
        assert_eq!(g.len(), 1);
        let a = &handles[&StreamId::new("a")];
        // The first (empty) present/following is there right away.
        assert!(a.get().present_following);
        assert_eq!(a.get().tables.len(), 1);

        // Same config again: same task.
        g.apply(&config(BASE), lookup(&handles));
        assert_eq!(g.len(), 1);
        // A new handle (stream added again): a new task writing into it.
        let mut renewed = handles.clone();
        renewed.insert(StreamId::new("a"), LiveEit::new());
        g.apply(&config(BASE), lookup(&renewed));
        assert_eq!(g.len(), 1);
        assert!(renewed[&StreamId::new("a")].get().present_following);

        // The epg section removed: the task stops.
        let without = BASE.replace(
            r#""epg": { "source": "x", "channel": "one" }"#,
            r#""name": "A""#,
        );
        g.apply(&config(&without), lookup(&renewed));
        assert!(g.is_empty());
        g.shutdown();
        tracker.close();
        tracker.wait().await;
    }
}
