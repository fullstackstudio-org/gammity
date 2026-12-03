//! Converters from the configuration of other MPEG-TS restreamers to a gammity config.
//!
//! Pure: no I/O, no network, no clock. The input is the raw bytes of the other platform's
//! configuration; the output is a [`gammity_config::Config`] that passes
//! [`gammity_config::validate`] without errors, plus a report of everything that was mapped
//! approximately, left out or could not be converted ([`ReportItem`]).
//!
//! Platforms live in their own module behind [`Platform`] and the [`Importer`] trait. Only
//! Cesbo Astra ([`astra`]) exists today; other platforms slot in as new enum variants.
//!
//! [`merge`] adds an imported config to an existing one (skipping or renaming colliding
//! ids) or replaces the content of the existing one.

#![forbid(unsafe_code)]

pub mod astra;
mod finish;
mod ids;
pub mod merge;
mod report;
pub mod tsduck;
mod value;

use std::{fmt, str::FromStr};

use gammity_config::Config;

pub use merge::{MergeMode, merge};
pub use report::{ReportItem, ReportSeverity, format_report_text};

/// A platform whose configuration can be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    /// Cesbo Astra: the JSON config of Astra 5 and later (`/etc/astra/astra.conf`) and the
    /// Lua scripts of older versions (`make_channel{...}`, `dvb_tune{...}`).
    Astra,
}

impl Platform {
    /// Every platform, in the order they are offered.
    pub const ALL: &'static [Platform] = &[Platform::Astra];

    /// The name used on the command line and in API paths.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Astra => "astra",
        }
    }

    /// The importer of this platform.
    #[must_use]
    pub fn importer(self) -> &'static dyn Importer {
        match self {
            Self::Astra => &astra::AstraImporter,
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|p| p.as_str().eq_ignore_ascii_case(s))
            .ok_or_else(|| {
                let names: Vec<&str> = Self::ALL.iter().map(|p| p.as_str()).collect();
                format!("unknown platform {s:?}; supported: {}", names.join(", "))
            })
    }
}

/// Converts one platform's configuration.
pub trait Importer: Sync {
    /// Convert `input` (the raw configuration bytes).
    fn import(&self, input: &[u8]) -> Result<ImportResult, ImportError>;
}

/// The converted configuration and the report.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportResult {
    /// The gammity configuration. It validates without errors.
    pub config: Config,
    /// What happened during the conversion, in source order.
    pub report: Vec<ReportItem>,
}

impl ImportResult {
    /// Whether some part of the source could not be converted.
    #[must_use]
    pub fn has_unsupported(&self) -> bool {
        self.report
            .iter()
            .any(|r| r.severity == ReportSeverity::Unsupported)
    }
}

/// The input could not be read at all (not valid JSON, not a Lua script, not an Astra
/// configuration).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    /// What is wrong, for people.
    pub message: String,
    /// 1-based line of the problem, when known.
    pub line: Option<usize>,
}

impl ImportError {
    pub(crate) fn new(message: impl Into<String>, line: Option<usize>) -> Self {
        Self {
            message: message.into(),
            line,
        }
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ImportError {}

/// Convert `input`, the raw configuration of `platform`.
pub fn import(platform: Platform, input: &[u8]) -> Result<ImportResult, ImportError> {
    platform.importer().import(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_names_round_trip() {
        for p in Platform::ALL {
            assert_eq!(p.as_str().parse::<Platform>(), Ok(*p));
        }
        assert_eq!("ASTRA".parse::<Platform>(), Ok(Platform::Astra));
        assert!("flussonic".parse::<Platform>().is_err());
    }
}
