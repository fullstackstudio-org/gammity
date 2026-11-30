//! Unicable I (EN 50494) and Unicable II / JESS (EN 50607): the channel change command, the
//! SEC sequence around it and the retry delay.
//!
//! Both standards put several tuners on one cable. A tuner does not tune to the transponder:
//! it asks the ODU (outdoor unit) to convert the transponder to its own *user band*, a fixed
//! frequency, and then tunes to that frequency. The request is one DiSEqC-style command sent
//! on the cable at 18 V.
//!
//! ```text
//! EN 50494:  E0 10 5A d1 d2        (with PIN: E0 10 5C d1 d2 pin)
//!   d1 = UB(3 bits) << 5 | position << 4 | horizontal << 3 | high band << 2 | T[9:8]
//!   d2 = T[7:0]
//!   T  = round((transponder IF + user band frequency) / 4 MHz) - 350
//!
//! EN 50607:  70 d1 d2 d3           (with PIN: 71 d1 d2 d3 pin)
//!   d1 = UB(5 bits) << 3 | T[10:8]
//!   d2 = T[7:0]
//!   d3 = position(6 bits) << 2 | horizontal << 1 | high band
//!   T  = transponder IF in MHz - 100
//! ```
//!
//! "Transponder IF" is the intermediate frequency after the LNB local oscillator of the
//! satellite band (see [`crate::params::sat_setup`]). Untested on hardware; the bit layouts
//! were cross-checked by reading the open-source tuners of other projects (nothing copied).
//!
//! The sequence is `18 V, wait, command, wait, 13 V`; the frontend then tunes to the user
//! band frequency with the tone off.

use std::time::Duration;

use gammity_config::model::Unicable;

use crate::{
    backend::{DiseqcCommand, SecStep, Voltage},
    params::SatSetup,
};

/// Time at 18 V before the command, for the ODU to power up its command receiver.
pub const POWER_UP: Duration = Duration::from_millis(15);
/// Time after the command before the voltage drops, long enough for the ODU to read it.
pub const COMMAND_TIME: Duration = Duration::from_millis(50);
/// The shortest random delay before a retry after a collision on the cable.
pub const RETRY_DELAY_MIN: Duration = Duration::from_millis(50);
/// The longest random delay before a retry.
pub const RETRY_DELAY_MAX: Duration = Duration::from_millis(500);
/// How many times a tune without lock is repeated before the normal failure handling starts.
pub const RETRIES: u32 = 5;

/// A channel change command that cannot be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    /// The tuning word does not fit (the transponder IF is outside what the version covers).
    #[error("the tuning word {0} is out of range for this Unicable version")]
    TuningWord(i64),
    /// A user band or position outside the version's range.
    #[error("user band {scr} or position {position} is out of range for Unicable {version}")]
    Range {
        /// Protocol version.
        version: u8,
        /// User band, zero-based.
        scr: u8,
        /// Position, zero-based.
        position: u8,
    },
}

/// What the ODU is asked to deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// The user band, zero-based (0-7 for version 1, 0-31 for version 2).
    pub user_band: u8,
    /// The satellite position, zero-based (0-1 for version 1, 0-63 for version 2).
    pub position: u8,
    /// Horizontal (or circular left) polarisation.
    pub horizontal: bool,
    /// The high band of the LNB.
    pub high_band: bool,
    /// The transponder intermediate frequency in kHz.
    pub transponder_if_khz: u32,
    /// The user band centre frequency in kHz (needed for the version 1 tuning word).
    pub user_band_khz: u32,
    /// The PIN of the user band.
    pub pin: Option<u8>,
}

/// The EN 50494 tuning word: `round((IF + user band) / 4 MHz) - 350`.
fn tuning_word_v1(transponder_if_khz: u32, user_band_khz: u32) -> Result<u16, CommandError> {
    let sum = i64::from(transponder_if_khz) + i64::from(user_band_khz);
    // Round half up in whole units of 4 MHz.
    let t = (sum + 2000) / 4000 - 350;
    u16::try_from(t)
        .ok()
        .filter(|t| *t <= 1023)
        .ok_or(CommandError::TuningWord(t))
}

/// The EN 50607 tuning word: the transponder IF in MHz minus 100.
fn tuning_word_v2(transponder_if_khz: u32) -> Result<u16, CommandError> {
    let t = (i64::from(transponder_if_khz) + 500) / 1000 - 100;
    u16::try_from(t)
        .ok()
        .filter(|t| *t <= 2047)
        .ok_or(CommandError::TuningWord(t))
}

