//! `gammity update --from-request <file>`: the root helper behind updates started from the API
//! and the dashboard (AD-73).
//!
//! `gammity-update.path` starts `gammity-update.service` (root, oneshot) when the API service
//! writes a request file. This helper:
//!
//! 1. checks that it runs as root and holds the update lock (one update at a time);
//! 2. reads the request with the ownership and mode checks of `gammity_update::request`, removes
//!    it, and validates it (the version string is the only input that decides anything);
//! 3. looks the release up on the official GitHub repository (or what the root-owned unit
//!    environment says), refuses pre-releases and downgrades unless the request allows them and
//!    refuses the running version;
//! 4. downloads and verifies it with the release key embedded in *this* (the installed) binary
//!    and installs it atomically, keeping `<binary>.old` (the same code as `gammity update`);
//! 5. restarts the `gammity` unit and waits for `GET /api/v1/health`; when the new version does
//!    not become healthy it restores `<binary>.old` and restarts again.
//!
//! Every step is written to `status.json` next to the request, which `GET /system/update`
//! shows. Nothing from the request reaches a shell or a command line.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use gammity_update::request::{self, Target, UpdateRequest};
use gammity_update::status::{self, AfterRestart, UpdateState, UpdateStatusFile};
use gammity_update::{
    Comparison, GitHub, RELEASE_PUBLIC_KEY, Stage, UpdateError, compare, health, install,
    parse_version, systemd,
};

/// The lock that keeps a second helper from running at the same time.
const LOCK_PATH: &str = "/run/gammity-update.lock";

