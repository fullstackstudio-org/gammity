//! Mapping of the config model onto the runtime model of `gammity-core`.
//!
//! Pure functions, no tasks: [`build_stream`] turns one [`Stream`] of the config into a
//! [`StreamSpec`] for the supervisor plus the [`StreamRuntime`] record for the API. Parts of
//! the config that this build does not implement yet (redundancy, symbolic PID selectors,
//! `set_*` fields, SDT/EIT handling, ...) are ignored with a warning instead of failing the
//! stream; problems that make an input or output unusable are recorded in the runtime record.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{
    Input, Output, PassDrop, PidLayout, PidSelector, Processing, PsiMode as ConfigPsiMode,
    ServiceInfo, Settings, Stream, TdtMode,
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

/// The analyzer handles of a stream, kept by the caller across restarts so counters do not
/// reset on a hot reload.
#[derive(Debug, Clone, Default)]
pub struct StreamAnalyzers {
    /// Analyzer of the outgoing TS.
    pub output: AnalyzerHandle,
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
                format!("geen bruikbare input ({})", reasons.join("; "))
            },
        }
    };

    let processing = processing_spec(
        &stream.processing,
        chosen.and_then(Input::pnr),
        &base,
        &mut warnings,
    );
    unsupported_stream_fields(stream, &base, &mut warnings);
    let pipeline = ProcessorFactory::new(processing)
        .with_version_store(ctx.versions.clone(), id.clone())
        .with_output_analyzer(analyzers.output.clone());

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

/// Maps `processing` onto the core's numeric [`ProcessingSpec`]. Symbolic selectors and
/// fields of later phases are ignored with a warning.
#[must_use]
pub fn processing_spec(
    p: &Processing,
    pnr: Option<u16>,
    stream_base: &str,
    warnings: &mut Vec<String>,
) -> ProcessingSpec {
    let base = format!("{stream_base}.processing");
    let numeric = |list: &[PidSelector], name: &str, warnings: &mut Vec<String>| -> Vec<u16> {
        let mut out = Vec::new();
        for (k, sel) in list.iter().enumerate() {
            match sel {
                PidSelector::Pid(pid) => out.push(*pid),
                other => warnings.push(format!(
                    "{base}.{name}[{k}]: selector \"{other}\" wordt nog niet ondersteund en genegeerd"
                )),
            }
        }
        out
    };
    let drop_pids = numeric(&p.drop_pids, "drop_pids", warnings);
    let keep_pids = numeric(&p.keep_pids, "keep_pids", warnings);
    let mut pid_map = Vec::new();
    for (k, entry) in p.pid_map.iter().enumerate() {
        match entry.from {
            PidSelector::Pid(from) => pid_map.push(PidMapping { from, to: entry.to }),
            ref other => warnings.push(format!(
                "{base}.pid_map[{k}].from: selector \"{other}\" wordt nog niet ondersteund en genegeerd"
            )),
        }
    }

    let mut unsupported = |set: bool, name: &str| {
        if set {
            warnings.push(format!(
                "{base}.{name}: wordt nog niet ondersteund en genegeerd"
            ));
        }
    };
    unsupported(p.set_pnr.is_some(), "set_pnr");
    unsupported(p.set_tsid.is_some(), "set_tsid");
    unsupported(p.set_onid.is_some(), "set_onid");
    unsupported(p.service != ServiceInfo::default(), "service");
    unsupported(p.pid_layout == PidLayout::Normalize, "pid_layout");
    unsupported(!p.languages.audio.is_empty(), "languages");
    unsupported(p.psi.nit != PassDrop::Drop, "psi.nit");
    unsupported(p.psi.cat != PassDrop::Drop, "psi.cat");
    unsupported(p.psi.eit.is_some(), "psi.eit");
    unsupported(p.psi.tdt != TdtMode::Pass, "psi.tdt");

    ProcessingSpec {
        psi_mode: match p.psi.mode {
            ConfigPsiMode::Regenerate => PsiMode::Regenerate,
            ConfigPsiMode::Passthrough => PsiMode::Passthrough,
        },
        pnr,
        drop_pids,
        keep_pids,
        pid_map,
        pat_interval: Duration::from_millis(u64::from(p.psi.pat_interval_ms)),
        pmt_interval: Duration::from_millis(u64::from(p.psi.pmt_interval_ms)),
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
    fn maps_numeric_processing_and_warns_about_the_rest() {
        let s = stream(
            r#"{ "id": "a",
                 "inputs": [{ "type": "file", "id": "f", "path": "/x.ts", "pnr": 7 }],
                 "processing": {
                    "psi": { "pat_interval_ms": 200 },
                    "drop_pids": [300, "teletext"],
                    "pid_map": [{ "from": 256, "to": 512 }, { "from": "audio", "to": 513 }],
                    "set_tsid": 5
                 } }"#,
        );
        let mut warnings = Vec::new();
        let spec = processing_spec(&s.processing, Some(7), "streams[a]", &mut warnings);
        assert_eq!(spec.pnr, Some(7));
        assert_eq!(spec.drop_pids, vec![300]);
        assert_eq!(spec.pid_map, vec![PidMapping { from: 256, to: 512 }]);
        assert_eq!(spec.pat_interval, Duration::from_millis(200));
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("set_tsid")));
        assert!(warnings.iter().any(|w| w.contains("drop_pids[1]")));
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
