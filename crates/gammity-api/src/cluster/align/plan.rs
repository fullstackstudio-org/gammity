//! The data of the decider, in the decider's clock: what a member reports for one channel
//! ([`MemberFacts`]) and what it is told ([`Plan`]).
//!
//! Moments are microseconds of the decider's cluster clock; the exchange converts them from
//! and to each member's clock with the fitted offset. PTS values are 33-bit source PTS
//! (90 kHz), or for a channel sampled on its PCR grid the 33-bit source PCR base (PCR / 300,
//! also 90 kHz): one channel's plan is in the space of the samples it was made from.

pub use gammity_core::align::SampleKind;
use gammity_core::align::schedule::{pts_add, pts_diff};
use gammity_core::align::{AlignReason, AlignState};

/// Microseconds per second.
pub const US_PER_S: i64 = 1_000_000;

/// 90 kHz ticks to microseconds.
#[must_use]
pub fn ticks_us(ticks: i64) -> i64 {
    i64::try_from(i128::from(ticks) * 1_000_000 / 90_000).unwrap_or(i64::MAX)
}

/// Microseconds to 90 kHz ticks.
#[must_use]
pub fn us_ticks(us: i64) -> i64 {
    i64::try_from(i128::from(us) * 90_000 / 1_000_000).unwrap_or(i64::MAX)
}

/// `us` stretched by a rate (parts per billion).
#[must_use]
pub fn stretch_us(us: i64, rate_ppb: i64) -> i64 {
    i64::try_from(i128::from(us) * (1_000_000_000 + i128::from(rate_ppb)) / 1_000_000_000)
        .unwrap_or(us)
}

/// The inverse of [`stretch_us`].
#[must_use]
pub fn unstretch_us(us: i64, rate_ppb: i64) -> i64 {
    let den = 1_000_000_000 + i128::from(rate_ppb);
    if den <= 0 {
        return us;
    }
    i64::try_from(i128::from(us) * 1_000_000_000 / den).unwrap_or(us)
}

/// "The picture with PTS `pts` is sent at `at_us`", in the decider's clock; every other
/// picture at its PTS distance, stretched by `rate_ppb` (how much faster the clock runs than
/// the source).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    /// Source PTS (33-bit, 90 kHz).
    pub pts: u64,
    /// Its moment, microseconds of the clock this anchor is in.
    pub at_us: i64,
    /// Rate correction, parts per billion.
    pub rate_ppb: i64,
}

impl Anchor {
    /// The moment of the picture with PTS `pts`.
    #[must_use]
    pub fn time_of(&self, pts: u64) -> i64 {
        self.at_us
            .saturating_add(stretch_us(ticks_us(pts_diff(pts, self.pts)), self.rate_ppb))
    }

    /// The PTS whose moment is `at_us` (rounded down to a tick).
    #[must_use]
    pub fn pts_at(&self, at_us: i64) -> u64 {
        let ticks = us_ticks(unstretch_us(
            at_us.saturating_sub(self.at_us),
            self.rate_ppb,
        ));
        pts_add(self.pts, ticks)
    }

    /// The same mapping, anchored on picture `pts`.
    #[must_use]
    pub fn moved_to(&self, pts: u64) -> Self {
        Self {
            pts,
            at_us: self.time_of(pts),
            rate_ppb: self.rate_ppb,
        }
    }

    /// The same mapping shifted by `us` (positive: later).
    #[must_use]
    pub fn shifted(&self, us: i64) -> Self {
        Self {
            at_us: self.at_us.saturating_add(us),
            ..*self
        }
    }
}

/// One keyframe (or packet of the PCR grid) as a member received it (on its live edge).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// What it was taken at; samples of different kinds never match.
    pub kind: SampleKind,
    /// Source PTS of the keyframe, or source PCR base of the grid packet.
    pub pts: u64,
    /// Digest of its first elementary stream bytes (of the grid packet).
    pub digest: u64,
    /// Its arrival, decider clock.
    pub arrival_us: i64,
}

/// The policy of a channel as a member configured it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// `retarget: auto`.
    pub auto: bool,
    /// `raise_after_s`.
    pub raise_after_s: u32,
    /// `tolerance_ms`.
    pub tolerance_ms: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            auto: true,
            raise_after_s: 60,
            tolerance_ms: 100,
        }
    }
}

/// The plan a member applies (its facts report it back; a new decider adopts it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// Its generation.
    pub generation: u64,
    /// The anchor in force.
    pub anchor: Anchor,
    /// A next anchor and the PTS from which it holds.
    pub next: Option<(u64, Anchor)>,
    /// The shift it applies (stage 3a): the anchors are in the PTS of the member plus this.
    pub pts_shift: i64,
}

/// Counters of a member's buffer (for the tables).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counters {
    /// Steps that made the output wait.
    pub steps_wait: u64,
    /// Steps that skipped content.
    pub steps_drop: u64,
    /// Gaps of missing content.
    pub gaps: u64,
}

