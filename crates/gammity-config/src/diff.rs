//! Pure diff between two configs: what has to change at runtime.
//!
//! [`diff`] compares the running config with a newly loaded one and says, per stream and per
//! global section, how little has to be touched. It has no side effects; the runtime maps the
//! result onto supervisor plans and listener changes.
//!
//! Stream rules (matched on `id`; a disabled stream counts as absent):
//!
//! - identical: [`StreamChange::Unchanged`];
//! - only `name`, `description`, `tags`, `category`, `logo`, `image`, `tvg_id`, `play`, `epg`, `backup`, `quality`,
//!   the values of `align` or `processing.service` differ: [`StreamChange::UpdateMeta`] (a new service name only moves the SDT version, new
//!   `backup` values reach the running failover controller)
//!   (the datapath keeps running; a changed `epg` only re-points the stream's EIT generator,
//!   but adding or removing `epg` or `align` restarts the stream, see [`datapath`]);
//! - only `outputs` differ (possibly together with the fields above):
//!   [`StreamChange::ReconcileOutputs`];
//! - only inputs differ (added, removed or changed inputs, a new priority, the appended
//!   fallback; possibly together with the fields above and outputs) and no input of the stream
//!   descrambles: [`StreamChange::ReconcileInputs`]. The running stream takes the new inputs;
//!   only when the input on air is one of the changed or removed inputs ([`input_changes`])
//!   does its task restart. When every input it runs with changes or goes (a stream with one
//!   input whose settings change), the input on air surely does: [`StreamChange::Restart`];
//! - only `processing` differs (beyond `processing.service`; possibly together with the fields
//!   above and outputs) and no input descrambles: [`StreamChange::ReconcileProcessing`], the
//!   running stream swaps its pipeline;
//! - `on_demand` is applied live by the engine (the stream keeps running; without viewers it
//!   stops after the idle timeout): [`StreamChange::UpdateMeta`];
//! - anything else (inputs and processing at once, inputs or processing of a stream that
//!   descrambles, adding or removing a generating `epg`, `scramble`, ...):
//!   [`StreamChange::Restart`];
//! - new or newly enabled: [`StreamChange::Add`]; gone or disabled: [`StreamChange::Remove`].
//!
//! `hooks` (the endpoint definitions) is applied live; a changed `resolve` binding of an input is
//! an ordinary change of that input. `settings.hook_scripts` is read once at start and needs a
//! process restart.
//!
//! `streams[].backup.select`, `processing.scte35.decide`, `cluster.balancer.redirect` and the
//! `enrich` of an exporter are hook bindings read when the hook is asked: they apply live.
//!
//! Global sections: `users`, `api_tokens`, `auth`, `logging`, `epg` and `monitoring` are applied
//! `http` rebinds listeners; `settings.flush_ms` restarts every running stream (it is a
//! datapath tunable); `settings.failover` is applied live (the failover controllers of the
//! running streams get the new values), including `settings.failover.fallback`: the fallback in
//! force is an input appended at runtime ([`crate::fallback`]), so the streams whose fallback
//! changes (by that setting or by `backup.fallback`) are [`StreamChange::ReconcileInputs`]
//! (a stream that descrambles restarts), and no other stream is touched; `settings.service` is applied live (the streams that
//! inherit its provider are [`StreamChange::UpdateMeta`]); `settings.align` is applied live (the
//! alignment values of aligned streams follow, nothing restarts); `settings.threads` and the bus sizes
//! need a process restart.
//!
//! A changed `dvr` section of a stream restarts only its recorder (an output with the reserved id
//! `dvr`, [`StreamChange::ReconcileOutputs`]); `settings.dvr` needs a process restart.
//!
//! `link` (the peers of the gammity link) is applied live: a removed or disabled peer loses
//! its running pulls, nothing restarts. The upstreams of the link are
//! live as well (a changed entry restarts the task of that upstream), but a changed upstream
//! restarts the streams with a `gammity` input that pulls from it, and the `mirror` setting
//! of such an input restarts nothing. A `link` output starts no task, so a change of one
//! is [`StreamChange::UpdateMeta`] (unless other outputs changed as well).
//!
//! `rtmp` restarts only the RTMP server ([`SectionAction::RestartRtmpServer`]): connected
//! publishers reconnect, streams keep running. `rtsp` likewise restarts only the RTSP server
//! ([`SectionAction::RestartRtspServer`]): its players reconnect. `webrtc` restarts only the
//! WebRTC server ([`SectionAction::RestartWebRtcServer`]): its viewers reconnect.
//!
//! `transcoders`, `transcode_profiles` and `settings.transcoding` are applied live as far as the
//! config goes (the process supervision is the transcoder manager's); a changed `transcode` input
//! restarts its stream like any input. A stream transcoded inline (`streams[].transcode`,
//! AD-75) is diffed as what it lowers to: a change of only the transcoding settings changes its
//! internal transcoder `<stream>~transcode`, which the section names on the parent as the field
//! `streams[<stream>].transcode` (and a diff of two file configs names a changed `transcode`
//! section the same way).
//!
//! `cas` entries work the same way with [`SectionAction::ReconnectCas`] (`cas[cas1]`); a
//! changed `scramble` of a stream restarts that stream.
//!
//! `softcam` entries are matched on `id`: any added, removed or changed entry is one
//! [`SectionAction::ReconnectCam`] section naming them (`softcam[cam1]`); streams do not
//! restart for it. A changed `descramble` of an input or `processing.ca` restarts the stream
//! (both are part of its datapath), a changed `scramble` only reconciles that output, and a
//! changed global `descramble` restarts the streams with an input that takes it, and a
//! changed `adapters[].descramble` restarts the streams with a `dvb` input on that adapter
//! that have no `descramble` of their own (the adapter itself is not retuned).
//!
//! Adapters (matched on `id`; a disabled adapter counts as absent) are reconciled one by one,
//! see [`AdapterChange`]: they are started before and stopped after the streams that use them.

use std::fmt;

use crate::model::{Adapter, Config, Input, Scte35, Settings, Stream, StreamAlign};

mod mux;

pub use mux::{MuxChange, MuxDiff, ServiceChange, ServiceDiff};

/// What happens to one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamChange {
    /// Nothing changed.
    Unchanged,
    /// Only descriptive fields changed; nothing restarts.
    UpdateMeta,
    /// Only outputs (and maybe descriptive fields) changed; the stream task keeps running.
    ReconcileOutputs,
    /// Inputs were added, removed or changed (maybe outputs and descriptive fields as well),
    /// including the appended fallback: the running stream takes the new input set without
    /// restarting, as long as the input on air is not one of the changed or removed inputs
    /// (see [`input_changes`]); otherwise its task restarts at once.
    ReconcileInputs,
    /// Only `processing` changed (maybe outputs and descriptive fields as well) and no input
    /// of the stream descrambles: the running stream swaps its pipeline for one with the new
    /// settings between two input chunks. Inputs stay subscribed and the input on air stays;
    /// the output follows the new processing from the next packet (continuity counters and
    /// PSI versions continue).
    ReconcileProcessing,
    /// The stream task restarts (unchanged outputs and the stream bus stay).
    Restart,
    /// A new (or newly enabled) stream.
    Add,
    /// The stream is gone (or disabled).
    Remove,
}

impl StreamChange {
    /// Stable lowercase name, for logs and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::UpdateMeta => "update_meta",
            Self::ReconcileOutputs => "reconcile_outputs",
            Self::ReconcileInputs => "reconcile_inputs",
            Self::ReconcileProcessing => "reconcile_processing",
            Self::Restart => "restart",
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }
}

impl fmt::Display for StreamChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The change of one stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDiff {
    /// Stream id.
    pub id: String,
    /// What happens to it.
    pub change: StreamChange,
}

/// What happens to one DVB adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdapterChange {
    /// A new (or newly enabled) adapter: start it.
    Added,
    /// The adapter is gone (or disabled): stop it. Validation guarantees no stream refers to
    /// a removed adapter.
    Removed,
    /// Only descriptive fields (`name`), demux planning limits (`max_filters`) or the CI
    /// settings that the CAM applies while running (`ci.enabled`, `ci.max_services`,
    /// `ci.ca_delay_s`) changed; nothing is retuned. The new config reaches the CA hook of
    /// the adapter, which starts, stops or reconfigures its CAM.
    Live,
    /// The tuning or its monitoring changed (`tune`, `lnb`, `diseqc`, `lock_timeout_s`,
    /// `relock_grace_s`, `no_data_restart_s`, `t2mi`): retune in place. Streams do not restart; they
    /// see new PSI or `no_data`.
    Retune,
    /// The device handling changed (`type`, `adapter`, `frontend`, `device_path`,
    /// `device_index`, `pid_filter`, `dvr_buffer_kb`): the adapter closes all its descriptors
    /// and opens them again.
    Restart,
}

impl AdapterChange {
    /// Stable lowercase name, for logs and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Live => "live",
            Self::Retune => "retune",
            Self::Restart => "restart",
        }
    }
}

impl fmt::Display for AdapterChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The change of one adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterDiff {
    /// Adapter id.
    pub id: String,
    /// What happens to it.
    pub change: AdapterChange,
}

/// A global section of the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    /// `settings`.
    Settings,
    /// `http`.
    Http,
    /// `auth`.
    Auth,
    /// `users`.
    Users,
    /// `api_tokens`.
    ApiTokens,
    /// `logging`.
    Logging,
    /// `epg`.
    Epg,
    /// `monitoring`.
    Monitoring,
    /// `hooks`: the endpoints are applied live (an unchanged one keeps its state); an input
    /// whose `resolve` binding changes is an ordinary input change.
    Hooks,
    /// `provisioning`: the sources are applied live and restart nothing; only an applied
    /// proposal changes streams (an ordinary config change).
    Provisioning,
    /// `adapters`; the per-adapter changes are in [`ConfigDiff::adapters`].
    Adapters,
    /// `softcam`; the changed entries are named in [`SectionDiff::fields`].
    Softcam,
    /// `cas`; the changed entries are named in [`SectionDiff::fields`].
    Cas,
    /// `rtmp`.
    Rtmp,
    /// `rtsp`.
    Rtsp,
    /// `webrtc`.
    WebRtc,
    /// `transcoders` and `transcode_profiles`; the changed lists are named in
    /// [`SectionDiff::fields`].
    Transcoders,
    /// `cluster`: the node's identity, secrets and TLS need a restart; nodes, groups and the
    /// timings are live (AD-44..AD-47).
    Cluster,
    /// `link`: peers and grants are live (AD-72).
    Link,
    /// `drm`: the key providers (AD-67). The outputs that name a changed or removed
    /// provider restart (their streams are listed with [`StreamChange::ReconcileOutputs`]).
    Drm,
    /// `nodes`: the changed entries are named in [`SectionDiff::fields`]. Always live: what a
    /// node change does is applied through the runtime lists it resolves into, and reported
    /// there too ([`Section::Link`], [`Section::Cluster`]).
    Nodes,
}

