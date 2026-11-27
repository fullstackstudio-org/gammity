//! Implementations of the configuration-related subcommands.

use gammity_config::{ConfigError, Issue};

pub mod check;
pub mod hash_password;
pub mod init;
pub mod schema;

/// Print findings to stderr, errors first-class and warnings marked as such.
pub fn print_issues(issues: &[Issue]) {
    for issue in issues {
        let label = if issue.is_error() {
            "fout"
        } else {
            "waarschuwing"
        };
        eprintln!("{label}: {issue}");
    }
}

/// Print everything a [`ConfigError`] reports.
pub fn print_config_error(err: &ConfigError) {
    print_issues(&err.issues());
}
