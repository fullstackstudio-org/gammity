//! The Linux DVB API v5 as data: ioctl numbers, constants and `#[repr(C)]` structures, written
//! out by hand after the kernel UAPI headers `linux/dvb/frontend.h` and `linux/dvb/dmx.h`
//! (names and numbers are interface, not code; no header is copied or generated).
//!
//! Everything here is plain safe Rust and compiles on every platform, so the layout tests and
//! the encoding of tune properties run on the development machine too. The `unsafe` system
//! calls that use these definitions live in [`crate::sys`] (Linux only).
//!
//! The ioctl encoding is the generic one of `asm-generic/ioctl.h`, shared by x86_64 and
//! aarch64: `dir << 30 | size << 16 | type << 8 | nr`.

use gammity_config::model::ToneBurst;
use gammity_config::model::{Fec, GuardInterval, Hierarchy, Pilot, Rolloff, TransmissionMode};

use crate::backend::Voltage;
use crate::params::{DeliverySystem, DtvProp, Inversion, Modulation};

// -- ioctl numbers ----------------------------------------------------------------------------

const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

/// `_IOC(dir, type, nr, size)` of `asm-generic/ioctl.h`.
#[must_use]
pub const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> u32 {
    // The size field is 14 bits; every structure here is far below that.
    #[allow(clippy::cast_possible_truncation)]
    let size = size as u32;
    (dir << 30) | ((size & 0x3FFF) << 16) | ((ty as u32) << 8) | nr as u32
}

/// `_IO(type, nr)`.
#[must_use]
pub const fn io(ty: u8, nr: u8) -> u32 {
    ioc(IOC_NONE, ty, nr, 0)
}

/// `_IOR(type, nr, T)`.
#[must_use]
pub const fn ior<T>(ty: u8, nr: u8) -> u32 {
    ioc(IOC_READ, ty, nr, size_of::<T>())
}

/// `_IOW(type, nr, T)`.
#[must_use]
pub const fn iow<T>(ty: u8, nr: u8) -> u32 {
    ioc(IOC_WRITE, ty, nr, size_of::<T>())
}

/// The ioctl type of the DVB frontend and demux.
const DVB: u8 = b'o';

/// `FE_GET_INFO`.
pub const FE_GET_INFO: u32 = ior::<DvbFrontendInfo>(DVB, 61);
/// `FE_DISEQC_SEND_MASTER_CMD`.
pub const FE_DISEQC_SEND_MASTER_CMD: u32 = iow::<DvbDiseqcMasterCmd>(DVB, 63);
/// `FE_DISEQC_SEND_BURST` (argument: `fe_sec_mini_cmd`).
pub const FE_DISEQC_SEND_BURST: u32 = io(DVB, 65);
/// `FE_SET_TONE` (argument: `fe_sec_tone_mode`).
pub const FE_SET_TONE: u32 = io(DVB, 66);
/// `FE_SET_VOLTAGE` (argument: `fe_sec_voltage`).
pub const FE_SET_VOLTAGE: u32 = io(DVB, 67);
/// `FE_ENABLE_HIGH_LNB_VOLTAGE` (argument: int).
pub const FE_ENABLE_HIGH_LNB_VOLTAGE: u32 = io(DVB, 68);
/// `FE_READ_STATUS` (`fe_status_t`, an enum: 4 bytes).
pub const FE_READ_STATUS: u32 = ior::<u32>(DVB, 69);
/// `FE_READ_BER`.
pub const FE_READ_BER: u32 = ior::<u32>(DVB, 70);
/// `FE_READ_SIGNAL_STRENGTH`.
pub const FE_READ_SIGNAL_STRENGTH: u32 = ior::<u16>(DVB, 71);
/// `FE_READ_SNR`.
pub const FE_READ_SNR: u32 = ior::<u16>(DVB, 72);
/// `FE_READ_UNCORRECTED_BLOCKS`.
pub const FE_READ_UNCORRECTED_BLOCKS: u32 = ior::<u32>(DVB, 73);
/// `FE_SET_PROPERTY`.
pub const FE_SET_PROPERTY: u32 = iow::<DtvProperties>(DVB, 82);
/// `FE_GET_PROPERTY`.
pub const FE_GET_PROPERTY: u32 = ior::<DtvProperties>(DVB, 83);

/// `DMX_START`.
pub const DMX_START: u32 = io(DVB, 41);
/// `DMX_STOP`.
pub const DMX_STOP: u32 = io(DVB, 42);
/// `DMX_SET_PES_FILTER`.
pub const DMX_SET_PES_FILTER: u32 = iow::<DmxPesFilterParams>(DVB, 44);
/// `DMX_SET_BUFFER_SIZE` (argument: unsigned long).
pub const DMX_SET_BUFFER_SIZE: u32 = io(DVB, 45);

/// The ioctl type of the CA device (`linux/dvb/ca.h`).
const CA: u8 = b'o';
/// `CA_RESET`: resets the CI slots (argument: a slot bit mask, by value).
pub const CA_RESET: u32 = io(CA, 128);
/// `CA_GET_SLOT_INFO`.
pub const CA_GET_SLOT_INFO: u32 = ior::<CaSlotInfo>(CA, 130);
/// `ca_slot_info.type`: an EN 50221 slot with the link layer in the kernel.
pub const CA_CI_LINK: i32 = 2;
/// `ca_slot_info.flags`: a module is in the slot.
pub const CA_CI_MODULE_PRESENT: u32 = 1;
/// `ca_slot_info.flags`: the module is initialised.
pub const CA_CI_MODULE_READY: u32 = 2;

