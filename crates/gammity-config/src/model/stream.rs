//! Streams: inputs, redundancy, processing, EPG and outputs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    auth::PlayPolicy,
    cas::CaMode,
    defaults::{self as d, is_default, is_false},
    epg::StreamEpg,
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
    /// Disabled streams are not started.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Start the stream only while someone is watching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_demand: Option<OnDemand>,
    /// Inputs; at least one. An input's `priority` (1 = highest) defaults to its position in
    /// this list.
    #[schemars(length(min = 1))]
    pub inputs: Vec<Input>,
    /// Redundancy between the inputs: overrides of `settings.failover` for this stream.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Backup>)]
    #[schemars(extend("x-inherits" = true))]
    pub backup: Backup,
    /// Processing of the transport stream.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Processing>)]
    pub processing: Processing,
    /// Transcode this stream itself (AD-75): the stream keeps its id and play URLs and carries
    /// the first rendition; with two or more renditions its HLS and DASH outputs become ABR
    /// ladders. `outputs[].rendition` binds an output to one rendition or to the untranscoded
    /// `source`. See "Two ways to transcode" in docs/transcoding.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcode: Option<super::StreamTranscode>,
    /// EPG for this stream.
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
    /// other nodes (task 15.x). Absent: the filter of the stream's `link` output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<super::StreamCluster>,
    /// Where the stages of this stream run in a cluster (AD-48): the group that ingests it,
    /// the groups that deliver it and its DVR replicas. The controller's scheduler assigns
    /// each job to a node (task 15.6). Absent: the stream runs on every node that has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<super::StreamPlacement>,
}

impl Stream {
    /// The `transcode` section when it is enabled (the stream is transcoded inline, AD-75).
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

    /// The component filter intra-cluster replication applies to this stream (the config hook
    /// of task 15.x): `cluster.filter` when set, else the filter of the enabled `link` output,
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
    /// How the active input is chosen. Default: `active`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "active"))]
    pub mode: Option<BackupMode>,
    /// Seconds the active input must be unavailable without a break before the stream fails
    /// over.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub down_after_s: Option<u32>,
    /// Seconds a higher priority input must be healthy without a break before the stream
    /// returns to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_after_s: Option<u32>,
    /// Milliseconds without data (or without elementary-stream data) after which an input
    /// counts as `no_data`, 200 to 30000. Default per input type: 2000 for network inputs
    /// (http, hls, srt, rtsp, rtmp) and 1000 for udp, dvb, file and stream inputs. An explicit
    /// value applies to every input.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 200, max = 30000))]
    pub no_data_after_ms: Option<u32>,
    /// Seconds after an input starts before it may count as unavailable. Default per input
    /// type: udp, srt and file 5, http and hls 10, dvb 120.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_delay_s: Option<u32>,
    /// Seconds the active input must be unavailable before standby inputs are started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_delay_s: Option<u32>,
    /// Behaviour when every input has failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_all_failed: Option<OnAllFailed>,
    /// Keep every input running and analyzed, so a switch is instant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_standby: Option<bool>,
    /// Conditions that make an input unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub fail_on: Option<Vec<FailOn>>,
    /// Start the standby input already while the active input is degraded (continuity
    /// errors or a low bitrate), without switching.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_on_degraded: Option<bool>,
    /// Seconds a standby input started for a degraded input keeps running after it recovered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warm_grace_s: Option<u32>,
    /// `low_bitrate`: the share of the recent average bitrate, in percent, below which an
    /// input counts as degraded.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 99))]
    pub low_bitrate_percent: Option<u8>,
    /// `low_bitrate`: seconds the bitrate must stay below that share.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub low_bitrate_s: Option<u32>,
    /// Milliseconds the new input must deliver data before it may go on air.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 10000))]
    pub switch_settle_ms: Option<u32>,
    /// Seconds after which a switch happens anyway, also when the new input never delivered
    /// a keyframe.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 60))]
    pub switch_max_wait_s: Option<u32>,
}

