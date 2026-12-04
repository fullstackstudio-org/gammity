//! [`BackupHandle`]: the live connection between a stream's failover controller and the rest
//! of the process.
//!
//! The handle lives as long as the stream (across restarts of its task). Through it:
//!
//! - the runtime pushes the failover policy (`settings.failover` merged with the stream's
//!   `backup`); a change reaches the running controller without a restart;
//! - the API selects an input by hand or returns to automatic operation (runtime state, never
//!   written to the config);
//! - the stream task publishes the controller state ([`BackupStatus`]) for the API and the
//!   dashboard, and sends [`StreamEvent`]s (input switches with their reason) to the event bus.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use tokio::sync::{broadcast, watch};

use crate::stream::StreamId;
use crate::stream::backup::{BackupMode, BackupPolicy, Health};

/// Capacity of the process-wide stream event bus.
pub const EVENT_BUS_CAPACITY: usize = 256;

/// What happened, in a [`StreamEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEventKind {
    /// The input on air changed.
    InputSwitch,
    /// An input became unavailable.
    InputDown,
    /// An input became available.
    InputUp,
    /// Every input has failed.
    AllFailed,
    /// The stream stopped sending because every input failed (`on_all_failed: stop`).
    Stopped,
    /// A manual selection was made or cleared.
    Manual,
    /// The picture turned black (quality monitoring).
    BlackStart,
    /// The picture is no longer black.
    BlackEnd,
    /// The picture froze (did not change for the configured time).
    FreezeStart,
    /// The picture moves again.
    FreezeEnd,
    /// An audio track went silent.
    SilenceStart,
    /// The audio track is no longer silent.
    SilenceEnd,
    /// The short-term loudness of an audio track left the target range.
    LoudnessOutOfRange,
    /// The short-term loudness of an audio track is back in the target range.
    LoudnessInRange,
    /// An RTMP publisher started publishing to a listener input.
    RtmpPublishStart,
    /// The RTMP publisher of a listener input went away.
    RtmpPublishEnd,
    /// The DVR archive of the stream ran out of disk space and stopped recording.
    DvrDiskFull,
    /// The DVR archive of the stream records (again).
    DvrRecording,
    /// A transcoder reading this stream lost its worker (the `input` is the transcoder id).
    TranscoderDown,
    /// A transcoder reading this stream delivers (again).
    TranscoderUp,
    /// A transcoder reading this stream runs slower than real time.
    TranscoderSlow,
    /// A GPU of a transcoder reading this stream failed (device error) and is avoided for a
    /// while (`input` is the transcoder id, `reason` names the device).
    GpuDegraded,
    /// A peer of the gammity link was refused (the stream is empty; `input` names the
    /// configured peer or `unknown`, `reason` why and from which address).
    LinkPeerRefused,
    /// The controller of the cluster changed (the stream is empty; `input` names the new
    /// controller, absent when there is none, `from` the previous one).
    ClusterControllerChanged,
    /// This node refused the shared config of the cluster and keeps its last good config
    /// (the stream is empty; `input` names the shared revision, `reason` why).
    ClusterConfigOutOfSync,
    /// The cluster controller cannot place a job (no member of its group can take it; the
    /// stream is the job's, empty for a transcoder; `reason` names the job and why).
    ClusterJobUnplaced,
    /// The cluster controller moved a job to another node (`input` is the new node, `from`
    /// the old one, `reason` the job and why).
    ClusterJobMoved,
    /// A cluster node that runs jobs stopped answering (the stream is empty; `input` names
    /// the node).
    ClusterNodeDown,
    /// This node of a hot-standby pair became active (the stream is empty; `from` is the
    /// role it had, `reason` why).
    StandbyActive,
    /// This node of a hot-standby pair became passive (the stream is empty; `from` is the
    /// role it had, `reason` why).
    StandbyPassive,
    /// A stable input delivered nothing for longer than its hold time.
    InputStalled,
    /// A mirror of an HLS or HTTP input failed twice in a row and is skipped for a while.
    MirrorDown,
    /// The delay buffer of a stable input ran dry.
    BufferUnderrun,
    /// A softcam input switched to a backup softcam (`input` is the stream's input, `from` the
    /// softcam that failed, `reason` names the new softcam and why).
    SoftcamFailover,
    /// A softcam input is served by an earlier softcam again (`input` is the stream's input,
    /// `from` the softcam that was in charge).
    SoftcamRecovered,
    /// The mirrored archive of the stream fell more than 60 s behind its upstream (`input`
    /// names the upstream, `reason` the lag).
    DvrSyncLag,
    /// The TLS certificate of an HTTP listener expires soon or expired (the stream is empty;
    /// `input` names the listener, `reason` the certificate and its end date).
    TlsCertExpiring,
    /// A changed HTTP listener could not start (bind or TLS) and the previous one keeps
    /// running, a renewed certificate could not be loaded, a config with unusable TLS files
    /// was refused, or an unconfirmed listener change was rolled back (the stream is empty;
    /// `input` names the listener, `reason` what happened).
    ListenerFailed,
    /// A stream with `align` has not held the plan of its group for 10 s (`reason` names the
    /// state and why).
    AlignLost,
    /// A stream reported with [`StreamEventKind::AlignLost`] is aligned again.
    AlignRestored,
    /// The decider moved the group target of an align set (`reason` has the old and new
    /// target, the pause or skip and who asked; the stream is empty when the controller has
    /// none with that key, `input` then names the key).
    AlignRetarget,
}