/// `struct ca_slot_info`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaSlotInfo {
    /// `num`: the slot number (set by the caller).
    pub num: i32,
    /// `type`: `CA_CI`, `CA_CI_LINK`, ...
    pub slot_type: i32,
    /// `flags`: `CA_CI_MODULE_PRESENT`, `CA_CI_MODULE_READY`.
    pub flags: u32,
}

// -- structures -------------------------------------------------------------------------------

/// `struct dvb_frontend_info`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DvbFrontendInfo {
    /// `name[128]`, NUL terminated.
    pub name: [u8; 128],
    /// `enum fe_type` (deprecated, but still how the unit of the frequency range is told).
    pub fe_type: u32,
    /// `frequency_min`: kHz for satellite frontends, Hz otherwise.
    pub frequency_min: u32,
    /// `frequency_max`.
    pub frequency_max: u32,
    /// `frequency_stepsize`.
    pub frequency_stepsize: u32,
    /// `frequency_tolerance`.
    pub frequency_tolerance: u32,
    /// `symbol_rate_min`.
    pub symbol_rate_min: u32,
    /// `symbol_rate_max`.
    pub symbol_rate_max: u32,
    /// `symbol_rate_tolerance`.
    pub symbol_rate_tolerance: u32,
    /// `notifier_delay` (deprecated).
    pub notifier_delay: u32,
    /// `enum fe_caps`.
    pub caps: u32,
}

impl Default for DvbFrontendInfo {
    fn default() -> Self {
        Self {
            name: [0; 128],
            fe_type: 0,
            frequency_min: 0,
            frequency_max: 0,
            frequency_stepsize: 0,
            frequency_tolerance: 0,
            symbol_rate_min: 0,
            symbol_rate_max: 0,
            symbol_rate_tolerance: 0,
            notifier_delay: 0,
            caps: 0,
        }
    }
}

impl DvbFrontendInfo {
    /// The name up to its NUL, lossily decoded.
    #[must_use]
    pub fn name(&self) -> String {
        let end = self.name.iter().position(|b| *b == 0).unwrap_or(128);
        String::from_utf8_lossy(&self.name[..end]).trim().to_owned()
    }

    /// The frequency range in kHz: satellite frontends (`FE_QPSK`) report kHz, the others Hz.
    #[must_use]
    pub fn range_khz(&self) -> (u64, u64) {
        let (min, max) = (u64::from(self.frequency_min), u64::from(self.frequency_max));
        if self.fe_type == FE_QPSK {
            (min, max)
        } else {
            (min / 1000, max / 1000)
        }
    }
}

/// `FE_QPSK` of `enum fe_type`: a satellite frontend.
pub const FE_QPSK: u32 = 0;

/// `struct dvb_diseqc_master_cmd`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DvbDiseqcMasterCmd {
    /// `msg[6]`: framing, address, command, data.
    pub msg: [u8; 6],
    /// `msg_len`: 3 to 6.
    pub msg_len: u8,
}

impl DvbDiseqcMasterCmd {
    /// The command for `bytes`; `None` unless there are 3 to 6.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if !(3..=6).contains(&bytes.len()) {
            return None;
        }
        let mut msg = [0u8; 6];
        msg[..bytes.len()].copy_from_slice(bytes);
        Some(Self {
            msg,
            msg_len: u8::try_from(bytes.len()).ok()?,
        })
    }
}

/// `struct dmx_pes_filter_params`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DmxPesFilterParams {
    /// `pid`; `0x2000` is the whole transport stream.
    pub pid: u16,
    /// `enum dmx_input`.
    pub input: u32,
    /// `enum dmx_output`.
    pub output: u32,
    /// `enum dmx_ts_pes`.
    pub pes_type: u32,
    /// `flags`.
    pub flags: u32,
}

impl DmxPesFilterParams {
    /// A filter that taps `pid` from the frontend into the DVR, started at once.
    #[must_use]
    pub fn ts_tap(pid: u16) -> Self {
        Self {
            pid,
            input: DMX_IN_FRONTEND,
            output: DMX_OUT_TS_TAP,
            pes_type: DMX_PES_OTHER,
            flags: DMX_IMMEDIATE_START,
        }
    }
}

/// `DMX_IN_FRONTEND` of `enum dmx_input`.
pub const DMX_IN_FRONTEND: u32 = 0;
/// `DMX_OUT_TS_TAP` of `enum dmx_output`: whole packets to the DVR device.
pub const DMX_OUT_TS_TAP: u32 = 2;
/// `DMX_PES_OTHER` of `enum dmx_ts_pes`.
pub const DMX_PES_OTHER: u32 = 20;
/// `DMX_IMMEDIATE_START`.
pub const DMX_IMMEDIATE_START: u32 = 4;

/// The size of the value union of `struct dtv_property` on 64-bit systems (the `buffer`
/// member: 32 data bytes, a length, three reserved words and a pointer).
pub const DTV_UNION_SIZE: usize = 32 + 4 + 12 + size_of::<usize>();

