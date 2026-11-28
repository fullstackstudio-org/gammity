//! `gammity update --check` against a local fake GitHub: output and exit codes (0 up to date,
//! 10 update available, 1 error). Installing is covered by the `gammity-update` tests, which
//! never touch this binary.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

use axum::{Json, Router, extract::Path, http::StatusCode, response::IntoResponse, routing::get};

async fn latest(Path((owner, name)): Path<(String, String)>) -> impl IntoResponse {
    let tag = match (owner.as_str(), name.as_str()) {
        ("o", "newer") => "v99.0.0",
        ("o", "same") => concat!("v", env!("CARGO_PKG_VERSION")),
        ("o", "older") => "v0.0.1",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(serde_json::json!({
        "tag_name": tag,
        "html_url": format!("https://github.com/o/{name}/releases/tag/{tag}"),
        "assets": [],
    }))
    .into_response()
}

fn serve() -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(format!("http://{}", listener.local_addr().unwrap()))
                .unwrap();
            let app = Router::new().route("/repos/{owner}/{name}/releases/latest", get(latest));
            axum::serve(listener, app).await.unwrap();
        });
    });
    rx.recv().unwrap()
}

fn check(base: &str, repo: &str) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_gammity"))
        .args(["update", "--check", "--api-url", base, "--repo", repo])
        .env_remove("GITHUB_TOKEN")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn check_exit_codes() {
    let base = serve();

    let (code, out, _) = check(&base, "o/newer");
    assert_eq!(code, Some(10), "{out}");
    assert!(out.contains("Update available: gammity v99.0.0"), "{out}");
    assert!(out.contains("sudo gammity update"), "{out}");

    let (code, out, _) = check(&base, "o/same");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("is up to date"), "{out}");

    let (code, out, _) = check(&base, "o/older");
    assert_eq!(code, Some(0), "{out}");

    let (code, _, err) = check(&base, "o/missing");
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("no release found"), "{err}");

    // Plain HTTP is only accepted for loopback test servers.
    let (code, _, err) = check("http://192.0.2.1:9", "o/newer");
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("https://"), "{err}");
}
