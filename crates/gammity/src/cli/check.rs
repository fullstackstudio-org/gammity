//! `gammity check <file>`: validate a configuration file.

use std::{path::Path, process::ExitCode};

use super::{print_config_error, print_issues};

/// Validate the file. Exit code 0 when it is usable (warnings allowed), 1 otherwise.
pub fn run(path: &Path) -> ExitCode {
    match gammity_config::load_file(path) {
        Ok(loaded) => {
            print_issues(&loaded.warnings);
            let streams = loaded.config.streams.len();
            let warnings = loaded.warnings.len();
            println!(
                "{}: configuratie is geldig ({streams} streams, {warnings} waarschuwingen)",
                path.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_config_error(&err);
            let errors = err.issues().iter().filter(|i| i.is_error()).count();
            eprintln!(
                "{}: configuratie is ongeldig ({errors} fouten)",
                path.display()
            );
            ExitCode::FAILURE
        }
    }
}