/// `struct dtv_property` (packed). The value union is kept as bytes: [`Self::data`] is the
/// `u.data` member, [`Self::stats`] decodes `u.st`, [`Self::buffer`] decodes `u.buffer`.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct DtvProperty {
    /// `cmd`: one of the `DTV_*` commands.
    pub cmd: u32,
    /// `reserved[3]`.
    pub reserved: [u32; 3],
    /// The union `u`.
    pub u: [u8; DTV_UNION_SIZE],
    /// `result` (unused by the kernel).
    pub result: i32,
}

impl DtvProperty {
    /// A property that sets `cmd` to `data`.
    #[must_use]
    pub fn new(cmd: u32, data: u32) -> Self {
        let mut u = [0u8; DTV_UNION_SIZE];
        u[..4].copy_from_slice(&data.to_ne_bytes());
        Self {
            cmd,
            reserved: [0; 3],
            u,
            result: 0,
        }
    }

    /// A property that sets `cmd` to a 64-bit `data` (the start of the value union).
    #[must_use]
    pub fn new_u64(cmd: u32, data: u64) -> Self {
        let mut p = Self::new(cmd, 0);
        p.u[..8].copy_from_slice(&data.to_ne_bytes());
        p
    }

    /// A property to read `cmd` into.
    #[must_use]
    pub fn query(cmd: u32) -> Self {
        Self::new(cmd, 0)
    }

    /// The `u.data` member.
    #[must_use]
    pub fn data(&self) -> u32 {
        let u = self.u;
        u32::from_ne_bytes([u[0], u[1], u[2], u[3]])
    }

    /// The `u.buffer` member: its data bytes up to `len` (at most 32).
    #[must_use]
    pub fn buffer(&self) -> Vec<u8> {
        let u = self.u;
        let len = u32::from_ne_bytes([u[32], u[33], u[34], u[35]]);
        let len = usize::try_from(len).unwrap_or(0).min(32);
        u[..len].to_vec()
    }

    /// The `u.st` member: the statistics of each layer (`len` of them, at most 4).
    #[must_use]
    pub fn stats(&self) -> Vec<DtvStat> {
        let u = self.u;
        let len = usize::from(u[0]).min(MAX_DTV_STATS);
        (0..len)
            .map(|i| {
                let at = 1 + i * DTV_STATS_SIZE;
                let mut value = [0u8; 8];
                value.copy_from_slice(&u[at + 1..at + 9]);
                DtvStat {
                    scale: u[at],
                    value: u64::from_ne_bytes(value),
                }
            })
            .collect()
    }
}

/// `MAX_DTV_STATS`.
pub const MAX_DTV_STATS: usize = 4;
/// The size of the packed `struct dtv_stats`: a scale byte and an 8-byte value.
pub const DTV_STATS_SIZE: usize = 9;

/// One decoded `struct dtv_stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DtvStat {
    /// `scale`: one of the `FE_SCALE_*` values.
    pub scale: u8,
    /// The `uvalue`/`svalue` union as unsigned bits.
    pub value: u64,
}

impl DtvStat {
    /// The value as the signed `svalue` (used with [`FE_SCALE_DECIBEL`]).
    #[must_use]
    pub fn signed(&self) -> i64 {
        i64::from_ne_bytes(self.value.to_ne_bytes())
    }
}

/// `struct dtv_properties`.
#[repr(C)]
#[derive(Debug)]
pub struct DtvProperties {
    /// `num`.
    pub num: u32,
    /// `props`.
    pub props: *mut DtvProperty,
}

/// `DTV_IOCTL_MAX_MSGS`: most properties per `FE_SET_PROPERTY` / `FE_GET_PROPERTY`.
pub const DTV_IOCTL_MAX_MSGS: usize = 64;

// -- property commands ------------------------------------------------------------------------