impl Section {
    /// The key of the section in the config file.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Http => "http",
            Self::Auth => "auth",
            Self::Users => "users",
            Self::ApiTokens => "api_tokens",
            Self::Logging => "logging",
            Self::Epg => "epg",
            Self::Monitoring => "monitoring",
            Self::Hooks => "hooks",
            Self::Provisioning => "provisioning",
            Self::Adapters => "adapters",
            Self::Softcam => "softcam",
            Self::Cas => "cas",
            Self::Rtmp => "rtmp",
            Self::Rtsp => "rtsp",
            Self::WebRtc => "webrtc",
            Self::Transcoders => "transcoders",
            Self::Cluster => "cluster",
            Self::Link => "link",
            Self::Nodes => "nodes",
            Self::Drm => "drm",
        }
    }
}

/// How a changed global section is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SectionAction {
    /// Swapped in place; nothing restarts.
    Live,
    /// HTTP listeners are rebound (unchanged listeners keep running).
    RebindListeners,
    /// Every running stream restarts (datapath tunables such as `settings.flush_ms`).
    RestartStreams,
    /// Only takes effect after a restart of the process (`settings.threads`, bus sizes).
    ProcessRestartRequired,
    /// Adapters are started, stopped, retuned or restarted one by one
    /// ([`ConfigDiff::adapters`]).
    ReconcileAdapters,
    /// Softcam connections are added, dropped or reconnected with the new settings; streams
    /// do not restart.
    ReconnectCam,
    /// The ECMG channel and EMMG listener of the changed CA systems are set up again; the
    /// scrambled services extend their crypto period until the channel is back and do not
    /// restart.
    ReconnectCas,
    /// The RTMP server restarts with the new settings: connected publishers are
    /// disconnected and reconnect; streams do not restart.
    RestartRtmpServer,
    /// The RTSP server restarts with the new settings: its players are disconnected and
    /// reconnect; streams do not restart.
    RestartRtspServer,
    /// The WebRTC server restarts with the new settings: its viewers are disconnected and
    /// reconnect; streams do not restart.
    RestartWebRtcServer,
}

impl SectionAction {
    /// Stable lowercase name, for logs and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::RebindListeners => "rebind_listeners",
            Self::RestartStreams => "restart_streams",
            Self::ProcessRestartRequired => "process_restart_required",
            Self::ReconcileAdapters => "reconcile_adapters",
            Self::ReconnectCam => "reconnect_cam",
            Self::ReconnectCas => "reconnect_cas",
            Self::RestartRtmpServer => "restart_rtmp_server",
            Self::RestartRtspServer => "restart_rtsp_server",
            Self::RestartWebRtcServer => "restart_webrtc_server",
        }
    }
}

impl fmt::Display for SectionAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One changed global section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionDiff {
    /// The section.
    pub section: Section,
    /// How it is applied.
    pub action: SectionAction,
    /// Changed fields as config paths (for example `settings.threads`).
    pub fields: Vec<String>,
}

/// Everything that differs between two configs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigDiff {
    /// Per stream (removals first, then in the order of the new config). Streams that are
    /// disabled in both configs are left out.
    pub streams: Vec<StreamDiff>,
    /// The adapters that change (removals first, then in the order of the new config);
    /// unchanged adapters are not listed. Apply before the stream changes, except removals.
    pub adapters: Vec<AdapterDiff>,
    /// Changed global sections; a section can appear more than once with different actions.
    pub sections: Vec<SectionDiff>,
    /// Per multiplex (removals first, then in the order of the new config). Multiplexes that
    /// are disabled in both configs are left out. See [`MuxChange`].
    pub multiplexes: Vec<MuxDiff>,
}

impl ConfigDiff {
    /// True when nothing has to change.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
            && self
                .streams
                .iter()
                .all(|s| s.change == StreamChange::Unchanged)
            && self
                .multiplexes
                .iter()
                .all(|m| m.change == MuxChange::Unchanged)
    }

    /// The change of multiplex `id`, if it is listed.
    #[must_use]
    pub fn multiplex(&self, id: &str) -> Option<&MuxDiff> {
        self.multiplexes.iter().find(|m| m.id == id)
    }

    /// The multiplexes that change (everything except [`MuxChange::Unchanged`]).
    pub fn changed_multiplexes(&self) -> impl Iterator<Item = &MuxDiff> {
        self.multiplexes
            .iter()
            .filter(|m| m.change != MuxChange::Unchanged)
    }

    /// The change of stream `id`, if it is listed.
    #[must_use]
    pub fn stream(&self, id: &str) -> Option<StreamChange> {
        self.streams.iter().find(|s| s.id == id).map(|s| s.change)
    }

    /// The change of adapter `id`, if it changes.
    #[must_use]
    pub fn adapter(&self, id: &str) -> Option<AdapterChange> {
        self.adapters.iter().find(|a| a.id == id).map(|a| a.change)
    }

    /// The streams that change (everything except [`StreamChange::Unchanged`]).
    pub fn changed_streams(&self) -> impl Iterator<Item = &StreamDiff> {
        self.streams
            .iter()
            .filter(|s| s.change != StreamChange::Unchanged)
    }

    /// Whether some section needs `action`.
    #[must_use]
    pub fn needs(&self, action: SectionAction) -> bool {
        self.sections.iter().any(|s| s.action == action)
    }
}

/// Compares two configs. Pure: no I/O, no side effects.
#[must_use]
pub fn diff(old: &Config, new: &Config) -> ConfigDiff {
    let sections = sections(old, new);
    let restart_all = sections
        .iter()
        .any(|s| s.action == SectionAction::RestartStreams);

    let descramble_adapters = adapters_with_new_descramble(old, new);
    let global_changed = old.descramble != new.descramble;
    let changed_upstreams = changed_upstreams(old, new);
    let changed_providers = changed_providers(old, new);
    // The appended fallback is an input: a stream whose fallback in force changes restarts.
    let new_fallback: std::collections::HashSet<String> =
        crate::fallback::changed(old, new).into_iter().collect();
    let mut streams = Vec::new();
    for o in old.streams.iter().filter(|s| s.enabled) {
        if !new.streams.iter().any(|n| n.id == o.id && n.enabled) {
            streams.push(StreamDiff {
                id: o.id.clone(),
                change: StreamChange::Remove,
            });
        }
    }
    for n in new.streams.iter().filter(|s| s.enabled) {
        let change = match old.streams.iter().find(|o| o.id == n.id && o.enabled) {
            None => StreamChange::Add,
            Some(o) => {
                let mut change = stream_change(o, n);
                // Live only when some input the stream runs with now stays as it is: when every
                // one of them changes or goes, the input on air surely does.
                let live_inputs =
                    inputs_apply_live(old, new, o, n) && keeps_an_input(old, new, o, &n.id);
                if change == StreamChange::Restart
                    && live_inputs
                    && without_inputs(o) == without_inputs(n)
                {
                    // Only inputs changed: the running stream takes them (see the variant).
                    change = StreamChange::ReconcileInputs;
                } else if change == StreamChange::Restart
                    && inputs_apply_live(old, new, o, n)
                    && without_processing(o) == without_processing(n)
                {
                    // Only processing changed: the running stream swaps its pipeline.
                    change = StreamChange::ReconcileProcessing;
                }
                let adapter_default = uses_adapter_default(n, &descramble_adapters)
                    || (global_changed && uses_global_default(old, new, n))
                    || uses_upstream(n, &changed_upstreams);
                if (restart_all || adapter_default) && change != StreamChange::Restart {
                    StreamChange::Restart
                } else if new_fallback.contains(&n.id) && change != StreamChange::Restart {
                    // The appended fallback is an input like the others (inputs and processing
                    // at once restart).
                    if live_inputs && change != StreamChange::ReconcileProcessing {
                        StreamChange::ReconcileInputs
                    } else {
                        StreamChange::Restart
                    }
                } else if change == StreamChange::Unchanged && uses_provider(n, &changed_providers)
                {
                    // Its encrypting outputs take the new keys when they restart.
                    StreamChange::ReconcileOutputs
                } else if change == StreamChange::Unchanged
                    && o.processing.service.provider_or(&old.settings.service)
                        != n.processing.service.provider_or(&new.settings.service)
                {
                    // A new `settings.service.provider` reaches the SDT of the streams that
                    // inherit it live, like a provider of their own.
                    StreamChange::UpdateMeta
                } else {
                    change
                }
            }
        };
        streams.push(StreamDiff {
            id: n.id.clone(),
            change,
        });
    }
    ConfigDiff {
        streams,
        adapters: adapter_diffs(old, new),
        sections,
        multiplexes: mux::multiplexes(old, new),
    }
}

/// The per-adapter changes: removals first, then additions and changes in the new order.
fn adapter_diffs(old: &Config, new: &Config) -> Vec<AdapterDiff> {
    let mut out = Vec::new();
    for o in old.adapters.iter().filter(|a| a.enabled) {
        if !new.adapters.iter().any(|n| n.id == o.id && n.enabled) {
            out.push(AdapterDiff {
                id: o.id.clone(),
                change: AdapterChange::Removed,
            });
        }
    }
    for n in new.adapters.iter().filter(|a| a.enabled) {
        let change = match old.adapters.iter().find(|o| o.id == n.id && o.enabled) {
            None => Some(AdapterChange::Added),
            Some(o) => adapter_change(o, n),
        };
        if let Some(change) = change {
            out.push(AdapterDiff {
                id: n.id.clone(),
                change,
            });
        }
    }
    out
}

/// How adapter `old` becomes `new` (same id, both enabled); `None` when identical.
#[must_use]
pub fn adapter_change(old: &Adapter, new: &Adapter) -> Option<AdapterChange> {
    if old == new {
        return None;
    }
    if old.kind != new.kind
        || old.adapter != new.adapter
        || old.frontend != new.frontend
        || old.device_path != new.device_path
        || old.device_index != new.device_index
        || old.pid_filter != new.pid_filter
        || old.dvr_buffer_kb != new.dvr_buffer_kb
        || old.multiplex != new.multiplex
        || old.satip != new.satip
        || old.ci.as_ref().map(|c| (c.device, c.ts_node))
            != new.ci.as_ref().map(|c| (c.device, c.ts_node))
    {
        Some(AdapterChange::Restart)
    } else if old.tune != new.tune
        || old.lnb != new.lnb
        || old.diseqc != new.diseqc
        || old.lock_timeout_s != new.lock_timeout_s
        || old.relock_grace_s != new.relock_grace_s
        || old.no_data_restart_s != new.no_data_restart_s
        || old.t2mi != new.t2mi
    {
        Some(AdapterChange::Retune)
    } else {
        Some(AdapterChange::Live)
    }
}

