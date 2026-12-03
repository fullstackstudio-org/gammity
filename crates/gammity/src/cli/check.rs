//! `gammity check <file>`: validate a configuration file.

use std::{path::Path, process::ExitCode};

use gammity::docs;
use gammity::term::{self, Level, Style};
use gammity_config::Issue;

/// Validate the file. Exit code 0 when it is usable (warnings allowed), 1 otherwise. With
/// `verbose` the inputs are listed as the loader understood them.
///
/// The verdict and the findings go to stdout when the file is usable and to stderr when it is
/// not, so `gammity check file 2>&1 >/dev/null` shows what is wrong.
pub fn run(path: &Path, verbose: bool) -> ExitCode {
    match gammity_config::load_file(path) {
        Ok(loaded) => {
            // Lock-out protection: the TLS files of the listeners must be usable.
            let tls = gammity_api::listener_check::check(None, &loaded.config);
            let mut issues = loaded.warnings.clone();
            issues.extend(tls);
            let streams = loaded.config.streams.len();
            if gammity_config::has_errors(&issues) {
                eprint!(
                    "{}",
                    render(Style::detect_stderr(), path, &issues, streams, false)
                );
                return ExitCode::FAILURE;
            }
            let style = Style::detect();
            print!("{}", render(style, path, &issues, streams, true));
            if verbose {
                print_inputs(style, &loaded.config);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprint!(
                "{}",
                render(Style::detect_stderr(), path, &err.issues(), 0, false)
            );
            ExitCode::FAILURE
        }
    }
}

/// The docs page of the section a finding is about.
fn page_of(issue: &Issue) -> &'static str {
    docs::page_of_setting(&issue.path).unwrap_or(docs::CONFIG)
}

/// The report: a title, the verdict and the findings grouped by severity and section, each
/// section with a link to its docs page.
fn render(style: Style, path: &Path, issues: &[Issue], streams: usize, usable: bool) -> String {
    let errors: Vec<&Issue> = issues.iter().filter(|i| i.is_error()).collect();
    let warnings: Vec<&Issue> = issues.iter().filter(|i| !i.is_error()).collect();
    let mut out = term::title(style, "gammity check");
    out.push_str(&format!("  {}\n\n", style.dim(&path.display().to_string())));
    let mut parts = Vec::new();
    if usable {
        parts.push("valid".to_owned());
        parts.push(term::count(streams, "stream"));
    } else {
        parts.push("invalid".to_owned());
        parts.push(term::count(errors.len(), "error"));
    }
    parts.push(if warnings.is_empty() {
        "no warnings".to_owned()
    } else {
        term::count(warnings.len(), "warning")
    });
    let level = if usable { Level::Ok } else { Level::Fail };
    out.push_str(&term::summary(style, level, &parts));
    for (title, list, level) in [
        ("Errors", &errors, Level::Fail),
        ("Warnings", &warnings, Level::Warn),
    ] {
        if list.is_empty() {
            continue;
        }
        out.push_str(&format!("\n{}", term::heading(style, title)));
        out.push_str(&group(style, list, level));
    }
    if !usable {
        out.push_str(&format!("\n  {}\n", docs::line(style, docs::CHECK)));
    }
    out
}

/// The findings of one severity, in file order, with a docs line after each run of findings
/// that share a page.
fn group(style: Style, list: &[&Issue], level: Level) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < list.len() {
        let page = page_of(list[i]);
        let mut end = i;
        while end < list.len() && page_of(list[end]) == page {
            out.push_str(&format!("    {} {}\n", style.mark(level), list[end]));
            end += 1;
        }
        out.push_str(&format!("      {}\n", docs::line(style, page)));
        i = end;
    }
    out
}

/// Prints each input of each stream as compact JSON, after URL options were applied.
fn print_inputs(style: Style, config: &gammity_config::Config) {
    println!("\n{}", term::heading(style, "Inputs"));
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
    use super::*;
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

    #[test]
    fn a_valid_file_with_warnings_lists_them_by_section_with_docs() {
        let issues = vec![
            Issue::warning("streams[3].inputs[0]", "url option `x` is ignored"),
            Issue::warning("streams[4].inputs[0]", "no signal slate"),
            Issue::warning("settings.subtitles.ocr", "models missing"),
        ];
        let text = render(Style::plain(), Path::new("/etc/g.json"), &issues, 24, true);
        assert_eq!(
            text,
            "gammity check\n\n  /etc/g.json\n\n  [ok] valid, 24 streams, 3 warnings\n\n  Warnings\n    [warn] streams[3].inputs[0]: url option `x` is ignored\n    [warn] streams[4].inputs[0]: no signal slate\n      Docs: https://gammity.com/docs/inputs\n    [warn] settings.subtitles.ocr: models missing\n      Docs: https://gammity.com/docs/subtitles\n"
        );
    }

    #[test]
    fn a_clean_file_has_no_warning_block() {
        let text = render(Style::plain(), Path::new("g.json"), &[], 1, true);
        assert!(text.contains("[ok] valid, 1 stream, no warnings"), "{text}");
        assert!(!text.contains("Warnings"));
    }

    #[test]
    fn an_invalid_file_lists_errors_first_and_links_the_check_docs() {
        let issues = vec![
            Issue::error(
                "http.listeners[0].tls.key",
                "does not belong to the certificate",
            ),
            Issue::warning("logging.level", "unknown"),
            Issue::error("", "not valid JSON at line 3"),
        ];
        let text = render(Style::plain(), Path::new("g.json"), &issues, 0, false);
        assert!(
            text.contains("[fail] invalid, 2 errors, 1 warning"),
            "{text}"
        );
        let errors = text.find("Errors").unwrap_or(usize::MAX);
        let warnings = text.find("Warnings").unwrap_or(0);
        assert!(errors < warnings, "{text}");
        assert!(
            text.contains("http.listeners[0].tls.key: does not belong"),
            "{text}"
        );
        assert!(
            text.contains("Docs: https://gammity.com/docs/tls"),
            "{text}"
        );
        assert!(text.contains("not valid JSON at line 3"), "{text}");
        assert!(
            text.trim_end()
                .ends_with("https://gammity.com/docs/cli#gammity-check"),
            "{text}"
        );
        assert!(!text.contains('\x1b'));
    }
}