/// `DTV_TUNE`.
pub const DTV_TUNE: u32 = 1;
/// `DTV_CLEAR`.
pub const DTV_CLEAR: u32 = 2;
/// `DTV_FREQUENCY`.
pub const DTV_FREQUENCY: u32 = 3;
/// `DTV_MODULATION`.
pub const DTV_MODULATION: u32 = 4;
/// `DTV_BANDWIDTH_HZ`.
pub const DTV_BANDWIDTH_HZ: u32 = 5;
/// `DTV_INVERSION`.
pub const DTV_INVERSION: u32 = 6;
/// `DTV_SYMBOL_RATE`.
pub const DTV_SYMBOL_RATE: u32 = 8;
/// `DTV_INNER_FEC`.
pub const DTV_INNER_FEC: u32 = 9;
/// `DTV_PILOT`.
pub const DTV_PILOT: u32 = 12;
/// `DTV_ROLLOFF`.
pub const DTV_ROLLOFF: u32 = 13;
/// `DTV_DELIVERY_SYSTEM`.
pub const DTV_DELIVERY_SYSTEM: u32 = 17;
/// `DTV_API_VERSION`.
pub const DTV_API_VERSION: u32 = 35;
/// `DTV_CODE_RATE_HP`.
pub const DTV_CODE_RATE_HP: u32 = 36;
/// `DTV_CODE_RATE_LP`.
pub const DTV_CODE_RATE_LP: u32 = 37;
/// `DTV_GUARD_INTERVAL`.
pub const DTV_GUARD_INTERVAL: u32 = 38;
/// `DTV_TRANSMISSION_MODE`.
pub const DTV_TRANSMISSION_MODE: u32 = 39;
/// `DTV_HIERARCHY`.
pub const DTV_HIERARCHY: u32 = 40;
/// `DTV_STREAM_ID`.
pub const DTV_STREAM_ID: u32 = 42;
/// `DTV_ENUM_DELSYS`.
pub const DTV_ENUM_DELSYS: u32 = 44;
/// `DTV_STAT_SIGNAL_STRENGTH`.
pub const DTV_STAT_SIGNAL_STRENGTH: u32 = 62;
/// `DTV_STAT_CNR`.
pub const DTV_STAT_CNR: u32 = 63;
/// `DTV_STAT_PRE_ERROR_BIT_COUNT`.
pub const DTV_STAT_PRE_ERROR_BIT_COUNT: u32 = 64;
/// `DTV_STAT_PRE_TOTAL_BIT_COUNT`.
pub const DTV_STAT_PRE_TOTAL_BIT_COUNT: u32 = 65;
/// `DTV_STAT_POST_ERROR_BIT_COUNT`.
pub const DTV_STAT_POST_ERROR_BIT_COUNT: u32 = 66;
/// `DTV_STAT_POST_TOTAL_BIT_COUNT`.
pub const DTV_STAT_POST_TOTAL_BIT_COUNT: u32 = 67;
/// `DTV_STAT_ERROR_BLOCK_COUNT`.
pub const DTV_STAT_ERROR_BLOCK_COUNT: u32 = 68;
/// `DTV_SCRAMBLING_SEQUENCE_INDEX`.
pub const DTV_SCRAMBLING_SEQUENCE_INDEX: u32 = 70;

// -- enum values ------------------------------------------------------------------------------

/// `FE_SCALE_NOT_AVAILABLE`.
pub const FE_SCALE_NOT_AVAILABLE: u8 = 0;
/// `FE_SCALE_DECIBEL`: `svalue` in 0.001 dB.
pub const FE_SCALE_DECIBEL: u8 = 1;
/// `FE_SCALE_RELATIVE`: `uvalue` 0..65535 is 0..100 %.
pub const FE_SCALE_RELATIVE: u8 = 2;
/// `FE_SCALE_COUNTER`.
pub const FE_SCALE_COUNTER: u8 = 3;

/// `FE_HAS_SIGNAL`.
pub const FE_HAS_SIGNAL: u32 = 0x01;
/// `FE_HAS_CARRIER`.
pub const FE_HAS_CARRIER: u32 = 0x02;
/// `FE_HAS_VITERBI`.
pub const FE_HAS_VITERBI: u32 = 0x04;
/// `FE_HAS_SYNC`.
pub const FE_HAS_SYNC: u32 = 0x08;
/// `FE_HAS_LOCK`.
pub const FE_HAS_LOCK: u32 = 0x10;
/// `FE_TIMEDOUT`.
pub const FE_TIMEDOUT: u32 = 0x20;

/// `SEC_VOLTAGE_13`.
pub const SEC_VOLTAGE_13: u32 = 0;
/// `SEC_VOLTAGE_18`.
pub const SEC_VOLTAGE_18: u32 = 1;
/// `SEC_VOLTAGE_OFF`.
pub const SEC_VOLTAGE_OFF: u32 = 2;
/// `SEC_TONE_ON`.
pub const SEC_TONE_ON: u32 = 0;
/// `SEC_TONE_OFF`.
pub const SEC_TONE_OFF: u32 = 1;
/// `SEC_MINI_A`.
pub const SEC_MINI_A: u32 = 0;
/// `SEC_MINI_B`.
pub const SEC_MINI_B: u32 = 1;

/// The `enum fe_delivery_system` value of a delivery system.
#[must_use]
pub fn delivery_system(system: DeliverySystem) -> u32 {
    match system {
        DeliverySystem::DvbCAnnexA => 1,
        DeliverySystem::DvbCAnnexB => 2,
        DeliverySystem::DvbT => 3,
        DeliverySystem::DvbS => 5,
        DeliverySystem::DvbS2 => 6,
        DeliverySystem::DvbT2 => 16,
        DeliverySystem::DvbCAnnexC => 18,
    }
}

/// The delivery system of an `enum fe_delivery_system` value; `None` for the ones gammity
/// does not tune (ISDB, ATSC, DTMB, ...).
#[must_use]
pub fn delivery_system_from(value: u32) -> Option<DeliverySystem> {
    DeliverySystem::ALL
        .into_iter()
        .find(|s| delivery_system(*s) == value)
}

/// `enum fe_modulation`.
#[must_use]
pub fn modulation(m: Modulation) -> u32 {
    match m {
        Modulation::Qpsk => 0,
        Modulation::Qam16 => 1,
        Modulation::Qam32 => 2,
        Modulation::Qam64 => 3,
        Modulation::Qam128 => 4,
        Modulation::Qam256 => 5,
        Modulation::Auto => 6,
        Modulation::Psk8 => 9,
        Modulation::Apsk16 => 10,
        Modulation::Apsk32 => 11,
    }
}

