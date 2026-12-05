//! Monitoring export: push metrics and events to InfluxDB, Zabbix and webhooks, route alerts
//! to webhooks, Slack, Microsoft Teams, Telegram, e-mail, PagerDuty and Opsgenie, and the
//! threshold rules that raise alerts of their own.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::defaults::{self as d, is_default};
use super::hooks::AlertEnrich;
use crate::secret::Secret;

/// The `monitoring` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Monitoring {
    /// Exporters; each one runs independently and never blocks the stream datapath.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exporters: Vec<Exporter>,
    /// Alert rules: a measured value that stays on the wrong side of a threshold for a
    /// while raises an alert (`rule_firing`), and a second one when it is back
    /// (`rule_resolved`). Delivered by the alert exporters.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AlertRule>,
    /// Base URL of this dashboard, for example `https://gammity.example.net`. It makes the
    /// `{{url}}` field of alert templates a link to the stream (`<base>/#/streams/<id>`);
    /// without it the field is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dashboard_url: Option<String>,
    /// Send an alert when the certificate of a web listener expires within this many days, and
    /// once more when it has expired. 0 turns the alert off. Applies live.
    ///
    /// The alert event is `tls_cert_expiring`.
    #[serde(skip_serializing_if = "d::tls_expiry_days::is")]
    #[schemars(transform = d::tls_expiry_days::schema)]
    #[schemars(range(max = 365))]
    pub tls_expiry_days: u32,
    /// Alerts on the ETSI TR 101 290 indicators of every stream: per priority the number of
    /// errors in the last minute (on the outgoing stream or one of its inputs) that raises an
    /// alert. Applies live.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Tr101290Alerts>)]
    pub tr101290: Tr101290Alerts,
}

impl Default for Monitoring {
    fn default() -> Self {
        Self {
            exporters: Vec::new(),
            rules: Vec::new(),
            dashboard_url: None,
            tls_expiry_days: d::tls_expiry_days::get(),
            tr101290: Tr101290Alerts::default(),
        }
    }
}

/// Thresholds of the TR 101 290 alerts (`monitoring.tr101290`). An alert goes out when the
/// errors of a priority over the last minute reach the threshold, and again only after they
/// fell below it. 0 turns the alert of that priority off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Tr101290Alerts {
    /// Priority 1 errors per minute (sync, PAT, PMT, continuity, missing PIDs) that raise
    /// `tr101290_p1`. Default: 1.
    #[serde(skip_serializing_if = "d::tr101290_p1_threshold::is")]
    #[schemars(transform = d::tr101290_p1_threshold::schema)]
    pub p1_threshold: u32,
    /// Priority 2 errors per minute (TEI, CRC, PCR, PTS, CAT) that raise `tr101290_p2`.
    /// Default: 10.
    #[serde(skip_serializing_if = "d::tr101290_p2_threshold::is")]
    #[schemars(transform = d::tr101290_p2_threshold::schema)]
    pub p2_threshold: u32,
    /// Priority 3 errors per minute (DVB SI repetition, unreferenced PIDs) that raise
    /// `tr101290_p3`. Default: 0 (off): many IP streams carry no DVB SI.
    #[serde(skip_serializing_if = "d::tr101290_p3_threshold::is")]
    #[schemars(transform = d::tr101290_p3_threshold::schema)]
    pub p3_threshold: u32,
}

impl Default for Tr101290Alerts {
    fn default() -> Self {
        Self {
            p1_threshold: d::tr101290_p1_threshold::get(),
            p2_threshold: d::tr101290_p2_threshold::get(),
            p3_threshold: d::tr101290_p3_threshold::get(),
        }
    }
}

impl Tr101290Alerts {
    /// The threshold of `priority` (1-3); 0 is off.
    #[must_use]
    pub fn threshold(&self, priority: u8) -> u32 {
        match priority {
            1 => self.p1_threshold,
            2 => self.p2_threshold,
            _ => self.p3_threshold,
        }
    }
}

/// One exporter. The `type` key selects the variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Exporter {
    /// InfluxDB line protocol over HTTP, pushed every `interval_s`.
    Influxdb(InfluxExporter),
    /// JSON events posted to a URL.
    Webhook(WebhookExporter),
    /// Alerts as chat messages in a Slack channel (an incoming webhook; Mattermost and
    /// Discord's Slack-compatible endpoint work as well).
    Slack(SlackExporter),
    /// Alerts as messages in a Microsoft Teams channel (an incoming webhook or Workflows URL).
    Teams(TeamsExporter),
    /// Alerts as messages from a Telegram bot.
    Telegram(TelegramExporter),
    /// Alerts as e-mail over SMTP.
    Email(EmailExporter),
    /// Alerts as incidents in PagerDuty (Events API v2): firing alerts trigger, resolved
    /// alerts resolve the same incident.
    Pagerduty(PagerDutyExporter),
    /// Alerts as alerts in Opsgenie: firing alerts create, resolved alerts close the same
    /// alert.
    Opsgenie(OpsgenieExporter),
    /// Zabbix sender protocol to a trapper port, pushed every `interval_s`.
    Zabbix(ZabbixExporter),
}

impl Exporter {
    /// The exporter id, unique within `monitoring.exporters`.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Influxdb(e) => &e.id,
            Self::Webhook(e) => &e.id,
            Self::Slack(e) => &e.id,
            Self::Teams(e) => &e.id,
            Self::Telegram(e) => &e.id,
            Self::Email(e) => &e.id,
            Self::Pagerduty(e) => &e.id,
            Self::Opsgenie(e) => &e.id,
            Self::Zabbix(e) => &e.id,
        }
    }

    /// The value of the `type` key.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Influxdb(_) => "influxdb",
            Self::Webhook(_) => "webhook",
            Self::Slack(_) => "slack",
            Self::Teams(_) => "teams",
            Self::Telegram(_) => "telegram",
            Self::Email(_) => "email",
            Self::Pagerduty(_) => "pagerduty",
            Self::Opsgenie(_) => "opsgenie",
            Self::Zabbix(_) => "zabbix",
        }
    }

    /// Whether the exporter is enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        match self {
            Self::Influxdb(e) => e.enabled,
            Self::Webhook(e) => e.enabled,
            Self::Slack(e) => e.enabled,
            Self::Teams(e) => e.enabled,
            Self::Telegram(e) => e.enabled,
            Self::Email(e) => e.enabled,
            Self::Pagerduty(e) => e.enabled,
            Self::Opsgenie(e) => e.enabled,
            Self::Zabbix(e) => e.enabled,
        }
    }

    /// The `alert_enrich` binding of an alert exporter, if it has one.
    #[must_use]
    pub fn enrich(&self) -> Option<&AlertEnrich> {
        match self {
            Self::Webhook(e) => e.enrich.as_ref(),
            Self::Slack(e) => e.enrich.as_ref(),
            Self::Telegram(e) => e.enrich.as_ref(),
            Self::Email(e) => e.enrich.as_ref(),
            Self::Teams(e) => e.enrich.as_ref(),
            Self::Pagerduty(e) => e.enrich.as_ref(),
            Self::Opsgenie(e) => e.enrich.as_ref(),
            Self::Influxdb(_) | Self::Zabbix(_) => None,
        }
    }

    /// The alert routing of an exporter that delivers events (webhook, Slack, Telegram);
    /// `None` for the exporters that push metrics.
    #[must_use]
    pub fn alerts(&self) -> Option<AlertRouting<'_>> {
        match self {
            Self::Webhook(e) => Some(e.routing()),
            Self::Slack(e) => Some(e.routing()),
            Self::Teams(e) => Some(e.routing()),
            Self::Telegram(e) => Some(e.routing()),
            Self::Email(e) => Some(e.routing()),
            Self::Pagerduty(e) => Some(e.routing()),
            Self::Opsgenie(e) => Some(e.routing()),
            Self::Influxdb(_) | Self::Zabbix(_) => None,
        }
    }
}

