//! Mapping of the config model onto the runtime model of `gammity-core`.
//!
//! Pure functions, no tasks: [`build_stream`] turns one [`Stream`] of the config into a
//! [`StreamSpec`] for the supervisor plus the [`StreamRuntime`] record for the API. Parts of
//! the config that this build does not implement yet are ignored with a
//! warning instead of failing the stream; problems that make an input or output unusable are
//! recorded in the runtime record.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use gammity_cas::{DescrambleFactory, DescrambleStats, InputDescramble};
use gammity_config::model::{
    Adapter, BackupMode as ConfigBackupMode, CaMode as ConfigCaMode, Descramble,
    FailOn as ConfigFailOn, Failover, Input, OnAllFailed, Output, PassDrop,
    PidLayout as ConfigPidLayout, PidSelector, Processing, PsiMode as ConfigPsiMode, Settings,
    Softcam, Stream, StreamEpg, TdtMode, Timestamps as ConfigTimestamps, default_initial_delay_s,
    default_no_data_after_ms,
};
use gammity_core::stream::backup::{
    AllFailed, BackupMode, BackupPolicy, FailOn, LowBitrate, SwitchTiming,
};
use gammity_core::stream::stages::{
    CaMode, EitPolicy, Lang, Languages, LiveEit, LiveService, PidLayout, PidRef, ServiceSpec,
    SiPolicy, SiTables, TdtPolicy, Timestamps,
};
use gammity_core::time_offset::{TotOffset, TotSpec};
use gammity_core::{
    AnalyzerHandle, BackupHandle, CaSelect, Demand, HealthSignal, InputRuntime, InputSlotSpec,
    OutputFactory, OutputId, OutputProblem, OutputSpec, PidMapping, ProcessingSpec,
    ProcessorFactory, PsiMode, PsiVersionStore, SourceKey, StageSlot, StreamEvents, StreamId,
    StreamMeta, StreamRuntime, StreamSettings, StreamSpec, StreamStatus,
};
use gammity_output::PlayRegistry;

/// Everything [`build_stream`] needs besides the stream itself.
#[derive(Debug, Clone, Copy)]
pub struct WiringCtx<'a> {
    /// Registry the HTTP-TS outputs register their paths in.
    pub play: &'a PlayRegistry,
    /// Registry the RTMP listener inputs register their publish names in (none in unit
    /// tests of the wiring: such inputs then fail).
    pub rtmp: Option<&'a gammity_input::rtmp::RtmpRegistry>,
    /// PSI versions that survive stream restarts.
    pub versions: &'a PsiVersionStore,
    /// Datapath tunables for every stream.
    pub settings: StreamSettings,
    /// Global failover defaults (`settings.failover`).
    pub failover: &'a Failover,
    /// The config's adapters (their `descramble` is the default of their dvb inputs).
    pub adapters: &'a [Adapter],
    /// The global default descrambling (`descramble` at the top of the config).
    pub descramble: Option<&'a Descramble>,
    /// The config's softcams.
    pub softcams: &'a [Softcam],
    /// The DVB adapters `dvb` inputs read from (none in unit tests of the wiring).
    pub dvb: Option<&'a crate::dvb::Dvb>,
    /// The softcam service (present when `softcam[]` is not empty).
    pub cam: Option<&'a gammity_cas::CamService>,
    /// The Simulcrypt service (present when `cas[]` is not empty).
    pub simulcrypt: Option<&'a gammity_cas::scramble::SimulcryptService>,
    /// `settings.ffmpeg_path`, for `image` inputs.
    pub ffmpeg: Option<&'a str>,
    /// The DVR manager the recorders of streams with `dvr` write through (none in unit tests
    /// of the wiring: such streams then get no recorder).
    pub dvr: Option<&'a gammity_dvr::DvrHandle>,
    /// The transcoders `transcode` inputs read from (none in unit tests of the wiring: such
    /// inputs then fail).
    pub transcode: Option<&'a gammity_transcode::TranscoderManager>,
    /// The subscriber side of the gammity link, which `gammity` inputs pull through (none in
    /// unit tests of the wiring: such inputs then fail).
    pub link: Option<&'a gammity_api::link::state::LinkState>,
    /// `link.upstreams` of the config being applied (they are part of the identity of a
    /// `gammity` input).
    pub link_upstreams: &'a [gammity_config::model::LinkUpstream],
    /// Where inputs with `resolve` ask for their address.
    pub resolve: &'a gammity_core::ResolveGate,
    /// Where push outputs with `resolve` ask for their destination (`output.resolve`).
    pub output_resolve: &'a gammity_core::OutputResolveGate,
    /// `settings.service`: the service description every stream inherits.
    pub service_defaults: &'a gammity_config::model::ServiceDefaults,
    /// For a placed stream in a cluster (task 15.7): the gates its push outputs send
    /// through. `None` for every other stream: its outputs are never gated.
    pub gates: Option<&'a gammity_core::gate::Gates>,
    /// On a node of a hot-standby pair (task 15.12): the active gate the outputs that send
    /// only on the active node (`outputs[].standby`, default for push outputs) send through.
    /// A pair has no placement, so a stream never has both.
    pub standby: Option<&'a gammity_core::gate::Gates>,
    /// The running streams, which `stream` inputs read (none in unit tests of the wiring:
    /// such inputs then fail).
    pub runtime: Option<&'a gammity_core::RuntimeRegistry>,
    /// The fallback in force for the stream when the runtime appends one
    /// ([`gammity_config::fallback::resolve`]): built as the stream's last input.
    pub fallback: Option<&'a Input>,
    /// `settings` of the config, for `settings.align` (`None` in unit tests of the wiring:
    /// the defaults).
    pub config_settings: Option<&'a gammity_config::model::Settings>,
    /// The cluster section, for aligned streams (`None`: no cluster, an aligned stream is
    /// alone).
    pub cluster: Option<&'a gammity_config::model::Cluster>,
    /// The memory budget all aligned streams of the node share (`None` in unit tests of the
    /// wiring: no cap).
    pub align_budget: Option<&'a gammity_core::align::AlignBudget>,
}

/// Live handles of a stream, kept by the caller across restarts so counters do not reset on a
/// hot reload and settings that apply live reach the running pipeline.
#[derive(Debug, Clone, Default)]
pub struct StreamAnalyzers {
    /// Analyzer of the outgoing TS.
    pub output: AnalyzerHandle,
    /// SDT service settings (`processing.service`, falling back to the stream name); updated
    /// on every build, read by the running pipeline.
    pub service: LiveService,
    /// Generated EIT, written by the stream's EIT generator task (see `crate::epg`) and read by
    /// the running pipeline when the stream has an `epg` section.
    pub eit: LiveEit,
    /// Failover controller handle (policy, manual selection, state); the policy is updated on
    /// every build.
    pub backup: BackupHandle,
    /// Analyzers of the raw TS per input id, with the key of the source they analyze (a new
    /// source starts with fresh counters).
    pub inputs: HashMap<String, (SourceKey, AnalyzerHandle)>,
    /// Descrambling counters and post-descrambler health signal per input id, for inputs that
    /// descramble.
    pub descramble: HashMap<String, (Arc<DescrambleStats>, HealthSignal)>,
    /// Counters of the Simulcrypt scrambling, when the stream has `scramble`.
    pub scramble: Option<Arc<gammity_cas::scramble::ScrambleStats>>,
    /// Cluster alignment (`align`): settings in, plan in, status out; it keeps the playout
    /// buffer over restarts of the stream task. Updated on every build.
    pub align: Option<gammity_core::align::AlignHandle>,
}

impl StreamAnalyzers {
    /// Fresh handles whose failover events go to `events`.
    #[must_use]
    pub fn new(events: StreamEvents) -> Self {
        Self {
            backup: BackupHandle::new(events),
            ..Self::default()
        }
    }

    /// The analyzer of input `id` on source `key`, reused while both stay the same.
    fn input(&mut self, id: &str, key: &SourceKey) -> AnalyzerHandle {
        match self.inputs.get(id) {
            Some((k, h)) if k == key => h.clone(),
            _ => {
                let h = AnalyzerHandle::new();
                self.inputs.insert(id.to_owned(), (key.clone(), h.clone()));
                h
            }
        }
    }
}

/// The `descramble` in force for `input` and where it is set: see
/// [`gammity_config::model::effective_descramble`], the one place that decides.
#[must_use]
pub fn effective_descramble<'a>(
    input: &'a Input,
    adapters: &'a [Adapter],
    global: Option<&'a Descramble>,
) -> Option<gammity_config::model::EffectiveDescramble<'a>> {
    gammity_config::model::effective_descramble(input, adapters, global)
}

/// Result of [`build_stream`].
#[derive(Debug)]
pub struct BuiltStream {
    /// What the supervisor runs.
    pub spec: StreamSpec,
    /// What the API shows.
    pub runtime: StreamRuntime,
    /// Descrambling handles of the inputs that descramble, for the API.
    pub cas: Vec<gammity_cas::InputCas>,
    /// The Simulcrypt scrambling of the stream, for the API.
    pub scramble: Option<gammity_cas::StreamScramble>,
}

