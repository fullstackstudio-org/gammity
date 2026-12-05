//! Streams: inputs, redundancy, processing, EPG and outputs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    cas::CaMode,
    defaults::{self as d, is_default, is_false},
    epg::StreamEpg,
    fallback::Fallback,
    hooks::{InputSelect, Scte35Decide},
    input::Input,
    output::Output,
    pid::PidSelector,
    quality::StreamQuality,
};

/// One stream: a set of redundant inputs, processing, and outputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stream {
    /// Unique id (`a-z`, `0-9`, `_`, `-`, at most 64 characters); appears in URLs.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Free-form description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Free-form tags for grouping and filtering.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Category (group) of the stream in M3U playlists (`group-title`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// URL of the stream's logo, for M3U playlists (`tvg-logo`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    /// Picture of the stream for the dashboard, shown where there is no preview (radio, a
    /// stream without a preview output): an `http(s)://` URL, or a PNG/JPEG file. A relative
    /// path is resolved against `settings.data_dir`; `POST /api/v1/streams/{id}/image` stores
    /// an uploaded picture there and sets this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Channel id of the stream in M3U playlists (`tvg-id`). Default: `epg.xmltv_id`, else
    /// the stream id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tvg_id: Option<String>,
    /// Set on a stream that a provisioning source made (`provisioning.sources`): the source
    /// and the channel key at the provider. It links the stream to its channel, so the id can
    /// be renamed. Written by provisioning; remove it to take the stream over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioned: Option<super::Provisioned>,
    /// Disabled streams are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Start the stream only while someone is watching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_demand: Option<OnDemand>,
    /// Inputs. An input's `priority` (1 = highest) defaults to its position in this list. A
    /// stream without inputs plays its fallback, or stays off air ("No input") until one is
    /// added.
    #[serde(default)]
    pub inputs: Vec<Input>,
    /// Redundancy between the inputs: overrides of `settings.failover` for this stream.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Backup>)]
    #[schemars(extend("x-inherits" = true))]
    pub backup: Backup,
    /// Cluster alignment: play this channel at the same moment as on the other servers of the
    /// cluster. Its presence turns alignment on (`{}` uses the defaults of `settings.align`).
    /// With inline `transcode` the alignment sits in front of the transcoder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<super::StreamAlign>,
    /// Processing of the transport stream.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Processing>)]
    pub processing: Processing,
    /// Transcode this stream itself: the stream keeps its id and play URLs and carries
    /// the first rendition; with two or more renditions its HLS and DASH outputs become ABR
    /// ladders. `outputs[].rendition` binds an output to one rendition or to the untranscoded
    /// `source`. See "Two ways to transcode" in docs/transcoding.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcode: Option<super::StreamTranscode>,
    /// Programme guide for this stream: the EPG source and channel whose programme data gammity
    /// inserts into the stream as EIT (present/following and schedule) and lists in XMLTV exports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epg: Option<StreamEpg>,
    /// DVR: record the outgoing transport stream of this stream into an archive. A change
    /// restarts only the recorder. See `docs/dvr.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dvr: Option<super::dvr::StreamDvr>,
    /// Picture and audio quality monitoring (black, frozen picture, silence, loudness):
    /// overrides of `settings.quality`. Needs ffmpeg. A change restarts only the monitor,
    /// never the stream. See `docs/quality.md`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<StreamQuality>)]
    #[schemars(extend("x-inherits" = true))]
    pub quality: StreamQuality,
    /// Outputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    /// DVB Simulcrypt scrambling of everything this stream sends (every output is
    /// scrambled; `hls`, `dash` and `preview` outputs are not possible then).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scramble: Option<super::cas::Scramble>,
    /// Access policy for this stream; replaces `auth.play`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play: Option<PlayPolicy>,
    /// Cluster settings of this stream: the components intra-cluster replication copies to
    /// other nodes. Absent: the filter of the stream's `link` output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<super::StreamCluster>,
    /// Where the stages of this stream run in a cluster: the group that ingests it,
    /// the groups that deliver it and its DVR replicas. The controller's scheduler assigns
    /// each job to a node. Absent: the stream runs on every node that has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<super::StreamPlacement>,
}