/// The settings every alert exporter shares, borrowed from its definition.
#[derive(Debug, Clone, Copy)]
pub struct AlertRouting<'a> {
    /// Events to send (empty: the default selection, see [`WebhookEvent::opt_in`]).
    pub events: &'a [WebhookEvent],
    /// Threshold of `errors_high`.
    pub errors_threshold: Option<u32>,
    /// Minimum seconds between two alerts of the same event for the same stream.
    pub cooldown_s: u32,
    /// Timeout of one delivery, in seconds.
    pub timeout_s: u32,
    /// Retries of a failed delivery.
    pub retries: u32,
    /// Maximum number of events waiting for delivery.
    pub queue: u32,
    /// Message template.
    pub template: Option<&'a str>,
    /// Alerts below this severity are not sent.
    pub min_severity: Option<AlertSeverity>,
    /// Hours in which only serious alerts are sent.
    pub quiet_hours: Option<&'a QuietHours>,
    /// Events that follow the first one within this many seconds share one message.
    pub group_s: u32,
    /// At most this many messages per minute; the rest waits in the queue.
    pub max_per_minute: Option<u32>,
    /// The exporter opens and closes incidents (PagerDuty, Opsgenie): without an `events`
    /// list it wants the events that start and end a problem, not every notice.
    pub incident: bool,
}

impl AlertRouting<'_> {
    /// Whether the exporter wants events of `kind`: the listed ones, or, when the list is
    /// empty, all events except the opt-in ones (per viewer or per publisher).
    #[must_use]
    pub fn wants(&self, kind: WebhookEvent) -> bool {
        self.events.contains(&kind)
            || (self.events.is_empty()
                && if self.incident {
                    kind.is_incident()
                } else {
                    !kind.opt_in()
                })
    }
}

/// Which InfluxDB write API to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InfluxApi {
    /// InfluxDB 2.x: an organisation, a bucket and an access token.
    #[default]
    V2,
    /// InfluxDB 1.x: a database, optionally with a user name and password.
    V1,
}

/// InfluxDB exporter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InfluxExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Base URL of the server, for example `http://influx.example.net:8086`.
    pub url: String,
    /// Which InfluxDB version the server runs: 2.x takes an organisation, a bucket and a token;
    /// 1.x takes a database and optionally a user name and password. Default: 2.x.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<InfluxApi>)]
    pub api: InfluxApi,
    /// The organisation to write to (InfluxDB 2.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// The bucket to write to (InfluxDB 2.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// The database to write to (InfluxDB 1.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// An access token that may write to the bucket (InfluxDB 2.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// The user name, when the server asks for one (InfluxDB 1.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The password, when the server asks for one (InfluxDB 1.x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// Seconds between two pushes. Default: 10.
    #[serde(
        default = "d::monitoring_interval_s::get",
        skip_serializing_if = "d::monitoring_interval_s::is"
    )]
    #[schemars(transform = d::monitoring_interval_s::schema)]
    #[schemars(range(min = 1))]
    pub interval_s: u32,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// Tags added to every point (for example `{"site": "headend-1"}`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
}

