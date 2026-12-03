//! [`BackupController`]: the failover state machine of one stream.
//!
//! The controller decides which input is active and which inputs run. It is pure: it does no
//! I/O, never reads a clock and never sleeps. The stream task feeds it the health conditions
//! of the running inputs ([`BackupController::report`]) and the current time, calls
//! [`BackupController::tick`] and then applies the decision: start or stop inputs
//! ([`BackupController::wants_running`]) and move the pipeline to
//! [`BackupController::active`]. Tests drive it with a fake clock.
//!
//! # Rules (mode `active`)
//!
//! - Every input has a priority (1 = highest); ties are broken by the position in the list.
//! - An input is *unhealthy* while one of the `fail_on` conditions holds. During the first
//!   `initial_delay` after it was started it does not count as unhealthy yet.
//! - Failover: when the active input has been unhealthy for `down_after` without a break, the
//!   stream switches to the healthy input with the highest priority.
//! - Standby inputs with the same or a lower priority than the active one only run when needed:
//!   once the active input has been unhealthy for `start_delay` (or always with
//!   `warm_standby`). For `no_data` this counts from the moment its data stopped
//!   ([`BackupController::report_stall`]), also while the `no_data` window has not declared it
//!   failed yet, so the backup is warm by the time a network input with a long window fails
//!   over. Inputs with a strictly higher priority than the active one keep running,
//!   so their health is known for the return.
//! - Return: only to an input with a strictly higher priority than the active one, after it has
//!   been healthy for `return_after` without a break. Inputs with the same priority never switch
//!   back by themselves.
//! - All failed: when the active input is down and every other input is unhealthy too,
//!   `keep_last` stays on the active input; `stop` deactivates the stream until an input
//!   recovers.
//!
//! - Degraded warm-up (opt-in, `warm_on_degraded`, off by default): when the active input is
//!   running but degraded (continuity errors, or its bitrate fell below a share of its recent
//!   average: `low_bitrate`), the standby inputs are started already (`preparing`), whether or
//!   not those conditions are in `fail_on`. If
//!   the active input then fails, the target is warm and the switch is seamless; if it
//!   recovers, the standby inputs stop again `warm_grace` after the last degraded moment.
//!
//! - Maintenance ([`BackupController::set_avoided`]): an input whose source is in maintenance
//!   (the cluster node it pulls from) is *avoided*. While the active input is avoided, the
//!   first input in priority order that is not avoided and not failing is started, and once it
//!   has been healthy for [`MAINTENANCE_SETTLE`] the stream switches to it
//!   ([`SwitchReason::Maintenance`]): make-before-break, the old input stays on air until then
//!   and stops after the switch. Avoided inputs are no failover or return target while another
//!   input can serve, and only run while needed (the active one, or every input when the
//!   active one fails). Without such an input the stream stays where it is. An avoided input
//!   that is no longer avoided is an ordinary input again (the usual return rules apply).
//!
//! Mode `passive` fails over to the next input in priority order (after the last comes the
//! first) and stops the previous one; it never returns by itself. Mode `disabled` never switches
//! by itself. A manual selection ([`BackupController::set_manual`]) overrides every mode until
//! it is cleared.
//!
//! # External layer
//!
//! Systems outside the controller (hooks) steer it through two kinds of state, set by the stream
//! task from the [`BackupHandle`](crate::stream::BackupHandle) and never awaited: both carry an
//! end time and lapse through [`tick`](BackupController::tick), so a source that stops talking
//! always decays to the automatic rules. Precedence, highest first: the manual selection, a
//! timed override, the preference, the automatic rules (maintenance included).
//!
//! - Preference ([`BackupController::set_preference`]): `prefer` is the input on air while it
//!   is healthy: it runs, and once it has been healthy for [`EXTERNAL_SETTLE`] the stream moves
//!   to it ([`SwitchReason::Advice`]); while it is on air and not failing, no automatic return
//!   takes the stream elsewhere. When it fails, the normal failover runs as if there were no
//!   preference. The `avoid` inputs are treated like inputs in maintenance (they combine with
//!   [`BackupController::set_avoided`]): used only when nothing else is healthy, and the
//!   stream moves off them make-before-break. A preferred input that is avoided (either way)
//!   is not preferred. It applies in every mode.
//! - Timed override ([`BackupController::set_override`]): from `from` until `until` the stream
//!   is on the named input ([`SwitchReason::Override`]), whatever the mode and the automatic
//!   rules say. The input runs from the moment the override is set, so it is warm at `from`.
//!   If it is unhealthy at `from` (past its initial delay), or unhealthy for `down_after`
//!   during the override, the override ends. When it ends (time, failure, cleared), the stream
//!   goes back ([`SwitchReason::OverrideEnd`]) to the preferred input if that is healthy, else
//!   the input that was on air before if it is healthy, else the best healthy input, else the
//!   input that was on air before; then the automatic rules continue.

use std::collections::BTreeSet;
use std::fmt;
use std::time::{Duration, Instant};

/// How long the input a stream moves to for maintenance must be healthy before the switch.
pub const MAINTENANCE_SETTLE: Duration = Duration::from_secs(2);

/// How long the input a preference moves the stream to must be healthy before the switch.
pub const EXTERNAL_SETTLE: Duration = Duration::from_secs(2);

/// How the active input is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackupMode {
    /// Priority failover with automatic return to a strictly higher priority.
    #[default]
    Active,
    /// Cycle to the next input on failure; no automatic return.
    Passive,
    /// Manual switching only.
    Disabled,
}

impl BackupMode {
    /// Stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Passive => "passive",
            Self::Disabled => "disabled",
        }
    }
}

/// What happens when every input has failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AllFailed {
    /// Stay on the active input.
    #[default]
    KeepLast,
    /// Deactivate the stream (no output) until an input recovers.
    Stop,
}

/// Which conditions make an input unhealthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailOn {
    /// No data (no packets or no elementary-stream data).
    pub no_data: bool,
    /// No PAT/PMT for the selected program.
    pub no_psi: bool,
    /// The input is scrambled.
    pub scrambled: bool,
    /// Continuity errors above the threshold.
    pub cc_errors: bool,
    /// Bitrate below a share of the recent average ([`LowBitrate`]).
    pub low_bitrate: bool,
}

impl Default for FailOn {
    /// `no_data` and `no_psi`, like the config default.
    fn default() -> Self {
        Self {
            no_data: true,
            no_psi: true,
            scrambled: false,
            cc_errors: false,
            low_bitrate: false,
        }
    }
}

/// When an input counts as `low_bitrate`: its bitrate over the last second stayed below
/// `percent` % of its average over the last half minute for `after`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LowBitrate {
    /// Share of the recent average, in percent.
    pub percent: u8,
    /// How long the bitrate must stay below it.
    pub after: Duration,
}

impl Default for LowBitrate {
    fn default() -> Self {
        Self {
            percent: 50,
            after: Duration::from_secs(3),
        }
    }
}

/// How a switch is made (see [`crate::stream::splice`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchTiming {
    /// The target must deliver data for this long before it may go on air.
    pub settle: Duration,
    /// A switch happens at the latest this long after it was decided, also when the target
    /// never delivered a keyframe.
    pub max_wait: Duration,
}

impl Default for SwitchTiming {
    fn default() -> Self {
        Self {
            settle: Duration::from_millis(300),
            max_wait: Duration::from_secs(10),
        }
    }
}

/// The failover settings in force for one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupPolicy {
    /// How the active input is chosen.
    pub mode: BackupMode,
    /// How long the active input must be unhealthy before the stream fails over.
    pub down_after: Duration,
    /// How long a higher priority input must be healthy before the stream returns to it.
    pub return_after: Duration,
    /// Grace after an input starts; `None` uses the per-input default ([`InputDesc`]).
    pub initial_delay: Option<Duration>,
    /// How long without data counts as `no_data`; `None` uses the per-input default
    /// (`InputSlotSpec::no_data_after`).
    pub no_data_after: Option<Duration>,
    /// How long the active input must be unhealthy before standby inputs are started.
    pub start_delay: Duration,
    /// Behaviour when every input has failed.
    pub on_all_failed: AllFailed,
    /// Keep every input running.
    pub warm_standby: bool,
    /// Conditions that make an input unhealthy.
    pub fail_on: FailOn,
    /// Start the standby inputs while the active input is degraded.
    pub warm_on_degraded: bool,
    /// How long standby inputs started for a degraded input keep running after it recovered.
    pub warm_grace: Duration,
    /// The `low_bitrate` condition.
    pub low_bitrate: LowBitrate,
    /// Readiness and the cap of a switch.
    pub switch: SwitchTiming,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            mode: BackupMode::Active,
            down_after: Duration::from_secs(5),
            return_after: Duration::from_secs(10),
            initial_delay: None,
            no_data_after: None,
            start_delay: Duration::from_secs(5),
            on_all_failed: AllFailed::KeepLast,
            warm_standby: false,
            fail_on: FailOn::default(),
            warm_on_degraded: false,
            warm_grace: Duration::from_secs(10),
            low_bitrate: LowBitrate::default(),
            switch: SwitchTiming::default(),
        }
    }
}

/// Health conditions of one running input, as measured by its analyzer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Conditions {
    /// No packets, or no elementary-stream data, recently.
    pub no_data: bool,
    /// PAT or the PMT of the selected program is not known.
    pub no_psi: bool,
    /// Scrambled packets in the last window.
    pub scrambled: bool,
    /// Continuity errors above the threshold.
    pub cc_errors: bool,
    /// Bitrate below a share of the recent average.
    pub low_bitrate: bool,
}

impl Conditions {
    /// What is assumed of a running input that has not been measured yet.
    pub const UNKNOWN: Self = Self {
        no_data: true,
        no_psi: true,
        scrambled: false,
        cc_errors: false,
        low_bitrate: false,
    };

    /// Degraded but not necessarily failed: continuity errors or a low bitrate.
    pub fn degraded(&self) -> bool {
        self.cc_errors || self.low_bitrate
    }

    /// The first condition that holds and is in `fail_on`.
    pub fn cause(&self, fail_on: FailOn) -> Option<Cause> {
        if fail_on.no_data && self.no_data {
            Some(Cause::NoData)
        } else if fail_on.no_psi && self.no_psi {
            Some(Cause::NoPsi)
        } else if fail_on.scrambled && self.scrambled {
            Some(Cause::Scrambled)
        } else if fail_on.cc_errors && self.cc_errors {
            Some(Cause::CcErrors)
        } else if fail_on.low_bitrate && self.low_bitrate {
            Some(Cause::LowBitrate)
        } else {
            None
        }
    }
}

/// Why an input is unhealthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// No data.
    NoData,
    /// No PAT/PMT for the program.
    NoPsi,
    /// Scrambled.
    Scrambled,
    /// Too many continuity errors.
    CcErrors,
    /// Bitrate far below its recent average.
    LowBitrate,
}

impl Cause {
    /// Stable lowercase name (the config's `fail_on` value).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoData => "no_data",
            Self::NoPsi => "no_psi",
            Self::Scrambled => "scrambled",
            Self::CcErrors => "cc_errors",
            Self::LowBitrate => "low_bitrate",
        }
    }
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Static description of one input of the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputDesc {
    /// Priority, 1 = highest.
    pub priority: u32,
    /// Default grace after the input starts (depends on the input type).
    pub initial_delay: Duration,
}

/// Health of one input as the controller sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// Not running.
    Stopped,
    /// Running, failing, but still within its initial delay.
    Starting,
    /// Running and none of the `fail_on` conditions holds.
    Healthy,
    /// Running and failing.
    Unhealthy(Cause),
}

impl Health {
    /// Stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Healthy => "healthy",
            Self::Unhealthy(_) => "unhealthy",
        }
    }
}