impl Stream {
    /// True when `processing.psi.mode` is `auto` and this stream is a whole-transponder relay:
    /// every enabled input is a `dvb` input without `pnr` (and without its own `descramble`),
    /// and nothing needs rebuilt tables (no `epg`, `transcode`, `scramble`, and `processing`
    /// holds nothing but `drop_pids`). Such a stream passes the PSI through, so the output
    /// carries all programs of the transponder instead of only the first.
    ///
    /// Mixed input kinds never qualify: a failover from a transponder to a single program
    /// needs one consistent set of tables. The adapter-level or global `descramble` default
    /// is not visible here; the caller must also check it.
    #[must_use]
    pub fn auto_psi_passthrough(&self) -> bool {
        if self.processing.psi.mode != PsiMode::Auto
            || self.epg.is_some()
            || self.transcode.is_some()
            || self.scramble.is_some()
        {
            return false;
        }
        let mut plain = self.processing.clone();
        plain.drop_pids.clear();
        if plain != Processing::default() {
            return false;
        }
        let mut enabled = self.inputs.iter().filter(|i| i.enabled()).peekable();
        enabled.peek().is_some()
            && enabled
                .all(|i| matches!(i, Input::Dvb(d) if d.pnr.is_none() && d.descramble.is_none()))
    }

    /// True when an enabled `dvb` input takes the whole transponder (no `pnr`) while the stream
    /// rebuilds its PSI: the output then carries only the first program.
    #[must_use]
    pub fn whole_transponder_rebuilt(&self) -> bool {
        self.processing.psi.mode != PsiMode::Passthrough
            && !self.auto_psi_passthrough()
            && self
                .inputs
                .iter()
                .any(|i| i.enabled() && matches!(i, Input::Dvb(d) if d.pnr.is_none()))
    }

    /// The `transcode` section when it is enabled (the stream is transcoded inline).
    #[must_use]
    pub fn inline_transcode(&self) -> Option<&super::StreamTranscode> {
        self.transcode.as_ref().filter(|t| t.enabled)
    }

    /// The enabled `link` output of the stream, if any.
    #[must_use]
    pub fn link_output(&self) -> Option<&super::LinkOutput> {
        self.outputs.iter().find_map(|o| match o {
            Output::Link(l) if l.enabled => Some(l),
            _ => None,
        })
    }

    /// The component filter intra-cluster replication applies to this stream (the config hook):
    /// `cluster.filter` when set, else the filter of the enabled `link` output,
    /// else none. A replica cannot serve a component this filter removes.
    #[must_use]
    pub fn replication_filter(&self) -> Option<&super::ComponentFilter> {
        self.cluster
            .as_ref()
            .map(|c| &c.filter)
            .filter(|f| !f.is_empty())
            .or_else(|| self.link_output().map(|l| &l.filter))
            .filter(|f| !f.is_empty())
    }
}

/// On-demand operation of a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct OnDemand {
    /// Stop the stream after this many seconds without viewers.
    #[serde(skip_serializing_if = "d::on_demand_idle_s::is")]
    #[schemars(transform = d::on_demand_idle_s::schema)]
    #[schemars(range(min = 1))]
    pub idle_timeout_s: u32,
}

impl Default for OnDemand {
    fn default() -> Self {
        Self {
            idle_timeout_s: d::on_demand_idle_s::get(),
        }
    }
}

/// How the active input is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupMode {
    /// Fail over to the healthy input with the highest priority and return to an input with a
    /// strictly higher priority once it has been healthy for `return_after_s`.
    #[default]
    Active,
    /// Fail over to the next input in priority order and stop the previous one; after the last
    /// input comes the first again. No automatic return.
    Passive,
    /// Only manual switching.
    Disabled,
}

/// What to do when every input has failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnAllFailed {
    /// Stay on the last input.
    #[default]
    KeepLast,
    /// Stop the outputs.
    Stop,
}

