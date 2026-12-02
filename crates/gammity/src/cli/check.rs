//! `gammity check <file>`: validate a configuration file.

use std::{path::Path, process::ExitCode};

use super::{print_config_error, print_issues};

/// Validate the file. Exit code 0 when it is usable (warnings allowed), 1 otherwise. With
/// `verbose` the inputs are listed as the loader understood them.
pub fn run(path: &Path, verbose: bool) -> ExitCode {
    match gammity_config::load_file(path) {
        Ok(loaded) => {
            // Lock-out protection: the TLS files of the listeners must be usable.
            let tls = gammity_api::listener_check::check(None, &loaded.config);
            if gammity_config::has_errors(&tls) {
                print_issues(&loaded.warnings);
                print_issues(&tls);
                let errors = tls.iter().filter(|i| i.is_error()).count();
                eprintln!(
                    "{}: configuration is invalid ({errors} errors)",
                    path.display()
                );
                return ExitCode::FAILURE;
            }
            print_issues(&loaded.warnings);
            print_issues(&tls);
            if verbose {
                print_inputs(&loaded.config);
            }
            let streams = loaded.config.streams.len();
            let warnings = loaded.warnings.len() + tls.len();
            println!(
                "{}: configuration is valid ({streams} streams, {warnings} warnings)",
                path.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_config_error(&err);
            let errors = err.issues().iter().filter(|i| i.is_error()).count();
            eprintln!(
                "{}: configuration is invalid ({errors} errors)",
                path.display()
            );
            ExitCode::FAILURE
        }
    }
}

/// Prints each input of each stream as compact JSON, after URL options were applied.
fn print_inputs(config: &gammity_config::Config) {
    for stream in &config.streams {
        for input in &stream.inputs {
            let mut value = serde_json::to_value(input).unwrap_or_default();
            redact(&mut value);
            println!("{}.{}: {value}", stream.id, input.id());
        }
    }
}

/// Hides secrets in an input the way the API does (see [`gammity_config::redact`]):
/// passphrase, header values, user info and query values of the URL. `${env:NAME}`
/// references stay visible, they are not secret themselves.
fn redact(value: &mut serde_json::Value) {
    gammity_config::redact::redact(value);
}

#[cfg(test)]
mod tests {
    use super::redact;
    use serde_json::json;

    #[test]
    fn secrets_are_hidden_but_env_references_stay() {
        let mut v = json!({
            "type": "srt", "passphrase": "0123456789abc",
            "headers": { "Authorization": "Bearer x", "X-Key": "${env:KEY}" },
            "url": "http://user:pw@host/path?token=t"
        });
        redact(&mut v);
        assert_eq!(v["passphrase"], "***");
        assert_eq!(v["headers"]["Authorization"], "***");
        assert_eq!(v["headers"]["X-Key"], "${env:KEY}");
        assert_eq!(v["url"], "http://***@host/path?token=***");
        let mut plain = json!({ "url": "http://host/a@b" });
        redact(&mut plain);
        assert_eq!(plain["url"], "http://host/a@b");
    }
}