/// Why the active input changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchReason {
    /// The stream started on this input.
    Start,
    /// The active input was unhealthy for `down_after`.
    Failover(Cause),
    /// A higher priority input was healthy for `return_after`.
    Return,
    /// Selected by hand.
    Manual,
    /// An input recovered after the stream had stopped (`on_all_failed: stop`).
    Recovered,
    /// The source of the active input went into maintenance; the stream moved to the next
    /// input make-before-break.
    Maintenance,
    /// An external preference ([`BackupController::set_preference`]): the stream moved to the
    /// preferred input, or off an input the preference avoids.
    Advice,
    /// A timed override began ([`BackupController::set_override`]).
    Override,
    /// A timed override ended; the stream went back.
    OverrideEnd,
}

impl fmt::Display for SwitchReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start => f.write_str("stream started"),
            Self::Failover(c) => write!(f, "failover: active input unavailable ({c})"),
            Self::Return => f.write_str("return to a higher priority input"),
            Self::Manual => f.write_str("manual switch"),
            Self::Recovered => f.write_str("an input recovered after all inputs had failed"),
            Self::Maintenance => {
                f.write_str("maintenance: the source of the input is in maintenance")
            }
            Self::Advice => f.write_str("external input preference"),
            Self::Override => f.write_str("timed override"),
            Self::OverrideEnd => f.write_str("end of timed override"),
        }
    }
}

/// Something the controller did or noticed; the stream task logs it and publishes it as a
/// `stream.event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupEvent {
    /// The active input changed.
    Switch {
        /// The previous active input.
        from: Option<usize>,
        /// The new active input.
        to: usize,
        /// Why.
        reason: SwitchReason,
    },
    /// An input became unhealthy (after its initial delay).
    InputDown {
        /// The input.
        input: usize,
        /// Why.
        cause: Cause,
    },
    /// An input became healthy.
    InputUp {
        /// The input.
        input: usize,
    },
    /// Every input has failed.
    AllFailed,
    /// The stream was deactivated because every input failed (`on_all_failed: stop`).
    Stopped {
        /// The input that was active.
        from: usize,
    },
    /// A manual selection was made (`Some`) or cleared (`None`, back to automatic).
    Manual {
        /// The selected input.
        input: Option<usize>,
    },
    /// The preference reached its end time and no longer applies.
    PreferenceLapsed,
    /// A timed override took the stream to its input.
    OverrideStart {
        /// The input of the override.
        input: usize,
    },
    /// A timed override ended or was dropped (also one that never started).
    OverrideEnd {
        /// Why.
        cause: OverrideEndCause,
    },
}

/// Why a timed override ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverrideEndCause {
    /// Its end time passed.
    Elapsed,
    /// Its input was unhealthy at the start, or failed during the override.
    Unhealthy,
    /// It was cleared.
    Cleared,
    /// Another override replaced it.
    Replaced,
    /// Its input was removed from the stream.
    InputRemoved,
}

impl OverrideEndCause {
    /// Stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Elapsed => "elapsed",
            Self::Unhealthy => "unhealthy",
            Self::Cleared => "cleared",
            Self::Replaced => "replaced",
            Self::InputRemoved => "input_removed",
        }
    }
}

impl fmt::Display for OverrideEndCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The external preference (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pref {
    prefer: Option<usize>,
    /// Per input: avoided by the preference.
    avoid: Vec<bool>,
    until: Instant,
}

/// A timed override, scheduled or in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ovr {
    input: usize,
    from: Instant,
    until: Instant,
}

/// A timed override that is on air.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Brk {
    /// The input of the override.
    input: usize,
    /// The input that was on air before.
    resume: Option<usize>,
}

/// The preference in a [`BackupSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreferenceState {
    /// The preferred input.
    pub prefer: Option<usize>,
    /// The avoided inputs, in index order.
    pub avoid: Vec<usize>,
    /// When it lapses.
    pub until: Instant,
    /// The preferred input is on air.
    pub on_air: bool,
}

/// The timed override in a [`BackupSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverrideState {
    /// Its input.
    pub input: usize,
    /// When it starts.
    pub from: Instant,
    /// When it ends.
    pub until: Instant,
    /// It is in force (the stream is on its input).
    pub on_air: bool,
}

#[derive(Debug, Clone)]
struct Slot {
    desc: InputDesc,
    running: bool,
    started: Option<Instant>,
    cond: Option<Conditions>,
    bad_since: Option<Instant>,
    good_since: Option<Instant>,
    /// Since when the input delivers no data (stalled), as far as known.
    stalled_since: Option<Instant>,
    /// Last health reported through an event (`InputDown`/`InputUp`).
    reported: Option<bool>,
}

/// Plain copy of the controller state, for the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSnapshot {
    /// Mode in force.
    pub mode: BackupMode,
    /// Manually selected input, if any.
    pub manual: Option<usize>,
    /// The active input (`None` before the start or after `on_all_failed: stop`).
    pub active: Option<usize>,
    /// Every input has failed.
    pub all_failed: bool,
    /// Standby inputs were started because the active input is unhealthy (or its data stalled).
    pub preparing: bool,
    /// The input the stream moves to because its active input is avoided (maintenance).
    pub maintenance_target: Option<usize>,
    /// The external preference, while it applies.
    pub preference: Option<PreferenceState>,
    /// The timed override, scheduled or in force.
    pub timed_override: Option<OverrideState>,
    /// Per input.
    pub inputs: Vec<InputState>,
}

/// State of one input in a [`BackupSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputState {
    /// Priority, 1 = highest.
    pub priority: u32,
    /// The input should run.
    pub running: bool,
    /// Health.
    pub health: Health,
    /// How long the input has been in its current health (healthy or unhealthy), if known.
    pub since: Option<Duration>,
    /// The input is avoided (its source is in maintenance).
    pub avoided: bool,
}

/// The failover state machine; see the module docs.
#[derive(Debug, Clone)]
pub struct BackupController {
    slots: Vec<Slot>,
    /// Indices sorted by (priority, position).
    order: Vec<usize>,
    policy: BackupPolicy,
    active: Option<usize>,
    manual: Option<usize>,
    started: bool,
    all_failed: bool,
    /// Passive failovers in a row without the active input becoming healthy in between; a full
    /// round of them means every input failed.
    quiet_failovers: usize,
    preparing: bool,
    /// Standby inputs run because the active input was degraded, until then.
    warm_until: Option<Instant>,
    /// Per input: avoided because its source is in maintenance.
    avoided: Vec<bool>,
    /// The input started to take over from an avoided active input.
    maint_target: Option<usize>,
    /// The inputs that run for the move off an avoided active input: every candidate up to
    /// the target, so a candidate that failed keeps running (and is passed over) instead of
    /// being started again.
    maint_run: Vec<usize>,
    /// The external preference.
    pref: Option<Pref>,
    /// The timed override, scheduled or in force.
    ovr: Option<Ovr>,
    /// The timed override on air.
    brk: Option<Brk>,
    events: Vec<BackupEvent>,
}

impl BackupController {
    /// Creates a controller for `inputs` (in config order). Nothing runs until the first
    /// [`tick`](Self::tick).
    pub fn new(inputs: &[InputDesc], policy: BackupPolicy) -> Self {
        let slots: Vec<Slot> = inputs
            .iter()
            .map(|&desc| Slot {
                desc,
                running: false,
                started: None,
                cond: None,
                bad_since: None,
                good_since: None,
                stalled_since: None,
                reported: None,
            })
            .collect();
        let mut order: Vec<usize> = (0..slots.len()).collect();
        order.sort_by_key(|&i| (slots[i].desc.priority, i));
        Self {
            slots,
            order,
            policy,
            active: None,
            manual: None,
            started: false,
            all_failed: false,
            quiet_failovers: 0,
            preparing: false,
            warm_until: None,
            avoided: vec![false; inputs.len()],
            maint_target: None,
            maint_run: Vec::new(),
            pref: None,
            ovr: None,
            brk: None,
            events: Vec::new(),
        }
    }

    /// Replaces the inputs while the controller runs: a config change that adds, removes or
    /// changes inputs other than the active one. `kept[j]` is the former index of new input
    /// `j` when it is the same input (its state, timers and health stay), `None` for an input
    /// that is new or changed (it starts fresh, stopped). The active and the manually selected
    /// input follow their new index; a manual selection whose input is gone ends. Priorities
    /// come from `inputs` (a new priority takes effect at the next [`tick`](Self::tick)).
    ///
    /// Returns false, and changes nothing, when the active input is not kept: that change
    /// needs a new controller (the stream task restarts).
    #[must_use]
    pub fn reconcile(&mut self, inputs: &[InputDesc], kept: &[Option<usize>]) -> bool {
        debug_assert_eq!(inputs.len(), kept.len());
        let remap = |old: usize| kept.iter().position(|k| *k == Some(old));
        let active = match self.active {
            Some(a) => match remap(a) {
                Some(n) => Some(n),
                None => return false,
            },
            None => None,
        };
        let slots: Vec<Slot> = inputs
            .iter()
            .zip(kept)
            .map(|(&desc, k)| match k.and_then(|o| self.slots.get(o)) {
                Some(old) => Slot {
                    desc,
                    ..old.clone()
                },
                None => Slot {
                    desc,
                    running: false,
                    started: None,
                    cond: None,
                    bad_since: None,
                    good_since: None,
                    stalled_since: None,
                    reported: None,
                },
            })
            .collect();
        let manual = self.manual.and_then(remap);
        if self.manual.is_some() && manual.is_none() {
            self.events.push(BackupEvent::Manual { input: None });
        }
        // Pending events name inputs by index: renumber them, drop those of a removed input.
        let events = std::mem::take(&mut self.events);
        self.events = events
            .into_iter()
            .filter_map(|e| {
                Some(match e {
                    BackupEvent::Switch { from, to, reason } => BackupEvent::Switch {
                        from: from.and_then(remap),
                        to: remap(to)?,
                        reason,
                    },
                    BackupEvent::InputDown { input, cause } => BackupEvent::InputDown {
                        input: remap(input)?,
                        cause,
                    },
                    BackupEvent::InputUp { input } => BackupEvent::InputUp {
                        input: remap(input)?,
                    },
                    BackupEvent::Stopped { from } => BackupEvent::Stopped { from: remap(from)? },
                    BackupEvent::Manual { input } => BackupEvent::Manual {
                        input: input.and_then(remap),
                    },
                    BackupEvent::AllFailed => BackupEvent::AllFailed,
                    BackupEvent::PreferenceLapsed => BackupEvent::PreferenceLapsed,
                    BackupEvent::OverrideStart { input } => BackupEvent::OverrideStart {
                        input: remap(input)?,
                    },
                    BackupEvent::OverrideEnd { cause } => BackupEvent::OverrideEnd { cause },
                })
            })
            .collect();
        let mut order: Vec<usize> = (0..slots.len()).collect();
        order.sort_by_key(|&i| (slots[i].desc.priority, i));
        self.avoided = kept
            .iter()
            .map(|k| {
                k.and_then(|o| self.avoided.get(o).copied())
                    .unwrap_or(false)
            })
            .collect();
        // The external state follows its inputs; what names a removed input is dropped.
        if let Some(p) = self.pref.take() {
            let prefer = p.prefer.and_then(remap);
            let avoid: Vec<bool> = kept
                .iter()
                .map(|k| k.and_then(|o| p.avoid.get(o).copied()).unwrap_or(false))
                .collect();
            if prefer.is_some() || avoid.contains(&true) {
                self.pref = Some(Pref {
                    prefer,
                    avoid,
                    until: p.until,
                });
            }
        }
        if let Some(o) = self.ovr.take() {
            match remap(o.input) {
                Some(input) => self.ovr = Some(Ovr { input, ..o }),
                None => self.events.push(BackupEvent::OverrideEnd {
                    cause: OverrideEndCause::InputRemoved,
                }),
            }
        }
        self.brk = self.brk.and_then(|b| {
            Some(Brk {
                input: remap(b.input)?,
                resume: b.resume.and_then(remap),
            })
        });
        self.maint_target = None;
        self.maint_run.clear();
        self.slots = slots;
        self.order = order;
        self.active = active;
        self.manual = manual;
        self.quiet_failovers = self.quiet_failovers.min(self.order.len());
        true
    }

