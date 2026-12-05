//! ETSI TR 101 290 measurement: the priority 1, 2 and 3 indicators of a transport stream.
//!
//! [`Tr101290`] is part of the [`super::Analyzer`] and is fed by it: the per-packet checks the
//! analyzer already does (sync byte, TEI, continuity, PCR) are tallied per batch, the PSI/SI
//! sections the PAT/PMT and SI trackers reassemble anyway are shown to it once each (table id,
//! CRC, arrival time), and the timeouts (a table that stops) are checked at most every
//! [`CHECK_EVERY_NS`]. What it adds per packet is a handful of compares: the sync state, a
//! packet index for the PCR accuracy, and for a PES unit start of a video or audio PID the
//! `PTS_DTS_flags`.
//!
//! # Counting rules
//!
//! - An event (a CC error, a wrong table id, a CRC error, an interval below 25 ms) counts once.
//! - A timeout (a table or PID that does not come in time) counts once per gap: when the
//!   limit passes, not again while the gap lasts, and the gap closes when the table comes.
//! - While no packet arrives at all for [`SILENCE_NS`] the timeouts are suspended and restart
//!   from the moment data comes back: a stopped source is an off-air stream, not a TS fault.
//! - Tables that are optional for an IP stream (NIT, SDT, EIT, TDT, RST, the "other" tables)
//!   are only checked once they have been seen; until then their indicator is
//!   [`IndicatorStatus::NotPresent`]. A wrong table id on their PID is counted all the same.
//! - `Buffer_error`, `Empty_buffer_error` and `Data_delay_error` need the T-STD buffer model of
//!   a decoder and are not measured ([`IndicatorStatus::NotApplicable`]).
//! - `PCR_accuracy_error` is only meaningful for a constant bit rate multiplex; it is measured
//!   when the TS carries null packets and its bit rate is steady, otherwise it is
//!   [`IndicatorStatus::NotApplicable`].
//!
//! # Time base
//!
//! The interval rules (PAT, PMT, PTS, SI repetition and timeouts) run on a stream clock:
//! while the TS carries a PCR, a packet's time is the time of the reference PCR before it
//! plus its distance in packets at the rate between the last two PCRs ([`TimeBase::Pcr`]).
//! That is the time the multiplexer sent it at, so an input that arrives in bursts (HTTP,
//! HLS, a file, a stalled TCP connection) is measured as sent and not as received. Without
//! a PCR the arrival time is used ([`TimeBase::Arrival`]). Every limit allows a margin of
//! 1/[`TOLERANCE_DIVISOR`] (5 %) for multiplexers that schedule tables right at the limit.
//!
//! # What `PID_error` expects
//!
//! TR 101 290 1.6 leaves it to the user which referenced PIDs must have regular data. Here
//! these are the PCR PID and the video and audio PIDs of the expected programs: every program
//! of the PAT, or those of the [`Tr101290Scope`] (the service an input selects, which is all
//! a DVB adapter with a hardware PID filter passes). PIDs that carry data now and then
//! (SCTE-35, DSM-CC, private sections and data, subtitles, teletext) are not expected.
//!
//! The counters, first and last occurrence and the error rates over 1 minute, 15 minutes and
//! 1 hour start when the analyzer starts and when they are reset
//! ([`super::AnalyzerHandle::reset_tr101290`]).

use std::collections::{BTreeSet, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use gammity_ts::packet::PID_CAT;
use gammity_ts::pcr::PCR_WRAP;
use gammity_ts::psi::{
    PID_EIT, PID_NIT, PID_SDT, PID_TDT, TABLE_ID_CAT, TABLE_ID_EIT_PF_ACTUAL,
    TABLE_ID_EIT_PF_OTHER, TABLE_ID_NIT_ACTUAL, TABLE_ID_NIT_OTHER, TABLE_ID_PAT, TABLE_ID_PMT,
    TABLE_ID_SDT_ACTUAL, TABLE_ID_SDT_OTHER, TABLE_ID_TDT, TABLE_ID_TOT,
};
use gammity_ts::{SectionAssembler, TsPacket, crc32_mpeg2};

const MS: u64 = 1_000_000;
const S: u64 = 1_000_000_000;

/// Largest PAT interval (`PAT_error_2`).
pub const PAT_INTERVAL_NS: u64 = 500 * MS;
/// Largest PMT interval per PMT PID (`PMT_error_2`).
pub const PMT_INTERVAL_NS: u64 = 500 * MS;
/// How long a PID the PMT references may be absent (`PID_error`; TR 101 290 leaves the value
/// to the user, 5 s is the common choice).
pub const PID_TIMEOUT_NS: u64 = 5 * S;
/// Largest PTS interval of a video or audio PID (`PTS_error`).
pub const PTS_INTERVAL_NS: u64 = 700 * MS;
/// Largest PCR inaccuracy (`PCR_accuracy_error`).
pub const PCR_ACCURACY_NS: u64 = 500;
/// Smallest interval between two copies of one SI section.
pub const SI_MIN_INTERVAL_NS: u64 = 25 * MS;
/// Largest NIT actual interval, and of every NIT other sub-table once seen.
pub const NIT_INTERVAL_NS: u64 = 10 * S;
/// Largest SDT actual interval.
pub const SDT_ACTUAL_INTERVAL_NS: u64 = 2 * S;
/// Largest SDT other and BAT interval (per sub-table).
pub const SDT_OTHER_INTERVAL_NS: u64 = 10 * S;
/// Largest EIT present/following actual interval.
pub const EIT_ACTUAL_INTERVAL_NS: u64 = 2 * S;
/// Largest EIT present/following other interval.
pub const EIT_OTHER_INTERVAL_NS: u64 = 10 * S;
/// Largest TDT and TOT interval.
pub const TDT_INTERVAL_NS: u64 = 30 * S;
/// How long an indicator shows as in error after its last error.
pub const ERROR_HOLD_NS: u64 = 5 * S;
/// Every interval limit allows `limit / TOLERANCE_DIVISOR` (5 %) more: multiplexers schedule
/// tables right at the limit (EIT p/f every 2.0 to 2.1 s), and the clock a packet is timed
/// by has some jitter of its own.
pub const TOLERANCE_DIVISOR: u64 = 20;
/// `EIT_PF_error`: a section of an EIT p/f actual sub-table counts as missing when it did not
/// come for this long (plus the margin) while the other section of the sub-table still comes.
/// TR 101 290 sets no time for it; two repetition periods keep one lost copy from counting.
pub const EIT_PF_MISSING_NS: u64 = 2 * EIT_ACTUAL_INTERVAL_NS;
/// The reference PCR counts as gone when packets arrived for this long without one; the clock
/// then follows the arrival time until a PCR comes again.
pub const PCR_LOST_NS: u64 = S;
/// Largest step the clock extrapolates past the last reference PCR.
const PCR_EXTRAPOLATE_NS: u64 = 100 * MS;
/// Timeouts are checked at most this often.
pub const CHECK_EVERY_NS: u64 = 50 * MS;
/// No packet for this long suspends the timeouts.
pub const SILENCE_NS: u64 = S;

/// `limit` with the margin of [`TOLERANCE_DIVISOR`].
#[inline]
#[must_use]
pub const fn tolerant(limit: u64) -> u64 {
    limit + limit / TOLERANCE_DIVISOR
}

/// PID of the RST.
const PID_RST: u16 = 0x0013;
const TABLE_ID_RST: u8 = 0x71;
/// Stuffing table, allowed on every SI PID.
const TABLE_ID_ST: u8 = 0x72;
const TABLE_ID_BAT: u8 = 0x4A;
const TABLE_ID_EIT_SCHEDULE_FIRST: u8 = 0x50;
const TABLE_ID_EIT_SCHEDULE_LAST: u8 = 0x6F;
/// Most sub-tables or sections followed per kind (bounded state against hostile input).
const MAX_TRACKED: usize = 1024;
/// Most PIDs listed in the report per list.
pub const MAX_LISTED_PIDS: usize = 32;

/// Number of indicators.
pub const INDICATORS: usize = 27;

/// One TR 101 290 indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Indicator {
    /// 1.1: two or more consecutive corrupted sync bytes (sync regained after five good ones).
    TsSyncLoss,
    /// 1.2: a sync byte other than `0x47`.
    SyncByteError,
    /// 1.3.a: no PAT on PID 0 within 0.5 s, another table id on PID 0, or a scrambled PID 0.
    PatError2,
    /// 1.4: a continuity counter error (a lost, duplicated twice or reordered packet).
    ContinuityCountError,
    /// 1.5.a: no PMT on a PMT PID of the PAT within 0.5 s, or a scrambled PMT PID.
    PmtError2,
    /// 1.6: a video, audio or PCR PID of an expected program did not occur for 5 s.
    PidError,
    /// 2.1: `transport_error_indicator` set.
    TransportError,
    /// 2.2: CRC error in a PAT, CAT, PMT, NIT, SDT, BAT, EIT or TOT section.
    CrcError,
    /// 2.3.a: PCR interval above 40 ms.
    PcrRepetitionError,
    /// 2.3.b: PCR step outside 0..100 ms without `discontinuity_indicator`.
    PcrDiscontinuityIndicatorError,
    /// 2.4: PCR inaccuracy above ±500 ns (constant bit rate only).
    PcrAccuracyError,
    /// 2.5: PTS interval above 700 ms on a video or audio PID.
    PtsError,
    /// 2.6: scrambled packets without a CAT, or another table id on PID 1.
    CatError,
    /// 3.1.a: NIT actual missing for 10 s, faster than 25 ms, or a wrong table id on PID 0x10.
    NitActualError,
    /// 3.1.b: a NIT other sub-table missing for 10 s.
    NitOtherError,
    /// 3.2: an SI section repeated faster than 25 ms, or a BAT or TOT that stops.
    SiRepetitionError,
    /// 3.3: transport, multiplex or elementary buffer overflow (T-STD model; not measured).
    BufferError,
    /// 3.4.a: a PID that no PMT, the CAT or the PAT refers to.
    UnreferencedPid,
    /// 3.5.a: SDT actual missing for 2 s, faster than 25 ms, or a wrong table id on PID 0x11.
    SdtActualError,
    /// 3.5.b: an SDT other sub-table missing for 10 s.
    SdtOtherError,
    /// 3.6.a: EIT p/f actual missing for 2 s, faster than 25 ms, or a wrong table id on 0x12.
    EitActualError,
    /// 3.6.b: EIT p/f other missing for 10 s.
    EitOtherError,
    /// 3.6.c: section 0 or 1 of an EIT p/f actual sub-table missing.
    EitPfError,
    /// 3.7: RST faster than 25 ms, or a wrong table id on PID 0x13.
    RstError,
    /// 3.8: TDT missing for 30 s, faster than 25 ms, or a wrong table id on PID 0x14.
    TdtError,
    /// 3.9: empty transport buffer (T-STD model; not measured).
    EmptyBufferError,
    /// 3.10: data delay (T-STD model; not measured).
    DataDelayError,
}

