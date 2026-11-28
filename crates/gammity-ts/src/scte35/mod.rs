//! SCTE-35 digital program insertion cues (ANSI/SCTE 35): the `splice_info_section`.
//!
//! [`SpliceInfoSection::parse`] reads a complete section (table id `0xFC` up to and including
//! the `CRC_32`, as a [`crate::SectionAssembler`] emits it) and checks its CRC;
//! [`SpliceInfoSection::to_bytes`] writes it back. Commands: `splice_null`,
//! `splice_schedule`, `splice_insert`, `time_signal`, `bandwidth_reservation` and
//! `private_command`; other command types are kept as raw bytes. Splice descriptors: avail,
//! DTMF, segmentation (with UPIDs) and time; other descriptors are kept as raw bytes.
//!
//! Encrypted sections (`encrypted_packet = 1`) are not decoded: everything from
//! `splice_command_type` to the `E_CRC_32` stays opaque ([`Payload::Encrypted`]) and is
//! written back unchanged. The `pts_adjustment` field is never encrypted, so
//! [`adjust_pts`] works on encrypted sections too.
//!
//! Reserved bits are written as `1`, as the standard asks. A section that came in with
//! other reserved bits therefore does not round-trip byte for byte, but means the same.
//!
//! [`is_scte35_stream`] tells whether a PMT entry carries SCTE-35 (stream type `0x86`, or a
//! `CUEI` registration descriptor).

mod descriptor;
#[cfg(test)]
mod tests;

pub use descriptor::tag as descriptor_tag;
pub use descriptor::{
    SegmentationDescriptor, SegmentationRestrictions, SpliceDescriptor, Upid, segmentation_type,
    segmentation_type_name, upid_type_name,
};

use crate::Pmt;
use crate::crc::crc32_mpeg2;
use crate::psi::pmt::PmtStream;

/// `table_id` of a `splice_info_section`.
pub const TABLE_ID: u8 = 0xFC;
/// `stream_type` of an SCTE-35 elementary stream.
pub const STREAM_TYPE: u8 = 0x86;
/// Registration descriptor `format_identifier` (and splice descriptor identifier) "CUEI".
pub const CUEI: u32 = 0x4355_4549;
/// The 90 kHz clock of `pts_time`, `pts_adjustment` and durations.
pub const PTS_HZ: u64 = 90_000;
/// 33-bit timestamps wrap here.
pub const PTS_MASK: u64 = (1 << 33) - 1;

/// Splice command types.
pub mod command_type {
    /// `splice_null`.
    pub const SPLICE_NULL: u8 = 0x00;
    /// `splice_schedule`.
    pub const SPLICE_SCHEDULE: u8 = 0x04;
    /// `splice_insert`.
    pub const SPLICE_INSERT: u8 = 0x05;
    /// `time_signal`.
    pub const TIME_SIGNAL: u8 = 0x06;
    /// `bandwidth_reservation`.
    pub const BANDWIDTH_RESERVATION: u8 = 0x07;
    /// `private_command`.
    pub const PRIVATE_COMMAND: u8 = 0xFF;
}

/// Why a section could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scte35Error {
    /// Not a `splice_info_section` (wrong table id).
    TableId(u8),
    /// The data ended before the structure did.
    Truncated,
    /// `section_length` does not match the data.
    Length,
    /// The `CRC_32` is wrong.
    Crc,
    /// A field is out of range (serializing).
    Invalid(&'static str),
}

impl std::fmt::Display for Scte35Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TableId(t) => write!(f, "table id 0x{t:02X} is not a splice_info_section"),
            Self::Truncated => f.write_str("splice_info_section is truncated"),
            Self::Length => f.write_str("section_length does not match the data"),
            Self::Crc => f.write_str("CRC_32 mismatch"),
            Self::Invalid(what) => write!(f, "invalid field: {what}"),
        }
    }
}

impl std::error::Error for Scte35Error {}