    /// True while every input has failed (and the controller keeps trying them).
    #[must_use]
    pub fn all_failed(&self) -> bool {
        self.all_failed
    }

    /// Number of inputs.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// True without inputs.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The policy in force.
    pub fn policy(&self) -> &BackupPolicy {
        &self.policy
    }

    /// Replaces the policy (live settings change). Timers keep running.
    pub fn set_policy(&mut self, policy: BackupPolicy) {
        self.policy = policy;
    }

    /// Selects an input by hand (`Some`) or returns to automatic operation (`None`). An index
    /// out of range is ignored.
    pub fn set_manual(&mut self, input: Option<usize>) {
        if input.is_some_and(|i| i >= self.slots.len()) || input == self.manual {
            return;
        }
        self.manual = input;
        self.events.push(BackupEvent::Manual { input });
    }

    /// Marks the inputs whose source is in maintenance (`avoided[i]`, missing entries count as
    /// not avoided). Takes effect at the next [`tick`](Self::tick).
    pub fn set_avoided(&mut self, avoided: &[bool]) {
        for (i, a) in self.avoided.iter_mut().enumerate() {
            *a = avoided.get(i).copied().unwrap_or(false);
        }
    }

    /// Whether input `i` is avoided.
    pub fn avoided(&self, i: usize) -> bool {
        self.avoided.get(i).copied().unwrap_or(false)
    }

    /// Whether input `i` is avoided, by maintenance or by the preference: such an input is
    /// used only when nothing else can serve.
    fn shunned(&self, i: usize) -> bool {
        self.avoided(i)
            || self
                .pref
                .as_ref()
                .is_some_and(|p| p.avoid.get(i).copied().unwrap_or(false))
    }

    /// Sets the external preference (see the module docs): `prefer` is on air while it is
    /// healthy, `avoid` is used only when nothing else is healthy, until `until`. Replaces an
    /// earlier preference; out-of-range indices are ignored. Takes effect at the next
    /// [`tick`](Self::tick).
    pub fn set_preference(
        &mut self,
        prefer: Option<usize>,
        avoid: &BTreeSet<usize>,
        until: Instant,
    ) {
        let n = self.slots.len();
        let mut av = vec![false; n];
        for &i in avoid.iter().filter(|&&i| i < n) {
            av[i] = true;
        }
        self.pref = Some(Pref {
            prefer: prefer.filter(|&i| i < n),
            avoid: av,
            until,
        });
    }

    /// Drops the external preference.
    pub fn clear_preference(&mut self) {
        self.pref = None;
    }

    /// Schedules a timed override (see the module docs): from `from` until `until` the stream
    /// is on `input`. An override for the same input and start only moves its end; any other
    /// replaces the earlier one (an override on air stays on air until the new one starts, or
    /// ends at the next [`tick`](Self::tick) when the new one is not due yet). Ignored when
    /// `input` is out of range or `until` is not after `from`.
    pub fn set_override(&mut self, input: usize, from: Instant, until: Instant) {
        if input >= self.slots.len() || until <= from {
            return;
        }
        if let Some(o) = &mut self.ovr {
            if o.input == input && o.from == from {
                o.until = until;
                return;
            }
            self.events.push(BackupEvent::OverrideEnd {
                cause: OverrideEndCause::Replaced,
            });
        }
        self.ovr = Some(Ovr { input, from, until });
    }

    /// Ends the timed override; an override on air ends at the next [`tick`](Self::tick).
    pub fn clear_override(&mut self) {
        if self.ovr.take().is_some() {
            self.events.push(BackupEvent::OverrideEnd {
                cause: OverrideEndCause::Cleared,
            });
        }
    }

    /// The preferred input, unless it is avoided (by maintenance or the preference).
    fn pref_target(&self) -> Option<usize> {
        let p = self.pref.as_ref()?.prefer?;
        (!self.shunned(p)).then_some(p)
    }

    /// The input the stream moves to because its active input is avoided.
    pub fn maintenance_target(&self) -> Option<usize> {
        self.maint_target
    }

    /// The last measured conditions of the active input (for logs).
    pub fn active_conditions(&self) -> Option<Conditions> {
        self.active.and_then(|a| self.slots[a].cond)
    }

    /// The manual selection, if any.
    pub fn manual(&self) -> Option<usize> {
        self.manual
    }

    /// The active input.
    pub fn active(&self) -> Option<usize> {
        self.active
    }

    /// The input a switch would most likely go to while standby inputs are being prepared
    /// (`preparing`): the stream task warms it up (buffers it) so the switch can be
    /// seamless; also the input the external layer moves the stream to next (see the module
    /// docs). `None` while nothing is being prepared or under a manual selection.
    pub fn standby_target(&self, now: Instant) -> Option<usize> {
        let a = self.active?;
        if self.manual.is_none() {
            // The external layer: the input to go back to while a timed override is on air;
            // unless the active input is failing (then the failover target comes first), the
            // input of a timed override before it starts and the preferred input before the
            // move.
            if let Some(b) = self.brk {
                if let Some(r) = b.resume.filter(|&r| r != a) {
                    return Some(r);
                }
            } else if let Some(o) = self.ovr.filter(|o| o.input != a && !self.preparing) {
                return Some(o.input);
            }
            if let Some(p) = self.pref_target().filter(|&p| {
                !self.preparing
                    && p != a
                    && !matches!(self.health(p, now), Health::Unhealthy(_) | Health::Stopped)
            }) {
                return Some(p);
            }
        }
        if self.manual.is_none() && self.maint_target.is_some() {
            return self.maint_target;
        }
        if self.manual.is_some() || !self.preparing || self.slots.len() < 2 {
            return None;
        }
        match self.policy.mode {
            BackupMode::Active => self.best_healthy(Some(a), now).or_else(|| {
                self.order
                    .iter()
                    .copied()
                    .find(|&i| i != a && self.slots[i].running)
            }),
            BackupMode::Passive => {
                let n = self.order.len();
                let pos = self.order.iter().position(|&i| i == a).unwrap_or(0);
                let healthy = (1..n)
                    .map(|k| self.order[(pos + k) % n])
                    .find(|&i| self.health(i, now) == Health::Healthy);
                Some(healthy.unwrap_or_else(|| self.next_in_order(a)))
            }
            BackupMode::Disabled => None,
        }
    }

    /// Whether input `i` should run (be subscribed and analyzed).
    pub fn wants_running(&self, i: usize) -> bool {
        self.slots.get(i).is_some_and(|s| s.running)
    }

    /// Reports the measured conditions of input `i` at `now`. Reports for inputs that should
    /// not run are ignored.
    pub fn report(&mut self, i: usize, cond: Conditions, now: Instant) {
        self.report_since(i, cond, now, now);
    }

    /// Like [`report`](Self::report), with the instant the failure began when the measurement
    /// knows it (for example the last packet before `no_data`); it is used when the input was
    /// healthy until now, and never lies before the input started.
    pub fn report_since(&mut self, i: usize, cond: Conditions, since: Instant, now: Instant) {
        let fail_on = self.policy.fail_on;
        let Some(slot) = self.slots.get_mut(i) else {
            return;
        };
        if !slot.running {
            return;
        }
        slot.cond = Some(cond);
        if cond.cause(fail_on).is_some() {
            slot.good_since = None;
            let since = slot.started.map_or(since, |s| since.max(s)).min(now);
            slot.bad_since.get_or_insert(since);
        } else {
            slot.bad_since = None;
            slot.good_since.get_or_insert(now);
        }
    }

    /// Reports since when input `i` delivers no data (`None`: data flows), measured before the
    /// `no_data` window declares it failed. A stall of the active input that lasts
    /// `start_delay` starts the standby inputs, without counting as a failure. Reports for
    /// inputs that should not run are ignored.
    pub fn report_stall(&mut self, i: usize, since: Option<Instant>) {
        if let Some(slot) = self.slots.get_mut(i).filter(|s| s.running) {
            slot.stalled_since = since;
        }
    }

    /// Takes the events collected since the last call.
    pub fn take_events(&mut self) -> Vec<BackupEvent> {
        std::mem::take(&mut self.events)
    }

    /// Health of input `i` at `now`.
    pub fn health(&self, i: usize, now: Instant) -> Health {
        let Some(slot) = self.slots.get(i) else {
            return Health::Stopped;
        };
        if !slot.running {
            return Health::Stopped;
        }
        match slot
            .cond
            .unwrap_or(Conditions::UNKNOWN)
            .cause(self.policy.fail_on)
        {
            None => Health::Healthy,
            Some(cause) => {
                if self.grace_end(i).is_some_and(|end| now < end) {
                    Health::Starting
                } else {
                    Health::Unhealthy(cause)
                }
            }
        }
    }

    /// Plain copy of the state at `now`.
    pub fn snapshot(&self, now: Instant) -> BackupSnapshot {
        BackupSnapshot {
            mode: self.policy.mode,
            manual: self.manual,
            active: self.active,
            all_failed: self.all_failed,
            preparing: self.preparing,
            maintenance_target: self.maint_target,
            preference: self.pref.as_ref().map(|p| PreferenceState {
                prefer: p.prefer,
                avoid: (0..p.avoid.len()).filter(|&i| p.avoid[i]).collect(),
                until: p.until,
                on_air: p.prefer.is_some() && p.prefer == self.active,
            }),
            timed_override: self.ovr.map(|o| OverrideState {
                input: o.input,
                from: o.from,
                until: o.until,
                on_air: self.brk.is_some_and(|b| b.input == o.input)
                    && self.active == Some(o.input),
            }),
            inputs: (0..self.slots.len())
                .map(|i| {
                    let health = self.health(i, now);
                    InputState {
                        priority: self.slots[i].desc.priority,
                        running: self.slots[i].running,
                        health,
                        since: match health {
                            Health::Healthy => self.up_for(i, now),
                            Health::Unhealthy(_) => self.down_for(i, now),
                            _ => None,
                        },
                        avoided: self.avoided(i),
                    }
                })
                .collect(),
        }
    }

    /// Evaluates the rules at `now`: may switch the active input and start or stop inputs.
    pub fn tick(&mut self, now: Instant) {
        if self.slots.is_empty() {
            return;
        }
        if !self.started {
            self.started = true;
            let (first, reason) = match self.manual {
                Some(m) => (m, SwitchReason::Manual),
                None => (self.order[0], SwitchReason::Start),
            };
            self.switch(first, reason);
        }
        self.health_events(now);
        self.lapse_external(now);
        if let Some(m) = self.manual {
            // The operator took over: a timed override on air is theirs now.
            self.brk = None;
            self.preparing = false;
            self.maint_target = None;
            self.maint_run.clear();
            if self.active != Some(m) {
                self.switch(m, SwitchReason::Manual);
            }
        } else if self.tick_override(now) {
            self.preparing = false;
            self.maint_target = None;
            self.maint_run.clear();
        } else if !self.tick_preference(now) && !self.tick_maintenance(now) {
            match self.policy.mode {
                BackupMode::Active => self.tick_active(now),
                BackupMode::Passive => self.tick_passive(now),
                BackupMode::Disabled => self.preparing = false,
            }
        }
        self.apply_running(now);
    }

    /// Drops the preference and the timed override whose end time passed.
    fn lapse_external(&mut self, now: Instant) {
        if self.pref.as_ref().is_some_and(|p| now >= p.until) {
            self.pref = None;
            self.events.push(BackupEvent::PreferenceLapsed);
        }
        if self.ovr.is_some_and(|o| now >= o.until) {
            self.ovr = None;
            self.events.push(BackupEvent::OverrideEnd {
                cause: OverrideEndCause::Elapsed,
            });
        }
    }