/// `enum fe_code_rate`.
#[must_use]
pub fn code_rate(fec: Fec) -> u32 {
    match fec {
        Fec::None => 0,
        Fec::R1_2 => 1,
        Fec::R2_3 => 2,
        Fec::R3_4 => 3,
        Fec::R4_5 => 4,
        Fec::R5_6 => 5,
        Fec::R7_8 => 7,
        Fec::R8_9 => 8,
        Fec::Auto => 9,
        Fec::R3_5 => 10,
        Fec::R9_10 => 11,
        Fec::R2_5 => 12,
        Fec::R1_3 => 13,
        Fec::R1_4 => 14,
    }
}

/// `enum fe_rolloff`.
#[must_use]
pub fn rolloff(r: Rolloff) -> u32 {
    match r {
        Rolloff::R35 => 0,
        Rolloff::R20 => 1,
        Rolloff::R25 => 2,
        Rolloff::Auto => 3,
    }
}

/// `enum fe_pilot`.
#[must_use]
pub fn pilot(p: Pilot) -> u32 {
    match p {
        Pilot::On => 0,
        Pilot::Off => 1,
        Pilot::Auto => 2,
    }
}

/// `enum fe_spectral_inversion`.
#[must_use]
pub fn inversion(i: Inversion) -> u32 {
    match i {
        Inversion::Auto => 2,
    }
}

/// `enum fe_transmit_mode`.
#[must_use]
pub fn transmission_mode(m: TransmissionMode) -> u32 {
    match m {
        TransmissionMode::K2 => 0,
        TransmissionMode::K8 => 1,
        TransmissionMode::Auto => 2,
        TransmissionMode::K4 => 3,
        TransmissionMode::K1 => 4,
        TransmissionMode::K16 => 5,
        TransmissionMode::K32 => 6,
    }
}

/// `enum fe_guard_interval`.
#[must_use]
pub fn guard_interval(g: GuardInterval) -> u32 {
    match g {
        GuardInterval::G1_32 => 0,
        GuardInterval::G1_16 => 1,
        GuardInterval::G1_8 => 2,
        GuardInterval::G1_4 => 3,
        GuardInterval::Auto => 4,
        GuardInterval::G1_128 => 5,
        GuardInterval::G19_128 => 6,
        GuardInterval::G19_256 => 7,
    }
}

/// `enum fe_hierarchy`.
#[must_use]
pub fn hierarchy(h: Hierarchy) -> u32 {
    match h {
        Hierarchy::None => 0,
        Hierarchy::A1 => 1,
        Hierarchy::A2 => 2,
        Hierarchy::A4 => 3,
        Hierarchy::Auto => 4,
    }
}

/// `enum fe_sec_voltage`.
#[must_use]
pub fn voltage(v: Voltage) -> u32 {
    match v {
        Voltage::V13 => SEC_VOLTAGE_13,
        Voltage::V18 => SEC_VOLTAGE_18,
        Voltage::Off => SEC_VOLTAGE_OFF,
    }
}

/// `enum fe_sec_mini_cmd`.
#[must_use]
pub fn burst(b: ToneBurst) -> u32 {
    match b {
        ToneBurst::A => SEC_MINI_A,
        ToneBurst::B => SEC_MINI_B,
    }
}

/// One tune property as `(DTV_* command, value)`.
#[must_use]
pub fn encode_prop(prop: &DtvProp) -> (u32, u32) {
    match *prop {
        DtvProp::DeliverySystem(s) => (DTV_DELIVERY_SYSTEM, delivery_system(s)),
        DtvProp::Frequency(f) => (DTV_FREQUENCY, f),
        DtvProp::SymbolRate(s) => (DTV_SYMBOL_RATE, s),
        DtvProp::InnerFec(f) => (DTV_INNER_FEC, code_rate(f)),
        DtvProp::Modulation(m) => (DTV_MODULATION, modulation(m)),
        DtvProp::Rolloff(r) => (DTV_ROLLOFF, rolloff(r)),
        DtvProp::Pilot(p) => (DTV_PILOT, pilot(p)),
        DtvProp::Inversion(i) => (DTV_INVERSION, inversion(i)),
        DtvProp::StreamId(id) => (DTV_STREAM_ID, id),
        DtvProp::ScramblingSequenceIndex(v) => (DTV_SCRAMBLING_SEQUENCE_INDEX, v),
        DtvProp::BandwidthHz(hz) => (DTV_BANDWIDTH_HZ, hz),
        DtvProp::TransmissionMode(m) => (DTV_TRANSMISSION_MODE, transmission_mode(m)),
        DtvProp::GuardInterval(g) => (DTV_GUARD_INTERVAL, guard_interval(g)),
        DtvProp::Hierarchy(h) => (DTV_HIERARCHY, hierarchy(h)),
        DtvProp::CodeRateHp(f) => (DTV_CODE_RATE_HP, code_rate(f)),
        DtvProp::CodeRateLp(f) => (DTV_CODE_RATE_LP, code_rate(f)),
    }
}

/// The property list of a tune, ending in `DTV_TUNE`. `DTV_CLEAR` goes in its own call before
/// this one. At most [`DTV_IOCTL_MAX_MSGS`] entries (a tune has at most 16).
#[must_use]
pub fn tune_properties(props: &[DtvProp]) -> Vec<DtvProperty> {
    props
        .iter()
        .map(|p| {
            let (cmd, data) = encode_prop(p);
            DtvProperty::new(cmd, data)
        })
        .chain(std::iter::once(DtvProperty::new(DTV_TUNE, 0)))
        .collect()
}

