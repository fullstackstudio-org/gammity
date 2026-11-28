//! Counters and state of descrambling, for the API (task 8.7) and the failover health.
//!
//! Only counters, states and modes: never keys, control words or ECM content (CAS-AD-10).

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use serde::Serialize;

/// How an input descrambles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DescrambleMode {
    /// BISS mode 1.
    Biss,
    /// BISS mode E (not verified against hardware).
    BissE,
    /// Softcam (newcamd).
    Cam,
    /// DVB-CI module.
    Ci,
}

impl DescrambleMode {
    /// Whether the mode is verified against real equipment. BISS mode E is built from the
    /// public description of EBU Tech 3292 without a reference receiver.
    pub fn hardware_verified(self) -> bool {
        !matches!(self, Self::BissE)
    }
}

/// State of the descrambling of one input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DescrambleState {
    /// The input is not on air (nothing to descramble).
    Off,
    /// No usable key yet (none received, or not yet confirmed by a PES start).
    WaitingKey,
    /// Scrambled packets are descrambled.
    Descrambling,
    /// The key does not descramble the stream.
    BadKey,
    /// The mode is not supported by this build.
    NotSupported,
    /// DVB-CI: the program does not fit `max_services` of the module.
    CiLimit,
}

impl DescrambleState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::WaitingKey,
            2 => Self::Descrambling,
            3 => Self::BadKey,
            4 => Self::NotSupported,
            5 => Self::CiLimit,
            _ => Self::Off,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::WaitingKey => 1,
            Self::Descrambling => 2,
            Self::BadKey => 3,
            Self::NotSupported => 4,
            Self::CiLimit => 5,
        }
    }
}

/// Trust in the key of the packets last seen scrambled (lead decision 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStatus {
    /// No key for that parity.
    Missing,
    /// A key that has not produced a PES start yet (first key of a slot, after `bad_key` or
    /// after a source switch): its packets are held back as missing a key.
    Unverified,
    /// A changed half from an already verified source, applied before its first PES start.
    Provisional,
    /// The key produced a PES start.
    Verified,
    /// The key was recognised as wrong.
    Bad,
}

impl KeyStatus {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Unverified,
            2 => Self::Provisional,
            3 => Self::Verified,
            4 => Self::Bad,
            _ => Self::Missing,
        }
    }

    pub(crate) fn to_u8(self) -> u8 {
        match self {
            Self::Missing => 0,
            Self::Unverified => 1,
            Self::Provisional => 2,
            Self::Verified => 3,
            Self::Bad => 4,
        }
    }
}

/// Live counters of one input's descrambling; shared between the stage and the API. Lock-free.
#[derive(Debug, Default)]
pub struct DescrambleStats {
    state: AtomicU8,
    scrambled_in: AtomicU64,
    descrambled: AtomicU64,
    undescrambled: AtomicU64,
    dropped: AtomicU64,
    bad_key: AtomicU64,
    cw_changes: AtomicU64,
    ecm_sections: AtomicU64,
    key: AtomicU8,
    provisional: AtomicU64,
    /// Unix time in ms of the last key change, plus one (0: none yet).
    last_cw_change: AtomicU64,
}

/// A copy of [`DescrambleStats`] at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DescrambleSnapshot {
    /// Current state.
    pub state: DescrambleState,
    /// Scrambled packets that reached the stage.
    pub scrambled_in: u64,
    /// Packets descrambled.
    pub descrambled: u64,
    /// Scrambled packets that could not be descrambled (no key, unconfirmed or bad key).
    pub undescrambled: u64,
    /// Of those, removed (`on_missing_key = "drop"`).
    pub dropped: u64,
    /// Times a key was recognised as wrong.
    pub bad_key: u64,
    /// Key changes seen by the stage.
    pub cw_changes: u64,
    /// ECM sections with new content.
    pub ecm_sections: u64,
    /// Trust in the key of the packets last seen scrambled.
    pub key: KeyStatus,
    /// Key halves applied provisionally (lead decision 6).
    pub provisional: u64,
    /// Unix time in ms of the last key change.
    pub last_cw_change_ms: Option<u64>,
}

fn add(c: &AtomicU64, n: u64) {
    if n > 0 {
        c.fetch_add(n, Ordering::Relaxed);
    }
}

impl DescrambleStats {
    /// Fresh counters in state [`DescrambleState::Off`].
    pub fn new() -> Self {
        Self::default()
    }

    /// The current state.
    pub fn state(&self) -> DescrambleState {
        DescrambleState::from_u8(self.state.load(Ordering::Relaxed))
    }

    pub(crate) fn set_state(&self, state: DescrambleState) {
        self.state.store(state.to_u8(), Ordering::Relaxed);
    }

    pub(crate) fn count(
        &self,
        scrambled_in: u64,
        descrambled: u64,
        undescrambled: u64,
        dropped: u64,
    ) {
        add(&self.scrambled_in, scrambled_in);
        add(&self.descrambled, descrambled);
        add(&self.undescrambled, undescrambled);
        add(&self.dropped, dropped);
    }

    pub(crate) fn bad_key_event(&self) {
        add(&self.bad_key, 1);
    }

    pub(crate) fn cw_change(&self) {
        add(&self.cw_changes, 1);
    }

    pub(crate) fn ecm_section(&self) {
        add(&self.ecm_sections, 1);
    }

    pub(crate) fn set_key(&self, key: KeyStatus) {
        self.key.store(key.to_u8(), Ordering::Relaxed);
    }

    pub(crate) fn provisional_key(&self) {
        add(&self.provisional, 1);
    }

    pub(crate) fn cw_changed_now(&self) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX - 1));
        self.last_cw_change.store(ms + 1, Ordering::Relaxed);
    }

    /// A copy of the counters.
    pub fn snapshot(&self) -> DescrambleSnapshot {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        DescrambleSnapshot {
            state: self.state(),
            scrambled_in: get(&self.scrambled_in),
            descrambled: get(&self.descrambled),
            undescrambled: get(&self.undescrambled),
            dropped: get(&self.dropped),
            bad_key: get(&self.bad_key),
            cw_changes: get(&self.cw_changes),
            ecm_sections: get(&self.ecm_sections),
            key: KeyStatus::from_u8(self.key.load(Ordering::Relaxed)),
            provisional: get(&self.provisional),
            last_cw_change_ms: match get(&self.last_cw_change) {
                0 => None,
                v => Some(v - 1),
            },
        }
    }
}
