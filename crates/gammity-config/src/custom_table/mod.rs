//! Custom PSI/SI tables: encoding of the JSON model ([`crate::model::CustomTable`]) into
//! sections, decoding of sections back into the model (for the dashboard preview and for
//! binary tables), and the facts the runtime and the validation need (PID, interval, the
//! identity of the table).
//!
//! Every section that leaves here is complete: section numbering, lengths and CRCs are
//! computed. The version is 0; the carousel that sends the table owns the version and moves
//! it on whenever the content changes.

mod decode;
mod encode;
pub mod util;

pub use decode::{DecodedSection, decode_sections, decode_table};
pub use encode::{encode_descriptor, encode_descriptors, encode_table, raw_sections};

use std::fmt;

use gammity_ts::psi::table_identity;

use crate::model::{CustomTable, CustomTableMode, TableDef};

/// Largest `section_length` of PSI and most DVB SI sections (PAT, PMT, CAT, NIT, SDT, BAT,
/// TOT, AIT).
pub const MAX_SI_SECTION_LENGTH: usize = 1021;
/// Largest `section_length` of EIT and private sections.
pub const MAX_PRIVATE_SECTION_LENGTH: usize = 4093;

/// `table_id` values.
pub mod table_ids {
    /// PAT.
    pub const PAT: u8 = 0x00;
    /// CAT.
    pub const CAT: u8 = 0x01;
    /// PMT.
    pub const PMT: u8 = 0x02;
    /// NIT actual.
    pub const NIT_ACTUAL: u8 = 0x40;
    /// NIT other.
    pub const NIT_OTHER: u8 = 0x41;
    /// SDT actual.
    pub const SDT_ACTUAL: u8 = 0x42;
    /// SDT other.
    pub const SDT_OTHER: u8 = 0x46;
    /// BAT.
    pub const BAT: u8 = 0x4A;
    /// EIT present/following actual.
    pub const EIT_PF_ACTUAL: u8 = 0x4E;
    /// EIT present/following other.
    pub const EIT_PF_OTHER: u8 = 0x4F;
    /// First EIT schedule actual.
    pub const EIT_SCHEDULE_ACTUAL: u8 = 0x50;
    /// First EIT schedule other.
    pub const EIT_SCHEDULE_OTHER: u8 = 0x60;
    /// TDT.
    pub const TDT: u8 = 0x70;
    /// TOT.
    pub const TOT: u8 = 0x73;
    /// AIT.
    pub const AIT: u8 = 0x74;
}

/// A problem with a custom table: where (relative to the table entry, for example
/// `table.services[0].descriptors[1].service_name`) and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomTableError {
    /// Path inside the table entry.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for CustomTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for CustomTableError {}

/// A custom table, encoded and ready for a carousel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledTable {
    /// The PID it goes out on.
    pub pid: u16,
    /// Repetition interval in milliseconds.
    pub interval_ms: u32,
    /// Add or replace.
    pub mode: CustomTableMode,
    /// `table_id` of the sections.
    pub table_id: u8,
    /// `table_id_extension` (0 for short sections).
    pub extension: u16,
    /// The complete sections, CRC included.
    pub sections: Vec<Vec<u8>>,
    /// A TDT or TOT without a fixed time: `UTC_time` is set to the clock at every
    /// repetition.
    pub live_time: bool,
}

impl CompiledTable {
    /// `(table_id, extension)` as [`table_identity`] defines it.
    #[must_use]
    pub fn identity(&self) -> (u8, u16) {
        table_identity(self.table_id, self.extension)
    }
}

/// The standard PID of a table type (`None` for PMT, AIT and generic tables).
#[must_use]
pub fn default_pid(table_id: u8) -> Option<u16> {
    match table_id {
        table_ids::PAT => Some(0x0000),
        table_ids::CAT => Some(0x0001),
        table_ids::NIT_ACTUAL | table_ids::NIT_OTHER => Some(0x0010),
        table_ids::SDT_ACTUAL | table_ids::SDT_OTHER | table_ids::BAT => Some(0x0011),
        0x4E..=0x6F => Some(0x0012),
        table_ids::TDT | table_ids::TOT => Some(0x0014),
        _ => None,
    }
}

/// The usual repetition interval of a table type in milliseconds.
#[must_use]
pub fn default_interval_ms(table_id: u8) -> u32 {
    match table_id {
        table_ids::PAT | table_ids::PMT => 100,
        table_ids::SDT_ACTUAL => 500,
        table_ids::TDT | table_ids::TOT => 5000,
        0x50..=0x6F => 10_000,
        _ => 2000,
    }
}

