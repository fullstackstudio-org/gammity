//! Mapping of the config model onto the runtime model of `gammity-core`.
//!
//! Pure functions, no tasks: [`build_stream`] turns one [`Stream`] of the config into a
//! [`StreamSpec`] for the supervisor plus the [`StreamRuntime`] record for the API. Parts of
//! the config that this build does not implement yet (redundancy, ...) are ignored with a
//! warning instead of failing the stream; problems that make an input or output unusable are
//! recorded in the runtime record.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{
    Input, Output, PassDrop, PidLayout as ConfigPidLayout, PidSelector, Processing,
    PsiMode as ConfigPsiMode, Settings, Stream, TdtMode,
};
use gammity_core::stream::stages::{
    Lang, Languages, LiveService, PidLayout, PidRef, ServiceSpec, SiPolicy, SiTables, TdtPolicy,
    codec_by_name,
};
use gammity_core::{
    AnalyzerHandle, Demand, InputRuntime, InputSlotSpec, OutputId, OutputProblem, OutputSpec,
    PidMapping, ProcessingSpec, ProcessorFactory, PsiMode, PsiVersionStore, SourceFactory,
    StreamId, StreamMeta, StreamRuntime, StreamSettings, StreamSpec, StreamStatus,
};
use gammity_output::PlayRegistry;

/// Everything [`build_stream`] needs besides the stream itself.
#[derive(Debug, Clone, Copy)]
pub struct WiringCtx<'a> {
    /// Registry the HTTP-TS outputs register their paths in.
    pub play: &'a PlayRegistry,
    /// PSI versions that survive stream restarts.
    pub versions: &'a PsiVersionStore,
    /// Datapath tunables for every stream.
    pub settings: StreamSettings,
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
}

/// One input the stream task uses, for the caller to attach an input analyzer to.
#[derive(Debug, Clone)]
pub struct UsedInput {
    /// Input id from the config.
    pub id: String,
    /// Slot index in the stream task.
    pub slot: usize,
    /// The source factory (shared with the stream task through the source registry).
    pub factory: Arc<dyn SourceFactory>,
}

