//! PSI table models with byte-exact parse and serialize.
//!
//! Every model represents one section of its table and keeps `section_number` and
//! `last_section_number`, so tables that span several sections can be handled section by
//! section. The table models offer `to_sections` / `merge` helpers to split a table that
//! does not fit one section and to put the sections of one version back together.
//!
//! - [`pat`], [`pmt`], [`cat`]: MPEG-2 PSI.
//! - [`sdt`], [`nit`], [`eit`], [`tdt_tot`]: DVB SI (ETSI EN 300 468).

use std::fmt;

pub mod cat;
pub mod eit;
pub mod nit;
pub mod pat;
pub mod pmt;
pub mod sdt;
pub mod tdt_tot;

/// PID of the NIT.
pub const PID_NIT: u16 = 0x0010;
/// PID of the SDT (and BAT).
pub const PID_SDT: u16 = 0x0011;
/// PID of the EIT.
pub const PID_EIT: u16 = 0x0012;
/// PID of the TDT and TOT.
pub const PID_TDT: u16 = 0x0014;

/// `table_id` of the program association section.
pub const TABLE_ID_PAT: u8 = 0x00;
/// `table_id` of the conditional access section.
pub const TABLE_ID_CAT: u8 = 0x01;
/// `table_id` of the program map section.
pub const TABLE_ID_PMT: u8 = 0x02;
/// `table_id` of the network information section, actual network.
pub const TABLE_ID_NIT_ACTUAL: u8 = 0x40;
/// `table_id` of the network information section, other network.
pub const TABLE_ID_NIT_OTHER: u8 = 0x41;
/// `table_id` of the service description section, actual transport stream.
pub const TABLE_ID_SDT_ACTUAL: u8 = 0x42;
/// `table_id` of the service description section, other transport stream.
pub const TABLE_ID_SDT_OTHER: u8 = 0x46;
/// `table_id` of the EIT present/following section, actual transport stream.
pub const TABLE_ID_EIT_PF_ACTUAL: u8 = 0x4E;
/// `table_id` of the EIT present/following section, other transport stream.
pub const TABLE_ID_EIT_PF_OTHER: u8 = 0x4F;
/// First `table_id` of the EIT schedule, actual transport stream (up to 0x5F).
pub const TABLE_ID_EIT_SCHEDULE_ACTUAL: u8 = 0x50;
/// First `table_id` of the EIT schedule, other transport stream (up to 0x6F).
pub const TABLE_ID_EIT_SCHEDULE_OTHER: u8 = 0x60;
/// `table_id` of the time and date section.
pub const TABLE_ID_TDT: u8 = 0x70;
/// `table_id` of the time offset section.
pub const TABLE_ID_TOT: u8 = 0x73;

/// `table_id` of the BAT.
pub const TABLE_ID_BAT: u8 = 0x4A;
/// `table_id` of the AIT (ETSI TS 102 809).
pub const TABLE_ID_AIT: u8 = 0x74;

/// The identity of a table within one transport stream, as `(table_id, extension)`: tables
/// that a transport stream carries only once (PAT, CAT, NIT actual, SDT actual, TDT, TOT)
/// are identified by their `table_id` alone (extension 0); all others by `table_id` and
/// `table_id_extension`. Used to decide whether one table replaces another.
#[must_use]
pub fn table_identity(table_id: u8, table_id_extension: u16) -> (u8, u16) {
    match table_id {
        TABLE_ID_PAT | TABLE_ID_CAT | TABLE_ID_NIT_ACTUAL | TABLE_ID_SDT_ACTUAL | TABLE_ID_TDT
        | TABLE_ID_TOT => (table_id, 0),
        _ => (table_id, table_id_extension),
    }
}

/// Error returned when parsing or serializing sections, tables and descriptors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsiError {
    /// The data ends before the structure it announces.
    Truncated,
    /// The data is longer than the length field says.
    LengthMismatch,
    /// The section does not use the long (syntax indicator = 1) form.
    NotLongSection,
    /// The stored CRC does not match the computed one.
    CrcMismatch {
        /// CRC found in the section.
        stored: u32,
        /// CRC computed over the section.
        computed: u32,
    },
    /// The section has a different `table_id` than the table being parsed.
    UnexpectedTableId(u8),
    /// A length (section, descriptor, loop) is larger than the format allows.
    TooLong(usize),
    /// A field has a value the format does not allow.
    Malformed(&'static str),
}

