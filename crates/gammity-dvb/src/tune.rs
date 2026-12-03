//! The tune state machine of one adapter, as pure logic on a caller-supplied clock.
//!
//! ```text
//! NoDevice --open ok--> Sec --sequence done--> Tuning --HAS_LOCK--> Locked
//!    ^                                           |                    |
//!    |                                    lock_timeout_s        lock lost > relock_grace_s
//!    |                                           v                    v
//!    +--- 3 failed retunes / ioctl error --- Backoff <---------------+
//! ```
//!
//! The control thread asks [`Machine::next`] what to do, does it on the device and reports the
//! outcome back (`on_*`). Time is a [`Duration`] since an arbitrary origin, so tests drive the
//! machine on a virtual clock. External requests (a retune after a config change, a restart
//! from the API, the no-data watchdog) are methods too. Everything worth telling the outside
//! world comes out of [`Machine::take_events`].

use std::{io, time::Duration};

use gammity_config::model::Adapter;

use crate::backend::is_device_gone;

/// The state of an adapter as the API shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdapterState {
    /// Disabled in the config.
    Disabled,
    /// The device is not there (or was lost).
    NoDevice,
    /// Opening, running the SEC sequence or waiting for lock.
    Tuning,
    /// Locked.
    Locked,
    /// No lock: the lock timeout passed, or lock was lost.
    NoLock,
    /// A scan has the adapter.
    Scanning,
    /// The device cannot be used (permission, unsupported platform, repeated ioctl errors).
    Error,
}

impl AdapterState {
    /// Stable lowercase name, for logs and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::NoDevice => "no_device",
            Self::Tuning => "tuning",
            Self::Locked => "locked",
            Self::NoLock => "no_lock",
            Self::Scanning => "scanning",
            Self::Error => "error",
        }
    }
}

impl std::fmt::Display for AdapterState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The timers of the machine. [`Timing::from_adapter`] takes the configured values; tests
/// shrink the unit of time with [`Timing::scaled`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    /// Time from a tune to lock before it counts as failed.
    pub lock_timeout: Duration,
    /// Time lock may be lost before a full retune.
    pub relock_grace: Duration,
    /// Time without DVR data, while locked, before a restart (the watchdog reads this).
    pub no_data_restart: Duration,
    /// Status poll interval while tuning or while lock is lost.
    pub tuning_poll: Duration,
    /// Status and signal poll interval while locked.
    pub locked_poll: Duration,
    /// Successive waits before a retune or reopen.
    pub backoff: Vec<Duration>,
    /// Successive waits before trying to open a missing device again.
    pub no_device_backoff: Vec<Duration>,
    /// Continuous lock after which the backoff starts from the beginning again.
    pub stable_lock: Duration,
    /// Failed tunes in a row before the adapter is restarted.
    pub max_failed_tunes: u32,
    /// Unicable: how often a tune without lock is repeated, after a random delay, before
    /// it counts as failed (0: not a Unicable adapter). Another tuner may have sent its
    /// command at the same moment on the shared cable.
    pub unicable_retries: u32,
    /// Unicable: how long to wait for lock before such a repeat (at most `lock_timeout`).
    pub unicable_window: Duration,
    /// Unicable: the unit the random delay of 50..500 ms is scaled with (one second in
    /// production).
    pub unicable_unit: Duration,
}

impl Timing {
    /// The timers of `adapter`, with seconds of length `unit` (one second in production).
    #[must_use]
    pub fn from_adapter(adapter: &Adapter, unit: Duration) -> Self {
        let secs = |s: u32| unit.saturating_mul(s);
        let tenths = |t: u32| unit.saturating_mul(t) / 10;
        Self {
            lock_timeout: secs(adapter.lock_timeout_s),
            relock_grace: secs(adapter.relock_grace_s),
            no_data_restart: secs(adapter.no_data_restart_s),
            tuning_poll: tenths(1),
            locked_poll: secs(1),
            backoff: [1, 2, 5, 10, 30].map(secs).to_vec(),
            no_device_backoff: [5, 10, 20, 40, 60].map(secs).to_vec(),
            stable_lock: secs(60),
            max_failed_tunes: 3,
            unicable_retries: if adapter.lnb.as_ref().is_some_and(|l| l.unicable.is_some()) {
                crate::unicable::RETRIES
            } else {
                0
            },
            unicable_window: secs(2),
            unicable_unit: unit,
        }
    }
}

