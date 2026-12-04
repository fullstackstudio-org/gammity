//! The output of the commands people run by hand: the grouped help, the value lists in errors,
//! `version`, `check` and `models status`. Piped output is plain ASCII without escape codes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn gammity(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(args)
        .env_remove("NO_COLOR")
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gammity-cli-style-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A starter config with `edit` applied to it.
fn config(dir: &Path, edit: impl FnOnce(&mut serde_json::Value)) -> PathBuf {
    let path = dir.join("gammity.json");
    let _ = std::fs::remove_file(&path);
    let init = gammity(&["init", path.to_str().unwrap()]);
    assert!(init.status.success(), "{}", err(&init));
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    edit(&mut value);
    std::fs::write(&path, value.to_string()).unwrap();
    path
}

#[test]
fn the_top_level_help_is_grouped_and_names_the_way_to_start() {
    let o = gammity(&["--help"]);
    assert!(o.status.success());
    let text = out(&o);
    assert!(text.starts_with("The open-source TV headend"), "{text}");
    for group in [
        "Run",
        "Configure",
        "Operate",
        "Diagnose",
        "Install and update",
    ] {
        assert!(text.contains(&format!("\n{group}\n")), "{group}: {text}");
    }
    for command in [
        "run", "init", "check", "import", "token", "user", "tls", "models", "status", "restart",
        "reload", "cluster", "doctor", "version", "service", "update",
    ] {
        assert!(
            text.contains(&format!("\n  {command} ")),
            "{command}: {text}"
        );
    }
    assert!(text.contains("Get started"), "{text}");
    assert!(text.contains("gammity init gammity.json"), "{text}");
    assert!(!text.contains('\x1b'), "{text}");
}

#[test]
fn a_command_without_its_subcommand_shows_its_help() {
    let o = gammity(&["doctor"]);
    assert_eq!(o.status.code(), Some(2));
    let text = err(&o);
    assert!(text.contains("net") && text.contains("tls"), "{text}");
    assert_eq!(text.matches("Docs:").count(), 1, "{text}");
}

#[test]
fn a_wrong_value_lists_the_values_with_an_example_and_the_docs() {
    let o = gammity(&["token", "create", "--name", "x", "--role", "boss"]);
    assert_eq!(o.status.code(), Some(2));
    let text = err(&o);
    assert!(
        text.contains("[possible values: admin, operator, observer, stream]"),
        "{text}"
    );
    assert!(
        text.contains("gammity token create --name ci --role operator"),
        "{text}"
    );
    assert!(
        text.contains("Docs: https://gammity.com/docs/api#authentication"),
        "{text}"
    );

    let o = gammity(&["import", "foo", "x"]);
    let text = err(&o);
    assert!(text.contains("astra"), "{text}");
    assert!(text.contains("gammity import astra"), "{text}");
}

#[test]
fn version_starts_with_the_name_and_version_and_names_the_build() {
    // Piped, it is exactly one line: the updater of 0.7.0 and older compares the whole output.
    let o = gammity(&["version"]);
    assert!(o.status.success());
    assert_eq!(
        out(&o).trim(),
        concat!("gammity ", env!("CARGO_PKG_VERSION"))
    );

    let o = gammity(&["version", "--verbose"]);
    assert!(o.status.success());
    let text = out(&o);
    assert_eq!(
        text.lines().next(),
        Some(concat!("gammity ", env!("CARGO_PKG_VERSION")))
    );
    for label in ["commit", "built", "target"] {
        assert!(text.contains(&format!("  {label} ")), "{text}");
    }
    assert!(!text.contains('\x1b'), "{text}");
}

#[test]
fn check_says_valid_with_the_counts_and_lists_findings_by_path() {
    let dir = temp("check");
    let path = config(&dir, |_| {});
    let o = gammity(&["check", path.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let text = out(&o);
    assert!(text.starts_with("gammity check\n"), "{text}");
    assert!(
        text.contains("[ok] valid, 0 streams, no warnings"),
        "{text}"
    );

    // A stream without inputs is a warning, listed by its path with the docs of its section.
    let path = config(&dir, |v| {
        v["streams"] = serde_json::json!([{ "id": "empty", "inputs": [] }]);
    });
    let o = gammity(&["check", path.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let text = out(&o);
    assert!(text.contains("valid, 1 stream, 1 warning"), "{text}");
    assert!(text.contains("streams[0].inputs:"), "{text}");
    assert!(
        text.contains("Docs: https://gammity.com/docs/inputs"),
        "{text}"
    );

    // An error goes to stderr, with the exit code 1.
    let path = config(&dir, |v| {
        v["streams"] = serde_json::json!([{ "id": "bad id", "inputs": [] }]);
    });
    let o = gammity(&["check", path.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).is_empty(), "{}", out(&o));
    let text = err(&o);
    assert!(text.contains("[fail] invalid, 1 error"), "{text}");
    assert!(text.contains("streams[0].id:"), "{text}");
    assert!(
        text.contains("https://gammity.com/docs/cli#gammity-check"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn models_status_says_which_directory_and_whether_the_models_are_needed() {
    let dir = temp("models");
    let path = config(&dir, |_| {});
    let o = gammity(&["models", "status", "-c", path.to_str().unwrap()]);
    // Missing models are a failure, whether or not a stream needs them.
    assert_eq!(o.status.code(), Some(1));
    let text = out(&o);
    assert!(
        text.contains(dir.join("data").join("models").to_str().unwrap()),
        "{text}"
    );
    assert!(text.contains("(given with -c)"), "{text}");
    assert!(text.contains("[fail] text detection"), "{text}");
    assert!(text.contains("[fail] text recognition"), "{text}");
    assert!(
        text.contains("No stream uses OCR subtitles; the models are not needed."),
        "{text}"
    );
    assert!(
        text.contains(&format!("gammity models fetch -c {}", path.display())),
        "{text}"
    );

    // A stream that reads DVB subtitles needs them; `ocr` is the same command.
    let path = config(&dir, |v| {
        v["settings"]["subtitles"] = serde_json::json!({ "ocr": true });
    });
    let o = gammity(&["ocr", "status", "-c", path.to_str().unwrap()]);
    let text = out(&o);
    assert!(
        text.contains("[warn] OCR subtitles are in use (settings.subtitles.ocr is on)"),
        "{text}"
    );

    // A directory without a config: nothing to say about the streams.
    let empty = dir.join("elsewhere");
    let o = gammity(&["models", "status", "--dir", empty.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    let text = out(&o);
    assert!(
        text.contains(&format!("gammity models fetch --dir {}", empty.display())),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn models_help_explains_what_the_models_are_for() {
    let o = gammity(&["models", "--help"]);
    let text = out(&o);
    assert!(
        text.contains("Download the text-recognition models gammity needs to turn DVB picture subtitles into text subtitles"),
        "{text}"
    );
    assert!(text.contains("Only needed if you use that."), "{text}");
    assert!(
        text.contains("Docs: https://gammity.com/docs/subtitles#ocr-of-dvb-subtitles"),
        "{text}"
    );
}

#[test]
fn the_models_command_without_a_config_asks_for_one() {
    // A machine without /etc/gammity/gammity.json and without the unit (the CI and dev case).
    if Path::new("/etc/gammity/gammity.json").exists() {
        return;
    }
    let o = gammity(&["models", "status"]);
    assert_eq!(o.status.code(), Some(1));
    let text = err(&o);
    assert!(text.contains("no gammity config found"), "{text}");
    assert!(
        text.contains("-c <PATH>") && text.contains("--dir <DIR>"),
        "{text}"
    );
}
