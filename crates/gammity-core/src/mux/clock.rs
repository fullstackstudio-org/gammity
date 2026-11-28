//! Time base of the multiplexer and the per-program clock model (MUX-AD-4).
//!
//! All multiplexer time is in [`Ticks`]: 27 MHz ticks of the local monotonic clock since an
//! arbitrary epoch chosen by the caller (the mux task maps `Instant`s onto it; tests use a
//! fake clock). Nothing here reads a clock.
//!
//! # The clock model
//!
//! [`ClockModel`] maps the encoder clock of one program onto the local clock with an affine
//! model `pcr_s(t) = P + (t - T) * (1 + eps)`. Packets are scheduled at
//! `due = pcr_s^-1(pcr) + delay`, so network jitter of the source never reaches the output.
//!
//! - **Anchoring.** The first PCR anchors the model at its arrival (`P = pcr`, `T = recv`).
//!   A `discontinuity_indicator`, a PCR that goes backwards, or a PCR whose model time is more
//!   than `max_error` away from its arrival (a jump of the source clock, a stall of a paused
//!   source, drift outside the bounds) re-anchors the model the same way.
//! - **Frequency.** `eps` starts at 0. Over the current anchor epoch the model fits a line
//!   through (arrival, PCR); once the epoch spans [`TRUST_SPAN`] that slope is a usable
//!   estimate of the source drift. `eps` is steered to `drift + c(phase)`, where `phase` is a
//!   low-pass filtered `model time - arrival` (so the mean residency in the queue returns to
//!   `delay`) and `c` follows the braking curve of the slew limit (see `phase_correction`;
//!   loop bandwidth far below 0.01 Hz).
//! - **Bounds.** `|eps| <= 30 ppm`, and `eps` changes by at most 2.5e-9 per second, which is
//!   67.5 mHz/s on 27 MHz: inside the 75 mHz/s that ISO/IEC 13818-1 allows for the rate of
//!   change of the system clock frequency. A re-anchor starts the new epoch with the best
//!   drift estimate of the old one (when it was trustworthy), since the output carries a
//!   discontinuity there anyway.
//!
//! Arithmetic is exact: the reference PCR is kept in pico-ticks (`i128`), `eps` in units of
//! 1e-12, so re-basing the model on every `eps` step never accumulates rounding.

use std::time::Duration;

use gammity_ts::Pcr;
use gammity_ts::pcr::PCR_HZ;

/// 27 MHz ticks of the local monotonic clock.
pub type Ticks = u64;

/// Ticks per second.
pub const TICKS_PER_SECOND: Ticks = PCR_HZ;

/// `eps` and drift are kept in units of 1e-12.
const PICO: i128 = 1_000_000_000_000;

/// Largest `|eps|`: 30 ppm, in units of 1e-12.
pub const MAX_EPS_PICO: i64 = 30_000_000;

/// Largest change of `eps` per second (2.5e-9, i.e. 67.5 mHz/s at 27 MHz), in units of 1e-12.
pub const MAX_SLEW_PICO_PER_SECOND: f64 = 2_500.0;

/// An epoch must span this long before its drift estimate steers `eps`.
pub const TRUST_SPAN: Ticks = 60 * TICKS_PER_SECOND;

/// Below this phase error (seconds) the correction is linear.
const PHASE_LINEAR: f64 = 0.002;

/// Share of the braking curve that is used (below 1, so the loop does not overshoot).
const BRAKING_SHARE: f64 = 0.7;

/// The frequency correction (units of 1e-12) for a phase error of `e` seconds.
///
/// With a slew limit `s`, a phase error `e` can be brought back to zero without overshoot
/// when the frequency offset is at most `sqrt(2 s |e|)`: the braking curve of a
/// rate-limited double integrator. A share of it is used, linear near zero so filter noise
/// does not dither `eps` (gain there about 1.1e-3/s, a loop bandwidth of 0.0002 Hz).
fn phase_correction(e: f64) -> f64 {
    let s = MAX_SLEW_PICO_PER_SECOND / PICO as f64;
    let curve = |x: f64| (2.0 * s * x).sqrt();
    let c = if e.abs() < PHASE_LINEAR {
        curve(PHASE_LINEAR) * e / PHASE_LINEAR
    } else {
        curve(e.abs()).copysign(e)
    };
    BRAKING_SHARE * c * PICO as f64
}