/// How stream `old` becomes `new` (same id, both enabled).
#[must_use]
pub fn stream_change(old: &Stream, new: &Stream) -> StreamChange {
    if old == new {
        return StreamChange::Unchanged;
    }
    if datapath(old) != datapath(new) {
        StreamChange::Restart
    } else if task_outputs(&old.outputs) != task_outputs(&new.outputs) || old.dvr != new.dvr {
        StreamChange::ReconcileOutputs
    } else {
        StreamChange::UpdateMeta
    }
}

/// The stream without its inputs, as the datapath sees it: what must be equal for an input
/// change to apply while the stream runs.
fn without_inputs(s: &Stream) -> Stream {
    Stream {
        inputs: Vec::new(),
        ..datapath(s)
    }
}

/// The stream without its processing, as the datapath sees it: what must be equal for a
/// processing change to apply while the stream runs.
fn without_processing(s: &Stream) -> Stream {
    Stream {
        processing: crate::model::Processing::default(),
        ..datapath(s)
    }
}

/// The inputs a stream runs with: its enabled inputs and the fallback in force appended last.
fn effective_inputs(config: &Config, stream: &Stream) -> Vec<Input> {
    let mut inputs: Vec<Input> = stream
        .inputs
        .iter()
        .filter(|i| i.enabled())
        .cloned()
        .collect();
    if let Some(fallback) = crate::fallback::resolve(config, stream).input {
        inputs.push(fallback);
    }
    inputs
}

/// Whether a change of the inputs of `o` (in `old`) to `n` (in `new`) can be applied while the
/// stream runs: no input before or after descrambles (the descrambler is part of the pipeline
/// and is set up per input slot when the stream task starts).
fn inputs_apply_live(old: &Config, new: &Config, o: &Stream, n: &Stream) -> bool {
    effective_inputs(old, o)
        .iter()
        .all(|i| old.input_descramble(i).is_none())
        && effective_inputs(new, n)
            .iter()
            .all(|i| new.input_descramble(i).is_none())
}

/// Whether at least one input that stream `o` runs with in `old` is unchanged in `new`.
fn keeps_an_input(old: &Config, new: &Config, o: &Stream, id: &str) -> bool {
    let changes = input_changes(old, new, id);
    effective_inputs(old, o)
        .iter()
        .any(|i| !changes.touches(i.id()))
}

/// What changed in the inputs of one stream, by input id, the appended fallback included
/// (disabled inputs count as absent; a new priority alone is no change).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputChanges {
    /// Inputs that are new.
    pub added: Vec<String>,
    /// Inputs whose settings changed.
    pub changed: Vec<String>,
    /// Inputs that are gone.
    pub removed: Vec<String>,
}

impl InputChanges {
    /// Whether input `id` (of the running stream) is changed or removed: when it is the
    /// input on air, a [`StreamChange::ReconcileInputs`] restarts the stream after all.
    #[must_use]
    pub fn touches(&self, id: &str) -> bool {
        self.changed.iter().chain(&self.removed).any(|c| c == id)
    }
}

/// The input changes of stream `id` from `old` to `new` (empty when it is missing in either).
#[must_use]
pub fn input_changes(old: &Config, new: &Config, id: &str) -> InputChanges {
    let (Some(o), Some(n)) = (old.stream(id), new.stream(id)) else {
        return InputChanges::default();
    };
    let comparable = |i: &Input| {
        let mut v = serde_json::to_value(without_mirror(i)).unwrap_or_default();
        if let Some(map) = v.as_object_mut() {
            map.remove("priority");
        }
        v
    };
    let before = effective_inputs(old, o);
    let after = effective_inputs(new, n);
    let mut out = InputChanges::default();
    for b in &before {
        if !after.iter().any(|a| a.id() == b.id()) {
            out.removed.push(b.id().to_owned());
        }
    }
    for a in &after {
        match before.iter().find(|b| b.id() == a.id()) {
            None => out.added.push(a.id().to_owned()),
            Some(b) if comparable(a) != comparable(b) => out.changed.push(a.id().to_owned()),
            Some(_) => {}
        }
    }
    out
}

/// The outputs that run a task: every output except `link` (which only marks the stream as
/// offered to the link peers and is read per request).
fn task_outputs(outputs: &[crate::model::Output]) -> Vec<&crate::model::Output> {
    outputs
        .iter()
        .filter(|o| !matches!(o, crate::model::Output::Link(_)))
        .collect()
}

/// The stream without the fields that can change while the stream task keeps running.
///
/// `backup` reaches the running failover controller live; `quality` only restarts the
/// stream's quality monitor. `image` (the dashboard picture) is only read by the API.
/// `processing.service` (and `name`, its fallback) reach a running stream live: the SDT is
/// rebuilt with the next version and nothing else changes. With an `epg` section the EIT is
/// generated (whatever `psi.eit` says) and the generator follows the section's contents live,
/// so only the presence of `epg` counts, and whether it generates at all (a section with
/// `present_following` and `schedule` both off leaves the EIT of the input alone); without
/// one the effective `psi.eit` counts.
fn datapath(s: &Stream) -> Stream {
    let mut processing = s.processing.clone();
    processing.service = crate::model::ServiceInfo::default();
    // The `scte35.decide` hook is asked in the background: it applies live.
    processing.scte35 = s.processing.scte35.as_ref().and_then(Scte35::datapath);
    processing.psi.eit = match &s.epg {
        Some(e) if e.generates_eit() => None,
        _ => Some(s.processing.psi.eit_or_default(false)),
    };
    Stream {
        name: None,
        description: None,
        tags: Vec::new(),
        category: None,
        logo: None,
        image: None,
        tvg_id: None,
        // A marker of provisioning: it only labels the stream.
        provisioned: None,
        // Only whether the stream generates EIT of its own matters to the datapath.
        epg: s
            .epg
            .as_ref()
            .filter(|e| e.generates_eit())
            .map(|_| crate::model::StreamEpg {
                source: String::new(),
                channel: String::new(),
                xmltv_id: None,
                language: None,
                present_following: None,
                schedule: None,
                schedule_days: None,
                charset: None,
                max_bitrate_kbps: None,
            }),
        play: None,
        // The recorder is an output of its own (id `dvr`): it restarts alone.
        dvr: None,
        // Read by the controller's scheduler only (task 15.6).
        placement: None,
        // The engine switches on-demand operation live (the task stops after the idle
        // timeout without viewers, starts again with the next one).
        on_demand: None,
        backup: crate::model::Backup::default(),
        // Switching alignment on or off restarts the stream; its values are live.
        align: s.align.as_ref().map(|_| StreamAlign::default()),
        quality: crate::model::StreamQuality::default(),
        outputs: Vec::new(),
        processing,
        // What the stream takes over of its upstream follows live (AD-72 point 7).
        inputs: s.inputs.iter().map(without_mirror).collect(),
        ..s.clone()
    }
}

/// The configured transcoders of `c`, and the internal transcoders of a lowered config by the
/// stream they belong to (AD-75).
fn split_inline_transcoders(
    c: &Config,
) -> (
    Vec<&crate::model::Transcoder>,
    std::collections::BTreeMap<&str, &crate::model::Transcoder>,
) {
    let suffix = crate::inline::part_id("", crate::inline::TRANSCODE);
    let mut own = Vec::new();
    let mut inline = std::collections::BTreeMap::new();
    for t in &c.transcoders {
        match t.id.strip_suffix(suffix.as_str()) {
            Some(parent) => {
                inline.insert(parent, t);
            }
            None => own.push(t),
        }
    }
    (own, inline)
}

fn sections(old: &Config, new: &Config) -> Vec<SectionDiff> {
    let mut out = Vec::new();
    settings(&old.settings, &new.settings, &mut out);
    let mut whole = |section: Section, changed: bool, action: SectionAction| {
        if changed {
            out.push(SectionDiff {
                section,
                action,
                fields: vec![section.as_str().to_owned()],
            });
        }
    };
    whole(
        Section::Http,
        old.http != new.http,
        SectionAction::RebindListeners,
    );
    whole(Section::Auth, old.auth != new.auth, SectionAction::Live);
    whole(Section::Users, old.users != new.users, SectionAction::Live);
    whole(
        Section::ApiTokens,
        old.api_tokens != new.api_tokens,
        SectionAction::Live,
    );
    whole(
        Section::Logging,
        old.logging != new.logging,
        SectionAction::Live,
    );
    whole(Section::Epg, old.epg != new.epg, SectionAction::Live);
    whole(
        Section::Monitoring,
        old.monitoring != new.monitoring,
        SectionAction::Live,
    );
    whole(Section::Hooks, old.hooks != new.hooks, SectionAction::Live);
    whole(
        Section::Provisioning,
        old.provisioning != new.provisioning,
        SectionAction::Live,
    );
    whole(
        Section::Rtmp,
        old.rtmp != new.rtmp,
        SectionAction::RestartRtmpServer,
    );
    whole(
        Section::Rtsp,
        old.rtsp != new.rtsp,
        SectionAction::RestartRtspServer,
    );
    whole(
        Section::WebRtc,
        old.webrtc != new.webrtc,
        SectionAction::RestartWebRtcServer,
    );
    whole(Section::Link, old.link != new.link, SectionAction::Live);
    let nodes = node_fields(old, new);
    if !nodes.is_empty() {
        out.push(SectionDiff {
            section: Section::Nodes,
            action: SectionAction::Live,
            fields: nodes,
        });
    }
    let providers = changed_providers(old, new)
        .into_iter()
        .chain(
            new.drm
                .providers
                .iter()
                .filter(|n| !old.drm.providers.iter().any(|o| o.id() == n.id()))
                .map(|n| n.id().to_owned()),
        )
        .map(|id| format!("drm.providers[{id}]"))
        .collect::<Vec<_>>();
    if !providers.is_empty() {
        out.push(SectionDiff {
            section: Section::Drm,
            action: SectionAction::Live,
            fields: providers,
        });
    }
    // The transcoder manager applies these live (a changed transcoder restarts its worker).
    let mut transcoding = Vec::new();
    let (old_own, old_inline) = split_inline_transcoders(old);
    let (new_own, new_inline) = split_inline_transcoders(new);
    if old_own != new_own {
        transcoding.push("transcoders".to_owned());
    }
    // Inline transcoding, on the parent stream: lowered (an internal transcoder) or as
    // written (a `transcode` section of a file config).
    let mut parents: Vec<&str> = old_inline
        .keys()
        .chain(new_inline.keys())
        .copied()
        .filter(|p| old_inline.get(p) != new_inline.get(p))
        .collect();
    for n in &new.streams {
        let before = old.stream(&n.id).and_then(|o| o.transcode.as_ref());
        if before != n.transcode.as_ref() {
            parents.push(&n.id);
        }
    }
    for o in old.streams.iter().filter(|o| o.transcode.is_some()) {
        if new.stream(&o.id).is_none() {
            parents.push(&o.id);
        }
    }
    parents.sort_unstable();
    parents.dedup();
    transcoding.extend(parents.iter().map(|p| format!("streams[{p}].transcode")));
    if old.transcode_profiles != new.transcode_profiles {
        transcoding.push("transcode_profiles".to_owned());
    }
    if !transcoding.is_empty() {
        out.push(SectionDiff {
            section: Section::Transcoders,
            action: SectionAction::Live,
            fields: transcoding,
        });
    }
    cluster_sections(old, new, &mut out);
    let cams = softcam_fields(old, new);
    if !cams.is_empty() {
        out.push(SectionDiff {
            section: Section::Softcam,
            action: SectionAction::ReconnectCam,
            fields: cams,
        });
    }
    let cas = cas_fields(old, new);
    if !cas.is_empty() {
        out.push(SectionDiff {
            section: Section::Cas,
            action: SectionAction::ReconnectCas,
            fields: cas,
        });
    }
    let adapters = adapter_diffs(old, new);
    if !adapters.is_empty() {
        out.push(SectionDiff {
            section: Section::Adapters,
            action: SectionAction::ReconcileAdapters,
            fields: adapters
                .into_iter()
                .map(|a| format!("adapters[{}]", a.id))
                .collect(),
        });
    }
    out
}