/// Datapath tunables from the settings. The bus capacity comes from the settings the process
/// booted with (changing it needs a process restart); `flush_ms` from the current ones.
#[must_use]
pub fn stream_settings(boot: &Settings, current: &Settings) -> StreamSettings {
    StreamSettings {
        flush: Duration::from_millis(u64::from(current.flush_ms.max(1))),
        bus_capacity: usize::try_from(boot.stream_bus_chunks)
            .unwrap_or(usize::MAX)
            .max(16),
        ..StreamSettings::default()
    }
}

/// Directory of the HLS key secret below the data directory (`<data_dir>/keys/hls.key`).
pub const HLS_KEY_DIR: &str = "keys";

/// Gives the session registry the names of `settings.known_clients`. Sessions that are open
/// are relabelled at once; nothing restarts.
pub fn configure_known_clients(
    sessions: &gammity_core::SessionRegistry,
    config: &gammity_config::Config,
) {
    use gammity_config::model::MatchCombine;
    let all = |c: MatchCombine| c == MatchCombine::All;
    sessions.set_known_clients(gammity_core::KnownClients::from_rules(
        config
            .settings
            .known_clients
            .iter()
            .map(|c| gammity_core::ClientRule {
                name: c.name.clone(),
                nets: c.r#match.iter().map(|n| (n.addr(), n.prefix())).collect(),
                user_agents: c.user_agents.clone(),
                all: all(c.combine),
            }),
        config
            .settings
            .known_players
            .iter()
            .map(|p| gammity_core::ClientRule {
                name: p.name.clone(),
                nets: p.addresses.iter().map(|n| (n.addr(), n.prefix())).collect(),
                user_agents: p.user_agent.clone(),
                all: all(p.combine),
            }),
    ));
}

/// Points the HLS key source of `play` at `<data_dir>/keys` of `config` (loaded from
/// `config_path`). The secret itself is read, or created, when the first HLS output with
/// `encryption` is built (AD-26); a changed `settings.data_dir` takes effect for outputs built
/// afterwards.
pub fn configure_hls_keys(
    play: &PlayRegistry,
    config: &gammity_config::model::Config,
    config_path: &std::path::Path,
) {
    play.hls_keys()
        .set_dir(gammity_api::data_dir(config, config_path).join(HLS_KEY_DIR));
}

/// Sets the DRM key providers and the ClearKey policy of `play` from `config` (AD-67). An
/// output with `drm` takes its keys when it is built, so a changed key reaches an output when
/// it restarts.
pub fn configure_drm(play: &PlayRegistry, config: &gammity_config::model::Config) {
    play.drm().configure(config);
}

/// Wraps the factory of `output` in BISS scrambling when the output has `scramble` (only
/// `udp` and `srt` outputs can). A key that cannot be used makes the output unusable: it must
/// never send in clear by mistake.
pub fn with_scramble(
    output: &Output,
    factory: Arc<dyn OutputFactory>,
) -> Result<Arc<dyn OutputFactory>, String> {
    let scramble = match output {
        Output::Udp(o) => o.scramble.as_ref(),
        Output::Srt(o) => o.scramble.as_ref(),
        _ => None,
    };
    match scramble {
        None => Ok(factory),
        Some(s) => gammity_cas::scramble::ScrambledOutputFactory::from_config(factory, s)
            .map(|f| Arc::new(f) as Arc<dyn OutputFactory>),
    }
}

/// Mixed into the fingerprint of a gated output.
pub(crate) const GATED_SALT: u64 = 0x9e37_79b9_7f4a_7c15;

/// Fingerprint of an output: a hash of its canonical JSON. A change restarts the output.
#[must_use]
pub fn output_fingerprint(output: &Output) -> u64 {
    let json = serde_json::to_string(output).unwrap_or_default();
    let mut h = DefaultHasher::new();
    json.hash(&mut h);
    h.finish()
}

/// [`output_fingerprint`] of an output of a stream, with the key generation of its DRM key
/// provider (AD-67): an output that encrypts restarts when its keys change, even when its own
/// config did not.
#[must_use]
pub fn stream_output_fingerprint(output: &Output, play: &PlayRegistry) -> u64 {
    let drm = match output {
        Output::Hls(o) => o.drm.as_ref(),
        Output::Dash(o) => o.drm.as_ref(),
        _ => None,
    };
    let base = output_fingerprint(output);
    match drm {
        None => base,
        Some(d) => {
            let mut h = DefaultHasher::new();
            base.hash(&mut h);
            play.drm().generation(&d.provider).hash(&mut h);
            h.finish()
        }
    }
}

/// Fingerprint of the recording part of the `dvr` section: a change restarts the recorder (and
/// only the recorder). The play-side settings (`play`, `max_clip_h`, `max_event_h`,
/// `epg_padding_s`, `encryption`, `sync`) are read per request and never restart it.
#[must_use]
pub fn dvr_fingerprint(dvr: &gammity_config::model::StreamDvr) -> u64 {
    let recording = gammity_config::model::StreamDvr {
        play: None,
        max_clip_h: 0,
        max_event_h: 0,
        epg_padding_s: 0,
        encryption: None,
        sync: None,
        ..dvr.clone()
    };
    let json = serde_json::to_string(&recording).unwrap_or_default();
    let mut h = DefaultHasher::new();
    json.hash(&mut h);
    h.finish()
}

/// Wraps the factory of an input with `stable` into a stable source: a delay buffer, merged
/// with the factories of its `redundant` partners (built from their own config, also when
/// they are disabled as inputs of their own).
fn stable_factory(
    stream: &Stream,
    stable: &gammity_config::model::StableMode,
    primary: Arc<dyn gammity_core::SourceFactory>,
    ctx: WiringCtx<'_>,
) -> Result<Arc<dyn gammity_core::SourceFactory>, String> {
    let mut redundant = Vec::new();
    for id in &stable.redundant {
        let other = stream
            .inputs
            .iter()
            .find(|i| i.id() == id)
            .ok_or_else(|| format!("stable.redundant: no input {id:?} in this stream"))?;
        let factory = gammity_input::stable_member_factory(
            &stream.id,
            other,
            ctx.play.sessions().access(),
            ctx.resolve,
        )
        .map_err(|e| format!("stable.redundant {id:?}: {e}"))?;
        redundant.push(factory);
    }
    let settings = gammity_core::stable::StableSettings::new(
        Duration::from_secs(u64::from(stable.delay_s)),
        Duration::from_secs(u64::from(stable.max_delay_s())),
        Duration::from_secs(u64::from(stable.hold_s)),
        u64::from(stable.max_bitrate_mbps) * 1_000_000,
    )
    .with_refill(match stable.refill {
        gammity_config::model::StableRefill::Half => gammity_core::stable::Refill::Half,
        gammity_config::model::StableRefill::Full => gammity_core::stable::Refill::Full,
    });
    Ok(Arc::new(gammity_core::stable::StableFactory::new(
        primary, redundant, settings,
    )))
}

/// An aligned stream with the `stable` buffers of its inputs resolved: an unwritten
/// `stable.delay_s` follows `align.min_s`, an unwritten `stable.max_delay_s` stays below
/// `align.max_s`.
fn aligned_stable<'a>(
    stream: &'a Stream,
    align: &gammity_config::model::EffectiveAlign,
) -> std::borrow::Cow<'a, Stream> {
    if !stream.inputs.iter().any(|i| i.stable().is_some()) {
        return std::borrow::Cow::Borrowed(stream);
    }
    let mut s = stream.clone();
    for input in &mut s.inputs {
        if let Some(stable) = input.stable_mut() {
            let delay = gammity_config::model::aligned_stable_delay_s(stable, align);
            let max = gammity_config::model::aligned_stable_max_delay_s(stable, align);
            stable.delay_s = delay;
            stable.max_delay_s = Some(max);
        }
    }
    std::borrow::Cow::Owned(s)
}

/// The alignment settings of `stream` under `settings` and `cluster` (`None`: not aligned):
/// what a running stream's handle follows when `settings.align` or the cluster changes.
pub(crate) fn stream_align_config(
    stream: &Stream,
    settings: &gammity_config::model::Settings,
    cluster: Option<&gammity_config::model::Cluster>,
    budget: Option<&gammity_core::align::AlignBudget>,
) -> Option<gammity_core::align::AlignConfig> {
    let align = gammity_config::model::effective_align(stream, settings)?;
    Some(align_config(
        &aligned_stable(stream, &align),
        &align,
        cluster,
        budget,
    ))
}

