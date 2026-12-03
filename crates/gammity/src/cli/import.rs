//! `gammity import <platform> <file|->`: convert another restreamer's configuration.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use gammity::docs;
use gammity::term::{self, Level, Style};
use gammity_import::{MergeMode, Platform, ReportItem, ReportSeverity};

/// Format of the report on stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ReportFormat {
    /// Grouped by severity, for people.
    Text,
    /// The report items as a JSON array.
    Json,
}

/// What `gammity import` was asked to do.
#[derive(Debug)]
pub struct Options {
    /// Source platform.
    pub platform: Platform,
    /// Source file, `-` for stdin.
    pub input: PathBuf,
    /// Where to write the config; stdout when not set.
    pub output: Option<PathBuf>,
    /// An existing gammity config to add the import to.
    pub merge_into: Option<PathBuf>,
    /// How colliding ids are handled with `merge_into`.
    pub on_collision: MergeMode,
    /// Also write the report as JSON to this file.
    pub report: Option<PathBuf>,
    /// Format of the report on stderr.
    pub report_format: ReportFormat,
}

/// Exit codes: 0 converted, 2 converted but some items are unsupported, 1 the input (or the
/// merge target) could not be read or the result is not a valid config.
pub fn run(options: &Options) -> ExitCode {
    match convert(options) {
        Ok(unsupported) => {
            if unsupported {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn read_input(path: &Path) -> Result<Vec<u8>, String> {
    if path.as_os_str() == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .read_to_end(&mut buf)
            .map_err(|e| format!("reading stdin: {e}"))?;
        return Ok(buf);
    }
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn convert(options: &Options) -> Result<bool, String> {
    let bytes = read_input(&options.input)?;
    let result = gammity_import::import(options.platform, &bytes).map_err(|e| {
        format!(
            "{}: not a readable {} configuration: {e}",
            options.input.display(),
            options.platform
        )
    })?;
    let unsupported = result.has_unsupported();
    let mut report = result.report;
    let config = match &options.merge_into {
        None => result.config,
        Some(path) => {
            let existing = gammity_config::load_file(path).map_err(|e| {
                format!(
                    "{}: the config to merge into is not valid:\n{e}",
                    path.display()
                )
            })?;
            let (merged, notes) =
                gammity_import::merge(&existing.config, &result.config, options.on_collision);
            report.retain(|r| !r.is_validation_warning());
            report.extend(notes);
            let issues = gammity_config::validate(&merged);
            if gammity_config::has_errors(&issues) {
                print_report(options, &report, None);
                super::print_issues(&issues);
                return Err(format!(
                    "the merged config is not valid (see above); nothing was written. Try --on-collision rename, or fix {} first",
                    path.display()
                ));
            }
            super::print_issues(&issues);
            merged
        }
    };
    let text = config.to_canonical_json();
    match &options.output {
        Some(path) => {
            std::fs::write(path, &text).map_err(|e| format!("{}: {e}", path.display()))?
        }
        None => std::io::stdout()
            .lock()
            .write_all(text.as_bytes())
            .map_err(|e| format!("writing stdout: {e}"))?,
    }
    if let Some(path) = &options.report {
        let json = serde_json::to_string_pretty(&report).unwrap_or_default();
        std::fs::write(path, json + "\n").map_err(|e| format!("{}: {e}", path.display()))?;
    }
    print_report(options, &report, Some(config.streams.len()));
    Ok(unsupported)
}

fn print_report(options: &Options, report: &[ReportItem], streams: Option<usize>) {
    match options.report_format {
        ReportFormat::Text => eprint!(
            "{}",
            render_report(
                Style::detect_stderr(),
                options.platform,
                report,
                streams,
                options.output.as_deref(),
            )
        ),
        ReportFormat::Json => {
            eprintln!(
                "{}",
                serde_json::to_string_pretty(report).unwrap_or_default()
            );
        }
    }
}

/// The report for people: the verdict, then what was not converted, what needs a look and the
/// notes, then what to do next. `streams` is the size of the result when there is one.
fn render_report(
    style: Style,
    platform: Platform,
    items: &[ReportItem],
    streams: Option<usize>,
    output: Option<&Path>,
) -> String {
    let of = |s: ReportSeverity| -> Vec<&ReportItem> {
        items.iter().filter(|i| i.severity == s).collect()
    };
    let (unsupported, warnings, notes) = (
        of(ReportSeverity::Unsupported),
        of(ReportSeverity::Warning),
        of(ReportSeverity::Info),
    );
    let mut out = term::title(style, &format!("gammity import {platform}"));
    let mut parts = Vec::new();
    if let Some(n) = streams {
        parts.push(format!("converted {}", term::count(n, "stream")));
    }
    parts.push(format!("{} unsupported", unsupported.len()));
    parts.push(term::count(warnings.len(), "warning"));
    parts.push(term::count(notes.len(), "note"));
    let level = if streams.is_none() {
        Level::Fail
    } else if unsupported.is_empty() {
        Level::Ok
    } else {
        Level::Warn
    };
    out.push_str(&term::summary(style, level, &parts));
    for (heading, list, level) in [
        ("Not converted", &unsupported, Level::Fail),
        ("Needs a look", &warnings, Level::Warn),
        ("Notes", &notes, Level::Info),
    ] {
        if list.is_empty() {
            continue;
        }
        out.push_str(&format!("\n{}", term::heading(style, heading)));
        for item in list {
            let text = if item.path_in_source.is_empty() {
                item.message.clone()
            } else {
                format!("{}: {}", item.path_in_source, item.message)
            };
            out.push_str(&format!("    {} {text}\n", style.mark(level)));
            if let Some(s) = &item.suggestion {
                out.push_str(&format!("      {} {s}\n", style.arrow()));
            }
        }
    }
    if streams.is_some() {
        let next = match output {
            Some(path) => ("Next", format!("gammity check {}", path.display())),
            None => (
                "Save it",
                "add -o gammity.json (or redirect stdout), then run gammity check gammity.json"
                    .to_owned(),
            ),
        };
        out.push('\n');
        out.push_str(&term::rows(style, &[next]));
    }
    out.push_str(&format!("\n  {}\n", docs::line(style, docs::IMPORT)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(
        severity: ReportSeverity,
        path: &str,
        message: &str,
        suggestion: Option<&str>,
    ) -> ReportItem {
        ReportItem {
            severity,
            path_in_source: path.to_owned(),
            message: message.to_owned(),
            suggestion: suggestion.map(str::to_owned),
        }
    }

    #[test]
    fn the_report_groups_by_severity_and_says_what_to_do_next() {
        let items = vec![
            item(ReportSeverity::Info, "", "id renamed", None),
            item(
                ReportSeverity::Unsupported,
                "make_stream[3]",
                "no equivalent",
                Some("use a transcoder"),
            ),
            item(ReportSeverity::Warning, "line 9", "behaviour differs", None),
        ];
        let text = render_report(
            Style::plain(),
            Platform::Astra,
            &items,
            Some(12),
            Some(Path::new("gammity.json")),
        );
        assert_eq!(
            text,
            "gammity import astra\n\n  [warn] converted 12 streams, 1 unsupported, 1 warning, 1 note\n\n  Not converted\n    [fail] make_stream[3]: no equivalent\n      -> use a transcoder\n\n  Needs a look\n    [warn] line 9: behaviour differs\n\n  Notes\n    [info] id renamed\n\n  Next  gammity check gammity.json\n\n  Docs: https://gammity.com/docs/import\n"
        );
    }

    #[test]
    fn a_clean_import_is_ok_and_a_failed_merge_has_no_next_step() {
        let ok = render_report(Style::plain(), Platform::Astra, &[], Some(1), None);
        assert!(
            ok.contains("[ok] converted 1 stream, 0 unsupported, 0 warnings, 0 notes"),
            "{ok}"
        );
        let failed = render_report(Style::plain(), Platform::Astra, &[], None, None);
        assert!(failed.contains("[fail] 0 unsupported"), "{failed}");
        assert!(!failed.contains("Next"), "{failed}");
    }
}