/// The status bits of an `FE_READ_STATUS` value.
#[must_use]
pub fn fe_status(bits: u32) -> crate::backend::FeStatus {
    crate::backend::FeStatus {
        signal: bits & FE_HAS_SIGNAL != 0,
        carrier: bits & FE_HAS_CARRIER != 0,
        viterbi: bits & FE_HAS_VITERBI != 0,
        sync: bits & FE_HAS_SYNC != 0,
        lock: bits & FE_HAS_LOCK != 0,
        timedout: bits & FE_TIMEDOUT != 0,
    }
}

// -- signal statistics ------------------------------------------------------------------------

/// The DVBv5 statistics properties read for a signal reading, in this order.
pub const SIGNAL_STATS: [u32; 7] = [
    DTV_STAT_SIGNAL_STRENGTH,
    DTV_STAT_CNR,
    DTV_STAT_PRE_ERROR_BIT_COUNT,
    DTV_STAT_PRE_TOTAL_BIT_COUNT,
    DTV_STAT_POST_ERROR_BIT_COUNT,
    DTV_STAT_POST_TOTAL_BIT_COUNT,
    DTV_STAT_ERROR_BLOCK_COUNT,
];

/// Remembers the bit counters between readings, so the BER is that of the last interval.
#[derive(Debug, Clone, Copy, Default)]
pub struct BerTracker {
    last: Option<(u64, u64)>,
    ber: Option<f64>,
}

impl BerTracker {
    /// Feeds the cumulative error and total bit counters; returns the BER.
    pub fn update(&mut self, errors: u64, total: u64) -> Option<f64> {
        let (d_err, d_total) = match self.last {
            // Counters that went down were reset (a retune): start over.
            Some((e, t)) if total >= t && errors >= e => (errors - e, total - t),
            _ => (errors, total),
        };
        self.last = Some((errors, total));
        if d_total > 0 {
            #[allow(clippy::cast_precision_loss)]
            let ber = d_err as f64 / d_total as f64;
            self.ber = Some(ber);
        }
        self.ber
    }
}

fn first_layer(stats: &[DtvStat]) -> Option<DtvStat> {
    stats
        .first()
        .copied()
        .filter(|s| s.scale != FE_SCALE_NOT_AVAILABLE)
}

fn counter(stats: &[DtvStat]) -> Option<u64> {
    first_layer(stats)
        .filter(|s| s.scale == FE_SCALE_COUNTER)
        .map(|s| s.value)
}

/// A relative value (0..65535) in percent.
#[must_use]
pub fn relative_pct(value: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let v = value.min(65_535) as f64;
    (v * 100.0 / 65_535.0 * 10.0).round() / 10.0
}

/// A `FE_SCALE_DECIBEL` value (0.001 dB) in dB.
#[must_use]
pub fn decibel(stat: DtvStat) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let milli = stat.signed() as f64;
    milli / 1000.0
}

/// Decodes the statistics read for [`SIGNAL_STATS`] (one list of layers per property) into a
/// reading. A value the driver does not provide stays `None`; decibels stay decibels and
/// relative values stay percent.
#[must_use]
pub fn decode_signal(
    stats: &[Vec<DtvStat>; 7],
    ber: &mut BerTracker,
) -> crate::backend::SignalReading {
    let mut reading = crate::backend::SignalReading::default();
    match first_layer(&stats[0]) {
        Some(s) if s.scale == FE_SCALE_DECIBEL => reading.signal_dbm = Some(decibel(s)),
        Some(s) if s.scale == FE_SCALE_RELATIVE => reading.signal_pct = Some(relative_pct(s.value)),
        _ => {}
    }
    match first_layer(&stats[1]) {
        Some(s) if s.scale == FE_SCALE_DECIBEL => reading.snr_db = Some(decibel(s)),
        Some(s) if s.scale == FE_SCALE_RELATIVE => reading.snr_pct = Some(relative_pct(s.value)),
        _ => {}
    }
    // After the inner code (post) is what matters for the TS; before it as a fallback.
    let post = counter(&stats[4]).zip(counter(&stats[5]));
    let pre = counter(&stats[2]).zip(counter(&stats[3]));
    if let Some((errors, total)) = post.or(pre) {
        reading.ber = ber.update(errors, total);
    }
    reading.unc_total = counter(&stats[6]);
    reading
}

#[cfg(test)]
mod tests {
    use std::mem::offset_of;

    use super::*;

    fn stat(scale: u8, value: i64) -> Vec<DtvStat> {
        vec![DtvStat {
            scale,
            value: u64::from_ne_bytes(value.to_ne_bytes()),
        }]
    }