/// Big-endian bit reader over a byte slice.
#[derive(Debug, Clone)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Scte35Error> {
        let b = *self.data.get(self.pos).ok_or(Scte35Error::Truncated)?;
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn uint(&mut self, bytes: usize) -> Result<u64, Scte35Error> {
        let mut v = 0u64;
        for _ in 0..bytes {
            v = (v << 8) | u64::from(self.u8()?);
        }
        Ok(v)
    }

    pub(crate) fn u16(&mut self) -> Result<u16, Scte35Error> {
        Ok(self.uint(2)? as u16)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Scte35Error> {
        Ok(self.uint(4)? as u32)
    }

    pub(crate) fn bytes(&mut self, n: usize) -> Result<&'a [u8], Scte35Error> {
        let end = self.pos.checked_add(n).ok_or(Scte35Error::Truncated)?;
        let s = self.data.get(self.pos..end).ok_or(Scte35Error::Truncated)?;
        self.pos = end;
        Ok(s)
    }

    pub(crate) fn rest(&mut self) -> &'a [u8] {
        let s = &self.data[self.pos..];
        self.pos = self.data.len();
        s
    }
}

pub(crate) fn put_uint(out: &mut Vec<u8>, v: u64, bytes: usize) {
    for i in (0..bytes).rev() {
        out.push((v >> (8 * i)) as u8);
    }
}

/// `splice_time()`: a PTS, or "immediate / unspecified" when `None`.
pub type SpliceTime = Option<u64>;

fn read_splice_time(r: &mut Reader<'_>) -> Result<SpliceTime, Scte35Error> {
    let b = r.u8()?;
    if b & 0x80 == 0 {
        return Ok(None);
    }
    let rest = r.uint(4)?;
    Ok(Some(((u64::from(b) & 0x01) << 32) | rest))
}

fn write_splice_time(out: &mut Vec<u8>, t: SpliceTime) {
    match t {
        Some(pts) => {
            let pts = pts & PTS_MASK;
            out.push(0xFE | (pts >> 32) as u8);
            put_uint(out, pts & 0xFFFF_FFFF, 4);
        }
        None => out.push(0x7F),
    }
}

/// `break_duration()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakDuration {
    /// `auto_return`: the splice back in happens by itself when the duration is over.
    pub auto_return: bool,
    /// Duration on the 90 kHz clock (33 bits).
    pub duration: u64,
}

impl BreakDuration {
    fn read(r: &mut Reader<'_>) -> Result<Self, Scte35Error> {
        let b = r.u8()?;
        let rest = r.uint(4)?;
        Ok(Self {
            auto_return: b & 0x80 != 0,
            duration: ((u64::from(b) & 0x01) << 32) | rest,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        let d = self.duration & PTS_MASK;
        out.push(if self.auto_return { 0x80 } else { 0 } | 0x7E | (d >> 32) as u8);
        put_uint(out, d & 0xFFFF_FFFF, 4);
    }
}

/// One component of a component splice (`splice_insert`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpliceComponent {
    /// `component_tag` (the stream identifier descriptor of the elementary stream).
    pub tag: u8,
    /// Its splice time (absent when the splice is immediate).
    pub time: SpliceTime,
}

/// `splice_insert()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpliceInsert {
    /// `splice_event_id`.
    pub event_id: u32,
    /// `splice_event_cancel_indicator`: a previously sent event with this id is cancelled.
    /// All other fields are then meaningless and not written.
    pub cancel: bool,
    /// `out_of_network_indicator`: `true` leaves the network feed (start of a break).
    pub out_of_network: bool,
    /// `splice_immediate_flag`.
    pub immediate: bool,
    /// `event_id_compliance_flag` (SCTE 35 2020; reserved before, so usually `true`).
    pub event_id_compliance: bool,
    /// Splice time of a program splice (`program_splice_flag = 1`, not immediate).
    pub program_time: SpliceTime,
    /// Components of a component splice; `None` for a program splice.
    pub components: Option<Vec<SpliceComponent>>,
    /// `break_duration()`, when `duration_flag` is set.
    pub break_duration: Option<BreakDuration>,
    /// `unique_program_id`.
    pub unique_program_id: u16,
    /// `avail_num`.
    pub avail_num: u8,
    /// `avails_expected`.
    pub avails_expected: u8,
}