/// Time constant of the phase filter, in seconds.
const PHASE_TAU_SECONDS: f64 = 10.0;

/// Converts a duration to ticks (saturating).
#[must_use]
pub fn ticks_from_duration(d: Duration) -> Ticks {
    u64::try_from(d.as_nanos() * 27 / 1000).unwrap_or(u64::MAX)
}

/// Converts ticks to a duration (rounded down to the nanosecond).
#[must_use]
pub fn duration_from_ticks(t: Ticks) -> Duration {
    Duration::from_nanos(u64::try_from(u128::from(t) * 1000 / 27).unwrap_or(u64::MAX))
}

/// What a PCR did to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// The model was anchored for the first time.
    First,
    /// The model was re-anchored (`clock_resync`).
    Resync,
    /// The PCR fitted the model.
    Kept,
}

/// Result of [`ClockModel::on_pcr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcrUpdate {
    /// The PCR on the unwrapped encoder time line (27 MHz ticks).
    pub pcr: i64,
    /// What happened to the model.
    pub anchor: Anchor,
}

/// Incremental least-squares fit (Welford), numerically stable over long epochs.
#[derive(Debug, Clone, Copy, Default)]
struct Fit {
    n: f64,
    mean_x: f64,
    mean_y: f64,
    cxx: f64,
    cxy: f64,
    last_x: f64,
}

impl Fit {
    fn add(&mut self, x: f64, y: f64) {
        self.n += 1.0;
        let dx = x - self.mean_x;
        self.mean_x += dx / self.n;
        self.mean_y += (y - self.mean_y) / self.n;
        self.cxx += dx * (x - self.mean_x);
        self.cxy += dx * (y - self.mean_y);
        self.last_x = x;
    }

    fn slope(&self) -> Option<f64> {
        (self.n >= 2.0 && self.cxx > 0.0).then(|| self.cxy / self.cxx)
    }
}

/// The affine clock model of one program. See the module docs.
#[derive(Debug, Clone)]
pub struct ClockModel {
    anchored: bool,
    /// `P` in pico-ticks.
    p_ref: i128,
    /// `T` in local ticks.
    t_ref: i64,
    /// `eps` in units of 1e-12.
    eps: i64,
    /// The next PCR re-anchors (a discontinuity without a PCR was seen).
    discontinuity: bool,
    last_raw: Option<Pcr>,
    last_pcr: i64,
    last_recv: i64,
    /// Start of the epoch: local ticks and unwrapped PCR.
    epoch_t: i64,
    epoch_p: i64,
    /// Arrival (s since epoch) against PCR (s since epoch).
    fit: Fit,
    /// Filtered `model time - arrival`, in ticks.
    phase: f64,
}

impl Default for ClockModel {
    fn default() -> Self {
        Self::new()
    }
}

fn to_i64(t: Ticks) -> i64 {
    i64::try_from(t).unwrap_or(i64::MAX)
}

fn clamp_i128(v: i128) -> i64 {
    i64::try_from(v.clamp(i128::from(i64::MIN), i128::from(i64::MAX))).unwrap_or_default()
}

