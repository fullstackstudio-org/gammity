//! `gammity import <platform> <file|->`: convert another restreamer's configuration.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use gammity_import::{MergeMode, Platform, ReportItem, format_report_text};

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
                print_report(&report, options.report_format);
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
    print_report(&report, options.report_format);
    Ok(unsupported)
}

fn print_report(report: &[ReportItem], format: ReportFormat) {
    match format {
        ReportFormat::Text => eprint!("{}", format_report_text(report)),
        ReportFormat::Json => {
            eprintln!(
                "{}",
                serde_json::to_string_pretty(report).unwrap_or_default()
            );
        }
    }
}
