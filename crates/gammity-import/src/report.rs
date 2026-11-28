//! The import report.

use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How much attention a report item needs.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReportSeverity {
    /// Converted; the note explains a renamed id, a default or a small difference.
    Info,
    /// Converted, but the behaviour may differ or a manual step is needed.
    Warning,
    /// Not converted: gammity has no equivalent, or the source could not be understood.
    Unsupported,
}

impl ReportSeverity {
    /// The lowercase name, as serialized.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Unsupported => "unsupported",
        }
    }
}

/// One finding of an import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReportItem {
    /// How much attention it needs.
    pub severity: ReportSeverity,
    /// Where in the source it is, for example `make_stream[3].input[1]` or
    /// `line 12: make_channel`; empty for the whole file.
    pub path_in_source: String,
    /// What happened, for people.
    pub message: String,
    /// What to do about it, when there is something to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

impl ReportItem {
    pub(crate) fn new(
        severity: ReportSeverity,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity,
            path_in_source: path.into(),
            message: message.into(),
            suggestion: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn suggest(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }
}

/// Collects report items.
#[derive(Debug, Default)]
pub(crate) struct Report {
    pub(crate) items: Vec<ReportItem>,
}

impl Report {
    pub(crate) fn info(&mut self, path: &str, message: impl Into<String>) -> &mut ReportItem {
        self.push(ReportSeverity::Info, path, message)
    }

    pub(crate) fn warn(&mut self, path: &str, message: impl Into<String>) -> &mut ReportItem {
        self.push(ReportSeverity::Warning, path, message)
    }

    pub(crate) fn unsupported(
        &mut self,
        path: &str,
        message: impl Into<String>,
    ) -> &mut ReportItem {
        self.push(ReportSeverity::Unsupported, path, message)
    }

    fn push(
        &mut self,
        severity: ReportSeverity,
        path: &str,
        message: impl Into<String>,
    ) -> &mut ReportItem {
        self.items.push(ReportItem::new(severity, path, message));
        let last = self.items.len() - 1;
        &mut self.items[last]
    }
}

/// Prefix of the report items that repeat a warning of gammity's own validation of the
/// converted config.
pub(crate) const VALIDATION_PREFIX: &str = "gammity warns: ";

impl ReportItem {
    /// Whether this item repeats a validation warning of the converted config on its own.
    /// When the import is merged into another config, the merged config's own validation
    /// replaces these.
    #[must_use]
    pub fn is_validation_warning(&self) -> bool {
        self.message.starts_with(VALIDATION_PREFIX)
    }

    /// Adds a suggestion in place (builder use on `&mut`).
    pub(crate) fn hint(&mut self, suggestion: impl Into<String>) {
        self.suggestion = Some(suggestion.into());
    }
}

/// The report as text for a terminal: grouped by severity (unsupported first), one line per
/// item with the suggestion indented below it, and a summary line.
#[must_use]
pub fn format_report_text(items: &[ReportItem]) -> String {
    let mut out = String::new();
    for severity in [
        ReportSeverity::Unsupported,
        ReportSeverity::Warning,
        ReportSeverity::Info,
    ] {
        let group: Vec<&ReportItem> = items.iter().filter(|i| i.severity == severity).collect();
        if group.is_empty() {
            continue;
        }
        let _ = writeln!(out, "{} ({}):", severity.as_str(), group.len());
        for item in group {
            if item.path_in_source.is_empty() {
                let _ = writeln!(out, "  {}", item.message);
            } else {
                let _ = writeln!(out, "  {}: {}", item.path_in_source, item.message);
            }
            if let Some(s) = &item.suggestion {
                let _ = writeln!(out, "      -> {s}");
            }
        }
    }
    let count = |s| items.iter().filter(|i| i.severity == s).count();
    let _ = writeln!(
        out,
        "{} unsupported, {} warnings, {} notes",
        count(ReportSeverity::Unsupported),
        count(ReportSeverity::Warning),
        count(ReportSeverity::Info)
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_report_groups_by_severity() {
        let items = vec![
            ReportItem::new(ReportSeverity::Info, "a", "note"),
            ReportItem::new(ReportSeverity::Unsupported, "b", "missing").suggest("do x"),
        ];
        let text = format_report_text(&items);
        let unsupported = text.find("unsupported (1)").unwrap_or(usize::MAX);
        let info = text.find("info (1)").unwrap_or(0);
        assert!(unsupported < info, "{text}");
        assert!(text.contains("-> do x"));
        assert!(text.ends_with("1 unsupported, 0 warnings, 1 notes\n"));
    }
}