/// Options of `gammity update --from-request`.
#[derive(Debug, Clone)]
pub struct Options {
    /// The request file.
    pub request: PathBuf,
    /// The service user that may own the request file.
    pub user: String,
    /// The config file of the service (to find the API listener for the health check).
    pub config: Option<PathBuf>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Runs the helper.
pub fn run(options: &Options) -> ExitCode {
    match run_inner(options) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Whether this process runs as root (the owner of `/proc/self` is the effective uid).
fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

/// The status writer: every change goes to `status.json` and to standard output (the journal).
struct Reporter {
    dir: PathBuf,
    status: UpdateStatusFile,
}

impl Reporter {
    fn save(&self) {
        if let Err(e) = status::write_status(&self.dir, &self.status) {
            eprintln!("warning: cannot write the update status: {e}");
        }
    }

    fn log(&mut self, line: &str) {
        println!("{line}");
        self.status.push_log(line);
        self.status.updated_at_ms = now_ms();
        self.save();
    }

    fn advance(&mut self, next: UpdateState, line: &str) {
        println!("{line}");
        if let Err(e) = self.status.advance(next, line, now_ms()) {
            eprintln!("warning: {e}");
        }
        self.save();
    }

    fn fail(&mut self, error: &str) -> ExitCode {
        let line = format!("failed: {error}");
        self.status.error = Some(request::printable(error, 500));
        self.advance(UpdateState::Failed, &line);
        ExitCode::FAILURE
    }
}

fn run_inner(options: &Options) -> Result<ExitCode> {
    gammity_update::release_arch()?;
    if !is_root() {
        bail!(
            "`gammity update --from-request` must run as root (it is started by gammity-update.service)"
        );
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(LOCK_PATH)
        .with_context(|| format!("cannot open {LOCK_PATH}"))?;
    if lock.try_lock().is_err() {
        bail!("another update is running");
    }
    let service_uid = request::user_uid(&options.user)?;
    let dir = options
        .request
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("the request path has no directory")?
        .to_owned();

    let read = request::read_request_file(&options.request, service_uid);
    if !matches!(read, Err(UpdateError::NotFound(_))) {
        // Consumed whatever happens, so a bad request cannot trigger the helper again.
        let _ = fs::remove_file(&options.request);
    }
    let now = now_ms();
    let previous = status::read_status(&dir).ok().flatten();
    let req = match read {
        Ok(r) => r,
        Err(UpdateError::NotFound(_)) => {
            println!("No update request; nothing to do.");
            return Ok(ExitCode::SUCCESS);
        }
        Err(e) => {
            let mut reporter = Reporter {
                dir,
                status: fresh_status(previous, None, now),
            };
            return Ok(reporter.fail(&format!("refused the update request: {e}")));
        }
    };
    let mut reporter = Reporter {
        dir,
        status: fresh_status(previous, Some(&req), now),
    };
    reporter.status.started_at_ms = Some(now);
    let target = match req.validate(now) {
        Ok(t) => t,
        Err(e) => return Ok(reporter.fail(&format!("refused the update request: {e}"))),
    };
    reporter.log(&format!(
        "update request {} from {} for {} picked up",
        req.id,
        req.actor,
        target.as_str()
    ));

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    Ok(runtime.block_on(update(&mut reporter, &req, &target, options)))
}

/// The status a new run starts from: the `requested` status the API wrote for this request,
/// else a new one.
fn fresh_status(
    previous: Option<UpdateStatusFile>,
    req: Option<&UpdateRequest>,
    now: u64,
) -> UpdateStatusFile {
    if let (Some(mut prev), Some(req)) = (previous, req)
        && prev.state == UpdateState::Requested
        && prev.id.as_deref() == Some(req.id.as_str())
    {
        prev.error = None;
        return prev;
    }
    let mut s = UpdateStatusFile::new(UpdateState::Requested, now);
    s.from = Some(env!("CARGO_PKG_VERSION").to_owned());
    if let Some(req) = req {
        s.id = Some(req.id.clone());
        s.actor = Some(req.actor.clone());
        s.to = Some(req.version.clone());
        s.requested_at_ms = Some(req.requested_at_ms);
    }
    s
}

fn github() -> Result<GitHub, UpdateError> {
    let repo = std::env::var(gammity_update::ENV_REPO)
        .unwrap_or_else(|_| gammity_update::DEFAULT_REPO.to_owned());
    let api = std::env::var(gammity_update::ENV_API_URL)
        .unwrap_or_else(|_| gammity_update::DEFAULT_API_URL.to_owned());
    GitHub::new(&api, &repo, std::env::var(gammity_update::ENV_TOKEN).ok())
}

fn health_base(config: Option<&Path>) -> String {
    config
        .and_then(|c| super::cluster::url_of_config(c).ok())
        .unwrap_or_else(|| format!("http://{}", gammity::http::DEFAULT_BIND))
}

async fn update(
    reporter: &mut Reporter,
    req: &UpdateRequest,
    target: &Target,
    options: &Options,
) -> ExitCode {
    let github = match github() {
        Ok(g) => g,
        Err(e) => return reporter.fail(&e.to_string()),
    };
    let release = match target {
        Target::Latest => github.latest(req.allow_prerelease).await,
        Target::Tag(tag) => github.by_tag(tag).await,
    };
    let release = match release {
        Ok(r) => r,
        Err(e) => return reporter.fail(&e.to_string()),
    };
    if release.prerelease && !req.allow_prerelease {
        return reporter.fail(&format!(
            "{} is a pre-release; set settings.update.pre to allow pre-releases",
            release.tag_name
        ));
    }
    let (running, wanted) = match (
        parse_version(env!("CARGO_PKG_VERSION")),
        parse_version(&release.tag_name),
    ) {
        (Ok(r), Ok(w)) => (r, w),
        (Err(e), _) | (_, Err(e)) => return reporter.fail(&e.to_string()),
    };
    reporter.status.to = Some(release.tag_name.clone());
    match compare(&running, &wanted) {
        Comparison::Same => {
            return reporter.fail(&format!("gammity {running} is already installed"));
        }
        Comparison::Older if !req.allow_downgrade => {
            return reporter.fail(&format!(
                "{} is older than the running {running}; a downgrade must be asked for explicitly (allow_downgrade)",
                release.tag_name
            ));
        }
        Comparison::Older | Comparison::Newer => {}
    }
    let arch = match gammity_update::release_arch() {
        Ok(a) => a,
        Err(e) => return reporter.fail(&e.to_string()),
    };
    let exe = match install::current_exe() {
        Ok(e) => e,
        Err(e) => return reporter.fail(&e.to_string()),
    };
    if gammity_update::TRUSTS_TEST_KEY {
        reporter.log("WARNING: this is a test build that trusts the TEST ONLY release key");
    }

    reporter.advance(
        UpdateState::Downloading,
        &format!("downloading {} for {arch}", release.tag_name),
    );
    let mut stages = Vec::new();
    let verified = gammity_update::download_verified_with(
        &github,
        &release,
        arch,
        RELEASE_PUBLIC_KEY,
        |stage| stages.push(stage),
    )
    .await;
    if stages.contains(&Stage::Verifying) {
        reporter.advance(
            UpdateState::Verifying,
            "checking the signature of SHA256SUMS and the checksum of the tarball",
        );
    }
    let verified = match verified {
        Ok(v) => v,
        Err(e) => return reporter.fail(&e.to_string()),
    };
    if reporter.status.state == UpdateState::Downloading {
        reporter.advance(UpdateState::Verifying, "verified");
    }

    reporter.advance(
        UpdateState::Installing,
        &format!(
            "verified; installing {} at {}",
            release.tag_name,
            exe.display()
        ),
    );
    let installed = match install::install(&exe, &verified.bytes, &verified.version) {
        Ok(i) => i,
        Err(e) => return reporter.fail(&e.to_string()),
    };
    reporter.log(&format!(
        "installed {}; the previous binary is kept at {}",
        installed.reported,
        installed.backup.display()
    ));

    let url = match health::health_url(&health_base(options.config.as_deref())) {
        Ok(u) => u,
        Err(e) => return reporter.fail(&e),
    };
    reporter.advance(
        UpdateState::Restarting,
        &format!(
            "restarting {} and waiting for {url} (up to {} s)",
            systemd::UNIT,
            health::HEALTH_TIMEOUT.as_secs()
        ),
    );
    let healthy = restart_and_wait(&url).await;
    if let Err(e) = &healthy {
        reporter.log(&format!("the new version is not healthy: {e}"));
    }
    match status::after_restart(healthy.is_ok(), installed.backup.is_file()) {
        AfterRestart::Done => {
            reporter.status.error = None;
            reporter.advance(
                UpdateState::Done,
                &format!("gammity {} runs and is healthy", release.tag_name),
            );
            ExitCode::SUCCESS
        }
        AfterRestart::Fail => {
            let error = healthy.err().unwrap_or_default();
            reporter.fail(&format!(
                "the new version is not healthy and there is no previous binary to restore: {error}"
            ))
        }
        AfterRestart::RollBack => {
            let error = healthy.err().unwrap_or_default();
            reporter.log("rolling back to the previous binary");
            let restored = install::rollback(&exe);
            if let Ok(line) = &restored {
                reporter.log(&format!("restored {line}"));
                match restart_and_wait(&url).await {
                    Ok(()) => reporter.log("the previous version runs and is healthy"),
                    Err(e) => {
                        reporter.log(&format!("the previous version is not healthy either: {e}"))
                    }
                }
            }
            let state = status::after_rollback(restored.is_ok());
            reporter.status.error = Some(match restored {
                Ok(_) => format!(
                    "{} did not become healthy and was rolled back: {error}",
                    release.tag_name
                ),
                Err(e) => format!(
                    "{} did not become healthy and the rollback failed: {e}",
                    release.tag_name
                ),
            });
            let line = format!("update to {} ended: {state:?}", release.tag_name);
            reporter.advance(state, &line);
            ExitCode::FAILURE
        }
    }
}

/// Restarts the unit (clearing a start limit first) and waits until it is healthy and stays so
/// with the same main process.
async fn restart_and_wait(url: &health::Url) -> Result<(), String> {
    systemd::reset_failed(systemd::UNIT);
    systemd::restart(systemd::UNIT).map_err(|e| e.to_string())?;
    let pid = systemd::main_pid(systemd::UNIT);
    health::wait_healthy(url, health::HEALTH_TIMEOUT, health::HEALTH_SETTLE, || {
        systemd::is_active(systemd::UNIT)
            && pid.is_some()
            && systemd::main_pid(systemd::UNIT) == pid
    })
    .await
}
