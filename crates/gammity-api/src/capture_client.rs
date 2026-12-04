//! A small client of the capture API for `gammity capture` (the command line): one JSON call
//! and a file download, with the same error words as the dashboard gets.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

/// The HTTP method type of [`call`].
pub use reqwest::Method;

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    crate::auth::backend::install_crypto_provider();
    reqwest::Client::builder()
        .user_agent(gammity_core::USER_AGENT)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))
}

fn url_of(base_url: &str, path: &str) -> String {
    format!("{}/api/v1{path}", base_url.trim_end_matches('/'))
}

/// What a failed answer says.
fn failure(url: &str, status: reqwest::StatusCode, body: &[u8]) -> String {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "request failed".to_owned());
    format!("{url}: HTTP {}: {message}", status.as_u16())
}

/// Calls `method path` of the API at `base_url` with an optional JSON body and returns the
/// `data` of the answer.
///
/// # Errors
///
/// A message for people: the server cannot be reached, or it refused.
pub async fn call(
    base_url: &str,
    token: Option<&str>,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let http = client(Duration::from_secs(30))?;
    let url = url_of(base_url, path);
    let mut request = http.request(method, &url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("cannot reach {url}: {}", e.without_url()))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("cannot read the answer of {url}: {}", e.without_url()))?;
    let answer: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid answer from {url}: {e}"))?;
    if !status.is_success() || answer["ok"] != Value::Bool(true) {
        return Err(failure(&url, status, &bytes));
    }
    Ok(answer["data"].clone())
}

/// Downloads capture `id` to `dest` (which is created; removed again when the download
/// fails) and returns the size.
///
/// # Errors
///
/// A message for people.
pub async fn download(
    base_url: &str,
    token: Option<&str>,
    id: &str,
    dest: &Path,
) -> Result<u64, String> {
    let http = client(Duration::from_secs(3600))?;
    let url = url_of(base_url, &format!("/captures/{id}/download"));
    let mut request = http.get(&url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let mut response = request
        .send()
        .await
        .map_err(|e| format!("cannot reach {url}: {}", e.without_url()))?;
    let status = response.status();
    if !status.is_success() {
        let bytes = response.bytes().await.unwrap_or_default();
        return Err(failure(&url, status, &bytes));
    }
    let mut file =
        std::fs::File::create(dest).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    let mut size = 0u64;
    let result: Result<(), String> = async {
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("the download broke off: {}", e.without_url()))?
        {
            file.write_all(&chunk)
                .map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
            size += chunk.len() as u64;
        }
        file.flush().map_err(|e| e.to_string())
    }
    .await;
    if let Err(e) = result {
        drop(file);
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    Ok(size)
}