/// What the control thread must do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Open the device (frontend, then apply the filters and hand the DVR to the pump).
    Open,
    /// Run the SEC sequence (`first_tune`: the longer first settle time), then tune.
    Tune {
        /// The first tune since the device was opened.
        first_tune: bool,
    },
    /// Read the frontend status, and the signal when `signal` is true.
    ReadStatus {
        /// Also read the signal values.
        signal: bool,
    },
    /// Close every descriptor of the device.
    Close,
    /// Nothing to do until this time (unless a command arrives).
    Wait(Duration),
}

/// Why a device call failed, as far as the machine cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The card vanished (`ENODEV`, or no device node).
    DeviceGone,
    /// The platform has no DVB API.
    Unsupported(String),
    /// The frontend is open elsewhere (`EBUSY`): another process, or another adapter of this
    /// config. The reason says which when it is known.
    Busy(String),
    /// The config does not name exactly one present frontend (a `device_path` of a multi-tuner
    /// card without a way to tell its adapters apart). Nothing changes until the config or the
    /// hardware does.
    Config(String),
    /// Anything else, with a readable reason.
    Other(String),
}

impl Failure {
    /// Classifies an I/O error.
    #[must_use]
    pub fn of(err: &io::Error) -> Self {
        if is_device_gone(err) {
            Self::DeviceGone
        } else if err.raw_os_error() == Some(libc::EBUSY) {
            Self::Busy(BUSY_ELSEWHERE.to_owned())
        } else if err.kind() == io::ErrorKind::Unsupported {
            Self::Unsupported(err.to_string())
        } else {
            Self::Other(crate::detect::access_message(err))
        }
    }

    fn reason(&self) -> String {
        match self {
            Self::DeviceGone => "device lost".to_owned(),
            Self::Unsupported(m) | Self::Busy(m) | Self::Config(m) | Self::Other(m) => m.clone(),
        }
    }
}

/// The reason of [`Failure::Busy`] when the holder is not another adapter of this config.
pub const BUSY_ELSEWHERE: &str =
    "the device is in use by another process (EBUSY); stop it or pick another tuner";

/// Something the outside world hears about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineEvent {
    /// Lock acquired.
    Lock,
    /// Lock lost.
    LockLost,
    /// A retune (full SEC sequence and tune) starts.
    Retune {
        /// Why.
        reason: String,
    },
    /// The adapter closes everything and opens again.
    Restart {
        /// Why.
        reason: String,
    },
    /// The card vanished.
    DeviceLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Closed; open at `deadline`.
    Closed,
    /// Open; a tune is due now.
    NeedTune,
    /// Tuned; waiting for lock.
    Tuning,
    /// Locked.
    Locked,
    /// Lock was lost at `lost_since`; the frontend searches by itself.
    LockLost,
    /// Waiting until `deadline`, then retune.
    Backoff,
    /// Close the device now, then open at `deadline`.
    Closing,
}

/// The state machine. See the [module documentation](self).
#[derive(Debug)]
pub struct Machine {
    timing: Timing,
    phase: Phase,
    state: AdapterState,
    error: Option<String>,
    /// When the timer of the phase fires (`Closed`, `Backoff`, `Closing`: reopen time).
    deadline: Duration,
    next_poll: Duration,
    tune_started: Duration,
    lock_since: Option<Duration>,
    lost_since: Option<Duration>,
    first_tune: bool,
    opened: bool,
    failed_tunes: u32,
    backoff_level: usize,
    no_device_level: usize,
    /// Unicable repeats of the current tune so far.
    unicable_tries: u32,
    /// State of the generator for the Unicable retry delay.
    rng: u64,
    /// Whether the last open failed because the device was missing (no restart counted for
    /// each further attempt).
    missing: bool,
    retunes: u64,
    restarts: u64,
    changed: bool,
    events: Vec<MachineEvent>,
}

impl Machine {
    /// A machine that opens the device at `now`.
    #[must_use]
    pub fn new(timing: Timing, now: Duration) -> Self {
        Self {
            timing,
            phase: Phase::Closed,
            state: AdapterState::Tuning,
            error: None,
            deadline: now,
            next_poll: now,
            tune_started: now,
            lock_since: None,
            lost_since: None,
            first_tune: true,
            opened: false,
            failed_tunes: 0,
            backoff_level: 0,
            no_device_level: 0,
            unicable_tries: 0,
            rng: 0x2545_F491_4F6C_DD1D,
            missing: false,
            retunes: 0,
            restarts: 0,
            changed: true,
            events: Vec::new(),
        }
    }