/// An event a webhook can be told about.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WebhookEvent {
    /// A stream came on air.
    StreamOnair,
    /// A stream went off air.
    StreamOffair,
    /// The input on air changed.
    InputSwitch,
    /// An input became unavailable.
    InputDown,
    /// An input became available again.
    InputUp,
    /// Every input of a stream failed.
    AllFailed,
    /// A stream's continuity errors over the last minute reached `errors_threshold`.
    ErrorsHigh,
    /// The ETSI TR 101 290 priority 1 errors of a stream (outgoing or an input) over the last
    /// minute reached `monitoring.tr101290.p1_threshold`. `input` names the input when it is
    /// one, `value` is the number, `reason` names the indicators.
    #[serde(rename = "tr101290_p1")]
    Tr101290P1,
    /// Same for priority 2 (`monitoring.tr101290.p2_threshold`).
    #[serde(rename = "tr101290_p2")]
    Tr101290P2,
    /// Same for priority 3 (`monitoring.tr101290.p3_threshold`, off by default).
    #[serde(rename = "tr101290_p3")]
    Tr101290P3,
    /// A client session started. Only sent when listed in `events`.
    SessionStart,
    /// A client session ended, with its duration and bytes. Only sent when listed in `events`.
    SessionEnd,
    /// The picture of a stream turned black (quality monitoring).
    BlackStart,
    /// The picture is no longer black.
    BlackEnd,
    /// The picture froze.
    FreezeStart,
    /// The picture moves again.
    FreezeEnd,
    /// An audio track went silent.
    SilenceStart,
    /// An audio track has sound again.
    SilenceEnd,
    /// The loudness of an audio track left the target range.
    LoudnessOutOfRange,
    /// The loudness of an audio track is back in the target range.
    LoudnessInRange,
    /// An RTMP publisher started publishing to a listener input. Only sent when listed in
    /// `events`.
    RtmpPublishStart,
    /// The RTMP publisher of a listener input went away. Only sent when listed in `events`.
    RtmpPublishEnd,
    /// The DVR archive of a stream ran out of disk space and stopped recording. Only sent
    /// when listed in `events`.
    DvrDiskFull,
    /// The DVR archive of a stream records (again): at the start of the recorder and when it
    /// recovers from a full disk or a write error. Only sent when listed in `events`.
    DvrRecording,
    /// A transcoder lost its ffmpeg worker (it crashed, hung or stopped reading). The stream
    /// is the transcoder's source, `input` the transcoder id.
    TranscoderDown,
    /// A transcoder delivers (again).
    TranscoderUp,
    /// A transcoder ran slower than real time (speed below 0.95) for 30 s.
    TranscoderSlow,
    /// A transcoder's worker died with a device error (encoder open failed, out of memory,
    /// device lost); the GPU is avoided for 5 minutes and the worker restarts on another GPU or
    /// the CPU. The stream is the transcoder's source, `input` the transcoder id, `reason` names
    /// the device.
    GpuDegraded,
    /// A peer of the gammity link was refused (unknown peer, bad signature, address not
    /// allowed, ...); at most one per peer and minute. The stream is empty, `input` names the
    /// peer (`unknown` for an id that is not configured). Only sent when listed in `events`.
    LinkPeerRefused,
    /// The controller of the cluster changed: another node won the election, or there has
    /// been no controller for a lease. The stream is empty, `input` names the new controller
    /// (absent when there is none), `from` the previous one.
    ClusterControllerChanged,
    /// This node refused the shared config of the cluster (it does not validate here) and
    /// keeps running its last good config. The stream is empty, `input` names the shared
    /// revision, `reason` why.
    ClusterConfigOutOfSync,
    /// The cluster controller cannot place a job: no member of its group can take it (down,
    /// draining, a missing adapter or no capacity). The stream is the job's (empty for a
    /// transcoder), `reason` names the job and why. Raised once per job until it is placed.
    ClusterJobUnplaced,
    /// The cluster controller moved a job to another node (failover, drain, rebalance or a
    /// manual move). The stream is the job's (empty for a transcoder), `input` names the new
    /// node, `from` the old one, `reason` the job and why.
    ClusterJobMoved,
    /// A cluster node that runs jobs stopped answering the controller; its jobs are placed
    /// again. The stream is empty, `input` names the node.
    ClusterNodeDown,
    /// This node of a hot-standby pair (`cluster.standby`) became active: its push outputs
    /// send from now on. The stream is empty, `input` names this node, `from` the role it
    /// had (`init` or `passive`), `reason` why.
    StandbyActive,
    /// This node of a hot-standby pair became passive: its push outputs stop sending. The
    /// stream is empty, `input` names this node, `from` the role it had, `reason` why.
    StandbyPassive,
    /// A stable input delivered nothing for longer than its `hold_s`; the normal failover
    /// takes over. `input` names the input.
    InputStalled,
    /// A mirror (or the main URL) of an HLS or HTTP input failed twice in a row and is
    /// skipped for a while. `input` names the input, `reason` the host.
    MirrorDown,
    /// The delay buffer of a stable input ran dry; the output holds until it refills.
    /// `input` names the input.
    BufferUnderrun,
    /// A softcam input switched to a backup softcam because the softcam in charge failed
    /// (time-outs, empty answers or a lost connection). `input` names the stream's input,
    /// `from` the softcam that failed, `reason` the new softcam and why.
    SoftcamFailover,
    /// A softcam input is served by an earlier (preferred) softcam again after the softcam in
    /// charge had failed. `input` names the stream's input, `from` the softcam that was in
    /// charge, `reason` the softcam that took over again.
    SoftcamRecovered,
    /// The mirrored archive of a stream (`dvr.sync.mode: "mirror"`) is more than 60 s behind
    /// its upstream; at most once per minute and stream. `input` names the upstream, `reason`
    /// the lag.
    DvrSyncLag,
    /// The TLS certificate of an HTTP listener expires within `monitoring.tls_expiry_days`
    /// (once per certificate), and once more when it expired: renewal did not happen in time.
    /// The stream is empty, `input` names the listener, `reason` the certificate and its end.
    TlsCertExpiring,
    /// An HTTP listener problem that gammity worked around: a changed listener could not
    /// start (bind or TLS) and the previous one keeps running, a renewed certificate could not
    /// be loaded (the previous one stays in use), a config with unusable TLS files was refused,
    /// or a listener change that was not confirmed in time was rolled back. The stream is
    /// empty, `input` names the listener, `reason` what happened.
    ListenerFailed,
    /// A stream with `align` has not held the plan of its group for 10 s (it is behind, ahead,
    /// without a plan or on another timeline); sent once, until it is aligned again. `reason`
    /// names the state and why.
    AlignLost,
    /// A stream that was reported with `align_lost` is aligned (or converging) again.
    AlignRestored,
    /// The decider moved the group target of an align set, by an operator's request or by the
    /// automatic rise. `stream` is the stream of the controller with that align key (empty
    /// when it has none: `input` then names the key), `reason` the old and new target, the
    /// pause or skip that makes in the output, and who asked.
    AlignRetarget,
    /// A hook endpoint (`hooks.endpoints`) stopped working: its circuit breaker opened after
    /// repeated failures. Once per episode. The stream is empty, `input` names the hook id,
    /// `reason` what failed.
    HookFailing,
    /// A hook endpoint that was failing answered again. Once per episode. The stream is
    /// empty, `input` names the hook id.
    HookRecovered,
    /// The config was changed through the API or the dashboard. Only sent when listed in
    /// `events`. The stream is empty, `input` is the new short revision and `reason` the
    /// origin and the actor; the event carries no config content.
    ConfigChanged,
    /// An alert rule found its problem: a measured value stayed on the wrong side of the
    /// threshold for the rule's `for_s`. `reason` says what was measured, `value` is the
    /// measurement (rounded down) when there is one.
    RuleFiring,
    /// The problem of an alert rule is gone for the rule's `clear_s`.
    RuleResolved,
    /// A hook endpoint of the notify kind (`session_events`) is dropping events: its on-disk
    /// spool is full, its events grew too old while the receiver was away, the hand-off
    /// queue to the spool is full, or the disk failed. Batches the receiver refused are
    /// counted but not reported. Once per episode. The stream is empty, `input` names the
    /// hook id, `reason` how many were dropped and why.
    HookQueueDropping,
    /// A provisioning source has a proposal that waits for review: an automatic apply was
    /// held back (too many channels gone, or an item that does not validate). The stream is
    /// empty, `input` names the source, `reason` why.
    ProvisioningPending,
}