impl Indicator {
    /// Every indicator, in report order.
    pub const ALL: [Self; INDICATORS] = [
        Self::TsSyncLoss,
        Self::SyncByteError,
        Self::PatError2,
        Self::ContinuityCountError,
        Self::PmtError2,
        Self::PidError,
        Self::TransportError,
        Self::CrcError,
        Self::PcrRepetitionError,
        Self::PcrDiscontinuityIndicatorError,
        Self::PcrAccuracyError,
        Self::PtsError,
        Self::CatError,
        Self::NitActualError,
        Self::NitOtherError,
        Self::SiRepetitionError,
        Self::BufferError,
        Self::UnreferencedPid,
        Self::SdtActualError,
        Self::SdtOtherError,
        Self::EitActualError,
        Self::EitOtherError,
        Self::EitPfError,
        Self::RstError,
        Self::TdtError,
        Self::EmptyBufferError,
        Self::DataDelayError,
    ];

    /// Index into [`Self::ALL`].
    #[inline]
    #[must_use]
    pub fn index(self) -> usize {
        self as usize
    }

    /// The official name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::TsSyncLoss => "TS_sync_loss",
            Self::SyncByteError => "Sync_byte_error",
            Self::PatError2 => "PAT_error_2",
            Self::ContinuityCountError => "Continuity_count_error",
            Self::PmtError2 => "PMT_error_2",
            Self::PidError => "PID_error",
            Self::TransportError => "Transport_error",
            Self::CrcError => "CRC_error",
            Self::PcrRepetitionError => "PCR_repetition_error",
            Self::PcrDiscontinuityIndicatorError => "PCR_discontinuity_indicator_error",
            Self::PcrAccuracyError => "PCR_accuracy_error",
            Self::PtsError => "PTS_error",
            Self::CatError => "CAT_error",
            Self::NitActualError => "NIT_actual_error",
            Self::NitOtherError => "NIT_other_error",
            Self::SiRepetitionError => "SI_repetition_error",
            Self::BufferError => "Buffer_error",
            Self::UnreferencedPid => "Unreferenced_PID",
            Self::SdtActualError => "SDT_actual_error",
            Self::SdtOtherError => "SDT_other_error",
            Self::EitActualError => "EIT_actual_error",
            Self::EitOtherError => "EIT_other_error",
            Self::EitPfError => "EIT_PF_error",
            Self::RstError => "RST_error",
            Self::TdtError => "TDT_error",
            Self::EmptyBufferError => "Empty_buffer_error",
            Self::DataDelayError => "Data_delay_error",
        }
    }

    /// The section number in TR 101 290 (`1.3.a`, `2.4`, ...).
    #[must_use]
    pub fn number(self) -> &'static str {
        match self {
            Self::TsSyncLoss => "1.1",
            Self::SyncByteError => "1.2",
            Self::PatError2 => "1.3.a",
            Self::ContinuityCountError => "1.4",
            Self::PmtError2 => "1.5.a",
            Self::PidError => "1.6",
            Self::TransportError => "2.1",
            Self::CrcError => "2.2",
            Self::PcrRepetitionError => "2.3.a",
            Self::PcrDiscontinuityIndicatorError => "2.3.b",
            Self::PcrAccuracyError => "2.4",
            Self::PtsError => "2.5",
            Self::CatError => "2.6",
            Self::NitActualError => "3.1.a",
            Self::NitOtherError => "3.1.b",
            Self::SiRepetitionError => "3.2",
            Self::BufferError => "3.3",
            Self::UnreferencedPid => "3.4.a",
            Self::SdtActualError => "3.5.a",
            Self::SdtOtherError => "3.5.b",
            Self::EitActualError => "3.6.a",
            Self::EitOtherError => "3.6.b",
            Self::EitPfError => "3.6.c",
            Self::RstError => "3.7",
            Self::TdtError => "3.8",
            Self::EmptyBufferError => "3.9",
            Self::DataDelayError => "3.10",
        }
    }

    /// Priority 1, 2 or 3.
    #[must_use]
    pub fn priority(self) -> u8 {
        match self {
            Self::TsSyncLoss
            | Self::SyncByteError
            | Self::PatError2
            | Self::ContinuityCountError
            | Self::PmtError2
            | Self::PidError => 1,
            Self::TransportError
            | Self::CrcError
            | Self::PcrRepetitionError
            | Self::PcrDiscontinuityIndicatorError
            | Self::PcrAccuracyError
            | Self::PtsError
            | Self::CatError => 2,
            _ => 3,
        }
    }

    /// The indicator this one is part of in TR 101 290 (`PCR_error`, `NIT_error`, ...).
    #[must_use]
    pub fn group(self) -> Option<&'static str> {
        match self {
            Self::PcrRepetitionError | Self::PcrDiscontinuityIndicatorError => Some("PCR_error"),
            Self::NitActualError | Self::NitOtherError => Some("NIT_error"),
            Self::SdtActualError | Self::SdtOtherError => Some("SDT_error"),
            Self::EitActualError | Self::EitOtherError | Self::EitPfError => Some("EIT_error"),
            _ => None,
        }
    }

    /// Whether gammity measures this indicator at all.
    #[must_use]
    pub fn measured(self) -> bool {
        !matches!(
            self,
            Self::BufferError | Self::EmptyBufferError | Self::DataDelayError
        )
    }

    /// What the indicator means, in one line.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::TsSyncLoss => "Two or more consecutive packets without sync byte",
            Self::SyncByteError => "A packet whose sync byte is not 0x47",
            Self::PatError2 => {
                "No PAT on PID 0 within 0.5 s, another table on PID 0, or PID 0 scrambled"
            }
            Self::ContinuityCountError => {
                "Continuity counter out of order: a packet lost, repeated twice or reordered"
            }
            Self::PmtError2 => {
                "No PMT within 0.5 s on a PMT PID of the PAT, or a scrambled PMT PID"
            }
            Self::PidError => "A video, audio or PCR PID of the program did not occur for 5 s",
            Self::TransportError => {
                "transport_error_indicator set (the source could not correct the packet)"
            }
            Self::CrcError => "CRC error in a PAT, CAT, PMT, NIT, SDT, BAT, EIT or TOT section",
            Self::PcrRepetitionError => "More than 40 ms between two PCRs",
            Self::PcrDiscontinuityIndicatorError => {
                "PCR step outside 0 to 100 ms without discontinuity_indicator"
            }
            Self::PcrAccuracyError => {
                "PCR inaccurate by more than 500 ns (constant bit rate TS only)"
            }
            Self::PtsError => "More than 700 ms between two PTS of a video or audio PID",
            Self::CatError => "Scrambled packets without a CAT, or another table on PID 1",
            Self::NitActualError => {
                "NIT actual missing for 10 s, repeated within 25 ms, or another table on PID 0x10"
            }
            Self::NitOtherError => "A NIT other missing for 10 s",
            Self::SiRepetitionError => {
                "An SI section repeated within 25 ms, or a BAT or TOT missing"
            }
            Self::BufferError => "Buffer overflow in the T-STD model (not measured)",
            Self::UnreferencedPid => "A PID that no PMT, the CAT or the PAT refers to",
            Self::SdtActualError => {
                "SDT actual missing for 2 s, repeated within 25 ms, or another table on PID 0x11"
            }
            Self::SdtOtherError => "An SDT other missing for 10 s",
            Self::EitActualError => {
                "EIT p/f actual missing for 2 s, repeated within 25 ms, or another table on PID 0x12"
            }
            Self::EitOtherError => "EIT p/f other missing for 10 s",
            Self::EitPfError => "Section 0 or 1 of an EIT p/f actual sub-table missing",
            Self::RstError => "RST repeated within 25 ms, or another table on PID 0x13",
            Self::TdtError => {
                "TDT missing for 30 s, repeated within 25 ms, or another table on PID 0x14"
            }
            Self::EmptyBufferError => "Transport buffer empty in the T-STD model (not measured)",
            Self::DataDelayError => "Data delayed in the T-STD model (not measured)",
        }
    }

    /// The indicator with this official name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|i| i.name() == name)
    }
}

