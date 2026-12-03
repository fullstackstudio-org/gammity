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
