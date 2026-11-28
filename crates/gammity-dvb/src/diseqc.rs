//! DiSEqC: command bytes, the SEC sequence before every satellite tune, and the sequencer.
//!
//! The sequence is built as plain data ([`SecStep`] list) and never skipped on the grounds of
//! a cache: a switch that lost power forgot its position.
//!
//! ```text
//! Tone(off) -> [HighVoltage] -> Voltage(13|18) -> Wait(15; 100 on the first tune)
//! -> [1.1 uncommitted: E0 10 39 Fx] -> Wait(100) -> { E1 framing, Wait(100) } x repeats
//! -> [1.0 committed:   E0 10 38 F0 | port << 2 | pol_h << 1 | hiband] -> Wait(15)
//!    -> { E1 framing, Wait(100) } x repeats
//! -> [Burst(a|b) -> Wait(15)] -> [Tone(on) -> Wait(15)] -> tune
//! ```
//!
//! `order = committed_first` swaps the two switch blocks; `raw` commands replace both of them
//! and are sent once each, as given, followed by Wait(100).

use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use gammity_config::model::{Diseqc, DiseqcOrder};

use crate::{
    backend::{DiseqcCommand, SecStep, Tuner, Voltage},
    params::SatSetup,
    time::Sleeper,
};

/// Settle time after power or a command to a committed switch, a burst or the tone.
pub const SETTLE: Duration = Duration::from_millis(15);
/// Settle time after power on the first tune after the frontend was opened.
pub const SETTLE_FIRST: Duration = Duration::from_millis(100);
/// Time after a command to an uncommitted switch, and between repeated commands.
pub const COMMAND_GAP: Duration = Duration::from_millis(100);

/// Master command, first transmission, no reply expected.
const FRAMING_FIRST: u8 = 0xE0;
/// Master command, repeated transmission.
const FRAMING_REPEAT: u8 = 0xE1;
/// Address: any LNB, switcher or SMATV.
const ADDRESS: u8 = 0x10;
/// Command: write to port group 0 (committed switches).
const WRITE_N0: u8 = 0x38;
/// Command: write to port group 1 (uncommitted switches).
const WRITE_N1: u8 = 0x39;

/// The committed (DiSEqC 1.0) command for `port` (1-4). `horizontal` is true for H and L
/// (18 V), `high_band` for the 22 kHz band.
///
/// The data byte is `F0 | (port - 1) << 2 | horizontal << 1 | high_band`.
#[must_use]
pub fn committed_command(
    port: u8,
    horizontal: bool,
    high_band: bool,
    repeat: bool,
) -> DiseqcCommand {
    let index = port.clamp(1, 4) - 1;
    let data = 0xF0 | (index << 2) | (u8::from(horizontal) << 1) | u8::from(high_band);
    command(repeat, WRITE_N0, data)
}

/// The uncommitted (DiSEqC 1.1) command for `port` (1-16): data `F0 | (port - 1)`.
#[must_use]
pub fn uncommitted_command(port: u8, repeat: bool) -> DiseqcCommand {
    let index = port.clamp(1, 16) - 1;
    command(repeat, WRITE_N1, 0xF0 | index)
}

fn command(repeat: bool, cmd: u8, data: u8) -> DiseqcCommand {
    let framing = if repeat {
        FRAMING_REPEAT
    } else {
        FRAMING_FIRST
    };
    DiseqcCommand::from_four([framing, ADDRESS, cmd, data])
}