    #[test]
    fn signal_statistics_decode_in_their_own_scale() {
        let mut ber = BerTracker::default();
        let stats = [
            stat(FE_SCALE_DECIBEL, -42_500),
            stat(FE_SCALE_DECIBEL, 13_200),
            Vec::new(),
            Vec::new(),
            stat(FE_SCALE_COUNTER, 12),
            stat(FE_SCALE_COUNTER, 100_000_000),
            stat(FE_SCALE_COUNTER, 14),
        ];
        let r = decode_signal(&stats, &mut ber);
        assert_eq!(r.signal_dbm, Some(-42.5));
        assert_eq!(r.signal_pct, None);
        assert_eq!(r.snr_db, Some(13.2));
        assert_eq!(r.ber, Some(1.2e-7));
        assert_eq!(r.unc_total, Some(14));

        // The next BER is that of the interval in between.
        let stats = [
            stat(FE_SCALE_RELATIVE, 65_535),
            stat(FE_SCALE_RELATIVE, 32_768),
            Vec::new(),
            Vec::new(),
            stat(FE_SCALE_COUNTER, 12),
            stat(FE_SCALE_COUNTER, 200_000_000),
            stat(FE_SCALE_NOT_AVAILABLE, 0),
        ];
        let r = decode_signal(&stats, &mut ber);
        assert_eq!(r.signal_pct, Some(100.0));
        assert_eq!(r.signal_dbm, None);
        assert_eq!(r.snr_pct, Some(50.0));
        assert_eq!(r.ber, Some(0.0));
        assert_eq!(r.unc_total, None);
    }

    #[test]
    fn missing_statistics_stay_unknown() {
        let mut ber = BerTracker::default();
        let none: [Vec<DtvStat>; 7] = Default::default();
        assert_eq!(
            decode_signal(&none, &mut ber),
            crate::backend::SignalReading::default()
        );
        // Pre-Viterbi counters are the fallback; a counter reset starts over.
        let mut stats: [Vec<DtvStat>; 7] = Default::default();
        stats[2] = stat(FE_SCALE_COUNTER, 50);
        stats[3] = stat(FE_SCALE_COUNTER, 1000);
        assert_eq!(decode_signal(&stats, &mut ber).ber, Some(0.05));
        stats[2] = stat(FE_SCALE_COUNTER, 1);
        stats[3] = stat(FE_SCALE_COUNTER, 100);
        assert_eq!(decode_signal(&stats, &mut ber).ber, Some(0.01));
    }

    /// Sizes and offsets of `linux/dvb/frontend.h` and `linux/dvb/dmx.h` on 64-bit Linux
    /// (x86_64 and aarch64 agree). `tests/uapi_layout.rs` compares the same facts with a C
    /// program compiled against the real headers.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn structure_layout_matches_the_uapi_headers() {
        assert_eq!(size_of::<DvbFrontendInfo>(), 168);
        assert_eq!(offset_of!(DvbFrontendInfo, fe_type), 128);
        assert_eq!(offset_of!(DvbFrontendInfo, frequency_min), 132);
        assert_eq!(offset_of!(DvbFrontendInfo, caps), 164);
        assert_eq!(size_of::<DvbDiseqcMasterCmd>(), 7);
        assert_eq!(offset_of!(DvbDiseqcMasterCmd, msg_len), 6);
        assert_eq!(size_of::<DmxPesFilterParams>(), 20);
        assert_eq!(offset_of!(DmxPesFilterParams, input), 4);
        assert_eq!(offset_of!(DmxPesFilterParams, flags), 16);
        // dtv_property is packed and 76 bytes on 64 bit.
        assert_eq!(size_of::<DtvProperty>(), 76);
        assert_eq!(align_of::<DtvProperty>(), 1);
        assert_eq!(offset_of!(DtvProperty, u), 16);
        assert_eq!(offset_of!(DtvProperty, result), 72);
        assert_eq!(size_of::<DtvProperties>(), 16);
        assert_eq!(offset_of!(DtvProperties, props), 8);
        // dtv_fe_stats: a length byte and four packed 9-byte dtv_stats.
        assert_eq!(1 + MAX_DTV_STATS * DTV_STATS_SIZE, 37);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn ioctl_numbers_match_the_uapi_headers() {
        // Values as the C macros expand on x86_64 and aarch64.
        assert_eq!(FE_GET_INFO, 0x80A8_6F3D);
        assert_eq!(FE_DISEQC_SEND_MASTER_CMD, 0x4007_6F3F);
        assert_eq!(FE_DISEQC_SEND_BURST, 0x0000_6F41);
        assert_eq!(FE_SET_TONE, 0x0000_6F42);
        assert_eq!(FE_SET_VOLTAGE, 0x0000_6F43);
        assert_eq!(FE_ENABLE_HIGH_LNB_VOLTAGE, 0x0000_6F44);
        assert_eq!(FE_READ_STATUS, 0x8004_6F45);
        assert_eq!(FE_READ_BER, 0x8004_6F46);
        assert_eq!(FE_READ_SIGNAL_STRENGTH, 0x8002_6F47);
        assert_eq!(FE_READ_SNR, 0x8002_6F48);
        assert_eq!(FE_READ_UNCORRECTED_BLOCKS, 0x8004_6F49);
        assert_eq!(FE_SET_PROPERTY, 0x4010_6F52);
        assert_eq!(FE_GET_PROPERTY, 0x8010_6F53);
        assert_eq!(DMX_START, 0x0000_6F29);
        assert_eq!(DMX_STOP, 0x0000_6F2A);
        assert_eq!(DMX_SET_PES_FILTER, 0x4014_6F2C);
        assert_eq!(DMX_SET_BUFFER_SIZE, 0x0000_6F2D);
    }

