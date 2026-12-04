//! `gammity config convert-nodes`: the diff, `--write` with its `.bak`, and the refusals.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SECRET: &str = "cccccccccccccccccccccccccccccccccccccccc";

fn gammity(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(args)
        .env("NO_COLOR", "1")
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
    let dir = std::env::temp_dir().join(format!(
        "gammity-convert-nodes-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A config in the older spelling: a cluster, upstreams with a mirror rule, a peer and
/// dashboard servers, with literal secrets.
fn older() -> Value {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000", "roles": ["api", "link", "cluster"] }] },
        "cluster": {
            "id": "n1", "secret": SECRET,
            "nodes": [
                { "id": "n1", "url": "https://192.0.2.1:8443", "roles": ["controller", "deliver"],
                  "api_url": "https://192.0.2.1:8000" },
                { "id": "n2", "url": "https://192.0.2.2:8443", "roles": ["deliver"],
                  "api_url": "https://192.0.2.2:8000" }
            ]
        },
        "link": {
            "id": "n1",
            "upstreams": [
                { "id": "hq", "url": "https://hq.example.net:8443", "peer": "n1", "key": KEY_A },
                { "id": "dr", "url": "https://dr.example.net:8443", "peer": "n1", "key": KEY_B }
            ],
            "peers": [{ "id": "edge", "key": KEY_B, "streams": "all" }],
            "mirrors": [
                { "id": "from-hq", "from": ["hq", "dr"], "nodes": ["n1"], "include": { "tags": ["tv"] } }
            ]
        },
        "ui": { "servers": [
            { "name": "n2 dashboard", "url": "https://192.0.2.2:8000", "token": "literal-dashboard-token" },
            { "name": "Elsewhere", "url": "https://198.51.100.7:8000" }
        ] }
    })
}

fn write(dir: &Path, doc: &Value) -> PathBuf {
    let path = dir.join("gammity.json");
    std::fs::write(&path, serde_json::to_string_pretty(doc).unwrap()).unwrap();
    path
}

#[test]
fn without_write_it_prints_the_diff_and_touches_nothing() {
    let dir = temp("preview");
    let path = write(&dir, &older());
    let before = std::fs::read(&path).unwrap();

    let o = gammity(&["config", "convert-nodes", "-c", path.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let text = out(&o);
    assert!(text.starts_with("gammity config convert-nodes"), "{text}");
    assert!(text.contains("[ok] 6 entries become nodes"), "{text}");
    assert!(text.contains("2 upstreams"), "{text}");
    assert!(text.contains("1 take"), "{text}");
    assert!(text.contains("+  \"nodes\": ["), "{text}");
    assert!(
        text.contains("+      \"relation\": \"upstream\","),
        "{text}"
    );
    assert!(text.contains("Nothing was written"), "{text}");
    assert!(text.contains("--write"), "{text}");
    assert!(
        text.contains("Docs: https://gammity.com/docs/cli#gammity-config-convert-nodes"),
        "{text}"
    );
    for secret in [KEY_A, KEY_B, SECRET, "literal-dashboard-token"] {
        assert!(!text.contains(secret), "the diff shows a secret: {text}");
    }
    assert!(!text.contains('\x1b'));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file was touched"
    );
    assert!(!dir.join("gammity.json.bak").exists());
}

#[test]
fn write_converts_the_file_and_keeps_the_old_one() {
    let dir = temp("write");
    let path = write(&dir, &older());
    let before = std::fs::read(&path).unwrap();

    let o = gammity(&[
        "config",
        "convert-nodes",
        "-c",
        path.to_str().unwrap(),
        "--write",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    let text = out(&o);
    assert!(text.contains("[ok] written to"), "{text}");
    assert!(text.contains("gammity.json.bak"), "{text}");
    assert!(!text.contains("Nothing was written"), "{text}");

    // The old file is kept, byte for byte.
    assert_eq!(std::fs::read(dir.join("gammity.json.bak")).unwrap(), before);
    // The new one is the nodes spelling, secrets as they were, and it is usable.
    let converted: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(converted["nodes"].as_array().unwrap().len(), 6);
    assert_eq!(converted["nodes"][0]["relation"], "upstream");
    assert_eq!(converted["nodes"][0]["key"], KEY_A);
    assert_eq!(converted["nodes"][0]["take"]["failover"], json!(["dr"]));
    assert!(converted.pointer("/link/upstreams").is_none());
    assert!(converted.pointer("/ui").is_none());
    assert!(converted.pointer("/cluster/nodes").is_none());
    // n2's dashboard entry became its manage.
    let n2 = converted["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "n2")
        .unwrap();
    assert_eq!(n2["manage"]["token"], "literal-dashboard-token");
    let check = gammity(&["check", path.to_str().unwrap()]);
    assert!(check.status.success(), "{}{}", out(&check), err(&check));

    // Converting again: nothing to do, the file stays as it is.
    let converted_bytes = std::fs::read(&path).unwrap();
    let again = gammity(&[
        "config",
        "convert-nodes",
        "-c",
        path.to_str().unwrap(),
        "--write",
    ]);
    assert!(again.status.success(), "{}", err(&again));
    assert!(
        out(&again).contains("nothing to convert"),
        "{}",
        out(&again)
    );
    assert_eq!(std::fs::read(&path).unwrap(), converted_bytes);
    assert_eq!(
        std::fs::read(dir.join("gammity.json.bak")).unwrap(),
        before,
        "the backup is still the original"
    );
}

#[test]
fn what_stays_is_listed_with_its_reason() {
    let dir = temp("stays");
    let mut doc = older();
    // Two rules that name the same upstream: neither is the only one of it.
    doc["link"]["mirrors"] = json!([
        { "id": "one", "from": ["hq"], "nodes": ["n1"] },
        { "id": "two", "from": ["hq", "dr"], "nodes": ["n1"] }
    ]);
    let path = write(&dir, &doc);
    let o = gammity(&["config", "convert-nodes", "-c", path.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
    let text = out(&o);
    assert!(text.contains("Stays as it is"), "{text}");
    assert!(
        text.contains("link.mirrors[0]: stays a mirror rule"),
        "{text}"
    );
    assert!(text.contains("another rule names `hq` too"), "{text}");
}

#[test]
fn a_config_without_the_older_spelling_has_nothing_to_convert() {
    let dir = temp("nothing");
    let path = write(&dir, &json!({ "version": 1 }));
    let before = std::fs::read(&path).unwrap();
    let o = gammity(&[
        "config",
        "convert-nodes",
        "-c",
        path.to_str().unwrap(),
        "--write",
    ]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("[ok] nothing to convert"), "{}", out(&o));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!dir.join("gammity.json.bak").exists());
}

#[test]
fn a_config_that_does_not_load_or_is_read_only_is_refused() {
    let dir = temp("refused");
    let mut doc = older();
    doc["link"]["peers"][0]["key"] = json!("short");
    let path = write(&dir, &doc);
    let before = std::fs::read(&path).unwrap();
    let o = gammity(&[
        "config",
        "convert-nodes",
        "-c",
        path.to_str().unwrap(),
        "--write",
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("the config does not load"), "{}", err(&o));
    assert_eq!(std::fs::read(&path).unwrap(), before);

    let mut doc = older();
    doc["settings"] = json!({ "config_writable": false });
    let path = write(&dir, &doc);
    let before = std::fs::read(&path).unwrap();
    let o = gammity(&[
        "config",
        "convert-nodes",
        "-c",
        path.to_str().unwrap(),
        "--write",
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("read-only"), "{}", err(&o));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    // Reading it is fine.
    let o = gammity(&["config", "convert-nodes", "-c", path.to_str().unwrap()]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn the_command_is_in_the_help() {
    let o = gammity(&["config"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("convert-nodes"), "{}", err(&o));
    let o = gammity(&["config", "convert-nodes", "--help"]);
    let text = out(&o);
    assert!(text.contains("--write"), "{text}");
    assert!(text.contains("Examples:"), "{text}");
    assert!(
        text.contains("Docs: https://gammity.com/docs/cli#gammity-config-convert-nodes"),
        "{text}"
    );
    let top = out(&gammity(&["--help"]));
    assert!(top.contains("\n  config "), "{top}");
}