/// The runtime settings of an aligned stream: its window, the delay its stable inputs hold
/// already (part of the floor and of the maximum), the providers of its `gammity` inputs, and
/// whether there is anything to align with.
fn align_config(
    stream: &Stream,
    align: &gammity_config::model::EffectiveAlign,
    cluster: Option<&gammity_config::model::Cluster>,
    budget: Option<&gammity_core::align::AlignBudget>,
) -> gammity_core::align::AlignConfig {
    let secs = |s: u32| Duration::from_secs(u64::from(s));
    let stable = stream
        .inputs
        .iter()
        .filter(|i| i.enabled())
        .filter_map(|i| {
            let s = i.stable()?;
            let hold = gammity_core::align::StableHold {
                delay: secs(s.delay_s),
                max: secs(s.max_delay_s()),
            };
            Some((i.id().to_owned(), hold))
        })
        .collect();
    let fed_from = stream
        .inputs
        .iter()
        .filter_map(|i| match i {
            Input::Gammity(g) => Some((g.id.clone(), g.from.clone())),
            _ => None,
        })
        .collect();
    // Alone: no cluster, or `with` names only this node (or nothing that exists).
    let alone = cluster.is_none_or(|c| {
        let named_none = !align.with.is_empty()
            && gammity_config::model::resolve_align_with(Some(c), &align.with).is_empty();
        named_none || c.nodes.iter().all(|n| n.id == c.id)
    });
    gammity_core::align::AlignConfig {
        min: secs(align.min_s),
        max: secs(align.max_s),
        max_bitrate_bps: u64::from(align.max_bitrate_mbps) * 1_000_000,
        tolerance: Duration::from_millis(u64::from(align.tolerance_ms)),
        slew_ppm: align.slew_ppm,
        stable,
        fed_from,
        alone,
        budget: budget.cloned(),
        covered: if align.cover_backups {
            stream
                .inputs
                .iter()
                .filter(|i| i.enabled())
                .map(|i| i.id().to_owned())
                .collect()
        } else {
            Vec::new()
        },
    }
}

/// A stable input delivers nothing until its buffer holds the delay: its start grace grows by
/// that much.
fn stable_initial_delay(input: &Input, default: Duration) -> Duration {
    input.stable().map_or(default, |s| {
        default + Duration::from_secs(u64::from(s.delay_s))
    })
}

/// A stable input holds (no output) for up to `hold_s` when its buffer runs dry before it
/// counts as failed.
fn stable_no_data_after(input: &Input, default: Duration) -> Duration {
    input.stable().map_or(default, |s| {
        default.max(Duration::from_secs(u64::from(s.hold_s)))
    })
}