/// A condition that makes an input count as failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FailOn {
    /// No packets, or no elementary-stream data, for `no_data_after_ms`.
    NoData,
    /// No PAT/PMT for the selected program.
    NoPsi,
    /// The selected program is scrambled.
    Scrambled,
    /// At least 10 continuity counter errors per second.
    CcErrors,
    /// The bitrate over the last second stayed below `low_bitrate_percent` % of the average
    /// of the last half minute for `low_bitrate_s`.
    LowBitrate,
}

/// Per-stream overrides of `settings.failover`: every field is optional and falls back to the
/// global value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Backup {
    /// How the stream picks the input on air. Automatic with return goes back to a better
    /// input once it is healthy again; in turn moves on to the next input and stays there;
    /// manual only switches when an operator does. Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "active"))]
    pub mode: Option<BackupMode>,
    /// How long the input on air must be failing without a break before the stream switches
    /// to a backup. Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub down_after_s: Option<u32>,
    /// After a failover, go back to a higher-priority input once it has been healthy for this
    /// many seconds. Empty: the global setting. 0: return immediately.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_after_s: Option<u32>,
    /// How long an input may deliver no data before it counts as failed. Empty: 2000 ms for
    /// network inputs (HTTP, HLS, SRT, RTSP, RTMP) and 1000 ms for UDP, DVB and files.
    ///
    /// 200 to 30000. An explicit value applies to every input of the stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 200, max = 30000))]
    pub no_data_after_ms: Option<u32>,
    /// Grace time after an input starts before it can count as failed, so a slow start is not a
    /// failure. Empty: 5 s for UDP, SRT and files, 10 s for HTTP and HLS, 120 s for DVB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_delay_s: Option<u32>,
    /// How long the input on air must be failing before the backups are started. Empty: the
    /// global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_delay_s: Option<u32>,
    /// What the outputs do when every input has failed: keep sending the last input, or stop.
    /// Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_all_failed: Option<OnAllFailed>,
    /// Keep every backup running and analyzed all the time, so a switch is instant. Costs the
    /// bandwidth and CPU of every input. Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_standby: Option<bool>,
    /// What makes an input count as failed. Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub fail_on: Option<Vec<FailOn>>,
    /// Start the backup already while the input on air has errors or a low bit rate, without
    /// switching yet, so a failure that follows switches seamlessly. Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_on_degraded: Option<bool>,
    /// How long a backup started for a degraded input keeps running after the input on air
    /// has recovered. Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_grace_s: Option<u32>,
    /// For "low bit rate": the input counts as degraded below this share of its recent
    /// average bit rate. Empty: the global setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 99))]
    pub low_bitrate_percent: Option<u8>,
    /// For "low bit rate": how long the bit rate must stay below that share. Empty: the global
    /// setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub low_bitrate_s: Option<u32>,
    /// How long the new input must deliver data before it goes on air. Empty: the global
    /// setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 10000))]
    pub switch_settle_ms: Option<u32>,
    /// A switch waits for a keyframe of the new input, but at most this long. Empty: the global
    /// setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60))]
    pub switch_max_wait_s: Option<u32>,
    /// What the stream sends when every input has failed, appended as its last input.
    /// Empty: `settings.failover.fallback`. `"none"`: no fallback for this stream. A stream
    /// whose last input is a fallback of its own (an `image` input, or a looping `file` input
    /// behind another input) keeps that one. See "Global fallback" in docs/failover.md.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Fallback>,
    /// Ask an `input_select` hook which input to prefer or avoid. The hook advises and the
    /// failover rules keep deciding: its preference holds only while that input is healthy,
    /// an operator's manual choice and an ad break come first, and advice that is not
    /// renewed lapses, so a dead hook always ends in plain automatic failover. Needs two or
    /// more inputs. See docs/hooks-input-select.md.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub select: Option<InputSelect>,
}