impl SpliceInsert {
    /// A program splice with defaults: out (`true`) or back in, at `time` (`None`: immediate).
    #[must_use]
    pub fn program(event_id: u32, out_of_network: bool, time: SpliceTime) -> Self {
        Self {
            event_id,
            cancel: false,
            out_of_network,
            immediate: time.is_none(),
            event_id_compliance: true,
            program_time: time,
            components: None,
            break_duration: None,
            unique_program_id: 0,
            avail_num: 0,
            avails_expected: 0,
        }
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, Scte35Error> {
        let event_id = r.u32()?;
        let cancel = r.u8()? & 0x80 != 0;
        let mut s = Self {
            event_id,
            cancel,
            out_of_network: false,
            immediate: false,
            event_id_compliance: true,
            program_time: None,
            components: None,
            break_duration: None,
            unique_program_id: 0,
            avail_num: 0,
            avails_expected: 0,
        };
        if cancel {
            return Ok(s);
        }
        let flags = r.u8()?;
        s.out_of_network = flags & 0x80 != 0;
        let program = flags & 0x40 != 0;
        let duration = flags & 0x20 != 0;
        s.immediate = flags & 0x10 != 0;
        s.event_id_compliance = flags & 0x08 != 0;
        if program {
            if !s.immediate {
                s.program_time = read_splice_time(r)?;
            }
        } else {
            let count = r.u8()?;
            let mut components = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                let tag = r.u8()?;
                let time = if s.immediate {
                    None
                } else {
                    read_splice_time(r)?
                };
                components.push(SpliceComponent { tag, time });
            }
            s.components = Some(components);
        }
        if duration {
            s.break_duration = Some(BreakDuration::read(r)?);
        }
        s.unique_program_id = r.u16()?;
        s.avail_num = r.u8()?;
        s.avails_expected = r.u8()?;
        Ok(s)
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<(), Scte35Error> {
        put_uint(out, u64::from(self.event_id), 4);
        out.push(if self.cancel { 0xFF } else { 0x7F });
        if self.cancel {
            return Ok(());
        }
        let mut flags = 0x07;
        if self.out_of_network {
            flags |= 0x80;
        }
        if self.components.is_none() {
            flags |= 0x40;
        }
        if self.break_duration.is_some() {
            flags |= 0x20;
        }
        if self.immediate {
            flags |= 0x10;
        }
        if self.event_id_compliance {
            flags |= 0x08;
        }
        out.push(flags);
        match &self.components {
            None => {
                if !self.immediate {
                    write_splice_time(out, self.program_time);
                }
            }
            Some(components) => {
                let count = u8::try_from(components.len())
                    .map_err(|_| Scte35Error::Invalid("component_count"))?;
                out.push(count);
                for c in components {
                    out.push(c.tag);
                    if !self.immediate {
                        write_splice_time(out, c.time);
                    }
                }
            }
        }
        if let Some(d) = &self.break_duration {
            d.write(out);
        }
        put_uint(out, u64::from(self.unique_program_id), 2);
        out.push(self.avail_num);
        out.push(self.avails_expected);
        Ok(())
    }

    /// The splice PTS before `pts_adjustment`: the program splice time, or the first
    /// component's time.
    #[must_use]
    pub fn splice_time(&self) -> SpliceTime {
        match &self.components {
            None => self.program_time,
            Some(c) => c.iter().find_map(|c| c.time),
        }
    }
}

/// One event of a `splice_schedule()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledEvent {
    /// `splice_event_id`.
    pub event_id: u32,
    /// `splice_event_cancel_indicator`.
    pub cancel: bool,
    /// `out_of_network_indicator`.
    pub out_of_network: bool,
    /// `utc_splice_time` of a program splice (GPS seconds since 1980-01-06).
    pub utc_splice_time: Option<u32>,
    /// `(component_tag, utc_splice_time)` of a component splice; `None` for a program splice.
    pub components: Option<Vec<(u8, u32)>>,
    /// `break_duration()`, when `duration_flag` is set.
    pub break_duration: Option<BreakDuration>,
    /// `unique_program_id`.
    pub unique_program_id: u16,
    /// `avail_num`.
    pub avail_num: u8,
    /// `avails_expected`.
    pub avails_expected: u8,
}

