//! The clock offset of one member, fitted from the alignment exchanges (the NTP method).
//!
//! Every exchange gives one sample: the decider sends at `sent` and receives the answer at
//! `received` (its own cluster clock), the member stamps the moment it handled the request in
//! its clock (`peer`). The member's stamp lies somewhere between the two, so
//! `peer - (sent + received) / 2` is the offset of the member's clock, wrong by at most half
//! the round trip.
//!
//! [`ClockFit`] keeps the last [`WINDOW`] samples and takes the offset from the best of them:
//! the one with the smallest round trip, weighed by its age when a drift is known (an old
//! sample is worth less when the clocks run apart). On top of that it estimates the **drift**
//! (how much faster the member's clock runs, in parts per billion) from the best samples of
//! a longer history, and projects the offset to the moment asked for.
//!
//! The bound it reports is a guarantee under one assumption, that the member's stamp lies in
//! the round trip: half the round trip of the base sample, plus the age of that sample times
//! the uncertainty of the drift (or [`DRIFT_PRIOR_PPB`] while no drift is known). A sample
//! that contradicts the estimate by more than both bounds together is a **step** of the
//! member's clock (a restart of the machine, a test offset): the history is dropped and the
//! fit starts again from that sample.
//!
//! Times are microseconds of the cluster clock ([`super::super::clock::now_us`]).

use std::collections::VecDeque;

/// Samples the offset is taken from: the last 32 exchanges.
pub const WINDOW: usize = 32;
/// Exchanges per block of the drift history: the best sample of each block is kept.
const BLOCK: usize = 8;
/// Blocks kept for the drift (64 blocks of 8 exchanges: about eight and a half minutes at
/// one exchange a second).
const BLOCKS: usize = 64;
/// The drift of two clocks nobody measured yet can be this large (500 ppm, far beyond what
/// crystal oscillators drift); it bounds the error of a projection without a drift estimate.
pub const DRIFT_PRIOR_PPB: i64 = 500_000;
/// Shortest span between the two samples a drift is estimated from.
const MIN_DRIFT_SPAN_US: i64 = 4_000_000;
/// Slack added to the bounds (rounding of the arithmetic).
const SLACK_US: i64 = 2;

/// One exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    /// The middle of the round trip, decider clock.
    mid: i64,
    /// Member clock minus decider clock at `mid`.
    offset: i64,
    /// Half the round trip.
    half: i64,
}

/// What [`ClockFit::estimate`] says about the member's clock at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Estimate {
    /// The moment (decider clock) the offset is for.
    pub at_us: i64,
    /// Member clock minus decider clock at [`Self::at_us`], microseconds.
    pub offset_us: i64,
    /// The offset is right within this, microseconds.
    pub bound_us: i64,
    /// How much faster the member's clock runs, parts per billion (0 while not known).
    pub drift_ppb: i64,
    /// The drift is right within this, parts per billion ([`DRIFT_PRIOR_PPB`] while not
    /// known).
    pub drift_err_ppb: i64,
    /// The smallest round trip of the window, microseconds.
    pub best_rtt_us: i64,
}

impl Estimate {
    /// The identity: the decider's own streams.
    #[must_use]
    pub fn identity(at_us: i64) -> Self {
        Self {
            at_us,
            offset_us: 0,
            bound_us: 0,
            drift_ppb: 0,
            drift_err_ppb: 0,
            best_rtt_us: 0,
        }
    }

    /// The offset at `decider_us`, projected with the drift.
    #[must_use]
    pub fn offset_at(&self, decider_us: i64) -> i64 {
        self.offset_us
            .saturating_add(scale(decider_us.saturating_sub(self.at_us), self.drift_ppb))
    }

    /// A moment of the decider clock in the member's clock.
    #[must_use]
    pub fn to_peer(&self, decider_us: i64) -> i64 {
        decider_us.saturating_add(self.offset_at(decider_us))
    }

    /// A moment of the member's clock in the decider clock.
    #[must_use]
    pub fn from_peer(&self, peer_us: i64) -> i64 {
        let rough = peer_us.saturating_sub(self.offset_us);
        peer_us.saturating_sub(self.offset_at(rough))
    }

    /// A rate against the source in the decider clock (parts per billion) as the same rate in
    /// the member's clock: a stretch of decider time lasts `1 + drift` of member time.
    #[must_use]
    pub fn rate_to_peer(&self, rate_ppb: i64) -> i64 {
        let r = i128::from(rate_ppb);
        let d = i128::from(self.drift_ppb);
        i64::try_from(r + d + r * d / 1_000_000_000).unwrap_or(rate_ppb)
    }

    /// A rate in the member's clock as the same rate in the decider clock (the inverse of
    /// [`Self::rate_to_peer`]).
    #[must_use]
    pub fn rate_from_peer(&self, rate_ppb: i64) -> i64 {
        let r = i128::from(rate_ppb);
        let d = i128::from(self.drift_ppb);
        let num = (1_000_000_000 + r) * 1_000_000_000;
        let den = 1_000_000_000 + d;
        if den <= 0 {
            return rate_ppb;
        }
        i64::try_from(num / den - 1_000_000_000).unwrap_or(rate_ppb)
    }
}

