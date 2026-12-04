//! Monitoring export: push metrics and events to InfluxDB, Zabbix and webhooks, and route
//! alerts to webhooks, Slack, Telegram and e-mail.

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
}

impl Default for Monitoring {
    fn default() -> Self {
        Self {
            exporters: Vec::new(),
            dashboard_url: None,
            tls_expiry_days: d::tls_expiry_days::get(),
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
    /// Alerts as messages from a Telegram bot.
    Telegram(TelegramExporter),
    /// Alerts as e-mail over SMTP.
    Email(EmailExporter),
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
            Self::Telegram(e) => &e.id,
            Self::Email(e) => &e.id,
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
            Self::Telegram(_) => "telegram",
            Self::Email(_) => "email",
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
            Self::Telegram(e) => e.enabled,
            Self::Email(e) => e.enabled,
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
            Self::Telegram(e) => Some(e.routing()),
            Self::Email(e) => Some(e.routing()),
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
}

impl AlertRouting<'_> {
    /// Whether the exporter wants events of `kind`: the listed ones, or, when the list is
    /// empty, all events except the opt-in ones (per viewer or per publisher).
    #[must_use]
    pub fn wants(&self, kind: WebhookEvent) -> bool {
        self.events.contains(&kind) || (self.events.is_empty() && !kind.opt_in())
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
    /// A hook endpoint of the notify kind (`session_events`) is dropping events because its
    /// on-disk spool is full or its events grew too old while the receiver was away. Once
    /// per episode. The stream is empty, `input` names the hook id, `reason` what was
    /// dropped.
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
            Self::HookFailing => "hook_failing",
            Self::HookRecovered => "hook_recovered",
            Self::ConfigChanged => "config_changed",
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
    pub const ALL: [Self; 46] = [
        Self::StreamOnair,
        Self::StreamOffair,
        Self::InputSwitch,
        Self::InputDown,
        Self::InputUp,
        Self::AllFailed,
        Self::ErrorsHigh,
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
        Self::HookFailing,
        Self::HookRecovered,
        Self::ConfigChanged,
        Self::HookQueueDropping,
        Self::ProvisioningPending,
    ];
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
}

/// Slack exporter: one message per event, posted to an incoming webhook (`{"text": ...}`).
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
    /// `{"text": "{{stream}}: {{event}}"}`), with `{{field}}` placeholders. Without it
    /// `{"text": ...}` with a one-line description of the event is posted.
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
        }
    }
}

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