impl WebhookEvent {
    /// Stable lowercase name, as it appears in the posted JSON.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamOnair => "stream_onair",
            Self::StreamOffair => "stream_offair",
            Self::InputSwitch => "input_switch",
            Self::InputDown => "input_down",
            Self::InputUp => "input_up",
            Self::AllFailed => "all_failed",
            Self::ErrorsHigh => "errors_high",
            Self::Tr101290P1 => "tr101290_p1",
            Self::Tr101290P2 => "tr101290_p2",
            Self::Tr101290P3 => "tr101290_p3",
            Self::SessionStart => "session_start",
            Self::SessionEnd => "session_end",
            Self::BlackStart => "black_start",
            Self::BlackEnd => "black_end",
            Self::FreezeStart => "freeze_start",
            Self::FreezeEnd => "freeze_end",
            Self::SilenceStart => "silence_start",
            Self::SilenceEnd => "silence_end",
            Self::LoudnessOutOfRange => "loudness_out_of_range",
            Self::LoudnessInRange => "loudness_in_range",
            Self::RtmpPublishStart => "rtmp_publish_start",
            Self::RtmpPublishEnd => "rtmp_publish_end",
            Self::DvrDiskFull => "dvr_disk_full",
            Self::DvrRecording => "dvr_recording",
            Self::TranscoderDown => "transcoder_down",
            Self::TranscoderUp => "transcoder_up",
            Self::TranscoderSlow => "transcoder_slow",
            Self::GpuDegraded => "gpu_degraded",
            Self::LinkPeerRefused => "link_peer_refused",
            Self::ClusterControllerChanged => "cluster_controller_changed",
            Self::ClusterConfigOutOfSync => "cluster_config_out_of_sync",
            Self::ClusterJobUnplaced => "cluster_job_unplaced",
            Self::ClusterJobMoved => "cluster_job_moved",
            Self::ClusterNodeDown => "cluster_node_down",
            Self::StandbyActive => "standby_active",
            Self::StandbyPassive => "standby_passive",
            Self::InputStalled => "input_stalled",
            Self::MirrorDown => "mirror_down",
            Self::BufferUnderrun => "buffer_underrun",
            Self::SoftcamFailover => "softcam_failover",
            Self::SoftcamRecovered => "softcam_recovered",
            Self::DvrSyncLag => "dvr_sync_lag",
            Self::TlsCertExpiring => "tls_cert_expiring",
            Self::ListenerFailed => "listener_failed",
            Self::AlignLost => "align_lost",
            Self::AlignRestored => "align_restored",
            Self::AlignRetarget => "align_retarget",
            Self::HookFailing => "hook_failing",
            Self::HookRecovered => "hook_recovered",
            Self::ConfigChanged => "config_changed",
            Self::RuleFiring => "rule_firing",
            Self::RuleResolved => "rule_resolved",
            Self::HookQueueDropping => "hook_queue_dropping",
            Self::ProvisioningPending => "provisioning_pending",
        }
    }

    /// Whether the event is only sent when it is listed in `events`: events that occur once
    /// per viewer or per publisher would flood a receiver that did not ask for them.
    #[must_use]
    pub fn opt_in(self) -> bool {
        matches!(
            self,
            Self::SessionStart
                | Self::SessionEnd
                | Self::RtmpPublishStart
                | Self::RtmpPublishEnd
                | Self::DvrDiskFull
                | Self::DvrRecording
                | Self::LinkPeerRefused
                | Self::ConfigChanged
        )
    }

    /// Every event.
    pub const ALL: [Self; 54] = [
        Self::StreamOnair,
        Self::StreamOffair,
        Self::InputSwitch,
        Self::InputDown,
        Self::InputUp,
        Self::AllFailed,
        Self::ErrorsHigh,
        Self::Tr101290P1,
        Self::Tr101290P2,
        Self::Tr101290P3,
        Self::SessionStart,
        Self::SessionEnd,
        Self::BlackStart,
        Self::BlackEnd,
        Self::FreezeStart,
        Self::FreezeEnd,
        Self::SilenceStart,
        Self::SilenceEnd,
        Self::LoudnessOutOfRange,
        Self::LoudnessInRange,
        Self::RtmpPublishStart,
        Self::RtmpPublishEnd,
        Self::DvrDiskFull,
        Self::DvrRecording,
        Self::TranscoderDown,
        Self::TranscoderUp,
        Self::TranscoderSlow,
        Self::GpuDegraded,
        Self::LinkPeerRefused,
        Self::ClusterControllerChanged,
        Self::ClusterConfigOutOfSync,
        Self::ClusterJobUnplaced,
        Self::ClusterJobMoved,
        Self::ClusterNodeDown,
        Self::StandbyActive,
        Self::StandbyPassive,
        Self::InputStalled,
        Self::MirrorDown,
        Self::BufferUnderrun,
        Self::SoftcamFailover,
        Self::SoftcamRecovered,
        Self::DvrSyncLag,
        Self::TlsCertExpiring,
        Self::ListenerFailed,
        Self::AlignLost,
        Self::AlignRestored,
        Self::AlignRetarget,
        Self::HookFailing,
        Self::HookRecovered,
        Self::ConfigChanged,
        Self::RuleFiring,
        Self::RuleResolved,
        Self::HookQueueDropping,
        Self::ProvisioningPending,
    ];

    /// How serious an event is by itself (rules set their own): what an exporter's
    /// `min_severity` and the quiet hours compare with, and what PagerDuty and Opsgenie show
    /// as priority.
    #[must_use]
    pub fn severity(self) -> AlertSeverity {
        match self {
            Self::StreamOffair
            | Self::AllFailed
            | Self::TranscoderDown
            | Self::ClusterNodeDown
            | Self::DvrDiskFull
            | Self::TlsCertExpiring => AlertSeverity::Critical,
            Self::StreamOnair
            | Self::InputUp
            | Self::SessionStart
            | Self::SessionEnd
            | Self::BlackEnd
            | Self::FreezeEnd
            | Self::SilenceEnd
            | Self::LoudnessInRange
            | Self::RtmpPublishStart
            | Self::RtmpPublishEnd
            | Self::DvrRecording
            | Self::TranscoderUp
            | Self::SoftcamRecovered
            | Self::StandbyActive
            | Self::StandbyPassive
            | Self::ClusterJobMoved
            | Self::RuleResolved => AlertSeverity::Info,
            _ => AlertSeverity::Warning,
        }
    }

    /// Whether the event starts or ends a problem (a stream off or on air, an input down or
    /// up, a rule firing or resolved, ...): what an incident exporter (PagerDuty, Opsgenie)
    /// sends when it has no `events` list.
    #[must_use]
    pub fn is_incident(self) -> bool {
        self.resolves().is_some()
            || matches!(
                self,
                Self::StreamOffair
                    | Self::AllFailed
                    | Self::InputDown
                    | Self::BlackStart
                    | Self::FreezeStart
                    | Self::SilenceStart
                    | Self::LoudnessOutOfRange
                    | Self::TranscoderDown
                    | Self::DvrDiskFull
                    | Self::SoftcamFailover
                    | Self::RuleFiring
            )
    }

    /// For the events that end a problem: the event that started it. PagerDuty and Opsgenie
    /// resolve the incident of the starting event with it.
    #[must_use]
    pub fn resolves(self) -> Option<Self> {
        match self {
            Self::StreamOnair => Some(Self::StreamOffair),
            Self::InputUp => Some(Self::InputDown),
            Self::BlackEnd => Some(Self::BlackStart),
            Self::FreezeEnd => Some(Self::FreezeStart),
            Self::SilenceEnd => Some(Self::SilenceStart),
            Self::LoudnessInRange => Some(Self::LoudnessOutOfRange),
            Self::TranscoderUp => Some(Self::TranscoderDown),
            Self::DvrRecording => Some(Self::DvrDiskFull),
            Self::SoftcamRecovered => Some(Self::SoftcamFailover),
            Self::RuleResolved => Some(Self::RuleFiring),
            _ => None,
        }
    }
}

/// Webhook exporter: `POST`s one JSON object per event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebhookExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// URL that receives the events.
    pub url: String,
    /// Extra request headers (for example an `Authorization` header).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Secret>,
    /// Signing secret: every request carries `X-Gammity-Signature`, an HMAC-SHA256 of the
    /// timestamp and the request, so the receiver can check that gammity sent it. Optional;
    /// see docs/hooks.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// Events to send. Default: all of them, except `session_start`, `session_end`,
    /// `rtmp_publish_start`, `rtmp_publish_end`, `dvr_disk_full`, `dvr_recording` and
    /// `config_changed`, which are only sent when listed here (they are one event per viewer,
    /// publisher, archive or config change).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send an alert when a stream's continuity errors over the last minute reach this number.
    /// Without it that alert is never sent.
    ///
    /// The alert event is `errors_high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Minimum number of seconds between two events of the same kind for the same stream;
    /// events inside the window are dropped. Default: 0 (no limit).
    #[serde(
        default = "d::alert_cooldown_s::get",
        skip_serializing_if = "d::alert_cooldown_s::is"
    )]
    #[schemars(transform = d::alert_cooldown_s::schema)]
    pub cooldown_s: u32,
    /// Template of the request body, with `{{field}}` placeholders (`event`, `stream`,
    /// `stream_name`, `part`, `input`, `from`, `reason`, `value`, `time`, `host`, `version`, `url`).
    /// Without it the standard JSON object is posted. In a JSON `content_type` the values are
    /// escaped as JSON string contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// `Content-Type` of the request body. Default: `application/json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "application/json"))]
    pub content_type: Option<String>,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried (with exponential backoff, 1 s up to 60 s)
    /// before the event is dropped. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery; the oldest are dropped when the
    /// receiver is too slow. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask an `alert_enrich` hook for extra fields before an alert is sent (and, with
    /// `may_suppress`, whether to send it at all). The hook is asked in this exporter's own
    /// sink worker, so a slow hook never delays an alert producer; a failing hook sends the
    /// alert unchanged. Not asked for `session_start`, `session_end` or test messages. See
    /// docs/hooks-alert-enrich.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrich: Option<AlertEnrich>,
    /// Alerts below this severity are not sent (`info`, `warning`, `critical`). Default: all.
    /// Ordinary events have the severity listed in docs/alerts.md; rules have their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<AlertSeverity>,
    /// Quiet hours: during them only alerts of `allow_severity` and above are sent, the rest
    /// is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// At most this many messages per minute; the rest waits in the queue (and is dropped
    /// when the queue is full). Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_minute: Option<u32>,
}