/// The current state of one indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndicatorStatus {
    /// No error now.
    #[default]
    Ok,
    /// In error: an error in the last [`ERROR_HOLD_NS`], or a condition that lasts (a table
    /// that stays away, sync lost, unreferenced PIDs present).
    Error,
    /// The table this indicator watches has not been seen (optional SI on an IP stream).
    NotPresent,
    /// Not measured: needs the T-STD model, or (PCR accuracy) a constant bit rate TS.
    NotApplicable,
}

/// One indicator as published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndicatorSnapshot {
    /// Which.
    pub indicator: Indicator,
    /// Current state.
    pub status: IndicatorStatus,
    /// Errors since the counters started.
    pub count: u64,
    /// First error, Unix milliseconds.
    pub first_unix_ms: Option<u64>,
    /// Last error, Unix milliseconds.
    pub last_unix_ms: Option<u64>,
    /// Errors in the last minute (15 s resolution).
    pub last_1m: u64,
    /// Errors in the last 15 minutes (1 min resolution).
    pub last_15m: u64,
    /// Errors in the last hour (1 min resolution).
    pub last_1h: u64,
}

/// The TR 101 290 report of one analyzer, published once per window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tr101290Snapshot {
    /// Changes whenever the content changes (unique per process).
    pub revision: u64,
    /// When the counters started (analyzer start or last reset), Unix milliseconds.
    pub since_unix_ms: u64,
    /// Every indicator, in [`Indicator::ALL`] order.
    pub indicators: Vec<IndicatorSnapshot>,
    /// PIDs present that nothing refers to (at most [`MAX_LISTED_PIDS`]).
    pub unreferenced_pids: Vec<u16>,
    /// Referenced PIDs that are missing now (`PID_error`, at most [`MAX_LISTED_PIDS`]).
    pub missing_pids: Vec<u16>,
    /// Largest PCR inaccuracy estimate of the last window, nanoseconds (when measured).
    pub pcr_accuracy_max_ns: Option<u64>,
    /// The TS looked like constant bit rate in the last window (null packets, steady rate).
    pub constant_bitrate: bool,
    /// What the interval rules are timed by right now.
    pub time_base: TimeBase,
}

/// What the interval rules (PAT, PMT, PTS, SI repetition, timeouts) are timed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeBase {
    /// The arrival of the packets at gammity: the TS carries no PCR (yet).
    #[default]
    Arrival,
    /// The PCR: the time the multiplexer sent each packet at, whatever the transport did to
    /// it on the way.
    Pcr,
}

impl TimeBase {
    /// `arrival` or `pcr`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Arrival => "arrival",
            Self::Pcr => "pcr",
        }
    }
}

/// The part of the multiplex an analyzer is expected to carry (`PID_error`, `PMT_error_2`,
/// `PTS_error`): what an input selects from its source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tr101290Scope {
    /// Program numbers expected; `None`: every program of the PAT.
    pub programs: Option<BTreeSet<u16>>,
    /// PIDs passed by a PID filter; `None`: every PID.
    pub pids: Option<BTreeSet<u16>>,
}

impl Tr101290Scope {
    /// Whether program `number` is expected.
    #[must_use]
    pub fn program(&self, number: u16) -> bool {
        self.programs.as_ref().is_none_or(|p| p.contains(&number))
    }

    /// Whether `pid` passes the PID filter.
    #[must_use]
    pub fn pid(&self, pid: u16) -> bool {
        self.pids.as_ref().is_none_or(|p| p.contains(&pid))
    }
}

impl Tr101290Snapshot {
    /// The entry of `indicator`.
    #[must_use]
    pub fn get(&self, indicator: Indicator) -> Option<&IndicatorSnapshot> {
        self.indicators.iter().find(|i| i.indicator == indicator)
    }

    /// Errors of `priority` in the last minute.
    #[must_use]
    pub fn priority_last_1m(&self, priority: u8) -> u64 {
        self.indicators
            .iter()
            .filter(|i| i.indicator.priority() == priority)
            .map(|i| i.last_1m)
            .sum()
    }

    /// Errors of `priority` since the counters started.
    #[must_use]
    pub fn priority_count(&self, priority: u8) -> u64 {
        self.indicators
            .iter()
            .filter(|i| i.indicator.priority() == priority)
            .map(|i| i.count)
            .sum()
    }

    /// Whether an indicator of `priority` is in error now.
    #[must_use]
    pub fn priority_in_error(&self, priority: u8) -> bool {
        self.indicators
            .iter()
            .any(|i| i.indicator.priority() == priority && i.status == IndicatorStatus::Error)
    }

    /// The indicators of `priority` that are in error now.
    #[must_use]
    pub fn in_error(&self, priority: u8) -> Vec<Indicator> {
        self.indicators
            .iter()
            .filter(|i| i.indicator.priority() == priority && i.status == IndicatorStatus::Error)
            .map(|i| i.indicator)
            .collect()
    }
}

/// Errors per indicator counted while one batch is analyzed.
pub(crate) type Tally = [u32; INDICATORS];

#[inline]
pub(crate) fn bump(tally: &mut Tally, indicator: Indicator) {
    if let Some(n) = tally.get_mut(indicator.index()) {
        *n = n.saturating_add(1);
    }
}

/// Error counts in time buckets: four of 15 s and sixty of one minute, keyed by bucket number
/// so stale buckets need no rolling.
#[derive(Debug, Clone)]
struct Rates {
    quarter: [(u64, u32); 4],
    minute: [(u64, u32); 60],
}

impl Rates {
    fn new() -> Self {
        Self {
            quarter: [(u64::MAX, 0); 4],
            minute: [(u64::MAX, 0); 60],
        }
    }

    fn add(&mut self, now_s: u64, n: u32) {
        fn slot<const N: usize>(ring: &mut [(u64, u32); N], id: u64, n: u32) {
            let len = N as u64;
            if let Some(e) = ring.get_mut(usize::try_from(id % len).unwrap_or(0)) {
                if e.0 != id {
                    *e = (id, 0);
                }
                e.1 = e.1.saturating_add(n);
            }
        }
        slot(&mut self.quarter, now_s / 15, n);
        slot(&mut self.minute, now_s / 60, n);
    }