fn command(bytes: &[u8]) -> DiseqcCommand {
    // Four to six bytes by construction.
    DiseqcCommand::new(bytes).unwrap_or_else(|| DiseqcCommand::from_four([0; 4]))
}

/// The EN 50494 `ODU_Channel_change` command (`E0 10 5A d1 d2`; with a PIN `E0 10 5C d1 d2 pin`).
///
/// # Errors
///
/// [`CommandError`] for a user band above 7, a position above 1 or a tuning word outside 0-1023.
pub fn command_v1(req: &Request) -> Result<DiseqcCommand, CommandError> {
    if req.user_band > 7 || req.position > 1 {
        return Err(CommandError::Range {
            version: 1,
            scr: req.user_band,
            position: req.position,
        });
    }
    let t = tuning_word_v1(req.transponder_if_khz, req.user_band_khz)?;
    let [t_high, t_low] = t.to_be_bytes();
    let d1 = (req.user_band << 5)
        | (req.position << 4)
        | (u8::from(req.horizontal) << 3)
        | (u8::from(req.high_band) << 2)
        | t_high;
    let mut bytes = vec![
        0xE0,
        0x10,
        if req.pin.is_some() { 0x5C } else { 0x5A },
        d1,
        t_low,
    ];
    bytes.extend(req.pin);
    Ok(command(&bytes))
}

/// The EN 50607 channel change command (`70 d1 d2 d3`; with a PIN `71 d1 d2 d3 pin`).
///
/// # Errors
///
/// [`CommandError`] for a user band above 31, a position above 63 or a tuning word outside
/// 0-2047.
pub fn command_v2(req: &Request) -> Result<DiseqcCommand, CommandError> {
    if req.user_band > 31 || req.position > 63 {
        return Err(CommandError::Range {
            version: 2,
            scr: req.user_band,
            position: req.position,
        });
    }
    let t = tuning_word_v2(req.transponder_if_khz)?;
    let [t_high, t_low] = t.to_be_bytes();
    let d1 = (req.user_band << 3) | t_high;
    let d3 = (req.position << 2) | (u8::from(req.horizontal) << 1) | u8::from(req.high_band);
    let mut bytes = vec![if req.pin.is_some() { 0x71 } else { 0x70 }, d1, t_low, d3];
    bytes.extend(req.pin);
    Ok(command(&bytes))
}

/// A Unicable tune ready to run: the user band and the command that selects the transponder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// Protocol version, 1 or 2.
    pub version: u8,
    /// The user band as configured (one-based).
    pub scr: u8,
    /// The user band frequency in kHz: what the frontend tunes to.
    pub user_band_khz: u32,
    /// The channel change command.
    pub command: DiseqcCommand,
}

impl Plan {
    /// The plan for the configured `unicable` section and the LNB side of a satellite tune.
    ///
    /// # Errors
    ///
    /// [`CommandError`] when the command does not fit the version.
    pub fn new(unicable: &Unicable, sat: &SatSetup) -> Result<Self, CommandError> {
        let user_band_khz = to_khz(unicable.frequency_mhz);
        let req = Request {
            user_band: unicable.scr.saturating_sub(1),
            position: unicable.position.index(),
            horizontal: sat.polarization.is_high_voltage(),
            high_band: sat.high_band,
            transponder_if_khz: sat.if_khz,
            user_band_khz,
            pin: unicable.pin,
        };
        let command = if unicable.version == 2 {
            command_v2(&req)?
        } else {
            command_v1(&req)?
        };
        Ok(Self {
            version: unicable.version,
            scr: unicable.scr,
            user_band_khz,
            command,
        })
    }

    /// The command as hex bytes separated by spaces, for the status.
    #[must_use]
    pub fn command_hex(&self) -> String {
        hex(self.command.as_bytes())
    }

    /// The steps before the tune: `18 V, wait, command, wait, 13 V`. The tone is off.
    #[must_use]
    pub fn sec_sequence(&self, high_voltage: bool) -> Vec<SecStep> {
        let mut steps = vec![SecStep::Tone(false)];
        if high_voltage {
            steps.push(SecStep::HighVoltage(true));
        }
        steps.extend([
            SecStep::Voltage(Voltage::V18),
            SecStep::Wait(POWER_UP),
            SecStep::Command(self.command),
            SecStep::Wait(COMMAND_TIME),
            SecStep::Voltage(Voltage::V13),
        ]);
        steps
    }
}

