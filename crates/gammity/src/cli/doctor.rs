//! `gammity doctor`: read-only diagnostics of the host.
//!
//! `doctor net` reports which host network settings hold delivery back, see [`net`]. It never
//! changes a setting and works without root: what it cannot read is reported as skipped.

use std::{path::Path, process::ExitCode};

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
        print!("{}", report.to_text());
    }
    ExitCode::from(report.exit_code(opts.strict))
}