/// Failover defaults for every stream (`settings.failover`); `streams[].backup` overrides any
/// of them per stream. Changes apply to running streams without a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Failover {
    /// How long the input on air must be failing without a break before the stream switches
    /// to a backup.
    #[serde(skip_serializing_if = "d::failover_down_after_s::is")]
    #[schemars(transform = d::failover_down_after_s::schema)]
    #[schemars(range(min = 1))]
    pub down_after_s: u32,
    /// After a failover, go back to a higher-priority input once it has been healthy for this
    /// many seconds. 0: return immediately.
    #[serde(skip_serializing_if = "d::failover_return_after_s::is")]
    #[schemars(transform = d::failover_return_after_s::schema)]
    pub return_after_s: u32,
    /// How long an input may deliver no data before it counts as failed. Empty: 2000 ms for
    /// network inputs (HTTP, HLS, SRT, RTSP, RTMP) and 1000 ms for UDP, DVB and files.
    ///
    /// 200 to 30000. An explicit value applies to every input.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 200, max = 30000))]
    pub no_data_after_ms: Option<u32>,
    /// Grace time after an input starts before it can count as failed, so a slow start is not a
    /// failure. Empty: 5 s for UDP, SRT and files, 10 s for HTTP and HLS, 120 s for DVB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_delay_s: Option<u32>,
    /// How long the input on air must be failing before the backups are started.
    #[serde(skip_serializing_if = "d::failover_start_delay_s::is")]
    #[schemars(transform = d::failover_start_delay_s::schema)]
    pub start_delay_s: u32,
    /// What the outputs do when every input has failed: keep sending the last input, or stop.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnAllFailed>)]
    pub on_all_failed: OnAllFailed,
    /// Keep every backup running and analyzed all the time, so a switch is instant. Costs the
    /// bandwidth and CPU of every input.
    #[serde(skip_serializing_if = "is_false")]
    pub warm_standby: bool,
    /// What makes an input count as failed. Default: no data, or no PAT/PMT.
    #[serde(skip_serializing_if = "d::fail_on::is")]
    #[schemars(transform = d::fail_on::schema)]
    #[schemars(length(min = 1))]
    pub fail_on: Vec<FailOn>,
    /// Start the standby input already while the active input is degraded (continuity
    /// errors or a low bitrate), without switching, so a failure that follows is switched
    /// seamlessly. Costs the bandwidth and CPU of one more input while it runs. Off by
    /// default: backups then start only once the input on air is actually failing.
    #[serde(skip_serializing_if = "is_false")]
    #[schemars(extend("default" = false))]
    pub warm_on_degraded: bool,
    /// How long a backup started for a degraded input keeps running after the input on air
    /// has recovered.
    #[serde(skip_serializing_if = "d::failover_warm_grace_s::is")]
    #[schemars(transform = d::failover_warm_grace_s::schema)]
    pub warm_grace_s: u32,
    /// For "low bit rate": the input counts as degraded below this share of its recent
    /// average bit rate.
    #[serde(skip_serializing_if = "d::failover_low_bitrate_percent::is")]
    #[schemars(transform = d::failover_low_bitrate_percent::schema)]
    #[schemars(range(min = 1, max = 99))]
    pub low_bitrate_percent: u8,
    /// For "low bit rate": how long the bit rate must stay below that share.
    #[serde(skip_serializing_if = "d::failover_low_bitrate_s::is")]
    #[schemars(transform = d::failover_low_bitrate_s::schema)]
    #[schemars(range(min = 1))]
    pub low_bitrate_s: u32,
    /// How long the new input must deliver data before it goes on air.
    #[serde(skip_serializing_if = "d::failover_switch_settle_ms::is")]
    #[schemars(transform = d::failover_switch_settle_ms::schema)]
    #[schemars(range(max = 10000))]
    pub switch_settle_ms: u32,
    /// A switch waits for a keyframe of the new input, but at most this long.
    #[serde(skip_serializing_if = "d::failover_switch_max_wait_s::is")]
    #[schemars(transform = d::failover_switch_max_wait_s::schema)]
    #[schemars(range(min = 1, max = 60))]
    pub switch_max_wait_s: u32,
    /// What every stream sends when all its inputs have failed: a picture, a looping clip,
    /// another stream of this server, or a stream of a cluster node or linked server. It is
    /// appended as the last input of every stream at runtime (never written into the
    /// stream); `streams[].backup.fallback` overrides it, and a stream with a fallback input
    /// of its own keeps that one. Empty: no fallback. See "Global fallback" in
    /// docs/failover.md.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Fallback>,
}

