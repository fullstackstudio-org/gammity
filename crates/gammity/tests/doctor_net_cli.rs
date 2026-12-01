//! `gammity doctor net` on the machine the tests run on: it must always produce a report and
//! never panic (macOS developer machines and minimal containers included). What the host looks
//! like is not asserted, only the shape of the report and the exit code contract.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

fn doctor(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["doctor", "net"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn json_report_has_a_finding_per_check_and_a_matching_exit_code() {
    let out = doctor(&["--json"]);
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let findings = report["findings"].as_array().unwrap();
    assert!(findings.len() >= 15, "{report}");
    for f in findings {
        for key in ["id", "title", "severity", "observed"] {
            assert!(f[key].is_string(), "{f}");
        }
    }
    let critical = report["summary"]["critical"].as_u64().unwrap();
    let code = out.status.code().unwrap();
    assert_eq!(code, if critical > 0 { 2 } else { 0 }, "{report}");
    if cfg!(not(target_os = "linux")) {
        assert_eq!(report["platform"], "not linux");
        assert!(findings.iter().all(|f| f["severity"] == "skipped"));
        assert_eq!(code, 0);
    } else {
        assert_eq!(report["platform"], "linux");
    }
}

#[test]
fn text_report_ends_with_a_summary_line() {
    let out = doctor(&[]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.trim_end().lines().last().unwrap().ends_with("skipped"),
        "{text}"
    );
}

#[test]
fn invalid_config_exits_with_one() {
    let dir = std::env::temp_dir().join(format!("gammity-doctor-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bad.json");
    std::fs::write(&path, "{ not json").unwrap();
    let out = doctor(&["--config", path.to_str().unwrap()]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(out.status.code(), Some(1));
}
