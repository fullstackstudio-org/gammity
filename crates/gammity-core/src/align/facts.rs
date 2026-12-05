//! What a playout buffer reports: its state, its delay against the plan and the samples the
//! decider matches timelines with. Plain data; the cluster code converts the moments to the
//! cluster clock.

use std::time::Duration;

use tokio::time::Instant;

/// Alignment state of a stream on one server (the `state` of the API).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AlignState {
    /// On the plan, within the tolerance.
    Aligned,
    /// On a plan that fits, not yet within the tolerance (a step or the servo is under way).
    Converging,
    /// Too late for the group: plays with its floor.
    Behind,
    /// Too early for the group: holds its maximum.
    Ahead,
    /// Alone in its align set (or no cluster): plays with its floor.
    Alone,
    /// No plan yet: plays with its floor.
    #[default]
    NoPlan,
    /// The content is not on the timeline of the plan (another encoder, a jump of the source):
    /// plays on without a step until a plan for the new timeline comes.
    DifferentSource,
    /// The stream cannot be aligned: it has neither a clear video stream nor a PCR.
    Unsupported,
    /// The input on air pulls the channel from another member.
    FedByMember,
    /// Alignment is off.
    Off,
    /// The memory budget of the server (`settings.align.memory_mb`) is spent: the stream plays
    /// with its floor, whatever the plan asks, until memory is free again.
    NoMemory,
}

impl AlignState {
    /// Stable lowercase name, for the API, logs and metrics.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Aligned => "aligned",
            Self::Converging => "converging",
            Self::Behind => "behind",
            Self::Ahead => "ahead",
            Self::Alone => "alone",
            Self::NoPlan => "no_plan",
            Self::DifferentSource => "different_source",
            Self::Unsupported => "unsupported",
            Self::FedByMember => "fed_by_member",
            Self::Off => "off",
            Self::NoMemory => "no_memory",
        }
    }
}

/// Why a stream is not aligned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlignReason {
    /// The server receives the content too late for the group target (it lacks the time in
    /// [`Facts::reason_ms`]).
    TooFarBehind,
    /// Following the group would need more than the maximum buffer (by [`Facts::reason_ms`]).
    MaxReached,
    /// The byte cap (`max_bitrate_mbps`) leaves less room than the maximum.
    ByteCap,
    /// The stream has no video (what stage 1 reported for radio; kept so the facts of older
    /// servers are understood).
    NoVideo,
    /// The stream has neither a clear video stream nor a PCR to sample.
    NoPcr,
    /// The source timeline jumped (an encoder restart, another input) away from the plan.
    TimelineJump,
}

impl AlignReason {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TooFarBehind => "too_far_behind",
            Self::MaxReached => "max_reached",
            Self::ByteCap => "byte_cap",
            Self::NoVideo => "no_video",
            Self::NoPcr => "no_pcr",
            Self::TimelineJump => "timeline_jump",
        }
    }
}

/// What a [`Sample`] is taken at, and so how it is matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SampleKind {
    /// A video keyframe: keyed by its PTS, the digest covers its first elementary stream
    /// bytes. Matches across hops that repack TS and PES.
    #[default]
    Keyframe,
    /// A packet of the PCR grid (radio, a channel passed on scrambled): keyed by its PCR / 300
    /// (the 33-bit PCR base), the digest covers that packet. Matches the same transport only.
    Pcr,
}

impl SampleKind {
    /// Stable lowercase name, for the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keyframe => "keyframe",
            Self::Pcr => "pcr",
        }
    }
}

/// One sampling point as it arrived (a keyframe, or a packet of the PCR grid): what the
/// decider matches the timelines of members with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// What it was taken at.
    pub kind: SampleKind,
    /// Source PTS (33-bit, 90 kHz) of the keyframe, or the source PCR base (PCR / 300) of the
    /// grid packet.
    pub pts: u64,
    /// FNV-1a digest of the first elementary stream bytes of the keyframe (see
    /// [`super::sample::DIGEST_BYTES`]; independent of TS and PES packing), or of the grid
    /// packet (see [`super::sample::packet_digest`]).
    pub digest: u64,
    /// When it arrived, on the live edge (the low envelope of arrival minus source time, so
    /// bursts of the input do not show).
    pub arrival: Instant,
}

/// Where the live edge of this server is: content with source PTS `pts` arrives at `at`; any
/// other PTS arrives at `at` plus its PTS distance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveEdge {
    /// Source PTS (33-bit, 90 kHz).
    pub pts: u64,
    /// Its arrival in the local clock.
    pub at: Instant,
}

/// Counters of a playout buffer since it was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayoutCounters {
    /// Steps that made the output wait (a pause at a keyframe).
    pub steps_wait: u64,
    /// Steps that skipped content (at a keyframe).
    pub steps_drop: u64,
    /// Total time of the waits.
    pub waited: Duration,
    /// Total content skipped by drops (and by the byte cap).
    pub skipped: Duration,
    /// Content missing from the input (an outage): played as a gap of its own length.
    pub gaps: u64,
    /// Units (GOPs) dropped because their content was played or queued already.
    pub overlaps: u64,
    /// Units dropped because they arrived after their moment.
    pub late: u64,
    /// Units dropped because the byte cap was reached.
    pub capped: u64,
    /// Jumps of the source timeline.
    pub timeline_jumps: u64,
    /// GOPs cut short so nothing is held longer than the maximum (the live edge moved inside
    /// them: a burst of the input ended).
    pub max_cuts: u64,
    /// Times the PAT and PMT went out again during an output gap.
    pub psi_repeats: u64,
}

/// What a playout buffer reports; see the module documentation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Facts {
    /// The state.
    pub state: AlignState,
    /// Why it is not aligned, if it is not.
    pub reason: Option<AlignReason>,
    /// The time behind the plan (`TooFarBehind`) or beyond the maximum (`MaxReached`,
    /// `ByteCap`), in milliseconds.
    pub reason_ms: Option<u64>,
    /// Generation of the schedule applied, if any.
    pub generation: Option<u64>,
    /// The last keyframes as they arrived, oldest first.
    pub samples: Vec<Sample>,
    /// The live edge, once content arrived.
    pub edge: Option<LiveEdge>,
    /// The smallest buffer of this server: its floor and the cover of its backup inputs.
    pub floor: Duration,
    /// How much of the floor allows for the lag of backup inputs (`cover_backups`).
    pub cover: Duration,
    /// The largest buffer of this server.
    pub max: Duration,
    /// How long content is held now, from the live edge to its moment of sending.
    pub delay: Option<Duration>,
    /// How long the plan asks content to be held (the floor without a plan).
    pub target_delay: Option<Duration>,
    /// The moment of sending against the plan (positive: later than planned), in nanoseconds.
    pub error_ns: Option<i64>,
    /// Bytes held.
    pub buffer_bytes: usize,
    /// Counters.
    pub counters: PlayoutCounters,
}
