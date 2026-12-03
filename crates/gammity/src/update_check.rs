//! The background update check behind the dashboard's "update available" notice.
//!
//! With `settings.update_check` on (the default) the server asks the GitHub releases API for
//! the latest release a minute after start-up and then every 12 hours (an hour after a failed
//! attempt). It only reads the API: nothing is downloaded or installed, and no information about
//! this server is sent. Failures are logged once as a warning, then at debug level, and never
//! affect streaming.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gammity_api::StatsHub;
use gammity_api::dto::UpdateStatus;
use gammity_config::ConfigStore;
use gammity_update::{Comparison, GitHub, Release, compare, parse_version};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Delay before the first check, so start-up (and short test runs) never wait on GitHub.
const FIRST_DELAY: Duration = Duration::from_secs(60);
/// Interval between successful checks.
const INTERVAL: Duration = Duration::from_secs(12 * 3600);
/// Retry delay after a failed check.
const RETRY: Duration = Duration::from_secs(3600);
/// How often the setting is looked at (it applies live).
const POLL: Duration = Duration::from_secs(60);

/// Starts the checker; it ends with `cancel`.
pub fn spawn(tracker: &TaskTracker, hub: StatsHub, store: ConfigStore, cancel: CancellationToken) {
    tracker.spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(FIRST_DELAY) => {}
        }
        let mut next = Instant::now();
        let mut failing = false;
        let mut announced: Option<String> = None;
        loop {
            if store.config().settings.update_check && Instant::now() >= next {
                let pre = store.config().settings.update.pre;
                let status = match client() {
                    Ok(github) => check_once(&github, env!("CARGO_PKG_VERSION"), pre).await,
                    Err(e) => failed(env!("CARGO_PKG_VERSION"), &e.to_string()),
                };
                if let Some(error) = &status.error {
                    if failing {
                        tracing::debug!(error = %error, "update check failed");
                    } else {
                        tracing::warn!(
                            error = %error,
                            "update check failed; retrying in an hour (turn it off with settings.update_check: false)"
                        );
                    }
                    failing = true;
                    next = Instant::now() + RETRY;
                } else {
                    failing = false;
                    next = Instant::now() + INTERVAL;
                    if status.update_available && announced != status.latest {
                        announced.clone_from(&status.latest);
                        tracing::info!(
                            latest = status.latest.as_deref().unwrap_or_default(),
                            current = status.current,
                            "a newer gammity release is available; install it with `sudo gammity update`"
                        );
                    }
                }
                hub.set_update_status(merge(hub.update_status(), status));
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(POLL) => {}
            }
        }
    });
}

/// The GitHub client: the official repository unless `GAMMITY_UPDATE_REPO` /
/// `GAMMITY_UPDATE_API_URL` say otherwise.
fn client() -> gammity_update::Result<GitHub> {
    let repo = std::env::var(gammity_update::ENV_REPO)
        .unwrap_or_else(|_| gammity_update::DEFAULT_REPO.to_owned());
    let api = std::env::var(gammity_update::ENV_API_URL)
        .unwrap_or_else(|_| gammity_update::DEFAULT_API_URL.to_owned());
    GitHub::new(&api, &repo, std::env::var(gammity_update::ENV_TOKEN).ok())
}

/// After a failed check the last known release stays (the notice does not flicker away).
fn merge(previous: UpdateStatus, mut next: UpdateStatus) -> UpdateStatus {
    if next.error.is_some() && next.latest.is_none() {
        next.latest = previous.latest;
        next.url = previous.url;
        next.update_available = previous.update_available;
        next.checked_at_ms = previous.checked_at_ms;
    }
    next
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn failed(current: &str, error: &str) -> UpdateStatus {
    let mut status = UpdateStatus::initial(true);
    current.clone_into(&mut status.current);
    status.error = Some(error.to_owned());
    status
}

/// One check: the latest release (stable only unless `pre`, `settings.update.pre`) compared
/// with `current`.
pub async fn check_once(github: &GitHub, current: &str, pre: bool) -> UpdateStatus {
    let release = match github.latest(pre).await {
        Ok(r) => r,
        Err(e) => return failed(current, &e.to_string()),
    };
    evaluate(current, &release)
}

/// The status for `release` seen from `current`.
#[must_use]
pub fn evaluate(current: &str, release: &Release) -> UpdateStatus {
    let mut status = UpdateStatus::initial(true);
    current.clone_into(&mut status.current);
    let newer = match (parse_version(current), parse_version(&release.tag_name)) {
        (Ok(running), Ok(latest)) => compare(&running, &latest) == Comparison::Newer,
        (_, Err(e)) | (Err(e), _) => {
            status.error = Some(e.to_string());
            return status;
        }
    };
    status.latest = Some(release.tag_name.clone());
    status.url = Some(release.html_url.clone()).filter(|u| !u.is_empty());
    status.update_available = newer;
    status.checked_at_ms = Some(now_ms());
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.to_owned(),
            html_url: format!("https://github.com/o/n/releases/tag/{tag}"),
            prerelease: false,
            draft: false,
            assets: Vec::new(),
            body: None,
        }
    }

    #[test]
    fn newer_release_is_an_update() {
        let s = evaluate("0.1.0", &release("v0.2.0"));
        assert!(s.update_available);
        assert_eq!(s.latest.as_deref(), Some("v0.2.0"));
        assert!(s.checked_at_ms.is_some());
        let notice = s.notice().expect("notice");
        assert_eq!(notice.latest, "v0.2.0");
        assert!(notice.url.ends_with("/v0.2.0"));

        let same = evaluate("0.2.0", &release("v0.2.0"));
        assert!(!same.update_available);
        assert!(same.notice().is_none());
        let older = evaluate("0.3.0", &release("v0.2.0"));
        assert!(!older.update_available);

        let bad = evaluate("0.1.0", &release("nightly"));
        assert!(bad.error.is_some());
        assert!(!bad.update_available);
    }

    #[test]
    fn failure_keeps_the_last_known_release() {
        let ok = evaluate("0.1.0", &release("v0.2.0"));
        let merged = merge(ok, failed("0.1.0", "offline"));
        assert!(merged.update_available);
        assert_eq!(merged.error.as_deref(), Some("offline"));
        assert_eq!(merged.latest.as_deref(), Some("v0.2.0"));
    }

    #[tokio::test]
    async fn checks_a_fake_github() {
        use axum::{Json, Router, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let app = Router::new().route(
            "/repos/o/n/releases/latest",
            get(|| async {
                Json(serde_json::json!({
                    "tag_name": "v9.0.0",
                    "html_url": "https://github.com/o/n/releases/tag/v9.0.0",
                    "assets": [],
                }))
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let github = GitHub::new(&base, "o/n", None).expect("client");
        let status = check_once(&github, "0.1.0", false).await;
        assert!(status.update_available, "{status:?}");
        assert_eq!(status.latest.as_deref(), Some("v9.0.0"));

        // A repository without releases is a failed check, not an update.
        let missing = GitHub::new(&base, "o/other", None).expect("client");
        let status = check_once(&missing, "0.1.0", false).await;
        assert!(status.error.is_some());
        assert!(!status.update_available);
    }
}