impl ScheduledEvent {
    fn read(r: &mut Reader<'_>) -> Result<Self, Scte35Error> {
        let event_id = r.u32()?;
        let cancel = r.u8()? & 0x80 != 0;
        let mut e = Self {
            event_id,
            cancel,
            out_of_network: false,
            utc_splice_time: None,
            components: None,
            break_duration: None,
            unique_program_id: 0,
            avail_num: 0,
            avails_expected: 0,
        };
        if cancel {
            return Ok(e);
        }
        let flags = r.u8()?;
        e.out_of_network = flags & 0x80 != 0;
        let program = flags & 0x40 != 0;
        let duration = flags & 0x20 != 0;
        if program {
            e.utc_splice_time = Some(r.u32()?);
        } else {
            let count = r.u8()?;
            let mut c = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                let tag = r.u8()?;
                c.push((tag, r.u32()?));
            }
            e.components = Some(c);
        }
        if duration {
            e.break_duration = Some(BreakDuration::read(r)?);
        }
        e.unique_program_id = r.u16()?;
        e.avail_num = r.u8()?;
        e.avails_expected = r.u8()?;
        Ok(e)
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<(), Scte35Error> {
        put_uint(out, u64::from(self.event_id), 4);
        out.push(if self.cancel { 0xFF } else { 0x7F });
        if self.cancel {
            return Ok(());
        }
        let mut flags = 0x1F;
        if self.out_of_network {
            flags |= 0x80;
        }
        if self.components.is_none() {
            flags |= 0x40;
        }
        if self.break_duration.is_some() {
            flags |= 0x20;
        }
        out.push(flags);
        match &self.components {
            None => put_uint(out, u64::from(self.utc_splice_time.unwrap_or(0)), 4),
            Some(c) => {
                out.push(
                    u8::try_from(c.len()).map_err(|_| Scte35Error::Invalid("component_count"))?,
                );
                for (tag, t) in c {
                    out.push(*tag);
                    put_uint(out, u64::from(*t), 4);
                }
            }
        }
        if let Some(d) = &self.break_duration {
            d.write(out);
        }
        put_uint(out, u64::from(self.unique_program_id), 2);
        out.push(self.avail_num);
        out.push(self.avails_expected);
        Ok(())
    }
}

/// A splice command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpliceCommand {
    /// `splice_null()` (a heartbeat; descriptors may still say something).
    Null,
    /// `splice_schedule()`.
    Schedule(Vec<ScheduledEvent>),
    /// `splice_insert()`.
    Insert(SpliceInsert),
    /// `time_signal()`: a splice time; the meaning is in the descriptors.
    TimeSignal(SpliceTime),
    /// `bandwidth_reservation()`.
    BandwidthReservation,
    /// `private_command()`.
    Private {
        /// `identifier` (a registered format identifier).
        identifier: u32,
        /// The private bytes.
        data: Vec<u8>,
    },
    /// A command type this parser does not know, raw.
    Unknown {
        /// `splice_command_type`.
        command_type: u8,
        /// The command bytes.
        data: Vec<u8>,
    },
}

impl SpliceCommand {
    /// `splice_command_type`.
    #[must_use]
    pub fn command_type(&self) -> u8 {
        use crate::scte35::command_type as ct;
        match self {
            Self::Null => ct::SPLICE_NULL,
            Self::Schedule(_) => ct::SPLICE_SCHEDULE,
            Self::Insert(_) => ct::SPLICE_INSERT,
            Self::TimeSignal(_) => ct::TIME_SIGNAL,
            Self::BandwidthReservation => ct::BANDWIDTH_RESERVATION,
            Self::Private { .. } => ct::PRIVATE_COMMAND,
            Self::Unknown { command_type, .. } => *command_type,
        }
    }