/// The steps to run before a satellite tune.
///
/// `diseqc` is the adapter's DiSEqC config (`None` or empty: only voltage, tone and the
/// waits). `first_tune` is true for the first tune after the frontend was opened.
#[must_use]
pub fn sec_sequence(sat: &SatSetup, diseqc: Option<&Diseqc>, first_tune: bool) -> Vec<SecStep> {
    let mut steps = vec![SecStep::Tone(false)];
    if sat.high_voltage {
        steps.push(SecStep::HighVoltage(true));
    }
    steps.push(SecStep::Voltage(sat.voltage));
    steps.push(SecStep::Wait(if first_tune {
        SETTLE_FIRST
    } else {
        SETTLE
    }));

    let empty = Diseqc::default();
    let diseqc = diseqc.unwrap_or(&empty);
    let raw = diseqc.raw_commands();
    if raw.is_empty() {
        let horizontal = sat.polarization.is_high_voltage();
        let uncommitted = |steps: &mut Vec<SecStep>| {
            if let Some(port) = diseqc.uncommitted {
                steps.push(SecStep::Command(uncommitted_command(port, false)));
                steps.push(SecStep::Wait(COMMAND_GAP));
                for _ in 0..diseqc.repeats {
                    steps.push(SecStep::Command(uncommitted_command(port, true)));
                    steps.push(SecStep::Wait(COMMAND_GAP));
                }
            }
        };
        let committed = |steps: &mut Vec<SecStep>| {
            if let Some(port) = diseqc.committed {
                steps.push(SecStep::Command(committed_command(
                    port,
                    horizontal,
                    sat.high_band,
                    false,
                )));
                steps.push(SecStep::Wait(SETTLE));
                for _ in 0..diseqc.repeats {
                    steps.push(SecStep::Command(committed_command(
                        port,
                        horizontal,
                        sat.high_band,
                        true,
                    )));
                    steps.push(SecStep::Wait(COMMAND_GAP));
                }
            }
        };
        match diseqc.order {
            DiseqcOrder::UncommittedFirst => {
                uncommitted(&mut steps);
                committed(&mut steps);
            }
            DiseqcOrder::CommittedFirst => {
                committed(&mut steps);
                uncommitted(&mut steps);
            }
        }
    } else {
        for bytes in raw {
            if let Some(command) = DiseqcCommand::new(&bytes) {
                steps.push(SecStep::Command(command));
                steps.push(SecStep::Wait(COMMAND_GAP));
            }
        }
    }

    if let Some(burst) = diseqc.tone_burst {
        steps.push(SecStep::Burst(burst));
        steps.push(SecStep::Wait(SETTLE));
    }
    if sat.tone && sat.voltage != Voltage::Off {
        steps.push(SecStep::Tone(true));
        steps.push(SecStep::Wait(SETTLE));
    }
    steps
}

/// When each non-wait step of `steps` happens, counted from the start of the sequence.
#[must_use]
pub fn timeline(steps: &[SecStep]) -> Vec<(Duration, SecStep)> {
    let mut now = Duration::ZERO;
    let mut out = Vec::new();
    for step in steps {
        match step {
            SecStep::Wait(d) => now += *d,
            other => out.push((now, *other)),
        }
    }
    out
}

/// The total waiting time of `steps`.
#[must_use]
pub fn total_wait(steps: &[SecStep]) -> Duration {
    steps
        .iter()
        .map(|s| match s {
            SecStep::Wait(d) => *d,
            _ => Duration::ZERO,
        })
        .sum()
}

/// How a sequence ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecOutcome {
    /// Every step ran.
    Completed,
    /// The cancel flag was set; the remaining steps were skipped.
    Cancelled,
}