/// The changes of `cluster`. Its presence, the node's id, the secrets and the TLS material
/// need a restart of gammity; everything else is read live by the cluster service.
fn cluster_sections(old: &Config, new: &Config, out: &mut Vec<SectionDiff>) {
    let (process, live): (Vec<String>, Vec<String>) = match (&old.cluster, &new.cluster) {
        (None, None) => return,
        (Some(o), Some(n)) => {
            let mut process = Vec::new();
            let mut live = Vec::new();
            let mut field = |changed: bool, name: &str, restart: bool| {
                if changed {
                    let path = format!("cluster.{name}");
                    if restart {
                        process.push(path);
                    } else {
                        live.push(path);
                    }
                }
            };
            field(o.id != n.id, "id", true);
            // The keys are derived again at once (task 18.6).
            field(o.secret != n.secret, "secret", false);
            field(
                o.previous_secret != n.previous_secret,
                "previous_secret",
                false,
            );
            field(o.next_secret != n.next_secret, "next_secret", false);
            field(o.tls != n.tls, "tls", true);
            field(
                o.allow_plaintext != n.allow_plaintext,
                "allow_plaintext",
                false,
            );
            field(o.dead_after_ms != n.dead_after_ms, "dead_after_ms", false);
            field(o.lease_ms != n.lease_ms, "lease_ms", false);
            field(o.nodes != n.nodes, "nodes", false);
            field(o.groups != n.groups, "groups", false);
            field(o.scheduler != n.scheduler, "scheduler", false);
            // Read at the next check of every running pull (task 15.13): a pull whose
            // transport changed restarts, the others go on.
            field(o.transport != n.transport, "transport", false);
            field(
                o.srt_latency_ms != n.srt_latency_ms,
                "srt_latency_ms",
                false,
            );
            field(
                o.transport_rules != n.transport_rules,
                "transport_rules",
                false,
            );
            // Read per catch-up request (task 15.11).
            field(o.dvr_fallback != n.dvr_fallback, "dvr_fallback", false);
            // Read per `/lb/` request (task 15.9).
            field(o.balancer != n.balancer, "balancer", false);
            (process, live)
        }
        _ => (vec!["cluster".to_owned()], Vec::new()),
    };
    for (action, fields) in [
        (SectionAction::ProcessRestartRequired, process),
        (SectionAction::Live, live),
    ] {
        if !fields.is_empty() {
            out.push(SectionDiff {
                section: Section::Cluster,
                action,
                fields,
            });
        }
    }
}

/// The nodes that were added, removed or changed, as `nodes[<id>]` (removed ones first, then
/// the new order). An entry is the same node when relation and id match; an id that two
/// relations share (a mutual pair) is named `nodes[<relation>:<id>]`.
fn node_fields(old: &Config, new: &Config) -> Vec<String> {
    use crate::model::Node;
    let same = |a: &Node, b: &Node| a.relation() == b.relation() && a.id() == b.id();
    let name = |n: &Node| {
        let shared = old
            .nodes
            .iter()
            .chain(&new.nodes)
            .any(|o| o.id() == n.id() && o.relation() != n.relation());
        if shared {
            format!("nodes[{}:{}]", n.relation().as_str(), n.id())
        } else {
            format!("nodes[{}]", n.id())
        }
    };
    let mut out = Vec::new();
    for o in &old.nodes {
        if !new.nodes.iter().any(|n| same(o, n)) {
            out.push(name(o));
        }
    }
    for n in &new.nodes {
        if old.nodes.iter().find(|o| same(o, n)) != Some(n) {
            out.push(name(n));
        }
    }
    out.dedup();
    out
}

/// The CA systems that were added, removed or changed, as `cas[<id>]` (removed ones first,
/// then the new order).
fn cas_fields(old: &Config, new: &Config) -> Vec<String> {
    let mut out = Vec::new();
    for o in &old.cas {
        if !new.cas.iter().any(|n| n.id == o.id) {
            out.push(format!("cas[{}]", o.id));
        }
    }
    for n in &new.cas {
        if old.cas.iter().find(|o| o.id == n.id) != Some(n) {
            out.push(format!("cas[{}]", n.id));
        }
    }
    out
}

/// The softcam entries that were added, removed or changed, as `softcam[<id>]` (removed ones
/// first, then the new order).
fn softcam_fields(old: &Config, new: &Config) -> Vec<String> {
    let mut out = Vec::new();
    for o in &old.softcam {
        if !new.softcam.iter().any(|n| n.id == o.id) {
            out.push(format!("softcam[{}]", o.id));
        }
    }
    for n in &new.softcam {
        if old.softcam.iter().find(|o| o.id == n.id) != Some(n) {
            out.push(format!("softcam[{}]", n.id));
        }
    }
    out
}

/// The input as the datapath sees it: a `gammity` input without its `mirror` setting, which
/// adds or removes derived parts of the stream without restarting it.
fn without_mirror(input: &Input) -> Input {
    match input {
        Input::Gammity(g) => Input::Gammity(crate::model::GammityInput {
            mirror: crate::model::GammityMirror::default(),
            ..g.clone()
        }),
        other => other.clone(),
    }
}

/// Ids of the upstreams (`link.upstreams`) whose entry changed or is gone: the streams with a
/// `gammity` input that pulls from one restart (their provider is another one now).
fn changed_upstreams(old: &Config, new: &Config) -> Vec<String> {
    old.link
        .upstreams
        .iter()
        .filter(|o| new.link.upstream(&o.id) != Some(*o))
        .map(|o| o.id.clone())
        .collect()
}

/// Ids of the DRM key providers that were changed or removed.
fn changed_providers(old: &Config, new: &Config) -> Vec<String> {
    old.drm
        .providers
        .iter()
        .filter(|o| !new.drm.providers.iter().any(|n| n == *o))
        .map(|o| o.id().to_owned())
        .collect()
}

/// Whether an enabled output of `stream` encrypts with one of `providers`.
fn uses_provider(stream: &Stream, providers: &[String]) -> bool {
    stream.outputs.iter().filter(|o| o.enabled()).any(|o| {
        let drm = match o {
            crate::model::Output::Hls(h) => h.drm.as_ref(),
            crate::model::Output::Dash(d) => d.drm.as_ref(),
            _ => None,
        };
        drm.is_some_and(|d| providers.contains(&d.provider))
    })
}

/// Whether `stream` has a `gammity` input that pulls from one of `upstreams`.
fn uses_upstream(stream: &Stream, upstreams: &[String]) -> bool {
    stream.inputs.iter().any(|i| match i {
        Input::Gammity(g) => g.from.iter().any(|f| upstreams.contains(f)),
        _ => false,
    })
}

/// Ids of the adapters whose default `descramble` differs between the configs.
fn adapters_with_new_descramble(old: &Config, new: &Config) -> Vec<String> {
    new.adapters
        .iter()
        .filter(|n| {
            old.adapters
                .iter()
                .any(|o| o.id == n.id && o.descramble != n.descramble)
        })
        .map(|n| n.id.clone())
        .collect()
}

/// Whether `stream` has a `dvb` input without its own `descramble` on one of `adapters`: it
/// takes the adapter's default, so it must restart when that changes.
fn uses_adapter_default(stream: &Stream, adapters: &[String]) -> bool {
    stream.inputs.iter().any(|i| match i {
        Input::Dvb(d) => d.descramble.is_none() && adapters.contains(&d.adapter),
        _ => false,
    })
}

/// Whether the descrambling in force for an input of `stream` differs between the configs
/// because of the global default: the stream restarts.
fn uses_global_default(old: &Config, new: &Config, stream: &Stream) -> bool {
    stream
        .inputs
        .iter()
        .any(|i| old.input_descramble(i) != new.input_descramble(i))
}

