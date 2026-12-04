//! Implementations of the configuration-related subcommands.

use gammity_config::{ConfigError, Issue};

pub mod capture;
pub mod check;
pub mod cluster;
pub mod convert_nodes;
pub mod ctl;
pub mod doctor;
pub mod hash_password;
pub mod import;
pub mod init;
pub mod models;
pub mod ops;
pub mod schema;
pub mod service;
pub mod textdiff;
pub mod tls;
pub mod token;
pub mod ts;
pub mod update;
pub mod update_helper;
pub mod user;

/// Print findings to stderr, errors first-class and warnings marked as such.
pub fn print_issues(issues: &[Issue]) {
    for issue in issues {
        let label = if issue.is_error() { "error" } else { "warning" };
        eprintln!("{label}: {issue}");
    }
}

/// Print everything a [`ConfigError`] reports.
pub fn print_config_error(err: &ConfigError) {
    print_issues(&err.issues());
}