impl Default for Failover {
    fn default() -> Self {
        Self {
            down_after_s: d::failover_down_after_s::get(),
            return_after_s: d::failover_return_after_s::get(),
            no_data_after_ms: None,
            initial_delay_s: None,
            start_delay_s: d::failover_start_delay_s::get(),
            on_all_failed: OnAllFailed::default(),
            warm_standby: false,
            fail_on: d::fail_on::get(),
            warm_on_degraded: false,
            warm_grace_s: d::failover_warm_grace_s::get(),
            low_bitrate_percent: d::failover_low_bitrate_percent::get(),
            low_bitrate_s: d::failover_low_bitrate_s::get(),
            switch_settle_ms: d::failover_switch_settle_ms::get(),
            switch_max_wait_s: d::failover_switch_max_wait_s::get(),
            fallback: None,
        }
    }
}

/// The failover settings in force for one stream: `settings.failover` with the stream's
/// `backup` overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveFailover {
    /// How the active input is chosen.
    pub mode: BackupMode,
    /// The merged values.
    pub values: Failover,
}

impl Backup {
    /// Applies these overrides to the global defaults.
    #[must_use]
    pub fn resolve(&self, global: &Failover) -> EffectiveFailover {
        EffectiveFailover {
            mode: self.mode.unwrap_or_default(),
            values: Failover {
                down_after_s: self.down_after_s.unwrap_or(global.down_after_s),
                return_after_s: self.return_after_s.unwrap_or(global.return_after_s),
                no_data_after_ms: self.no_data_after_ms.or(global.no_data_after_ms),
                initial_delay_s: self.initial_delay_s.or(global.initial_delay_s),
                start_delay_s: self.start_delay_s.unwrap_or(global.start_delay_s),
                on_all_failed: self.on_all_failed.unwrap_or(global.on_all_failed),
                warm_standby: self.warm_standby.unwrap_or(global.warm_standby),
                fail_on: self
                    .fail_on
                    .clone()
                    .unwrap_or_else(|| global.fail_on.clone()),
                warm_on_degraded: self.warm_on_degraded.unwrap_or(global.warm_on_degraded),
                warm_grace_s: self.warm_grace_s.unwrap_or(global.warm_grace_s),
                low_bitrate_percent: self
                    .low_bitrate_percent
                    .unwrap_or(global.low_bitrate_percent),
                low_bitrate_s: self.low_bitrate_s.unwrap_or(global.low_bitrate_s),
                switch_settle_ms: self.switch_settle_ms.unwrap_or(global.switch_settle_ms),
                switch_max_wait_s: self.switch_max_wait_s.unwrap_or(global.switch_max_wait_s),
                fallback: self.fallback.clone().or_else(|| global.fallback.clone()),
            },
        }
    }
}

/// Default `initial_delay_s` of an input type (the `type` key of the input).
#[must_use]
pub fn default_initial_delay_s(kind: &str) -> u32 {
    match kind {
        "http" | "hls" | "rtsp" | "gammity" => 10,
        "dvb" => 120,
        _ => 5,
    }
}

/// Default `no_data_after_ms` of an input type (the `type` key of the input): network inputs
/// stall for short moments now and then, so they get a longer window than local ones.
#[must_use]
pub fn default_no_data_after_ms(kind: &str) -> u32 {
    match kind {
        "http" | "hls" | "srt" | "rtsp" | "rtmp" | "gammity" => 2000,
        _ => 1000,
    }
}

/// Whether PSI is rebuilt or passed through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PsiMode {
    /// Decide per stream: pass the tables through when every enabled input is a `dvb` input
    /// without `pnr` (the whole transponder) and nothing else on the stream needs rebuilt
    /// tables; rebuild them otherwise.
    #[default]
    Auto,
    /// Rebuild PAT, PMT and SDT.
    Regenerate,
    /// Pass the program tables of the input through unchanged; only the PID removal applies.
    Passthrough,
}

/// Pass or drop a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PassDrop {
    /// Pass the table from the input.
    #[default]
    Pass,
    /// Remove the table.
    Drop,
}