impl fmt::Display for PsiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "data truncated"),
            Self::LengthMismatch => write!(f, "data longer than its length field"),
            Self::NotLongSection => write!(f, "not a long-form section"),
            Self::CrcMismatch { stored, computed } => {
                write!(
                    f,
                    "CRC mismatch: stored {stored:#010x}, computed {computed:#010x}"
                )
            }
            Self::UnexpectedTableId(id) => write!(f, "unexpected table_id {id:#04x}"),
            Self::TooLong(len) => write!(f, "length {len} exceeds the allowed maximum"),
            Self::Malformed(what) => write!(f, "malformed {what}"),
        }
    }
}

impl std::error::Error for PsiError {}

/// Header fields shared by the sections of one table, used to merge multi-section tables.
pub(crate) trait SectionParts {
    fn section_number(&self) -> u8;
    fn last_section_number(&self) -> u8;
    /// Whether `other` belongs to the same table version (ids, version, current/next).
    fn same_table(&self, other: &Self) -> bool;
}

/// Orders the sections of one table version by `section_number`, checking that every
/// section is present exactly once and that they agree on the table header.
pub(crate) fn ordered_sections<'a, T: SectionParts>(
    sections: &'a [T],
    what: &'static str,
) -> Result<Vec<&'a T>, PsiError> {
    let first = sections.first().ok_or(PsiError::Truncated)?;
    let count = usize::from(first.last_section_number()) + 1;
    if sections.len() != count {
        return Err(PsiError::Malformed(what));
    }
    let mut ordered: Vec<Option<&T>> = vec![None; count];
    for s in sections {
        if !first.same_table(s) || s.last_section_number() != first.last_section_number() {
            return Err(PsiError::Malformed(what));
        }
        let slot = ordered
            .get_mut(usize::from(s.section_number()))
            .ok_or(PsiError::Malformed(what))?;
        if slot.replace(s).is_some() {
            return Err(PsiError::Malformed(what));
        }
    }
    Ok(ordered.into_iter().flatten().collect())
}

/// Splits `items` into consecutive groups whose encoded size stays within `budget` bytes.
/// Always returns at least one (possibly empty) group and at most 256 groups.
pub(crate) fn chunk_by_size<T>(
    items: &[T],
    budget: usize,
    size: impl Fn(&T) -> usize,
) -> Result<Vec<&[T]>, PsiError> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut used = 0;
    for (i, item) in items.iter().enumerate() {
        let n = size(item);
        if n > budget {
            return Err(PsiError::TooLong(n));
        }
        if used + n > budget {
            chunks.push(items.get(start..i).unwrap_or_default());
            start = i;
            used = 0;
        }
        used += n;
    }
    chunks.push(items.get(start..).unwrap_or_default());
    if chunks.len() > 256 {
        return Err(PsiError::TooLong(chunks.len()));
    }
    Ok(chunks)
}

/// Reads a 12-bit length that follows 4 reserved bits.
pub(crate) fn len12(hi: u8, lo: u8) -> usize {
    (usize::from(hi & 0x0F) << 8) | usize::from(lo)
}

/// Encodes a 12-bit loop length with the 4 reserved bits set; fails above `max`.
pub(crate) fn loop_len_field(len: usize, max: usize) -> Result<[u8; 2], PsiError> {
    u16::try_from(len)
        .ok()
        .filter(|_| len <= max)
        .map(|l| (0xF000 | l).to_be_bytes())
        .ok_or(PsiError::TooLong(len))
}

/// Splits a descriptor loop preceded by a 12-bit length off `data`.
pub(crate) fn take_descriptor_loop(
    data: &[u8],
) -> Result<(Vec<crate::descriptor::Descriptor>, &[u8]), PsiError> {
    let (len, rest) = data.split_at_checked(2).ok_or(PsiError::Truncated)?;
    let n = len12(
        len.first().copied().unwrap_or(0),
        len.get(1).copied().unwrap_or(0),
    );
    let (loop_bytes, rest) = rest.split_at_checked(n).ok_or(PsiError::Truncated)?;
    Ok((crate::descriptor::Descriptor::parse_loop(loop_bytes)?, rest))
}