/// The `table_id` a definition encodes to.
#[must_use]
pub fn def_table_id(def: &TableDef) -> u8 {
    match def {
        TableDef::Pat(_) => table_ids::PAT,
        TableDef::Pmt(_) => table_ids::PMT,
        TableDef::Cat(_) => table_ids::CAT,
        TableDef::Nit(t) if t.actual => table_ids::NIT_ACTUAL,
        TableDef::Nit(_) => table_ids::NIT_OTHER,
        TableDef::Bat(_) => table_ids::BAT,
        TableDef::Sdt(t) if t.actual => table_ids::SDT_ACTUAL,
        TableDef::Sdt(_) => table_ids::SDT_OTHER,
        TableDef::Eit(t) => encode::eit_table_id(t),
        TableDef::Tdt(_) => table_ids::TDT,
        TableDef::Tot(_) => table_ids::TOT,
        TableDef::Ait(_) => table_ids::AIT,
        TableDef::GenericLong(t) => t.table_id,
        TableDef::GenericShort(t) => t.table_id,
    }
}

/// The sections of an entry: from `table`, `hex` or `base64` (exactly one must be given).
pub fn sections_of(t: &CustomTable) -> Result<Vec<Vec<u8>>, CustomTableError> {
    let given = usize::from(t.table.is_some())
        + usize::from(!t.hex.is_empty())
        + usize::from(!t.base64.is_empty());
    if given != 1 {
        return Err(CustomTableError {
            path: String::new(),
            message: if given == 0 {
                "give the table as `table` (JSON), `hex` or `base64`".to_owned()
            } else {
                "give only one of `table`, `hex` and `base64`".to_owned()
            },
        });
    }
    match &t.table {
        Some(def) => encode_table(def),
        None => raw_sections(t),
    }
}

/// Encodes an entry and works out its PID, interval and identity.
pub fn compile(t: &CustomTable) -> Result<CompiledTable, CustomTableError> {
    let sections = sections_of(t)?;
    let first = sections.first().ok_or_else(|| CustomTableError {
        path: String::new(),
        message: "has no sections".to_owned(),
    })?;
    let table_id = first[0];
    let long = first.get(1).is_some_and(|b| b & 0x80 != 0);
    let extension = if long {
        u16::from_be_bytes([first[3], first[4]])
    } else {
        0
    };
    let pid = match t.pid.or_else(|| default_pid(table_id)) {
        Some(pid) if pid <= 0x1FFE => pid,
        Some(pid) => {
            return Err(CustomTableError {
                path: "pid".to_owned(),
                message: format!("{pid} is not a PID that can carry a table (0..8190)"),
            });
        }
        None => {
            return Err(CustomTableError {
                path: "pid".to_owned(),
                message: format!("is required: table_id {table_id:#04x} has no standard PID"),
            });
        }
    };
    let live_time = matches!(
        &t.table,
        Some(TableDef::Tdt(d)) if d.utc_time.is_none()
    ) || matches!(&t.table, Some(TableDef::Tot(d)) if d.utc_time.is_none());
    Ok(CompiledTable {
        pid,
        interval_ms: t
            .interval_ms
            .unwrap_or_else(|| default_interval_ms(table_id)),
        mode: t.mode,
        table_id,
        extension,
        sections,
        live_time,
    })
}

/// A readable name of a `table_id`.
#[must_use]
pub fn table_name(table_id: u8) -> String {
    match table_id {
        table_ids::PAT => "PAT".to_owned(),
        table_ids::CAT => "CAT".to_owned(),
        table_ids::PMT => "PMT".to_owned(),
        table_ids::NIT_ACTUAL => "NIT actual".to_owned(),
        table_ids::NIT_OTHER => "NIT other".to_owned(),
        table_ids::SDT_ACTUAL => "SDT actual".to_owned(),
        table_ids::SDT_OTHER => "SDT other".to_owned(),
        table_ids::BAT => "BAT".to_owned(),
        table_ids::EIT_PF_ACTUAL => "EIT present/following actual".to_owned(),
        table_ids::EIT_PF_OTHER => "EIT present/following other".to_owned(),
        0x50..=0x5F => format!("EIT schedule actual {}", table_id - 0x50),
        0x60..=0x6F => format!("EIT schedule other {}", table_id - 0x60),
        table_ids::TDT => "TDT".to_owned(),
        0x72 => "ST".to_owned(),
        table_ids::TOT => "TOT".to_owned(),
        table_ids::AIT => "AIT".to_owned(),
        0x80..=0xFE => format!("private table {table_id:#04x}"),
        _ => format!("table {table_id:#04x}"),
    }
}

/// A short label of an entry for logs and messages: its name, else its table type and PID.
#[must_use]
pub fn label(t: &CustomTable, index: usize) -> String {
    match &t.name {
        Some(n) if !n.is_empty() => n.clone(),
        _ => format!("custom table {}", index + 1),
    }
}

#[cfg(test)]
mod tests;