/// Runs `steps` on `tuner`: waits go to `sleeper`, everything else to the tuner. The cancel
/// flag is checked between steps, so a running sequence stops within one wait (at most 100 ms).
///
/// # Errors
///
/// The first error of the tuner; the remaining steps are not run.
pub fn run_sequence(
    tuner: &mut dyn Tuner,
    steps: &[SecStep],
    sleeper: &dyn Sleeper,
    cancel: &AtomicBool,
) -> io::Result<SecOutcome> {
    for step in steps {
        if cancel.load(Ordering::SeqCst) {
            return Ok(SecOutcome::Cancelled);
        }
        match step {
            SecStep::Wait(d) => sleeper.sleep(*d),
            other => tuner.sec(other)?,
        }
    }
    Ok(SecOutcome::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_config::model::{Polarization, ToneBurst};

    fn bytes(cmd: DiseqcCommand) -> Vec<u8> {
        cmd.as_bytes().to_vec()
    }

    #[test]
    fn committed_commands_for_every_port_polarization_and_band() {
        // Data byte: F0 | (port - 1) << 2 | horizontal << 1 | high band.
        for port in 1..=4u8 {
            for horizontal in [false, true] {
                for high in [false, true] {
                    let expected =
                        0xF0 | ((port - 1) << 2) | (u8::from(horizontal) << 1) | u8::from(high);
                    assert_eq!(
                        bytes(committed_command(port, horizontal, high, false)),
                        [0xE0, 0x10, 0x38, expected],
                        "port {port} h={horizontal} high={high}"
                    );
                }
            }
        }
    }

    #[test]
    fn committed_commands_match_known_values() {
        // Port 1, V, low band: the classic "E0 10 38 F0".
        assert_eq!(
            bytes(committed_command(1, false, false, false)),
            [0xE0, 0x10, 0x38, 0xF0]
        );
        assert_eq!(
            bytes(committed_command(1, false, true, false)),
            [0xE0, 0x10, 0x38, 0xF1]
        );
        assert_eq!(
            bytes(committed_command(1, true, false, false)),
            [0xE0, 0x10, 0x38, 0xF2]
        );
        assert_eq!(
            bytes(committed_command(1, true, true, false)),
            [0xE0, 0x10, 0x38, 0xF3]
        );
        assert_eq!(
            bytes(committed_command(2, false, false, false)),
            [0xE0, 0x10, 0x38, 0xF4]
        );
        assert_eq!(
            bytes(committed_command(3, false, false, false)),
            [0xE0, 0x10, 0x38, 0xF8]
        );
        assert_eq!(
            bytes(committed_command(4, true, true, false)),
            [0xE0, 0x10, 0x38, 0xFF]
        );
        // A repeated transmission uses the E1 framing byte.
        assert_eq!(
            bytes(committed_command(1, false, false, true)),
            [0xE1, 0x10, 0x38, 0xF0]
        );
    }

    #[test]
    fn uncommitted_commands_for_ports_1_to_16() {
        for port in 1..=16u8 {
            assert_eq!(
                bytes(uncommitted_command(port, false)),
                [0xE0, 0x10, 0x39, 0xF0 | (port - 1)],
                "port {port}"
            );
        }
        assert_eq!(
            bytes(uncommitted_command(1, false)),
            [0xE0, 0x10, 0x39, 0xF0]
        );
        assert_eq!(
            bytes(uncommitted_command(16, false)),
            [0xE0, 0x10, 0x39, 0xFF]
        );
        assert_eq!(
            bytes(uncommitted_command(3, true)),
            [0xE1, 0x10, 0x39, 0xF2]
        );
    }

    #[test]
    fn out_of_range_ports_are_clamped_instead_of_panicking() {
        assert_eq!(bytes(committed_command(0, false, false, false))[3], 0xF0);
        assert_eq!(bytes(committed_command(9, false, false, false))[3], 0xFC);
        assert_eq!(bytes(uncommitted_command(0, false))[3], 0xF0);
        assert_eq!(bytes(uncommitted_command(200, false))[3], 0xFF);
    }

    fn sat(high_band: bool, pol: Polarization) -> SatSetup {
        SatSetup {
            if_khz: 1_178_000,
            high_band,
            polarization: pol,
            voltage: if pol.is_high_voltage() {
                Voltage::V18
            } else {
                Voltage::V13
            },
            tone: high_band,
            high_voltage: false,
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn cmd(b: &[u8]) -> SecStep {
        SecStep::Command(DiseqcCommand::new(b).unwrap())
    }

    #[test]
    fn plain_lnb_sequence_has_only_power_and_tone() {
        let steps = sec_sequence(&sat(true, Polarization::V), None, false);
        assert_eq!(
            steps,
            [
                SecStep::Tone(false),
                SecStep::Voltage(Voltage::V13),
                SecStep::Wait(ms(15)),
                SecStep::Tone(true),
                SecStep::Wait(ms(15)),
            ]
        );
        // Low band: no tone at the end.
        let steps = sec_sequence(&sat(false, Polarization::H), None, false);
        assert_eq!(
            steps,
            [
                SecStep::Tone(false),
                SecStep::Voltage(Voltage::V18),
                SecStep::Wait(ms(15)),
            ]
        );
    }

    #[test]
    fn the_first_tune_waits_longer_after_power() {
        let steps = sec_sequence(&sat(false, Polarization::V), None, true);
        assert_eq!(steps[2], SecStep::Wait(ms(100)));
        let steps = sec_sequence(&sat(false, Polarization::V), None, false);
        assert_eq!(steps[2], SecStep::Wait(ms(15)));
    }

    #[test]
    fn high_voltage_is_enabled_before_the_voltage() {
        let mut s = sat(false, Polarization::V);
        s.high_voltage = true;
        let steps = sec_sequence(&s, None, false);
        assert_eq!(
            &steps[..3],
            [
                SecStep::Tone(false),
                SecStep::HighVoltage(true),
                SecStep::Voltage(Voltage::V13)
            ]
        );
    }

    #[test]
    fn committed_only_sequence() {
        let diseqc = Diseqc {
            committed: Some(2),
            ..Diseqc::default()
        };
        // 11778 V: vertical (not horizontal), high band: data F0 | 1 << 2 | 0 | 1 = F5.
        let steps = sec_sequence(&sat(true, Polarization::V), Some(&diseqc), false);
        assert_eq!(
            steps,
            [
                SecStep::Tone(false),
                SecStep::Voltage(Voltage::V13),
                SecStep::Wait(ms(15)),
                cmd(&[0xE0, 0x10, 0x38, 0xF5]),
                SecStep::Wait(ms(15)),
                SecStep::Tone(true),
                SecStep::Wait(ms(15)),
            ]
        );
    }

    #[test]
    fn full_sequence_timeline_matches_the_specification() {
        // uncommitted 3 + committed 1 + burst b + 1 repeat, 11778 V (high band, 13 V).
        let diseqc = Diseqc {
            committed: Some(1),
            uncommitted: Some(3),
            tone_burst: Some(ToneBurst::B),
            repeats: 1,
            ..Diseqc::default()
        };
        let steps = sec_sequence(&sat(true, Polarization::V), Some(&diseqc), false);
        let expected = [
            (0, SecStep::Tone(false)),
            (0, SecStep::Voltage(Voltage::V13)),
            // Wait(15) after power.
            (15, cmd(&[0xE0, 0x10, 0x39, 0xF2])),
            // Wait(100), then the repeat with E1 framing.
            (115, cmd(&[0xE1, 0x10, 0x39, 0xF2])),
            // Wait(100), then the committed switch.
            (215, cmd(&[0xE0, 0x10, 0x38, 0xF1])),
            // Wait(15), then the repeat.
            (230, cmd(&[0xE1, 0x10, 0x38, 0xF1])),
            // Wait(100), then the burst.
            (330, SecStep::Burst(ToneBurst::B)),
            // Wait(15), then the tone.
            (345, SecStep::Tone(true)),
        ];
        let got = timeline(&steps);
        let got: Vec<(u64, SecStep)> = got
            .into_iter()
            .map(|(t, s)| (u64::try_from(t.as_millis()).unwrap(), s))
            .collect();
        assert_eq!(got, expected);
        // Wait(15) after the tone, then the tune.
        assert_eq!(total_wait(&steps), ms(360));
        assert_eq!(steps.last(), Some(&SecStep::Wait(ms(15))));
    }

    #[test]
    fn the_first_tune_shifts_the_timeline_by_85_ms() {
        let diseqc = Diseqc {
            committed: Some(1),
            ..Diseqc::default()
        };
        let first = timeline(&sec_sequence(
            &sat(false, Polarization::V),
            Some(&diseqc),
            true,
        ));
        let later = timeline(&sec_sequence(
            &sat(false, Polarization::V),
            Some(&diseqc),
            false,
        ));
        assert_eq!(first[2].0 - later[2].0, ms(85));
    }

    #[test]
    fn committed_first_swaps_the_two_switches() {
        let diseqc = Diseqc {
            committed: Some(1),
            uncommitted: Some(3),
            order: DiseqcOrder::CommittedFirst,
            ..Diseqc::default()
        };
        let steps = sec_sequence(&sat(false, Polarization::H), Some(&diseqc), false);
        let commands: Vec<Vec<u8>> = steps
            .iter()
            .filter_map(|s| match s {
                SecStep::Command(c) => Some(c.as_bytes().to_vec()),
                _ => None,
            })
            .collect();
        // H low band: committed data F0 | 0 | 2 | 0 = F2; then the uncommitted switch.
        assert_eq!(
            commands,
            [vec![0xE0, 0x10, 0x38, 0xF2], vec![0xE0, 0x10, 0x39, 0xF2]]
        );
        // The committed switch gets its 15 ms, the uncommitted one its 100 ms.
        let t = timeline(&steps);
        assert_eq!(t[3].0 - t[2].0, ms(15));
    }

    #[test]
    fn repeats_repeat_each_switch_with_e1_framing() {
        let diseqc = Diseqc {
            uncommitted: Some(1),
            repeats: 3,
            ..Diseqc::default()
        };
        let steps = sec_sequence(&sat(false, Polarization::V), Some(&diseqc), false);
        let framings: Vec<u8> = steps
            .iter()
            .filter_map(|s| match s {
                SecStep::Command(c) => Some(c.as_bytes()[0]),
                _ => None,
            })
            .collect();
        assert_eq!(framings, [0xE0, 0xE1, 0xE1, 0xE1]);
    }

    #[test]
    fn raw_commands_replace_the_computed_ones() {
        let diseqc = Diseqc {
            raw: vec!["E0 10 38 F4".into(), "e0103900".into()],
            tone_burst: Some(ToneBurst::A),
            // Ignored with raw: raw commands are sent exactly once.
            repeats: 2,
            ..Diseqc::default()
        };
        let steps = sec_sequence(&sat(false, Polarization::V), Some(&diseqc), false);
        assert_eq!(
            steps,
            [
                SecStep::Tone(false),
                SecStep::Voltage(Voltage::V13),
                SecStep::Wait(ms(15)),
                cmd(&[0xE0, 0x10, 0x38, 0xF4]),
                SecStep::Wait(ms(100)),
                cmd(&[0xE0, 0x10, 0x39, 0x00]),
                SecStep::Wait(ms(100)),
                SecStep::Burst(ToneBurst::A),
                SecStep::Wait(ms(15)),
            ]
        );
    }

    #[test]
    fn no_tone_without_voltage() {
        let mut s = sat(true, Polarization::V);
        s.voltage = Voltage::Off;
        let steps = sec_sequence(&s, None, false);
        assert!(!steps.contains(&SecStep::Tone(true)));
    }

    // -- sequencer --------------------------------------------------------------------------

    use crate::{
        backend::{FeStatus, FilterOutcome, FilterPlan, FrontendInfo, SignalReading, TsReader},
        params::TuneProps,
        time::{Clock, ManualClock},
    };

    /// A tuner that only records its SEC calls with the (virtual) time.
    struct Recorder {
        clock: std::sync::Arc<ManualClock>,
        seen: Vec<(Duration, SecStep)>,
        fail_at: Option<usize>,
        info: FrontendInfo,
    }

    impl Recorder {
        fn new(clock: std::sync::Arc<ManualClock>) -> Self {
            Self {
                clock,
                seen: Vec::new(),
                fail_at: None,
                info: FrontendInfo {
                    name: "recorder".into(),
                    systems: Vec::new(),
                    frequency_min_khz: 0,
                    frequency_max_khz: 0,
                },
            }
        }
    }

    impl Tuner for Recorder {
        fn info(&self) -> &FrontendInfo {
            &self.info
        }
        fn sec(&mut self, step: &SecStep) -> io::Result<()> {
            if self.fail_at == Some(self.seen.len()) {
                return Err(io::Error::other("boom"));
            }
            self.seen.push((self.clock.now(), *step));
            Ok(())
        }
        fn tune(&mut self, _: &TuneProps) -> io::Result<()> {
            Ok(())
        }
        fn status(&mut self) -> io::Result<FeStatus> {
            Ok(FeStatus::default())
        }
        fn signal(&mut self) -> io::Result<SignalReading> {
            Ok(SignalReading::default())
        }
        fn apply_filters(&mut self, _: &FilterPlan) -> io::Result<FilterOutcome> {
            Ok(FilterOutcome::default())
        }
        fn ts_reader(&mut self) -> io::Result<TsReader> {
            Err(io::Error::other("no dvr"))
        }
    }

    #[test]
    fn the_sequencer_waits_through_the_sleeper_and_never_shows_waits_to_the_tuner() {
        let clock = std::sync::Arc::new(ManualClock::new());
        let mut tuner = Recorder::new(clock.clone());
        let diseqc = Diseqc {
            committed: Some(1),
            ..Diseqc::default()
        };
        let steps = sec_sequence(&sat(true, Polarization::V), Some(&diseqc), false);
        let outcome =
            run_sequence(&mut tuner, &steps, clock.as_ref(), &AtomicBool::new(false)).unwrap();
        assert_eq!(outcome, SecOutcome::Completed);
        assert!(
            tuner
                .seen
                .iter()
                .all(|(_, s)| !matches!(s, SecStep::Wait(_)))
        );
        // The tuner saw each step at the planned time.
        assert_eq!(tuner.seen, timeline(&steps));
        assert_eq!(clock.now(), total_wait(&steps));
    }

    #[test]
    fn a_cancelled_sequence_stops_between_steps() {
        let clock = std::sync::Arc::new(ManualClock::new());
        let mut tuner = Recorder::new(clock.clone());
        let steps = sec_sequence(&sat(true, Polarization::V), None, false);
        let cancel = AtomicBool::new(true);
        assert_eq!(
            run_sequence(&mut tuner, &steps, clock.as_ref(), &cancel).unwrap(),
            SecOutcome::Cancelled
        );
        assert!(tuner.seen.is_empty());
        assert_eq!(clock.now(), Duration::ZERO);
    }

    #[test]
    fn a_tuner_error_ends_the_sequence() {
        let clock = std::sync::Arc::new(ManualClock::new());
        let mut tuner = Recorder::new(clock.clone());
        tuner.fail_at = Some(1);
        let steps = sec_sequence(&sat(true, Polarization::V), None, false);
        let err =
            run_sequence(&mut tuner, &steps, clock.as_ref(), &AtomicBool::new(false)).unwrap_err();
        assert_eq!(err.to_string(), "boom");
        // Only the tone-off step ran; the wait after power never happened.
        assert_eq!(tuner.seen.len(), 1);
        assert_eq!(clock.now(), Duration::ZERO);
    }
}