/// Result of [`build_stream`].
#[derive(Debug)]
pub struct BuiltStream {
    /// What the supervisor runs.
    pub spec: StreamSpec,
    /// What the API shows (input analyzers are filled in by the caller).
    pub runtime: StreamRuntime,
    /// The inputs the stream task uses.
    pub used_inputs: Vec<UsedInput>,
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

/// Fingerprint of an output: a hash of its canonical JSON. A change restarts the output.
#[must_use]
pub fn output_fingerprint(output: &Output) -> u64 {
    let json = serde_json::to_string(output).unwrap_or_default();
    let mut h = DefaultHasher::new();
    json.hash(&mut h);
    h.finish()
}

/// Builds the runtime description of one (enabled) stream.
///
/// For now one input is used: the first enabled input whose driver exists. All inputs are
/// listed in the runtime record. A stream without a usable input is still built (without
/// inputs, so it emits nothing) and gets [`StreamStatus::Failed`].
#[must_use]
pub fn build_stream(
    stream: &Stream,
    ctx: WiringCtx<'_>,
    analyzers: &StreamAnalyzers,
) -> BuiltStream {
    let id = StreamId::new(&stream.id);
    let base = format!("streams[id={}]", stream.id);
    let mut warnings = Vec::new();

    let mut inputs = Vec::new();
    let mut slots = Vec::new();
    let mut used_inputs = Vec::new();
    let mut chosen: Option<&Input> = None;
    for input in &stream.inputs {
        let mut rt = InputRuntime {
            id: input.id().to_owned(),
            kind: input.kind().to_owned(),
            enabled: input.enabled(),
            slot: None,
            source: None,
            analyzer: None,
            error: None,
        };
        if input.enabled() {
            match gammity_input::factory_for(input) {
                Ok(factory) => {
                    rt.source = Some(factory.key());
                    if chosen.is_none() {
                        let slot = slots.len();
                        rt.slot = Some(slot);
                        slots.push(InputSlotSpec {
                            source: Arc::clone(&factory),
                            demand: input
                                .pnr()
                                .map_or_else(Demand::all, |p| Demand::programs([p])),
                        });
                        used_inputs.push(UsedInput {
                            id: input.id().to_owned(),
                            slot,
                            factory,
                        });
                        chosen = Some(input);
                    }
                }
                Err(e) => rt.error = Some(e.to_string()),
            }
        }
        inputs.push(rt);
    }
    let enabled = stream.inputs.iter().filter(|i| i.enabled()).count();
    if enabled > 1 {
        warnings.push(format!(
            "{base}.inputs: redundantie wordt nog niet ondersteund; alleen de eerste bruikbare input wordt gebruikt"
        ));
    }
    let status = if chosen.is_some() {
        StreamStatus::Running
    } else {
        let reasons: Vec<String> = inputs
            .iter()
            .filter_map(|i| i.error.as_ref().map(|e| format!("{}: {e}", i.id)))
            .collect();
        StreamStatus::Failed {
            reason: if reasons.is_empty() {
                "geen ingeschakelde input".to_owned()
            } else {
                format!("no usable input ({})", reasons.join("; "))
            },
        }
    };

    let processing = processing_spec(
        &stream.processing,
        chosen.and_then(Input::pnr),
        stream.epg.is_some(),
        &base,
        &mut warnings,
    );
    unsupported_stream_fields(stream, &base, &mut warnings);
    analyzers.service.set(service_spec(stream));
    let pipeline = ProcessorFactory::new(processing)
        .with_version_store(ctx.versions.clone(), id.clone())
        .with_output_analyzer(analyzers.output.clone())
        .with_service(analyzers.service.clone());

    let mut outputs = Vec::new();
    let mut output_problems = Vec::new();
    for output in stream.outputs.iter().filter(|o| o.enabled()) {
        match gammity_output::factory_for(&stream.id, output, ctx.play) {
            Ok(factory) => outputs.push(OutputSpec {
                id: OutputId::new(output.id()),
                fingerprint: output_fingerprint(output),
                factory,
            }),
            Err(e) => output_problems.push(OutputProblem {
                id: OutputId::new(output.id()),
                reason: e.to_string(),
            }),
        }
    }

    let spec = StreamSpec {
        id: id.clone(),
        meta: StreamMeta {
            name: stream.name.clone().unwrap_or_else(|| stream.id.clone()),
        },
        inputs: slots,
        pipeline: Arc::new(pipeline),
        outputs,
        settings: ctx.settings,
    };
    let runtime = StreamRuntime {
        id,
        status,
        inputs,
        output_analyzer: analyzers.output.clone(),
        output_problems,
        warnings,
    };
    BuiltStream {
        spec,
        runtime,
        used_inputs,
    }
}

/// The SDT service settings of a stream: `processing.service`, with the stream's display name
/// as the fallback name.
#[must_use]
pub fn service_spec(stream: &Stream) -> ServiceSpec {
    let service = &stream.processing.service;
    ServiceSpec {
        name: service.name.clone(),
        provider: service.provider.clone(),
        service_type: service.service_type,
        fallback_name: stream.name.clone().unwrap_or_else(|| stream.id.clone()),
    }
}

/// A config language code (validated: three lowercase letters).
fn lang(code: &str) -> Option<Lang> {
    code.as_bytes().try_into().ok()
}

/// Maps a config PID selector onto the core's [`PidRef`]; `None` for a codec or language the
/// core does not know (cannot happen for a validated config).
fn pid_ref(sel: &PidSelector) -> Option<PidRef> {
    Some(match sel {
        PidSelector::Pid(pid) => PidRef::Pid(*pid),
        PidSelector::Pmt => PidRef::Pmt,
        PidSelector::Pcr => PidRef::Pcr,
        PidSelector::Video => PidRef::Video,
        PidSelector::Audio => PidRef::Audio,
        PidSelector::AudioLang(l) => PidRef::AudioLang(lang(l)?),
        PidSelector::AudioIndex(n) => PidRef::AudioIndex(*n),
        PidSelector::Subtitle => PidRef::Subtitle,
        PidSelector::SubtitleLang(l) => PidRef::SubtitleLang(lang(l)?),
        PidSelector::Teletext => PidRef::Teletext,
        PidSelector::Codec(name) => PidRef::Codec(codec_by_name(name)?),
    })
}

fn si_policy(p: PassDrop) -> SiPolicy {
    match p {
        PassDrop::Pass => SiPolicy::Pass,
        PassDrop::Drop => SiPolicy::Drop,
    }
}

/// Maps `processing` onto the core's [`ProcessingSpec`]. `has_epg` decides the EIT default.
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
            ConfigPsiMode::Regenerate => PsiMode::Regenerate,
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
            eit: si_policy(p.psi.eit_or_default(has_epg)),
            cat: si_policy(p.psi.cat),
            tdt: match p.psi.tdt {
                TdtMode::Pass => TdtPolicy::Pass,
                TdtMode::Drop => TdtPolicy::Drop,
                TdtMode::Generate => TdtPolicy::Generate,
            },
        },
        pat_interval: Duration::from_millis(u64::from(p.psi.pat_interval_ms)),
        pmt_interval: Duration::from_millis(u64::from(p.psi.pmt_interval_ms)),
        sdt_interval: Duration::from_millis(u64::from(p.psi.sdt_interval_ms)),
    }
}

