//! `gammity doctor`: read-only diagnostics of the host.
//!
//! `doctor net` reports which host network settings hold delivery back, see [`net`]. It never
//! changes a setting and works without root: what it cannot read is reported as skipped.

use std::{path::Path, process::ExitCode};

use gammity::docs;
use gammity::term::{self, Finding, Level, Style};
use gammity_api::doctor::net::{Report, Severity};
use gammity_config::model::NetSettings;

/// The checks live in `gammity-api`, which serves them to the Optimize page as well.
pub use gammity_api::doctor::net;

/// Options of `gammity doctor net`.
#[derive(Debug, Clone, Default)]
pub struct NetOptions<'a> {
    /// Print the report as JSON instead of text.
    pub json: bool,
    /// Configuration file whose `settings.net` decides how serious a missing `fq` qdisc is.
    pub config: Option<&'a Path>,
    /// Exit with 1 when the worst finding is a warning (critical findings always exit 2).
    pub strict: bool,
}

/// Run `gammity doctor net` against the real host and print the report.
pub fn run_net(opts: &NetOptions<'_>) -> ExitCode {
    let wanted = match opts.config {
        Some(path) => match gammity_config::load_file(path) {
            Ok(loaded) => loaded.config.settings.net,
            Err(err) => {
                super::print_config_error(&err);
                eprintln!("{}: configuration is invalid", path.display());
                return ExitCode::FAILURE;
            }
        },
        None => NetSettings::default(),
    };
    let host = net::Host::real(&wanted);
    let report = net::run(&host);
    if opts.json {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(err) => {
                eprintln!("error: could not encode the report: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        print!("{}", render_net(Style::detect(), &report));
    }
    ExitCode::from(report.exit_code(opts.strict))
}

const fn level_of(severity: Severity) -> Level {
    match severity {
        Severity::Ok => Level::Ok,
        Severity::Info => Level::Info,
        Severity::Warning => Level::Warn,
        Severity::Critical => Level::Fail,
        Severity::Skipped => Level::Skip,
    }
}

/// The text report as a checklist. The last line is the summary (`... N skipped`).
fn render_net(style: Style, report: &Report) -> String {
    let list: Vec<Finding> = report
        .findings
        .iter()
        .map(|f| {
            let mut finding =
                Finding::new(level_of(f.severity), format!("{}: {}", f.title, f.observed))
                    .docs(docs::DOCTOR_NET);
            if let Some(rec) = &f.recommended {
                finding = finding.note(format!("recommended: {rec}"));
            }
            if !f.reason.is_empty() {
                finding = finding.note(format!("why: {}", f.reason));
            }
            if let Some(fix) = &f.fix {
                for (i, l) in fix.lines().enumerate() {
                    finding = finding.note(format!("{} {l}", if i == 0 { "fix:" } else { "    " }));
                }
            }
            finding
        })
        .collect();
    let mut out = term::title(style, "gammity doctor net");
    out.push_str(&term::findings(style, &list));
    let s = &report.summary;
    let worst = if s.critical > 0 {
        Level::Fail
    } else if s.warning > 0 {
        Level::Warn
    } else {
        Level::Ok
    };
    out.push('\n');
    out.push_str(&term::line(
        style,
        worst,
        &format!(
            "{} critical, {} warnings, {} info, {} ok, {} skipped",
            s.critical, s.warning, s.info, s.ok, s.skipped
        ),
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(root: &std::path::Path) -> net::Host {
        net::Host {
            root: root.to_owned(),
            linux: false,
            qdiscs: Ok(Vec::new()),
            wanted: NetSettings::default(),
        }
    }

    #[test]
    fn the_report_is_a_checklist_that_ends_with_the_summary() {
        let report = net::run(&host(std::path::Path::new("/nonexistent")));
        let text = render_net(Style::plain(), &report);
        assert!(text.starts_with("gammity doctor net\n\n"), "{text}");
        assert!(text.contains("[skip] "), "{text}");
        assert!(
            text.trim_end()
                .lines()
                .last()
                .is_some_and(|l| l.ends_with("skipped")),
            "{text}"
        );
        assert!(!text.contains('\x1b'));
        // Skipped findings carry no docs link; the ones that need attention do.
        assert!(!text.contains("Docs:"), "{text}");
    }

    #[test]
    fn severities_map_to_marks() {
        assert_eq!(level_of(Severity::Critical), Level::Fail);
        assert_eq!(level_of(Severity::Warning), Level::Warn);
        assert_eq!(level_of(Severity::Info), Level::Info);
    }
}