    /// The timed override (see the module docs). Returns true when it decided this tick (the
    /// automatic rules are skipped).
    fn tick_override(&mut self, now: Instant) -> bool {
        let Some(t) = self.ovr.filter(|o| now >= o.from).map(|o| o.input) else {
            // Nothing due: an override still on air ends.
            return self.end_break(now);
        };
        if self.brk.is_some_and(|b| b.input == t) {
            if self
                .down_for(t, now)
                .is_some_and(|d| d >= self.policy.down_after)
            {
                self.ovr = None;
                self.events.push(BackupEvent::OverrideEnd {
                    cause: OverrideEndCause::Unhealthy,
                });
                return self.end_break(now);
            }
            if self.active != Some(t) && self.health(t, now) == Health::Healthy {
                self.switch(t, SwitchReason::Override);
            }
            return true;
        }
        match self.health(t, now) {
            Health::Healthy => {
                let resume = self.brk.map_or(self.active, |b| b.resume);
                self.brk = Some(Brk { input: t, resume });
                self.events.push(BackupEvent::OverrideStart { input: t });
                if self.active != Some(t) {
                    self.switch(t, SwitchReason::Override);
                }
                true
            }
            Health::Unhealthy(_) => {
                self.ovr = None;
                self.events.push(BackupEvent::OverrideEnd {
                    cause: OverrideEndCause::Unhealthy,
                });
                self.end_break(now)
            }
            // Not ready yet: wait for it; an earlier override on air stays on air meanwhile.
            Health::Starting | Health::Stopped => self.brk.is_some(),
        }
    }

    /// Ends the timed override on air, if any: goes back (see the module docs). Returns true
    /// when it switched.
    fn end_break(&mut self, now: Instant) -> bool {
        let Some(b) = self.brk.take() else {
            return false;
        };
        let on = self.active;
        let healthy = |i: usize| self.health(i, now) == Health::Healthy;
        let back = self
            .pref_target()
            .filter(|&p| Some(p) != on && healthy(p))
            .or_else(|| b.resume.filter(|&r| healthy(r)))
            .or_else(|| self.best_healthy(on, now))
            .or(b.resume);
        match back {
            Some(i) if on != Some(i) => {
                self.switch(i, SwitchReason::OverrideEnd);
                true
            }
            _ => false,
        }
    }

    /// Moves the stream to the preferred input once it has been healthy for
    /// [`EXTERNAL_SETTLE`]. Returns true when it switched.
    fn tick_preference(&mut self, now: Instant) -> bool {
        let Some(p) = self.pref_target() else {
            return false;
        };
        if self.active == Some(p) || self.up_for(p, now).is_none_or(|u| u < EXTERNAL_SETTLE) {
            return false;
        }
        self.switch(p, SwitchReason::Advice);
        true
    }

    fn priority(&self, i: usize) -> u32 {
        self.slots[i].desc.priority
    }

    /// End of the initial delay of input `i` (`None` when it does not run).
    fn grace_end(&self, i: usize) -> Option<Instant> {
        let slot = &self.slots[i];
        let delay = self.policy.initial_delay.unwrap_or(slot.desc.initial_delay);
        slot.started.map(|s| s + delay)
    }

    /// How long input `i` has counted as unhealthy (initial delay excluded).
    fn down_for(&self, i: usize, now: Instant) -> Option<Duration> {
        let slot = &self.slots[i];
        if !matches!(self.health(i, now), Health::Unhealthy(_)) {
            return None;
        }
        let bad = slot.bad_since.or(slot.started)?;
        let from = self.grace_end(i).map_or(bad, |end| bad.max(end));
        Some(now.saturating_duration_since(from))
    }

    /// How long the data of input `i` has been stalled (initial delay excluded), when `no_data`
    /// is a failure condition at all.
    fn stalled_for(&self, i: usize, now: Instant) -> Option<Duration> {
        if !self.policy.fail_on.no_data {
            return None;
        }
        let since = self.slots[i].stalled_since?;
        let from = self.grace_end(i).map_or(since, |end| since.max(end));
        (now >= from).then(|| now.saturating_duration_since(from))
    }

    /// Whether the standby inputs should be prepared for active input `a`: it has been
    /// unhealthy, or its data has been stalled, for `start_delay` (at most `down_after`).
    fn needs_standby(&self, a: usize, now: Instant) -> bool {
        let prepare_after = self.policy.start_delay.min(self.policy.down_after);
        let past = |d: Option<Duration>| d.is_some_and(|d| d >= prepare_after);
        past(self.down_for(a, now)) || past(self.stalled_for(a, now))
    }

    /// How long input `i` has been healthy.
    fn up_for(&self, i: usize, now: Instant) -> Option<Duration> {
        if self.health(i, now) != Health::Healthy {
            return None;
        }
        let slot = &self.slots[i];
        Some(now.saturating_duration_since(slot.good_since.or(slot.started)?))
    }

    fn switch(&mut self, to: usize, reason: SwitchReason) {
        let from = self.active;
        self.active = Some(to);
        self.preparing = false;
        self.warm_until = None;
        self.maint_target = None;
        self.maint_run.clear();
        if !matches!(reason, SwitchReason::Return) {
            self.all_failed = false;
        }
        self.events.push(BackupEvent::Switch { from, to, reason });
    }

    fn health_events(&mut self, now: Instant) {
        for i in 0..self.slots.len() {
            let state = match self.health(i, now) {
                Health::Healthy => Some((true, None)),
                Health::Unhealthy(c) => Some((false, Some(c))),
                Health::Starting | Health::Stopped => None,
            };
            let Some((up, cause)) = state else { continue };
            if self.slots[i].reported == Some(up) {
                continue;
            }
            self.slots[i].reported = Some(up);
            self.events.push(match cause {
                None => BackupEvent::InputUp { input: i },
                Some(cause) => BackupEvent::InputDown { input: i, cause },
            });
        }
    }

    /// Whether the active input `a` keeps the standby inputs warm at `now` because it is
    /// degraded (or was, less than `warm_grace` ago).
    fn degraded_warm(&mut self, a: usize, now: Instant) -> bool {
        if !self.policy.warm_on_degraded {
            self.warm_until = None;
            return false;
        }
        let past_grace = self.grace_end(a).is_none_or(|end| now >= end);
        let degraded =
            self.slots[a].running && past_grace && self.slots[a].cond.is_some_and(|c| c.degraded());
        if degraded {
            self.warm_until = Some(now + self.policy.warm_grace);
        }
        self.warm_until.is_some_and(|until| now < until)
    }

    /// Moves the stream off an avoided active input (see the module docs): picks the input to
    /// take over and switches once it has been healthy for [`MAINTENANCE_SETTLE`]. Returns true
    /// when it switched.
    fn tick_maintenance(&mut self, now: Instant) -> bool {
        self.maint_target = None;
        self.maint_run.clear();
        let Some(a) = self.active else {
            return false;
        };
        if !self.shunned(a) {
            return false;
        }
        // The preferred input first, then priority order.
        let pref = self.pref_target();
        let candidates: Vec<usize> = pref
            .into_iter()
            .chain(self.order.iter().copied().filter(|&i| Some(i) != pref))
            .filter(|&i| i != a && !self.shunned(i))
            .collect();
        if let Some(&ready) = candidates
            .iter()
            .find(|&&i| self.up_for(i, now).is_some_and(|u| u >= MAINTENANCE_SETTLE))
        {
            let reason = if self.avoided(a) {
                SwitchReason::Maintenance
            } else {
                SwitchReason::Advice
            };
            self.switch(ready, reason);
            return true;
        }
        // The first candidate that is not failing runs (and warms up); a failing one is
        // passed over for the next but keeps running (it may recover). None at all: the
        // stream stays where it is.
        for &i in &candidates {
            self.maint_run.push(i);
            if !matches!(self.health(i, now), Health::Unhealthy(_)) {
                self.maint_target = Some(i);
                break;
            }
        }
        false
    }

    /// The healthy input with the highest priority, other than `except` (the preferred input
    /// first); an avoided input only when no other one is healthy.
    fn best_healthy(&self, except: Option<usize>, now: Instant) -> Option<usize> {
        let healthy = |i: usize| Some(i) != except && self.health(i, now) == Health::Healthy;
        if let Some(p) = self.pref_target().filter(|&p| healthy(p)) {
            return Some(p);
        }
        self.order
            .iter()
            .copied()
            .find(|&i| healthy(i) && !self.shunned(i))
            .or_else(|| self.order.iter().copied().find(|&i| healthy(i)))
    }

    /// True when every input other than `except` runs and is unhealthy.
    fn others_failed(&self, except: usize, now: Instant) -> bool {
        (0..self.slots.len())
            .filter(|&i| i != except)
            .all(|i| matches!(self.health(i, now), Health::Unhealthy(_)))
    }

    fn tick_active(&mut self, now: Instant) {
        let Some(a) = self.active else {
            // Stopped after every input failed: take the first input that recovers.
            self.preparing = true;
            if let Some(c) = self.best_healthy(None, now) {
                self.switch(c, SwitchReason::Recovered);
            }
            return;
        };
        let down = self.down_for(a, now);
        let warm = self.degraded_warm(a, now);
        self.preparing = self.needs_standby(a, now) || warm;
        if let Some(d) = down
            && d >= self.policy.down_after
        {
            let cause = match self.health(a, now) {
                Health::Unhealthy(c) => c,
                _ => Cause::NoData,
            };
            if let Some(c) = self.best_healthy(Some(a), now) {
                self.switch(c, SwitchReason::Failover(cause));
                return;
            }
            if self.others_failed(a, now) {
                if !self.all_failed {
                    self.all_failed = true;
                    self.events.push(BackupEvent::AllFailed);
                }
                if self.policy.on_all_failed == AllFailed::Stop {
                    self.active = None;
                    self.preparing = true;
                    self.events.push(BackupEvent::Stopped { from: a });
                }
            }
            return;
        }
        if down.is_none() {
            self.all_failed = false;
        }
        // The preferred input on air holds it until it has failed (`down_after`).
        if self.pref_target() == Some(a) && down.is_none_or(|d| d < self.policy.down_after) {
            return;
        }
        // Return only to a strictly higher priority, healthy for `return_after`.
        let prio = self.priority(a);
        let back = self.order.iter().copied().find(|&i| {
            self.priority(i) < prio
                && !self.shunned(i)
                && self
                    .up_for(i, now)
                    .is_some_and(|u| u >= self.policy.return_after)
        });
        if let Some(h) = back {
            self.switch(h, SwitchReason::Return);
        }
    }

    /// The input after `a` in priority order, wrapping around.
    fn next_in_order(&self, a: usize) -> usize {
        let pos = self.order.iter().position(|&i| i == a).unwrap_or(0);
        self.order[(pos + 1) % self.order.len()]
    }

    fn tick_passive(&mut self, now: Instant) {
        let Some(a) = self.active else {
            self.switch(self.order[0], SwitchReason::Recovered);
            return;
        };
        if self.health(a, now) == Health::Healthy {
            self.quiet_failovers = 0;
            self.all_failed = false;
        }
        let down = self.down_for(a, now);
        let warm = self.degraded_warm(a, now);
        self.preparing = self.needs_standby(a, now) || warm;
        if let Some(d) = down
            && d >= self.policy.down_after
        {
            let cause = match self.health(a, now) {
                Health::Unhealthy(c) => c,
                _ => Cause::NoData,
            };
            let mut next = self.next_in_order(a);
            if self.policy.warm_standby {
                // With every input running, skip the ones known to be down.
                let n = self.order.len();
                let pos = self.order.iter().position(|&i| i == a).unwrap_or(0);
                if let Some(h) = (1..n)
                    .map(|k| self.order[(pos + k) % n])
                    .find(|&i| self.health(i, now) == Health::Healthy)
                {
                    next = h;
                }
            }
            if next != a {
                let announced = self.all_failed;
                self.quiet_failovers += 1;
                self.switch(next, SwitchReason::Failover(cause));
                // A whole round without data: every input failed. Keep cycling (passive never
                // gives up), but say so once.
                if self.quiet_failovers >= self.order.len() {
                    self.all_failed = true;
                    if !announced {
                        self.events.push(BackupEvent::AllFailed);
                    }
                }
            }
        }
    }