    /// Errors in the last minute, 15 minutes and hour.
    fn sums(&self, now_s: u64) -> (u64, u64, u64) {
        let q = now_s / 15;
        let m = now_s / 60;
        let within = |id: u64, cur: u64, n: u64| id != u64::MAX && id <= cur && cur - id < n;
        let one = self
            .quarter
            .iter()
            .filter(|(id, _)| within(*id, q, 4))
            .map(|(_, n)| u64::from(*n))
            .sum();
        let fifteen = self
            .minute
            .iter()
            .filter(|(id, _)| within(*id, m, 15))
            .map(|(_, n)| u64::from(*n))
            .sum();
        let hour = self
            .minute
            .iter()
            .filter(|(id, _)| within(*id, m, 60))
            .map(|(_, n)| u64::from(*n))
            .sum();
        (one, fifteen, hour)
    }
}

/// Counters of one indicator.
#[derive(Debug, Clone, Default)]
struct Count {
    count: u64,
    first_ms: Option<u64>,
    last_ms: Option<u64>,
    /// Arrival time of the last error, analyzer nanoseconds.
    last_ns: Option<u64>,
    /// Allocated on the first error only.
    rates: Option<Box<Rates>>,
}

/// The time a table (or PID) was last seen and whether its current gap was reported.
/// 16 bytes: [`Gap::NEVER`] stands for "not seen yet".
#[derive(Debug, Clone, Copy)]
struct Gap {
    seen: u64,
    open: bool,
}

impl Default for Gap {
    fn default() -> Self {
        Self {
            seen: Self::NEVER,
            open: false,
        }
    }
}

impl Gap {
    const NEVER: u64 = u64::MAX;

    fn started(now: u64) -> Self {
        Self {
            seen: now,
            open: false,
        }
    }

    /// When the table was last seen.
    fn last(self) -> Option<u64> {
        (self.seen != Self::NEVER).then_some(self.seen)
    }

    /// The table arrived; true when the interval was too long and not reported yet.
    fn arrive(&mut self, now: u64, floor: u64, limit: u64) -> bool {
        let late = !self.open
            && self
                .last()
                .is_some_and(|l| now.saturating_sub(l.max(floor)) > tolerant(limit));
        self.seen = now;
        self.open = false;
        late
    }

    /// True once when the table is overdue.
    fn check(&mut self, now: u64, floor: u64, limit: u64) -> bool {
        if !self.open
            && self
                .last()
                .is_some_and(|l| now.saturating_sub(l.max(floor)) > tolerant(limit))
        {
            self.open = true;
            return true;
        }
        false
    }
}

/// PCR accuracy estimate of one PCR PID: the deviation of each PCR step from the step the
/// byte distance predicts at the (smoothed) multiplex rate.
#[derive(Debug, Clone, Copy, Default)]
struct PcrAc {
    last: Option<(u64, u64)>,
    /// 27 MHz ticks per packet.
    rate: f64,
}

impl PcrAc {
    /// Feeds a PCR (`ticks`) of packet `index`; `continuous` is false after a discontinuity.
    /// Returns the inaccuracy estimate in nanoseconds.
    fn push(&mut self, ticks: u64, index: u64, continuous: bool) -> Option<u64> {
        let prev = self.last.replace((ticks, index));
        if !continuous {
            return None;
        }
        let (pt, pi) = prev?;
        let packets = index.checked_sub(pi).filter(|&p| p > 0)?;
        #[allow(clippy::cast_precision_loss)]
        let (dt, packets) = (((ticks + PCR_WRAP - pt) % PCR_WRAP) as f64, packets as f64);
        let inst = dt / packets;
        if self.rate <= 0.0 {
            self.rate = inst;
            return None;
        }
        let err = (dt - self.rate * packets).abs() * 1000.0 / 27.0;
        self.rate += (inst - self.rate) / 32.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(err.min(1e15) as u64)
    }
}

/// The clock the interval rules run on (see the module docs, "Time base"): continuous and
/// never backwards, advanced by the reference PCR while there is one and by the arrival time
/// otherwise.
#[derive(Debug, Clone, Copy)]
struct StreamClock {
    /// Clock time at the anchor, nanoseconds.
    t: u64,
    /// Packet index of the anchor.
    index: u64,
    /// Arrival time of the anchor (with a PCR: of the last reference PCR, or of the data
    /// that came back after a silence).
    arrival: u64,
    /// Last value of the reference PCR, 27 MHz ticks.
    pcr_ticks: u64,
    /// PCR tracker slot of the reference PCR; [`StreamClock::NO_PCR`] while the clock follows
    /// the arrival time.
    pcr_slot: u8,
    /// Nanoseconds per packet between the last two reference PCRs (0: not known yet).
    ns_per_packet: f32,
    /// Latest time handed out.
    high: u64,
    /// Data came back after a silence: the next reference PCR tells whether the stream went
    /// on (a normal step) or the source restarted (any other step).
    resume: bool,
}

impl Default for StreamClock {
    fn default() -> Self {
        Self {
            t: 0,
            index: 0,
            arrival: 0,
            pcr_ticks: 0,
            pcr_slot: Self::NO_PCR,
            ns_per_packet: 0.0,
            high: 0,
            resume: false,
        }
    }
}

impl StreamClock {
    /// No reference PCR (PCR tracker slots are below [`super::pcr::MAX_PCR_PIDS`]).
    const NO_PCR: u8 = u8::MAX;

    /// Whether a reference PCR drives the clock.
    fn has_pcr(&self) -> bool {
        self.pcr_slot != Self::NO_PCR
    }

    /// The time of packet `index` that arrived at `arrival`.
    fn at(&mut self, index: u64, arrival: u64) -> u64 {
        let t = if self.has_pcr() {
            #[allow(clippy::cast_precision_loss)]
            let ahead = index.saturating_sub(self.index) as f64 * f64::from(self.ns_per_packet);
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let ahead = ahead.min(PCR_EXTRAPOLATE_NS as f64) as u64;
            self.t + ahead
        } else {
            self.t + arrival.saturating_sub(self.arrival)
        };
        self.high = self.high.max(t);
        self.high
    }

    /// Moves the anchor to packet `index` at clock time `t`.
    fn anchor(&mut self, t: u64, index: u64, arrival: u64) {
        self.t = t;
        self.index = index;
        self.arrival = arrival;
        self.high = self.high.max(t);
    }

    /// A PCR of tracker `slot` in packet `index`; `continuous` is false for the first PCR of
    /// the PID and after any discontinuity. Returns the clock time when the PCR showed that
    /// the source restarted after a silence (the new floor of the timeouts).
    fn pcr(
        &mut self,
        slot: usize,
        ticks: u64,
        continuous: bool,
        index: u64,
        arrival: u64,
    ) -> Option<u64> {
        let Ok(slot) = u8::try_from(slot) else {
            return None;
        };
        if slot == Self::NO_PCR {
            return None;
        }
        if !self.has_pcr() {
            // A first reference PCR (or one after the old one went away).
            let t = self.at(index, arrival);
            self.anchor(t, index, arrival);
            self.pcr_slot = slot;
            self.pcr_ticks = ticks;
            self.ns_per_packet = 0.0;
            self.resume = false;
            return None;
        }
        if self.pcr_slot != slot {
            return None;
        }
        let mut floor = None;
        let t = if continuous {
            let step = ((ticks + PCR_WRAP - self.pcr_ticks) % PCR_WRAP).saturating_mul(1000) / 27;
            let packets = index.saturating_sub(self.index);
            if packets > 0 {
                #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
                let rate = (step as f64 / packets as f64) as f32;
                self.ns_per_packet = rate;
            }
            (self.t + step).max(self.high)
        } else {
            // A jump: the stream time goes on from here, without the jump.
            let t = self.at(index, arrival);
            if self.resume {
                floor = Some(t);
            }
            t
        };
        self.resume = false;
        self.anchor(t, index, arrival);
        self.pcr_ticks = ticks;
        floor
    }

    /// A batch arrives at `arrival`; `last` is the arrival of the packets before and `silent`
    /// tells that nothing came for [`SILENCE_NS`] before it.
    fn begin_batch(&mut self, index: u64, arrival: u64, last: Option<u64>, silent: bool) {
        // Packets kept coming for a second without a reference PCR: follow the arrival.
        if self.has_pcr()
            && let Some(last) = last
            && last.saturating_sub(self.arrival) > PCR_LOST_NS
        {
            let t = self.at(index, last);
            self.anchor(t, index, last);
            self.pcr_slot = Self::NO_PCR;
            self.resume = false;
        }
        if silent && self.has_pcr() {
            self.resume = true;
            self.arrival = arrival;
        }
    }

    fn time_base(&self) -> TimeBase {
        if self.has_pcr() {
            TimeBase::Pcr
        } else {
            TimeBase::Arrival
        }
    }
}

/// EIT present/following of one service: when sections 0 and 1 were last seen.
#[derive(Debug, Clone, Copy)]
struct PfState {
    born: u64,
    s0: Option<u64>,
    s1: Option<u64>,
    open: bool,
}

