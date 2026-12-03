//! The GitHub releases API and asset downloads, over HTTPS with rustls.

use std::net::IpAddr;
use std::sync::Once;
use std::time::Duration;

use reqwest::{Client, StatusCode, Url, header};
use serde::Deserialize;

use crate::{Result, UpdateError, parse_version};

/// Timeout of an API request.
const API_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout of a whole download.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest API response read.
const MAX_API_BYTES: u64 = 4 * 1024 * 1024;
/// Releases looked at when pre-releases are included.
const LIST_PER_PAGE: u32 = 30;

/// A GitHub release (the fields gammity uses).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    /// Tag, `vX.Y.Z`.
    pub tag_name: String,
    /// Web page of the release.
    #[serde(default)]
    pub html_url: String,
    /// Marked as a pre-release.
    #[serde(default)]
    pub prerelease: bool,
    /// Draft (not published).
    #[serde(default)]
    pub draft: bool,
    /// Attached files.
    #[serde(default)]
    pub assets: Vec<Asset>,
    /// Release notes (Markdown), as GitHub returns them with the release.
    #[serde(default)]
    pub body: Option<String>,
}

/// A file attached to a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    /// File name.
    pub name: String,
    /// Download address.
    pub browser_download_url: String,
    /// Size in bytes.
    #[serde(default)]
    pub size: u64,
}

/// A client for the releases of one repository.
#[derive(Debug, Clone)]
pub struct GitHub {
    client: Client,
    api: Url,
    repo: String,
    token: Option<String>,
    /// Plain HTTP to loopback addresses is allowed (a fake GitHub in tests).
    loopback_http: bool,
}

pub(crate) fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Err means another component installed a provider first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Checks `owner/name`.
fn valid_repo(repo: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!(repo.split_once('/'), Some((owner, name)) if ok(owner) && ok(name))
}

impl GitHub {
    /// A client for `repo` (`owner/name`) at the API `api_url`. `https://` is required, except
    /// `http://` to a loopback address (for tests). `token` is only sent to the API.
    ///
    /// # Errors
    ///
    /// [`UpdateError::Invalid`] for a bad repository or URL; [`UpdateError::Http`] when the
    /// HTTP client cannot be built.
    pub fn new(api_url: &str, repo: &str, token: Option<String>) -> Result<Self> {
        if !valid_repo(repo) {
            return Err(UpdateError::Invalid(format!(
                "'{repo}' is not a GitHub repository (owner/name)"
            )));
        }
        let mut api = Url::parse(api_url)
            .map_err(|e| UpdateError::Invalid(format!("invalid API address '{api_url}': {e}")))?;
        let loopback_http = match api.scheme() {
            "https" => false,
            "http" if is_loopback(&api) => true,
            _ => {
                return Err(UpdateError::Invalid(format!(
                    "the API address must use https:// (plain http only for loopback): {api_url}"
                )));
            }
        };
        if !api.path().ends_with('/') {
            let path = format!("{}/", api.path());
            api.set_path(&path);
        }
        install_crypto_provider();
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .https_only(!loopback_http)
            .redirect(reqwest::redirect::Policy::limited(5))
            .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION"), ""))
            .build()
            .map_err(|e| UpdateError::Http(format!("cannot build the HTTP client: {e}")))?;
        Ok(Self {
            client,
            api,
            repo: repo.to_owned(),
            token: token.filter(|t| !t.trim().is_empty()),
            loopback_http,
        })
    }

    /// The repository.
    #[must_use]
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// The latest release. Without `pre` this is GitHub's "latest" release (never a draft or
    /// pre-release); with `pre` the highest version among the recent published releases,
    /// pre-releases included.
    ///
    /// # Errors
    ///
    /// [`UpdateError::NotFound`] when there is none, [`UpdateError::Http`] on network errors.
    pub async fn latest(&self, pre: bool) -> Result<Release> {
        if !pre {
            return self
                .get_json(&format!("repos/{}/releases/latest", self.repo))
                .await;
        }
        let releases: Vec<Release> = self
            .get_json(&format!(
                "repos/{}/releases?per_page={LIST_PER_PAGE}",
                self.repo
            ))
            .await?;
        releases
            .into_iter()
            .filter(|r| !r.draft)
            .filter_map(|r| parse_version(&r.tag_name).ok().map(|v| (v, r)))
            .max_by(|a, b| a.0.cmp_precedence(&b.0))
            .map(|(_, r)| r)
            .ok_or_else(|| UpdateError::NotFound(format!("{} has no published release", self.repo)))
    }