/// Bytes as upper-case hex separated by spaces.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn to_khz(mhz: f64) -> u32 {
    // Validated to 950-2150 MHz; a rogue value only gives a command the tuner then fails on.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let khz = (mhz * 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
    khz
}

/// The next value of a splitmix64 generator (no dependencies; the quality only has to be
/// good enough to desynchronise two tuners).
pub fn next_random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A random delay between [`RETRY_DELAY_MIN`] and [`RETRY_DELAY_MAX`] inclusive, scaled by
/// `unit` (one second in production; tests shrink time).
pub fn retry_delay(state: &mut u64, unit: Duration) -> Duration {
    let min = 50;
    let max = 500;
    let ms = min + next_random(state) % (max - min + 1);
    unit.saturating_mul(u32::try_from(ms).unwrap_or(u32::MAX)) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(
        ub: u8,
        pos: u8,
        horizontal: bool,
        high: bool,
        if_mhz: u32,
        ub_mhz: u32,
        pin: Option<u8>,
    ) -> Request {
        Request {
            user_band: ub,
            position: pos,
            horizontal,
            high_band: high,
            transponder_if_khz: if_mhz * 1000,
            user_band_khz: ub_mhz * 1000,
            pin,
        }
    }

    fn b1(r: &Request) -> Vec<u8> {
        command_v1(r).unwrap().as_bytes().to_vec()
    }

    fn b2(r: &Request) -> Vec<u8> {
        command_v2(r).unwrap().as_bytes().to_vec()
    }

    // Layouts: the "ODU_Channel_change" clauses of EN 50494 and EN 50607; the bit positions
    // were cross-checked against the Tvheadend (GPL) and minisatip sources by reading them,
    // nothing was copied. The expected bytes are computed by hand from the formulas in the
    // module documentation.

    #[test]
    fn en50494_worked_examples() {
        // 10744 MHz H, low band (LOF 9750): IF 994. User band 1 at 1210 MHz, position A.
        // T = round((994 + 1210) / 4) - 350 = 551 - 350 = 201 = 0x0C9.
        // d1 = 0 << 5 | 0 << 4 | 1 << 3 | 0 << 2 | 0 = 0x08.
        assert_eq!(
            b1(&req(0, 0, true, false, 994, 1210, None)),
            [0xE0, 0x10, 0x5A, 0x08, 0xC9]
        );
        // 12515 MHz V, high band (LOF 10600): IF 1915. User band 8 at 1680 MHz, position B.
        // T = round(3595 / 4) - 350 = 899 - 350 = 549 = 0x225.
        // d1 = 7 << 5 | 1 << 4 | 0 | 1 << 2 | 2 = 0xF6.
        assert_eq!(
            b1(&req(7, 1, false, true, 1915, 1680, None)),
            [0xE0, 0x10, 0x5A, 0xF6, 0x25]
        );
        // The same with PIN 0x2A: command byte 5C and the PIN last.
        assert_eq!(
            b1(&req(7, 1, false, true, 1915, 1680, Some(0x2A))),
            [0xE0, 0x10, 0x5C, 0xF6, 0x25, 0x2A]
        );
    }

    #[test]
    fn en50607_worked_examples() {
        // 10744 MHz H low band: IF 994, T = 894 = 0x37E. User band 1, position 1.
        // d1 = 0 << 3 | 3 = 0x03; d3 = 0 << 2 | 1 << 1 | 0 = 0x02.
        assert_eq!(
            b2(&req(0, 0, true, false, 994, 0, None)),
            [0x70, 0x03, 0x7E, 0x02]
        );
        // 12515 MHz V high band: IF 1915, T = 1815 = 0x717. User band 32, position 64.
        // d1 = 31 << 3 | 7 = 0xFF; d3 = 63 << 2 | 0 | 1 = 0xFD.
        assert_eq!(
            b2(&req(31, 63, false, true, 1915, 0, None)),
            [0x70, 0xFF, 0x17, 0xFD]
        );
        // With a PIN: command byte 71, the PIN last.
        assert_eq!(
            b2(&req(31, 63, false, true, 1915, 0, Some(7))),
            [0x71, 0xFF, 0x17, 0xFD, 0x07]
        );
    }

    #[test]
    fn en50494_matches_the_formula_over_a_table() {
        for &(ub, pos, h, hi, if_mhz, ub_mhz, pin) in &[
            (0u8, 0u8, false, false, 950u32, 974u32, None),
            (7, 1, true, true, 2150, 2040, Some(0u8)),
            (3, 0, true, false, 1500, 1516, Some(255)),
            (1, 1, false, true, 1234, 1400, None),
            (5, 0, false, false, 1111, 1632, None),
        ] {
            let t = (f64::from(if_mhz + ub_mhz) / 4.0).round() as u16 - 350;
            let got = b1(&req(ub, pos, h, hi, if_mhz, ub_mhz, pin));
            assert_eq!(got[0..2], [0xE0, 0x10]);
            assert_eq!(got[2], if pin.is_some() { 0x5C } else { 0x5A });
            assert_eq!(got[3] >> 5, ub);
            assert_eq!((got[3] >> 4) & 1, pos);
            assert_eq!((got[3] >> 3) & 1, u8::from(h));
            assert_eq!((got[3] >> 2) & 1, u8::from(hi));
            assert_eq!(u16::from(got[3] & 3) << 8 | u16::from(got[4]), t);
            assert_eq!(got.get(5).copied(), pin);
        }
    }

    #[test]
    fn en50494_rounds_half_up_and_checks_the_range() {
        // (1914 + 1684) / 4 = 899.5 -> 900 -> T 550; (1913 + 1684) / 4 = 899.25 -> 899.
        assert_eq!(b1(&req(0, 0, false, false, 1914, 1684, None))[4], 0x26);
        assert_eq!(b1(&req(0, 0, false, false, 1913, 1684, None))[4], 0x25);
        // T 0 at the low end; one below fails.
        assert!(command_v1(&req(0, 0, false, false, 700, 700, None)).is_ok());
        assert!(matches!(
            command_v1(&req(0, 0, false, false, 600, 700, None)),
            Err(CommandError::TuningWord(_))
        ));
        // T 1023 at the top; one more fails.
        assert!(command_v1(&req(0, 0, false, false, 2400, 3092, None)).is_ok());
        assert!(matches!(
            command_v1(&req(0, 0, false, false, 2400, 3100, None)),
            Err(CommandError::TuningWord(_))
        ));
        assert!(matches!(
            command_v1(&req(8, 0, false, false, 1000, 1000, None)),
            Err(CommandError::Range { .. })
        ));
        assert!(matches!(
            command_v1(&req(0, 2, false, false, 1000, 1000, None)),
            Err(CommandError::Range { .. })
        ));
    }

    #[test]
    fn en50607_matches_the_formula_over_a_table() {
        for &(ub, pos, h, hi, if_mhz, pin) in &[
            (0u8, 0u8, false, false, 950u32, None),
            (31, 63, true, true, 2147, Some(0u8)),
            (16, 31, true, false, 1500, Some(200)),
            (1, 2, false, true, 1234, None),
        ] {
            let t = if_mhz - 100;
            let got = b2(&req(ub, pos, h, hi, if_mhz, 0, pin));
            assert_eq!(got[0], if pin.is_some() { 0x71 } else { 0x70 });
            assert_eq!(got[1] >> 3, ub);
            assert_eq!(u32::from(got[1] & 7) << 8 | u32::from(got[2]), t);
            assert_eq!(got[3] >> 2, pos);
            assert_eq!((got[3] >> 1) & 1, u8::from(h));
            assert_eq!(got[3] & 1, u8::from(hi));
            assert_eq!(got.get(4).copied(), pin);
        }
        assert!(matches!(
            command_v2(&req(32, 0, false, false, 1000, 0, None)),
            Err(CommandError::Range { .. })
        ));
        assert!(matches!(
            command_v2(&req(0, 64, false, false, 1000, 0, None)),
            Err(CommandError::Range { .. })
        ));
        assert!(matches!(
            command_v2(&req(0, 0, false, false, 50, 0, None)),
            Err(CommandError::TuningWord(_))
        ));
    }

    #[test]
    fn retry_delay_is_within_bounds_and_deterministic() {
        let mut a = 42u64;
        let mut b = 42u64;
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            let d = retry_delay(&mut a, Duration::from_secs(1));
            assert_eq!(d, retry_delay(&mut b, Duration::from_secs(1)));
            assert!((RETRY_DELAY_MIN..=RETRY_DELAY_MAX).contains(&d), "{d:?}");
            seen.insert(d);
        }
        assert!(seen.len() > 50, "the delays vary");
        // Scaled time shrinks the delay.
        let mut c = 42u64;
        assert!(retry_delay(&mut c, Duration::from_millis(10)) <= Duration::from_millis(5));
    }
}