/// How a Slack message looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlackStyle {
    /// A coloured attachment with a headline, the reason and the facts (stream, severity,
    /// input, value, host, time) and a link to the stream.
    #[default]
    Rich,
    /// One line of text.
    Plain,
}

/// Slack exporter: one message per event, posted to an incoming webhook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlackExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The incoming webhook URL (`https://hooks.slack.com/services/...`); the whole URL is a
    /// secret. Mattermost incoming webhooks and Discord's `.../slack` endpoint work as well.
    pub url: Secret,
    /// Events to send; same rules as the webhook exporter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send an alert when a stream's continuity errors over the last minute reach this number.
    /// Without it that alert is never sent.
    ///
    /// The alert event is `errors_high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Minimum number of seconds between two events of the same kind for the same stream.
    /// Default: 0 (no limit).
    #[serde(
        default = "d::alert_cooldown_s::get",
        skip_serializing_if = "d::alert_cooldown_s::is"
    )]
    #[schemars(transform = d::alert_cooldown_s::schema)]
    pub cooldown_s: u32,
    /// Template of the whole request body (a JSON document, for example
    /// `{"text": "{{stream}}: {{event}}"}`), with `{{field}}` placeholders. Without it a
    /// message in the `style` is posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// How a message without a `template` looks: `rich` (a coloured attachment, the
    /// default) or `plain` (one line of text).
    #[serde(default, skip_serializing_if = "d::is_default")]
    #[schemars(transform = d::default_schema::<SlackStyle>)]
    pub style: SlackStyle,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried (with exponential backoff, 1 s up to 60 s)
    /// before the event is dropped. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery; the oldest are dropped when the
    /// receiver is too slow. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask an `alert_enrich` hook for extra fields before an alert is sent (and, with
    /// `may_suppress`, whether to send it at all). The hook is asked in this exporter's own
    /// sink worker, so a slow hook never delays an alert producer; a failing hook sends the
    /// alert unchanged. Not asked for `session_start`, `session_end` or test messages. See
    /// docs/hooks-alert-enrich.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrich: Option<AlertEnrich>,
    /// Alerts below this severity are not sent (`info`, `warning`, `critical`). Default: all.
    /// Ordinary events have the severity listed in docs/alerts.md; rules have their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<AlertSeverity>,
    /// Quiet hours: during them only alerts of `allow_severity` and above are sent, the rest
    /// is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// Events that follow the first one within this many seconds are combined into one
    /// message. Default: 0 (one message per event; e-mail combines within 10 s).
    #[serde(
        default = "d::alert_group_s::get",
        skip_serializing_if = "d::alert_group_s::is"
    )]
    #[schemars(transform = d::alert_group_s::schema)]
    pub group_s: u32,
    /// At most this many messages per minute; the rest waits in the queue (and is dropped
    /// when the queue is full). Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_minute: Option<u32>,
}

/// Telegram exporter: one message per event, sent by a bot (`sendMessage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TelegramExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The token of the bot (from @BotFather, like `123456:ABC-DEF...`).
    pub bot_token: Secret,
    /// The chat that receives the messages: a numeric chat id (negative for groups and
    /// channels) or `@channelusername`. The bot must be a member of the chat.
    pub chat_id: String,
    /// Events to send; same rules as the webhook exporter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send an alert when a stream's continuity errors over the last minute reach this number.
    /// Without it that alert is never sent.
    ///
    /// The alert event is `errors_high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Minimum number of seconds between two events of the same kind for the same stream.
    /// Default: 0 (no limit).
    #[serde(
        default = "d::alert_cooldown_s::get",
        skip_serializing_if = "d::alert_cooldown_s::is"
    )]
    #[schemars(transform = d::alert_cooldown_s::schema)]
    pub cooldown_s: u32,
    /// Template of the message text (plain text), with `{{field}}` placeholders. Without it a
    /// one-line description of the event is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried (with exponential backoff, 1 s up to 60 s)
    /// before the event is dropped. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery; the oldest are dropped when Telegram
    /// is unreachable. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask an `alert_enrich` hook for extra fields before an alert is sent (and, with
    /// `may_suppress`, whether to send it at all). The hook is asked in this exporter's own
    /// sink worker, so a slow hook never delays an alert producer; a failing hook sends the
    /// alert unchanged. Not asked for `session_start`, `session_end` or test messages. See
    /// docs/hooks-alert-enrich.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrich: Option<AlertEnrich>,
    /// Alerts below this severity are not sent (`info`, `warning`, `critical`). Default: all.
    /// Ordinary events have the severity listed in docs/alerts.md; rules have their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<AlertSeverity>,
    /// Quiet hours: during them only alerts of `allow_severity` and above are sent, the rest
    /// is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// Events that follow the first one within this many seconds are combined into one
    /// message. Default: 0 (one message per event; e-mail combines within 10 s).
    #[serde(
        default = "d::alert_group_s::get",
        skip_serializing_if = "d::alert_group_s::is"
    )]
    #[schemars(transform = d::alert_group_s::schema)]
    pub group_s: u32,
    /// At most this many messages per minute; the rest waits in the queue (and is dropped
    /// when the queue is full). Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_minute: Option<u32>,
}

impl WebhookExporter {
    /// The settings this webhook exporter shares with the other alert exporters.
    #[must_use]
    pub fn routing(&self) -> AlertRouting<'_> {
        AlertRouting {
            events: &self.events,
            errors_threshold: self.errors_threshold,
            cooldown_s: self.cooldown_s,
            timeout_s: self.timeout_s,
            retries: self.retries,
            queue: self.queue,
            template: self.template.as_deref(),
            min_severity: self.min_severity,
            quiet_hours: self.quiet_hours.as_ref(),
            group_s: 0,
            max_per_minute: self.max_per_minute,
            incident: false,
        }
    }
}

impl SlackExporter {
    /// The settings this Slack exporter shares with the other alert exporters.
    #[must_use]
    pub fn routing(&self) -> AlertRouting<'_> {
        AlertRouting {
            events: &self.events,
            errors_threshold: self.errors_threshold,
            cooldown_s: self.cooldown_s,
            timeout_s: self.timeout_s,
            retries: self.retries,
            queue: self.queue,
            template: self.template.as_deref(),
            min_severity: self.min_severity,
            quiet_hours: self.quiet_hours.as_ref(),
            group_s: self.group_s,
            max_per_minute: self.max_per_minute,
            incident: false,
        }
    }
}

impl TelegramExporter {
    /// The settings this Telegram exporter shares with the other alert exporters.
    #[must_use]
    pub fn routing(&self) -> AlertRouting<'_> {
        AlertRouting {
            events: &self.events,
            errors_threshold: self.errors_threshold,
            cooldown_s: self.cooldown_s,
            timeout_s: self.timeout_s,
            retries: self.retries,
            queue: self.queue,
            template: self.template.as_deref(),
            min_severity: self.min_severity,
            quiet_hours: self.quiet_hours.as_ref(),
            group_s: self.group_s,
            max_per_minute: self.max_per_minute,
            incident: false,
        }
    }
}

/// How serious an alert is. Ordered: `info` < `warning` < `critical`.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverity {
    /// Good news or something to know (an input came back, a stream is on air).
    Info,
    /// Something is degraded but the stream still delivers.
    #[default]
    Warning,
    /// A stream or a node is down, or about to be.
    Critical,
}