/// See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct ClockFit {
    /// The last [`WINDOW`] samples, oldest first.
    window: VecDeque<Sample>,
    /// The best sample of every completed block, oldest first.
    blocks: VecDeque<Sample>,
    /// The best sample of the block being filled, and how many it saw.
    block: Option<Sample>,
    block_len: usize,
    /// Clock steps seen.
    steps: u64,
}

/// `a * ppb / 1e9` without overflow.
fn scale(a: i64, ppb: i64) -> i64 {
    i64::try_from(i128::from(a) * i128::from(ppb) / 1_000_000_000).unwrap_or(i64::MAX)
}

impl ClockFit {
    /// An empty fit.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether no exchange was recorded yet (or the last step dropped them all).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }

    /// Steps of the member's clock seen so far.
    #[must_use]
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// Records one exchange: sent at `sent_us` and answered at `received_us` (decider clock),
    /// handled at `peer_us` (member clock). A sample with a negative round trip is ignored.
    pub fn add(&mut self, sent_us: i64, peer_us: i64, received_us: i64) {
        if received_us < sent_us {
            return;
        }
        let rtt = received_us - sent_us;
        let mid = sent_us + rtt / 2;
        let sample = Sample {
            mid,
            offset: peer_us.saturating_sub(mid),
            half: (rtt + 1) / 2,
        };
        if let Some(e) = self.estimate(mid)
            && (sample.offset - e.offset_us).abs() > e.bound_us + sample.half + SLACK_US
        {
            // The two cannot both be right: the member's clock stepped.
            self.steps += 1;
            self.window.clear();
            self.blocks.clear();
            self.block = None;
            self.block_len = 0;
        }
        self.window.push_back(sample);
        while self.window.len() > WINDOW {
            self.window.pop_front();
        }
        if self.block.is_none_or(|b| sample.half < b.half) {
            self.block = Some(sample);
        }
        self.block_len += 1;
        if self.block_len >= BLOCK {
            if let Some(b) = self.block.take() {
                self.blocks.push_back(b);
                while self.blocks.len() > BLOCKS {
                    self.blocks.pop_front();
                }
            }
            self.block_len = 0;
        }
    }

    /// The drift (ppb) and its uncertainty (ppb), from the best sample of the older half of
    /// the history and the best of the newer half.
    fn drift(&self) -> Option<(i64, i64)> {
        let all: Vec<Sample> = self
            .blocks
            .iter()
            .chain(self.block.iter())
            .chain(self.window.iter())
            .copied()
            .collect();
        let first = all.iter().map(|s| s.mid).min()?;
        let last = all.iter().map(|s| s.mid).max()?;
        let middle = first + (last - first) / 2;
        let best = |older: bool| {
            all.iter()
                .filter(|s| (s.mid <= middle) == older)
                .min_by_key(|s| (s.half, s.mid))
                .copied()
        };
        let (a, b) = (best(true)?, best(false)?);
        let span = b.mid - a.mid;
        if span < MIN_DRIFT_SPAN_US {
            return None;
        }
        let drift = i128::from(b.offset - a.offset) * 1_000_000_000 / i128::from(span);
        let err = i128::from(a.half + b.half + SLACK_US) * 1_000_000_000 / i128::from(span);
        Some((
            i64::try_from(drift).ok()?,
            i64::try_from(err).ok()?.saturating_add(1),
        ))
    }