impl StreamEventKind {
    /// Stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InputSwitch => "input_switch",
            Self::InputDown => "input_down",
            Self::InputUp => "input_up",
            Self::AllFailed => "all_failed",
            Self::Stopped => "stopped",
            Self::Manual => "manual",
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
            Self::InputStalled => "input_stalled",
            Self::MirrorDown => "mirror_down",
            Self::BufferUnderrun => "buffer_underrun",
            Self::GpuDegraded => "gpu_degraded",
            Self::LinkPeerRefused => "link_peer_refused",
            Self::ClusterControllerChanged => "cluster_controller_changed",
            Self::ClusterConfigOutOfSync => "cluster_config_out_of_sync",
            Self::ClusterJobUnplaced => "cluster_job_unplaced",
            Self::ClusterJobMoved => "cluster_job_moved",
            Self::ClusterNodeDown => "cluster_node_down",
            Self::StandbyActive => "standby_active",
            Self::StandbyPassive => "standby_passive",
            Self::SoftcamFailover => "softcam_failover",
            Self::SoftcamRecovered => "softcam_recovered",
            Self::DvrSyncLag => "dvr_sync_lag",
            Self::TlsCertExpiring => "tls_cert_expiring",
            Self::ListenerFailed => "listener_failed",
            Self::AlignLost => "align_lost",
            Self::AlignRestored => "align_restored",
            Self::AlignRetarget => "align_retarget",
        }
    }

    /// Whether this is a quality monitoring event.
    pub fn is_quality(self) -> bool {
        matches!(
            self,
            Self::BlackStart
                | Self::BlackEnd
                | Self::FreezeStart
                | Self::FreezeEnd
                | Self::SilenceStart
                | Self::SilenceEnd
                | Self::LoudnessOutOfRange
                | Self::LoudnessInRange
        )
    }
}

/// An event of one stream (the `stream.event` WebSocket message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEvent {
    /// The stream.
    pub stream: StreamId,
    /// What happened.
    pub kind: StreamEventKind,
    /// The input concerned (the new input of a switch).
    pub input: Option<String>,
    /// The previous input of a switch.
    pub from: Option<String>,
    /// Why, for people.
    pub reason: String,
    /// When, Unix milliseconds.
    pub at_ms: u64,
    /// For an input switch: how it went.
    pub switch: Option<SwitchMetrics>,
}

/// How an input switch went, as the stream task measured it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchMetrics {
    /// `start`, `failover`, `return`, `manual`, `recovered` or `maintenance`.
    pub cause: &'static str,
    /// Time between the last packet of the old input and the first packet of the new one in
    /// the output, in microseconds (`None` for the first input of the stream). For an input
    /// that died it includes the time until the failure was detected.
    pub gap_us: Option<u64>,
    /// The new input started at a random access point (keyframe), every elementary stream at
    /// a PES start.
    pub keyframe_aligned: bool,
    /// Milliseconds from the decision to switch until the cut (warming up the new input).
    pub wait_ms: u64,
}

impl SwitchMetrics {
    /// The gap in whole milliseconds, rounded up (0 only for a gap below 1 µs).
    pub fn gap_ms(&self) -> Option<u64> {
        self.gap_us.map(|us| us.div_ceil(1000))
    }
}

/// Process-wide bus of [`StreamEvent`]s. Cheap to clone.
#[derive(Debug, Clone)]
pub struct StreamEvents(broadcast::Sender<StreamEvent>);

impl Default for StreamEvents {
    fn default() -> Self {
        Self(broadcast::Sender::new(EVENT_BUS_CAPACITY))
    }
}

impl StreamEvents {
    /// Creates a bus.
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes an event (dropped when nobody listens).
    pub fn send(&self, event: StreamEvent) {
        let _ = self.0.send(event);
    }

    /// Receives every event from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<StreamEvent> {
        self.0.subscribe()
    }
}

/// Unix milliseconds now.
pub(crate) fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// State of one input in a [`BackupStatus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputBackupStatus {
    /// Input id.
    pub id: String,
    /// Priority, 1 = highest.
    pub priority: u32,
    /// The input runs (subscribed and analyzed).
    pub running: bool,
    /// Health as the controller sees it.
    pub health: Health,
    /// Milliseconds in the current health (healthy or unhealthy), when known.
    pub since_ms: Option<u64>,
    /// The input is avoided because its source is in maintenance.
    pub avoided: bool,
}