impl AlertSeverity {
    /// Lowercase name, as it appears in messages and payloads.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// Hours in which an alert exporter stays quiet: only alerts of `allow_severity` and above
/// are sent, the others are dropped (and counted as suppressed). The window may cross
/// midnight (`22:00` to `07:00`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuietHours {
    /// Start, `HH:MM` on a 24-hour clock.
    #[schemars(regex(pattern = r"^([01][0-9]|2[0-3]):[0-5][0-9]$"))]
    pub from: String,
    /// End, `HH:MM`. The same as `from` means the whole day.
    #[schemars(regex(pattern = r"^([01][0-9]|2[0-3]):[0-5][0-9]$"))]
    pub to: String,
    /// IANA time zone the times are in, for example `Europe/Amsterdam`. Default: `UTC`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "UTC"))]
    pub timezone: Option<String>,
    /// Alerts of this severity and above are still sent. Default: `critical`.
    #[serde(
        default = "QuietHours::default_allow",
        skip_serializing_if = "QuietHours::is_default_allow"
    )]
    #[schemars(transform = QuietHours::allow_schema)]
    pub allow_severity: AlertSeverity,
}

impl QuietHours {
    fn default_allow() -> AlertSeverity {
        AlertSeverity::Critical
    }

    fn is_default_allow(v: &AlertSeverity) -> bool {
        *v == AlertSeverity::Critical
    }

    fn allow_schema(schema: &mut schemars::Schema) {
        schema.insert("default".to_owned(), serde_json::json!("critical"));
    }

    /// The time zone name, `UTC` when none is set.
    #[must_use]
    pub fn zone(&self) -> &str {
        self.timezone.as_deref().unwrap_or("UTC")
    }

    /// Minutes since midnight of a `HH:MM` time.
    #[must_use]
    pub fn minutes(time: &str) -> Option<u32> {
        let (h, m) = time.split_once(':')?;
        if h.len() != 2 || m.len() != 2 {
            return None;
        }
        let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some(h * 60 + m)
    }

    /// Whether `minute` (minutes since midnight in the zone of the window) is inside it.
    #[must_use]
    pub fn contains(&self, minute: u32) -> bool {
        let (Some(from), Some(to)) = (Self::minutes(&self.from), Self::minutes(&self.to)) else {
            return false;
        };
        match from.cmp(&to) {
            std::cmp::Ordering::Equal => true,
            std::cmp::Ordering::Less => (from..to).contains(&minute),
            std::cmp::Ordering::Greater => minute >= from || minute < to,
        }
    }
}

/// What a rule measures.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RuleMetric {
    /// Bit rate of the input on air, kbit/s. Use `below` for an input that starves.
    InputBitrateKbps,
    /// Bit rate of the outgoing transport stream, kbit/s.
    OutputBitrateKbps,
    /// Continuity errors in the last minute.
    CcErrorsPerMin,
    /// Number of client sessions (viewers) of the stream.
    Viewers,
    /// Speed of the transcoder of a stream that is transcoded itself, relative to real time
    /// (1.0 is real time). Use `below`.
    TranscoderSpeed,
    /// The stream plays from another input than the first one of its list (it is on its
    /// backup or fallback). Needs no threshold.
    OnBackupInput,
    /// The stream carries scrambled packets that are not descrambled (the picture is not
    /// viewable). Needs no threshold.
    Scrambled,
    /// Outputs of the stream that are configured but not running (a push output that fails
    /// to connect, for example). Use `above` 0.
    OutputsDown,
    /// Free space of the disk with the data directory, percent. Use `below`. Not
    /// per stream.
    DiskFreePercent,
    /// Free space of the disk with the DVR archives, GB. Use `below`. Not per stream.
    DvrDiskFreeGb,
    /// A DVB adapter that is not locked on its transponder. Needs no threshold. The scope is
    /// the adapter ids, not streams.
    AdapterNoLock,
    /// Signal to noise ratio of a locked DVB adapter, dB (the C/N margin). Use `below`.
    AdapterSnrDb,
}

impl RuleMetric {
    /// Every metric.
    pub const ALL: [Self; 12] = [
        Self::InputBitrateKbps,
        Self::OutputBitrateKbps,
        Self::CcErrorsPerMin,
        Self::Viewers,
        Self::TranscoderSpeed,
        Self::OnBackupInput,
        Self::Scrambled,
        Self::OutputsDown,
        Self::DiskFreePercent,
        Self::DvrDiskFreeGb,
        Self::AdapterNoLock,
        Self::AdapterSnrDb,
    ];

    /// The name in the config.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InputBitrateKbps => "input_bitrate_kbps",
            Self::OutputBitrateKbps => "output_bitrate_kbps",
            Self::CcErrorsPerMin => "cc_errors_per_min",
            Self::Viewers => "viewers",
            Self::TranscoderSpeed => "transcoder_speed",
            Self::OnBackupInput => "on_backup_input",
            Self::Scrambled => "scrambled",
            Self::OutputsDown => "outputs_down",
            Self::DiskFreePercent => "disk_free_percent",
            Self::DvrDiskFreeGb => "dvr_disk_free_gb",
            Self::AdapterNoLock => "adapter_no_lock",
            Self::AdapterSnrDb => "adapter_snr_db",
        }
    }

    /// Whether the metric is a yes/no condition (no `op` and `threshold`).
    #[must_use]
    pub fn is_condition(self) -> bool {
        matches!(
            self,
            Self::OnBackupInput | Self::Scrambled | Self::AdapterNoLock
        )
    }

    /// What the subjects of the metric are.
    #[must_use]
    pub fn scope(self) -> RuleScope {
        match self {
            Self::DiskFreePercent | Self::DvrDiskFreeGb => RuleScope::System,
            Self::AdapterNoLock | Self::AdapterSnrDb => RuleScope::Adapter,
            _ => RuleScope::Stream,
        }
    }
}

/// What a rule is evaluated for: one subject per stream, per adapter or for the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleScope {
    /// Every stream (narrowed by `streams` and `tags`).
    Stream,
    /// Every DVB adapter (narrowed by `streams`, which then holds adapter ids).
    Adapter,
    /// The server itself.
    System,
}

/// Which side of the threshold raises the alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleOp {
    /// The value is under the threshold.
    #[default]
    Below,
    /// The value is over the threshold.
    Above,
}

/// One alert rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertRule {
    /// Unique id; it is the `rule` of the alerts.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled rules are not evaluated.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// A name for people, used in messages. Default: the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What to measure.
    pub metric: RuleMetric,
    /// Which side of `threshold` is a problem. Default: `below`. Not used by the yes/no
    /// metrics.
    #[serde(default, skip_serializing_if = "d::is_default")]
    #[schemars(transform = d::default_schema::<RuleOp>)]
    pub op: RuleOp,
    /// The limit, in the unit of the metric. Not used by the yes/no metrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    /// The problem must hold this many seconds before the alert is raised. Default: 60.
    #[serde(
        default = "d::rule_for_s::get",
        skip_serializing_if = "d::rule_for_s::is"
    )]
    #[schemars(transform = d::rule_for_s::schema)]
    pub for_s: u32,
    /// The value must be good again this many seconds before the alert is resolved (against
    /// flapping). Default: 15.
    #[serde(
        default = "d::rule_clear_s::get",
        skip_serializing_if = "d::rule_clear_s::is"
    )]
    #[schemars(transform = d::rule_clear_s::schema)]
    pub clear_s: u32,
    /// How serious the alert is. Default: `warning`.
    #[serde(default, skip_serializing_if = "d::is_default")]
    #[schemars(transform = d::default_schema::<AlertSeverity>)]
    pub severity: AlertSeverity,
    /// Only these streams (or adapters, for the adapter metrics). Empty: all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<String>,
    /// Only streams with one of these tags. Empty: all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Send only through these exporters (ids), whatever their `events` list says. Empty:
    /// every alert exporter that wants `rule_firing` and `rule_resolved`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exporters: Vec<String>,
    /// Also send an alert when the problem is gone. Default: yes.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub notify_resolved: bool,
    /// Repeat the alert every this many seconds while the problem lasts. Default: 0 (once).
    #[serde(
        default = "d::rule_repeat_s::get",
        skip_serializing_if = "d::rule_repeat_s::is"
    )]
    #[schemars(transform = d::rule_repeat_s::schema)]
    pub repeat_s: u32,
}

