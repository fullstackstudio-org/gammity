//! The playout buffer inside a stream: the handle that outlives restarts of the stream task,
//! and the state of one run of the task.
//!
//! [`AlignHandle`] is made by the wiring for a stream with `align` and kept for as long as the
//! stream is configured: the configuration and the schedule come in through it, the
//! [`AlignStatus`] goes out through it. It also keeps the [`Playout`] while the stream task
//! restarts, so a restart costs no refill of the delay: the next run takes the buffer over and
//! drops only what became overdue in between.
//!
//! [`AlignRun`] is what the stream task holds while it runs: the buffer, the timeline ledger
//! (source PTS of the output) and the input on air, which sets the floor and the maximum (a
//! stable input already holds its own delay; the buffer adds only what alignment still needs).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::sync::watch;
use tokio::time::Instant;

use super::budget::AlignBudget;
use super::facts::{AlignState, Facts};
use super::playout::{MIN_FLOOR, OutKey, Playout, PlayoutSettings};
use super::schedule::{PTS_WRAP, Schedule, pts_diff};

/// The task wakes at most once per this long to play what is due.
pub const PACE_QUANTUM: Duration = Duration::from_millis(4);
/// The status is published at most this often.
const STATUS_EVERY: Duration = Duration::from_millis(250);
/// Ledger entries kept while no keyframe reads them.
const MAX_LEDGER: usize = 64;
/// How long a buffer that starts without a plan waits for it before it plays with its floor
/// (measured on restarts: the plan came 2 to 4 s after the first GOP; see
/// `docs/alignment.md`).
pub const START_HOLD: Duration = Duration::from_secs(8);

/// The alignment settings of a stream, resolved by the wiring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignConfig {
    /// The smallest delay of this server (`align.min_s`).
    pub min: Duration,
    /// The largest delay of this server (`align.max_s`); never exceeded.
    pub max: Duration,
    /// Bit-rate cap that bounds the memory (`align.max_bitrate_mbps`).
    pub max_bitrate_bps: u64,
    /// Within this of the plan the stream counts as aligned (`align.tolerance_ms`).
    pub tolerance: Duration,
    /// Limit of the servo (`align.slew_ppm`).
    pub slew_ppm: u32,
    /// The buffer of every input with stable mode, by input id: that input holds it already.
    pub stable: HashMap<String, StableHold>,
    /// For `gammity` inputs: the nodes and groups each pulls from, by input id.
    pub fed_from: HashMap<String, Vec<String>>,
    /// Nothing to align with (no cluster, or no other server): the state is `alone`.
    pub alone: bool,
    /// The memory budget all aligned streams of the server share (`settings.align.memory_mb`);
    /// `None`: no cap.
    pub budget: Option<AlignBudget>,
    /// The inputs whose lag the buffer allows for, by id (`align.cover_backups`: every enabled
    /// input); empty: none.
    pub covered: Vec<String>,
}

/// What a stable input holds itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StableHold {
    /// Its delay (`stable.delay_s`).
    pub delay: Duration,
    /// The most it holds while it catches up (`stable.max_delay_s`).
    pub max: Duration,
}

impl AlignConfig {
    /// The buffer settings while input `input` is on air: its stable delay is part of the
    /// floor, and the most it may hold is taken from the maximum, so the two buffers together
    /// never hold more than `max`.
    #[must_use]
    pub fn settings_for(&self, input: Option<&str>) -> PlayoutSettings {
        let stable = input
            .and_then(|i| self.stable.get(i))
            .copied()
            .unwrap_or_default();
        let floor = self.min.saturating_sub(stable.delay).max(MIN_FLOOR);
        let max = self.max.saturating_sub(stable.max).max(floor);
        PlayoutSettings::new(
            floor,
            max,
            self.max_bitrate_bps,
            self.tolerance,
            self.slew_ppm,
        )
        // Alone, no plan ever comes: nothing to wait for.
        .with_start_hold(if self.alone {
            Duration::ZERO
        } else {
            START_HOLD
        })
    }

    /// The stable delay of input `input` (zero without stable mode).
    #[must_use]
    pub fn stable_delay(&self, input: Option<&str>) -> Duration {
        input
            .and_then(|i| self.stable.get(i))
            .map(|s| s.delay)
            .unwrap_or_default()
    }
}

/// What an aligned stream reports (the `align` block of the API).
#[derive(Debug, Clone, Default)]
pub struct AlignStatus {
    /// The facts of the buffer.
    pub facts: Facts,
    /// The input on air.
    pub input: Option<String>,
    /// The delay the input on air holds itself (stable mode); it adds to the buffer's.
    pub stable_delay: Duration,
    /// For a `gammity` input on air: the nodes and groups it pulls from.
    pub fed_from: Vec<String>,
}