    /// The offset of the member's clock at `at_us` (decider clock), with its bound; `None`
    /// before the first exchange.
    #[must_use]
    pub fn estimate(&self, at_us: i64) -> Option<Estimate> {
        let (drift, err) = self.drift().unwrap_or((0, DRIFT_PRIOR_PPB));
        let bound_of = |s: &Sample| s.half + scale((at_us - s.mid).abs(), err) + SLACK_US;
        let base = self.window.iter().min_by_key(|s| (bound_of(s), -s.mid))?;
        Some(Estimate {
            at_us,
            offset_us: base.offset + scale(at_us - base.mid, drift),
            bound_us: bound_of(base),
            drift_ppb: drift,
            drift_err_ppb: err,
            best_rtt_us: self.window.iter().map(|s| s.half * 2).min().unwrap_or(0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A member clock: `offset_us + drift_ppb * t` ahead of the decider's, stepping by
    /// `step_us` at `step_at`.
    struct Peer {
        offset_us: i64,
        drift_ppb: i64,
        step: Option<(i64, i64)>,
    }

    impl Peer {
        fn offset(&self, t: i64) -> i64 {
            let stepped = self.step.filter(|(at, _)| t >= *at).map_or(0, |(_, s)| s);
            self.offset_us + scale(t, self.drift_ppb) + stepped
        }
    }

    /// Deterministic pseudo-random numbers.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: i64) -> i64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            i64::try_from((self.0 >> 33) % u64::try_from(n.max(1)).unwrap()).unwrap()
        }
    }

    /// Runs `n` exchanges a second apart with one-way delays drawn by `delays`; after each,
    /// checks the estimate at the exchange and half a second later against the truth.
    fn run(
        fit: &mut ClockFit,
        peer: &Peer,
        start: i64,
        n: usize,
        mut delays: impl FnMut(usize) -> (i64, i64),
    ) -> i64 {
        let mut worst = 0;
        for i in 0..n {
            let sent = start + i64::try_from(i).unwrap() * 1_000_000;
            let (there, back) = delays(i);
            let at = sent + there;
            let received = at + back;
            fit.add(sent, at + peer.offset(at), received);
            for probe in [received, received + 500_000] {
                let e = fit.estimate(probe).unwrap();
                let err = (e.offset_us - peer.offset(probe)).abs();
                assert!(
                    err <= e.bound_us,
                    "exchange {i}: error {err} us beyond the bound {} us ({e:?})",
                    e.bound_us
                );
                worst = worst.max(err);
            }
        }
        worst
    }

    #[test]
    fn an_asymmetric_path_stays_within_half_the_round_trip() {
        let peer = Peer {
            offset_us: 123_456_789,
            drift_ppb: 0,
            step: None,
        };
        let mut fit = ClockFit::new();
        // 5 ms there, 1 ms back: the estimate is 2 ms off, the bound says 3 ms.
        let worst = run(&mut fit, &peer, 10_000_000, 40, |_| (5_000, 1_000));
        assert!(worst <= 2_100, "{worst}");
        // At the last exchange the bound is half its round trip.
        let e = fit.estimate(49_003_000).unwrap();
        assert!(e.bound_us >= 3_000 && e.bound_us < 3_100, "{e:?}");
        assert_eq!(e.best_rtt_us, 6_000);
    }

    #[test]
    fn the_smallest_round_trip_wins() {
        let peer = Peer {
            offset_us: -77_000,
            drift_ppb: 0,
            step: None,
        };
        let mut fit = ClockFit::new();
        let mut rng = Rng(7);
        // Mostly slow, asymmetric exchanges, one fast one now and then.
        run(&mut fit, &peer, 0, 64, |i| {
            if i % 9 == 4 {
                (150, 150)
            } else {
                (2_000 + rng.below(30_000), 500 + rng.below(3_000))
            }
        });
        let e = fit.estimate(64_000_000).unwrap();
        assert!(
            (e.offset_us - peer.offset(64_000_000)).abs() <= 400,
            "{e:?}"
        );
        assert!(e.bound_us < 2_000, "{e:?}");
    }

    #[test]
    fn a_drift_of_100_ppm_is_followed_within_the_bound() {
        let peer = Peer {
            offset_us: 5_000_000,
            drift_ppb: 100_000,
            step: None,
        };
        let mut fit = ClockFit::new();
        let mut rng = Rng(42);
        // An hour of exchanges over a LAN with jitter.
        let worst = run(&mut fit, &peer, 1_000_000, 3600, |_| {
            (100 + rng.below(900), 100 + rng.below(900))
        });
        let e = fit.estimate(3_601_000_000).unwrap();
        assert!(
            (e.drift_ppb - 100_000).abs() < 5_000,
            "drift estimate {e:?}"
        );
        assert!(e.bound_us < 2_000, "{e:?}");
        assert!(worst < 1_500, "{worst}");
    }

    #[test]
    fn a_step_of_the_member_clock_starts_the_fit_again() {
        let peer = Peer {
            offset_us: 1_000,
            drift_ppb: -40_000,
            step: Some((60_000_000, 250_000)),
        };
        let mut fit = ClockFit::new();
        let mut rng = Rng(3);
        // Every estimate before and after the step is within its bound (checked in `run`).
        run(&mut fit, &peer, 0, 180, |_| {
            (200 + rng.below(600), 200 + rng.below(600))
        });
        assert_eq!(fit.steps(), 1);
        let e = fit.estimate(180_000_000).unwrap();
        assert!(
            (e.offset_us - peer.offset(180_000_000)).abs() < 1_000,
            "{e:?}"
        );
    }

    #[test]
    fn rates_convert_both_ways() {
        let e = Estimate {
            at_us: 0,
            offset_us: 0,
            bound_us: 0,
            drift_ppb: 100_000,
            drift_err_ppb: 0,
            best_rtt_us: 0,
        };
        for r in [-300_000, 0, 7, 250_000] {
            let there = e.rate_to_peer(r);
            assert!((e.rate_from_peer(there) - r).abs() <= 1, "{r} -> {there}");
        }
        assert_eq!(e.rate_to_peer(0), 100_000);
        // Moments project with the drift and convert back.
        assert_eq!(e.to_peer(10_000_000), 10_001_000);
        assert_eq!(e.from_peer(10_001_000), 10_000_000);
    }
}