fn unsupported_stream_fields(stream: &Stream, base: &str, warnings: &mut Vec<String>) {
    if stream.on_demand.is_some() {
        warnings.push(format!(
            "{base}.on_demand: wordt nog niet ondersteund; de stream draait altijd"
        ));
    }
    if stream.epg.is_some() {
        warnings.push(format!(
            "{base}.epg: wordt nog niet ondersteund en genegeerd"
        ));
    }
    if stream.play.is_some() {
        warnings.push(format!(
            "{base}.play: toegangsbeleid wordt nog niet afgedwongen"
        ));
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
    fn maps_processing_with_selectors_and_set_fields() {
        let s = stream(
            r#"{ "id": "a", "name": "Display",
                 "inputs": [{ "type": "file", "id": "f", "path": "/x.ts", "pnr": 7 }],
                 "processing": {
                    "psi": { "pat_interval_ms": 200, "nit": "pass", "tdt": "generate" },
                    "drop_pids": [300, "teletext", "codec:ac3"],
                    "pid_map": [{ "from": 256, "to": 512 }, { "from": "audio#1", "to": 513 }],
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
                PidRef::Codec(codec_by_name("ac3").expect("ac3"))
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
        assert_eq!(spec.tables.eit, SiPolicy::Pass);
        assert_eq!(spec.tables.tdt, TdtPolicy::Generate);
        assert_eq!(spec.pat_interval, Duration::from_millis(200));
        assert_eq!(spec.sdt_interval, Duration::from_millis(500));
        // The EIT default flips with an `epg` section.
        let with_epg = processing_spec(&s.processing, None, true, "streams[a]", &mut warnings);
        assert_eq!(with_epg.tables.eit, SiPolicy::Drop);
        let service = service_spec(&s);
        assert_eq!(service.name, None);
        assert_eq!(service.fallback_name, "Display");
    }

    #[test]
    fn every_config_codec_name_is_known_to_the_core() {
        for name in gammity_config::model::CODEC_NAMES {
            assert!(codec_by_name(name).is_some(), "{name}");
        }
        assert_eq!(
            gammity_config::model::CODEC_NAMES.len(),
            gammity_core::stream::stages::CODEC_NAMES.len()
        );
    }

    #[test]
    fn rebuilding_updates_the_live_service() {
        let (play, versions) = ctx_parts();
        let ctx = WiringCtx {
            play: &play,
            versions: &versions,
            settings: StreamSettings::default(),
        };
        let analyzers = StreamAnalyzers::default();
        let a = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "processing": { "service": { "name": "One" } } }"#,
        );
        let _ = build_stream(&a, ctx, &analyzers);
        assert_eq!(analyzers.service.get().name.as_deref(), Some("One"));
        let b = stream(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "processing": { "service": { "name": "Two" } } }"#,
        );
        let _ = build_stream(&b, ctx, &analyzers);
        assert_eq!(analyzers.service.get().name.as_deref(), Some("Two"));
    }

    #[test]
    fn first_usable_input_and_failed_status() {
        let (play, versions) = ctx_parts();
        let ctx = WiringCtx {
            play: &play,
            versions: &versions,
            settings: StreamSettings::default(),
        };
        let s = stream(
            r#"{ "id": "a",
                 "inputs": [
                   { "type": "file", "id": "off", "path": "/x.ts", "enabled": false },
                   { "type": "file", "id": "f", "path": "/y.ts" },
                   { "type": "file", "id": "g", "path": "/z.ts" }
                 ],
                 "outputs": [
                   { "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 },
                   { "type": "http_ts", "id": "h", "enabled": false }
                 ] }"#,
        );
        let built = build_stream(&s, ctx, &StreamAnalyzers::default());
        assert_eq!(built.runtime.status, StreamStatus::Running);
        assert_eq!(built.spec.inputs.len(), 1);
        assert_eq!(built.used_inputs[0].id, "f");
        let slots: Vec<Option<usize>> = built.runtime.inputs.iter().map(|i| i.slot).collect();
        assert_eq!(slots, vec![None, Some(0), None]);
        assert_eq!(built.spec.outputs.len(), 1);
        assert!(
            built
                .runtime
                .warnings
                .iter()
                .any(|w| w.contains("redundantie"))
        );

        let none = stream(
            r#"{ "id": "b", "inputs": [{ "type": "file", "id": "off", "path": "/x.ts", "enabled": false }] }"#,
        );
        let built = build_stream(&none, ctx, &StreamAnalyzers::default());
        assert!(matches!(built.runtime.status, StreamStatus::Failed { .. }));
        assert!(built.spec.inputs.is_empty());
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
}