#[derive(Debug)]
struct Shared {
    config: watch::Sender<AlignConfig>,
    schedule: watch::Sender<Option<Schedule>>,
    status: ArcSwap<AlignStatus>,
    /// The buffer between two runs of the stream task.
    playout: Mutex<Option<Playout>>,
}

/// See the module documentation. Cheap to clone; all clones are the same stream.
#[derive(Debug, Clone)]
pub struct AlignHandle(Arc<Shared>);

impl AlignHandle {
    /// A handle for a stream with these settings.
    #[must_use]
    pub fn new(config: AlignConfig) -> Self {
        let state = if config.alone {
            AlignState::Alone
        } else {
            AlignState::NoPlan
        };
        let status = AlignStatus {
            facts: Facts {
                state,
                ..Facts::default()
            },
            ..AlignStatus::default()
        };
        Self(Arc::new(Shared {
            config: watch::Sender::new(config),
            schedule: watch::Sender::new(None),
            status: ArcSwap::from_pointee(status),
            playout: Mutex::new(None),
        }))
    }

    /// New settings; a running stream applies them from its next GOP on.
    pub fn set_config(&self, config: AlignConfig) {
        self.0.config.send_if_modified(|c| {
            let changed = *c != config;
            *c = config;
            changed
        });
    }

    /// The settings in force.
    #[must_use]
    pub fn config(&self) -> AlignConfig {
        self.0.config.borrow().clone()
    }

    /// A new plan (or none).
    pub fn set_schedule(&self, schedule: Option<Schedule>) {
        self.0.schedule.send_if_modified(|s| {
            let changed = *s != schedule;
            *s = schedule;
            changed
        });
    }

    /// The plan in force.
    #[must_use]
    pub fn schedule(&self) -> Option<Schedule> {
        *self.0.schedule.borrow()
    }

    /// The last status the stream published.
    #[must_use]
    pub fn status(&self) -> Arc<AlignStatus> {
        self.0.status.load_full()
    }