// The threshold is a number from the config file, never NaN.
impl Eq for AlertRule {}

impl AlertRule {
    /// The name for people.
    #[must_use]
    pub fn label(&self) -> &str {
        self.name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.id)
    }
}

/// Microsoft Teams exporter: one message card per event, posted to an incoming webhook or a
/// Workflows ("When a Teams webhook request is received") URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TeamsExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The webhook URL of the channel or workflow; the whole URL is a secret.
    pub url: Secret,
    /// Events to send; same rules as the webhook exporter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send an alert when a stream's continuity errors over the last minute reach this number.
    /// Without it that alert is never sent.
    ///
    /// The alert event is `errors_high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Minimum number of seconds between two events of the same kind for the same stream.
    /// Default: 0 (no limit).
    #[serde(
        default = "d::alert_cooldown_s::get",
        skip_serializing_if = "d::alert_cooldown_s::is"
    )]
    #[schemars(transform = d::alert_cooldown_s::schema)]
    pub cooldown_s: u32,
    /// Template of the whole request body (a JSON document), with `{{field}}` placeholders.
    /// Without it an Adaptive Card message is posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried (with exponential backoff, 1 s up to 60 s)
    /// before the event is dropped. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery; the oldest are dropped when Teams is
    /// unreachable. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask an `alert_enrich` hook for extra fields before an alert is sent (and, with
    /// `may_suppress`, whether to send it at all). The hook is asked in this exporter's own
    /// sink worker, so a slow hook never delays an alert producer; a failing hook sends the
    /// alert unchanged. Not asked for `session_start`, `session_end` or test messages. See
    /// docs/hooks-alert-enrich.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrich: Option<AlertEnrich>,
    /// Alerts below this severity are not sent (`info`, `warning`, `critical`). Default: all.
    /// Ordinary events have the severity listed in docs/alerts.md; rules have their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<AlertSeverity>,
    /// Quiet hours: during them only alerts of `allow_severity` and above are sent, the rest
    /// is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// Events that follow the first one within this many seconds are combined into one
    /// message. Default: 0 (one message per event; e-mail combines within 10 s).
    #[serde(
        default = "d::alert_group_s::get",
        skip_serializing_if = "d::alert_group_s::is"
    )]
    #[schemars(transform = d::alert_group_s::schema)]
    pub group_s: u32,
    /// At most this many messages per minute; the rest waits in the queue (and is dropped
    /// when the queue is full). Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_minute: Option<u32>,
}

/// PagerDuty exporter (Events API v2): a firing alert triggers an incident, the resolved
/// alert of the same rule and stream resolves it. Events that have no resolving counterpart
/// are sent as triggers that PagerDuty groups by their dedup key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PagerDutyExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The integration (routing) key of an Events API v2 integration of a PagerDuty service.
    pub routing_key: Secret,
    /// The Events API endpoint. Default: `https://events.pagerduty.com/v2/enqueue`. Only
    /// needed for a regional or test endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "https://events.pagerduty.com/v2/enqueue"))]
    pub api_url: Option<String>,
    /// Events to send; same rules as the webhook exporter. Default here: only the events
    /// that need someone (`warning` and `critical`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send an alert when a stream's continuity errors over the last minute reach this number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Minimum number of seconds between two events of the same kind for the same stream.
    /// Default: 0 (no limit).
    #[serde(
        default = "d::alert_cooldown_s::get",
        skip_serializing_if = "d::alert_cooldown_s::is"
    )]
    #[schemars(transform = d::alert_cooldown_s::schema)]
    pub cooldown_s: u32,
    /// Template of the incident summary (plain text), with `{{field}}` placeholders. Without
    /// it a one-line description of the event is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask an `alert_enrich` hook for extra fields before an alert is sent (and, with
    /// `may_suppress`, whether to send it at all). The hook is asked in this exporter's own
    /// sink worker, so a slow hook never delays an alert producer; a failing hook sends the
    /// alert unchanged. Not asked for `session_start`, `session_end` or test messages. See
    /// docs/hooks-alert-enrich.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrich: Option<AlertEnrich>,
    /// Alerts below this severity are not sent (`info`, `warning`, `critical`). Default: all.
    /// Ordinary events have the severity listed in docs/alerts.md; rules have their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<AlertSeverity>,
    /// Quiet hours: during them only alerts of `allow_severity` and above are sent, the rest
    /// is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// At most this many messages per minute; the rest waits in the queue (and is dropped
    /// when the queue is full). Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_minute: Option<u32>,
}

/// Which Opsgenie region hosts the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpsgenieRegion {
    /// `api.opsgenie.com`.
    #[default]
    Us,
    /// `api.eu.opsgenie.com`.
    Eu,
}

impl OpsgenieRegion {
    /// The API base URL of the region.
    #[must_use]
    pub fn base_url(self) -> &'static str {
        match self {
            Self::Us => "https://api.opsgenie.com",
            Self::Eu => "https://api.eu.opsgenie.com",
        }
    }
}

/// Opsgenie exporter (Alert API): a firing alert creates an Opsgenie alert, the resolved
/// alert of the same rule and stream closes it. The alias of the alert is the dedup key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpsgenieExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The API key of an Opsgenie API integration.
    pub api_key: Secret,
    /// The region of the account. Default: `us`.
    #[serde(default, skip_serializing_if = "d::is_default")]
    #[schemars(transform = d::default_schema::<OpsgenieRegion>)]
    pub region: OpsgenieRegion,
    /// A different API base URL (a test endpoint). Overrides `region`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// The team that gets the alerts (a responder of type `team`, by name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Events to send; same rules as the webhook exporter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send an alert when a stream's continuity errors over the last minute reach this number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Minimum number of seconds between two events of the same kind for the same stream.
    /// Default: 0 (no limit).
    #[serde(
        default = "d::alert_cooldown_s::get",
        skip_serializing_if = "d::alert_cooldown_s::is"
    )]
    #[schemars(transform = d::alert_cooldown_s::schema)]
    pub cooldown_s: u32,
    /// Template of the alert message (plain text, at most 130 characters are used), with
    /// `{{field}}` placeholders. Without it a one-line description of the event is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Timeout of one request, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask an `alert_enrich` hook for extra fields before an alert is sent (and, with
    /// `may_suppress`, whether to send it at all). The hook is asked in this exporter's own
    /// sink worker, so a slow hook never delays an alert producer; a failing hook sends the
    /// alert unchanged. Not asked for `session_start`, `session_end` or test messages. See
    /// docs/hooks-alert-enrich.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrich: Option<AlertEnrich>,
    /// Alerts below this severity are not sent (`info`, `warning`, `critical`). Default: all.
    /// Ordinary events have the severity listed in docs/alerts.md; rules have their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<AlertSeverity>,
    /// Quiet hours: during them only alerts of `allow_severity` and above are sent, the rest
    /// is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// At most this many messages per minute; the rest waits in the queue (and is dropped
    /// when the queue is full). Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_minute: Option<u32>,
}