/// Handling of the time tables (TDT/TOT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TdtMode {
    /// Pass from the input.
    #[default]
    Pass,
    /// Remove.
    Drop,
    /// Generate a TDT from the system clock. Add `psi.tot` to send a TOT as well.
    Generate,
}

/// The TOT (time offset table) that gammity generates next to a generated TDT. It carries one
/// `local_time_offset_descriptor` (EN 300 468 section 5.2.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamTot {
    /// ISO 3166-1 alpha-3 country code, for example `NLD`.
    #[schemars(regex(pattern = r"^[A-Z]{3}$"))]
    pub country: String,
    /// `country_region_id` (0..=63). Default: 0.
    #[serde(default, skip_serializing_if = "d::is_zero_u8")]
    #[schemars(range(min = 0, max = 63))]
    #[schemars(extend("default" = 0))]
    pub region_id: u8,
    /// `auto` derives the current offset, the next daylight saving change and the offset after
    /// it from `timezone`. A fixed offset such as `+01:00` or `-03:30` is sent as is, without
    /// a change. Default: `auto`.
    #[serde(default = "default_tot_offset", skip_serializing_if = "is_auto_offset")]
    #[schemars(extend("default" = "auto"))]
    pub offset: String,
    /// IANA time zone, for example `Europe/Amsterdam`. Required with `offset: "auto"`, not
    /// allowed with a fixed offset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

fn default_tot_offset() -> String {
    "auto".to_owned()
}

fn is_auto_offset(v: &str) -> bool {
    v == "auto"
}

impl StreamTot {
    /// True when the offset is derived from the time zone.
    #[must_use]
    pub fn is_auto(&self) -> bool {
        self.offset == "auto"
    }

    /// The fixed offset in minutes east of UTC; `None` for `auto` or an invalid value.
    #[must_use]
    pub fn fixed_minutes(&self) -> Option<i32> {
        parse_fixed_offset(&self.offset)
    }
}

/// Parses `+HH:MM` or `-HH:MM` (at most 14:00) into minutes east of UTC.
#[must_use]
pub fn parse_fixed_offset(s: &str) -> Option<i32> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !(h.bytes().chain(m.bytes())).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    (m < 60 && h * 60 + m <= 14 * 60).then_some(sign * (h * 60 + m))
}

/// PSI handling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Psi {
    /// Rebuild the program tables (PAT, PMT, SDT) for this stream, or pass the tables of the
    /// input through unchanged. Most settings on this tab need them rebuilt. `auto` rebuilds
    /// them, except for a stream that takes a whole transponder from a `dvb` input without a
    /// program number (see docs/dvb.md): that one passes them through, so every program
    /// reaches the output.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PsiMode>)]
    pub mode: PsiMode,
    /// How often the PAT is repeated, in milliseconds.
    #[serde(skip_serializing_if = "d::pat_interval_ms::is")]
    #[schemars(transform = d::pat_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pat_interval_ms: u32,
    /// How often the PMT is repeated, in milliseconds.
    #[serde(skip_serializing_if = "d::pmt_interval_ms::is")]
    #[schemars(transform = d::pmt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pmt_interval_ms: u32,
    /// How often the SDT (channel name and provider) is repeated, in milliseconds.
    #[serde(skip_serializing_if = "d::sdt_interval_ms::is")]
    #[schemars(transform = d::sdt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub sdt_interval_ms: u32,
    /// Pass the network table (NIT) of the input on, or remove it. Default: removed.
    #[serde(skip_serializing_if = "is_nit_default")]
    #[schemars(extend("default" = "drop"))]
    pub nit: PassDrop,
    /// Pass the programme guide (EIT) of the input on, or remove it. Default: passed on. A
    /// stream with its own EPG source sends that guide instead.
    ///
    /// With an `epg` section the EIT is generated from the EPG and replaces the input EIT; this
    /// setting is then ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "pass"))]
    #[schemars(extend("x-inherits" = true))]
    pub eit: Option<PassDrop>,
    /// Pass the conditional access table (CAT) of the input on, or remove it. Default: removed.
    #[serde(skip_serializing_if = "is_nit_default")]
    #[schemars(extend("default" = "drop"))]
    pub cat: PassDrop,
    /// The time tables (TDT, TOT) that set the clock of receivers: pass them on, remove them
    /// or generate them from the server clock. Default: passed on.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TdtMode>)]
    pub tdt: TdtMode,
    /// Also send a time offset table (TOT) with the local time zone, next to a generated TDT.
    /// Off: only the TDT is sent.
    ///
    /// Same interval as the TDT. Needs `tdt: "generate"`. Replaces the `[tdt-tot]`
    /// country/offset of an Astra EIT helper.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tot: Option<StreamTot>,
    /// Your own tables, sent next to the generated ones or instead of one (expert). Each
    /// is given as JSON, as hexadecimal or as base64 sections; gammity computes the CRC and
    /// moves the version on when the content changes. Needs `mode: "regenerate"`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_tables: Vec<super::CustomTable>,
}