    /// Stable lowercase name (`splice_insert`, `time_signal`, ...).
    #[must_use]
    pub fn name(&self) -> &'static str {
        command_name(self.command_type())
    }

    /// Parses a command of `command_type` from the start of `data`; returns it and the
    /// number of bytes used. `len` is `splice_command_length` (`None` for the legacy
    /// `0xFFF`, "unknown").
    fn read(
        command_type: u8,
        data: &[u8],
        len: Option<usize>,
    ) -> Result<(Self, usize), Scte35Error> {
        use crate::scte35::command_type as ct;
        let body = match len {
            Some(n) => data.get(..n).ok_or(Scte35Error::Truncated)?,
            None => data,
        };
        let mut r = Reader::new(body);
        let cmd = match command_type {
            ct::SPLICE_NULL => Self::Null,
            ct::SPLICE_SCHEDULE => {
                let count = r.u8()?;
                let mut events = Vec::with_capacity(usize::from(count));
                for _ in 0..count {
                    events.push(ScheduledEvent::read(&mut r)?);
                }
                Self::Schedule(events)
            }
            ct::SPLICE_INSERT => Self::Insert(SpliceInsert::read(&mut r)?),
            ct::TIME_SIGNAL => Self::TimeSignal(read_splice_time(&mut r)?),
            ct::BANDWIDTH_RESERVATION => Self::BandwidthReservation,
            ct::PRIVATE_COMMAND => {
                let identifier = r.u32()?;
                if len.is_none() {
                    // The private bytes cannot be delimited without a length.
                    return Err(Scte35Error::Length);
                }
                Self::Private {
                    identifier,
                    data: r.rest().to_vec(),
                }
            }
            other => {
                if len.is_none() {
                    return Err(Scte35Error::Length);
                }
                Self::Unknown {
                    command_type: other,
                    data: r.rest().to_vec(),
                }
            }
        };
        let used = len.unwrap_or(r.position());
        Ok((cmd, used))
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<(), Scte35Error> {
        match self {
            Self::Null | Self::BandwidthReservation => {}
            Self::Schedule(events) => {
                out.push(
                    u8::try_from(events.len()).map_err(|_| Scte35Error::Invalid("splice_count"))?,
                );
                for e in events {
                    e.write(out)?;
                }
            }
            Self::Insert(i) => i.write(out)?,
            Self::TimeSignal(t) => write_splice_time(out, *t),
            Self::Private { identifier, data } => {
                put_uint(out, u64::from(*identifier), 4);
                out.extend_from_slice(data);
            }
            Self::Unknown { data, .. } => out.extend_from_slice(data),
        }
        Ok(())
    }
}

/// Stable lowercase name of a `splice_command_type`.
#[must_use]
pub fn command_name(command_type: u8) -> &'static str {
    use crate::scte35::command_type as ct;
    match command_type {
        ct::SPLICE_NULL => "splice_null",
        ct::SPLICE_SCHEDULE => "splice_schedule",
        ct::SPLICE_INSERT => "splice_insert",
        ct::TIME_SIGNAL => "time_signal",
        ct::BANDWIDTH_RESERVATION => "bandwidth_reservation",
        ct::PRIVATE_COMMAND => "private_command",
        _ => "unknown",
    }
}

/// The part of a section after `splice_command_length`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// Not encrypted: the command and the descriptors.
    Clear {
        /// The splice command.
        command: SpliceCommand,
        /// The splice descriptors.
        descriptors: Vec<SpliceDescriptor>,
    },
    /// Encrypted (`encrypted_packet = 1`): `splice_command_type` up to and including the
    /// `E_CRC_32`, opaque.
    Encrypted {
        /// `encryption_algorithm` (6 bits).
        algorithm: u8,
        /// `cw_index`.
        cw_index: u8,
        /// The raw `splice_command_type`, command, descriptor loop, stuffing and `E_CRC_32`.
        data: Vec<u8>,
        /// `splice_command_length` as sent.
        command_length: u16,
    },
}