/// Builds the runtime description of one (enabled) stream.
///
/// Every enabled input whose driver exists becomes an input slot of the stream task, with its
/// failover priority (the configured `priority`, else its position in the list); the failover
/// controller decides which one is on air. All inputs are listed in the runtime record. A
/// stream without a usable input is still built (without inputs, so it emits nothing) and gets
/// [`StreamStatus::Failed`]; a stream without any input (nor a fallback) is
/// [`StreamStatus::Running`] with no inputs: it waits for its first one.
#[must_use]
pub fn build_stream(
    stream: &Stream,
    ctx: WiringCtx<'_>,
    analyzers: &mut StreamAnalyzers,
) -> BuiltStream {
    // The fallback in force (global or per stream) is the last input; never in the config.
    let with_fallback;
    let stream = match ctx.fallback {
        Some(input) => {
            let mut s = stream.clone();
            s.inputs.push(input.clone());
            with_fallback = s;
            &with_fallback
        }
        None => stream,
    };
    // An aligned stream: a `stable.delay_s` left at its default follows `align.min_s`.
    let default_settings;
    let config_settings = match ctx.config_settings {
        Some(s) => s,
        None => {
            default_settings = gammity_config::model::Settings::default();
            &default_settings
        }
    };
    let align = gammity_config::model::effective_align(stream, config_settings);
    let with_align_stable;
    let stream = match &align {
        Some(a) => {
            with_align_stable = aligned_stable(stream, a);
            with_align_stable.as_ref()
        }
        None => stream,
    };
    let id = StreamId::new(&stream.id);
    let base = format!("streams[id={}]", stream.id);
    let mut warnings = Vec::new();

    let mut inputs = Vec::new();
    let mut slots: Vec<InputSlotSpec> = Vec::new();
    let mut descramble: Vec<Option<InputDescramble>> = Vec::new();
    let mut ca_select: Vec<Option<CaSelect>> = Vec::new();
    let mut ci_inputs: Vec<String> = Vec::new();
    let mut cas = Vec::new();
    for (position, input) in stream.inputs.iter().enumerate() {
        let priority = input
            .priority()
            .unwrap_or_else(|| u32::try_from(position + 1).unwrap_or(u32::MAX));
        let mut rt = InputRuntime {
            id: input.id().to_owned(),
            kind: input.kind().to_owned(),
            enabled: input.enabled(),
            priority,
            slot: None,
            source: None,
            factory: None,
            analyzer: None,
            error: None,
        };
        if input.enabled() {
            let factory = match input {
                Input::Dvb(dvb) => crate::dvb::input_factory(ctx.dvb, dvb),
                Input::Image(image) => gammity_input::ImageFactory::new(image, ctx.ffmpeg)
                    .map(|f| Arc::new(f) as Arc<dyn gammity_core::SourceFactory>)
                    .map_err(|e| e.to_string()),
                Input::Rtmp(rtmp) if rtmp.mode == gammity_config::model::RtmpMode::Listener => {
                    match ctx.rtmp {
                        Some(registry) => {
                            gammity_input::RtmpFactory::new(&stream.id, rtmp, registry)
                                .map(|f| Arc::new(f) as Arc<dyn gammity_core::SourceFactory>)
                                .map_err(|e| e.to_string())
                        }
                        None => Err("the RTMP server is not available".to_owned()),
                    }
                }
                Input::Transcode(t) => match ctx.transcode {
                    Some(manager) => Ok(Arc::new(gammity_transcode::TranscodeSourceFactory::new(
                        manager,
                        &t.transcoder,
                        &t.rendition,
                    ))
                        as Arc<dyn gammity_core::SourceFactory>),
                    None => Err("the transcoders are not available".to_owned()),
                },
                Input::Fallback(f) => match ctx.transcode {
                    Some(manager) => Ok(Arc::new(crate::transcode::FallbackFactory::new(
                        manager,
                        &f.transcoder,
                        &f.rendition,
                    ))
                        as Arc<dyn gammity_core::SourceFactory>),
                    None => Err("the transcoders are not available".to_owned()),
                },
                Input::Capture(c) => match ctx.transcode {
                    Some(manager) => {
                        Ok(Arc::new(gammity_transcode::TranscodeSourceFactory::capture(
                            manager, &stream.id, &c.id,
                        ))
                            as Arc<dyn gammity_core::SourceFactory>)
                    }
                    None => Err("the transcoders are not available".to_owned()),
                },
                Input::Stream(s) => match ctx.runtime {
                    Some(runtime) => Ok(Arc::new(gammity_core::StreamSourceFactory::new(
                        &s.stream, runtime,
                    ))
                        as Arc<dyn gammity_core::SourceFactory>),
                    None => Err("the streams of this server are not available".to_owned()),
                },
                Input::Gammity(g) => match ctx.link {
                    Some(state) => Ok(Arc::new(gammity_api::link::source::GammityFactory::new(
                        &stream.id,
                        g,
                        ctx.link_upstreams,
                        state,
                    ))
                        as Arc<dyn gammity_core::SourceFactory>),
                    None => Err("the gammity link is not available".to_owned()),
                },
                other => gammity_input::factory_for_stream(
                    &stream.id,
                    other,
                    ctx.play.sessions().access(),
                    ctx.resolve,
                )
                .map_err(|e| e.to_string()),
            };
            let factory = factory.and_then(|f| match input.stable() {
                Some(stable) => stable_factory(stream, stable, f, ctx),
                None => Ok(f),
            });
            match factory {
                Ok(factory) => {
                    let key = factory.key();
                    let analyzer = analyzers.input(input.id(), &key);
                    rt.source = Some(key);
                    rt.factory = Some(Arc::clone(&factory));
                    rt.slot = Some(slots.len());
                    rt.analyzer = Some(analyzer.clone());
                    let mut health = None;
                    let mut emm_caids = std::collections::BTreeSet::new();
                    let effective = effective_descramble(input, ctx.adapters, ctx.descramble);
                    let source = effective
                        .as_ref()
                        .map_or(gammity_config::model::DescrambleSource::Input, |e| {
                            e.source.clone()
                        });
                    match effective.map(|e| e.descramble) {
                        // DVB-CI: the CAM descrambles before the demux; no stage (CAS-AD-12).
                        // The CI service writes the state into the input's counters.
                        Some(Descramble::Ci(_)) => {
                            let (stats, _) = analyzers
                                .descramble
                                .entry(input.id().to_owned())
                                .or_insert_with(|| {
                                    (Arc::new(DescrambleStats::new()), HealthSignal::new())
                                })
                                .clone();
                            if input.pnr().is_none() {
                                warnings.push(format!(
                                    "{base}.inputs[id={}].descramble: ci needs a pnr: the CAM \
                                     gets no ca_pmt for a whole transponder",
                                    input.id()
                                ));
                            }
                            ci_inputs.push(input.id().to_owned());
                            cas.push(gammity_cas::InputCas {
                                input: input.id().to_owned(),
                                mode: gammity_cas::DescrambleMode::Ci,
                                stats,
                                cam: None,
                                cams: Vec::new(),
                                source,
                            });
                            descramble.push(None);
                            ca_select.push(None);
                        }
                        Some(d) => {
                            let (stats, signal) = analyzers
                                .descramble
                                .entry(input.id().to_owned())
                                .or_insert_with(|| {
                                    (Arc::new(DescrambleStats::new()), HealthSignal::new())
                                })
                                .clone();
                            let cam = ctx.cam.map(|service| gammity_cas::descramble::CamContext {
                                service,
                                stream: &stream.id,
                                input: input.id(),
                            });
                            let built = gammity_cas::descramble::from_config(
                                d,
                                ctx.softcams,
                                cam,
                                stats,
                                signal,
                            );
                            if let Some(w) = built.warning {
                                warnings.push(format!(
                                    "{base}.inputs[id={}].descramble: {w}",
                                    input.id()
                                ));
                            }
                            health = Some(built.input.signal.clone());
                            cas.push(gammity_cas::InputCas {
                                input: input.id().to_owned(),
                                mode: built.input.mode,
                                stats: Arc::clone(&built.input.stats),
                                cam: built.cam.clone(),
                                cams: match d {
                                    Descramble::Cam(c) => c.cams.clone(),
                                    _ => Vec::new(),
                                },
                                source,
                            });
                            if built.select.emm {
                                emm_caids.extend(built.select.caids.iter().copied());
                            }
                            descramble.push(Some(built.input));
                            ca_select.push(Some(built.select));
                        }
                        None => {
                            descramble.push(None);
                            ca_select.push(None);
                        }
                    }
                    slots.push(InputSlotSpec {
                        health,
                        id: input.id().to_owned(),
                        source: factory,
                        demand: Demand {
                            emm_caids,
                            ..input
                                .pnr()
                                .map_or_else(Demand::all, |p| Demand::programs([p]))
                        },
                        pnr: input.pnr(),
                        priority,
                        initial_delay: stable_initial_delay(
                            input,
                            Duration::from_secs(u64::from(default_initial_delay_s(input.kind()))),
                        ),
                        no_data_after: stable_no_data_after(
                            input,
                            Duration::from_millis(u64::from(default_no_data_after_ms(
                                input.kind(),
                            ))),
                        ),
                        analyzer,
                    });
                }
                Err(e) => rt.error = Some(e),
            }
        }
        inputs.push(rt);
    }
    analyzers
        .inputs
        .retain(|input_id, _| slots.iter().any(|s| &s.id == input_id));
    analyzers.descramble.retain(|input_id, _| {
        ci_inputs.contains(input_id)
            || slots
                .iter()
                .zip(&descramble)
                .any(|(s, d)| &s.id == input_id && d.is_some())
    });
    // A manual selection of an input that is gone ends; the stream is automatic again.
    if analyzers
        .backup
        .manual()
        .is_some_and(|m| !slots.iter().any(|s| s.id == m))
    {
        analyzers.backup.select(None);
    }
    // A stream without any input (and no fallback) is not broken: it waits for its first
    // input. The task idles; the API reports it as "no input".
    let status = if stream.inputs.is_empty() {
        StreamStatus::Running
    } else if slots.is_empty() {
        let reasons: Vec<String> = inputs
            .iter()
            .filter_map(|i| i.error.as_ref().map(|e| format!("{}: {e}", i.id)))
            .collect();
        StreamStatus::Failed {
            reason: if reasons.is_empty() {
                "no enabled input".to_owned()
            } else {
                format!("no usable input ({})", reasons.join("; "))
            },
        }
    } else {
        StreamStatus::Running
    };

    // The selector follows the program number of the input on air (each slot carries its own).
    let mut processing = processing_spec(
        &stream.processing,
        None,
        stream.epg.as_ref().is_some_and(StreamEpg::generates_eit),
        &base,
        &mut warnings,
    );
    let descrambles = descramble.iter().any(Option::is_some);
    // A whole-transponder relay (`dvb` input without `pnr`, `psi.mode` left on auto) passes the
    // PSI through, so all programs reach the output, as docs/dvb.md promises.
    if stream.auto_psi_passthrough() && !descrambles {
        processing.psi_mode = PsiMode::Passthrough;
    }
    processing.ca_select = ca_select;
    // A stream that scrambles itself never forwards CA data of its input: its own CA
    // descriptors, ECMs and CAT replace them.
    if stream.scramble.is_some() {
        processing.ca = CaMode::Strip;
    }
    unsupported_stream_fields(stream, &base, &mut warnings);
    analyzers
        .service
        .set(service_spec(stream, ctx.service_defaults));
    analyzers.backup.set_policy(backup_policy(
        stream,
        ctx.failover,
        ctx.adapters,
        ctx.descramble,
    ));
    let generate_eit = processing.tables.eit == EitPolicy::Generate;
    let scte35 = processing
        .scte35
        .insert
        .then(|| gammity_core::scte35::Scte35Injector::new(processing.scte35.pid));
    if scte35.is_some() && processing.psi_mode == PsiMode::Passthrough {
        warnings.push(format!(
            "{base}.processing.scte35.insert: cues are only inserted with processing.psi.mode \"regenerate\""
        ));
    }
    let mut pipeline = ProcessorFactory::new(processing)
        .with_version_store(ctx.versions.clone(), id.clone())
        .with_output_analyzer(analyzers.output.clone())
        .with_service(analyzers.service.clone());
    if generate_eit {
        pipeline = pipeline.with_eit(analyzers.eit.clone());
    }
    if let Some(injector) = &scte35 {
        pipeline = pipeline.with_scte35(injector.clone());
    }
    // A stream without descrambling gets no extra stage.
    if descrambles {
        pipeline = pipeline.with_stage(
            StageSlot::AfterSelect,
            Arc::new(DescrambleFactory::new(descramble)),
        );
    }

    // Simulcrypt scrambles everything the stream sends (after filter_remap, on output PIDs).
    // Without a Simulcrypt service the stream is still scrambled, with a control word nobody
    // knows (fail-closed).
    let mut scramble = None;
    match &stream.scramble {
        Some(sc) => {
            let stats = Arc::clone(analyzers.scramble.get_or_insert_with(Default::default));
            let fallback = gammity_cas::scramble::SimulcryptService::new();
            let service = ctx.simulcrypt.unwrap_or(&fallback);
            let taken: Vec<u16> = stream.processing.pid_map.iter().map(|m| m.to).collect();
            let s = service.scrambling(sc, &taken, Arc::clone(&stats));
            for w in s.warnings {
                warnings.push(format!("{base}.scramble: {w}"));
            }
            pipeline = pipeline
                .with_pmt_hook(s.factory.pmt_hook())
                .with_stage(StageSlot::AfterFilter, s.factory.clone());
            scramble = Some(gammity_cas::StreamScramble { stats, cas: s.pids });
        }
        None => analyzers.scramble = None,
    }

    let mut outputs = Vec::new();
    let mut output_problems = Vec::new();
    // A `link` output runs no task: the link publisher of the API reads the stream bus while
    // a peer pulls.
    for output in stream
        .outputs
        .iter()
        .filter(|o| o.enabled() && !matches!(o, Output::Link(_)))
    {
        // A push output with `resolve` asks the hook for its destination; the hook id and
        // params are part of the output's JSON and so of its fingerprint (the answers never).
        match gammity_output::factory_for_stream(stream, output, ctx.play, ctx.output_resolve)
            .map_err(|e| e.to_string())
            .and_then(|f| with_scramble(output, f))
            .map(|f| gammity_output::filter::with_filter(output, f))
        {
            Ok(factory) => {
                // Push outputs of a placed stream send through the cluster's gate (task
                // 15.7); whether an output is gated is part of its fingerprint, so an output
                // that becomes gated restarts once with its gate.
                // On a node of a hot-standby pair the outputs that send only on the active
                // node send through the pair's active gate (task 15.12).
                let key = gammity_core::gate::Gates::key(&stream.id, output.id());
                let gate = if let Some(gates) = ctx.standby.filter(|_| output.active_only()) {
                    gates.gate(&key)
                } else if let Some(gates) = ctx.gates.filter(|_| output.is_push()) {
                    gates.gate(&key)
                } else {
                    gammity_core::gate::SendGate::open()
                };
                let fingerprint = if gate.is_gated() {
                    stream_output_fingerprint(output, ctx.play) ^ GATED_SALT
                } else {
                    stream_output_fingerprint(output, ctx.play)
                };
                outputs.push(OutputSpec {
                    id: OutputId::new(output.id()),
                    fingerprint,
                    factory,
                    gate,
                });
            }
            Err(reason) => output_problems.push(OutputProblem {
                id: OutputId::new(output.id()),
                reason,
            }),
        }
    }

    // The recorder of the archive is an output of its own with the reserved id `dvr`. A
    // mirrored archive (`dvr.sync.mode: "mirror"`) has no recorder: the link's mirror copies
    // it from the upstream.
    if let Some(dvr) = stream.dvr.as_ref().filter(|d| d.records()) {
        match ctx.dvr {
            Some(handle) => outputs.push(OutputSpec {
                id: OutputId::new(crate::dvr::DVR_OUTPUT_ID),
                fingerprint: dvr_fingerprint(dvr),
                factory: Arc::new(gammity_dvr::DvrRecorderFactory::new(
                    handle.clone(),
                    crate::dvr::recorder_config(stream, dvr),
                    analyzers.backup.events().clone(),
                )),
                gate: gammity_core::gate::SendGate::open(),
            }),
            None => output_problems.push(OutputProblem {
                id: OutputId::new(crate::dvr::DVR_OUTPUT_ID),
                reason: "the DVR is not available".to_owned(),
            }),
        }
    }

    match align.map(|a| align_config(stream, &a, ctx.cluster, ctx.align_budget)) {
        Some(config) => match &analyzers.align {
            Some(handle) => handle.set_config(config),
            None => analyzers.align = Some(gammity_core::align::AlignHandle::new(config)),
        },
        None => analyzers.align = None,
    }
    let spec = StreamSpec {
        id: id.clone(),
        meta: StreamMeta {
            name: stream.name.clone().unwrap_or_else(|| stream.id.clone()),
        },
        inputs: slots,
        backup: analyzers.backup.clone(),
        pipeline: Arc::new(pipeline),
        outputs,
        settings: ctx.settings,
        align: analyzers.align.clone(),
    };
    let runtime = StreamRuntime {
        id,
        status,
        inputs,
        output_analyzer: analyzers.output.clone(),
        output_problems,
        warnings,
        backup: analyzers.backup.clone(),
        scte35,
    };
    BuiltStream {
        spec,
        runtime,
        cas,
        scramble,
    }
}