/// What one member reports for one channel, in the decider's clock.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemberFacts {
    /// The member (node id).
    pub node: String,
    /// The align key.
    pub key: String,
    /// The member's stream id.
    pub stream: String,
    /// The state its buffer reports.
    pub state: AlignState,
    /// Why it is not aligned.
    pub reason: Option<AlignReason>,
    /// The seconds behind or beyond, in milliseconds.
    pub reason_ms: Option<u64>,
    /// The input on air.
    pub input: Option<String>,
    /// For a `gammity` input on air: the nodes and groups it pulls from.
    pub fed_from: Vec<String>,
    /// The last keyframes, oldest first.
    pub samples: Vec<Sample>,
    /// The live edge: content with this PTS arrives at this moment.
    pub edge: Option<(u64, i64)>,
    /// Smallest buffer, microseconds.
    pub floor_us: i64,
    /// Largest buffer, microseconds.
    pub max_us: i64,
    /// Buffer now, microseconds.
    pub delay_us: Option<i64>,
    /// Buffer the plan asks, microseconds.
    pub target_delay_us: Option<i64>,
    /// Moment of sending against the plan (positive: later), microseconds.
    pub error_us: Option<i64>,
    /// Bytes held.
    pub buffer_bytes: u64,
    /// The plan it applies.
    pub applied: Option<Applied>,
    /// Its policy.
    pub policy: Policy,
    /// Counters.
    pub counters: Counters,
    /// The bound of the clock offset these moments were converted with, microseconds.
    pub clock_bound_us: i64,
    /// The bound of the drift these rates were converted with, parts per billion.
    pub clock_drift_err_ppb: i64,
    /// Whether the member applies a `pts_shift` (stage 3a); an older one is given none.
    pub applies_pts_shift: bool,
}

impl MemberFacts {
    /// Whether the input on air pulls the channel from another server.
    #[must_use]
    pub fn fed(&self) -> bool {
        !self.fed_from.is_empty() || self.state == AlignState::FedByMember
    }
}

/// One member in the table a plan carries (for the dashboard of every server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    /// The member.
    pub node: String,
    /// Its state as the decider sees it.
    pub state: AlignState,
    /// Why it is not aligned.
    pub reason: Option<AlignReason>,
    /// How much later than the earliest member it receives the content, microseconds.
    pub lag_us: Option<i64>,
    /// The buffer it holds or would hold for the target, microseconds.
    pub delay_us: Option<i64>,
    /// Its error against the plan, microseconds.
    pub error_us: Option<i64>,
    /// Its smallest buffer, microseconds (kept so a new decider knows what an absent member
    /// can follow).
    pub floor_us: Option<i64>,
    /// Its largest buffer, microseconds.
    pub max_us: Option<i64>,
    /// Whether it answered the last exchange.
    pub present: bool,
    /// The bound of the error of its clock against the decider's, microseconds (the decider
    /// itself: 0); `None` while unknown (restored absent members).
    pub clock_bound_us: Option<i64>,
}

/// What one member is told for one channel, in the decider's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The align key.
    pub key: String,
    /// Changes when the plan changes (not when it is re-anchored or refined).
    pub generation: u64,
    /// The anchor in force; `None`: no plan (play with the floor).
    pub anchor: Option<Anchor>,
    /// A next anchor and the PTS from which it holds (a coordinated change of the target).
    pub next: Option<(u64, Anchor)>,
    /// Added to the member's source PTS (stage 3a: the same encode with other timestamps);
    /// zero for a member on the timestamps of the plan.
    pub pts_shift: i64,
    /// The member's state as the decider sees it.
    pub state: AlignState,
    /// Why it is not aligned.
    pub reason: Option<AlignReason>,
    /// The time it lacks or is beyond, milliseconds.
    pub reason_ms: Option<u64>,
    /// The group target: how long after the earliest member the group sends, microseconds.
    pub target_us: Option<i64>,
    /// The other members (and this one).
    pub members: Vec<MemberRow>,
}

/// [`AlignState`] from its API name.
#[must_use]
pub fn parse_state(name: &str) -> Option<AlignState> {
    Some(match name {
        "aligned" => AlignState::Aligned,
        "converging" => AlignState::Converging,
        "behind" => AlignState::Behind,
        "ahead" => AlignState::Ahead,
        "alone" => AlignState::Alone,
        "no_plan" => AlignState::NoPlan,
        "different_source" => AlignState::DifferentSource,
        "unsupported" => AlignState::Unsupported,
        "fed_by_member" => AlignState::FedByMember,
        "off" => AlignState::Off,
        "no_memory" => AlignState::NoMemory,
        _ => return None,
    })
}

/// [`AlignReason`] from its API name.
#[must_use]
pub fn parse_reason(name: &str) -> Option<AlignReason> {
    Some(match name {
        "too_far_behind" => AlignReason::TooFarBehind,
        "max_reached" => AlignReason::MaxReached,
        "byte_cap" => AlignReason::ByteCap,
        "no_video" => AlignReason::NoVideo,
        "no_pcr" => AlignReason::NoPcr,
        "timeline_jump" => AlignReason::TimelineJump,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_core::align::schedule::PTS_WRAP;

    #[test]
    fn an_anchor_maps_both_ways_across_the_wrap() {
        let a = Anchor {
            pts: PTS_WRAP - 90_000,
            at_us: 50 * US_PER_S,
            rate_ppb: 100_000,
        };
        let later = pts_add(a.pts, 90_000 * 100);
        assert_eq!(a.time_of(later), 50 * US_PER_S + 100_010_000);
        assert_eq!(a.pts_at(a.time_of(later)), later);
        let moved = a.moved_to(later);
        assert_eq!(moved.time_of(a.pts), a.at_us);
    }

    #[test]
    fn state_names_round_trip() {
        for s in [
            AlignState::Aligned,
            AlignState::Converging,
            AlignState::Behind,
            AlignState::Ahead,
            AlignState::Alone,
            AlignState::NoPlan,
            AlignState::DifferentSource,
            AlignState::Unsupported,
            AlignState::FedByMember,
            AlignState::Off,
            AlignState::NoMemory,
        ] {
            assert_eq!(parse_state(s.as_str()), Some(s));
        }
        for r in [
            AlignReason::TooFarBehind,
            AlignReason::MaxReached,
            AlignReason::ByteCap,
            AlignReason::NoVideo,
            AlignReason::NoPcr,
            AlignReason::TimelineJump,
        ] {
            assert_eq!(parse_reason(r.as_str()), Some(r));
        }
    }
}