/// The last switch of the input on air.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchRecord {
    /// Previous input.
    pub from: Option<String>,
    /// New input.
    pub to: String,
    /// Why, for people.
    pub reason: String,
    /// When, Unix milliseconds.
    pub at_ms: u64,
    /// How the switch went (`None` while the input on air is still being tried after every
    /// input failed).
    pub metrics: Option<SwitchMetrics>,
}

/// Published state of a stream's failover controller.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackupStatus {
    /// Mode in force.
    pub mode: Option<BackupMode>,
    /// Input selected by hand, if any.
    pub manual: Option<String>,
    /// The input the controller chose.
    pub active: Option<String>,
    /// The input the pipeline is fed from (on air). Differs from `active` while the new input
    /// warms up (until it is ready and its keyframe arrives; see [`crate::stream::splice`]).
    pub on_air: Option<String>,
    /// Every input has failed.
    pub all_failed: bool,
    /// Standby inputs were started because the active input is unavailable.
    pub preparing: bool,
    /// The input the stream is moving to because the source of its active input is in
    /// maintenance.
    pub maintenance_target: Option<String>,
    /// Per input, in config order.
    pub inputs: Vec<InputBackupStatus>,
    /// The last switch.
    pub last_switch: Option<SwitchRecord>,
}

struct Inner {
    policy: watch::Sender<BackupPolicy>,
    manual: watch::Sender<Option<String>>,
    /// Inputs (by id) whose source is in maintenance.
    avoided: ArcSwap<BTreeSet<String>>,
    status: ArcSwap<BackupStatus>,
    events: StreamEvents,
}

/// See the module docs. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct BackupHandle(Arc<Inner>);

impl fmt::Debug for BackupHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupHandle")
            .field("policy", &*self.0.policy.borrow())
            .field("manual", &*self.0.manual.borrow())
            .finish_non_exhaustive()
    }
}

impl Default for BackupHandle {
    fn default() -> Self {
        Self::new(StreamEvents::new())
    }
}

impl BackupHandle {
    /// Creates a handle with the default policy that publishes events on `events`.
    pub fn new(events: StreamEvents) -> Self {
        Self(Arc::new(Inner {
            policy: watch::Sender::new(BackupPolicy::default()),
            manual: watch::Sender::new(None),
            avoided: ArcSwap::from_pointee(BTreeSet::new()),
            status: ArcSwap::from_pointee(BackupStatus::default()),
            events,
        }))
    }

    /// Sets the policy; running controllers pick it up. Returns true if it changed.
    pub fn set_policy(&self, policy: BackupPolicy) -> bool {
        self.0.policy.send_if_modified(|p| {
            let changed = *p != policy;
            *p = policy;
            changed
        })
    }

    /// The policy in force.
    pub fn policy(&self) -> BackupPolicy {
        *self.0.policy.borrow()
    }

    /// Selects an input by id (`Some`) or returns to automatic operation (`None`).
    pub fn select(&self, input: Option<String>) {
        self.0.manual.send_if_modified(|m| {
            let changed = *m != input;
            *m = input;
            changed
        });
    }

    /// Sets the inputs (by id) whose source is in maintenance: the stream moves off them
    /// make-before-break and does not choose them again while another input can serve (see
    /// [`crate::stream::backup`]). Runtime state, read by the stream at its next control step.
    /// Returns true if it changed.
    pub fn set_avoided(&self, inputs: BTreeSet<String>) -> bool {
        if **self.0.avoided.load() == inputs {
            return false;
        }
        self.0.avoided.store(Arc::new(inputs));
        true
    }

    /// The inputs whose source is in maintenance.
    pub fn avoided(&self) -> Arc<BTreeSet<String>> {
        self.0.avoided.load_full()
    }

    /// The manual selection, if any.
    pub fn manual(&self) -> Option<String> {
        self.0.manual.borrow().clone()
    }

    /// The latest published controller state.
    pub fn status(&self) -> Arc<BackupStatus> {
        self.0.status.load_full()
    }

    /// The event bus.
    pub fn events(&self) -> &StreamEvents {
        &self.0.events
    }

    pub(crate) fn subscribe_policy(&self) -> watch::Receiver<BackupPolicy> {
        self.0.policy.subscribe()
    }

    pub(crate) fn subscribe_manual(&self) -> watch::Receiver<Option<String>> {
        self.0.manual.subscribe()
    }

    /// Forgets the published controller state, for a stream whose task was stopped on
    /// purpose (an on-demand stream without viewers): no input runs any more.
    pub fn reset_status(&self) {
        self.publish(BackupStatus::default());
    }

    pub(crate) fn publish(&self, status: BackupStatus) {
        if *self.0.status.load_full() != status {
            self.0.status.store(Arc::new(status));
        }
    }
}
