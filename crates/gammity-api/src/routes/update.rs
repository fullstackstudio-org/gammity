//! `GET` and `POST /system/update`: the update check and updates started from the API
//! (AD-73).
//!
//! The service never installs anything itself: `POST` checks the request (admin, the feature
//! on, the helper present, nothing under way, at most one request per 10 minutes, an official
//! release that is not a pre-release unless allowed, no downgrade unless asked for, not the
//! running version) and writes a request file that the root helper `gammity-update.service`
//! picks up. The helper reports its progress in a status file that `GET` shows.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gammity_update::request::{self, Target, UpdateRequest};
use gammity_update::status::{self, UpdateState, UpdateStatusFile};
use gammity_update::{Comparison, GitHub, compare, parse_version};
use serde_json::json;

use crate::ApiState;
use crate::auth::Principal;
use crate::dto::{ApiUpdateInfo, SystemUpdateAccepted, SystemUpdateRequest};
use crate::router::{fail, ok};

/// At most one accepted request per this interval.
pub const MIN_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Where the API writes requests and how it finds the helper. The server uses
/// [`UpdateApiConfig::default`]; tests point it elsewhere with
/// [`crate::StatsHub::set_update_api`].
#[derive(Debug)]
pub struct UpdateApiConfig {
    /// The update directory (`request.json`, `status.json`).
    pub dir: PathBuf,
    /// Files whose presence means the helper is installed (its systemd units).
    pub helper_units: Vec<PathBuf>,
    /// GitHub API address instead of `GAMMITY_UPDATE_API_URL` / the official API.
    pub api_url: Option<String>,
    /// Repository instead of `GAMMITY_UPDATE_REPO` / the official one.
    pub repo: Option<String>,
    /// The running version (tests pretend to be another one).
    pub running: String,
    last_request: Mutex<Option<Instant>>,
}

impl Default for UpdateApiConfig {
    /// `$STATE_DIRECTORY/update` (systemd sets it for `StateDirectory=gammity`), else
    /// `/var/lib/gammity/update`; the helper units under `/etc/systemd/system` and the
    /// distribution unit directories.
    fn default() -> Self {
        let dir = std::env::var_os("STATE_DIRECTORY")
            .and_then(|v| {
                // Several directories are separated by ':'; ours is the first.
                let first = v.to_string_lossy().split(':').next()?.to_owned();
                (!first.is_empty()).then(|| PathBuf::from(first).join("update"))
            })
            .unwrap_or_else(|| PathBuf::from(request::DEFAULT_UPDATE_DIR));
        Self::new(
            dir,
            [
                "/etc/systemd/system/gammity-update.path",
                "/usr/lib/systemd/system/gammity-update.path",
                "/lib/systemd/system/gammity-update.path",
            ]
            .iter()
            .map(PathBuf::from)
            .collect(),
        )
    }
}

impl UpdateApiConfig {
    /// A configuration with the update directory `dir` and the helper detected by
    /// `helper_units`.
    #[must_use]
    pub fn new(dir: PathBuf, helper_units: Vec<PathBuf>) -> Self {
        Self {
            dir,
            helper_units,
            api_url: None,
            repo: None,
            running: env!("CARGO_PKG_VERSION").to_owned(),
            last_request: Mutex::new(None),
        }
    }

    /// The same with another GitHub (tests).
    #[must_use]
    pub fn with_github(mut self, api_url: &str, repo: &str) -> Self {
        self.api_url = Some(api_url.to_owned());
        self.repo = Some(repo.to_owned());
        self
    }

    /// The same pretending to run `version` (tests).
    #[must_use]
    pub fn with_running(mut self, version: &str) -> Self {
        version.clone_into(&mut self.running);
        self
    }

    /// Whether the helper is installed: one of its units, or a status file it wrote.
    #[must_use]
    pub fn helper_detected(&self) -> bool {
        self.helper_units.iter().any(|p| p.exists()) || self.dir.join(status::STATUS_FILE).exists()
    }