/// A `splice_info_section`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpliceInfoSection {
    /// `sap_type` (2 bits; `3` = not specified).
    pub sap_type: u8,
    /// `protocol_version` (0).
    pub protocol_version: u8,
    /// `pts_adjustment` (33 bits), added to every `pts_time` of the section.
    pub pts_adjustment: u64,
    /// `tier` (12 bits; `0xFFF` = all tiers).
    pub tier: u16,
    /// Command and descriptors, or the encrypted bytes.
    pub payload: Payload,
}

impl SpliceInfoSection {
    /// A clear section with `command`, no descriptors, `pts_adjustment` 0, all tiers.
    #[must_use]
    pub fn new(command: SpliceCommand) -> Self {
        Self {
            sap_type: 3,
            protocol_version: 0,
            pts_adjustment: 0,
            tier: 0xFFF,
            payload: Payload::Clear {
                command,
                descriptors: Vec::new(),
            },
        }
    }

    /// Parses a complete section and checks its CRC.
    pub fn parse(data: &[u8]) -> Result<Self, Scte35Error> {
        let table_id = *data.first().ok_or(Scte35Error::Truncated)?;
        if table_id != TABLE_ID {
            return Err(Scte35Error::TableId(table_id));
        }
        if data.len() < 3 {
            return Err(Scte35Error::Truncated);
        }
        let section_length = (usize::from(data[1] & 0x0F) << 8) | usize::from(data[2]);
        let total = 3 + section_length;
        if data.len() < total || section_length < 4 + 11 {
            return Err(Scte35Error::Length);
        }
        let data = &data[..total];
        if crc32_mpeg2(data) != 0 {
            return Err(Scte35Error::Crc);
        }
        let sap_type = (data[1] >> 4) & 0x03;
        let body = &data[3..total - 4];
        let mut r = Reader::new(body);
        let protocol_version = r.u8()?;
        let b = r.u8()?;
        let encrypted = b & 0x80 != 0;
        let algorithm = (b >> 1) & 0x3F;
        let pts_adjustment = ((u64::from(b) & 0x01) << 32) | r.uint(4)?;
        let cw_index = r.u8()?;
        let t = r.uint(3)? as u32;
        let tier = (t >> 12) as u16;
        let command_length = (t & 0xFFF) as u16;
        if encrypted {
            return Ok(Self {
                sap_type,
                protocol_version,
                pts_adjustment,
                tier,
                payload: Payload::Encrypted {
                    algorithm,
                    cw_index,
                    data: r.rest().to_vec(),
                    command_length,
                },
            });
        }
        let command_type = r.u8()?;
        let rest = r.rest();
        let len = (command_length != 0xFFF).then_some(usize::from(command_length));
        let (command, used) = SpliceCommand::read(command_type, rest, len)?;
        let mut r = Reader::new(rest.get(used..).ok_or(Scte35Error::Truncated)?);
        let loop_len = usize::from(r.u16()?);
        let descriptors = SpliceDescriptor::read_loop(r.bytes(loop_len)?)?;
        Ok(Self {
            sap_type,
            protocol_version,
            pts_adjustment,
            tier,
            payload: Payload::Clear {
                command,
                descriptors,
            },
        })
    }

