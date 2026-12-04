//! Tests of the script transport with small shell scripts in a temporary directory.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gammity_config::model::HookEndpoint;
use serde_json::{Value, json};

use super::exec::{SCRIPTS_OFF, Scripts, checked_path, startup_warning};
use super::*;

/// A scripts directory that is removed again.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("gammity-hook-scripts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(path)
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn scripts(&self) -> Arc<Scripts> {
        Arc::new(Scripts {
            dir: self.0.clone(),
            uid: None,
            gid: None,
        })
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn endpoint(file: &str, extra: Value) -> HookEndpoint {
    let mut exec = json!({ "file": file });
    if let (Some(o), Value::Object(e)) = (exec.as_object_mut(), extra) {
        o.extend(e);
    }
    serde_json::from_value(json!({
        "type": "input_resolve", "id": "script", "exec": exec, "timeout_ms": 2000
    }))
    .unwrap()
}

fn caller(dir: &Dir, def: &HookEndpoint) -> HookCaller {
    HookCaller::build(def, AlertSlot::default(), Some(&dir.scripts()))
}

/// One call; retried when the kernel reports the freshly written script as busy (another
/// test thread forked while the file was open for writing).
async fn run(c: &HookCaller) -> Result<HookAnswer, HookFailure> {
    for _ in 0..20 {
        let got = c
            .call(&json!({ "stream": "news" }), CallOpts::resolve().as_test())
            .await;
        match &got {
            Err(HookFailure::Transport(m)) if m.contains("Text file busy") => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            _ => return got,
        }
    }
    panic!("the script stayed busy");
}

fn answer_json(got: Result<HookAnswer, HookFailure>) -> Value {
    match got {
        Ok(HookAnswer::Answer(bytes)) => serde_json::from_slice(&bytes).unwrap(),
        other => panic!("expected an answer, got {other:?}"),
    }
}

#[tokio::test]
async fn exit_status_and_output_map_like_http() {
    let dir = Dir::new("map");
    dir.script(
        "answer.sh",
        r#"cat >/dev/null; echo '{"url":"https://edge.example.net/x"}'"#,
    );
    dir.script("empty.sh", "cat >/dev/null");
    dir.script("refuse.sh", r#"echo '{"reason":"not licensed"}'; exit 10"#);
    dir.script("fail.sh", "echo boom >&2; exit 1");
    dir.script("bad.sh", "echo 'not json'");
    dir.script("signal.sh", "kill -9 $$");
    dir.script("echo.sh", "cat");
    let got = |file: &str| {
        let c = caller(&dir, &endpoint(file, json!({})));
        async move { run(&c).await }
    };
    assert_eq!(
        answer_json(got("answer.sh").await)["url"],
        "https://edge.example.net/x"
    );
    assert_eq!(got("empty.sh").await, Ok(HookAnswer::NoOpinion));
    assert_eq!(
        got("refuse.sh").await,
        Ok(HookAnswer::Refused {
            status: 403,
            reason: Some("not licensed".into())
        })
    );
    assert_eq!(
        got("fail.sh").await,
        Err(HookFailure::Transport(
            "the script exited with status 1: boom".into()
        ))
    );
    assert!(matches!(got("bad.sh").await, Err(HookFailure::BadBody(_))));
    let Err(HookFailure::Transport(m)) = got("signal.sh").await else {
        panic!("expected a failure");
    };
    assert!(m.contains("signal 9"), "{m}");
    // The request arrives on stdin.
    let request = answer_json(got("echo.sh").await);
    assert_eq!(request["hook"], "input.resolve");
    assert_eq!(request["stream"], "news");
    assert_eq!(request["test"], true);
}

#[tokio::test]
async fn the_environment_is_cleared_and_args_arrive_verbatim() {
    let dir = Dir::new("env");
    dir.script(
        "env.sh",
        r#"printf '{"home":"%s","user":"%s","path":"%s","id":"%s","hook":"%s","delivery":"%s","key":"%s","n":%d,"a":"%s","b":"%s","c":"%s","pwd":"%s"}' "${HOME-unset}" "${USER-unset}" "$PATH" "$GAMMITY_HOOK_ID" "$GAMMITY_HOOK" "$GAMMITY_HOOK_DELIVERY" "$GUIDE_KEY" $# "$1" "$2" "$3" "$(pwd -P)""#,
    );
    let def = endpoint(
        "env.sh",
        json!({ "args": ["a b", "$(id)", "x;y|z"], "env": { "GUIDE_KEY": "k-123" } }),
    );
    let got = answer_json(run(&caller(&dir, &def)).await);
    // gammity's own environment (HOME is set for every test process) never reaches it.
    assert!(std::env::var_os("HOME").is_some());
    assert_eq!(got["home"], "unset");
    assert_eq!(got["user"], "unset");
    assert_eq!(got["path"], "/usr/bin:/bin");
    assert_eq!(got["id"], "script");
    assert_eq!(got["hook"], "input.resolve");
    assert_eq!(got["delivery"].as_str().unwrap().len(), 32);
    assert_eq!(got["key"], "k-123");
    assert_eq!(got["n"], 3);
    assert_eq!(got["a"], "a b");
    assert_eq!(got["b"], "$(id)");
    assert_eq!(got["c"], "x;y|z");
    assert_eq!(
        Path::new(got["pwd"].as_str().unwrap()),
        std::fs::canonicalize(&dir.0).unwrap()
    );
}

fn alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

#[tokio::test]
async fn a_slow_script_is_killed_with_its_children() {
    let dir = Dir::new("slow");
    let pid_file = dir.0.join("child.pid");
    dir.script("slow.sh", r#"sleep 30 & echo $! > "$1"; wait"#);
    let mut def = endpoint(
        "slow.sh",
        json!({ "args": [pid_file.display().to_string()] }),
    );
    // 1 s: at 300 ms a busy machine sometimes killed the shell before it had started its
    // child and written the pid file.
    if let HookEndpoint::InputResolve(e) = &mut def {
        e.timeout_ms = 1000;
    }
    let started = Instant::now();
    assert_eq!(run(&caller(&dir, &def)).await, Err(HookFailure::Timeout));
    assert!(started.elapsed() < Duration::from_secs(4));
    let child: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // The background child of the script died with its process group (a zombie is reaped
    // by init a moment later).
    let deadline = Instant::now() + Duration::from_secs(3);
    while alive(child) {
        assert!(Instant::now() < deadline, "the child {child} still runs");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn too_much_output_fails_without_blocking() {
    let dir = Dir::new("big");
    dir.script("out.sh", "head -c 10485760 /dev/zero");
    dir.script("err.sh", "head -c 10485760 /dev/zero >&2");
    for file in ["out.sh", "err.sh"] {
        let started = Instant::now();
        assert_eq!(
            run(&caller(&dir, &endpoint(file, json!({})))).await,
            Err(HookFailure::TooLarge),
            "{file}"
        );
        assert!(started.elapsed() < Duration::from_millis(1500), "{file}");
    }
}

#[tokio::test]
async fn unsafe_files_are_refused_before_they_run() {
    let dir = Dir::new("checks");
    let marker = dir.0.join("ran");
    let body = format!("touch '{}'", marker.display());
    let writable = dir.script("writable.sh", &body);
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o775)).unwrap();
    let Err(HookFailure::Broken(why)) =
        run(&caller(&dir, &endpoint("writable.sh", json!({})))).await
    else {
        panic!("a group-writable script must be refused");
    };
    assert!(why.contains("writable by group or others"), "{why}");
    // A link that leaves the directory.
    let outside = Dir::new("outside");
    let target = outside.script("evil.sh", &body);
    std::os::unix::fs::symlink(&target, dir.0.join("link.sh")).unwrap();
    let Err(HookFailure::Broken(why)) = run(&caller(&dir, &endpoint("link.sh", json!({})))).await
    else {
        panic!("a link out of the directory must be refused");
    };
    assert!(why.contains("leads out"), "{why}");
    // A path instead of a file name.
    assert!(checked_path(&dir.0, "../outside/evil.sh").is_err());
    assert!(checked_path(&dir.0, "sub/evil.sh").is_err());
    let c = caller(&dir, &endpoint("../evil.sh", json!({})));
    assert!(c.broken().is_some());
    // A file that is not executable.
    let plain = dir.script("plain.sh", &body);
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
    let Err(HookFailure::Broken(why)) = run(&caller(&dir, &endpoint("plain.sh", json!({})))).await
    else {
        panic!("a script that is not executable must be refused");
    };
    assert!(why.contains("not executable"), "{why}");
    // A directory that others can write to.
    std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o777)).unwrap();
    dir.script("fine.sh", &body);
    let Err(HookFailure::Broken(why)) = run(&caller(&dir, &endpoint("fine.sh", json!({})))).await
    else {
        panic!("a writable directory must be refused");
    };
    assert!(why.contains("directory"), "{why}");
    assert!(!marker.exists(), "nothing may have run");
}

#[tokio::test]
async fn with_the_switch_off_nothing_runs() {
    let dir = Dir::new("off");
    let marker = dir.0.join("ran");
    dir.script("hook.sh", &format!("touch '{}'", marker.display()));
    let c = HookCaller::build(&endpoint("hook.sh", json!({})), AlertSlot::default(), None);
    assert_eq!(c.broken().as_deref(), Some(SCRIPTS_OFF));
    assert_eq!(
        c.call(&json!({}), CallOpts::resolve()).await,
        Err(HookFailure::Broken(SCRIPTS_OFF.into()))
    );
    assert_eq!(
        c.call(&json!({}), CallOpts::resolve().as_test()).await,
        Err(HookFailure::Broken(SCRIPTS_OFF.into()))
    );
    assert!(!marker.exists());
    // The set follows the boot switch.
    let set = HookSet::new(&gammity_config::model::HookScripts::default());
    assert!(set.scripts().is_none());
}

#[test]
fn the_start_up_warning_names_directory_user_and_root() {
    let scripts = Scripts {
        dir: "/etc/gammity/hooks.d".into(),
        uid: Some(990),
        gid: Some(990),
    };
    let text = startup_warning(&scripts, 2);
    assert!(text.contains("insecure"), "{text}");
    assert!(text.contains("/etc/gammity/hooks.d"), "{text}");
    assert!(text.contains("2 script endpoint"), "{text}");
    let expected_uid = if exec::current_uid() == 0 {
        990
    } else {
        exec::current_uid()
    };
    assert!(text.contains(&format!("uid {expected_uid}")), "{text}");
    let root = Scripts {
        uid: None,
        ..scripts
    };
    let text = startup_warning(&root, 0);
    assert_eq!(
        text.contains("Scripts run as root"),
        exec::current_uid() == 0,
        "{text}"
    );
}

#[tokio::test]
async fn a_notify_script_acknowledges_with_exit_status_0() {
    let dir = Dir::new("notify");
    dir.script("ack.sh", "cat >/dev/null; echo 'not json'");
    dir.script("drop.sh", "cat >/dev/null; exit 10");
    dir.script("fail.sh", "cat >/dev/null; exit 3");
    let notify = |file: &str| -> HookEndpoint {
        serde_json::from_value(json!({
            "type": "session_events", "id": "billing", "exec": { "file": file }, "timeout_ms": 2000
        }))
        .unwrap()
    };
    let call = |file: &'static str| {
        let c = caller(&dir, &notify(file));
        async move {
            for _ in 0..20 {
                let got = c
                    .call(&json!({ "events": [] }), CallOpts::notify().as_test())
                    .await;
                match &got {
                    Err(HookFailure::Transport(m)) if m.contains("Text file busy") => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    _ => return got,
                }
            }
            panic!("the script stayed busy");
        }
    };
    assert_eq!(call("ack.sh").await, Ok(HookAnswer::NoOpinion));
    assert!(matches!(
        call("drop.sh").await,
        Ok(HookAnswer::Refused { status: 403, .. })
    ));
    assert!(matches!(
        call("fail.sh").await,
        Err(HookFailure::Transport(_))
    ));
}