/// The failover policy of a stream: `settings.failover` with the stream's `backup` overrides.
///
/// When no `fail_on` is configured (neither on the stream nor globally) and an enabled input
/// descrambles (its own `descramble` or its adapter's), `scrambled` joins the default list: a
/// wrong or missing key must make that input unavailable instead of leaving it healthy with an
/// output nobody can watch. An explicit `fail_on` always wins.
#[must_use]
pub fn backup_policy(
    stream: &Stream,
    global: &Failover,
    adapters: &[Adapter],
    global_descramble: Option<&Descramble>,
) -> BackupPolicy {
    let eff = stream.backup.resolve(global);
    let v = &eff.values;
    let mut fail_on = FailOn {
        no_data: false,
        no_psi: false,
        scrambled: false,
        cc_errors: false,
        low_bitrate: false,
    };
    let default_fail_on =
        stream.backup.fail_on.is_none() && global.fail_on == Failover::default().fail_on;
    if default_fail_on
        && stream
            .inputs
            .iter()
            .any(|i| i.enabled() && effective_descramble(i, adapters, global_descramble).is_some())
    {
        fail_on.scrambled = true;
    }
    for f in &v.fail_on {
        match f {
            ConfigFailOn::NoData => fail_on.no_data = true,
            ConfigFailOn::NoPsi => fail_on.no_psi = true,
            ConfigFailOn::Scrambled => fail_on.scrambled = true,
            ConfigFailOn::CcErrors => fail_on.cc_errors = true,
            ConfigFailOn::LowBitrate => fail_on.low_bitrate = true,
        }
    }
    let secs = |s: u32| Duration::from_secs(u64::from(s));
    BackupPolicy {
        mode: match eff.mode {
            ConfigBackupMode::Active => BackupMode::Active,
            ConfigBackupMode::Passive => BackupMode::Passive,
            ConfigBackupMode::Disabled => BackupMode::Disabled,
        },
        down_after: secs(v.down_after_s.max(1)),
        return_after: secs(v.return_after_s),
        initial_delay: v.initial_delay_s.map(secs),
        no_data_after: v
            .no_data_after_ms
            .map(|ms| Duration::from_millis(u64::from(ms))),
        start_delay: secs(v.start_delay_s),
        on_all_failed: match v.on_all_failed {
            OnAllFailed::KeepLast => AllFailed::KeepLast,
            OnAllFailed::Stop => AllFailed::Stop,
        },
        warm_standby: v.warm_standby,
        fail_on,
        warm_on_degraded: v.warm_on_degraded,
        warm_grace: secs(v.warm_grace_s),
        low_bitrate: LowBitrate {
            percent: v.low_bitrate_percent.clamp(1, 99),
            after: secs(v.low_bitrate_s.max(1)),
        },
        switch: SwitchTiming {
            settle: Duration::from_millis(u64::from(v.switch_settle_ms)),
            max_wait: secs(v.switch_max_wait_s.max(1)),
        },
    }
}

/// The display name of a hidden part of a stream transcoded inline (AD-75): its parent's
/// (`name`, else the parent id), so the SDT of a rendition (and the service name the
/// transcoder carries over from the source part) never shows an internal id. `None` for a
/// stream that is no such part or has a name of its own.
#[must_use]
pub fn inline_part_name(config: &gammity_config::Config, stream: &Stream) -> Option<String> {
    if stream.name.is_some() {
        return None;
    }
    let (parent, _) = gammity_config::inline::split_part(&stream.id)?;
    Some(
        config
            .stream(parent)
            .and_then(|p| p.name.clone())
            .unwrap_or_else(|| parent.to_owned()),
    )
}

/// The SDT service settings of a stream: `processing.service`, with the stream's display name
/// as the fallback name and `settings.service.provider` as the default provider.
#[must_use]
pub fn service_spec(
    stream: &Stream,
    defaults: &gammity_config::model::ServiceDefaults,
) -> ServiceSpec {
    let service = &stream.processing.service;
    ServiceSpec {
        name: service.name.clone(),
        provider: service.provider_or(defaults).map(str::to_owned),
        service_type: service.service_type,
        fallback_name: stream.name.clone().unwrap_or_else(|| stream.id.clone()),
        scrambled: stream.scramble.is_some(),
    }
}

/// A config language code (validated: three lowercase letters).
fn lang(code: &str) -> Option<Lang> {
    code.as_bytes().try_into().ok()
}

/// Maps a config PID selector onto the core's [`PidRef`]; `None` for a codec or language the
/// core does not know (cannot happen for a validated config).
fn pid_ref(sel: &PidSelector) -> Option<PidRef> {
    gammity_output::filter::pid_ref(sel)
}

fn si_policy(p: PassDrop) -> SiPolicy {
    match p {
        PassDrop::Pass => SiPolicy::Pass,
        PassDrop::Drop => SiPolicy::Drop,
    }
}

/// Maps `processing` onto the core's [`ProcessingSpec`]. With `has_epg` (the stream has an
/// `epg` section that generates EIT) the EIT is generated from the EPG and replaces the
/// input's, whatever `psi.eit` says; otherwise `psi.eit` applies.
#[must_use]
pub fn processing_spec(
    p: &Processing,
    pnr: Option<u16>,
    has_epg: bool,
    stream_base: &str,
    warnings: &mut Vec<String>,
) -> ProcessingSpec {
    let base = format!("{stream_base}.processing");
    let refs = |list: &[PidSelector], name: &str, warnings: &mut Vec<String>| -> Vec<PidRef> {
        let mut out = Vec::new();
        for (k, sel) in list.iter().enumerate() {
            match pid_ref(sel) {
                Some(r) => out.push(r),
                None => warnings.push(format!(
                    "{base}.{name}[{k}]: selector \"{sel}\" is not supported and ignored"
                )),
            }
        }
        out
    };
    let drop_pids = refs(&p.drop_pids, "drop_pids", warnings);
    let keep_pids = refs(&p.keep_pids, "keep_pids", warnings);
    let mut pid_map = Vec::new();
    for (k, entry) in p.pid_map.iter().enumerate() {
        match pid_ref(&entry.from) {
            Some(from) => pid_map.push(PidMapping { from, to: entry.to }),
            None => warnings.push(format!(
                "{base}.pid_map[{k}].from: selector \"{}\" is not supported and ignored",
                entry.from
            )),
        }
    }
    let langs = |list: &[String]| list.iter().filter_map(|l| lang(l)).collect::<Vec<Lang>>();

    ProcessingSpec {
        psi_mode: match p.psi.mode {
            ConfigPsiMode::Auto | ConfigPsiMode::Regenerate => PsiMode::Regenerate,
            ConfigPsiMode::Passthrough => PsiMode::Passthrough,
        },
        pnr,
        drop_pids,
        keep_pids,
        pid_map,
        pid_layout: match p.pid_layout {
            ConfigPidLayout::Preserve => PidLayout::Preserve,
            ConfigPidLayout::Normalize => PidLayout::Normalize,
        },
        languages: Languages {
            audio: langs(&p.languages.audio),
            subtitle: langs(&p.languages.subtitle),
        },
        set_pnr: p.set_pnr,
        set_tsid: p.set_tsid,
        set_onid: p.set_onid,
        tables: SiTables {
            nit: si_policy(p.psi.nit),
            eit: if has_epg {
                EitPolicy::Generate
            } else {
                match p.psi.eit_or_default(false) {
                    PassDrop::Pass => EitPolicy::Pass,
                    PassDrop::Drop => EitPolicy::Drop,
                }
            },
            cat: si_policy(p.psi.cat),
            tdt: match p.psi.tdt {
                TdtMode::Pass => TdtPolicy::Pass,
                TdtMode::Drop => TdtPolicy::Drop,
                TdtMode::Generate => TdtPolicy::Generate,
            },
            tot: p.psi.tot.as_ref().and_then(|t| {
                let offset = if t.is_auto() {
                    TotOffset::Zone(t.timezone.clone()?)
                } else {
                    TotOffset::Fixed(t.fixed_minutes()?)
                };
                Some(TotSpec {
                    country: t.country.as_bytes().try_into().ok()?,
                    region_id: t.region_id,
                    offset,
                })
            }),
        },
        pat_interval: Duration::from_millis(u64::from(p.psi.pat_interval_ms)),
        pmt_interval: Duration::from_millis(u64::from(p.psi.pmt_interval_ms)),
        sdt_interval: Duration::from_millis(u64::from(p.psi.sdt_interval_ms)),
        ca: match p.ca {
            ConfigCaMode::Auto => CaMode::Auto,
            ConfigCaMode::Strip => CaMode::Strip,
            ConfigCaMode::Pass => CaMode::Pass,
        },
        scte35: p.scte35.as_ref().map_or_else(Default::default, |s| {
            gammity_core::scte35::Scte35Spec {
                pid: s.pid,
                insert: s.insert,
            }
        }),
        ca_select: Vec::new(),
        timestamps: match p.timestamps {
            ConfigTimestamps::Continuous => Timestamps::Continuous,
            ConfigTimestamps::Passthrough => Timestamps::Passthrough,
        },
        custom_tables: custom_table_specs(
            &p.psi.custom_tables,
            &format!("{base}.psi.custom_tables"),
            warnings,
        ),
    }
}

