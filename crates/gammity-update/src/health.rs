//! Waiting for the restarted service to answer `GET /api/v1/health` (the root helper of
//! AD-73 decides with it whether to keep the new version or roll back).

use std::time::{Duration, Instant};

use reqwest::Client;
pub use reqwest::Url;

/// How long the new version gets to become healthy.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the service must stay healthy (checked again after this delay) before the update
/// counts as done, so a binary that starts and crashes at once is caught.
pub const HEALTH_SETTLE: Duration = Duration::from_secs(5);

/// Whether a health answer means healthy: HTTP 200 with a JSON body `{"ok": true, ...}`.
#[must_use]
pub fn is_healthy_answer(status: u16, body: &[u8]) -> bool {
    status == 200
        && serde_json::from_slice::<serde_json::Value>(body)
            .is_ok_and(|v| v.get("ok") == Some(&serde_json::Value::Bool(true)))
}

/// The health URL for an API base URL (`http://127.0.0.1:8000`).
///
/// # Errors
///
/// A message when `base` is not an http(s) URL.
pub fn health_url(base: &str) -> Result<Url, String> {
    let mut url = Url::parse(base).map_err(|e| format!("invalid API address '{base}': {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("invalid API address '{base}': not http(s)"));
    }
    url.set_path("/api/v1/health");
    url.set_query(None);
    Ok(url)
}

async fn probe(client: &Client, url: &Url) -> Result<(), String> {
    let response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let body = response.bytes().await.map_err(|e| e.to_string())?;
    if is_healthy_answer(status, &body) {
        Ok(())
    } else {
        Err(format!("{url} answered HTTP {status}"))
    }
}

/// `GET url` (the local service; certificate not checked) with an optional bearer token.
/// Returns the HTTP status and the JSON body (`null` when the body is not JSON).
///
/// # Errors
///
/// A message for people when the service cannot be reached.
pub async fn get_json(url: &Url, token: Option<&str>) -> Result<(u16, serde_json::Value), String> {
    crate::github::install_crypto_provider();
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(5))
        .danger_accept_invalid_certs(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
    let mut request = client.get(url.clone());
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let status = response.status().as_u16();
    let body = response
        .bytes()
        .await
        .map_err(|e| e.without_url().to_string())?;
    Ok((
        status,
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    ))
}

/// Waits up to `timeout` for `url` to be healthy, then checks again after `settle` and asks
/// `still_running` (the service must not have been restarted meanwhile). Returns the last
/// problem when it never became (or did not stay) healthy.
///
/// # Errors
///
/// A message for people.
pub async fn wait_healthy(
    url: &Url,
    timeout: Duration,
    settle: Duration,
    mut still_running: impl FnMut() -> bool,
) -> Result<(), String> {
    crate::github::install_crypto_provider();
    // Only the local service is asked; its certificate is often self-signed.
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(5))
        .danger_accept_invalid_certs(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        let last = match probe(&client, url).await {
            Ok(()) => {
                tokio::time::sleep(settle).await;
                match probe(&client, url).await {
                    Ok(()) if still_running() => return Ok(()),
                    Ok(()) => "the service restarted while it was checked".to_owned(),
                    Err(e) => format!("healthy at first, then: {e}"),
                }
            }
            Err(e) => e,
        };
        if Instant::now() >= deadline {
            return Err(format!(
                "not healthy within {} s: {last}",
                timeout.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_answers() {
        assert!(is_healthy_answer(200, br#"{"ok":true}"#));
        assert!(is_healthy_answer(200, br#"{"ok":true,"x":1}"#));
        assert!(!is_healthy_answer(200, br#"{"ok":false}"#));
        assert!(!is_healthy_answer(200, b"ok"));
        assert!(!is_healthy_answer(503, br#"{"ok":true}"#));
        assert_eq!(
            health_url("http://127.0.0.1:8000").map(|u| u.to_string()),
            Ok("http://127.0.0.1:8000/api/v1/health".to_owned())
        );
        assert!(health_url("ftp://x").is_err());
    }

    #[tokio::test]
    async fn waits_for_a_healthy_server() {
        use axum::{Json, Router, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let app = Router::new().route(
            "/api/v1/health",
            get(|| async { Json(serde_json::json!({ "ok": true })) }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = health_url(&format!("http://{addr}")).expect("url");
        wait_healthy(
            &url,
            Duration::from_secs(5),
            Duration::from_millis(10),
            || true,
        )
        .await
        .expect("healthy");
        let err = wait_healthy(&url, Duration::ZERO, Duration::from_millis(10), || false)
            .await
            .expect_err("restarted");
        assert!(err.contains("restarted"), "{err}");

        // Nothing listens: not healthy within the timeout.
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let dead_url =
            health_url(&format!("http://{}", dead.local_addr().expect("addr"))).expect("url");
        drop(dead);
        let err = wait_healthy(
            &dead_url,
            Duration::from_millis(300),
            Duration::ZERO,
            || true,
        )
        .await
        .expect_err("dead");
        assert!(err.contains("not healthy"), "{err}");
    }
}