/// A PID a PMT refers to, for `PID_error`.
#[derive(Debug, Clone, Copy)]
struct RefPid {
    pid: u16,
    missing_ns: u64,
    open: bool,
}

/// What the analyzer tells [`Tr101290`] when a window closes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WindowFacts<'a> {
    /// Analyzer nanoseconds.
    pub now: u64,
    /// Length of the window.
    pub elapsed_ns: u64,
    /// PIDs that had packets in the window and that the PSI does not refer to.
    pub present: &'a [u16],
    /// A scrambled packet was seen in the window.
    pub scrambled: bool,
    /// Bit rate of the window.
    pub bps: u64,
    /// Null packets were seen in the window.
    pub null_packets: bool,
}

/// What the analyzer tells [`Tr101290`] about the PAT/PMT after a change.
#[derive(Debug, Default)]
pub(crate) struct PsiRefs {
    /// PMT PIDs of the expected programs (`PMT_error_2`).
    pub pmt_pids: Vec<u16>,
    /// PIDs with regular data of the expected programs: PCR, video and audio (`PID_error`).
    pub expected_pids: Vec<u16>,
    /// Video and audio PIDs of the expected programs (`PTS_error`).
    pub pts_pids: Vec<u16>,
    /// Every PID the PAT and the PMTs refer to: PMT, elementary, PCR and ECM PIDs of all
    /// programs (`Unreferenced_PID`).
    pub referenced_pids: Vec<u16>,
    /// Network PID of the PAT.
    pub nit_pid: Option<u16>,
    /// The PAT and the PMT of every expected program were received.
    pub complete: bool,
}

/// The TR 101 290 state of one analyzer. See the module docs.
#[derive(Debug)]
pub struct Tr101290 {
    counts: Vec<Count>,
    since_ms: u64,
    // --- timing ---
    /// Packets seen (byte position for the PCR accuracy and the stream clock).
    pub(crate) packet_index: u64,
    /// The clock the interval rules run on.
    clock: StreamClock,
    /// Arrival of the last packet.
    last_packet_ns: Option<u64>,
    /// Timeouts never count time before this (traffic resumed), stream clock.
    floor_ns: u64,
    next_check_ns: u64,
    // --- sync ---
    in_sync: bool,
    bad_run: u8,
    good_run: u8,
    // --- PSI ---
    pat: Gap,
    pmts: Vec<(u16, Gap)>,
    referenced: Vec<RefPid>,
    pts: Vec<(u16, Option<u64>)>,
    /// Sorted PIDs something refers to.
    known: Vec<u16>,
    emm: Vec<u16>,
    /// PIDs the PAT and PMTs refer to (PMT, elementary, PCR and ECM PIDs).
    psi_pids: Vec<u16>,
    psi_complete: bool,
    // --- PCR ---
    pcr_ac: Vec<PcrAc>,
    pcr_ac_window_max: Option<u64>,
    constant_bitrate: bool,
    last_window_bps: u64,
    // --- CAT ---
    cat_seen: bool,
    cat_open: bool,
    // --- SI ---
    nit_pid: u16,
    nit_actual: Gap,
    nit_other: HashMap<u16, Gap>,
    sdt_actual: Gap,
    sdt_other: HashMap<u32, Gap>,
    bat: HashMap<u16, Gap>,
    eit_actual: Gap,
    eit_other: Gap,
    eit_pf: HashMap<u64, PfState>,
    tdt: Gap,
    tot: Gap,
    rst_seen: bool,
    rst_asm: Option<Box<SectionAssembler>>,
    /// Last arrival per SI section (table id, extension, ids, section number).
    sections: HashMap<u64, u64>,
    // --- unreferenced ---
    /// Unreferenced PIDs of the previous window, sorted.
    unref_prev: Vec<u16>,
    /// Unreferenced PIDs already counted, sorted.
    unref_open: Vec<u16>,
    unreferenced: Vec<u16>,
    missing: Vec<u16>,
    revision: u64,
    /// The last report, with revision 0 (to see whether anything changed).
    last_published: Option<Box<Tr101290Snapshot>>,
}

impl Default for Tr101290 {
    fn default() -> Self {
        Self::new()
    }
}

/// Unix milliseconds now.
fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn u16_at(s: &[u8], at: usize) -> u16 {
    match (s.get(at), s.get(at + 1)) {
        (Some(&a), Some(&b)) => u16::from_be_bytes([a, b]),
        _ => 0,
    }
}

/// Whether a section with `table_id` carries a CRC_32 TR 101 290 checks (`CRC_error`).
fn crc_checked(table_id: u8) -> bool {
    matches!(
        table_id,
        TABLE_ID_PAT
            | TABLE_ID_CAT
            | TABLE_ID_PMT
            | TABLE_ID_NIT_ACTUAL
            | TABLE_ID_NIT_OTHER
            | TABLE_ID_SDT_ACTUAL
            | TABLE_ID_SDT_OTHER
            | TABLE_ID_BAT
            | TABLE_ID_EIT_PF_ACTUAL
            | TABLE_ID_EIT_PF_OTHER
            | TABLE_ID_EIT_SCHEDULE_FIRST..=TABLE_ID_EIT_SCHEDULE_LAST | TABLE_ID_TOT
    )
}

/// Whether the CRC_32 at the end of `section` matches its content.
fn crc_ok(section: &[u8]) -> bool {
    let Some(split) = section.len().checked_sub(4).filter(|&n| n >= 3) else {
        return false;
    };
    let (data, tail) = section.split_at(split);
    <[u8; 4]>::try_from(tail).is_ok_and(|t| u32::from_be_bytes(t) == crc32_mpeg2(data))
}

/// The CA PIDs of the CA descriptors (tag 9) in a raw descriptor loop.
fn ca_pids_in_loop(mut bytes: &[u8], out: &mut Vec<u16>) {
    while let [tag, len, rest @ ..] = bytes {
        let len = usize::from(*len);
        let Some((body, next)) = rest.split_at_checked(len) else {
            return;
        };
        if *tag == 0x09 && body.len() >= 4 {
            out.push(u16_at(body, 2) & 0x1FFF);
        }
        bytes = next;
    }
}

/// The CA PIDs of parsed descriptors.
pub(crate) fn ca_pids(descriptors: &[gammity_ts::Descriptor], out: &mut Vec<u16>) {
    for d in descriptors {
        if d.tag == 0x09 && d.data.len() >= 4 {
            out.push(u16_at(&d.data, 2) & 0x1FFF);
        }
    }
}

/// Key of one SI section for the minimum interval.
fn section_key(table_id: u8, s: &[u8]) -> u64 {
    let ext = u64::from(u16_at(s, 3));
    let number = u64::from(s.get(6).copied().unwrap_or(0));
    let extra = match table_id {
        TABLE_ID_SDT_ACTUAL | TABLE_ID_SDT_OTHER => u64::from(u16_at(s, 8)),
        TABLE_ID_EIT_PF_ACTUAL..=TABLE_ID_EIT_SCHEDULE_LAST => {
            u64::from(u16_at(s, 8)) << 16 | u64::from(u16_at(s, 10))
        }
        _ => 0,
    };
    match table_id {
        TABLE_ID_TDT | TABLE_ID_TOT | TABLE_ID_RST => u64::from(table_id) << 56,
        _ => u64::from(table_id) << 56 | ext << 40 | extra << 8 | number,
    }
}