fn settings(old: &Settings, new: &Settings, out: &mut Vec<SectionDiff>) {
    let mut process = Vec::new();
    let mut streams = Vec::new();
    let mut live = Vec::new();
    let field = |changed: bool, name: &str, into: &mut Vec<String>| {
        if changed {
            into.push(format!("settings.{name}"));
        }
    };
    field(old.threads != new.threads, "threads", &mut process);
    field(
        old.source_bus_chunks != new.source_bus_chunks,
        "source_bus_chunks",
        &mut process,
    );
    field(
        old.stream_bus_chunks != new.stream_bus_chunks,
        "stream_bus_chunks",
        &mut process,
    );
    // The DVR manager is built once at start (directory, threads, disk limits).
    // `flussonic_urls` and `max_exports` are read on every request, `sync_mbps` by the
    // mirrors as they copy.
    field(
        crate::model::DvrSettings {
            flussonic_urls: true,
            max_exports: 0,
            sync_mbps: None,
            ..old.dvr.clone()
        } != crate::model::DvrSettings {
            flussonic_urls: true,
            max_exports: 0,
            sync_mbps: None,
            ..new.dvr.clone()
        },
        "dvr",
        &mut process,
    );
    field(
        old.dvr.flussonic_urls != new.dvr.flussonic_urls,
        "dvr.flussonic_urls",
        &mut live,
    );
    field(
        old.dvr.max_exports != new.dvr.max_exports,
        "dvr.max_exports",
        &mut live,
    );
    field(
        old.dvr.sync_mbps != new.dvr.sync_mbps,
        "dvr.sync_mbps",
        &mut live,
    );
    field(old.flush_ms != new.flush_ms, "flush_ms", &mut streams);
    field(
        old.udp_flush_ms != new.udp_flush_ms,
        "udp_flush_ms",
        &mut live,
    );
    field(old.udp_read_ms != new.udp_read_ms, "udp_read_ms", &mut live);
    field(
        old.http_flush_ms != new.http_flush_ms,
        "http_flush_ms",
        &mut live,
    );
    field(
        old.config_writable != new.config_writable,
        "config_writable",
        &mut live,
    );
    field(old.ffmpeg_path != new.ffmpeg_path, "ffmpeg_path", &mut live);
    field(
        old.preview_concurrency != new.preview_concurrency,
        "preview_concurrency",
        &mut live,
    );
    field(
        crate::model::Failover {
            fallback: None,
            ..old.failover.clone()
        } != crate::model::Failover {
            fallback: None,
            ..new.failover.clone()
        },
        "failover",
        &mut live,
    );
    // The streams it applies to restart with the new fallback input (see `diff`).
    field(
        old.failover.fallback != new.failover.fallback,
        "failover.fallback",
        &mut live,
    );
    field(old.quality != new.quality, "quality", &mut live);
    field(
        old.manual_ad_breaks != new.manual_ad_breaks,
        "manual_ad_breaks",
        &mut live,
    );
    field(
        old.update_check != new.update_check,
        "update_check",
        &mut live,
    );
    field(old.update != new.update, "update", &mut live);
    field(old.sessions != new.sessions, "sessions", &mut live);
    field(old.media != new.media, "media", &mut live);
    field(old.audit != new.audit, "audit", &mut live);
    field(
        old.config_history != new.config_history,
        "config_history",
        &mut live,
    );
    field(old.transcoding != new.transcoding, "transcoding", &mut live);
    // Read when a socket is opened: applies to outputs and inputs (re)started afterwards.
    field(old.net != new.net, "net", &mut live);
    // Read on every ClearKey request (AD-67).
    field(
        old.clearkey_licence != new.clearkey_licence,
        "clearkey_licence",
        &mut live,
    );
    // Metadata only: the sessions are relabelled, nothing restarts.
    field(
        old.known_clients != new.known_clients,
        "known_clients",
        &mut live,
    );
    // The streams that inherit it update their SDT live (see `diff`).
    field(old.service != new.service, "service", &mut live);
    // The alignment controllers read the new values; nothing restarts.
    field(old.align != new.align, "align", &mut live);
    // Read once at start (the file-only switch for hook scripts, AD-H2): never applied live.
    field(
        old.hook_scripts != new.hook_scripts,
        "hook_scripts",
        &mut process,
    );
    for (action, fields) in [
        (SectionAction::ProcessRestartRequired, process),
        (SectionAction::RestartStreams, streams),
        (SectionAction::Live, live),
    ] {
        if !fields.is_empty() {
            out.push(SectionDiff {
                section: Section::Settings,
                action,
                fields,
            });
        }
    }
}

