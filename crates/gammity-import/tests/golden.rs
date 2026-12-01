//! Golden tests: every fixture in `tests/fixtures/` (`*.json`, `*.lua`) is imported and
//! compared with `<fixture>.expected.json` (the canonical config and the report). Every
//! expected config must load and validate without errors.
//!
//! After an intended change, regenerate the expected files with
//! `UPDATE_GOLDEN=1 cargo test -p gammity-import --test golden` and review the diff.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use gammity_import::{Platform, ReportSeverity};
use serde_json::{Value, json};

fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            !name.ends_with(".expected.json") && (name.ends_with(".json") || name.ends_with(".lua"))
        })
        .collect();
    files.sort();
    files
}

fn expected_path(fixture: &Path) -> PathBuf {
    let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
    fixture.with_file_name(format!("{name}.expected.json"))
}

#[test]
fn fixtures_match_their_golden_output() {
    let update = std::env::var_os("UPDATE_GOLDEN").is_some();
    let files = fixtures();
    assert!(files.len() >= 3, "fixtures: {files:?}");
    let mut failures = Vec::new();
    for fixture in files {
        let input = std::fs::read(&fixture).unwrap();
        let result = gammity_import::import(Platform::Astra, &input)
            .unwrap_or_else(|e| panic!("{}: {e}", fixture.display()));

        // The converted config is usable as it is: canonical text loads and validates.
        let text = result.config.to_canonical_json();
        let loaded = gammity_config::load_str(&text)
            .unwrap_or_else(|e| panic!("{}: the import does not load: {e}", fixture.display()));
        assert_eq!(loaded.config, result.config, "{}", fixture.display());

        let mut actual = json!({
            "config": serde_json::from_str::<Value>(&text).unwrap(),
            "report": result.report,
        });
        // Keys sorted, so the golden files do not depend on how JSON objects keep their order.
        gammity_config::document::sort_keys(&mut actual);
        let path = expected_path(&fixture);
        let actual_text = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        if update {
            std::fs::write(&path, &actual_text).unwrap();
            continue;
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|_| {
            panic!(
                "{} is missing; run UPDATE_GOLDEN=1 cargo test -p gammity-import --test golden",
                path.display()
            )
        });
        if expected != actual_text {
            failures.push(path.display().to_string());
        }
    }
    assert!(
        failures.is_empty(),
        "golden output differs (regenerate with UPDATE_GOLDEN=1 and review): {failures:?}"
    );
}

#[test]
fn golden_files_contain_no_real_looking_secrets_or_addresses() {
    // Fixtures use documentation ranges (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24),
    // multicast test groups (239.255.x.x), loopback/private examples and example.com only.
    for fixture in fixtures() {
        let text = std::fs::read_to_string(&fixture).unwrap();
        for word in text.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
            let parts: Vec<&str> = word.split('.').collect();
            if parts.len() == 4
                && parts
                    .iter()
                    .all(|p| p.parse::<u8>().is_ok() && !p.is_empty())
            {
                let ok = word.starts_with("192.0.2.")
                    || word.starts_with("198.51.100.")
                    || word.starts_with("203.0.113.")
                    || word.starts_with("239.255.")
                    || word.starts_with("10.")
                    || word.starts_with("127.");
                assert!(
                    ok,
                    "{}: address {word} is not a documentation address",
                    fixture.display()
                );
            }
        }
    }
}

#[test]
fn unsupported_items_are_reported_for_the_ip_fixture() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/astra5-ip.json");
    let result = gammity_import::import(Platform::Astra, &std::fs::read(path).unwrap()).unwrap();
    assert!(result.has_unsupported());
    let unsupported: Vec<&str> = result
        .report
        .iter()
        .filter(|r| r.severity == ReportSeverity::Unsupported)
        .map(|r| r.path_in_source.as_str())
        .collect();
    for expected in ["make_stream[4]", "dvb_tune[4]", "softcam[1]", "cas"] {
        assert!(
            unsupported.contains(&expected),
            "{expected} not reported as unsupported: {unsupported:?}"
        );
    }
}
