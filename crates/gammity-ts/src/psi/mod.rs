//! PSI table models with byte-exact parse and serialize.
//!
//! Every model represents one section of its table and keeps `section_number` and
//! `last_section_number`, so tables that span several sections can be handled section by
//! section. [`pat::Pat`] additionally offers helpers to split and merge multi-section PATs.

use std::fmt;

pub mod pat;
pub mod pmt;

/// `table_id` of the program association section.
pub const TABLE_ID_PAT: u8 = 0x00;
/// `table_id` of the conditional access section.
pub const TABLE_ID_CAT: u8 = 0x01;
/// `table_id` of the program map section.
pub const TABLE_ID_PMT: u8 = 0x02;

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