/// The custom tables of a stream or multiplex as the runtime sends them. Disabled entries
/// are left out; an entry that cannot be encoded is left out with a warning (validation
/// reports it as an error first).
pub fn custom_table_specs(
    list: &[gammity_config::model::CustomTable],
    base: &str,
    warnings: &mut Vec<String>,
) -> Vec<gammity_core::stream::stages::CustomTableSpec> {
    use gammity_config::custom_table::{compile, label};
    use gammity_config::model::CustomTableMode;
    list.iter()
        .enumerate()
        .filter(|(_, t)| t.enabled)
        .filter_map(|(i, t)| match compile(t) {
            Ok(c) => Some(gammity_core::stream::stages::CustomTableSpec {
                label: label(t, i),
                pid: c.pid,
                interval: Duration::from_millis(u64::from(c.interval_ms)),
                replace: c.mode == CustomTableMode::Replace,
                table_id: c.table_id,
                extension: c.extension,
                sections: c.sections,
                live_time: c.live_time,
            }),
            Err(e) => {
                warnings.push(format!("{base}[{i}]: {e}; left out"));
                None
            }
        })
        .collect()
}

fn unsupported_stream_fields(stream: &Stream, base: &str, warnings: &mut Vec<String>) {
    if stream.epg.is_some() && stream.processing.psi.mode == ConfigPsiMode::Passthrough {
        warnings.push(format!(
            "{base}.epg: EIT is only generated with processing.psi.mode \"regenerate\""
        ));
    }
    if stream.play.is_some() {
        warnings.push(format!("{base}.play: access policy is not enforced yet"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_core::SessionRegistry;

    fn stream(json: &str) -> Stream {
        let text = format!(r#"{{ "version": 1, "streams": [{json}] }}"#);
        gammity_config::load_str(&text)
            .expect("valid")
            .config
            .streams
            .remove(0)
    }

    fn ctx_parts() -> (PlayRegistry, PsiVersionStore) {
        (
            PlayRegistry::new(SessionRegistry::new()),
            PsiVersionStore::new(),
        )
    }

    #[test]
    fn an_aligned_stream_gets_a_playout_handle_that_follows_the_config() {
        let (play, versions) = ctx_parts();
        let failover = Failover::default();
        let ctx = WiringCtx {
            rtmp: None,
            play: &play,
            versions: &versions,
            settings: StreamSettings::default(),
            failover: &failover,
            adapters: &[],
            descramble: None,
            softcams: &[],
            dvb: None,
            cam: None,
            simulcrypt: None,
            ffmpeg: None,
            dvr: None,
            transcode: None,
            link: None,
            link_upstreams: &[],
            service_defaults: &gammity_config::model::ServiceDefaults::default(),
            gates: None,
            standby: None,
            runtime: None,
            fallback: None,
            config_settings: None,
            cluster: None,
            align_budget: None,
            resolve: &gammity_core::ResolveGate::default(),
            output_resolve: &gammity_core::OutputResolveGate::default(),
        };
        let aligned = |min: u32| {
            stream(&format!(
                r#"{{ "id": "a", "align": {{ "min_s": {min}, "max_s": 40 }},
                     "inputs": [
                       {{ "type": "udp", "id": "u", "address": "239.0.0.1", "stable": {{}} }},
                       {{ "type": "file", "id": "f", "path": "/x.ts" }}
                     ] }}"#
            ))
        };
        let mut analyzers = StreamAnalyzers::default();
        let built = build_stream(&aligned(3), ctx, &mut analyzers);
        let handle = built.spec.align.expect("aligned");
        let config = handle.config();
        assert_eq!(config.min, Duration::from_secs(3));
        assert_eq!(config.max, Duration::from_secs(40));
        // An unwritten stable delay follows min_s, at least 10 s; it counts as the floor
        // while that input is on air.
        // It may grow to twice that (20 s, below max_s): that much comes off the maximum,
        // so both buffers together never hold more than max_s.
        assert_eq!(
            config.stable.get("u"),
            Some(&gammity_core::align::StableHold {
                delay: Duration::from_secs(10),
                max: Duration::from_secs(20),
            })
        );
        assert!(!config.stable.contains_key("f"));
        assert!(config.alone, "no cluster");
        let on_stable = config.settings_for(Some("u"));
        assert_eq!(on_stable.floor, gammity_core::align::MIN_FLOOR);
        assert_eq!(on_stable.max, Duration::from_secs(20));
        assert_eq!(config.settings_for(Some("f")).floor, Duration::from_secs(3));
        // A rebuild with other values updates the same handle (live).
        let built = build_stream(&aligned(5), ctx, &mut analyzers);
        assert!(built.spec.align.expect("aligned").same(&handle));
        assert_eq!(handle.config().min, Duration::from_secs(5));
        // Without align: no handle, today's path.
        let plain =
            stream(r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }] }"#);
        let built = build_stream(&plain, ctx, &mut analyzers);
        assert!(built.spec.align.is_none());
        assert!(analyzers.align.is_none());
    }

    #[test]
    fn maps_processing_with_selectors_and_set_fields() {
        let s = stream(
            r#"{ "id": "a", "name": "Display",
                 "inputs": [{ "type": "file", "id": "f", "path": "/x.ts", "pnr": 7 }],
                 "processing": {
                    "psi": { "pat_interval_ms": 200, "nit": "pass", "tdt": "generate" },
                    "drop_pids": [300, "teletext", "codec:ac3"],
                    "pid_map": [{ "from": 256, "to": 512 }, { "from": "audio#1", "to": 513 },
                                { "from": "audio:mp2a:de#1", "to": 514 }],
                    "set_pnr": 9, "set_tsid": 5, "set_onid": 6,
                    "pid_layout": "normalize",
                    "languages": { "audio": ["nld", "eng"], "subtitle": ["nld"] }
                 } }"#,
        );
        let mut warnings = Vec::new();
        let spec = processing_spec(&s.processing, Some(7), false, "streams[a]", &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(spec.pnr, Some(7));
        assert_eq!(
            spec.drop_pids,
            vec![
                PidRef::Pid(300),
                PidRef::Teletext,
                PidRef::Codec(gammity_core::stream::stages::codec_by_name("ac3").expect("ac3"))
            ]
        );
        assert_eq!(
            spec.pid_map,
            vec![
                PidMapping {
                    from: PidRef::Pid(256),
                    to: 512
                },
                PidMapping {
                    from: PidRef::AudioIndex(1),
                    to: 513
                },
                PidMapping {
                    from: PidRef::Select(gammity_core::stream::stages::StreamSelect {
                        kind: gammity_core::stream::stages::SelectKind::Audio,
                        codec: Some(gammity_ts::Codec::Mpeg2Audio),
                        lang: Some(*b"deu"),
                        index: Some(1),
                    }),
                    to: 514
                }
            ]
        );
        assert_eq!(
            (spec.set_pnr, spec.set_tsid, spec.set_onid),
            (Some(9), Some(5), Some(6))
        );
        assert_eq!(spec.pid_layout, PidLayout::Normalize);
        assert_eq!(spec.languages.audio, vec![*b"nld", *b"eng"]);
        assert_eq!(spec.languages.subtitle, vec![*b"nld"]);
        assert_eq!(spec.tables.nit, SiPolicy::Pass);
        assert_eq!(spec.tables.eit, EitPolicy::Pass);
        assert_eq!(spec.tables.tdt, TdtPolicy::Generate);
        assert_eq!(spec.pat_interval, Duration::from_millis(200));
        assert_eq!(spec.sdt_interval, Duration::from_millis(500));
        // With an `epg` section the EIT is generated.
        let with_epg = processing_spec(&s.processing, None, true, "streams[a]", &mut warnings);
        assert_eq!(with_epg.tables.eit, EitPolicy::Generate);
        let service = service_spec(&s, &gammity_config::model::ServiceDefaults::default());
        assert_eq!(service.name, None);
        assert_eq!(service.fallback_name, "Display");
    }

    #[test]
    fn every_config_codec_name_is_known_to_the_core() {
        for name in gammity_config::model::CODEC_NAMES {
            assert!(
                gammity_core::stream::stages::codec_by_name(name).is_some(),
                "{name}"
            );
        }
        assert_eq!(
            gammity_config::model::CODEC_NAMES.len(),
            gammity_core::stream::stages::CODEC_NAMES.len()
        );
    }

    #[test]
    fn rebuilding_updates_the_live_service() {
        let (play, versions) = ctx_parts();
        let failover = Failover::default();
        let ctx = WiringCtx {
            rtmp: None,
            play: &play,
            versions: &versions,
            settings: StreamSettings::default(),
            failover: &failover,
            adapters: &[],
            descramble: None,
            softcams: &[],
            dvb: None,
            cam: None,
            simulcrypt: None,
            ffmpeg: None,
            dvr: None,
            transcode: None,
            link: None,
            link_upstreams: &[],
            resolve: &gammity_core::ResolveGate::default(),
            output_resolve: &gammity_core::OutputResolveGate::default(),
            service_defaults: &gammity_config::model::ServiceDefaults::default(),
            gates: None,
            standby: None,
            runtime: None,
            fallback: None,
            config_settings: None,
            cluster: None,
            align_budget: None,
        };
        let mut analyzers = StreamAnalyzers::default();
        let a = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "processing": { "service": { "name": "One" } } }"#,
        );
        let _ = build_stream(&a, ctx, &mut analyzers);
        assert_eq!(analyzers.service.get().name.as_deref(), Some("One"));
        let b = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "processing": { "service": { "name": "Two" } } }"#,
        );
        let _ = build_stream(&b, ctx, &mut analyzers);
        assert_eq!(analyzers.service.get().name.as_deref(), Some("Two"));
    }

    #[test]
    fn every_usable_input_is_a_slot_with_its_priority() {
        let (play, versions) = ctx_parts();
        let failover = Failover::default();
        let ctx = WiringCtx {
            rtmp: None,
            play: &play,
            versions: &versions,
            settings: StreamSettings::default(),
            failover: &failover,
            adapters: &[],
            descramble: None,
            softcams: &[],
            dvb: None,
            cam: None,
            simulcrypt: None,
            ffmpeg: None,
            dvr: None,
            transcode: None,
            link: None,
            link_upstreams: &[],
            resolve: &gammity_core::ResolveGate::default(),
            output_resolve: &gammity_core::OutputResolveGate::default(),
            service_defaults: &gammity_config::model::ServiceDefaults::default(),
            gates: None,
            standby: None,
            runtime: None,
            fallback: None,
            config_settings: None,
            cluster: None,
            align_budget: None,
        };
        let s = stream(
            r#"{ "id": "a",
                 "inputs": [
                   { "type": "file", "id": "off", "path": "/x.ts", "enabled": false },
                   { "type": "file", "id": "f", "path": "/y.ts", "pnr": 3 },
                   { "type": "file", "id": "g", "path": "/z.ts", "priority": 1 }
                 ],
                 "outputs": [
                   { "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 },
                   { "type": "http_ts", "id": "h", "enabled": false }
                 ] }"#,
        );
        let mut analyzers = StreamAnalyzers::default();
        let built = build_stream(&s, ctx, &mut analyzers);
        assert_eq!(built.runtime.status, StreamStatus::Running);
        let ids: Vec<&str> = built.spec.inputs.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["f", "g"]);
        // Priority: configured, else the position in the list (disabled inputs count).
        let prios: Vec<u32> = built.spec.inputs.iter().map(|i| i.priority).collect();
        assert_eq!(prios, vec![2, 1]);
        assert_eq!(built.spec.inputs[0].pnr, Some(3));
        let slots: Vec<Option<usize>> = built.runtime.inputs.iter().map(|i| i.slot).collect();
        assert_eq!(slots, vec![None, Some(0), Some(1)]);
        let rt_prios: Vec<u32> = built.runtime.inputs.iter().map(|i| i.priority).collect();
        assert_eq!(rt_prios, vec![1, 2, 1]);
        assert!(built.runtime.inputs[1].analyzer.is_some());
        assert_eq!(built.spec.outputs.len(), 1);
        assert!(
            !built
                .runtime
                .warnings
                .iter()
                .any(|w| w.contains("redundancy"))
        );
        // A rebuild keeps the analyzer handles of unchanged inputs.
        let first = built.spec.inputs[1].analyzer.clone();
        let mut packet = [0xFFu8; 188];
        packet[..4].copy_from_slice(&[0x47, 0x01, 0x00, 0x10]);
        gammity_core::Analyzer::new(first).feed(&packet, tokio::time::Instant::now());
        let again = build_stream(&s, ctx, &mut analyzers);
        assert_eq!(again.spec.inputs[1].analyzer.packets(), 1, "same handle");
        assert_eq!(analyzers.inputs.len(), 2);

        let none = stream(
            r#"{ "id": "b", "inputs": [{ "type": "file", "id": "off", "path": "/x.ts", "enabled": false }] }"#,
        );
        let built = build_stream(&none, ctx, &mut StreamAnalyzers::default());
        assert!(matches!(built.runtime.status, StreamStatus::Failed { .. }));
        assert!(built.spec.inputs.is_empty());

        // No inputs at all: nothing failed, the stream waits for its first input.
        let empty = stream(r#"{ "id": "c", "inputs": [] }"#);
        let built = build_stream(&empty, ctx, &mut StreamAnalyzers::default());
        assert_eq!(built.runtime.status, StreamStatus::Running);
        assert!(built.spec.inputs.is_empty() && built.runtime.inputs.is_empty());
    }

    #[test]
    fn a_stable_input_is_wrapped_with_its_redundant_partner() {
        let (play, versions) = ctx_parts();
        let failover = Failover::default();
        let ctx = WiringCtx {
            rtmp: None,
            play: &play,
            versions: &versions,
            settings: StreamSettings::default(),
            failover: &failover,
            adapters: &[],
            descramble: None,
            softcams: &[],
            dvb: None,
            cam: None,
            simulcrypt: None,
            ffmpeg: None,
            dvr: None,
            transcode: None,
            link: None,
            link_upstreams: &[],
            resolve: &gammity_core::ResolveGate::default(),
            output_resolve: &gammity_core::OutputResolveGate::default(),
            service_defaults: &gammity_config::model::ServiceDefaults::default(),
            gates: None,
            standby: None,
            runtime: None,
            fallback: None,
            config_settings: None,
            cluster: None,
            align_budget: None,
        };
        let s = stream(
            r#"{ "id": "a",
                 "inputs": [
                   { "type": "hls", "id": "a", "url": "http://cdn-a.test/live.m3u8",
                     "stable": { "delay_s": 20, "hold_s": 8, "redundant": ["b"] } },
                   { "type": "hls", "id": "b", "url": "http://cdn-b.test/live.m3u8", "enabled": false },
                   { "type": "hls", "id": "c", "url": "http://cdn-c.test/live.m3u8" }
                 ] }"#,
        );
        let built = build_stream(&s, ctx, &mut StreamAnalyzers::default());
        let ids: Vec<&str> = built.spec.inputs.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c"]);
        let stable = &built.spec.inputs[0];
        let report = stable.source.stable_report().expect("a stable source");
        assert_eq!(report.members.len(), 2);
        assert_eq!(report.delay, Duration::from_secs(20));
        assert!(stable.source.key().display().contains("cdn-b.test"));
        assert!(stable.source.fetch_report().is_some());
        // The buffer fills before anything comes out; the hold time widens no_data.
        let plain = &built.spec.inputs[1];
        assert_eq!(
            stable.initial_delay,
            plain.initial_delay + Duration::from_secs(20)
        );
        assert_eq!(stable.no_data_after, Duration::from_secs(8));
        assert!(plain.source.stable_report().is_none());
    }

    #[test]
    fn descrambling_inputs_fail_on_scrambled_unless_fail_on_is_explicit() {
        let (play, versions) = ctx_parts();
        let global = Failover::default();
        let build = |s: &Stream, global: &Failover| {
            let ctx = WiringCtx {
                rtmp: None,
                play: &play,
                versions: &versions,
                settings: StreamSettings::default(),
                failover: global,
                adapters: &[],
                descramble: None,
                softcams: &[],
                dvb: None,
                cam: None,
                simulcrypt: None,
                ffmpeg: None,
                dvr: None,
                transcode: None,
                link: None,
                link_upstreams: &[],
                resolve: &gammity_core::ResolveGate::default(),
                output_resolve: &gammity_core::OutputResolveGate::default(),
                service_defaults: &gammity_config::model::ServiceDefaults::default(),
                gates: None,
                standby: None,
                runtime: None,
                fallback: None,
                config_settings: None,
                cluster: None,
                align_budget: None,
            };
            let mut analyzers = StreamAnalyzers::default();
            let _ = build_stream(s, ctx, &mut analyzers);
            analyzers.backup.policy().fail_on
        };
        let biss = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts",
                 "descramble": { "type": "biss", "key": "112233445566" } }] }"#,
        );
        let f = build(&biss, &global);
        assert!(
            f.no_data && f.no_psi && f.scrambled,
            "default gets scrambled: {f:?}"
        );

        let plain =
            stream(r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }] }"#);
        assert!(
            !build(&plain, &global).scrambled,
            "clear inputs keep the default"
        );

        let explicit = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts",
                 "descramble": { "type": "biss", "key": "112233445566" } }],
                 "backup": { "fail_on": ["no_data"] } }"#,
        );
        let f = build(&explicit, &global);
        assert!(
            f.no_data && !f.no_psi && !f.scrambled,
            "stream fail_on wins: {f:?}"
        );

        let global_explicit = Failover {
            fail_on: vec![gammity_config::model::FailOn::NoPsi],
            ..Failover::default()
        };
        let f = build(&biss, &global_explicit);
        assert!(
            !f.no_data && f.no_psi && !f.scrambled,
            "global fail_on wins: {f:?}"
        );
    }

    #[test]
    fn the_descramble_chain_is_input_then_adapter_then_global() {
        use gammity_config::model::DescrambleSource;
        let adapters: Vec<Adapter> = serde_json::from_str(
            r#"[{ "id": "a1", "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8 },
                  "descramble": { "type": "biss", "key": "112233445566" } },
                { "id": "a2", "tune": { "system": "dvbt2", "frequency_mhz": 506, "bandwidth_mhz": 8 } }]"#,
        )
        .expect("adapters");
        let global: Descramble =
            serde_json::from_str(r#"{ "type": "cam", "cams": ["c1"] }"#).expect("global");
        let s: Stream = serde_json::from_str(
            r#"{ "id": "a", "inputs": [
                { "type": "dvb", "id": "own", "adapter": "a1", "pnr": 1,
                  "descramble": { "type": "none" } },
                { "type": "dvb", "id": "adapter", "adapter": "a1", "pnr": 2 },
                { "type": "dvb", "id": "global", "adapter": "a2", "pnr": 3 },
                { "type": "file", "id": "f", "path": "/x.ts" }
            ] }"#,
        )
        .expect("stream");
        let at = |n: usize| effective_descramble(&s.inputs[n], &adapters, Some(&global));
        assert!(
            at(0).is_none(),
            "an explicit none wins over adapter and global"
        );
        assert_eq!(
            at(1).expect("adapter").source,
            DescrambleSource::Adapter("a1".into())
        );
        assert_eq!(at(2).expect("global").source, DescrambleSource::Global);
        assert_eq!(at(3).expect("global").source, DescrambleSource::Global);
        assert!(effective_descramble(&s.inputs[2], &adapters, None).is_none());
    }

    #[test]
    fn no_data_after_defaults_per_input_type_and_overrides() {
        use gammity_config::model::default_no_data_after_ms;
        for kind in ["http", "hls", "srt", "rtsp", "rtmp"] {
            assert_eq!(default_no_data_after_ms(kind), 2000, "{kind}");
        }
        for kind in ["udp", "dvb", "file", "stream", "image"] {
            assert_eq!(default_no_data_after_ms(kind), 1000, "{kind}");
        }
        let global: Failover =
            serde_json::from_str(r#"{ "no_data_after_ms": 4000 }"#).expect("failover");
        let plain =
            stream(r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }] }"#);
        assert_eq!(
            backup_policy(&plain, &global, &[], None).no_data_after,
            Some(Duration::from_millis(4000))
        );
        let over = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "backup": { "no_data_after_ms": 700 } }"#,
        );
        assert_eq!(
            backup_policy(&over, &global, &[], None).no_data_after,
            Some(Duration::from_millis(700))
        );
    }

    #[test]
    fn backup_policy_merges_global_defaults_and_stream_overrides() {
        use gammity_core::stream::backup::{AllFailed, BackupMode};
        let global: Failover = serde_json::from_str(
            r#"{ "down_after_s": 3, "return_after_s": 20, "warm_standby": true,
                 "fail_on": ["no_data"] }"#,
        )
        .expect("failover");
        let plain =
            stream(r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }] }"#);
        let p = backup_policy(&plain, &global, &[], None);
        assert_eq!(p.mode, BackupMode::Active);
        assert_eq!(p.down_after, Duration::from_secs(3));
        assert_eq!(p.return_after, Duration::from_secs(20));
        assert_eq!(p.start_delay, Duration::from_secs(5));
        assert_eq!(p.initial_delay, None);
        assert_eq!(p.no_data_after, None, "per-input default applies");
        assert!(p.warm_standby);
        assert!(p.fail_on.no_data && !p.fail_on.no_psi);

        let over = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "backup": { "mode": "passive", "down_after_s": 7, "warm_standby": false,
                             "on_all_failed": "stop", "initial_delay_s": 2,
                             "fail_on": ["no_psi", "scrambled"] } }"#,
        );
        let p = backup_policy(&over, &global, &[], None);
        assert_eq!(p.mode, BackupMode::Passive);
        assert_eq!(p.down_after, Duration::from_secs(7));
        assert_eq!(p.return_after, Duration::from_secs(20), "global value");
        assert_eq!(p.initial_delay, Some(Duration::from_secs(2)));
        assert_eq!(p.on_all_failed, AllFailed::Stop);
        assert!(!p.warm_standby);
        assert!(!p.fail_on.no_data && p.fail_on.no_psi && p.fail_on.scrambled);

        // Building a stream pushes its policy into the live handle.
        let (play, versions) = ctx_parts();
        let ctx = WiringCtx {
            rtmp: None,
            play: &play,
            versions: &versions,
            settings: StreamSettings::default(),
            failover: &global,
            adapters: &[],
            descramble: None,
            softcams: &[],
            dvb: None,
            cam: None,
            simulcrypt: None,
            ffmpeg: None,
            dvr: None,
            transcode: None,
            link: None,
            link_upstreams: &[],
            resolve: &gammity_core::ResolveGate::default(),
            output_resolve: &gammity_core::OutputResolveGate::default(),
            service_defaults: &gammity_config::model::ServiceDefaults::default(),
            gates: None,
            standby: None,
            runtime: None,
            fallback: None,
            config_settings: None,
            cluster: None,
            align_budget: None,
        };
        let mut analyzers = StreamAnalyzers::default();
        let _ = build_stream(&over, ctx, &mut analyzers);
        assert_eq!(analyzers.backup.policy(), p);
    }

    #[test]
    fn fingerprint_follows_the_output_config() {
        let a = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 },
                             { "type": "udp", "id": "u2", "address": "127.0.0.1", "port": 5001 }] }"#,
        );
        let fa = output_fingerprint(&a.outputs[0]);
        assert_eq!(fa, output_fingerprint(&a.outputs[0].clone()));
        assert_ne!(fa, output_fingerprint(&a.outputs[1]));
    }

    /// `output.resolve`: the hook and its params are part of the fingerprint (a change
    /// restarts the output); what the hook answers never is.
    #[test]
    fn fingerprint_follows_the_resolve_binding() {
        let with = |hook: &str, bucket: &str| {
            let output: Output = serde_json::from_value(serde_json::json!({
                "type": "http_push", "id": "p", "url": "https://h.example.net/x",
                "resolve": { "hook": hook, "params": { "bucket": bucket } }
            }))
            .unwrap();
            output_fingerprint(&output)
        };
        assert_eq!(with("vault", "b1"), with("vault", "b1"));
        assert_ne!(with("vault", "b1"), with("vault", "b2"));
        assert_ne!(with("vault", "b1"), with("other", "b1"));
    }

    /// A new key of the provider changes the fingerprint of an encrypting output (it
    /// restarts with the new key), not of the others.
    #[test]
    fn a_new_drm_key_changes_the_fingerprint_of_the_encrypting_outputs() {
        let a: gammity_config::model::Stream = serde_json::from_str(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "outputs": [{ "type": "dash", "id": "d", "drm": { "provider": "p" } },
                             { "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }] }"#,
        )
        .unwrap();
        let config = |key: &str| -> gammity_config::model::Config {
            serde_json::from_value(serde_json::json!({
                "version": 1,
                "drm": { "providers": [{ "id": "p", "type": "static",
                    "keys": [{ "key_id": "0123456789abcdef0123456789abcdef", "key": key }] }] }
            }))
            .unwrap()
        };
        let play = PlayRegistry::default();
        play.drm()
            .configure(&config("00112233445566778899aabbccddeeff"));
        let (d1, u1) = (
            stream_output_fingerprint(&a.outputs[0], &play),
            stream_output_fingerprint(&a.outputs[1], &play),
        );
        // The same keys again: unchanged.
        play.drm()
            .configure(&config("00112233445566778899aabbccddeeff"));
        assert_eq!(d1, stream_output_fingerprint(&a.outputs[0], &play));
        play.drm()
            .configure(&config("ffeeddccbbaa99887766554433221100"));
        assert_ne!(d1, stream_output_fingerprint(&a.outputs[0], &play));
        assert_eq!(u1, stream_output_fingerprint(&a.outputs[1], &play));
    }
}