// NIT and CAT default to `drop`, the opposite of `PassDrop::default()`.
fn is_nit_default(v: &PassDrop) -> bool {
    *v == PassDrop::Drop
}

impl Default for Psi {
    fn default() -> Self {
        Self {
            mode: PsiMode::default(),
            pat_interval_ms: d::pat_interval_ms::get(),
            pmt_interval_ms: d::pmt_interval_ms::get(),
            sdt_interval_ms: d::sdt_interval_ms::get(),
            nit: PassDrop::Drop,
            eit: None,
            cat: PassDrop::Drop,
            tdt: TdtMode::default(),
            tot: None,
            custom_tables: Vec::new(),
        }
    }
}

impl Psi {
    /// The effective EIT handling for a stream that does (or does not) have an `epg` section.
    #[must_use]
    pub fn eit_or_default(&self, stream_has_epg: bool) -> PassDrop {
        self.eit.unwrap_or(if stream_has_epg {
            PassDrop::Drop
        } else {
            PassDrop::Pass
        })
    }
}

/// Service description written to the SDT.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct ServiceInfo {
    /// The channel name receivers show in their channel list. Empty: the name from the input
    /// is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The provider name receivers show next to the channel. Empty: `settings.service.provider`,
    /// and without that the provider from the input is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-inherits" = true))]
    pub provider: Option<String>,
    /// The DVB service type: 1 for TV, 2 for radio, 25 for HD TV. Empty: the type from the
    /// input is kept.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub service_type: Option<u8>,
}

impl ServiceInfo {
    /// The provider name the SDT carries: this one, else the global default (`None`: the
    /// input's provider passes through).
    #[must_use]
    pub fn provider_or<'a>(&'a self, defaults: &'a super::ServiceDefaults) -> Option<&'a str> {
        self.provider.as_deref().or(defaults.provider.as_deref())
    }
}

/// PID layout of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PidLayout {
    /// Keep the PIDs of the input.
    #[default]
    Preserve,
    /// Renumber PIDs to a fixed layout.
    Normalize,
}

/// Rewrite one PID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PidMapEntry {
    /// The PID or selector to rewrite.
    pub from: PidSelector,
    /// The new PID (32..=8190).
    #[schemars(range(min = 32, max = 8190))]
    pub to: u16,
}

/// Which languages to keep, most preferred first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Languages {
    /// Audio languages to keep as three-letter codes (`eng`, `nld`), most preferred first; the
    /// audio tracks are ordered by this list. Empty: all audio is kept.
    ///
    /// ISO 639-2, lowercase. When no audio stream matches, all audio is kept.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<String>,
    /// Subtitle languages to keep as three-letter codes, most preferred first. Empty: all
    /// subtitles are kept.
    ///
    /// DVB subtitles, ISO 639-2, lowercase.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subtitle: Vec<String>,
}