impl ClockModel {
    /// A model that is not anchored yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            anchored: false,
            p_ref: 0,
            t_ref: 0,
            eps: 0,
            discontinuity: false,
            last_raw: None,
            last_pcr: 0,
            last_recv: 0,
            epoch_t: 0,
            epoch_p: 0,
            fit: Fit::default(),
            phase: 0.0,
        }
    }

    /// Whether a PCR anchored the model.
    #[must_use]
    pub fn is_anchored(&self) -> bool {
        self.anchored
    }

    /// The frequency offset `eps` in parts per billion.
    #[must_use]
    pub fn eps_ppb(&self) -> i64 {
        self.eps / 1000
    }

    /// The filtered phase error (`model time - arrival`) in ticks.
    #[must_use]
    pub fn phase_ticks(&self) -> i64 {
        // A filtered value of tick-sized samples; far inside i64.
        self.phase as i64
    }

    /// Makes the next PCR re-anchor the model (a `discontinuity_indicator` without a PCR).
    pub fn mark_discontinuity(&mut self) {
        self.discontinuity = true;
    }

    /// Forgets everything; the next PCR anchors afresh.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// `pcr_s(t)`: the encoder time (unwrapped 27 MHz ticks) at local time `t`.
    #[must_use]
    pub fn pcr_at(&self, t: i64) -> i64 {
        let p = self.p_ref + i128::from(t - self.t_ref) * (PICO + i128::from(self.eps));
        clamp_i128(p.div_euclid(PICO))
    }

    /// `pcr_s^-1(pcr)`: the local time of encoder time `pcr`.
    #[must_use]
    pub fn local_of(&self, pcr: i64) -> i64 {
        let num = i128::from(pcr) * PICO - self.p_ref;
        let t = i128::from(self.t_ref) + num.div_euclid(PICO + i128::from(self.eps));
        clamp_i128(t)
    }

    /// `ticks * (1 + eps)`: a local duration in encoder ticks.
    #[must_use]
    pub fn scale(&self, ticks: i64) -> i64 {
        clamp_i128((i128::from(ticks) * (PICO + i128::from(self.eps))).div_euclid(PICO))
    }

    /// Feeds a PCR of the program that arrived at `recv`. `max_error` is the largest
    /// `|model time - arrival|` that is still tracked instead of re-anchored.
    pub fn on_pcr(
        &mut self,
        raw: Pcr,
        discontinuity: bool,
        recv: Ticks,
        max_error: Ticks,
    ) -> PcrUpdate {
        let recv = to_i64(recv);
        let pcr = match self.last_raw {
            Some(last) => self.last_pcr.saturating_add(raw.signed_ticks_since(last)),
            None => to_i64(raw.to_27mhz()),
        };
        let backwards = self.last_raw.is_some() && pcr < self.last_pcr;
        let repeated = self.last_raw.is_some() && pcr == self.last_pcr;
        self.last_raw = Some(raw);
        self.last_pcr = pcr;
        if !self.anchored {
            self.anchor(pcr, recv);
            return PcrUpdate {
                pcr,
                anchor: Anchor::First,
            };
        }
        if discontinuity || self.discontinuity || backwards {
            self.anchor(pcr, recv);
            return PcrUpdate {
                pcr,
                anchor: Anchor::Resync,
            };
        }
        if repeated {
            return PcrUpdate {
                pcr,
                anchor: Anchor::Kept,
            };
        }
        let error = self.local_of(pcr) - recv;
        if error.unsigned_abs() > max_error {
            self.anchor(pcr, recv);
            return PcrUpdate {
                pcr,
                anchor: Anchor::Resync,
            };
        }
        self.track(pcr, recv, error);
        PcrUpdate {
            pcr,
            anchor: Anchor::Kept,
        }
    }

    /// The drift estimate of the current epoch (units of 1e-12), once it is trustworthy.
    fn trusted_drift(&self) -> Option<f64> {
        let span = self.fit.last_x * TICKS_PER_SECOND as f64;
        if span < TRUST_SPAN as f64 {
            return None;
        }
        self.fit.slope().map(|s| (s - 1.0) * PICO as f64)
    }

    fn anchor(&mut self, pcr: i64, recv: i64) {
        if let Some(drift) = self.trusted_drift() {
            let max = MAX_EPS_PICO as f64;
            self.eps = drift.clamp(-max, max) as i64;
        }
        self.anchored = true;
        self.discontinuity = false;
        self.p_ref = i128::from(pcr) * PICO;
        self.t_ref = recv;
        self.last_recv = recv;
        self.epoch_t = recv;
        self.epoch_p = pcr;
        self.fit = Fit::default();
        self.phase = 0.0;
    }

    fn track(&mut self, pcr: i64, recv: i64, error: i64) {
        let hz = TICKS_PER_SECOND as f64;
        let dt = (recv - self.last_recv).max(0) as f64 / hz;
        self.last_recv = recv;
        self.fit.add(
            (recv - self.epoch_t) as f64 / hz,
            (pcr - self.epoch_p) as f64 / hz,
        );
        let alpha = (dt / PHASE_TAU_SECONDS).min(1.0);
        self.phase += alpha * (error as f64 - self.phase);
        let Some(drift) = self.trusted_drift() else {
            return;
        };
        let max = MAX_EPS_PICO as f64;
        let target = (drift + phase_correction(self.phase / hz)).clamp(-max, max);
        let room = MAX_SLEW_PICO_PER_SECOND * dt;
        let step = (target - self.eps as f64).clamp(-room, room) as i64;
        if step != 0 {
            // Re-base on the current point so the mapping stays continuous.
            self.p_ref += i128::from(recv - self.t_ref) * (PICO + i128::from(self.eps));
            self.t_ref = recv;
            self.eps = (self.eps + step).clamp(-MAX_EPS_PICO, MAX_EPS_PICO);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = TICKS_PER_SECOND;

    #[test]
    fn duration_conversions() {
        assert_eq!(ticks_from_duration(Duration::from_millis(250)), S / 4);
        assert_eq!(duration_from_ticks(27), Duration::from_micros(1));
    }

    #[test]
    fn mapping_is_exact_and_invertible() {
        let mut m = ClockModel::new();
        let up = m.on_pcr(Pcr::from_27mhz(1_000_000), false, 5 * S, S);
        assert_eq!(up.anchor, Anchor::First);
        assert_eq!(m.local_of(1_000_000), to_i64(5 * S));
        assert_eq!(m.pcr_at(to_i64(6 * S)), 1_000_000 + to_i64(S));
        m.eps = 20_000_000; // 20 ppm
        let t = m.local_of(1_000_000 + 27_000_000);
        // 1 s of encoder time is a little less than 1 s of local time.
        assert!(to_i64(6 * S) - t > 500 && to_i64(6 * S) - t < 560);
        assert!((m.pcr_at(t) - (1_000_000 + 27_000_000)).abs() <= 1);
    }

    #[test]
    fn jump_and_discontinuity_reanchor() {
        let mut m = ClockModel::new();
        let max = S / 8;
        m.on_pcr(Pcr::from_27mhz(0), false, 0, max);
        let up = m.on_pcr(Pcr::from_27mhz(S / 25), false, S / 25 + 100, max);
        assert_eq!(up.anchor, Anchor::Kept);
        let up = m.on_pcr(Pcr::from_27mhz(10 * S), false, 2 * S / 25, max);
        assert_eq!(up.anchor, Anchor::Resync);
        let up = m.on_pcr(Pcr::from_27mhz(10 * S + S / 25), true, 3 * S / 25, max);
        assert_eq!(up.anchor, Anchor::Resync);
        // Backwards.
        let up = m.on_pcr(Pcr::from_27mhz(S), false, 4 * S / 25, max);
        assert_eq!(up.anchor, Anchor::Resync);
    }

    #[test]
    fn pcr_wrap_is_followed() {
        let mut m = ClockModel::new();
        let wrap = gammity_ts::pcr::PCR_WRAP;
        let start = wrap - S / 50;
        m.on_pcr(Pcr::from_27mhz(start), false, 0, S);
        let up = m.on_pcr(Pcr::from_27mhz(start + S / 25), false, S / 25, S);
        assert_eq!(up.anchor, Anchor::Kept);
        assert_eq!(up.pcr, to_i64(start + S / 25));
    }

    /// A source 20 ppm off, for eight simulated hours: `eps` converges on the drift within the
    /// slew limit, never re-anchors, and the phase error stays far inside `delay / 2`.
    #[test]
    fn locks_on_drift_within_slew_limit() {
        for drift_ppm in [20.0f64, -20.0] {
            let mut m = ClockModel::new();
            let max = S / 8;
            let interval = S / 25; // 40 ms between PCRs
            let mut last_eps = 0i64;
            let mut worst_phase = 0i64;
            let mut state = 12345u64;
            for i in 0..(8 * 3600 * 25u64) {
                let local = i * interval;
                // Encoder time runs (1 + drift) times local time.
                let pcr = (local as f64 * (1.0 + drift_ppm * 1e-6)) as u64 + 1_000_000;
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let jitter = (state >> 33) % (5 * S / 1000);
                let up = m.on_pcr(Pcr::from_27mhz(pcr), false, local + jitter, max);
                if i > 0 {
                    assert_eq!(up.anchor, Anchor::Kept, "re-anchored at PCR {i}");
                }
                let step = (m.eps - last_eps).abs();
                assert!(step <= 130, "eps step {step} too large");
                last_eps = m.eps;
                let phase = m.local_of(to_i64(pcr)) - to_i64(local);
                worst_phase = worst_phase.max(phase.abs());
            }
            let eps_ppm = m.eps as f64 / 1e6;
            assert!(
                (eps_ppm - drift_ppm).abs() < 1.0,
                "eps {eps_ppm} ppm did not lock on {drift_ppm} ppm"
            );
            assert!(worst_phase < to_i64(max), "phase error {worst_phase} ticks");
        }
    }
}