    /// The release with tag `tag` (`vX.Y.Z`).
    ///
    /// # Errors
    ///
    /// [`UpdateError::NotFound`] when it does not exist (or is a draft).
    pub async fn by_tag(&self, tag: &str) -> Result<Release> {
        parse_version(tag)?;
        if !tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        {
            return Err(UpdateError::Invalid(format!(
                "'{tag}' is not a release tag"
            )));
        }
        let release: Release = self
            .get_json(&format!("repos/{}/releases/tags/{tag}", self.repo))
            .await?;
        if release.draft {
            return Err(UpdateError::NotFound(format!("release {tag} is a draft")));
        }
        Ok(release)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = self
            .api
            .join(path)
            .map_err(|e| UpdateError::Invalid(format!("invalid API path {path}: {e}")))?;
        let mut request = self
            .client
            .get(url.clone())
            .timeout(API_TIMEOUT)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .await
            .map_err(|e| UpdateError::Http(format!("GitHub API: {}", describe(&e))))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(UpdateError::NotFound(format!(
                "no release found in {} ({})",
                self.repo,
                url.path()
            )));
        }
        if status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS {
            return Err(UpdateError::Http(format!(
                "GitHub API answered {status} (rate limit?); set GITHUB_TOKEN to raise the limit"
            )));
        }
        if !status.is_success() {
            return Err(UpdateError::Http(format!("GitHub API answered {status}")));
        }
        let body = read_limited(response, MAX_API_BYTES).await?;
        serde_json::from_slice(&body)
            .map_err(|e| UpdateError::Http(format!("unexpected GitHub API answer: {e}")))
    }

    /// Downloads `url` (at most `limit` bytes). Only `https://` addresses are fetched (plain
    /// http to loopback when the API itself is a loopback test server).
    ///
    /// # Errors
    ///
    /// [`UpdateError::Http`] on network errors or a larger body; [`UpdateError::NotFound`]
    /// for 404.
    pub async fn download(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
        let parsed = Url::parse(url)
            .map_err(|e| UpdateError::Invalid(format!("invalid download address {url}: {e}")))?;
        let allowed = match parsed.scheme() {
            "https" => true,
            "http" => self.loopback_http && is_loopback(&parsed),
            _ => false,
        };
        if !allowed {
            return Err(UpdateError::Invalid(format!(
                "refusing to download over a non-HTTPS address: {url}"
            )));
        }
        let response = self
            .client
            .get(parsed)
            .timeout(DOWNLOAD_TIMEOUT)
            .send()
            .await
            .map_err(|e| UpdateError::Http(format!("download of {url}: {}", describe(&e))))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(UpdateError::NotFound(format!("{url} does not exist")));
        }
        if !status.is_success() {
            return Err(UpdateError::Http(format!(
                "download of {url} answered {status}"
            )));
        }
        read_limited(response, limit).await
    }
}

async fn read_limited(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit) {
        return Err(UpdateError::Http(format!(
            "the answer is larger than {limit} bytes"
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| UpdateError::Http(format!("reading the answer: {}", describe(&e))))?
    {
        if (body.len() + chunk.len()) as u64 > limit {
            return Err(UpdateError::Http(format!(
                "the answer is larger than {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The error with its causes (reqwest's top-level message hides the interesting part).
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_and_url_validation() {
        assert!(valid_repo("fullstackstudio-org/gammity"));
        assert!(valid_repo("a_b/c.d"));
        for bad in [
            "", "gammity", "a/b/c", "/b", "a/", "../b", "a/..", "a b/c", "a/b?x",
        ] {
            assert!(!valid_repo(bad), "accepted {bad}");
        }
        assert!(GitHub::new("https://api.github.com", "o/n", None).is_ok());
        assert!(GitHub::new("http://127.0.0.1:9/", "o/n", None).is_ok());
        assert!(GitHub::new("http://[::1]:9/", "o/n", None).is_ok());
        assert!(GitHub::new("http://localhost:9/", "o/n", None).is_ok());
        assert!(GitHub::new("http://api.github.com", "o/n", None).is_err());
        assert!(GitHub::new("http://10.0.0.1/", "o/n", None).is_err());
        assert!(GitHub::new("ftp://127.0.0.1/", "o/n", None).is_err());
        assert!(GitHub::new("https://api.github.com", "nope", None).is_err());
    }

    #[tokio::test]
    async fn downloads_need_https() {
        let gh = GitHub::new("https://api.github.com", "o/n", None).expect("client");
        let err = gh
            .download("http://127.0.0.1:9/x", 10)
            .await
            .expect_err("refused");
        assert!(err.to_string().contains("non-HTTPS"));
        let test = GitHub::new("http://127.0.0.1:9/", "o/n", None).expect("client");
        let err = test
            .download("http://192.0.2.1/x", 10)
            .await
            .expect_err("refused");
        assert!(err.to_string().contains("non-HTTPS"));
    }
}