    fn github(&self) -> gammity_update::Result<GitHub> {
        let repo = self
            .repo
            .clone()
            .or_else(|| std::env::var(gammity_update::ENV_REPO).ok())
            .unwrap_or_else(|| gammity_update::DEFAULT_REPO.to_owned());
        let api = self
            .api_url
            .clone()
            .or_else(|| std::env::var(gammity_update::ENV_API_URL).ok())
            .unwrap_or_else(|| gammity_update::DEFAULT_API_URL.to_owned());
        GitHub::new(&api, &repo, std::env::var(gammity_update::ENV_TOKEN).ok())
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The `api` part of `GET /system/update`.
pub(crate) fn info(api: &ApiState) -> ApiUpdateInfo {
    let config = api.hub().update_api();
    let (run, error) = match status::read_status(&config.dir) {
        Ok(run) => (run, None),
        Err(e) => (None, Some(e.to_string())),
    };
    ApiUpdateInfo {
        enabled: api.config().config().settings.update.api,
        helper: config.helper_detected(),
        run,
        error,
    }
}

/// `GET /system/update`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    let mut status = api.hub().update_status();
    status.api = info(&api);
    ok(&api, &status)
}

fn conflict(code: &str, message: &str) -> Response {
    fail(StatusCode::CONFLICT, code, message, &[])
}

fn request_id() -> String {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        // Ids only tell requests apart; the time is good enough then.
        bytes = now_ms().to_be_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `POST /system/update` (admin only, see `auth/roles.rs`; audited as `system.update`).
pub(crate) async fn post(
    State(api): State<ApiState>,
    principal: Option<Extension<Principal>>,
    body: Result<axum::Json<SystemUpdateRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(axum::Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "expected { \"version\": \"latest\" | \"vX.Y.Z\", \"allow_downgrade\"?: bool }",
            &[],
        );
    };
    let config = api.hub().update_api();
    let settings = api.config().config().settings.clone();
    if !settings.update.api {
        return conflict(
            "update_api_disabled",
            "updates from the API are off; set settings.update.api to true (or update on the host with `sudo gammity update`)",
        );
    }
    if !config.helper_detected() {
        return conflict(
            "update_helper_missing",
            "the update helper is not installed on this host (no systemd, a container, or `gammity service install --no-api-update`); update on the host with `sudo gammity update`, or install the helper with `sudo gammity service install`",
        );
    }
    let target = match request::parse_target(&body.version) {
        Ok(t) => t,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "invalid_version",
                &e.to_string(),
                &[],
            );
        }
    };
    let now = now_ms();
    let current = status::read_status(&config.dir).ok().flatten();
    if current.as_ref().is_some_and(|s| s.in_progress(now))
        || config.dir.join(request::REQUEST_FILE).exists()
    {
        return conflict(
            "update_in_progress",
            "an update is already under way; follow it in GET /api/v1/system/update",
        );
    }
    {
        let last = config
            .last_request
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = *last
            && at.elapsed() < MIN_INTERVAL
        {
            let wait = MIN_INTERVAL.saturating_sub(at.elapsed()).as_secs() / 60 + 1;
            return fail(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                &format!("only one update request per 10 minutes; try again in about {wait} min"),
                &[],
            );
        }
    }

    // Resolve the release now, so the request names exactly what the admin asked for.
    let github = match config.github() {
        Ok(g) => g,
        Err(e) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                "update_check_failed",
                &e.to_string(),
                &[],
            );
        }
    };
    let release = match &target {
        Target::Latest => github.latest(settings.update.pre).await,
        Target::Tag(tag) => github.by_tag(tag).await,
    };
    let release = match release {
        Ok(r) => r,
        Err(gammity_update::UpdateError::NotFound(m)) => {
            return fail(StatusCode::NOT_FOUND, "release_not_found", &m, &[]);
        }
        Err(e) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                "update_check_failed",
                &e.to_string(),
                &[],
            );
        }
    };
    if release.prerelease && !settings.update.pre {
        return conflict(
            "prerelease_refused",
            &format!(
                "{} is a pre-release; set settings.update.pre to allow pre-releases",
                release.tag_name
            ),
        );
    }
    let tag = release.tag_name;
    if request::parse_target(&tag).is_err() {
        return conflict(
            "release_refused",
            &format!(
                "the release tag '{}' is not vX.Y.Z",
                request::printable(&tag, 40)
            ),
        );
    }
    let (running, wanted) = match (parse_version(&config.running), parse_version(&tag)) {
        (Ok(r), Ok(w)) => (r, w),
        (Err(e), _) | (_, Err(e)) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                "update_check_failed",
                &e.to_string(),
                &[],
            );
        }
    };
    match compare(&running, &wanted) {
        Comparison::Same => {
            return conflict(
                "up_to_date",
                &format!("gammity {running} is already running"),
            );
        }
        Comparison::Older if !body.allow_downgrade => {
            return conflict(
                "downgrade_refused",
                &format!(
                    "{tag} is older than the running {running}; send \"allow_downgrade\": true to downgrade"
                ),
            );
        }
        Comparison::Older | Comparison::Newer => {}
    }

    let actor = principal
        .as_ref()
        .and_then(|p| p.user.clone())
        .unwrap_or_else(|| "localhost".to_owned());
    let actor = request::printable(&actor, 64);
    let req = UpdateRequest {
        format: request::REQUEST_FORMAT,
        id: request_id(),
        version: tag.clone(),
        allow_downgrade: body.allow_downgrade,
        allow_prerelease: settings.update.pre,
        actor: actor.clone(),
        requested_at_ms: now,
    };
    // The status first: the helper may pick the request up at once and continues from it.
    let mut run = UpdateStatusFile::new(UpdateState::Requested, now);
    run.id = Some(req.id.clone());
    run.actor = Some(actor.clone());
    run.from = Some(config.running.clone());
    run.to = Some(tag.clone());
    run.requested_at_ms = Some(now);
    run.push_log(&format!("{actor} asked for {tag}"));
    if let Err(e) = status::ensure_dir(&config.dir)
        .and_then(|()| status::write_status(&config.dir, &run))
        .and_then(|()| request::write_request_file(&config.dir, &req).map(|_| ()))
    {
        tracing::warn!(error = %e, "cannot write the update request");
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "update_request_failed",
            &format!("cannot write the update request: {e}"),
            &[],
        );
    }
    *config
        .last_request
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    if let Some(audit) = crate::audit::context::current() {
        audit.set_hint(crate::audit::Hint {
            action: None,
            target: Some(tag.clone()),
            detail: Some(json!({
                "from": config.running,
                "to": tag,
                "allow_downgrade": body.allow_downgrade,
                "id": req.id,
            })),
        });
    }
    tracing::info!(from = %config.running, to = %tag, actor = %actor, "update requested from the API");
    let accepted = SystemUpdateAccepted {
        id: req.id,
        from: config.running.clone(),
        to: tag,
        state: UpdateState::Requested,
    };
    let mut response = ok(&api, &accepted);
    *response.status_mut() = StatusCode::ACCEPTED;
    response.into_response()
}