    /// Writes the section with a fresh `CRC_32`.
    pub fn to_bytes(&self) -> Result<Vec<u8>, Scte35Error> {
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&[TABLE_ID, 0, 0]);
        out.push(self.protocol_version);
        let adj = self.pts_adjustment & PTS_MASK;
        let (encrypted, algorithm, cw_index) = match &self.payload {
            Payload::Clear { .. } => (false, 0, 0xFF),
            Payload::Encrypted {
                algorithm,
                cw_index,
                ..
            } => (true, *algorithm & 0x3F, *cw_index),
        };
        out.push(u8::from(encrypted) << 7 | algorithm << 1 | (adj >> 32) as u8);
        put_uint(&mut out, adj & 0xFFFF_FFFF, 4);
        out.push(cw_index);
        let tier = u32::from(self.tier & 0xFFF);
        match &self.payload {
            Payload::Encrypted {
                data,
                command_length,
                ..
            } => {
                put_uint(
                    &mut out,
                    u64::from(tier << 12 | u32::from(*command_length & 0xFFF)),
                    3,
                );
                out.extend_from_slice(data);
            }
            Payload::Clear {
                command,
                descriptors,
            } => {
                let mut cmd = Vec::new();
                command.write(&mut cmd)?;
                if cmd.len() >= 0xFFF {
                    return Err(Scte35Error::Invalid("splice_command_length"));
                }
                put_uint(&mut out, u64::from(tier << 12 | cmd.len() as u32), 3);
                out.push(command.command_type());
                out.extend_from_slice(&cmd);
                let mut d = Vec::new();
                for desc in descriptors {
                    desc.write(&mut d)?;
                }
                let dl = u16::try_from(d.len())
                    .map_err(|_| Scte35Error::Invalid("descriptor_loop_length"))?;
                put_uint(&mut out, u64::from(dl), 2);
                out.extend_from_slice(&d);
            }
        }
        let section_length = out.len() - 3 + 4;
        if section_length > 4093 {
            return Err(Scte35Error::Invalid("section_length"));
        }
        out[1] = (self.sap_type & 0x03) << 4 | (section_length >> 8) as u8;
        out[2] = section_length as u8;
        let crc = crc32_mpeg2(&out);
        put_uint(&mut out, u64::from(crc), 4);
        Ok(out)
    }

    /// Whether the section is encrypted.
    #[must_use]
    pub fn encrypted(&self) -> bool {
        matches!(self.payload, Payload::Encrypted { .. })
    }

    /// The command (`None` when encrypted).
    #[must_use]
    pub fn command(&self) -> Option<&SpliceCommand> {
        match &self.payload {
            Payload::Clear { command, .. } => Some(command),
            Payload::Encrypted { .. } => None,
        }
    }

    /// The descriptors (empty when encrypted).
    #[must_use]
    pub fn descriptors(&self) -> &[SpliceDescriptor] {
        match &self.payload {
            Payload::Clear { descriptors, .. } => descriptors,
            Payload::Encrypted { .. } => &[],
        }
    }

    /// The segmentation descriptors.
    pub fn segmentations(&self) -> impl Iterator<Item = &SegmentationDescriptor> {
        self.descriptors().iter().filter_map(|d| match d {
            SpliceDescriptor::Segmentation(s) => Some(s),
            _ => None,
        })
    }

    /// The splice time of the command with `pts_adjustment` applied (33-bit wrap):
    /// `splice_insert` and `time_signal` with a specified time. `None` for an immediate or
    /// unspecified time and for other commands.
    #[must_use]
    pub fn splice_pts(&self) -> Option<u64> {
        let t = match self.command()? {
            SpliceCommand::Insert(i) if !i.cancel && !i.immediate => i.splice_time(),
            SpliceCommand::TimeSignal(t) => *t,
            _ => None,
        }?;
        Some((t + self.pts_adjustment) & PTS_MASK)
    }

    /// What the cue means for an ad break: out (with its planned duration) or back in.
    /// `splice_insert` decides by `out_of_network_indicator`; `time_signal` by its first
    /// segmentation descriptor of an advertisement, break, placement opportunity or ad block
    /// type. `None` for anything else (cancellations, `splice_null`, other segmentation types).
    #[must_use]
    pub fn cue(&self) -> Option<Cue> {
        match self.command()? {
            SpliceCommand::Insert(i) if !i.cancel => Some(if i.out_of_network {
                Cue::Out {
                    duration: i.break_duration.map(|d| d.duration),
                }
            } else {
                Cue::In
            }),
            SpliceCommand::TimeSignal(_) => {
                self.segmentations().filter(|s| !s.cancel).find_map(|s| {
                    if segmentation_type::is_out(s.type_id) {
                        Some(Cue::Out {
                            duration: s.duration,
                        })
                    } else if segmentation_type::is_in(s.type_id) {
                        Some(Cue::In)
                    } else {
                        None
                    }
                })
            }
            _ => None,
        }
    }

    /// The event id: `splice_event_id` of a `splice_insert`, else `segmentation_event_id` of
    /// the first segmentation descriptor.
    #[must_use]
    pub fn event_id(&self) -> Option<u32> {
        match self.command()? {
            SpliceCommand::Insert(i) => Some(i.event_id),
            _ => self.segmentations().next().map(|s| s.event_id),
        }
    }
}