macro_rules! routing_impl {
    ($ty:ident, $group:expr, $incident:expr) => {
        impl $ty {
            /// The settings this exporter shares with the other alert exporters.
            #[must_use]
            pub fn routing(&self) -> AlertRouting<'_> {
                AlertRouting {
                    events: &self.events,
                    errors_threshold: self.errors_threshold,
                    cooldown_s: self.cooldown_s,
                    timeout_s: self.timeout_s,
                    retries: self.retries,
                    queue: self.queue,
                    template: self.template.as_deref(),
                    min_severity: self.min_severity,
                    quiet_hours: self.quiet_hours.as_ref(),
                    group_s: $group(self),
                    max_per_minute: self.max_per_minute,
                    incident: $incident,
                }
            }
        }
    };
}

routing_impl!(TeamsExporter, |e: &TeamsExporter| e.group_s, false);
routing_impl!(PagerDutyExporter, |_: &PagerDutyExporter| 0, true);
routing_impl!(OpsgenieExporter, |_: &OpsgenieExporter| 0, true);

/// How the connection to the mail server is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmailTls {
    /// Connect in clear text and upgrade with `STARTTLS` (port 587). The server must offer it.
    #[default]
    Starttls,
    /// TLS from the first byte (port 465).
    Tls,
    /// No encryption: the mail and the password travel in clear text. Only for a trusted
    /// local relay.
    None,
}

impl EmailTls {
    /// The port that goes with the mode when `port` is not set.
    #[must_use]
    pub fn default_port(self) -> u16 {
        match self {
            Self::Starttls => 587,
            Self::Tls => 465,
            Self::None => 25,
        }
    }
}

/// E-mail exporter: alerts as plain-text mail over SMTP. Events that follow each other
/// within 10 seconds are combined into one message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmailExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// The mail server (submission), for example `smtp.example.com`.
    pub host: String,
    /// Port of the server. Default: 587 for `starttls`, 465 for `tls`, 25 for `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub port: Option<u16>,
    /// How the connection is secured. Default: `starttls`. The certificate of the server is
    /// verified against the system's trusted roots.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<EmailTls>)]
    pub tls: EmailTls,
    /// User name for `AUTH PLAIN` or `AUTH LOGIN`. Without it no login is attempted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password that goes with `username`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// Sender address, for example `gammity@example.com`.
    pub from: String,
    /// Recipient addresses.
    pub to: Vec<String>,
    /// Template of the subject, with `{{field}}` placeholders; the first event of a message
    /// decides it. Default: `[gammity] {{event}}: {{stream}}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "[gammity] {{event}}: {{stream}}"))]
    pub subject: Option<String>,
    /// Events to send; same rules as the webhook exporter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WebhookEvent>,
    /// Send an alert when a stream's continuity errors over the last minute reach this number.
    /// Without it that alert is never sent.
    ///
    /// The alert event is `errors_high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub errors_threshold: Option<u32>,
    /// Minimum number of seconds between two events of the same kind for the same stream.
    /// Default: 0 (no limit).
    #[serde(
        default = "d::alert_cooldown_s::get",
        skip_serializing_if = "d::alert_cooldown_s::is"
    )]
    #[schemars(transform = d::alert_cooldown_s::schema)]
    pub cooldown_s: u32,
    /// Template of the line each event adds to the body (plain text, `{{field}}`
    /// placeholders). Without it a one-line description of the event is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Timeout of each step of the SMTP conversation, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
    /// How often a failed delivery is retried (with exponential backoff, 1 s up to 60 s)
    /// before the message is dropped. Default: 5.
    #[serde(
        default = "d::webhook_retries::get",
        skip_serializing_if = "d::webhook_retries::is"
    )]
    #[schemars(transform = d::webhook_retries::schema)]
    pub retries: u32,
    /// Maximum number of events waiting for delivery; the oldest are dropped when the mail
    /// server is unreachable. Default: 1000.
    #[serde(
        default = "d::webhook_queue::get",
        skip_serializing_if = "d::webhook_queue::is"
    )]
    #[schemars(transform = d::webhook_queue::schema)]
    #[schemars(range(min = 1))]
    pub queue: u32,
    /// Ask an `alert_enrich` hook for extra fields before an alert is sent (and, with
    /// `may_suppress`, whether to send it at all). The hook is asked in this exporter's own
    /// sink worker, so a slow hook never delays an alert producer; a failing hook sends the
    /// alert unchanged. Not asked for `session_start`, `session_end` or test messages. See
    /// docs/hooks-alert-enrich.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrich: Option<AlertEnrich>,
    /// Alerts below this severity are not sent (`info`, `warning`, `critical`). Default: all.
    /// Ordinary events have the severity listed in docs/alerts.md; rules have their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<AlertSeverity>,
    /// Quiet hours: during them only alerts of `allow_severity` and above are sent, the rest
    /// is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<QuietHours>,
    /// Events that follow the first one within this many seconds are combined into one
    /// message. Default: 0 (one message per event; e-mail combines within 10 s).
    #[serde(
        default = "d::alert_group_s::get",
        skip_serializing_if = "d::alert_group_s::is"
    )]
    #[schemars(transform = d::alert_group_s::schema)]
    pub group_s: u32,
    /// At most this many messages per minute; the rest waits in the queue (and is dropped
    /// when the queue is full). Default: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_minute: Option<u32>,
}

impl EmailExporter {
    /// The settings this e-mail exporter shares with the other alert exporters.
    #[must_use]
    pub fn routing(&self) -> AlertRouting<'_> {
        AlertRouting {
            events: &self.events,
            errors_threshold: self.errors_threshold,
            cooldown_s: self.cooldown_s,
            timeout_s: self.timeout_s,
            retries: self.retries,
            queue: self.queue,
            template: self.template.as_deref(),
            min_severity: self.min_severity,
            quiet_hours: self.quiet_hours.as_ref(),
            group_s: self.group_s,
            max_per_minute: self.max_per_minute,
            incident: false,
        }
    }

    /// The port to connect to.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port.unwrap_or_else(|| self.tls.default_port())
    }
}

/// Zabbix exporter (Zabbix sender protocol, "trapper" items).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ZabbixExporter {
    /// Unique id.
    #[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_-]{0,63}$"))]
    pub id: String,
    /// Disabled exporters do not run.
    #[serde(default = "d::yes::get", skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Address of the Zabbix server or proxy trapper, `host:port` (port 10051 when omitted).
    pub address: String,
    /// Name of the host in Zabbix that owns the trapper items.
    pub host: String,
    /// Seconds between two pushes. Default: 60.
    #[serde(
        default = "d::zabbix_interval_s::get",
        skip_serializing_if = "d::zabbix_interval_s::is"
    )]
    #[schemars(transform = d::zabbix_interval_s::schema)]
    #[schemars(range(min = 1))]
    pub interval_s: u32,
    /// Timeout of one push, in seconds. Default: 5.
    #[serde(
        default = "d::monitoring_timeout_s::get",
        skip_serializing_if = "d::monitoring_timeout_s::is"
    )]
    #[schemars(transform = d::monitoring_timeout_s::schema)]
    #[schemars(range(min = 1))]
    pub timeout_s: u32,
}
