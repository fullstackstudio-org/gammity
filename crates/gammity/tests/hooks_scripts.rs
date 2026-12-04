//! The script switch of the hooks (`settings.hook_scripts`) can only be changed in the config
//! file and only takes effect at start: the API, a restore and a reload never turn scripts on
//! in a running process (AD-H2 of the hooks plan).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt as _;

use axum::http::{Method, StatusCode};
use common::Server;
use gammity_api::hooks::exec::SCRIPTS_OFF;
use gammity_api::hooks::{CallOpts, HookFailure};
use serde_json::{Value, json};

fn config(dir: &str, enabled: bool) -> String {
    json!({
        "version": 1,
        "settings": { "hook_scripts": { "enabled": enabled, "dir": dir } },
        "hooks": { "endpoints": [
            { "type": "epg_fetch", "id": "guide", "exec": { "file": "guide.sh" } }
        ] }
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_script_switch_is_file_only_and_fixed_at_start() {
    let scripts = std::env::temp_dir().join(format!("gammity-hooks-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scripts);
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::set_permissions(&scripts, std::fs::Permissions::from_mode(0o755)).unwrap();
    let marker = scripts.join("ran");
    let script = scripts.join("guide.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir = scripts.display().to_string();

    let s = Server::start("hooks-switch", &config(&dir, false)).await;
    assert!(s.api.hooks().scripts().is_none());
    let start = s.revision();

    // PUT /config that turns scripts on: 422 with the path, the file stays as it was.
    let before = std::fs::read(&s.path).unwrap();
    let mut body: Value = serde_json::from_slice(&before).unwrap();
    body["settings"]["hook_scripts"]["enabled"] = json!(true);
    let r = s
        .call_json(Method::PUT, "/api/v1/config", Some(&start), &body)
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    let details = &r.json()["error"]["details"];
    assert_eq!(details[0]["path"], "settings.hook_scripts", "{}", r.text);
    assert!(
        details[0]["message"]
            .as_str()
            .unwrap()
            .contains("only be changed in the config file"),
        "{}",
        r.text
    );
    assert_eq!(std::fs::read(&s.path).unwrap(), before);
    // Moving the directory through the API is refused just the same.
    let mut body: Value = serde_json::from_slice(&before).unwrap();
    body["settings"]["hook_scripts"]["dir"] = json!("/tmp");
    let r = s
        .call_json(Method::PUT, "/api/v1/config", Some(&start), &body)
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(std::fs::read(&s.path).unwrap(), before);
    // An import goes the same way: the dashboard saves the combined config with PUT /config.
    let astra = json!({
        "make_stream": [ { "id": "imported", "name": "Imported",
                           "input": [ format!("file://{}", common::fixture("h264_aac_spts.ts")) ] } ]
    });
    let r = s
        .call_bytes(
            Method::POST,
            "/api/v1/import/astra?merge=skip",
            astra.to_string().into_bytes(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let mut merged = r.json()["data"]["merged"].clone();
    assert!(merged.is_object(), "{}", r.text);
    merged["settings"]["hook_scripts"]["enabled"] = json!(true);
    let r = s
        .call_json(Method::PUT, "/api/v1/config", Some(&start), &merged)
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(
        r.json()["error"]["details"][0]["path"],
        "settings.hook_scripts",
        "{}",
        r.text
    );
    assert_eq!(std::fs::read(&s.path).unwrap(), before);

    // The operator turns scripts on in the file and reloads: the config shows it, a restart
    // is required, and this process still runs no script.
    s.write_config(&config(&dir, true));
    let r = s
        .call(Method::POST, "/api/v1/config/reload", "127.0.0.1", &[])
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(s.store.config().settings.hook_scripts.enabled);
    assert!(
        s.store
            .restart_required()
            .iter()
            .any(|p| p.contains("hook_scripts")),
        "{:?}",
        s.store.restart_required()
    );
    assert!(s.api.hooks().scripts().is_none());
    let caller = s.api.hook("guide").expect("the hook exists");
    assert_eq!(caller.broken().as_deref(), Some(SCRIPTS_OFF));
    assert_eq!(
        caller.call(&json!({}), CallOpts::epg()).await,
        Err(HookFailure::Broken(SCRIPTS_OFF.into()))
    );
    assert_eq!(
        caller.call(&json!({}), CallOpts::epg().as_test()).await,
        Err(HookFailure::Broken(SCRIPTS_OFF.into()))
    );

    // Restoring the first version would turn scripts off again through the API: refused.
    let current = s.revision();
    let r = s
        .call(
            Method::POST,
            &format!("/api/v1/config/history/{start}/restore"),
            "127.0.0.1",
            &[("if-match", current.as_str())],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(
        r.json()["error"]["details"][0]["path"],
        "settings.hook_scripts",
        "{}",
        r.text
    );
    assert!(s.store.config().settings.hook_scripts.enabled);

    // A restart with the switch on in the file: now the script runs.
    let s = s.restart("hooks-switch").await;
    assert!(s.api.hooks().scripts().is_some());
    let caller = s.api.hook("guide").expect("the hook exists");
    assert_eq!(caller.broken(), None);
    assert!(!marker.exists());
    let mut ran = Err(HookFailure::Timeout);
    for _ in 0..20 {
        ran = caller.call(&json!({}), CallOpts::epg()).await;
        if !matches!(&ran, Err(HookFailure::Transport(m)) if m.contains("busy")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(ran.is_ok(), "{ran:?}");
    assert!(marker.exists());
    let _ = std::fs::remove_dir_all(&scripts);
}

/// The real binary says at start that scripts are on (insecure), and only then.
#[test]
fn the_start_up_warning_appears_exactly_when_scripts_are_on() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    for enabled in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "gammity-hooks-warning-{enabled}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let scripts = dir.join("hooks.d");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&scripts, std::fs::Permissions::from_mode(0o755)).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut config: Value =
            serde_json::from_str(&self::config(&scripts.display().to_string(), enabled)).unwrap();
        config["logging"] = json!({ "file": null });
        config["http"] = json!({ "listeners": [ { "bind": format!("127.0.0.1:{port}") } ] });
        common::test_auth::add_token(&mut config);
        common::test_auth::add_user(&mut config);
        let path = dir.join("gammity.json");
        std::fs::write(&path, config.to_string()).unwrap();
        let log_path = dir.join("gammity.log");
        let log = std::fs::File::create(&log_path).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_gammity"))
            .args(["run", "-c"])
            .arg(&path)
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("spawn gammity");
        // The warning is logged before the listeners start.
        let deadline = Instant::now() + Duration::from_secs(30);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!(
                    "gammity exited: {status}\n{}",
                    std::fs::read_to_string(&log_path).unwrap_or_default()
                );
            }
            assert!(Instant::now() < deadline, "gammity did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert_eq!(
            text.matches("hook scripts are turned on (insecure)")
                .count(),
            usize::from(enabled),
            "scripts {enabled}:\n{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