    /// Seeds the generator of the Unicable retry delay (tests use a fixed seed; the adapter
    /// uses the clock, so two tuners on one cable do not retry in step).
    pub fn seed(&mut self, seed: u64) {
        self.rng = seed;
    }

    /// The timers.
    #[must_use]
    pub fn timing(&self) -> &Timing {
        &self.timing
    }

    /// Replaces the timers (a config change); running timers keep their deadline.
    pub fn set_timing(&mut self, timing: Timing) {
        self.timing = timing;
    }

    /// The state for the API.
    #[must_use]
    pub fn state(&self) -> AdapterState {
        self.state
    }

    /// The reason of an `error` or `no_device` state.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether the device is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.opened
    }

    /// Whether the frontend is locked.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.phase == Phase::Locked
    }

    /// Retunes so far (the first tune after an open is not one).
    #[must_use]
    pub fn retunes(&self) -> u64 {
        self.retunes
    }

    /// Restarts so far (close everything and open again).
    #[must_use]
    pub fn restarts(&self) -> u64 {
        self.restarts
    }

    /// Whether state, error or counters changed since the last call.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// The events since the last call.
    pub fn take_events(&mut self) -> Vec<MachineEvent> {
        std::mem::take(&mut self.events)
    }

    fn set_state(&mut self, state: AdapterState, error: Option<String>) {
        if self.state != state || self.error != error {
            self.state = state;
            self.error = error;
            self.changed = true;
        }
    }

    fn event(&mut self, event: MachineEvent) {
        self.changed = true;
        self.events.push(event);
    }

    fn step(levels: &[Duration], level: &mut usize) -> Duration {
        let wait = levels
            .get(*level)
            .or(levels.last())
            .copied()
            .unwrap_or(Duration::from_secs(1));
        *level = (*level + 1).min(levels.len().saturating_sub(1));
        wait
    }

    fn backoff(&mut self) -> Duration {
        Self::step(&self.timing.backoff, &mut self.backoff_level)
    }

    /// What to do at `now`.
    #[must_use]
    pub fn next(&self, now: Duration) -> Action {
        match self.phase {
            Phase::Closed | Phase::Backoff if now < self.deadline => Action::Wait(self.deadline),
            Phase::Closed => Action::Open,
            Phase::Backoff | Phase::NeedTune => Action::Tune {
                first_tune: self.first_tune,
            },
            Phase::Closing => Action::Close,
            Phase::Tuning | Phase::LockLost | Phase::Locked if now < self.next_poll => {
                Action::Wait(self.next_poll)
            }
            Phase::Tuning => Action::ReadStatus { signal: false },
            Phase::Locked | Phase::LockLost => Action::ReadStatus { signal: true },
        }
    }

    /// The device was opened.
    pub fn on_opened(&mut self, _now: Duration) {
        self.opened = true;
        self.first_tune = true;
        self.missing = false;
        self.no_device_level = 0;
        self.phase = Phase::NeedTune;
        self.set_state(AdapterState::Tuning, None);
    }

    /// Opening failed.
    pub fn on_open_failed(&mut self, now: Duration, failure: &Failure) {
        self.opened = false;
        self.phase = Phase::Closed;
        match failure {
            Failure::DeviceGone => {
                self.missing = true;
                self.deadline =
                    now + Self::step(&self.timing.no_device_backoff, &mut self.no_device_level);
                self.set_state(AdapterState::NoDevice, Some("device not found".to_owned()));
            }
            Failure::Unsupported(m) => {
                // Nothing will change: try again rarely.
                self.deadline = now + self.timing.backoff.last().copied().unwrap_or_default();
                self.set_state(AdapterState::Error, Some(m.clone()));
            }
            Failure::Busy(m) | Failure::Config(m) => {
                // Someone else holds the frontend, or the config names none: it frees up or
                // gets fixed on a human time scale, so back off like for a missing card
                // instead of knocking every second.
                self.deadline =
                    now + Self::step(&self.timing.no_device_backoff, &mut self.no_device_level);
                self.set_state(AdapterState::Error, Some(m.clone()));
            }
            Failure::Other(m) => {
                self.deadline = now + self.backoff();
                self.set_state(AdapterState::Error, Some(m.clone()));
            }
        }
    }

    /// The SEC sequence ran and the tune was started (the second step of [`Action::Tune`]).
    pub fn on_tuned(&mut self, now: Duration) {
        if self.phase == Phase::Backoff || self.phase == Phase::NeedTune {
            self.first_tune = false;
            self.phase = Phase::Tuning;
            self.tune_started = now;
            self.lock_since = None;
            self.lost_since = None;
            self.next_poll = now + self.timing.tuning_poll;
            if self.state != AdapterState::NoLock {
                self.set_state(AdapterState::Tuning, None);
            }
        }
    }

    /// A status read.
    pub fn on_status(&mut self, now: Duration, lock: bool) {
        match self.phase {
            Phase::Tuning => {
                let waited = now.saturating_sub(self.tune_started);
                if lock {
                    self.locked(now);
                } else if self.unicable_tries < self.timing.unicable_retries
                    && waited >= self.timing.unicable_window.min(self.timing.lock_timeout)
                {
                    // No lock on a shared cable: our command may have collided with another
                    // tuner's. Send it again after a random delay (not a failed tune yet).
                    self.unicable_tries += 1;
                    self.phase = Phase::Backoff;
                    self.deadline = now
                        + crate::unicable::retry_delay(&mut self.rng, self.timing.unicable_unit);
                } else if waited >= self.timing.lock_timeout {
                    self.failed_tunes += 1;
                    self.set_state(AdapterState::NoLock, Some("no lock".to_owned()));
                    if self.failed_tunes >= self.timing.max_failed_tunes {
                        let reason = format!("no lock after {} tunes", self.failed_tunes);
                        self.restart_with_backoff(now, reason);
                    } else {
                        self.enter_backoff(now);
                    }
                } else {
                    self.next_poll = now + self.timing.tuning_poll;
                }
            }
            Phase::Locked => {
                if lock {
                    if self
                        .lock_since
                        .is_some_and(|t| now.saturating_sub(t) >= self.timing.stable_lock)
                    {
                        self.backoff_level = 0;
                    }
                    self.next_poll = now + self.timing.locked_poll;
                } else {
                    self.phase = Phase::LockLost;
                    self.lost_since = Some(now);
                    self.lock_since = None;
                    self.next_poll = now + self.timing.tuning_poll;
                    self.event(MachineEvent::LockLost);
                    self.set_state(AdapterState::NoLock, Some("lock lost".to_owned()));
                }
            }
            Phase::LockLost => {
                if lock {
                    self.locked(now);
                } else if self
                    .lost_since
                    .is_some_and(|t| now.saturating_sub(t) >= self.timing.relock_grace)
                {
                    self.enter_backoff(now);
                } else {
                    self.next_poll = now + self.timing.tuning_poll;
                }
            }
            Phase::Closed | Phase::NeedTune | Phase::Backoff | Phase::Closing => {}
        }
    }

    fn locked(&mut self, now: Duration) {
        self.phase = Phase::Locked;
        self.lock_since = Some(now);
        self.lost_since = None;
        self.failed_tunes = 0;
        self.unicable_tries = 0;
        self.next_poll = now + self.timing.locked_poll;
        self.event(MachineEvent::Lock);
        self.set_state(AdapterState::Locked, None);
    }

    /// Waits a backoff step, then retunes with the full SEC sequence.
    fn enter_backoff(&mut self, now: Duration) {
        self.phase = Phase::Backoff;
        self.deadline = now + self.backoff();
    }

    /// The tune in [`Action::Tune`] is about to run after a backoff: count it as a retune.
    /// Called by the control thread when it acts on that action, so the event carries why.
    pub fn on_retune_started(&mut self) {
        if self.phase == Phase::Backoff {
            let reason = if self.lost_since.is_some() {
                "lock lost"
            } else {
                "no lock"
            };
            self.retunes += 1;
            self.event(MachineEvent::Retune {
                reason: reason.to_owned(),
            });
        }
    }

    /// A device call failed (SEC, tune, status, signal, filters, DVR).
    pub fn on_failure(&mut self, now: Duration, failure: &Failure) {
        if !self.opened {
            return;
        }
        match failure {
            Failure::DeviceGone => {
                self.event(MachineEvent::DeviceLost);
                self.restarts += 1;
                self.event(MachineEvent::Restart {
                    reason: failure.reason(),
                });
                self.phase = Phase::Closing;
                self.deadline = now;
                self.missing = true;
                self.set_state(AdapterState::NoDevice, Some(failure.reason()));
            }
            Failure::Unsupported(_) | Failure::Busy(_) | Failure::Config(_) | Failure::Other(_) => {
                // The state shows why until the device is open again (a refused tune of a
                // SAT>IP server, an ioctl error).
                self.set_state(AdapterState::Error, Some(failure.reason()));
                self.restart_with_backoff(now, failure.reason());
            }
        }
    }

    fn restart_with_backoff(&mut self, now: Duration, reason: String) {
        let wait = self.backoff();
        self.restart_at(now + wait, reason);
    }

    fn restart_at(&mut self, at: Duration, reason: String) {
        self.restarts += 1;
        self.failed_tunes = 0;
        self.event(MachineEvent::Restart { reason });
        self.phase = Phase::Closing;
        self.deadline = at;
    }

    /// The device was closed after [`Action::Close`].
    pub fn on_closed(&mut self, now: Duration) {
        self.opened = false;
        self.lock_since = None;
        self.lost_since = None;
        self.phase = Phase::Closed;
        self.deadline = self.deadline.max(now);
        if self.missing {
            // The card is gone: wait for it like for a missing card.
            self.deadline =
                now + Self::step(&self.timing.no_device_backoff, &mut self.no_device_level);
        } else if self.state == AdapterState::Locked {
            self.set_state(AdapterState::Tuning, None);
        }
    }

    /// The tuning changed (config): retune at once, with the full SEC sequence.
    pub fn retune(&mut self, _now: Duration, reason: &str) {
        self.backoff_level = 0;
        self.failed_tunes = 0;
        self.unicable_tries = 0;
        if !self.opened {
            // The next open tunes with the new settings anyway.
            return;
        }
        if matches!(self.phase, Phase::Closing) {
            return;
        }
        self.retunes += 1;
        self.event(MachineEvent::Retune {
            reason: reason.to_owned(),
        });
        self.phase = Phase::NeedTune;
        self.lost_since = None;
        self.set_state(AdapterState::Tuning, None);
    }

    /// Close and open again at once (API, config change of the device handling).
    pub fn restart(&mut self, now: Duration, reason: &str) {
        self.backoff_level = 0;
        if !self.opened {
            // Not open: just try to open now.
            self.phase = Phase::Closed;
            self.deadline = now;
            self.no_device_level = 0;
            return;
        }
        self.restart_at(now, reason.to_owned());
    }

    /// The watchdog saw no DVR data for [`Timing::no_data_restart`] while locked.
    pub fn no_data(&mut self, now: Duration) {
        if self.phase == Phase::Locked {
            self.restart_with_backoff(now, "no data".to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    /// Timing in milliseconds: lock timeout 100, grace 50, polls 10/100, backoff 10..300.
    fn timing() -> Timing {
        Timing {
            lock_timeout: ms(100),
            relock_grace: ms(50),
            no_data_restart: ms(100),
            tuning_poll: ms(10),
            locked_poll: ms(100),
            backoff: [10, 20, 50, 100, 300].map(ms).to_vec(),
            no_device_backoff: [50, 100, 200, 400, 600].map(ms).to_vec(),
            stable_lock: ms(600),
            max_failed_tunes: 3,
            unicable_retries: 0,
            unicable_window: ms(30),
            unicable_unit: ms(1000),
        }
    }

    /// Opens and tunes at `t`; returns the time after the tune.
    fn open_and_tune(m: &mut Machine, t: Duration) -> Duration {
        assert_eq!(m.next(t), Action::Open);
        m.on_opened(t);
        assert!(matches!(m.next(t), Action::Tune { .. }));
        m.on_retune_started();
        m.on_tuned(t);
        t
    }

    #[test]
    fn configured_seconds_become_timers() {
        let adapter: Adapter = serde_json::from_str(
            r#"{ "id": "a", "tune": { "system": "dvbt", "frequency_mhz": 474 },
                 "lock_timeout_s": 7, "relock_grace_s": 3, "no_data_restart_s": 12 }"#,
        )
        .unwrap();
        let t = Timing::from_adapter(&adapter, Duration::from_secs(1));
        assert_eq!(t.lock_timeout, Duration::from_secs(7));
        assert_eq!(t.relock_grace, Duration::from_secs(3));
        assert_eq!(t.no_data_restart, Duration::from_secs(12));
        assert_eq!(t.tuning_poll, ms(100));
        assert_eq!(t.locked_poll, Duration::from_secs(1));
        assert_eq!(
            t.backoff,
            [1, 2, 5, 10, 30].map(Duration::from_secs).to_vec()
        );
        assert_eq!(
            t.no_device_backoff,
            [5, 10, 20, 40, 60].map(Duration::from_secs).to_vec()
        );
        let fast = Timing::from_adapter(&adapter, ms(10));
        assert_eq!(fast.lock_timeout, ms(70));
        assert_eq!(fast.tuning_poll, ms(1));
    }

    #[test]
    fn first_tune_polls_every_tenth_until_lock() {
        let mut m = Machine::new(timing(), ms(0));
        assert_eq!(m.next(ms(0)), Action::Open);
        m.on_opened(ms(0));
        assert_eq!(m.next(ms(0)), Action::Tune { first_tune: true });
        m.on_retune_started();
        m.on_tuned(ms(0));
        assert_eq!(m.retunes(), 0, "the first tune is no retune");
        assert_eq!(m.state(), AdapterState::Tuning);
        assert_eq!(m.next(ms(5)), Action::Wait(ms(10)));
        assert_eq!(m.next(ms(10)), Action::ReadStatus { signal: false });
        m.on_status(ms(10), false);
        assert_eq!(m.next(ms(10)), Action::Wait(ms(20)));
        m.on_status(ms(20), true);
        assert_eq!(m.state(), AdapterState::Locked);
        assert_eq!(m.take_events(), [MachineEvent::Lock]);
        // Locked: status and signal once per locked poll.
        assert_eq!(m.next(ms(50)), Action::Wait(ms(120)));
        assert_eq!(m.next(ms(120)), Action::ReadStatus { signal: true });
    }

    #[test]
    fn a_lock_timeout_backs_off_and_three_failures_restart() {
        let mut m = Machine::new(timing(), ms(0));
        let mut t = open_and_tune(&mut m, ms(0));
        let mut waits = Vec::new();
        for round in 1..=3 {
            // Within the lock timeout the machine keeps polling.
            let tuned = t;
            for _ in 0..9 {
                t += ms(10);
                m.on_status(t, false);
                assert_eq!(m.next(t), Action::Wait(t + ms(10)), "round {round}");
            }
            t = tuned + ms(100);
            m.on_status(t, false);
            assert_eq!(m.state(), AdapterState::NoLock);
            if round < 3 {
                let Action::Wait(until) = m.next(t) else {
                    panic!("backoff expected");
                };
                waits.push(until - t);
                t = until;
                assert_eq!(m.next(t), Action::Tune { first_tune: false });
                m.on_retune_started();
                m.on_tuned(t);
            }
        }
        assert_eq!(waits, [ms(10), ms(20)], "backoff 1, 2 units");
        assert_eq!(m.retunes(), 2);
        // The third failure restarts the adapter: close, wait the next backoff step, open.
        assert_eq!(m.next(t), Action::Close);
        let events = m.take_events();
        assert!(events.contains(&MachineEvent::Restart {
            reason: "no lock after 3 tunes".to_owned()
        }));
        assert_eq!(m.restarts(), 1);
        m.on_closed(t);
        assert_eq!(m.next(t), Action::Wait(t + ms(50)));
        assert_eq!(m.next(t + ms(50)), Action::Open);
        m.on_opened(t + ms(50));
        assert_eq!(m.next(t + ms(50)), Action::Tune { first_tune: true });
    }

    #[test]
    fn lock_loss_waits_the_grace_then_retunes() {
        let mut m = Machine::new(timing(), ms(0));
        let t = open_and_tune(&mut m, ms(0));
        m.on_status(t + ms(10), true);
        m.take_events();
        // Lost at 110 ms; still lost at 150: within the grace of 50 ms.
        m.on_status(ms(110), false);
        assert_eq!(m.take_events(), [MachineEvent::LockLost]);
        assert_eq!(m.state(), AdapterState::NoLock);
        assert_eq!(m.next(ms(110)), Action::Wait(ms(120)));
        m.on_status(ms(150), false);
        assert_eq!(m.next(ms(150)), Action::Wait(ms(160)));
        // Grace over: backoff (10 ms), then a full retune.
        m.on_status(ms(160), false);
        assert_eq!(m.next(ms(160)), Action::Wait(ms(170)));
        assert_eq!(m.next(ms(170)), Action::Tune { first_tune: false });
        m.on_retune_started();
        assert_eq!(
            m.take_events(),
            [MachineEvent::Retune {
                reason: "lock lost".to_owned()
            }]
        );
        assert_eq!(m.retunes(), 1);
    }

    #[test]
    fn lock_that_returns_within_the_grace_needs_no_retune() {
        let mut m = Machine::new(timing(), ms(0));
        open_and_tune(&mut m, ms(0));
        m.on_status(ms(10), true);
        m.on_status(ms(110), false);
        m.on_status(ms(130), true);
        assert_eq!(m.state(), AdapterState::Locked);
        assert_eq!(
            m.take_events(),
            [
                MachineEvent::Lock,
                MachineEvent::LockLost,
                MachineEvent::Lock
            ]
        );
        assert_eq!(m.retunes(), 0);
    }

    #[test]
    fn a_vanished_card_waits_for_it_and_recovers() {
        let mut m = Machine::new(timing(), ms(0));
        open_and_tune(&mut m, ms(0));
        m.on_status(ms(10), true);
        m.take_events();
        m.on_failure(ms(100), &Failure::DeviceGone);
        assert_eq!(m.state(), AdapterState::NoDevice);
        assert_eq!(m.next(ms(100)), Action::Close);
        let events = m.take_events();
        assert_eq!(events[0], MachineEvent::DeviceLost);
        assert!(matches!(events[1], MachineEvent::Restart { .. }));
        m.on_closed(ms(100));
        // 50 ms, then 100 ms between attempts while it stays away.
        assert_eq!(m.next(ms(100)), Action::Wait(ms(150)));
        m.on_open_failed(ms(150), &Failure::DeviceGone);
        assert_eq!(m.next(ms(150)), Action::Wait(ms(250)));
        assert_eq!(m.restarts(), 1, "waiting for the card is one restart");
        m.on_opened(ms(250));
        assert_eq!(m.state(), AdapterState::Tuning);
        assert_eq!(m.next(ms(250)), Action::Tune { first_tune: true });
    }

    #[test]
    fn a_missing_card_at_start_is_no_device() {
        let mut m = Machine::new(timing(), ms(0));
        m.on_open_failed(ms(0), &Failure::DeviceGone);
        assert_eq!(m.state(), AdapterState::NoDevice);
        assert_eq!(m.next(ms(0)), Action::Wait(ms(50)));
        m.on_open_failed(ms(50), &Failure::DeviceGone);
        m.on_open_failed(ms(150), &Failure::DeviceGone);
        m.on_open_failed(ms(350), &Failure::DeviceGone);
        m.on_open_failed(ms(750), &Failure::DeviceGone);
        m.on_open_failed(ms(1350), &Failure::DeviceGone);
        // Capped at the last step.
        assert_eq!(m.next(ms(1350)), Action::Wait(ms(1950)));
        assert_eq!(m.restarts(), 0);
    }

    #[test]
    fn other_open_errors_are_errors_with_their_reason() {
        let mut m = Machine::new(timing(), ms(0));
        let failure = Failure::of(&io::Error::from_raw_os_error(libc::EACCES));
        m.on_open_failed(ms(0), &failure);
        assert_eq!(m.state(), AdapterState::Error);
        assert_eq!(m.error(), Some(crate::detect::ACCESS_HINT));
        let unsupported = Failure::of(&io::Error::new(
            io::ErrorKind::Unsupported,
            crate::backend::REQUIRES_LINUX,
        ));
        m.on_open_failed(ms(0), &unsupported);
        assert_eq!(m.error(), Some("DVB requires Linux"));
    }

    #[test]
    fn an_ioctl_error_restarts_after_a_backoff() {
        let mut m = Machine::new(timing(), ms(0));
        open_and_tune(&mut m, ms(0));
        m.on_failure(ms(30), &Failure::Other("EIO".to_owned()));
        assert_eq!(m.next(ms(30)), Action::Close);
        m.on_closed(ms(30));
        assert_eq!(m.next(ms(30)), Action::Wait(ms(40)));
        assert_eq!(m.restarts(), 1);
    }

    #[test]
    fn a_config_retune_is_immediate_and_keeps_the_device_open() {
        let mut m = Machine::new(timing(), ms(0));
        open_and_tune(&mut m, ms(0));
        m.on_status(ms(10), true);
        m.take_events();
        m.retune(ms(20), "config changed");
        assert_eq!(m.next(ms(20)), Action::Tune { first_tune: false });
        assert!(m.is_open());
        assert_eq!(m.retunes(), 1);
        assert_eq!(
            m.take_events(),
            [MachineEvent::Retune {
                reason: "config changed".to_owned()
            }]
        );
    }

    #[test]
    fn the_watchdog_restarts_only_a_locked_adapter() {
        let mut m = Machine::new(timing(), ms(0));
        open_and_tune(&mut m, ms(0));
        m.no_data(ms(5));
        assert_eq!(m.restarts(), 0, "not locked yet");
        m.on_status(ms(10), true);
        m.no_data(ms(200));
        assert_eq!(m.restarts(), 1);
        assert_eq!(m.next(ms(200)), Action::Close);
    }

    #[test]
    fn long_lock_resets_the_backoff() {
        let mut m = Machine::new(timing(), ms(0));
        let mut t = open_and_tune(&mut m, ms(0));
        // Two failed tunes raise the backoff.
        for _ in 0..2 {
            t += ms(100);
            m.on_status(t, false);
            let Action::Wait(until) = m.next(t) else {
                panic!()
            };
            t = until;
            m.on_retune_started();
            m.on_tuned(t);
        }
        // Lock for longer than the stable time, then lose it.
        m.on_status(t + ms(10), true);
        m.on_status(t + ms(700), true);
        m.on_status(t + ms(800), false);
        m.on_status(t + ms(860), false);
        // Back at the first step.
        assert_eq!(m.next(t + ms(860)), Action::Wait(t + ms(870)));
    }

    #[test]
    fn an_api_restart_reopens_at_once() {
        let mut m = Machine::new(timing(), ms(0));
        open_and_tune(&mut m, ms(0));
        m.restart(ms(40), "requested");
        assert_eq!(m.next(ms(40)), Action::Close);
        m.on_closed(ms(40));
        assert_eq!(m.next(ms(40)), Action::Open);
        // While closed and waiting for a missing card, a restart tries now.
        m.on_open_failed(ms(40), &Failure::DeviceGone);
        m.restart(ms(41), "requested");
        assert_eq!(m.next(ms(41)), Action::Open);
    }

    /// A Unicable machine: repeats after 30 ms without lock, delays in units of 1 ms * 1000/1000.
    fn unicable_machine(seed: u64) -> Machine {
        let mut m = Machine::new(
            Timing {
                unicable_retries: 5,
                lock_timeout: ms(2000),
                unicable_unit: ms(1000),
                ..timing()
            },
            ms(0),
        );
        m.seed(seed);
        m
    }

    #[test]
    fn unicable_repeats_the_tune_after_a_random_delay_without_counting_a_failure() {
        let mut delays = Vec::new();
        for _ in 0..2 {
            let mut m = unicable_machine(7);
            let mut t = open_and_tune(&mut m, ms(0));
            let mut run = Vec::new();
            for _ in 0..5 {
                // The window passes without lock.
                t += ms(30);
                m.on_status(t, false);
                assert_eq!(m.state(), AdapterState::Tuning, "no failure yet");
                let Action::Wait(until) = m.next(t) else {
                    panic!("a delay is expected");
                };
                let delay = until - t;
                assert!((ms(50)..=ms(500)).contains(&delay), "{delay:?}");
                run.push(delay);
                t = until;
                assert_eq!(m.next(t), Action::Tune { first_tune: false });
                m.on_retune_started();
                m.on_tuned(t);
            }
            assert_eq!(m.retunes(), 5);
            // The sixth try gets the full lock timeout, then the normal failure handling.
            t += ms(30);
            m.on_status(t, false);
            assert_eq!(m.state(), AdapterState::Tuning);
            m.on_status(t + ms(2000), false);
            assert_eq!(m.state(), AdapterState::NoLock);
            delays.push(run);
        }
        assert_eq!(delays[0], delays[1], "the same seed gives the same delays");
        assert!(delays[0].windows(2).any(|w| w[0] != w[1]), "and they vary");
    }

    #[test]
    fn unicable_lock_resets_the_repeat_count_and_other_adapters_never_repeat() {
        let mut m = unicable_machine(1);
        let mut t = open_and_tune(&mut m, ms(0));
        t += ms(30);
        m.on_status(t, false);
        let Action::Wait(until) = m.next(t) else {
            panic!("a delay is expected");
        };
        t = until;
        m.on_retune_started();
        m.on_tuned(t);
        m.on_status(t + ms(5), true);
        assert_eq!(m.state(), AdapterState::Locked);
        assert_eq!(m.unicable_tries, 0);

        // Without Unicable the window means nothing: no lock within 30 ms just keeps polling.
        let mut plain = Machine::new(timing(), ms(0));
        let t = open_and_tune(&mut plain, ms(0));
        plain.on_status(t + ms(30), false);
        assert_eq!(plain.next(t + ms(30)), Action::Wait(t + ms(40)));
    }
}