/// Failover defaults for every stream (`settings.failover`); `streams[].backup` overrides any
/// of them per stream. Changes apply to running streams without a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Failover {
    /// Seconds the active input must be unavailable without a break before the stream fails
    /// over.
    #[serde(skip_serializing_if = "d::failover_down_after_s::is")]
    #[schemars(transform = d::failover_down_after_s::schema)]
    #[schemars(range(min = 1))]
    pub down_after_s: u32,
    /// Seconds a higher priority input must be healthy without a break before the stream
    /// returns to it.
    #[serde(skip_serializing_if = "d::failover_return_after_s::is")]
    #[schemars(transform = d::failover_return_after_s::schema)]
    pub return_after_s: u32,
    /// Milliseconds without data (or without elementary-stream data) after which an input
    /// counts as `no_data`, 200 to 30000. Default per input type: 2000 for network inputs
    /// (http, hls, srt, rtsp, rtmp) and 1000 for udp, dvb, file and stream inputs. An explicit
    /// value applies to every input.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 200, max = 30000))]
    pub no_data_after_ms: Option<u32>,
    /// Seconds after an input starts before it may count as unavailable. Default per input
    /// type: udp, srt and file 5, http and hls 10, dvb 120.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_delay_s: Option<u32>,
    /// Seconds the active input must be unavailable before standby inputs are started.
    #[serde(skip_serializing_if = "d::failover_start_delay_s::is")]
    #[schemars(transform = d::failover_start_delay_s::schema)]
    pub start_delay_s: u32,
    /// Behaviour when every input has failed.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<OnAllFailed>)]
    pub on_all_failed: OnAllFailed,
    /// Keep every input running and analyzed, so a switch is instant.
    #[serde(skip_serializing_if = "is_false")]
    pub warm_standby: bool,
    /// Conditions that make an input unavailable. Default: `no_data` and `no_psi`.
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
    /// Seconds a standby input started for a degraded input keeps running after it recovered.
    #[serde(skip_serializing_if = "d::failover_warm_grace_s::is")]
    #[schemars(transform = d::failover_warm_grace_s::schema)]
    pub warm_grace_s: u32,
    /// `low_bitrate`: the share of the recent average bitrate, in percent, below which an
    /// input counts as degraded.
    #[serde(skip_serializing_if = "d::failover_low_bitrate_percent::is")]
    #[schemars(transform = d::failover_low_bitrate_percent::schema)]
    #[schemars(range(min = 1, max = 99))]
    pub low_bitrate_percent: u8,
    /// `low_bitrate`: seconds the bitrate must stay below that share.
    #[serde(skip_serializing_if = "d::failover_low_bitrate_s::is")]
    #[schemars(transform = d::failover_low_bitrate_s::schema)]
    #[schemars(range(min = 1))]
    pub low_bitrate_s: u32,
    /// Milliseconds the new input must deliver data before it may go on air.
    #[serde(skip_serializing_if = "d::failover_switch_settle_ms::is")]
    #[schemars(transform = d::failover_switch_settle_ms::schema)]
    #[schemars(range(max = 10000))]
    pub switch_settle_ms: u32,
    /// Seconds after which a switch happens anyway, also when the new input never delivered
    /// a keyframe.
    #[serde(skip_serializing_if = "d::failover_switch_max_wait_s::is")]
    #[schemars(transform = d::failover_switch_max_wait_s::schema)]
    #[schemars(range(min = 1, max = 60))]
    pub switch_max_wait_s: u32,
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
    /// Rebuild PAT, PMT and SDT.
    #[default]
    Regenerate,
    /// Pass PSI through; only `drop_pids` applies.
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
    /// Regenerate or pass through.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PsiMode>)]
    pub mode: PsiMode,
    /// PAT repetition interval in milliseconds.
    #[serde(skip_serializing_if = "d::pat_interval_ms::is")]
    #[schemars(transform = d::pat_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pat_interval_ms: u32,
    /// PMT repetition interval in milliseconds.
    #[serde(skip_serializing_if = "d::pmt_interval_ms::is")]
    #[schemars(transform = d::pmt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub pmt_interval_ms: u32,
    /// SDT repetition interval in milliseconds.
    #[serde(skip_serializing_if = "d::sdt_interval_ms::is")]
    #[schemars(transform = d::sdt_interval_ms::schema)]
    #[schemars(range(min = 10, max = 10000))]
    pub sdt_interval_ms: u32,
    /// NIT handling. Default: `drop`.
    #[serde(skip_serializing_if = "is_nit_default")]
    #[schemars(extend("default" = "drop"))]
    pub nit: PassDrop,
    /// EIT handling of a stream without `epg`. Default: `pass`. With an `epg` section the EIT is
    /// generated from the EPG and replaces the input EIT; this setting is then ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "pass"))]
    #[schemars(extend("x-inherits" = true))]
    pub eit: Option<PassDrop>,
    /// CAT handling. Default: `drop`.
    #[serde(skip_serializing_if = "is_nit_default")]
    #[schemars(extend("default" = "drop"))]
    pub cat: PassDrop,
    /// TDT/TOT handling. Default: `pass`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TdtMode>)]
    pub tdt: TdtMode,
    /// TOT generated next to the TDT, with the same interval. Needs `tdt: "generate"`. Without
    /// it only a TDT is sent. Replaces the `[tdt-tot]` country/offset of an Astra EIT helper.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tot: Option<StreamTot>,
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
    /// Service name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Service provider name. Default: `settings.service.provider`; without that the
    /// provider of the input passes through.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-inherits" = true))]
    pub provider: Option<String>,
    /// DVB service type (1 = digital television).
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
    /// Audio languages to keep (ISO 639-2, lowercase), most preferred first; the audio streams
    /// are ordered by this list. Empty keeps all audio. When no audio stream matches, all audio
    /// is kept.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<String>,
    /// DVB subtitle languages to keep (ISO 639-2, lowercase), most preferred first. Empty
    /// keeps all subtitles.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subtitle: Vec<String>,
}