    #[test]
    fn properties_encode_their_union() {
        let p = DtvProperty::new(DTV_FREQUENCY, 1_178_000);
        assert_eq!({ p.cmd }, DTV_FREQUENCY);
        assert_eq!(p.data(), 1_178_000);

        // u.buffer: data[32] then len.
        let mut q = DtvProperty::query(DTV_ENUM_DELSYS);
        q.u[0] = 5;
        q.u[1] = 6;
        q.u[32..36].copy_from_slice(&2u32.to_ne_bytes());
        assert_eq!(q.buffer(), [5, 6]);
        // A lying length is clamped to the 32 bytes of the buffer.
        q.u[32..36].copy_from_slice(&1000u32.to_ne_bytes());
        assert_eq!(q.buffer().len(), 32);

        // u.st: len, then packed (scale, value) pairs.
        let mut s = DtvProperty::query(DTV_STAT_CNR);
        s.u[0] = 2;
        s.u[1] = FE_SCALE_DECIBEL;
        s.u[2..10].copy_from_slice(&(-12_500i64).to_ne_bytes());
        s.u[10] = FE_SCALE_NOT_AVAILABLE;
        let stats = s.stats();
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].scale, FE_SCALE_DECIBEL);
        assert_eq!(stats[0].signed(), -12_500);
        assert_eq!(stats[1].scale, FE_SCALE_NOT_AVAILABLE);
        s.u[0] = 200;
        assert_eq!(s.stats().len(), MAX_DTV_STATS);
    }

    #[test]
    fn tunes_end_with_dtv_tune() {
        let props = [
            DtvProp::DeliverySystem(DeliverySystem::DvbS2),
            DtvProp::Frequency(1_178_000),
            DtvProp::SymbolRate(27_500_000),
            DtvProp::InnerFec(Fec::Auto),
            DtvProp::Modulation(Modulation::Psk8),
            DtvProp::Rolloff(Rolloff::R35),
            DtvProp::Pilot(Pilot::Auto),
            DtvProp::Inversion(Inversion::Auto),
            DtvProp::StreamId(3),
            DtvProp::ScramblingSequenceIndex(8),
        ];
        let encoded: Vec<(u32, u32)> = tune_properties(&props)
            .iter()
            .map(|p| ({ p.cmd }, p.data()))
            .collect();
        assert_eq!(
            encoded,
            [
                (DTV_DELIVERY_SYSTEM, 6),
                (DTV_FREQUENCY, 1_178_000),
                (DTV_SYMBOL_RATE, 27_500_000),
                (DTV_INNER_FEC, 9),
                (DTV_MODULATION, 9),
                (DTV_ROLLOFF, 0),
                (DTV_PILOT, 2),
                (DTV_INVERSION, 2),
                (DTV_STREAM_ID, 3),
                (DTV_SCRAMBLING_SEQUENCE_INDEX, 8),
                (DTV_TUNE, 0),
            ]
        );
    }

    #[test]
    fn enum_values_are_distinct_and_reversible() {
        for s in DeliverySystem::ALL {
            assert_eq!(delivery_system_from(delivery_system(s)), Some(s));
        }
        // ISDB-T (8) and DTMB (13) are not ours.
        assert_eq!(delivery_system_from(8), None);
        assert_eq!(delivery_system_from(13), None);
        let fecs = [
            Fec::Auto,
            Fec::None,
            Fec::R1_2,
            Fec::R1_3,
            Fec::R1_4,
            Fec::R2_3,
            Fec::R2_5,
            Fec::R3_4,
            Fec::R3_5,
            Fec::R4_5,
            Fec::R5_6,
            Fec::R7_8,
            Fec::R8_9,
            Fec::R9_10,
        ];
        let mut seen: Vec<u32> = fecs.iter().map(|f| code_rate(*f)).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), fecs.len());
    }

    #[test]
    fn status_bits_decode() {
        assert_eq!(fe_status(0x1F), crate::backend::FeStatus::locked());
        let s = fe_status(FE_HAS_SIGNAL | FE_TIMEDOUT);
        assert!(s.signal && s.timedout && !s.lock);
    }

    #[test]
    fn frontend_info_units() {
        let mut info = DvbFrontendInfo {
            fe_type: FE_QPSK,
            frequency_min: 950_000,
            frequency_max: 2_150_000,
            ..DvbFrontendInfo::default()
        };
        info.name[..7].copy_from_slice(b"Fake S2");
        assert_eq!(info.name(), "Fake S2");
        assert_eq!(info.range_khz(), (950_000, 2_150_000));
        // A terrestrial frontend reports Hz.
        info.fe_type = 2;
        info.frequency_min = 174_000_000;
        info.frequency_max = 862_000_000;
        assert_eq!(info.range_khz(), (174_000, 862_000));
    }

    #[test]
    fn diseqc_commands_hold_three_to_six_bytes() {
        assert!(DvbDiseqcMasterCmd::new(&[1, 2]).is_none());
        assert!(DvbDiseqcMasterCmd::new(&[0; 7]).is_none());
        let c = DvbDiseqcMasterCmd::new(&[0xE0, 0x10, 0x38, 0xF0]).unwrap_or_default();
        assert_eq!(c.msg_len, 4);
        assert_eq!(c.msg, [0xE0, 0x10, 0x38, 0xF0, 0, 0]);
    }
}