    /// Decides which inputs run and records start times.
    fn apply_running(&mut self, now: Instant) {
        let n = self.slots.len();
        let active = self.active;
        let warm = self.policy.warm_standby;
        let mut want = vec![false; n];
        if let Some(a) = active {
            want[a] = true;
        }
        if self.manual.is_none() {
            match self.policy.mode {
                BackupMode::Active => {
                    let prio = active.map(|a| self.priority(a));
                    for (i, w) in want.iter_mut().enumerate() {
                        // An avoided input runs only when it may be needed: the active input
                        // is failing, or nothing is on air.
                        let wanted = warm || prio.is_some_and(|p| self.slots[i].desc.priority < p);
                        *w |= (wanted && !self.shunned(i)) || self.preparing || active.is_none();
                    }
                }
                BackupMode::Passive => {
                    if let Some(a) = active
                        && self.preparing
                    {
                        want[self.next_in_order(a)] = true;
                    }
                    if warm {
                        for (i, w) in want.iter_mut().enumerate() {
                            *w |= !self.shunned(i);
                        }
                    }
                }
                BackupMode::Disabled => {
                    if warm {
                        for (i, w) in want.iter_mut().enumerate() {
                            *w |= !self.shunned(i);
                        }
                    }
                }
            }
            for &i in &self.maint_run {
                want[i] = true;
            }
            // The external layer: the preferred input (to know its health), the input of a
            // timed override (warm by its start) and the input to go back to after it.
            if let Some(p) = self.pref_target() {
                want[p] = true;
            }
            if let Some(o) = self.ovr {
                want[o.input] = true;
            }
            if let Some(r) = self.brk.and_then(|b| b.resume) {
                want[r] = true;
            }
        } else if warm {
            want.fill(true);
        }
        for (slot, w) in self.slots.iter_mut().zip(want) {
            if w && !slot.running {
                slot.running = true;
                slot.started = Some(now);
                slot.cond = None;
                slot.bad_since = None;
                slot.good_since = None;
                slot.stalled_since = None;
                slot.reported = None;
            } else if !w && slot.running {
                slot.running = false;
                slot.started = None;
                slot.cond = None;
                slot.bad_since = None;
                slot.good_since = None;
                slot.stalled_since = None;
                slot.reported = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(100);

    /// A scripted input: unhealthy during each `(from_s, to_s)` window.
    #[derive(Clone)]
    struct Script {
        priority: u32,
        down: Vec<(f64, f64)>,
    }

    fn input(priority: u32, down: &[(f64, f64)]) -> Script {
        Script {
            priority,
            down: down.to_vec(),
        }
    }

    enum Action {
        Manual(Option<usize>),
        Policy(BackupPolicy),
    }

    struct Sim {
        base: Instant,
        t: Duration,
        ctl: BackupController,
        scripts: Vec<Script>,
        events: Vec<(f64, BackupEvent)>,
    }

    impl Sim {
        fn new(scripts: Vec<Script>, policy: BackupPolicy) -> Self {
            let descs: Vec<InputDesc> = scripts
                .iter()
                .map(|s| InputDesc {
                    priority: s.priority,
                    initial_delay: Duration::from_secs(1),
                })
                .collect();
            let base = Instant::now();
            let mut ctl = BackupController::new(&descs, policy);
            ctl.tick(base);
            let mut sim = Self {
                base,
                t: Duration::ZERO,
                ctl,
                scripts,
                events: Vec::new(),
            };
            sim.collect();
            sim
        }

        fn secs(&self) -> f64 {
            self.t.as_secs_f64()
        }

        fn collect(&mut self) {
            let t = self.secs();
            for e in self.ctl.take_events() {
                self.events.push((t, e));
            }
        }

        /// One 100 ms step: report every running input, then tick.
        fn step(&mut self) {
            self.t += STEP;
            let now = self.base + self.t;
            let t = self.secs();
            for i in 0..self.scripts.len() {
                if self.ctl.wants_running(i) {
                    let down = self.scripts[i]
                        .down
                        .iter()
                        .any(|&(a, b)| t >= a - 1e-9 && t < b - 1e-9);
                    let cond = if down {
                        Conditions {
                            no_data: true,
                            no_psi: false,
                            ..Conditions::default()
                        }
                    } else {
                        Conditions::default()
                    };
                    self.ctl.report(i, cond, now);
                }
            }
            self.ctl.tick(now);
            self.collect();
        }

        fn run_to(&mut self, t: f64) {
            while self.secs() + 1e-9 < t {
                self.step();
            }
        }

        fn switches(&self) -> Vec<(usize, SwitchReason)> {
            self.events
                .iter()
                .filter_map(|(_, e)| match e {
                    BackupEvent::Switch { to, reason, .. } => Some((*to, *reason)),
                    _ => None,
                })
                .collect()
        }
    }

    fn policy() -> BackupPolicy {
        BackupPolicy::default()
    }

    struct Case {
        name: &'static str,
        policy: BackupPolicy,
        inputs: Vec<Script>,
        /// Actions applied at a time.
        actions: Vec<(f64, Action)>,
        /// Expected active input at a time.
        expect: Vec<(f64, Option<usize>)>,
    }

    fn run(case: Case) -> Sim {
        let mut sim = Sim::new(case.inputs, case.policy);
        let mut actions = case.actions;
        actions.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut expect = case.expect;
        expect.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut actions = actions.into_iter().peekable();
        for (t, active) in expect {
            while let Some((at, _)) = actions.peek()
                && *at <= t
            {
                let (at, action) = actions.next().expect("peeked");
                sim.run_to(at);
                match action {
                    Action::Manual(m) => sim.ctl.set_manual(m),
                    Action::Policy(p) => sim.ctl.set_policy(p),
                }
            }
            sim.run_to(t);
            assert_eq!(
                sim.ctl.active(),
                active,
                "{}: active input at {t} s (events: {:?})",
                case.name,
                sim.events
            );
        }
        sim
    }

    #[test]
    fn maintenance_moves_make_before_break_and_the_avoided_input_is_not_chosen_again() {
        for mode in [
            BackupMode::Active,
            BackupMode::Passive,
            BackupMode::Disabled,
        ] {
            let pol = BackupPolicy {
                mode,
                return_after: Duration::from_secs(3),
                ..policy()
            };
            let mut sim = Sim::new(vec![input(1, &[]), input(2, &[]), input(3, &[])], pol);
            sim.run_to(5.0);
            assert_eq!(sim.ctl.active(), Some(0), "{mode:?}");
            assert!(!sim.ctl.wants_running(1), "{mode:?}: cold standby");
            sim.ctl.set_avoided(&[true, false, false]);
            sim.step();
            // The next input starts while the avoided one stays on air.
            assert_eq!(sim.ctl.active(), Some(0), "{mode:?}");
            assert!(
                sim.ctl.wants_running(0) && sim.ctl.wants_running(1),
                "{mode:?}"
            );
            assert!(
                !sim.ctl.wants_running(2),
                "{mode:?}: only the next input starts"
            );
            assert_eq!(sim.ctl.maintenance_target(), Some(1));
            assert_eq!(
                sim.ctl.standby_target(sim.base + sim.t),
                Some(1),
                "warmed up"
            );
            // Healthy from its first report; the switch waits for the settle time.
            sim.run_to(5.0 + 1.8);
            assert_eq!(sim.ctl.active(), Some(0), "{mode:?}: not settled yet");
            sim.run_to(5.0 + 2.5);
            assert_eq!(sim.ctl.active(), Some(1), "{mode:?}");
            assert_eq!(
                sim.switches().last(),
                Some(&(1, SwitchReason::Maintenance)),
                "{mode:?}"
            );
            // The avoided input stops and is not returned to, although it is the best one.
            sim.run_to(20.0);
            assert_eq!(sim.ctl.active(), Some(1), "{mode:?}");
            assert!(!sim.ctl.wants_running(0), "{mode:?}");
            let snap = sim.ctl.snapshot(sim.base + sim.t);
            assert!(snap.inputs[0].avoided && !snap.inputs[1].avoided);
            // Maintenance ends: the usual rules (return to a higher priority) apply again.
            sim.ctl.set_avoided(&[]);
            sim.run_to(30.0);
            let back = if mode == BackupMode::Active { 0 } else { 1 };
            assert_eq!(sim.ctl.active(), Some(back), "{mode:?}");
        }
    }

    #[test]
    fn maintenance_skips_a_failing_input_and_stays_without_another() {
        // The next input fails: the one after it takes over.
        let mut sim = Sim::new(
            vec![input(1, &[]), input(2, &[(0.0, 100.0)]), input(3, &[])],
            policy(),
        );
        sim.run_to(3.0);
        sim.ctl.set_avoided(&[true, false, false]);
        sim.run_to(5.5);
        assert_eq!(sim.ctl.maintenance_target(), Some(2), "input 2 fails");
        sim.run_to(9.0);
        assert_eq!(sim.ctl.active(), Some(2));
        // Only avoided inputs: the stream stays on air where it is.
        let mut sim = Sim::new(vec![input(1, &[]), input(2, &[])], policy());
        sim.run_to(3.0);
        sim.ctl.set_avoided(&[true, true]);
        sim.run_to(20.0);
        assert_eq!(sim.ctl.active(), Some(0));
        assert_eq!(sim.ctl.maintenance_target(), None);
        assert!(sim.ctl.wants_running(0));
        // A manual selection wins over maintenance.
        let mut sim = Sim::new(vec![input(1, &[]), input(2, &[])], policy());
        sim.ctl.set_manual(Some(0));
        sim.run_to(3.0);
        sim.ctl.set_avoided(&[true, false]);
        sim.run_to(20.0);
        assert_eq!(sim.ctl.active(), Some(0));
    }

    #[test]
    fn a_failing_avoided_input_still_fails_over_and_avoided_inputs_are_last_resort() {
        // The avoided active input dies before the move is done: ordinary failover.
        let mut sim = Sim::new(
            vec![
                input(1, &[(3.5, 100.0)]),
                input(2, &[(0.0, 100.0)]),
                input(3, &[]),
            ],
            policy(),
        );
        sim.run_to(3.0);
        sim.ctl.set_avoided(&[false, false, true]);
        // Input 0 fails at 3.5; input 1 is down; only the avoided input 2 can serve.
        sim.run_to(20.0);
        assert_eq!(sim.ctl.active(), Some(2), "{:?}", sim.events);
    }

    #[test]
    fn active_mode_transitions() {
        let fast = BackupPolicy {
            down_after: Duration::from_secs(2),
            ..policy()
        };
        let stop = BackupPolicy {
            on_all_failed: AllFailed::Stop,
            ..policy()
        };
        let cases = vec![
            Case {
                name: "failure shorter than down_after does not switch",
                policy: policy(),
                inputs: vec![input(1, &[(2.0, 6.5)]), input(2, &[])],
                actions: vec![],
                expect: vec![(1.0, Some(0)), (6.4, Some(0)), (20.0, Some(0))],
            },
            Case {
                name: "failure longer than down_after fails over",
                policy: policy(),
                inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[])],
                actions: vec![],
                expect: vec![(6.9, Some(0)), (7.5, Some(1)), (30.0, Some(1))],
            },
            Case {
                name: "the stream returns only after return_after",
                policy: policy(),
                inputs: vec![input(1, &[(2.0, 9.0)]), input(2, &[])],
                actions: vec![],
                expect: vec![(7.5, Some(1)), (18.8, Some(1)), (19.3, Some(0))],
            },
            Case {
                name: "equal priority never returns by itself",
                policy: policy(),
                inputs: vec![input(1, &[(2.0, 9.0)]), input(1, &[])],
                actions: vec![],
                expect: vec![(7.5, Some(1)), (60.0, Some(1))],
            },
            Case {
                name: "three inputs with priorities 1/1/2",
                policy: policy(),
                inputs: vec![
                    input(1, &[(2.0, 40.0)]),
                    input(1, &[(20.0, 100.0)]),
                    input(2, &[]),
                ],
                actions: vec![],
                // A fails -> B (same priority); B fails -> C (A is down too); A recovers at
                // 40 and C returns to it after 10 s; B (also priority 1) is still down.
                expect: vec![
                    (7.5, Some(1)),
                    (24.8, Some(1)),
                    (25.5, Some(2)),
                    (49.8, Some(2)),
                    (50.3, Some(0)),
                    (80.0, Some(0)),
                ],
            },
            Case {
                name: "per-stream down_after override",
                policy: fast,
                inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[])],
                actions: vec![],
                expect: vec![(3.9, Some(0)), (4.5, Some(1))],
            },
            Case {
                name: "all failed keeps the last input",
                policy: policy(),
                inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[(0.0, 15.0)])],
                actions: vec![],
                expect: vec![(10.0, Some(0)), (14.9, Some(0)), (15.5, Some(1))],
            },
            Case {
                name: "all failed stops the stream until an input recovers",
                policy: stop,
                inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[(0.0, 15.0)])],
                actions: vec![],
                expect: vec![(7.5, Some(0)), (8.5, None), (14.9, None), (15.5, Some(1))],
            },
            Case {
                name: "manual switch and back to automatic",
                policy: policy(),
                inputs: vec![input(1, &[]), input(2, &[])],
                actions: vec![(3.0, Action::Manual(Some(1))), (20.0, Action::Manual(None))],
                // Manual holds even though input 0 is healthy and has a higher priority; after
                // returning to automatic input 0 restarts and the return takes return_after.
                expect: vec![
                    (2.0, Some(0)),
                    (3.2, Some(1)),
                    (19.9, Some(1)),
                    (29.8, Some(1)),
                    (30.4, Some(0)),
                ],
            },
            Case {
                name: "manual selection holds while the selected input fails",
                policy: policy(),
                inputs: vec![input(1, &[]), input(2, &[(5.0, 100.0)])],
                actions: vec![(1.0, Action::Manual(Some(1)))],
                expect: vec![(1.2, Some(1)), (30.0, Some(1))],
            },
            Case {
                name: "a live settings change applies without restart",
                policy: BackupPolicy {
                    down_after: Duration::from_secs(30),
                    ..policy()
                },
                inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[])],
                actions: vec![(10.0, Action::Policy(policy()))],
                expect: vec![(9.9, Some(0)), (10.5, Some(1))],
            },
        ];
        for case in cases {
            run(case);
        }
    }

    #[test]
    fn switch_reasons_and_events() {
        let sim = run(Case {
            name: "events",
            policy: policy(),
            inputs: vec![input(1, &[(2.0, 9.0)]), input(2, &[])],
            actions: vec![],
            expect: vec![(20.0, Some(0))],
        });
        assert_eq!(
            sim.switches(),
            vec![
                (0, SwitchReason::Start),
                (1, SwitchReason::Failover(Cause::NoData)),
                (0, SwitchReason::Return),
            ]
        );
        assert!(sim.events.iter().any(|(_, e)| *e
            == BackupEvent::InputDown {
                input: 0,
                cause: Cause::NoData
            }));
        assert!(
            sim.events
                .iter()
                .any(|(_, e)| *e == BackupEvent::InputUp { input: 1 })
        );

        let stopped = run(Case {
            name: "stop events",
            policy: BackupPolicy {
                on_all_failed: AllFailed::Stop,
                ..policy()
            },
            inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[(0.0, 15.0)])],
            actions: vec![],
            expect: vec![(16.0, Some(1))],
        });
        let kinds: Vec<&BackupEvent> = stopped
            .events
            .iter()
            .map(|(_, e)| e)
            .filter(|e| {
                matches!(
                    e,
                    BackupEvent::AllFailed
                        | BackupEvent::Stopped { .. }
                        | BackupEvent::Switch { .. }
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                &BackupEvent::Switch {
                    from: None,
                    to: 0,
                    reason: SwitchReason::Start
                },
                &BackupEvent::AllFailed,
                &BackupEvent::Stopped { from: 0 },
                &BackupEvent::Switch {
                    from: None,
                    to: 1,
                    reason: SwitchReason::Recovered
                },
            ]
        );
    }

    #[test]
    fn standby_inputs_start_only_when_needed() {
        // Cold standby: the backup starts once the primary has been down for start_delay.
        let mut sim = Sim::new(vec![input(1, &[(2.0, 100.0)]), input(2, &[])], policy());
        sim.run_to(1.0);
        assert!(sim.ctl.wants_running(0));
        assert!(!sim.ctl.wants_running(1), "cold standby must not run");
        sim.run_to(6.9);
        assert!(!sim.ctl.wants_running(1));
        sim.run_to(7.1);
        assert!(sim.ctl.wants_running(1), "started after start_delay");
        // After the failover the higher priority input keeps running for the return.
        sim.run_to(8.0);
        assert_eq!(sim.ctl.active(), Some(1));
        assert!(sim.ctl.wants_running(0));

        // Warm standby: every input runs from the start.
        let mut warm = Sim::new(
            vec![input(1, &[]), input(2, &[])],
            BackupPolicy {
                warm_standby: true,
                ..policy()
            },
        );
        warm.run_to(0.5);
        assert!(warm.ctl.wants_running(1));

        // After failing over to an equal priority input, the old one stops.
        let mut eq = Sim::new(vec![input(1, &[(2.0, 100.0)]), input(1, &[])], policy());
        eq.run_to(8.0);
        assert_eq!(eq.ctl.active(), Some(1));
        assert!(!eq.ctl.wants_running(0));
    }

    #[test]
    fn a_stall_warms_the_standby_before_the_no_data_window_declares_a_failure() {
        // A network input with a no_data window (2 s) as long as down_after: counted from the
        // declared failure, the backup would only start at the failover itself. Counted from
        // the stall, it starts after start_delay and is warm when the failover comes.
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let descs = [
            InputDesc {
                priority: 1,
                initial_delay: Duration::from_secs(1),
            },
            InputDesc {
                priority: 2,
                initial_delay: Duration::from_secs(1),
            },
        ];
        let policy = BackupPolicy {
            down_after: Duration::from_secs(2),
            start_delay: Duration::from_secs(1),
            ..policy()
        };
        let mut ctl = BackupController::new(&descs, policy);
        // The last packet of input 0 arrives at 5 s.
        let last = at(5000);
        let mut started_at = None;
        let mut switched_at = None;
        for ms in (100..=9000).step_by(100) {
            let now = at(ms);
            let stalled = now.saturating_duration_since(last) >= Duration::from_millis(500);
            let declared = now.saturating_duration_since(last) >= Duration::from_secs(2);
            if ctl.wants_running(0) {
                let cond = Conditions {
                    no_data: declared,
                    ..Conditions::default()
                };
                ctl.report_since(0, cond, last, now);
                ctl.report_stall(0, stalled.then_some(last));
            }
            if ctl.wants_running(1) {
                ctl.report(1, Conditions::default(), now);
                ctl.report_stall(1, None);
            }
            ctl.tick(now);
            if started_at.is_none() && ctl.wants_running(1) {
                started_at = Some(ms);
            }
            if switched_at.is_none() && ctl.active() == Some(1) {
                switched_at = Some(ms);
            }
        }
        assert_eq!(
            started_at,
            Some(6000),
            "standby started start_delay after the stall"
        );
        assert_eq!(
            switched_at,
            Some(7000),
            "failover down_after after the last packet"
        );

        // A short stall (less than start_delay) starts nothing and is no failure.
        let mut ctl = BackupController::new(&descs, policy);
        for ms in (100..=9000).step_by(100) {
            let now = at(ms);
            let stalled = (5500..5900).contains(&ms);
            ctl.report(0, Conditions::default(), now);
            ctl.report_stall(0, stalled.then_some(at(5000)));
            ctl.tick(now);
            assert!(
                !ctl.wants_running(1),
                "no standby for a short stall at {ms} ms"
            );
        }

        // A stall that ends before the failure was declared stops the standby again.
        let mut ctl = BackupController::new(&descs, policy);
        for ms in (100..=9000).step_by(100) {
            let now = at(ms);
            let stalled = (5500..6500).contains(&ms);
            ctl.report(0, Conditions::default(), now);
            ctl.report_stall(0, stalled.then_some(at(5000)));
            ctl.tick(now);
            if ms == 6200 {
                assert!(ctl.wants_running(1), "warming during the stall");
            }
            if ms == 7000 {
                assert!(!ctl.wants_running(1), "stopped once data flows again");
            }
        }
        assert_eq!(ctl.active(), Some(0));
        assert!(
            !ctl.take_events().iter().any(|e| matches!(
                e,
                BackupEvent::InputDown { .. } | BackupEvent::Switch { to: 1, .. }
            )),
            "a stall alone is no failure"
        );
    }

    #[test]
    fn passive_reports_all_failed_once_per_outage_and_keeps_cycling() {
        let mut c = BackupController::new(
            &[1, 2, 3].map(|priority| InputDesc {
                priority,
                initial_delay: Duration::from_secs(1),
            }),
            BackupPolicy {
                mode: BackupMode::Passive,
                ..policy()
            },
        );
        let t0 = Instant::now();
        c.tick(t0);
        let mut now = t0;
        let mut all_failed = 0;
        let mut switches = 0;
        for _ in 0..200 {
            now += Duration::from_millis(500);
            if let Some(a) = c.active() {
                c.report(
                    a,
                    Conditions {
                        no_data: true,
                        ..Conditions::default()
                    },
                    now,
                );
            }
            c.tick(now);
            for e in c.take_events() {
                match e {
                    BackupEvent::AllFailed => all_failed += 1,
                    BackupEvent::Switch { .. } => switches += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(all_failed, 1, "one report per outage");
        assert!(switches > 3, "passive keeps trying every input");
        assert!(c.all_failed());
        // Data on the active input ends the outage.
        let a = c.active().unwrap();
        now += Duration::from_millis(500);
        c.report(a, Conditions::default(), now);
        c.tick(now + Duration::from_secs(5));
        assert!(!c.all_failed());
    }

    #[test]
    fn passive_and_disabled_modes() {
        let passive = BackupPolicy {
            mode: BackupMode::Passive,
            ..policy()
        };
        run(Case {
            name: "passive cycles in priority order and never returns",
            policy: passive,
            inputs: vec![
                input(1, &[(2.0, 30.0)]),
                input(2, &[(10.0, 100.0)]),
                input(3, &[(20.0, 100.0)]),
            ],
            actions: vec![],
            // 0 down at 2 -> 1 at 7; 1 down at 10 -> 2 at 15; 2 down at 20 -> 0 at 25. Input 0
            // restarts with its initial delay, recovers at 30 before it counts as down for
            // down_after, and stays active from then on.
            expect: vec![
                (7.5, Some(1)),
                (15.5, Some(2)),
                (25.5, Some(0)),
                (60.0, Some(0)),
            ],
        });
        let sim = run(Case {
            name: "passive stops the previous input",
            policy: passive,
            inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[])],
            actions: vec![],
            expect: vec![(8.0, Some(1))],
        });
        assert!(!sim.ctl.wants_running(0));

        run(Case {
            name: "disabled never switches by itself",
            policy: BackupPolicy {
                mode: BackupMode::Disabled,
                ..policy()
            },
            inputs: vec![input(1, &[(2.0, 100.0)]), input(2, &[])],
            actions: vec![(40.0, Action::Manual(Some(1)))],
            expect: vec![(30.0, Some(0)), (40.2, Some(1))],
        });
    }

    #[test]
    fn a_degraded_input_warms_up_the_next_one_without_switching() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let policy = BackupPolicy {
            mode: BackupMode::Passive,
            down_after: Duration::from_secs(5),
            start_delay: Duration::from_secs(1),
            initial_delay: Some(Duration::from_secs(1)),
            warm_on_degraded: true,
            warm_grace: Duration::from_secs(10),
            ..policy()
        };
        let descs = [
            InputDesc {
                priority: 1,
                initial_delay: Duration::from_secs(1),
            },
            InputDesc {
                priority: 1,
                initial_delay: Duration::from_secs(1),
            },
        ];
        let mut ctl = BackupController::new(&descs, policy);
        let healthy = Conditions::default();
        let low = Conditions {
            low_bitrate: true,
            ..Conditions::default()
        };
        let mut t = 0.0;
        let step = |ctl: &mut BackupController, t: &mut f64, until: f64, c0: Conditions| {
            while *t < until {
                *t += 0.1;
                for i in 0..2 {
                    if ctl.wants_running(i) {
                        ctl.report(i, if i == 0 { c0 } else { healthy }, at(*t));
                    }
                }
                ctl.tick(at(*t));
            }
        };
        step(&mut ctl, &mut t, 3.0, healthy);
        assert!(!ctl.wants_running(1), "cold standby while healthy");
        assert_eq!(ctl.standby_target(at(t)), None);
        // Low bitrate is not in fail_on: no switch, but the next input warms up.
        step(&mut ctl, &mut t, 4.0, low);
        assert!(ctl.wants_running(1), "the next input is started");
        assert!(ctl.snapshot(at(t)).preparing);
        assert_eq!(ctl.active(), Some(0));
        step(&mut ctl, &mut t, 6.0, low);
        assert_eq!(ctl.standby_target(at(t)), Some(1));
        // Recovered: the warm input keeps running for warm_grace, then stops.
        step(&mut ctl, &mut t, 14.0, healthy);
        assert!(ctl.wants_running(1), "still within the grace period");
        step(&mut ctl, &mut t, 16.5, healthy);
        assert!(!ctl.wants_running(1), "stopped after the grace period");
        assert_eq!(ctl.active(), Some(0));
        // Degraded and then failing: the warm input takes over.
        let dead = Conditions {
            no_data: true,
            ..Conditions::default()
        };
        step(&mut ctl, &mut t, 18.0, low);
        assert!(ctl.wants_running(1));
        step(&mut ctl, &mut t, 23.5, dead);
        assert_eq!(ctl.active(), Some(1));
        let switches: Vec<_> = ctl
            .take_events()
            .into_iter()
            .filter(|e| matches!(e, BackupEvent::Switch { .. }))
            .collect();
        assert_eq!(switches.len(), 2, "start and one failover: {switches:?}");
    }

    #[test]
    fn a_standby_stopped_after_the_grace_reports_no_failure() {
        // A dead backup is started for a degraded input. It is reported unavailable only when
        // it fails while it runs (after its own initial delay); stopping it again is not a
        // failure and produces no event.
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let descs = [
            InputDesc {
                priority: 1,
                initial_delay: Duration::from_secs(1),
            },
            InputDesc {
                priority: 2,
                initial_delay: Duration::from_secs(10),
            },
        ];
        let policy = BackupPolicy {
            warm_on_degraded: true,
            warm_grace: Duration::from_secs(3),
            ..policy()
        };
        let mut ctl = BackupController::new(&descs, policy);
        let low = Conditions {
            low_bitrate: true,
            ..Conditions::default()
        };
        let dead = Conditions {
            no_data: true,
            ..Conditions::default()
        };
        let mut down_events = 0;
        for k in 1..=300u32 {
            let now = at(f64::from(k) / 10.0);
            // The input on air is degraded for one second, then fine.
            let c0 = if (20..30).contains(&k) {
                low
            } else {
                Conditions::default()
            };
            for i in 0..2 {
                if ctl.wants_running(i) {
                    ctl.report(i, if i == 0 { c0 } else { dead }, now);
                }
            }
            ctl.tick(now);
            if k == 25 {
                assert!(ctl.wants_running(1), "started for the degraded input");
            }
            if k == 120 {
                assert!(!ctl.wants_running(1), "stopped after the grace period");
            }
            down_events += ctl
                .take_events()
                .iter()
                .filter(|e| matches!(e, BackupEvent::InputDown { input: 1, .. }))
                .count();
        }
        // The backup ran about 4 s, less than its 10 s initial delay: never unavailable.
        assert_eq!(down_events, 0, "a short warm-up is not a failure");
    }

    #[test]
    fn warm_on_degraded_is_off_by_default_and_low_bitrate_can_fail_over() {
        let t0 = Instant::now();
        let descs = [
            InputDesc {
                priority: 1,
                initial_delay: Duration::ZERO,
            },
            InputDesc {
                priority: 2,
                initial_delay: Duration::ZERO,
            },
        ];
        let low = Conditions {
            low_bitrate: true,
            ..Conditions::default()
        };
        assert!(!BackupPolicy::default().warm_on_degraded, "cold by default");
        let mut off = BackupController::new(&descs, policy());
        let mut fail = BackupController::new(
            &descs,
            BackupPolicy {
                down_after: Duration::from_secs(2),
                fail_on: FailOn {
                    low_bitrate: true,
                    ..FailOn::default()
                },
                ..policy()
            },
        );
        for k in 1..=40u64 {
            let now = t0 + Duration::from_millis(k * 100);
            for ctl in [&mut off, &mut fail] {
                for i in 0..2 {
                    if ctl.wants_running(i) {
                        ctl.report(i, if i == 0 { low } else { Conditions::default() }, now);
                    }
                }
                ctl.tick(now);
            }
        }
        assert!(!off.wants_running(1), "no warm-up unless opted in");
        assert_eq!(off.active(), Some(0));
        assert_eq!(fail.active(), Some(1), "low_bitrate in fail_on fails over");
        assert!(fail.take_events().iter().any(|e| matches!(
            e,
            BackupEvent::Switch {
                reason: SwitchReason::Failover(Cause::LowBitrate),
                ..
            }
        )));
    }

    #[test]
    fn initial_delay_and_health_states() {
        let base = Instant::now();
        let descs = [InputDesc {
            priority: 1,
            initial_delay: Duration::from_secs(5),
        }];
        let mut ctl = BackupController::new(&descs, policy());
        assert_eq!(ctl.health(0, base), Health::Stopped);
        ctl.tick(base);
        assert!(ctl.wants_running(0));
        // Not measured yet and within the initial delay: starting.
        assert_eq!(
            ctl.health(0, base + Duration::from_secs(1)),
            Health::Starting
        );
        assert_eq!(
            ctl.health(0, base + Duration::from_secs(6)),
            Health::Unhealthy(Cause::NoData)
        );
        ctl.report(0, Conditions::default(), base + Duration::from_secs(2));
        assert_eq!(
            ctl.health(0, base + Duration::from_secs(2)),
            Health::Healthy
        );
        // A policy override of the initial delay.
        ctl.set_policy(BackupPolicy {
            initial_delay: Some(Duration::ZERO),
            fail_on: FailOn {
                scrambled: true,
                ..FailOn::default()
            },
            ..policy()
        });
        ctl.report(
            0,
            Conditions {
                scrambled: true,
                ..Conditions::default()
            },
            base + Duration::from_secs(3),
        );
        assert_eq!(
            ctl.health(0, base + Duration::from_secs(3)),
            Health::Unhealthy(Cause::Scrambled)
        );
        let snap = ctl.snapshot(base + Duration::from_secs(4));
        assert_eq!(snap.active, Some(0));
        assert_eq!(snap.inputs[0].since, Some(Duration::from_secs(1)));
    }

    #[test]
    fn reconcile_keeps_the_active_input_and_its_state() {
        let base = Instant::now();
        let d = |priority| InputDesc {
            priority,
            initial_delay: Duration::from_secs(1),
        };
        let mut ctl = BackupController::new(&[d(1), d(2)], policy());
        ctl.tick(base);
        let t = base + Duration::from_secs(2);
        ctl.report(0, Conditions::default(), t);
        ctl.tick(t);
        assert_eq!(ctl.active(), Some(0));
        ctl.take_events();
        // A new input in front of the backup, the backup changed (new), a fallback appended.
        assert!(ctl.reconcile(&[d(1), d(2), d(3), d(4)], &[Some(0), None, None, None]));
        assert_eq!(ctl.active(), Some(0));
        assert_eq!(ctl.health(0, t), Health::Healthy);
        assert_eq!(ctl.len(), 4);
        assert!(ctl.take_events().is_empty());
        // The active input moves to another index when an input in front of it is added.
        assert!(ctl.reconcile(&[d(1), d(2)], &[None, Some(0)]));
        assert_eq!(ctl.active(), Some(1));
        assert_eq!(ctl.health(1, t), Health::Healthy);
        // Removing or changing the active input is refused and changes nothing.
        assert!(!ctl.reconcile(&[d(1)], &[Some(0)]));
        assert_eq!(ctl.active(), Some(1));
        assert_eq!(ctl.len(), 2);
    }

    #[test]
    fn reconcile_ends_a_manual_selection_of_a_removed_input() {
        let base = Instant::now();
        let d = |priority| InputDesc {
            priority,
            initial_delay: Duration::from_secs(1),
        };
        let mut ctl = BackupController::new(&[d(1), d(2)], policy());
        ctl.tick(base);
        ctl.set_manual(Some(1));
        ctl.take_events();
        // The active input is 0 until the next tick; input 1 (manual) goes away.
        assert!(ctl.reconcile(&[d(1)], &[Some(0)]));
        assert_eq!(ctl.manual(), None);
        assert_eq!(ctl.take_events(), vec![BackupEvent::Manual { input: None }]);
    }

    // The external layer (preference, timed override).

    fn at(sim: &Sim, secs: f64) -> Instant {
        sim.base + Duration::from_secs_f64(secs)
    }

    fn prefer(sim: &mut Sim, input: Option<usize>, avoid: &[usize], until_s: f64) {
        let until = at(sim, until_s);
        sim.ctl
            .set_preference(input, &avoid.iter().copied().collect(), until);
    }

    fn override_to(sim: &mut Sim, input: usize, from_s: f64, until_s: f64) {
        let (from, until) = (at(sim, from_s), at(sim, until_s));
        sim.ctl.set_override(input, from, until);
    }

    fn has_event(sim: &Sim, e: BackupEvent) -> bool {
        sim.events.iter().any(|(_, x)| *x == e)
    }

    #[test]
    fn preference_wins_only_while_the_preferred_input_is_healthy() {
        let pol = BackupPolicy {
            return_after: Duration::from_secs(2),
            ..policy()
        };
        let mut sim = Sim::new(vec![input(1, &[]), input(2, &[(10.0, 20.0)])], pol);
        sim.run_to(3.0);
        assert_eq!(sim.ctl.active(), Some(0));
        assert!(!sim.ctl.wants_running(1), "cold standby");
        prefer(&mut sim, Some(1), &[], 1000.0);
        sim.step();
        assert!(sim.ctl.wants_running(1), "the preferred input runs");
        assert_eq!(sim.ctl.active(), Some(0), "not settled yet");
        assert_eq!(sim.ctl.standby_target(at(&sim, sim.secs())), Some(1));
        sim.run_to(6.0);
        assert_eq!(sim.ctl.active(), Some(1));
        // Held: no return to the healthy higher priority input (return_after is 2 s).
        sim.run_to(9.9);
        assert_eq!(sim.ctl.active(), Some(1));
        assert!(
            sim.ctl
                .snapshot(at(&sim, 9.9))
                .preference
                .is_some_and(|p| p.on_air)
        );
        // The preferred input fails: plain failover after down_after.
        sim.run_to(14.9);
        assert_eq!(sim.ctl.active(), Some(1));
        sim.run_to(15.5);
        assert_eq!(sim.ctl.active(), Some(0));
        // It recovers at 20 s: back to it once it has been healthy for the settle time.
        sim.run_to(21.9);
        assert_eq!(sim.ctl.active(), Some(0));
        sim.run_to(22.5);
        assert_eq!(sim.ctl.active(), Some(1));
        assert_eq!(
            sim.switches(),
            vec![
                (0, SwitchReason::Start),
                (1, SwitchReason::Advice),
                (0, SwitchReason::Failover(Cause::NoData)),
                (1, SwitchReason::Advice),
            ]
        );
    }

    #[test]
    fn preference_lapses_back_to_the_automatic_rules() {
        let mut sim = Sim::new(vec![input(1, &[]), input(2, &[])], policy());
        sim.run_to(1.0);
        prefer(&mut sim, Some(1), &[], 8.0);
        sim.run_to(7.9);
        assert_eq!(sim.ctl.active(), Some(1));
        assert!(
            sim.ctl.wants_running(0),
            "the higher priority input keeps running"
        );
        sim.run_to(8.1);
        assert!(sim.ctl.snapshot(at(&sim, 8.1)).preference.is_none());
        assert!(has_event(&sim, BackupEvent::PreferenceLapsed));
        // The usual return: input 0 has been healthy for return_after (10 s) at 10.1 s.
        sim.run_to(10.0);
        assert_eq!(sim.ctl.active(), Some(1));
        sim.run_to(10.2);
        assert_eq!(sim.ctl.active(), Some(0), "automatic return");
        assert_eq!(
            sim.switches().last(),
            Some(&(0, SwitchReason::Return)),
            "{:?}",
            sim.events
        );
        // A preference that has already ended does nothing.
        prefer(&mut sim, Some(1), &[], 5.0);
        sim.run_to(12.0);
        assert_eq!(sim.ctl.active(), Some(0));
        assert!(!sim.ctl.wants_running(1));
    }

    #[test]
    fn avoided_inputs_are_a_last_resort() {
        let mut sim = Sim::new(
            vec![
                input(1, &[]),
                input(2, &[(10.0, 40.0)]),
                input(3, &[(10.0, 40.0)]),
            ],
            policy(),
        );
        sim.run_to(1.0);
        prefer(&mut sim, None, &[0], 1000.0);
        // Make-before-break off the avoided active input.
        sim.step();
        assert_eq!(sim.ctl.active(), Some(0));
        assert!(sim.ctl.wants_running(1));
        sim.run_to(4.5);
        assert_eq!(sim.ctl.active(), Some(1));
        assert!(!sim.ctl.wants_running(0), "the avoided input stops");
        // Every other input fails: the avoided one serves.
        sim.run_to(16.0);
        assert_eq!(sim.ctl.active(), Some(0));
        // Another input recovers: the stream leaves the avoided input again.
        sim.run_to(42.5);
        assert_eq!(sim.ctl.active(), Some(1));
        let reasons: Vec<SwitchReason> = sim.switches().into_iter().map(|(_, r)| r).collect();
        assert_eq!(
            reasons,
            vec![
                SwitchReason::Start,
                SwitchReason::Advice,
                SwitchReason::Failover(Cause::NoData),
                SwitchReason::Advice,
            ]
        );
        // Maintenance and the preference combine: input 1 in maintenance, 0 avoided.
        sim.ctl.set_avoided(&[false, true, false]);
        sim.run_to(46.0);
        assert_eq!(sim.ctl.active(), Some(2));
        assert_eq!(sim.switches().last(), Some(&(2, SwitchReason::Maintenance)));
    }

    #[test]
    fn override_starts_and_ends_on_time_in_every_mode() {
        for mode in [
            BackupMode::Active,
            BackupMode::Passive,
            BackupMode::Disabled,
        ] {
            let pol = BackupPolicy { mode, ..policy() };
            let mut sim = Sim::new(vec![input(1, &[]), input(2, &[]), input(3, &[])], pol);
            sim.run_to(1.0);
            assert!(!sim.ctl.wants_running(2), "{mode:?}");
            override_to(&mut sim, 2, 10.0, 20.0);
            sim.step();
            assert!(sim.ctl.wants_running(2), "{mode:?}: warm before the start");
            sim.run_to(9.9);
            assert_eq!(sim.ctl.active(), Some(0), "{mode:?}");
            assert_eq!(sim.ctl.standby_target(at(&sim, 9.9)), Some(2), "{mode:?}");
            sim.run_to(10.0);
            assert_eq!(sim.ctl.active(), Some(2), "{mode:?}");
            assert!(sim.ctl.wants_running(0), "{mode:?}: kept for the return");
            assert!(
                sim.ctl
                    .snapshot(at(&sim, 10.0))
                    .timed_override
                    .is_some_and(|o| o.on_air),
                "{mode:?}"
            );
            sim.run_to(19.9);
            assert_eq!(sim.ctl.active(), Some(2), "{mode:?}");
            sim.run_to(20.0);
            assert_eq!(sim.ctl.active(), Some(0), "{mode:?}");
            assert!(sim.ctl.snapshot(at(&sim, 20.0)).timed_override.is_none());
            sim.run_to(22.0);
            assert!(!sim.ctl.wants_running(2), "{mode:?}");
            assert_eq!(
                sim.switches(),
                vec![
                    (0, SwitchReason::Start),
                    (2, SwitchReason::Override),
                    (0, SwitchReason::OverrideEnd),
                ],
                "{mode:?}"
            );
            assert!(has_event(&sim, BackupEvent::OverrideStart { input: 2 }));
            assert!(has_event(
                &sim,
                BackupEvent::OverrideEnd {
                    cause: OverrideEndCause::Elapsed
                }
            ));
        }
    }

    #[test]
    fn override_end_can_move_and_clear_ends_it_at_once() {
        let mut sim = Sim::new(vec![input(1, &[]), input(2, &[])], policy());
        sim.run_to(1.0);
        override_to(&mut sim, 1, 5.0, 100.0);
        sim.run_to(6.0);
        assert_eq!(sim.ctl.active(), Some(1));
        // The same override with an earlier end (a return cue).
        override_to(&mut sim, 1, 5.0, 8.0);
        sim.run_to(7.9);
        assert_eq!(sim.ctl.active(), Some(1));
        sim.run_to(8.0);
        assert_eq!(sim.ctl.active(), Some(0));
        override_to(&mut sim, 1, 10.0, 100.0);
        sim.run_to(12.0);
        assert_eq!(sim.ctl.active(), Some(1));
        sim.ctl.clear_override();
        sim.step();
        assert_eq!(sim.ctl.active(), Some(0));
        assert!(has_event(
            &sim,
            BackupEvent::OverrideEnd {
                cause: OverrideEndCause::Cleared
            }
        ));
    }

    #[test]
    fn an_unhealthy_override_input_ends_the_override() {
        // Unhealthy at the start: the override never takes the stream.
        let mut sim = Sim::new(
            vec![input(1, &[]), input(2, &[]), input(3, &[(0.0, 100.0)])],
            policy(),
        );
        sim.run_to(1.0);
        override_to(&mut sim, 2, 10.0, 20.0);
        sim.run_to(12.0);
        assert_eq!(sim.ctl.active(), Some(0));
        assert!(sim.ctl.snapshot(at(&sim, 12.0)).timed_override.is_none());
        assert!(has_event(
            &sim,
            BackupEvent::OverrideEnd {
                cause: OverrideEndCause::Unhealthy
            }
        ));
        assert!(!sim.ctl.wants_running(2));
        // Failing during the override: it ends after down_after and the stream goes back.
        let mut sim = Sim::new(
            vec![input(1, &[]), input(2, &[]), input(3, &[(15.0, 100.0)])],
            policy(),
        );
        sim.run_to(1.0);
        override_to(&mut sim, 2, 10.0, 60.0);
        sim.run_to(19.9);
        assert_eq!(sim.ctl.active(), Some(2), "still within down_after");
        sim.run_to(20.1);
        assert_eq!(sim.ctl.active(), Some(0));
        assert_eq!(sim.switches().last(), Some(&(0, SwitchReason::OverrideEnd)));
        // Starting when the override is due (an immediate cue): waits for it.
        let mut sim = Sim::new(vec![input(1, &[]), input(2, &[]), input(3, &[])], policy());
        sim.run_to(1.0);
        override_to(&mut sim, 2, 1.0, 30.0);
        sim.step();
        assert_eq!(sim.ctl.active(), Some(0), "started, not measured yet");
        assert_eq!(sim.ctl.health(2, at(&sim, 1.1)), Health::Starting);
        sim.step();
        assert_eq!(sim.ctl.active(), Some(2), "on its first healthy report");
    }

    #[test]
    fn manual_beats_override_beats_preference() {
        let mut sim = Sim::new(vec![input(1, &[]), input(2, &[]), input(3, &[])], policy());
        sim.run_to(1.0);
        prefer(&mut sim, Some(1), &[], 1000.0);
        override_to(&mut sim, 2, 10.0, 20.0);
        sim.run_to(6.0);
        assert_eq!(sim.ctl.active(), Some(1), "the preference");
        sim.run_to(10.5);
        assert_eq!(
            sim.ctl.active(),
            Some(2),
            "the override beats the preference"
        );
        sim.ctl.set_manual(Some(0));
        sim.run_to(12.0);
        assert_eq!(sim.ctl.active(), Some(0), "manual beats the override");
        sim.ctl.set_manual(None);
        sim.run_to(15.0);
        assert_eq!(
            sim.ctl.active(),
            Some(2),
            "the override again while in force"
        );
        // At its end the preferred input takes over.
        sim.run_to(20.5);
        assert_eq!(sim.ctl.active(), Some(1));
        assert_eq!(sim.switches().last(), Some(&(1, SwitchReason::OverrideEnd)));
        // Manual beats the preference.
        sim.ctl.set_manual(Some(0));
        sim.run_to(30.0);
        assert_eq!(sim.ctl.active(), Some(0));
    }

    #[test]
    fn removing_an_input_clears_the_external_state_that_names_it() {
        let base = Instant::now();
        let d = |priority| InputDesc {
            priority,
            initial_delay: Duration::from_secs(1),
        };
        let mut ctl = BackupController::new(&[d(1), d(2), d(3)], policy());
        ctl.tick(base);
        let until = base + Duration::from_secs(100);
        ctl.set_preference(Some(1), &[2].into_iter().collect(), until);
        ctl.set_override(2, base + Duration::from_secs(50), until);
        ctl.take_events();
        // The preferred input goes away; the avoided one moves to index 1.
        assert!(ctl.reconcile(&[d(1), d(3)], &[Some(0), Some(2)]));
        let snap = ctl.snapshot(base);
        let pref = snap.preference.expect("the avoid list stays");
        assert_eq!(pref.prefer, None);
        assert_eq!(pref.avoid, vec![1]);
        assert_eq!(snap.timed_override.map(|o| o.input), Some(1));
        assert!(ctl.take_events().is_empty());
        // The input of the override (and the last avoided one) goes away.
        assert!(ctl.reconcile(&[d(1)], &[Some(0)]));
        let snap = ctl.snapshot(base);
        assert_eq!(snap.preference, None);
        assert_eq!(snap.timed_override, None);
        assert_eq!(
            ctl.take_events(),
            vec![BackupEvent::OverrideEnd {
                cause: OverrideEndCause::InputRemoved
            }]
        );
    }
}