/// Processing of the transport stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Processing {
    /// PSI handling.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Psi>)]
    pub psi: Psi,
    /// Output program number.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_pnr: Option<u16>,
    /// Output transport stream id.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_tsid: Option<u16>,
    /// Output original network id.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 65535))]
    pub set_onid: Option<u16>,
    /// Service description for the SDT.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ServiceInfo>)]
    pub service: ServiceInfo,
    /// PID layout.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PidLayout>)]
    pub pid_layout: PidLayout,
    /// Explicit PID rewrites.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pid_map: Vec<PidMapEntry>,
    /// PIDs or selectors to remove. Cannot be combined with `keep_pids`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drop_pids: Vec<PidSelector>,
    /// PIDs or selectors to keep; everything else is removed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keep_pids: Vec<PidSelector>,
    /// Languages to keep.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Languages>)]
    pub languages: Languages,
    /// CA signalling: `auto` strips it when the input on air has `descramble` and passes it
    /// otherwise; `strip` removes the CA descriptors and the ECM, EMM and CAT data; `pass`
    /// forwards the CA descriptors, the ECM PIDs, the CAT and the EMM PIDs.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<CaMode>)]
    pub ca: CaMode,
    /// SCTE-35 ad cues. SCTE-35 PIDs of the input always pass through; this section enables
    /// manual cue insertion (`POST /api/v1/streams/{id}/scte35`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scte35: Option<Scte35>,
    /// Output timestamps across input switches: `continuous` rebases PCR, PTS and DTS on a
    /// switch so the timeline runs on without a jump (players and HLS see no discontinuity);
    /// `passthrough` keeps every input's own clock and flags a switch with the
    /// `discontinuity_indicator`.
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

/// SCTE-35 cue insertion (`processing.scte35`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scte35 {
    /// PID of the SCTE-35 stream cues are inserted on. When the output has no SCTE-35 stream
    /// on this PID, one is added to the PMT (stream type `0x86`, `CUEI` registration
    /// descriptor). Needs `processing.psi.mode` `regenerate`.
    #[serde(
        default = "d::scte35_pid::get",
        skip_serializing_if = "d::scte35_pid::is"
    )]
    #[schemars(transform = d::scte35_pid::schema)]
    #[schemars(range(min = 16, max = 8190))]
    pub pid: u16,
    /// Allow operators to insert cues through the API and the dashboard.
    #[serde(default, skip_serializing_if = "d::is_false")]
    pub insert: bool,
}
