//! The plan a member plays to: which picture goes out at which moment.
//!
//! An [`Anchor`] ties a source PTS to a moment of the local clock: the picture with PTS
//! `pts` is sent at `at`, every other picture at `at` plus its PTS distance, stretched by
//! `rate_ppb` (the source clock against the local clock). A [`Schedule`] is the anchor in force
//! and an optional next one that holds from a given PTS on: that is how the decider moves the
//! group target at the same picture on every member.
//!
//! PTS values are 33-bit and wrap; every distance is taken the short way around the wrap, so a
//! schedule is valid for about 13 hours around its anchor (anchors are re-issued long before).

use std::time::Duration;

use tokio::time::Instant;

/// Size of the 33-bit PTS space (90 kHz ticks).
pub const PTS_WRAP: u64 = 1 << 33;
/// Mask of a 33-bit PTS.
pub const PTS_MASK: u64 = PTS_WRAP - 1;
/// Nanoseconds per second.
pub(crate) const NS_PER_S: i128 = 1_000_000_000;

/// `a - b` for 33-bit PTS values, the short way around the wrap (90 kHz ticks).
#[must_use]
pub fn pts_diff(a: u64, b: u64) -> i64 {
    let d = a.wrapping_sub(b) & PTS_MASK;
    if d >= PTS_WRAP / 2 {
        d as i64 - PTS_WRAP as i64
    } else {
        d as i64
    }
}

/// `pts + delta` (90 kHz ticks) as a 33-bit PTS.
#[must_use]
pub fn pts_add(pts: u64, delta: i64) -> u64 {
    pts.wrapping_add(delta as u64) & PTS_MASK
}

/// 90 kHz ticks to nanoseconds.
#[must_use]
pub(crate) fn pts_ns(ticks: i64) -> i128 {
    i128::from(ticks) * NS_PER_S / 90_000
}

/// A duration stretched by a rate correction (parts per billion).
#[must_use]
pub(crate) fn stretch(ns: i128, rate_ppb: i64) -> i128 {
    ns * (NS_PER_S + i128::from(rate_ppb)) / NS_PER_S
}

/// "The picture with source PTS `pts` is sent at `at`."
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    /// Source PTS (33-bit, 90 kHz) of the reference picture.
    pub pts: u64,
    /// The moment it is sent, in the local clock.
    pub at: Instant,
    /// How much faster (positive) the local clock runs than the source clock, in parts per
    /// billion: a PTS distance `d` lasts `d * (1 + rate_ppb / 1e9)` of local time.
    pub rate_ppb: i64,
}

impl Anchor {
    /// When the picture with source PTS `pts` is sent, as a signed distance from `at`
    /// (nanoseconds).
    #[must_use]
    pub fn offset_ns(&self, pts: u64) -> i128 {
        stretch(pts_ns(pts_diff(pts, self.pts)), self.rate_ppb)
    }

    /// When the picture with source PTS `pts` is sent.
    #[must_use]
    pub fn time_of(&self, pts: u64) -> Instant {
        let ns = self.offset_ns(pts);
        let d = Duration::from_nanos(u64::try_from(ns.unsigned_abs()).unwrap_or(u64::MAX));
        if ns >= 0 {
            self.at + d
        } else {
            self.at.checked_sub(d).unwrap_or(self.at)
        }
    }
}

/// The plan of one aligned stream on one member; see the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    /// Changes whenever anything in the plan changes; facts report the generation applied.
    pub generation: u64,
    /// The anchor in force.
    pub anchor: Anchor,
    /// Added to the source PTS of this member before the anchor is applied (stage 3a: the same
    /// encode with other timestamps). Zero in stage 1.
    pub pts_shift: i64,
    /// A next anchor and the source PTS (after `pts_shift`) from which it holds: a coordinated
    /// change of the group target, carried out by every member at the same picture.
    pub next: Option<(u64, Anchor)>,
}

impl Schedule {
    /// A schedule with one anchor.
    #[must_use]
    pub fn new(generation: u64, anchor: Anchor) -> Self {
        Self {
            generation,
            anchor,
            pts_shift: 0,
            next: None,
        }
    }

    /// The anchor that holds for the picture with (shifted) PTS `pts`.
    #[must_use]
    pub fn anchor_for(&self, pts: u64) -> &Anchor {
        match &self.next {
            Some((from, next)) if pts_diff(pts, *from) >= 0 => next,
            _ => &self.anchor,
        }
    }

    /// The (shifted) PTS of a source PTS of this member.
    #[must_use]
    pub fn shifted(&self, source_pts: u64) -> u64 {
        pts_add(source_pts, self.pts_shift)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pts_distances_take_the_short_way_around_the_wrap() {
        assert_eq!(pts_diff(10, PTS_WRAP - 10), 20);
        assert_eq!(pts_diff(PTS_WRAP - 10, 10), -20);
        assert_eq!(pts_add(PTS_WRAP - 10, 20), 10);
        assert_eq!(pts_add(10, -20), PTS_WRAP - 10);
    }

    #[test]
    fn an_anchor_maps_pts_to_moments_across_the_wrap() {
        let t0 = Instant::now();
        let a = Anchor {
            pts: PTS_WRAP - 45_000,
            at: t0 + Duration::from_secs(5),
            rate_ppb: 0,
        };
        // Half a second before the wrap, half a second after it.
        assert_eq!(a.time_of(45_000), t0 + Duration::from_secs(6));
        assert_eq!(
            a.time_of(PTS_WRAP - 90_000),
            t0 + Duration::from_millis(4500)
        );
    }

    #[test]
    fn the_rate_stretches_distances() {
        let t0 = Instant::now();
        let a = Anchor {
            pts: 0,
            at: t0,
            rate_ppb: 100_000, // 100 ppm
        };
        // 1000 s of PTS last 1000.1 s locally.
        assert_eq!(
            a.time_of(90_000 * 1000),
            t0 + Duration::from_millis(1_000_100)
        );
    }

    #[test]
    fn the_next_anchor_holds_from_its_pts() {
        let t0 = Instant::now();
        let first = Anchor {
            pts: 0,
            at: t0,
            rate_ppb: 0,
        };
        let later = Anchor {
            pts: 0,
            at: t0 + Duration::from_secs(3),
            rate_ppb: 0,
        };
        let mut s = Schedule::new(1, first);
        s.next = Some((90_000 * 10, later));
        assert_eq!(s.anchor_for(90_000 * 9), &first);
        assert_eq!(s.anchor_for(90_000 * 10), &later);
    }
}