impl Tr101290 {
    /// An empty state; the counters start now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            counts: vec![Count::default(); INDICATORS],
            since_ms: wall_ms(),
            packet_index: 0,
            clock: StreamClock::default(),
            last_packet_ns: None,
            floor_ns: 0,
            next_check_ns: 0,
            in_sync: true,
            bad_run: 0,
            good_run: 0,
            pat: Gap::default(),
            pmts: Vec::new(),
            referenced: Vec::new(),
            pts: Vec::new(),
            known: Vec::new(),
            emm: Vec::new(),
            psi_pids: Vec::new(),
            psi_complete: false,
            pcr_ac: Vec::new(),
            pcr_ac_window_max: None,
            constant_bitrate: false,
            last_window_bps: 0,
            cat_seen: false,
            cat_open: false,
            nit_pid: PID_NIT,
            nit_actual: Gap::default(),
            nit_other: HashMap::new(),
            sdt_actual: Gap::default(),
            sdt_other: HashMap::new(),
            bat: HashMap::new(),
            eit_actual: Gap::default(),
            eit_other: Gap::default(),
            eit_pf: HashMap::new(),
            tdt: Gap::default(),
            tot: Gap::default(),
            rst_seen: false,
            rst_asm: None,
            sections: HashMap::new(),
            unref_prev: Vec::new(),
            unref_open: Vec::new(),
            unreferenced: Vec::new(),
            missing: Vec::new(),
            revision: 0,
            last_published: None,
        }
    }

    /// Clears the counters (not the timing state): they start again now.
    pub fn reset_counts(&mut self) {
        for c in &mut self.counts {
            *c = Count::default();
        }
        self.since_ms = wall_ms();
        self.last_published = None;
    }

    /// Forgets the timing state (input restart, input switch); the counters stay.
    pub fn reset_timing(&mut self) {
        let counts = std::mem::take(&mut self.counts);
        let since = self.since_ms;
        let index = self.packet_index;
        let rev = self.revision;
        *self = Self::new();
        self.counts = counts;
        self.since_ms = since;
        self.packet_index = index;
        self.revision = rev;
    }

    // ------------------------------------------------------------------ packet path

    /// A packet whose sync byte is wrong; true when sync is lost by it.
    #[inline]
    pub(crate) fn sync_bad(&mut self) -> bool {
        self.good_run = 0;
        self.bad_run = self.bad_run.saturating_add(1);
        if self.in_sync && self.bad_run >= 2 {
            self.in_sync = false;
            return true;
        }
        false
    }

    /// A packet with a good sync byte.
    #[inline]
    pub(crate) fn sync_good(&mut self) {
        self.bad_run = 0;
        if !self.in_sync {
            self.good_run = self.good_run.saturating_add(1);
            if self.good_run >= 5 {
                self.in_sync = true;
            }
        }
    }

    /// A PES unit start with a PTS on `pid` in packet [`Self::packet_index`], arrived at
    /// `arrival`.
    #[inline]
    pub(crate) fn pts(&mut self, pid: u16, arrival: u64, tally: &mut Tally) {
        let Ok(i) = self.pts.binary_search_by_key(&pid, |(p, _)| *p) else {
            return;
        };
        let now = self.clock.at(self.packet_index, arrival);
        if let Some((_, last)) = self.pts.get_mut(i)
            && let Some(l) = last.replace(now)
            && now.saturating_sub(l.max(self.floor_ns)) > tolerant(PTS_INTERVAL_NS)
        {
            bump(tally, Indicator::PtsError);
        }
    }

    /// Whether PTS intervals are checked on `pid`.
    #[inline]
    pub(crate) fn wants_pts(&self, pid: u16) -> bool {
        !self.pts.is_empty() && self.pts.binary_search_by_key(&pid, |(p, _)| *p).is_ok()
    }

    /// A PCR of PCR tracker `slot` in packet [`Self::packet_index`], arrived at `arrival`;
    /// `continuous` is false for the first PCR and after a discontinuity.
    #[inline]
    pub(crate) fn pcr(
        &mut self,
        slot: usize,
        ticks: u64,
        continuous: bool,
        arrival: u64,
        tally: &mut Tally,
    ) {
        if let Some(floor) = self
            .clock
            .pcr(slot, ticks, continuous, self.packet_index, arrival)
        {
            self.floor_ns = floor;
        }
        if self.pcr_ac.len() <= slot {
            self.pcr_ac.resize(slot + 1, PcrAc::default());
        }
        let index = self.packet_index;
        if let Some(ac) = self.pcr_ac.get_mut(slot)
            && let Some(err) = ac.push(ticks, index, continuous)
        {
            self.pcr_ac_window_max = Some(self.pcr_ac_window_max.unwrap_or(0).max(err));
            if self.constant_bitrate && err > PCR_ACCURACY_NS {
                bump(tally, Indicator::PcrAccuracyError);
            }
        }
    }

    /// A packet of the RST PID, arrived at `arrival`.
    pub(crate) fn rst_packet(&mut self, packet: &TsPacket<'_>, arrival: u64, tally: &mut Tally) {
        let mut asm = self.rst_asm.take().unwrap_or_default();
        asm.push(packet, |section| {
            self.on_section(PID_RST, section, arrival, tally)
        });
        self.rst_asm = Some(asm);
    }

    /// A complete section of PID `pid` (PAT, a PMT PID, CAT or an SI PID) that ended in
    /// packet [`Self::packet_index`], arrived at `arrival`.
    pub(crate) fn on_section(&mut self, pid: u16, s: &[u8], arrival: u64, tally: &mut Tally) {
        let Some(&table_id) = s.first() else {
            return;
        };
        let now = self.clock.at(self.packet_index, arrival);
        if crc_checked(table_id) && !crc_ok(s) {
            bump(tally, Indicator::CrcError);
            return;
        }
        // Sections with current_next_indicator 0 announce a table; they do not repeat one.
        let long = s.get(1).is_some_and(|b| b & 0x80 != 0);
        let current = !long || s.get(5).is_some_and(|b| b & 0x01 != 0);
        if pid == 0 {
            // Another table id on PID 0, or a PAT that came too late.
            if table_id != TABLE_ID_PAT
                || (current && self.pat.arrive(now, self.floor_ns, PAT_INTERVAL_NS))
            {
                bump(tally, Indicator::PatError2);
            }
            return;
        }
        if table_id == TABLE_ID_PMT {
            if current
                && let Some((_, gap)) = self.pmts.iter_mut().find(|(p, _)| *p == pid)
                && gap.arrive(now, self.floor_ns, PMT_INTERVAL_NS)
            {
                bump(tally, Indicator::PmtError2);
            }
            return;
        }
        if pid == PID_CAT {
            if table_id == TABLE_ID_CAT {
                self.cat_seen = true;
                self.cat_open = false;
                self.emm.clear();
                ca_pids_in_loop(
                    s.get(8..s.len().saturating_sub(4)).unwrap_or_default(),
                    &mut self.emm,
                );
                self.rebuild_known();
            } else {
                bump(tally, Indicator::CatError);
            }
            return;
        }
        if table_id == TABLE_ID_ST || !current {
            return;
        }
        let floor = self.floor_ns;
        match pid {
            PID_RST => {
                if table_id == TABLE_ID_RST {
                    self.rst_seen = true;
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::RstError);
                    }
                } else {
                    bump(tally, Indicator::RstError);
                }
            }
            PID_SDT => match table_id {
                TABLE_ID_SDT_ACTUAL => {
                    if self.sdt_actual.arrive(now, floor, SDT_ACTUAL_INTERVAL_NS) {
                        bump(tally, Indicator::SdtActualError);
                    }
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::SdtActualError);
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                TABLE_ID_SDT_OTHER => {
                    let key = u32::from(u16_at(s, 3)) << 16 | u32::from(u16_at(s, 8));
                    if arrive_in(&mut self.sdt_other, key, now, floor, SDT_OTHER_INTERVAL_NS) {
                        bump(tally, Indicator::SdtOtherError);
                    }
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                TABLE_ID_BAT => {
                    if arrive_in(
                        &mut self.bat,
                        u16_at(s, 3),
                        now,
                        floor,
                        SDT_OTHER_INTERVAL_NS,
                    ) | self.too_soon(table_id, s, now)
                    {
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                _ => bump(tally, Indicator::SdtActualError),
            },
            PID_EIT => match table_id {
                TABLE_ID_EIT_PF_ACTUAL => {
                    if self.eit_actual.arrive(now, floor, EIT_ACTUAL_INTERVAL_NS) {
                        bump(tally, Indicator::EitActualError);
                    }
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::EitActualError);
                        bump(tally, Indicator::SiRepetitionError);
                    }
                    let key = u64::from(u16_at(s, 3)) << 32
                        | u64::from(u16_at(s, 8)) << 16
                        | u64::from(u16_at(s, 10));
                    let number = s.get(6).copied().unwrap_or(0);
                    if self.eit_pf.len() < MAX_TRACKED || self.eit_pf.contains_key(&key) {
                        let pf = self.eit_pf.entry(key).or_insert(PfState {
                            born: now,
                            s0: None,
                            s1: None,
                            open: false,
                        });
                        match number {
                            0 => pf.s0 = Some(now),
                            1 => pf.s1 = Some(now),
                            _ => {}
                        }
                    }
                }
                TABLE_ID_EIT_PF_OTHER => {
                    if self.eit_other.arrive(now, floor, EIT_OTHER_INTERVAL_NS) {
                        bump(tally, Indicator::EitOtherError);
                    }
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                TABLE_ID_EIT_SCHEDULE_FIRST..=TABLE_ID_EIT_SCHEDULE_LAST => {
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                _ => bump(tally, Indicator::EitActualError),
            },
            PID_TDT => match table_id {
                TABLE_ID_TDT => {
                    if self.tdt.arrive(now, floor, TDT_INTERVAL_NS) {
                        bump(tally, Indicator::TdtError);
                    }
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::TdtError);
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                TABLE_ID_TOT => {
                    if self.tot.arrive(now, floor, TDT_INTERVAL_NS)
                        | self.too_soon(table_id, s, now)
                    {
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                _ => bump(tally, Indicator::TdtError),
            },
            p if p == self.nit_pid => match table_id {
                TABLE_ID_NIT_ACTUAL => {
                    if self.nit_actual.arrive(now, floor, NIT_INTERVAL_NS) {
                        bump(tally, Indicator::NitActualError);
                    }
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::NitActualError);
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                TABLE_ID_NIT_OTHER => {
                    if arrive_in(
                        &mut self.nit_other,
                        u16_at(s, 3),
                        now,
                        floor,
                        NIT_INTERVAL_NS,
                    ) {
                        bump(tally, Indicator::NitOtherError);
                    }
                    if self.too_soon(table_id, s, now) {
                        bump(tally, Indicator::SiRepetitionError);
                    }
                }
                _ => bump(tally, Indicator::NitActualError),
            },
            _ => {}
        }
    }

    /// Whether this SI section came less than 25 ms after its previous copy.
    fn too_soon(&mut self, table_id: u8, s: &[u8], now: u64) -> bool {
        let key = section_key(table_id, s);
        if self.sections.len() >= MAX_TRACKED && !self.sections.contains_key(&key) {
            return false;
        }
        self.sections
            .insert(key, now)
            .is_some_and(|last| now.saturating_sub(last) < SI_MIN_INTERVAL_NS)
    }

    // ------------------------------------------------------------------ PSI changes

    /// Follows a PAT/PMT change that arrived at `arrival`.
    pub(crate) fn set_psi(&mut self, refs: PsiRefs, arrival: u64) {
        let now = self.clock.at(self.packet_index, arrival);
        self.nit_pid = refs.nit_pid.unwrap_or(PID_NIT) & 0x1FFF;
        let old = std::mem::take(&mut self.pmts);
        self.pmts = refs
            .pmt_pids
            .iter()
            .map(|&pid| {
                let gap = old
                    .iter()
                    .find(|(p, _)| *p == pid)
                    .map_or_else(|| Gap::started(now), |(_, g)| *g);
                (pid, gap)
            })
            .collect();
        self.pmts.sort_unstable_by_key(|(p, _)| *p);
        self.pmts.dedup_by_key(|(p, _)| *p);
        let old = std::mem::take(&mut self.referenced);
        let mut es = refs.expected_pids;
        es.sort_unstable();
        es.dedup();
        self.referenced = es
            .iter()
            .filter(|&&pid| pid != 0x1FFF)
            .map(|&pid| {
                old.iter()
                    .find(|r| r.pid == pid)
                    .copied()
                    .unwrap_or(RefPid {
                        pid,
                        missing_ns: 0,
                        open: false,
                    })
            })
            .collect();
        let old = std::mem::take(&mut self.pts);
        let mut pts = refs.pts_pids;
        pts.sort_unstable();
        pts.dedup();
        self.pts = pts
            .into_iter()
            .map(|pid| {
                let last = old.iter().find(|(p, _)| *p == pid).and_then(|(_, l)| *l);
                (pid, last)
            })
            .collect();
        self.psi_complete = refs.complete;
        self.psi_pids = refs.referenced_pids;
        self.rebuild_known();
    }

    /// The PIDs something refers to (for `Unreferenced_PID`).
    fn rebuild_known(&mut self) {
        self.known.clear();
        self.known
            .extend(self.psi_pids.iter().chain(&self.emm).map(|p| p & 0x1FFF));
        self.known.push(self.nit_pid);
        self.known.sort_unstable();
        self.known.dedup();
    }

    /// Whether `pid` is referenced by the PAT, a PMT or the CAT.
    #[inline]
    pub(crate) fn is_known(&self, pid: u16) -> bool {
        self.known.binary_search(&pid).is_ok()
    }

    /// Whether the PAT and every PMT it lists were received.
    pub(crate) fn psi_complete(&self) -> bool {
        self.psi_complete
    }

    // ------------------------------------------------------------------ per batch

    /// Starts a batch that arrived at `arrival`, before its packets are looked at.
    pub(crate) fn begin_batch(&mut self, arrival: u64) {
        let silent = self
            .last_packet_ns
            .is_none_or(|l| arrival.saturating_sub(l) > SILENCE_NS);
        self.clock
            .begin_batch(self.packet_index, arrival, self.last_packet_ns, silent);
        if silent {
            // Nothing arrived for a while: should this batch bring data, the timeouts count
            // from now (an empty batch during the silence only moves the floor along). On the
            // PCR clock the next PCR decides: a normal step means the stream simply went on
            // (an HLS segment after the pause between fetches) and the floor stays.
            let now = self.clock.at(self.packet_index, arrival);
            if !self.clock.has_pcr() {
                self.floor_ns = now;
            }
            if self.pat.last().is_none() {
                self.pat = Gap::started(now);
            }
        }
    }

    /// Takes the errors of one batch of `packets` packets that arrived at `now`.
    pub(crate) fn batch(&mut self, packets: u64, tally: &Tally, now: u64) {
        if packets > 0 {
            self.last_packet_ns = Some(now);
        }
        let mut wall = None;
        for (i, &n) in tally.iter().enumerate() {
            if n > 0 {
                let ms = *wall.get_or_insert_with(wall_ms);
                self.record(i, n, now, ms);
            }
        }
        if now >= self.next_check_ns {
            self.next_check_ns = now + CHECK_EVERY_NS;
            self.check(now);
        }
    }

    fn record(&mut self, index: usize, n: u32, now: u64, wall: u64) {
        let Some(c) = self.counts.get_mut(index) else {
            return;
        };
        c.count = c.count.saturating_add(u64::from(n));
        c.first_ms.get_or_insert(wall);
        c.last_ms = Some(wall);
        c.last_ns = Some(now);
        c.rates
            .get_or_insert_with(|| Box::new(Rates::new()))
            .add(now / S, n);
    }

    fn record_one(&mut self, indicator: Indicator, now: u64) {
        self.record(indicator.index(), 1, now, wall_ms());
    }

    /// Whether data arrives (timeouts are only checked then).
    fn live(&self, now: u64) -> bool {
        self.last_packet_ns
            .is_some_and(|l| now.saturating_sub(l) <= SILENCE_NS)
    }

    /// The timeouts, at arrival time `arrival`.
    fn check(&mut self, arrival: u64) {
        if !self.live(arrival) {
            return;
        }
        let now = self.clock.at(self.packet_index, arrival);
        let floor = self.floor_ns;
        let mut hits: Vec<Indicator> = Vec::new();
        if self.pat.check(now, floor, PAT_INTERVAL_NS) {
            hits.push(Indicator::PatError2);
        }
        for (_, gap) in &mut self.pmts {
            if gap.check(now, floor, PMT_INTERVAL_NS) {
                hits.push(Indicator::PmtError2);
            }
        }
        for (gap, limit, ind) in [
            (
                &mut self.nit_actual,
                NIT_INTERVAL_NS,
                Indicator::NitActualError,
            ),
            (
                &mut self.sdt_actual,
                SDT_ACTUAL_INTERVAL_NS,
                Indicator::SdtActualError,
            ),
            (
                &mut self.eit_actual,
                EIT_ACTUAL_INTERVAL_NS,
                Indicator::EitActualError,
            ),
            (
                &mut self.eit_other,
                EIT_OTHER_INTERVAL_NS,
                Indicator::EitOtherError,
            ),
            (&mut self.tdt, TDT_INTERVAL_NS, Indicator::TdtError),
            (&mut self.tot, TDT_INTERVAL_NS, Indicator::SiRepetitionError),
        ] {
            if gap.check(now, floor, limit) {
                hits.push(ind);
            }
        }
        for gap in self.nit_other.values_mut() {
            if gap.check(now, floor, NIT_INTERVAL_NS) {
                hits.push(Indicator::NitOtherError);
            }
        }
        for gap in self.sdt_other.values_mut() {
            if gap.check(now, floor, SDT_OTHER_INTERVAL_NS) {
                hits.push(Indicator::SdtOtherError);
            }
        }
        for gap in self.bat.values_mut() {
            if gap.check(now, floor, SDT_OTHER_INTERVAL_NS) {
                hits.push(Indicator::SiRepetitionError);
            }
        }
        // EIT_PF_error (TR 101 290 3.6.c): when either section of a p/f sub-table is there,
        // both should be. A section is missing when it stayed away for two repetition periods
        // while the other section still comes; how late a section is, is EIT_actual_error.
        for pf in self.eit_pf.values_mut() {
            let newest = pf.s0.max(pf.s1);
            let oldest = match (pf.s0, pf.s1) {
                (Some(a), Some(b)) => a.min(b),
                _ => pf.born,
            };
            let missing = newest.is_some_and(|n| {
                now.saturating_sub(n.max(floor)) <= tolerant(EIT_ACTUAL_INTERVAL_NS)
            }) && now.saturating_sub(oldest.max(floor)) > tolerant(EIT_PF_MISSING_NS);
            if missing && !pf.open {
                pf.open = true;
                hits.push(Indicator::EitPfError);
            } else if !missing {
                pf.open = false;
            }
        }
        for ind in hits {
            self.record_one(ind, arrival);
        }
    }

    // ------------------------------------------------------------------ per window

    /// Closes a window of `elapsed_ns`: `PID_error` (from `seen`, which tells whether a PID
    /// had packets in the window), `Unreferenced_PID` (`present` lists the PIDs seen in the
    /// window), `CAT_error` and the constant bit rate guess.
    pub(crate) fn window(&mut self, w: &WindowFacts<'_>, seen: impl Fn(u16) -> bool) {
        let WindowFacts {
            now,
            elapsed_ns,
            present,
            scrambled,
            bps,
            null_packets,
        } = *w;
        let live = self.live(now);
        // Constant bit rate: null packets and a rate within 2 % of the previous window (a
        // window closes with the batch that ends it, so its length varies a little).
        let prev = std::mem::replace(&mut self.last_window_bps, bps);
        self.constant_bitrate = null_packets && bps > 0 && prev.abs_diff(bps) <= bps / 50;
        let mut hits = 0u32;
        self.missing.clear();
        for r in &mut self.referenced {
            if seen(r.pid) {
                r.missing_ns = 0;
                r.open = false;
            } else if live {
                r.missing_ns = r.missing_ns.saturating_add(elapsed_ns);
                if r.missing_ns >= PID_TIMEOUT_NS {
                    if !r.open {
                        r.open = true;
                        hits += 1;
                    }
                    if self.missing.len() < MAX_LISTED_PIDS {
                        self.missing.push(r.pid);
                    }
                }
            }
        }
        for _ in 0..hits {
            self.record_one(Indicator::PidError, now);
        }
        // Unreferenced: present in this window and the previous one while the PSI is known.
        let mut current: Vec<u16> = Vec::new();
        self.unreferenced.clear();
        if self.psi_complete {
            for &pid in present {
                if pid < 0x20 || pid == 0x1FFF || self.is_known(pid) || current.len() >= MAX_TRACKED
                {
                    continue;
                }
                current.push(pid);
            }
            current.sort_unstable();
            current.dedup();
            for &pid in &current {
                if self.unref_prev.binary_search(&pid).is_err() {
                    continue;
                }
                if self.unreferenced.len() < MAX_LISTED_PIDS {
                    self.unreferenced.push(pid);
                }
                if let Err(at) = self.unref_open.binary_search(&pid) {
                    self.unref_open.insert(at, pid);
                    self.record_one(Indicator::UnreferencedPid, now);
                }
            }
        }
        self.unref_open
            .retain(|pid| current.binary_search(pid).is_ok());
        self.unref_prev = current;
        // CAT: scrambled packets need a CAT.
        if scrambled && !self.cat_seen {
            if !self.cat_open {
                self.cat_open = true;
                self.record_one(Indicator::CatError, now);
            }
        } else {
            self.cat_open = false;
        }
    }

    /// Builds the report as of `now`; `None` when nothing changed since the last one.
    pub(crate) fn publish(&mut self, now: u64) -> Option<Tr101290Snapshot> {
        let now_s = now / S;
        let indicators: Vec<IndicatorSnapshot> = Indicator::ALL
            .iter()
            .zip(&self.counts)
            .map(|(&indicator, c)| {
                let (last_1m, last_15m, last_1h) =
                    c.rates.as_ref().map_or((0, 0, 0), |r| r.sums(now_s));
                IndicatorSnapshot {
                    indicator,
                    status: self.status(indicator, c, now),
                    count: c.count,
                    first_unix_ms: c.first_ms,
                    last_unix_ms: c.last_ms,
                    last_1m,
                    last_15m,
                    last_1h,
                }
            })
            .collect();
        // The accuracy estimate is only shown where it means something.
        let pcr_max = self
            .pcr_ac_window_max
            .take()
            .filter(|_| self.constant_bitrate);
        let mut snap = Tr101290Snapshot {
            revision: 0,
            since_unix_ms: self.since_ms,
            indicators,
            unreferenced_pids: self.unreferenced.clone(),
            missing_pids: self.missing.clone(),
            pcr_accuracy_max_ns: pcr_max,
            constant_bitrate: self.constant_bitrate,
            time_base: self.clock.time_base(),
        };
        if self.last_published.as_deref() == Some(&snap) {
            return None;
        }
        self.last_published = Some(Box::new(snap.clone()));
        self.revision = super::psi_tree::next_revision();
        snap.revision = self.revision;
        Some(snap)
    }

    fn status(&self, indicator: Indicator, c: &Count, now: u64) -> IndicatorStatus {
        if !indicator.measured() {
            return IndicatorStatus::NotApplicable;
        }
        let recent = c
            .last_ns
            .is_some_and(|l| now.saturating_sub(l) <= ERROR_HOLD_NS);
        let lasting = match indicator {
            Indicator::TsSyncLoss => !self.in_sync,
            Indicator::PatError2 => self.pat.open,
            Indicator::PmtError2 => self.pmts.iter().any(|(_, g)| g.open),
            Indicator::PidError => self.referenced.iter().any(|r| r.open),
            Indicator::CatError => self.cat_open,
            Indicator::NitActualError => self.nit_actual.open,
            Indicator::NitOtherError => self.nit_other.values().any(|g| g.open),
            Indicator::SdtActualError => self.sdt_actual.open,
            Indicator::SdtOtherError => self.sdt_other.values().any(|g| g.open),
            Indicator::EitActualError => self.eit_actual.open,
            Indicator::EitOtherError => self.eit_other.open,
            Indicator::EitPfError => self.eit_pf.values().any(|p| p.open),
            Indicator::TdtError => self.tdt.open,
            Indicator::SiRepetitionError => self.tot.open || self.bat.values().any(|g| g.open),
            Indicator::UnreferencedPid => !self.unreferenced.is_empty(),
            _ => false,
        };
        if recent || lasting {
            return IndicatorStatus::Error;
        }
        let absent = match indicator {
            Indicator::NitActualError => self.nit_actual.last().is_none(),
            Indicator::NitOtherError => self.nit_other.is_empty(),
            Indicator::SdtActualError => self.sdt_actual.last().is_none(),
            Indicator::SdtOtherError => self.sdt_other.is_empty(),
            Indicator::EitActualError | Indicator::EitPfError => self.eit_actual.last().is_none(),
            Indicator::EitOtherError => self.eit_other.last().is_none(),
            Indicator::TdtError => self.tdt.last().is_none(),
            Indicator::RstError => !self.rst_seen,
            _ => false,
        };
        if absent {
            return IndicatorStatus::NotPresent;
        }
        if indicator == Indicator::PcrAccuracyError && !self.constant_bitrate {
            return IndicatorStatus::NotApplicable;
        }
        IndicatorStatus::Ok
    }
}

/// [`Gap::arrive`] for a sub-table in `map` (created on first sight, bounded).
fn arrive_in<K: std::hash::Hash + Eq>(
    map: &mut HashMap<K, Gap>,
    key: K,
    now: u64,
    floor: u64,
    limit: u64,
) -> bool {
    if let Some(gap) = map.get_mut(&key) {
        return gap.arrive(now, floor, limit);
    }
    if map.len() < MAX_TRACKED {
        map.insert(key, Gap::started(now));
    }
    false
}

/// Whether a PES payload that starts a unit carries a PTS.
#[inline]
pub(crate) fn pes_has_pts(payload: &[u8]) -> bool {
    matches!(payload, [0, 0, 1, id, _, _, f0, f1, ..]
        if gammity_ts::pes::stream_id::has_optional_header(*id) && f0 & 0xC0 == 0x80 && f1 & 0x80 != 0)
}

#[cfg(test)]
#[path = "tr101290_tests.rs"]
mod tests;