/// Settings that differ between the config the process booted with and `current`, and only
/// take effect after a process restart (`settings.threads`, bus sizes).
#[must_use]
pub fn restart_required(boot: &Settings, current: &Settings) -> Vec<String> {
    let mut out = Vec::new();
    settings(boot, current, &mut out);
    out.into_iter()
        .filter(|s| s.action == SectionAction::ProcessRestartRequired)
        .flat_map(|s| s.fields)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_str;

    fn config(streams: &str, extra: &str) -> Config {
        let text = format!(r#"{{ "version": 1, {extra} "streams": [{streams}] }}"#);
        load_str(&text).expect("valid config").config
    }

    fn stream(id: &str, body: &str) -> String {
        format!(
            r#"{{ "id": "{id}", "inputs": [{{ "type": "file", "id": "a", "path": "/x.ts" }}] {body} }}"#
        )
    }

    const OUT_UDP: &str =
        r#", "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }]"#;
    const OUT_TWO: &str = r#", "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }, { "type": "http_ts", "id": "h" }]"#;

    fn changes(d: &ConfigDiff) -> Vec<(&str, StreamChange)> {
        d.streams
            .iter()
            .map(|s| (s.id.as_str(), s.change))
            .collect()
    }

    #[test]
    fn a_global_fallback_restarts_only_the_streams_it_applies_to() {
        let streams = format!(
            "{}, {}, {}",
            stream("a", ""),
            stream("out", r#", "backup": { "fallback": "none" }"#),
            r#"{ "id": "own", "inputs": [{ "type": "file", "id": "a", "path": "/x.ts" }, { "type": "image", "id": "p", "path": "/p.png" }] }"#
        );
        let without = config(&streams, "");
        let with = config(
            &streams,
            r#""settings": { "failover": { "fallback": { "image": { "path": "/slate.png" } } } },"#,
        );
        let d = diff(&without, &with);
        assert_eq!(
            changes(&d),
            vec![
                ("a", StreamChange::ReconcileInputs),
                ("out", StreamChange::Unchanged),
                ("own", StreamChange::Unchanged)
            ]
        );
        assert!(d.sections.iter().any(|s| s.section == Section::Settings
            && s.action == SectionAction::Live
            && s.fields == vec!["settings.failover.fallback".to_owned()]));
        // The per-stream override restarts that stream only.
        let opted_out = config(
            &streams.replacen(
                r#""id": "a", "inputs""#,
                r#""id": "a", "backup": { "fallback": "none" }, "inputs""#,
                1,
            ),
            r#""settings": { "failover": { "fallback": { "image": { "path": "/slate.png" } } } },"#,
        );
        assert_eq!(
            changes(&diff(&with, &opted_out)),
            vec![
                ("a", StreamChange::ReconcileInputs),
                ("out", StreamChange::Unchanged),
                ("own", StreamChange::Unchanged)
            ]
        );
    }

    #[test]
    fn global_service_provider_updates_the_streams_that_inherit_it() {
        let streams = format!(
            "{}, {}",
            stream("a", ""),
            stream(
                "b",
                r#", "processing": { "service": { "provider": "Own" } }"#
            )
        );
        let with = |provider: &str| {
            config(
                &streams,
                &format!(r#""settings": {{ "service": {{ "provider": "{provider}" }} }},"#),
            )
        };
        let d = diff(&with("One"), &with("Two"));
        assert_eq!(
            changes(&d),
            vec![
                ("a", StreamChange::UpdateMeta),
                ("b", StreamChange::Unchanged)
            ]
        );
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].action, SectionAction::Live);
        assert_eq!(d.sections[0].fields, vec!["settings.service"]);
        // Setting it for the first time is a change for the inheriting stream as well.
        let d = diff(&config(&streams, ""), &with("One"));
        assert_eq!(d.stream("a"), Some(StreamChange::UpdateMeta));
    }

    #[test]
    fn quality_settings_never_restart_a_stream() {
        let a = config(&stream("a", OUT_UDP), "");
        let monitored =
            format!(r#"{OUT_UDP}, "quality": {{ "enabled": true, "audio": "silence" }}"#);
        let b = config(&stream("a", &monitored), "");
        assert_eq!(
            changes(&diff(&a, &b)),
            vec![("a", StreamChange::UpdateMeta)]
        );
        let c = config(
            &stream("a", OUT_UDP),
            r#""settings": { "quality": { "enabled": true, "black": { "threshold": 0.2 } } },"#,
        );
        let d = diff(&a, &c);
        assert_eq!(changes(&d), vec![("a", StreamChange::Unchanged)]);
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].action, SectionAction::Live);
        assert_eq!(d.sections[0].fields, vec!["settings.quality"]);
    }

    /// A stream `a` with one file input; `input_extra` is written into the input.
    fn with_input(input_extra: &str) -> Config {
        config(
            &format!(
                r#"{{ "id": "a", "inputs": [{{ "type": "file", "id": "i", "path": "/x.ts" {input_extra} }}]{OUT_UDP} }}"#
            ),
            "",
        )
    }

    // The comparison is strict: a setting is compared as written, so one that is left out is not
    // the same as one written down with its default ("Pin defaults" may restart streams), and a
    // change back to the default is a change like any other. Settings that merge with a layer
    // above (quality, audio, EPG) make that the only safe rule.
    #[test]
    fn a_setting_written_down_with_its_default_is_a_change() {
        let left_out = with_input("");
        let written = with_input(r#", "timeout_s": 5"#);
        assert_eq!(
            changes(&diff(&left_out, &written)),
            vec![("a", StreamChange::Restart)]
        );
    }

    #[test]
    fn changing_a_setting_to_its_default_is_a_change() {
        let set = with_input(r#", "timeout_s": 9"#);
        let left_out = with_input("");
        let written = with_input(r#", "timeout_s": 5"#);
        assert_eq!(
            changes(&diff(&set, &left_out)),
            vec![("a", StreamChange::Restart)]
        );
        assert_eq!(
            changes(&diff(&set, &written)),
            vec![("a", StreamChange::Restart)]
        );
    }

    #[test]
    fn one_setting_back_to_its_default_and_another_changed_is_a_change() {
        let old = with_input(r#", "timeout_s": 9, "loop": false"#);
        let new = with_input(r#", "timeout_s": 5, "loop": true"#);
        assert_eq!(
            changes(&diff(&old, &new)),
            vec![("a", StreamChange::Restart)]
        );
        // Only the reverted one: still a change.
        let reverted = with_input(r#", "timeout_s": 5, "loop": false"#);
        assert_eq!(
            changes(&diff(&old, &reverted)),
            vec![("a", StreamChange::Restart)]
        );
    }

    #[test]
    fn secret_id_and_enabled_changes_are_changes() {
        let srt = |pass: &str| {
            config(
                &format!(
                    r#"{{ "id": "a", "inputs": [{{ "type": "srt", "id": "i", "mode": "listener", "port": 9000, "passphrase": "{pass}" }}]{OUT_UDP} }}"#
                ),
                "",
            )
        };
        assert_eq!(
            changes(&diff(&srt("0123456789"), &srt("9876543210"))),
            vec![("a", StreamChange::Restart)]
        );
        let a = config(&stream("a", OUT_UDP), "");
        let renamed = config(&stream("b", OUT_UDP), "");
        assert_eq!(
            changes(&diff(&a, &renamed)),
            vec![("a", StreamChange::Remove), ("b", StreamChange::Add)]
        );
        let disabled = config(&stream("a", &format!(r#"{OUT_UDP}, "enabled": false"#)), "");
        assert_eq!(
            changes(&diff(&a, &disabled)),
            vec![("a", StreamChange::Remove)]
        );
        // The only input switched off restarts the stream; an output switched off only
        // reconciles.
        let off = with_input(r#", "enabled": false"#);
        assert_eq!(
            changes(&diff(&with_input(""), &off)),
            vec![("a", StreamChange::Restart)]
        );
    }

    #[test]
    fn link_outputs_and_peers_restart_nothing() {
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        let a = config(&stream("a", OUT_UDP), "");
        // Adding a link output: the other outputs are untouched, nothing restarts.
        let with_link = r#", "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }, { "type": "link", "id": "l" }]"#;
        let b = config(&stream("a", with_link), "");
        assert_eq!(
            changes(&diff(&a, &b)),
            vec![("a", StreamChange::UpdateMeta)]
        );
        // Changing or removing it neither.
        let narrowed = r#", "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }, { "type": "link", "id": "l", "share": ["ts"], "enabled": false }]"#;
        let c = config(&stream("a", narrowed), "");
        assert_eq!(
            changes(&diff(&b, &c)),
            vec![("a", StreamChange::UpdateMeta)]
        );
        assert_eq!(
            changes(&diff(&c, &a)),
            vec![("a", StreamChange::UpdateMeta)]
        );
        // Peers: a live section, no stream changes.
        let peers = format!(r#""link": {{ "peers": [{{ "id": "edge", "key": "{KEY}" }}] }},"#);
        let d = config(&stream("a", with_link), &peers);
        let changed = diff(&b, &d);
        assert_eq!(changes(&changed), vec![("a", StreamChange::Unchanged)]);
        assert_eq!(changed.sections.len(), 1);
        assert_eq!(changed.sections[0].section, Section::Link);
        assert_eq!(changed.sections[0].action, SectionAction::Live);
        let disabled = format!(
            r#""link": {{ "peers": [{{ "id": "edge", "key": "{KEY}", "enabled": false }}] }},"#
        );
        let e = config(&stream("a", with_link), &disabled);
        let changed = diff(&d, &e);
        assert_eq!(changes(&changed), vec![("a", StreamChange::Unchanged)]);
        assert_eq!(changed.sections[0].action, SectionAction::Live);
    }

    #[test]
    fn the_srt_port_of_the_link_moves_only_the_listener() {
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        let with_port = |port: &str| {
            format!(
                r#""link": {{ "srt_port": {port}, "peers": [{{ "id": "edge", "key": "{KEY}" }}] }},"#
            )
        };
        let a = config(&stream("a", OUT_UDP), &with_port("9100"));
        let b = config(&stream("a", OUT_UDP), &with_port("9200"));
        let d = diff(&a, &b);
        assert_eq!(changes(&d), vec![("a", StreamChange::Unchanged)]);
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::Link);
        assert_eq!(d.sections[0].action, SectionAction::Live);
    }

    #[test]
    fn cluster_transport_rules_are_live_and_touch_no_stream() {
        let with_rule = |transport: &str| {
            format!(
                r#""http": {{ "listeners": [ {{ "bind": "127.0.0.1:18000" }}, {{ "bind": "127.0.0.1:18001", "roles": ["cluster"] }} ] }},
                   "link": {{ "srt_port": 9100 }},
                   "cluster": {{ "id": "a", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
                    "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1" }}, {{ "id": "b", "url": "http://127.0.0.1:2" }} ],
                    "transport_rules": [ {{ "a": ["a"], "b": ["b"], "transport": "{transport}" }}] }},"#
            )
        };
        let a = config(&stream("s", OUT_UDP), &with_rule("srt"));
        let b = config(&stream("s", OUT_UDP), &with_rule("http"));
        let d = diff(&a, &b);
        assert_eq!(changes(&d), vec![("s", StreamChange::Unchanged)]);
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::Cluster);
        assert_eq!(d.sections[0].action, SectionAction::Live);
        assert_eq!(d.sections[0].fields, vec!["cluster.transport_rules"]);
    }

    /// A stream with one `gammity` input pulling from upstream `hq`.
    fn pulled(id: &str, mirror: &str) -> String {
        format!(
            r#"{{ "id": "{id}", "inputs": [{{ "type": "gammity", "id": "g", "from": ["hq"] {mirror} }}] }}"#
        )
    }

    fn upstream(url: &str) -> String {
        format!(
            r#""link": {{ "upstreams": [{{ "id": "hq", "url": "{url}", "peer": "edge", "key": "0123456789abcdef0123456789abcdef" }}] }},"#
        )
    }

    #[test]
    fn a_changed_upstream_restarts_the_streams_that_pull_from_it() {
        let a = config(
            &format!("{}, {}", pulled("p", ""), stream("other", OUT_UDP)),
            &upstream("https://hq.example.net:8443"),
        );
        let b = config(
            &format!("{}, {}", pulled("p", ""), stream("other", OUT_UDP)),
            &upstream("https://hq.example.net:9443"),
        );
        let d = diff(&a, &b);
        assert_eq!(
            changes(&d),
            vec![
                ("p", StreamChange::Restart),
                ("other", StreamChange::Unchanged)
            ]
        );
        // The link section itself is live: the upstream's task restarts, nothing else.
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::Link);
        assert_eq!(d.sections[0].action, SectionAction::Live);
        // The same upstream again changes nothing.
        assert!(diff(&a, &a.clone()).is_empty());
    }

    #[test]
    fn the_mirror_setting_of_a_gammity_input_restarts_nothing() {
        let up = upstream("https://hq.example.net:8443");
        let a = config(&pulled("p", ""), &up);
        let b = config(
            &pulled("p", r#", "mirror": { "preview": false, "dvr": "off" }"#),
            &up,
        );
        assert_eq!(
            changes(&diff(&a, &b)),
            vec![("p", StreamChange::UpdateMeta)]
        );
        // Another stream id or timeout is a datapath change.
        let c = config(&pulled("p", r#", "timeout_s": 3"#), &up);
        assert_eq!(changes(&diff(&a, &c)), vec![("p", StreamChange::Restart)]);
    }

    #[test]
    fn a_relayed_archive_only_reconciles_outputs() {
        let up = upstream("https://hq.example.net:8443");
        let without = config(&pulled("p", ""), &up);
        let relayed = config(
            r#"{ "id": "p", "inputs": [{ "type": "gammity", "id": "g", "from": ["hq"] }],
                 "dvr": { "enabled": false, "sync": { "mode": "proxy" } } }"#,
            &up,
        );
        // Adding or removing the relayed archive touches no input: the stream keeps running.
        assert_eq!(
            changes(&diff(&without, &relayed)),
            vec![("p", StreamChange::ReconcileOutputs)]
        );
        assert_eq!(
            changes(&diff(&relayed, &without)),
            vec![("p", StreamChange::ReconcileOutputs)]
        );
    }

    #[test]
    fn a_relayed_preview_output_only_reconciles_outputs() {
        let up = upstream("https://hq.example.net:8443");
        let without = config(&pulled("p", ""), &up);
        let relayed = config(
            r#"{ "id": "p", "inputs": [{ "type": "gammity", "id": "g", "from": ["hq"] }],
                 "outputs": [{ "type": "preview", "id": "preview", "source": "link" }] }"#,
            &up,
        );
        // Adding or removing it touches no input: the stream keeps running.
        assert_eq!(
            changes(&diff(&without, &relayed)),
            vec![("p", StreamChange::ReconcileOutputs)]
        );
        assert_eq!(
            changes(&diff(&relayed, &without)),
            vec![("p", StreamChange::ReconcileOutputs)]
        );
        // Switching an existing preview between decoding and relaying restarts that output
        // only.
        let decoded = config(
            r#"{ "id": "p", "inputs": [{ "type": "gammity", "id": "g", "from": ["hq"] }],
                 "outputs": [{ "type": "preview", "id": "preview" }] }"#,
            &up,
        );
        assert_eq!(
            changes(&diff(&decoded, &relayed)),
            vec![("p", StreamChange::ReconcileOutputs)]
        );
    }

    #[test]
    fn identical_configs_have_an_empty_diff() {
        let a = config(&stream("a", OUT_UDP), "");
        let d = diff(&a, &a.clone());
        assert!(d.is_empty());
        assert_eq!(changes(&d), vec![("a", StreamChange::Unchanged)]);
    }

    #[test]
    fn descriptive_fields_only_update_meta() {
        let a = config(&stream("a", OUT_UDP), "");
        for body in [
            r#", "name": "Nieuw""#,
            r#", "description": "x""#,
            r#", "tags": ["nieuws"]"#,
            // The dashboard picture is read by the API only.
            r#", "image": "images/a.png""#,
        ] {
            let b = config(&stream("a", &format!("{OUT_UDP}{body}")), "");
            assert_eq!(
                stream_change(&a.streams[0], &b.streams[0]),
                StreamChange::UpdateMeta,
                "{body}"
            );
        }
    }

    #[test]
    fn output_changes_reconcile_outputs() {
        let a = config(&stream("a", OUT_UDP), "");
        let b = config(&stream("a", OUT_TWO), "");
        assert_eq!(
            diff(&a, &b).stream("a"),
            Some(StreamChange::ReconcileOutputs)
        );
        // Outputs and name together: still no restart.
        let c = config(&stream("a", &format!(r#"{OUT_TWO}, "name": "N""#)), "");
        assert_eq!(
            diff(&a, &c).stream("a"),
            Some(StreamChange::ReconcileOutputs)
        );
    }

    #[test]
    fn hls_encryption_change_only_reconciles_outputs() {
        let plain = r#", "outputs": [{ "type": "hls", "id": "h" }]"#;
        let encrypted = r#", "outputs": [{ "type": "hls", "id": "h",
            "encryption": { "method": "aes-128", "rotate_s": 10 } }]"#;
        let rotated = r#", "outputs": [{ "type": "hls", "id": "h",
            "encryption": { "method": "aes-128", "rotate_s": 60 } }]"#;
        let a = config(&stream("a", plain), "");
        let b = config(&stream("a", encrypted), "");
        let c = config(&stream("a", rotated), "");
        for (x, y) in [(&a, &b), (&b, &c), (&b, &a)] {
            assert_eq!(diff(x, y).stream("a"), Some(StreamChange::ReconcileOutputs));
        }
    }

    #[test]
    fn variants_change_only_reconciles_outputs() {
        let plain = r#", "outputs": [{ "type": "hls", "id": "h" }]"#;
        let ladder = r#", "outputs": [{ "type": "hls", "id": "h", "variants": ["b"] }]"#;
        let other = stream("b", plain);
        let a = config(&format!("{},{other}", stream("a", plain)), "");
        let b = config(&format!("{},{other}", stream("a", ladder)), "");
        for (x, y) in [(&a, &b), (&b, &a)] {
            assert_eq!(diff(x, y).stream("a"), Some(StreamChange::ReconcileOutputs));
        }
    }

    #[test]
    fn hls_low_latency_change_only_reconciles_outputs() {
        let plain = r#", "outputs": [{ "type": "hls", "id": "h" }]"#;
        let ll = r#", "outputs": [{ "type": "hls", "id": "h", "low_latency": {} }]"#;
        let shorter = r#", "outputs": [{ "type": "hls", "id": "h",
            "low_latency": { "part_ms": 300 } }]"#;
        let a = config(&stream("a", plain), "");
        let b = config(&stream("a", ll), "");
        let c = config(&stream("a", shorter), "");
        for (x, y) in [(&a, &b), (&b, &c), (&c, &a)] {
            assert_eq!(diff(x, y).stream("a"), Some(StreamChange::ReconcileOutputs));
        }
    }

    #[test]
    fn input_or_processing_changes_restart() {
        let a = config(&stream("a", OUT_UDP), "");
        let b = config(
            &stream(
                "a",
                &format!(r#"{OUT_TWO}, "processing": {{ "drop_pids": [256] }}"#),
            ),
            "",
        );
        // Processing (and outputs): the running stream swaps its pipeline.
        assert_eq!(
            diff(&a, &b).stream("a"),
            Some(StreamChange::ReconcileProcessing)
        );
        let c = config(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "a", "path": "/y.ts" }], "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }] }"#,
            "",
        );
        assert_eq!(diff(&a, &c).stream("a"), Some(StreamChange::Restart));
        // Inputs and processing at once restart.
        let d = config(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "a", "path": "/x.ts" }, { "type": "file", "id": "b", "path": "/b.ts" }], "processing": { "drop_pids": [256] } }"#,
            "",
        );
        assert_eq!(diff(&a, &d).stream("a"), Some(StreamChange::Restart));
        // Processing of a stream that descrambles restarts.
        let biss = |processing: &str| {
            config(
                &format!(
                    r#"{{ "id": "a", "inputs": [{{ "type": "file", "id": "a", "path": "/x.ts", "descramble": {{ "type": "biss", "key": "1234561234567812" }} }}]{processing} }}"#
                ),
                "",
            )
        };
        assert_eq!(
            diff(
                &biss(""),
                &biss(r#", "processing": { "drop_pids": [256] }"#)
            )
            .stream("a"),
            Some(StreamChange::Restart)
        );
    }

    #[test]
    fn on_demand_applies_while_the_stream_runs() {
        const OUT_HTTP: &str = r#", "outputs": [{ "type": "http_ts", "id": "h" }]"#;
        let a = config(&stream("a", OUT_HTTP), "");
        let b = config(
            &stream("a", &format!(r#"{OUT_HTTP}, "on_demand": {{}}"#)),
            "",
        );
        let c = config(
            &stream(
                "a",
                &format!(r#"{OUT_HTTP}, "on_demand": {{ "idle_timeout_s": 90 }}"#),
            ),
            "",
        );
        assert_eq!(diff(&a, &b).stream("a"), Some(StreamChange::UpdateMeta));
        assert_eq!(diff(&b, &c).stream("a"), Some(StreamChange::UpdateMeta));
        assert_eq!(diff(&c, &a).stream("a"), Some(StreamChange::UpdateMeta));
    }

    #[test]
    fn service_changes_are_meta_and_other_processing_swaps_the_pipeline() {
        let with = |processing: &str| {
            config(
                &stream("a", &format!(r#"{OUT_UDP}, "processing": {processing}"#)),
                "",
            )
        };
        let a = with(r#"{ "set_pnr": 5, "service": { "name": "A" } }"#);
        let b = with(r#"{ "set_pnr": 5, "service": { "name": "B", "provider": "P" } }"#);
        assert_eq!(diff(&a, &b).stream("a"), Some(StreamChange::UpdateMeta));
        let c = with(r#"{ "set_pnr": 6, "service": { "name": "A" } }"#);
        assert_eq!(
            diff(&a, &c).stream("a"),
            Some(StreamChange::ReconcileProcessing)
        );
        // Spelling out the default EIT handling is no change.
        let d = with(r#"{ "set_pnr": 5, "service": { "name": "A" }, "psi": { "eit": "pass" } }"#);
        assert_eq!(diff(&a, &d).stream("a"), Some(StreamChange::UpdateMeta));
    }

    #[test]
    fn epg_contents_are_live_but_its_presence_restarts() {
        let src = r#""epg": { "sources": [{ "id": "x", "path": "/e.xml" }] },"#;
        let with = |body: &str| config(&stream("a", &format!("{OUT_UDP}{body}")), src);
        let none = with("");
        let one = with(r#", "epg": { "source": "x", "channel": "one" }"#);
        let two = with(r#", "epg": { "source": "x", "channel": "two", "schedule": false }"#);
        let pass = with(
            r#", "epg": { "source": "x", "channel": "two" }, "processing": { "psi": { "eit": "pass" } }"#,
        );
        assert_eq!(diff(&one, &two).stream("a"), Some(StreamChange::UpdateMeta));
        // With epg the EIT is generated, so `psi.eit` does not matter.
        assert_eq!(
            diff(&two, &pass).stream("a"),
            Some(StreamChange::UpdateMeta)
        );
        assert_eq!(diff(&none, &one).stream("a"), Some(StreamChange::Restart));
        assert_eq!(diff(&one, &none).stream("a"), Some(StreamChange::Restart));
    }

    #[test]
    fn an_epg_section_that_generates_nothing_leaves_the_stream_alone() {
        let src = r#""epg": { "sources": [{ "id": "x", "path": "/e.xml" }] },"#;
        let with = |body: &str| config(&stream("a", &format!("{OUT_UDP}{body}")), src);
        let none = with("");
        let off = with(
            r#", "epg": { "source": "x", "channel": "one", "present_following": false, "schedule": false }"#,
        );
        let on = with(r#", "epg": { "source": "x", "channel": "one", "schedule": false }"#);
        // The input's EIT passes either way: only the section's contents changed.
        assert_eq!(
            diff(&none, &off).stream("a"),
            Some(StreamChange::UpdateMeta)
        );
        assert_eq!(
            diff(&off, &none).stream("a"),
            Some(StreamChange::UpdateMeta)
        );
        // Generating EIT of its own changes what the stream sends.
        assert_eq!(diff(&off, &on).stream("a"), Some(StreamChange::Restart));
        assert_eq!(diff(&on, &off).stream("a"), Some(StreamChange::Restart));
    }

    #[test]
    fn add_remove_and_enabled() {
        let a = config(&format!("{}, {}", stream("a", ""), stream("b", "")), "");
        let b = config(
            &format!(
                "{}, {}, {}",
                stream("b", ""),
                stream("c", ""),
                stream("d", r#", "enabled": false"#)
            ),
            "",
        );
        let d = diff(&a, &b);
        assert_eq!(
            changes(&d),
            vec![
                ("a", StreamChange::Remove),
                ("b", StreamChange::Unchanged),
                ("c", StreamChange::Add),
            ]
        );
        // Disabling is a removal, enabling an addition.
        let off = config(&stream("a", r#", "enabled": false"#), "");
        let on = config(&stream("a", ""), "");
        assert_eq!(diff(&on, &off).stream("a"), Some(StreamChange::Remove));
        assert_eq!(diff(&off, &on).stream("a"), Some(StreamChange::Add));
        assert!(diff(&off, &off.clone()).streams.is_empty());
    }

    #[test]
    fn global_sections() {
        let a = config(&stream("a", ""), "");
        let b = config(
            &stream("a", ""),
            r#""http": { "listeners": [{ "bind": "127.0.0.1:8001" }] },
               "logging": { "level": "debug" },
               "settings": { "threads": 2, "stream_bus_chunks": 512, "config_writable": false },"#,
        );
        let d = diff(&a, &b);
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
        let find = |section, action| {
            d.sections
                .iter()
                .find(|s| s.section == section && s.action == action)
                .map(|s| s.fields.clone())
        };
        assert_eq!(
            find(Section::Settings, SectionAction::ProcessRestartRequired),
            Some(vec![
                "settings.threads".to_owned(),
                "settings.stream_bus_chunks".to_owned()
            ])
        );
        assert_eq!(
            find(Section::Settings, SectionAction::Live),
            Some(vec!["settings.config_writable".to_owned()])
        );
        assert!(find(Section::Http, SectionAction::RebindListeners).is_some());
        assert!(find(Section::Logging, SectionAction::Live).is_some());
        assert!(!d.needs(SectionAction::RestartStreams));
        assert_eq!(
            restart_required(&a.settings, &b.settings),
            vec!["settings.threads", "settings.stream_bus_chunks"]
        );
    }

    #[test]
    fn failover_changes_are_live() {
        let a = config(&stream("a", OUT_UDP), "");
        // Global failover defaults: a live settings change, no stream restarts.
        let b = config(
            &stream("a", OUT_UDP),
            r#""settings": { "failover": { "down_after_s": 2, "warm_standby": true } },"#,
        );
        let d = diff(&a, &b);
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
        assert!(!d.needs(SectionAction::RestartStreams));
        assert!(d.sections.iter().any(|s| s.section == Section::Settings
            && s.action == SectionAction::Live
            && s.fields == vec!["settings.failover".to_owned()]));
        // Per-stream overrides: the stream keeps running.
        let c = config(
            &stream(
                "a",
                &format!(r#"{OUT_UDP}, "backup": {{ "mode": "passive", "return_after_s": 3 }}"#),
            ),
            "",
        );
        assert_eq!(diff(&a, &c).stream("a"), Some(StreamChange::UpdateMeta));
        // A new priority is an input change; the running stream takes it.
        let e = config(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "a", "path": "/x.ts", "priority": 3 }], "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }] }"#,
            "",
        );
        assert_eq!(
            diff(&a, &e).stream("a"),
            Some(StreamChange::ReconcileInputs)
        );
    }

    #[test]
    fn flush_ms_restarts_every_running_stream() {
        let a = config(&format!("{}, {}", stream("a", ""), stream("b", "")), "");
        let b = config(
            &format!(
                "{}, {}",
                stream("a", r#", "name": "x""#),
                stream("b", OUT_UDP)
            ),
            r#""settings": { "flush_ms": 20 },"#,
        );
        let d = diff(&a, &b);
        assert!(d.needs(SectionAction::RestartStreams));
        assert_eq!(
            changes(&d),
            vec![("a", StreamChange::Restart), ("b", StreamChange::Restart)]
        );
    }

    #[test]
    fn rtmp_changes_restart_only_the_rtmp_server() {
        let a = config(&stream("a", OUT_UDP), "");
        let b = config(
            &stream("a", OUT_UDP),
            r#""rtmp": { "listeners": [{ "bind": "127.0.0.1:19350" }], "app": "in" },"#,
        );
        let d = diff(&a, &b);
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
        assert!(d.needs(SectionAction::RestartRtmpServer));
        assert!(!d.needs(SectionAction::RestartStreams));
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::Rtmp);
        assert_eq!(d.sections[0].fields, vec!["rtmp"]);
    }

    #[test]
    fn rtsp_changes_restart_only_the_rtsp_server() {
        let a = config(&stream("a", OUT_UDP), "");
        let b = config(
            &stream("a", OUT_UDP),
            r#""rtsp": { "listeners": [{ "bind": "127.0.0.1:18554" }] },"#,
        );
        let d = diff(&a, &b);
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
        assert!(d.needs(SectionAction::RestartRtspServer));
        assert!(!d.needs(SectionAction::RestartStreams));
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::Rtsp);
        assert_eq!(d.sections[0].fields, vec!["rtsp"]);
    }

    #[test]
    fn webrtc_changes_restart_only_the_webrtc_server() {
        let a = config(&stream("a", OUT_UDP), "");
        let b = config(
            &stream("a", OUT_UDP),
            r#""webrtc": { "listen": "0.0.0.0:18189" },"#,
        );
        let d = diff(&a, &b);
        assert_eq!(d.stream("a"), Some(StreamChange::Unchanged));
        assert!(d.needs(SectionAction::RestartWebRtcServer));
        assert!(!d.needs(SectionAction::RestartStreams));
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::WebRtc);
    }

    #[test]
    fn a_dvr_change_reconciles_the_outputs_and_never_restarts_the_stream() {
        let a = config(&stream("a", OUT_UDP), "");
        let with = format!(r#"{OUT_UDP}, "dvr": {{ "retention_h": 24 }}"#);
        let b = config(&stream("a", &with), "");
        assert_eq!(
            changes(&diff(&a, &b)),
            vec![("a", StreamChange::ReconcileOutputs)]
        );
        let more = format!(r#"{OUT_UDP}, "dvr": {{ "retention_h": 48 }}"#);
        let c = config(&stream("a", &more), "");
        assert_eq!(
            changes(&diff(&b, &c)),
            vec![("a", StreamChange::ReconcileOutputs)]
        );
        let off = format!(r#"{OUT_UDP}, "dvr": {{ "enabled": false, "retention_h": 48 }}"#);
        let d = config(&stream("a", &off), "");
        assert_eq!(
            changes(&diff(&c, &d)),
            vec![("a", StreamChange::ReconcileOutputs)]
        );
        assert_eq!(
            changes(&diff(&c, &c.clone())),
            vec![("a", StreamChange::Unchanged)]
        );
    }

    #[test]
    fn settings_dvr_needs_a_process_restart() {
        let a = config(&stream("a", OUT_UDP), "");
        let b = config(
            &stream("a", OUT_UDP),
            r#""settings": { "dvr": { "min_free_gb": 20 } },"#,
        );
        let d = diff(&a, &b);
        assert!(d.needs(SectionAction::ProcessRestartRequired));
        assert_eq!(
            restart_required(&a.settings, &b.settings),
            vec!["settings.dvr"]
        );
        assert_eq!(changes(&d), vec![("a", StreamChange::Unchanged)]);
    }

    fn drm(key: &str) -> String {
        format!(
            r#""drm": {{ "providers": [{{ "id": "p", "type": "static", "keys": [{{ "key_id": "0123456789abcdef0123456789abcdef", "key": "{key}" }}] }}] }},"#
        )
    }

    const OUT_DRM: &str =
        r#", "outputs": [{ "type": "dash", "id": "d", "drm": { "provider": "p" } }]"#;

    #[test]
    fn a_changed_key_provider_reconciles_the_outputs_that_name_it() {
        let streams = format!("{},{}", stream("enc", OUT_DRM), stream("clear", OUT_UDP));
        let a = config(&streams, &drm("00112233445566778899aabbccddeeff"));
        let b = config(&streams, &drm("ffeeddccbbaa99887766554433221100"));
        let d = diff(&a, &b);
        assert_eq!(
            changes(&d),
            vec![
                ("enc", StreamChange::ReconcileOutputs),
                ("clear", StreamChange::Unchanged)
            ]
        );
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].section, Section::Drm);
        assert_eq!(d.sections[0].action, SectionAction::Live);
        assert_eq!(d.sections[0].fields, vec!["drm.providers[p]"]);
        // The ClearKey endpoint is live.
        let c = config(
            &streams,
            &format!(
                r#"{} "settings": {{ "clearkey_licence": {{}} }},"#,
                drm("00112233445566778899aabbccddeeff")
            ),
        );
        let d = diff(&a, &c);
        assert_eq!(
            changes(&d),
            vec![
                ("enc", StreamChange::Unchanged),
                ("clear", StreamChange::Unchanged)
            ]
        );
        assert_eq!(d.sections[0].fields, vec!["settings.clearkey_licence"]);
        assert_eq!(d.sections[0].action, SectionAction::Live);
    }

    /// Stream `a` with input `a` and the extra inputs `more` (JSON, each with a leading comma)
    /// and stream fields `body`.
    fn inputs(more: &str, body: &str) -> Config {
        config(
            &format!(
                r#"{{ "id": "a", "inputs": [{{ "type": "file", "id": "a", "path": "/x.ts" }}{more}]{OUT_UDP}{body} }}"#
            ),
            "",
        )
    }

    const BACKUP: &str = r#", { "type": "file", "id": "b", "path": "/b.ts" }"#;
    const PICTURE: &str = r#", { "type": "image", "id": "p", "path": "/slate.png" }"#;

    #[test]
    fn a_stream_fallback_applies_while_the_stream_runs() {
        let plain = inputs("", "");
        let slate = |path: &str| {
            inputs(
                "",
                &format!(r#", "backup": {{ "fallback": {{ "image": {{ "path": "{path}" }} }} }}"#),
            )
        };
        // Set, changed, removed: the running stream takes the new fallback input.
        for (old, new) in [
            (&plain, &slate("/s.png")),
            (&slate("/s.png"), &slate("/t.png")),
            (&slate("/s.png"), &plain),
        ] {
            assert_eq!(
                changes(&diff(old, new)),
                vec![("a", StreamChange::ReconcileInputs)]
            );
        }
        let c = input_changes(&plain, &slate("/s.png"), "a");
        assert_eq!(c.added, vec![crate::fallback::INPUT_ID]);
        assert!(!c.touches("a"));
        let c = input_changes(&slate("/s.png"), &slate("/t.png"), "a");
        assert_eq!(c.changed, vec![crate::fallback::INPUT_ID]);
        assert!(c.touches(crate::fallback::INPUT_ID));
        assert!(!c.touches("a"));
        // A picture input of its own, added, changed and removed: the same.
        let own = inputs(PICTURE, "");
        let own2 = inputs(
            r#", { "type": "image", "id": "p", "path": "/other.png" }"#,
            "",
        );
        for (old, new) in [(&plain, &own), (&own, &own2), (&own, &plain)] {
            assert_eq!(
                changes(&diff(old, new)),
                vec![("a", StreamChange::ReconcileInputs)]
            );
        }
        // The global fallback too.
        let global = config(
            &stream("a", OUT_UDP),
            r#""settings": { "failover": { "fallback": { "image": { "path": "/g.png" } } } },"#,
        );
        assert_eq!(
            changes(&diff(&config(&stream("a", OUT_UDP), ""), &global)),
            vec![("a", StreamChange::ReconcileInputs)]
        );
    }

    #[test]
    fn backup_inputs_apply_while_the_stream_runs() {
        let one = inputs("", "");
        let two = inputs(BACKUP, "");
        assert_eq!(
            changes(&diff(&one, &two)),
            vec![("a", StreamChange::ReconcileInputs)]
        );
        assert_eq!(
            changes(&diff(&two, &one)),
            vec![("a", StreamChange::ReconcileInputs)]
        );
        let c = input_changes(&two, &one, "a");
        assert_eq!(c.removed, vec!["b"]);
        assert!(!c.touches("a"));
        // A backup and an output at once: still live (outputs are reconciled as well).
        let more = config(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "a", "path": "/x.ts" }, { "type": "file", "id": "b", "path": "/b.ts" }], "outputs": [{ "type": "http_ts", "id": "h" }] }"#,
            "",
        );
        assert_eq!(
            changes(&diff(&one, &more)),
            vec![("a", StreamChange::ReconcileInputs)]
        );
        // A new priority alone is no input change for the input on air.
        let prio = inputs(
            r#", { "type": "file", "id": "b", "path": "/b.ts", "priority": 9 }"#,
            "",
        );
        let c = input_changes(&two, &prio, "a");
        assert_eq!(c, InputChanges::default());
    }

    #[test]
    fn the_active_input_changed_is_named_so_the_stream_restarts() {
        let a = inputs(BACKUP, "");
        let changed = config(
            r#"{ "id": "a", "inputs": [{ "type": "file", "id": "a", "path": "/y.ts" }, { "type": "file", "id": "b", "path": "/b.ts" }], "outputs": [{ "type": "udp", "id": "u", "address": "127.0.0.1", "port": 5000 }] }"#,
            "",
        );
        assert_eq!(
            changes(&diff(&a, &changed)),
            vec![("a", StreamChange::ReconcileInputs)]
        );
        let c = input_changes(&a, &changed, "a");
        assert!(
            c.touches("a"),
            "input `a` on air: the runtime restarts the stream"
        );
        assert!(!c.touches("b"));
    }

    #[test]
    fn inputs_with_processing_or_descrambling_still_restart() {
        let one = inputs("", "");
        let both = inputs(BACKUP, r#", "processing": { "drop_pids": [256] }"#);
        assert_eq!(
            changes(&diff(&one, &both)),
            vec![("a", StreamChange::Restart)]
        );
        let biss = r#", { "type": "file", "id": "b", "path": "/b.ts", "descramble": { "type": "biss", "key": "1234561234567812" } }"#;
        assert_eq!(
            changes(&diff(&one, &inputs(biss, ""))),
            vec![("a", StreamChange::Restart)]
        );
        // A stream that descrambles restarts for any input change.
        let descrambling = inputs(biss, "");
        let with_backup = inputs(&format!("{biss}{PICTURE}"), "");
        assert_eq!(
            changes(&diff(&descrambling, &with_backup)),
            vec![("a", StreamChange::Restart)]
        );
    }
}