    /// Whether two handles are the same stream's.
    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Drops the buffer a stopped run left (an on-demand stream that stopped for lack of
    /// viewers): its next run starts empty instead of playing content from before the stop.
    pub fn discard_buffer(&self) {
        *self
            .0
            .playout
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The state of one run of the stream task: takes over the buffer of the previous run.
    pub(crate) fn run(&self, now: Instant) -> AlignRun {
        let mut config_rx = self.0.config.subscribe();
        let mut schedule_rx = self.0.schedule.subscribe();
        let config = config_rx.borrow_and_update().clone();
        let schedule = *schedule_rx.borrow_and_update();
        let settings = config.settings_for(None);
        let carried = self
            .0
            .playout
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut playout = match carried {
            Some(mut p) => {
                p.skip_overdue(now);
                p
            }
            None => Playout::new(settings, now),
        };
        playout.set_settings(settings);
        playout.set_budget(config.budget.as_ref());
        playout.set_covered(&config.covered);
        playout.set_schedule(schedule);
        // A new run starts its input anew.
        playout.input_switched();
        AlignRun {
            handle: self.clone(),
            playout: Some(playout),
            config_rx,
            schedule_rx,
            config,
            input: None,
            ledger: VecDeque::new(),
            offset: 0,
            pcr_ledger: VecDeque::new(),
            pcr_offset: 0,
            last_wake: now,
            published: None,
        }
    }
}

/// The alignment state of one run of a stream task; see the module documentation.
#[derive(Debug)]
pub(crate) struct AlignRun {
    handle: AlignHandle,
    /// Always `Some` while the run lives; handed back to the handle when it ends.
    playout: Option<Playout>,
    config_rx: watch::Receiver<AlignConfig>,
    schedule_rx: watch::Receiver<Option<Schedule>>,
    config: AlignConfig,
    input: Option<String>,
    /// `(output PTS, offset)` from the timeline stage, in stream order; `None`: from the next
    /// keyframe on (a new pipeline without a timeline stage).
    ledger: VecDeque<(Option<u64>, i64)>,
    /// The offset in force for the keyframes read so far.
    offset: i64,
    /// `(output PCR, PCR offset)` from the timeline stage, in stream order (27 MHz); `None`:
    /// from the next grid packet on (a new pipeline).
    pcr_ledger: VecDeque<(Option<u64>, i64)>,
    /// The PCR offset in force for the grid packets read so far.
    pcr_offset: i64,
    last_wake: Instant,
    published: Option<Instant>,
}

impl Drop for AlignRun {
    fn drop(&mut self) {
        // A run that ends in a panic may leave the buffer half updated: the next run starts
        // with an empty one rather than inherit it.
        if std::thread::panicking() {
            self.playout = None;
            return;
        }
        if let Some(p) = self.playout.take() {
            *self
                .handle
                .0
                .playout
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(p);
        }
    }
}

impl AlignRun {
    fn playout(&mut self) -> &mut Playout {
        // Only `drop` takes it.
        self.playout.get_or_insert_with(|| {
            Playout::new(
                PlayoutSettings::new(MIN_FLOOR, MIN_FLOOR, 1, Duration::ZERO, 0),
                Instant::now(),
            )
        })
    }

    /// The largest delay of this server (`align.max_s`).
    pub(crate) fn max(&self) -> Duration {
        self.config.max
    }

    /// Ledger entries of the timeline stage, in stream order: the PTS ledger and the PCR
    /// ledger.
    pub(crate) fn ledger(&mut self, entries: &mut Vec<(u64, i64)>, pcr: &mut Vec<(u64, i64)>) {
        for (pts, offset) in entries.drain(..) {
            self.ledger.push_back((Some(pts), offset));
        }
        for (at, offset) in pcr.drain(..) {
            self.pcr_ledger.push_back((Some(at), offset));
        }
        self.trim_ledger();
    }

    /// Another input went on air (`input`: its id, `None`: the same one again): content that
    /// goes back after this is the overlap of an input that lags, not a jump of the source
    /// timeline.
    pub(crate) fn input_switched(&mut self, input: Option<&str>) {
        let playout = self.playout();
        playout.input_switched();
        if input.is_some() {
            playout.set_input(input);
        }
    }

    /// The pipeline was replaced: from the next keyframe on the offset is zero until the new
    /// timeline stage (if any) says otherwise.
    pub(crate) fn pipeline_replaced(&mut self) {
        self.ledger.push_back((None, 0));
        self.pcr_ledger.push_back((None, 0));
        self.trim_ledger();
    }

    fn trim_ledger(&mut self) {
        while self.ledger.len() > MAX_LEDGER {
            if let Some((_, offset)) = self.ledger.pop_front() {
                self.offset = offset;
            }
        }
        while self.pcr_ledger.len() > MAX_LEDGER {
            if let Some((_, offset)) = self.pcr_ledger.pop_front() {
                self.pcr_offset = offset;
            }
        }
    }

    /// Takes packets the stages produced at `now`.
    pub(crate) fn push(&mut self, data: &[u8], now: Instant) {
        let Self {
            playout,
            ledger,
            offset,
            pcr_ledger,
            pcr_offset,
            ..
        } = self;
        let Some(playout) = playout.as_mut() else {
            return;
        };
        let mut source_offset = |key: OutKey| match key {
            OutKey::Pts(pts) => follow(ledger, offset, |k| pts_diff(pts, k) < 0),
            OutKey::Pcr(pcr) => follow(pcr_ledger, pcr_offset, |k| pcr_diff(pcr, k) < 0),
        };
        playout.push(data, now, &mut source_offset);
    }

    /// When the task must wake up to play (at most once per [`PACE_QUANTUM`]).
    pub(crate) fn next_wake(&self) -> Option<Instant> {
        let due = self.playout.as_ref()?.next_due()?;
        Some(due.max(self.last_wake + PACE_QUANTUM))
    }

    /// Plays what is due at `now`.
    pub(crate) fn play(&mut self, now: Instant, emit: impl FnMut(&[u8])) {
        self.last_wake = now;
        self.playout().play(now, emit);
    }

    /// Follows the settings, the plan and the input on air; publishes the status.
    pub(crate) fn poll(&mut self, now: Instant, input: Option<&str>) {
        let mut settings_changed = false;
        if self.config_rx.has_changed().unwrap_or(false) {
            self.config = self.config_rx.borrow_and_update().clone();
            settings_changed = true;
            let budget = self.config.budget.clone();
            self.playout().set_budget(budget.as_ref());
            let covered = self.config.covered.clone();
            self.playout().set_covered(&covered);
        }
        if self.input.as_deref() != input {
            self.input = input.map(str::to_owned);
            self.playout().set_input(input);
            settings_changed = true;
        }
        if settings_changed {
            let settings = self.config.settings_for(self.input.as_deref());
            self.playout().set_settings(settings);
        }
        if self.schedule_rx.has_changed().unwrap_or(false) {
            let schedule = *self.schedule_rx.borrow_and_update();
            self.playout().set_schedule(schedule);
        }
        if self
            .published
            .is_none_or(|t| now.saturating_duration_since(t) >= STATUS_EVERY)
        {
            self.published = Some(now);
            self.publish();
        }
    }

    fn publish(&mut self) {
        let mut facts = self.playout().facts();
        let input = self.input.clone();
        if self.config.alone && facts.state == AlignState::NoPlan {
            facts.state = AlignState::Alone;
        }
        let fed_from = input
            .as_deref()
            .and_then(|i| self.config.fed_from.get(i))
            .cloned()
            .unwrap_or_default();
        let status = AlignStatus {
            facts,
            stable_delay: self.config.stable_delay(input.as_deref()),
            input,
            fed_from,
        };
        self.handle.0.status.store(Arc::new(status));
    }
}

/// The offset in force at a key: takes every ledger entry not after it (`before(k)`: the key
/// lies before the entry at `k`).
fn follow(
    ledger: &mut VecDeque<(Option<u64>, i64)>,
    offset: &mut i64,
    before: impl Fn(u64) -> bool,
) -> i64 {
    while let Some(&(at, off)) = ledger.front() {
        match at {
            Some(k) if before(k) => break,
            _ => {
                *offset = off;
                ledger.pop_front();
            }
        }
    }
    *offset
}

/// `a - b` for 27 MHz PCR values (2^33 * 300 wrap), the short way around.
fn pcr_diff(a: u64, b: u64) -> i64 {
    let wrap = PTS_WRAP * 300;
    let d = (a + wrap - b % wrap) % wrap;
    if d >= wrap / 2 {
        d as i64 - wrap as i64
    } else {
        d as i64
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn handle() -> AlignHandle {
        AlignHandle::new(AlignConfig {
            min: Duration::from_secs(2),
            max: Duration::from_secs(30),
            max_bitrate_bps: 20_000_000,
            tolerance: Duration::from_millis(250),
            slew_ppm: 200,
            stable: HashMap::new(),
            fed_from: HashMap::new(),
            alone: true,
            budget: None,
            covered: Vec::new(),
        })
    }

    fn carried(h: &AlignHandle) -> bool {
        h.0.playout
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    #[test]
    fn a_stable_input_takes_what_it_may_hold_from_the_maximum() {
        let mut config = handle().config();
        config.stable.insert(
            "s".to_owned(),
            StableHold {
                delay: Duration::from_secs(10),
                max: Duration::from_secs(20),
            },
        );
        let on_stable = config.settings_for(Some("s"));
        assert_eq!(on_stable.floor, MIN_FLOOR);
        // 30 s in all: the stable buffer may grow to 20 s, so 10 s are left.
        assert_eq!(on_stable.max, Duration::from_secs(10));
        assert_eq!(config.stable_delay(Some("s")), Duration::from_secs(10));
        let other = config.settings_for(Some("x"));
        assert_eq!(
            (other.floor, other.max),
            (Duration::from_secs(2), Duration::from_secs(30))
        );
    }

    #[test]
    fn a_run_that_ends_hands_its_buffer_back() {
        let h = handle();
        drop(h.run(Instant::now()));
        assert!(carried(&h));
    }

    #[test]
    fn a_discarded_buffer_is_not_taken_over() {
        let h = handle();
        drop(h.run(Instant::now()));
        h.discard_buffer();
        assert!(!carried(&h));
    }

    #[test]
    fn a_run_that_panics_discards_its_buffer() {
        let h = handle();
        let run = h.run(Instant::now());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _run = run;
            panic!("stage bug");
        }));
        assert!(result.is_err());
        assert!(!carried(&h));
        // The next run starts with a fresh buffer.
        drop(h.run(Instant::now()));
        assert!(carried(&h));
    }

    #[test]
    fn the_pcr_ledger_is_read_by_output_pcr_across_its_wrap() {
        let wrap = PTS_WRAP * 300;
        let mut ledger: VecDeque<(Option<u64>, i64)> = VecDeque::new();
        let mut offset = 0;
        // From the output PCR just before the wrap on, the offset is 5; after a new pipeline,
        // zero.
        ledger.push_back((Some(wrap - 1000), 5));
        ledger.push_back((Some(2000), 9));
        let at = |pcr: u64| move |k: u64| pcr_diff(pcr, k) < 0;
        assert_eq!(follow(&mut ledger, &mut offset, at(wrap - 2000)), 0);
        assert_eq!(follow(&mut ledger, &mut offset, at(wrap - 1000)), 5);
        assert_eq!(follow(&mut ledger, &mut offset, at(500)), 5);
        assert_eq!(follow(&mut ledger, &mut offset, at(2000)), 9);
        ledger.push_back((None, 0));
        assert_eq!(follow(&mut ledger, &mut offset, at(1)), 0);
        assert_eq!(pcr_diff(10, wrap - 10), 20);
        assert_eq!(pcr_diff(wrap - 10, 10), -20);
    }
}