/// Meaning of a cue for an ad break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    /// Leave the network feed (a break starts), with its planned duration (90 kHz).
    Out {
        /// Planned duration on the 90 kHz clock, if the cue gives one.
        duration: Option<u64>,
    },
    /// Return to the network feed.
    In,
}

/// Adds `delta` (90 kHz ticks, may be negative) to the `pts_adjustment` of the section in
/// `section` (33-bit wrap) and rewrites its `CRC_32`. Works on encrypted sections too. Used
/// when timestamps of the stream are shifted, so the splice times stay right relative to the
/// new timeline.
pub fn adjust_pts(section: &mut [u8], delta: i64) -> Result<(), Scte35Error> {
    if section.first() != Some(&TABLE_ID) {
        return Err(Scte35Error::TableId(section.first().copied().unwrap_or(0)));
    }
    if section.len() < 3 {
        return Err(Scte35Error::Truncated);
    }
    let total = 3 + ((usize::from(section[1] & 0x0F) << 8) | usize::from(section[2]));
    if section.len() < total || total < 3 + 15 {
        return Err(Scte35Error::Length);
    }
    let s = &mut section[..total];
    let old =
        ((u64::from(s[4]) & 0x01) << 32) | u64::from(u32::from_be_bytes([s[5], s[6], s[7], s[8]]));
    let new = (old as i64).wrapping_add(delta).rem_euclid(1 << 33) as u64;
    s[4] = (s[4] & 0xFE) | (new >> 32) as u8;
    s[5..9].copy_from_slice(&((new & 0xFFFF_FFFF) as u32).to_be_bytes());
    let crc = crc32_mpeg2(&s[..total - 4]);
    s[total - 4..].copy_from_slice(&crc.to_be_bytes());
    Ok(())
}

/// Whether the PMT entry `stream` (of `pmt`) carries SCTE-35: stream type `0x86`, or a
/// private stream with a `CUEI` registration descriptor on the stream.
#[must_use]
pub fn is_scte35_stream(stream: &PmtStream) -> bool {
    stream.stream_type == STREAM_TYPE
        || stream.descriptors.iter().any(|d| {
            d.tag == crate::descriptor::tag::REGISTRATION && d.data.get(..4) == Some(b"CUEI")
        })
}

/// The SCTE-35 PIDs of a program.
#[must_use]
pub fn pids(pmt: &Pmt) -> Vec<u16> {
    pmt.streams
        .iter()
        .filter(|s| is_scte35_stream(s))
        .map(|s| s.pid)
        .collect()
}

/// Whether the program loop of `pmt` has the `CUEI` registration descriptor that SCTE 35
/// asks for when the program carries cues.
#[must_use]
pub fn has_cuei_registration(pmt: &Pmt) -> bool {
    pmt.program_descriptors
        .iter()
        .any(|d| d.tag == crate::descriptor::tag::REGISTRATION && d.data.get(..4) == Some(b"CUEI"))
}

/// The `CUEI` registration descriptor.
#[must_use]
pub fn cuei_registration() -> crate::Descriptor {
    crate::Descriptor {
        tag: crate::descriptor::tag::REGISTRATION,
        data: b"CUEI".to_vec(),
    }
}

/// Upper-case hex with a `0x` prefix (the form of `SCTE35-OUT` in an HLS `EXT-X-DATERANGE`).
#[must_use]
pub fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(2 + data.len() * 2);
    s.push_str("0x");
    for b in data {
        let _ = write!(s, "{b:02X}");
    }
    s
}