/// Processing of the transport stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Processing {
    /// How the program tables (PAT, PMT, SDT and the other DVB tables) of the output are made.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Psi>)]
    pub psi: Psi,
    /// The program number (service id) the outgoing stream gets. Empty: the program number of
    /// the input is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_pnr: Option<u16>,
    /// The transport stream id written into the output tables. Empty: the id of the input is
    /// kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_tsid: Option<u16>,
    /// The original network id written into the output tables. Empty: the id of the input is
    /// kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_onid: Option<u16>,
    /// The channel name, provider and service type that receivers show (written to the SDT).
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ServiceInfo>)]
    pub service: ServiceInfo,
    /// Whether the output keeps the PID numbers of the input or gets a fixed, predictable
    /// numbering. Default: keep the input's PIDs.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PidLayout>)]
    pub pid_layout: PidLayout,
    /// Give single PIDs a new number in the output, for a receiver that expects fixed PIDs.
    /// Empty: no PID is renumbered.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pid_map: Vec<PidMapEntry>,
    /// PIDs to remove from the output, by number or by kind (`teletext`, `audio#1`,
    /// `codec:ac3`). Empty: nothing is removed. Cannot be combined with keeping only some PIDs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_pids: Vec<PidSelector>,
    /// Keep only these PIDs, by number or by kind (`video`, `audio`, `pmt`); everything else
    /// is removed. Empty: everything is kept.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keep_pids: Vec<PidSelector>,
    /// Which audio and subtitle languages the output keeps, and in which order.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Languages>)]
    pub languages: Languages,
    /// What happens to the encryption signalling (CA descriptors, ECM, EMM and CAT) of the
    /// input. Automatic removes it when the input is descrambled here and passes it otherwise.
    ///
    /// `auto` strips it when the input on air has `descramble` and passes it otherwise; `strip`
    /// removes the CA descriptors and the ECM, EMM and CAT data; `pass` forwards the CA
    /// descriptors, the ECM PIDs, the CAT and the EMM PIDs.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CaMode>)]
    pub ca: CaMode,
    /// Inserting your own SCTE-35 ad markers. The ad markers of the input always pass through;
    /// without this section no markers are added.
    ///
    /// Enables manual cue insertion (`POST /api/v1/streams/{id}/scte35`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scte35: Option<Scte35>,
    /// What the clock of the output does when the stream switches to another input.
    /// Continuous keeps one unbroken timeline, so players and HLS see no jump.
    ///
    /// `continuous` rebases PCR, PTS and DTS on a switch so the timeline runs on without a jump
    /// (players and HLS see no discontinuity); `passthrough` keeps every input's own clock and
    /// flags a switch with the `discontinuity_indicator`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Timestamps>)]
    pub timestamps: Timestamps,
}

/// Output timestamps across input switches (`processing.timestamps`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Timestamps {
    /// Rebase PCR, PTS and DTS on a switch so the output timeline continues.
    #[default]
    Continuous,
    /// Keep every input's own clock; a switch is a signalled discontinuity.
    Passthrough,
}

impl Scte35 {
    /// The section as the datapath sees it: without `decide` (the hook is asked in the
    /// background and applies live) and `None` when nothing else is set (a section that only
    /// has the defaults changes nothing in the running stream).
    #[must_use]
    pub fn datapath(&self) -> Option<Self> {
        let mut section = self.clone();
        section.decide = None;
        let inert = !section.insert && d::scte35_pid::is(&section.pid);
        (!inert).then_some(section)
    }
}

/// SCTE-35 cue insertion (`processing.scte35`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scte35 {
    /// The PID the inserted ad markers are sent on. Needs the program tables to be rebuilt.
    ///
    /// When the output has no SCTE-35 stream on this PID, one is added to the PMT (stream type
    /// `0x86`, `CUEI` registration descriptor). Needs `processing.psi.mode` `regenerate`.
    #[serde(
        default = "d::scte35_pid::get",
        skip_serializing_if = "d::scte35_pid::is"
    )]
    #[schemars(transform = d::scte35_pid::schema)]
    #[schemars(range(min = 16, max = 8190))]
    pub pid: u16,
    /// Lets operators start and end ad breaks on this stream from the dashboard or the API.
    /// Off: only the ad markers of the input pass through.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub insert: bool,
    /// Ask a `scte35_decide` hook what to do with every ad break (a `splice_insert` out or a
    /// `time_signal` that starts a break): pass it, switch to the `slate` input, or switch to
    /// another input of the stream for the length of the break. Works without `insert`. The
    /// cue itself passes through unchanged. See docs/hooks-scte35-decide.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decide: Option<Scte35Decide>,
}
