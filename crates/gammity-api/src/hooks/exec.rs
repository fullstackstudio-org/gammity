//! The script transport (`exec`): a local executable from `settings.hook_scripts.dir` gets the
//! request on stdin and answers on stdout. Off by default and insecure (AD-H2 of the hooks
//! plan, docs/hooks.md); the switch is read once at start.
//!
//! | HTTP | Script |
//! |---|---|
//! | `200` with a JSON object | exit status `0` with a JSON object on stdout |
//! | `204` / empty body | exit status `0` with nothing on stdout |
//! | `4xx` refusal | exit status `10`, optional `{ "reason": "..." }` on stdout |
//! | failure | any other exit status, a signal, the timeout, output over the cap, stdout that is not JSON |
//!
//! A notify call ([`super::CallOpts::notify`]): exit status `0` acknowledges the batch whatever
//! is on stdout.
//!
//! Guard rails: a bare file name looked up in the boot directory; before every run the
//! directory and the file must be owned by root or by the user gammity runs as and not be
//! writable by group or others, the file a regular executable whose canonical path stays in
//! the directory; no shell, the configured arguments only; a cleared environment (`PATH`,
//! `LANG`, `GAMMITY_HOOK*` and the endpoint's `env`); its own process group, killed whole at
//! the timeout; stdout capped like an HTTP answer, stderr at 8 KiB; when gammity runs as root,
//! the configured `uid`/`gid`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{HookEndpoint, HookExec, HookScripts};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

use super::call::{HookAnswer, HookFailure, Reading, classify_answer, clean_text, refusal_reason};
use super::sign::PAYLOAD_VERSION;

/// What a script endpoint is while the switch is off.
pub const SCRIPTS_OFF: &str = "scripts are not turned on on this server";
/// The exit status of a refusal.
pub const REFUSAL_EXIT: i32 = 10;
/// The most stderr read from a script.
pub const STDERR_CAP: usize = 8 * 1024;
/// How long after the deadline the caller waits for the kill and the reap of a script.
pub(crate) const KILL_GRACE: Duration = Duration::from_secs(2);
/// The fixed `PATH` of a script.
const PATH: &str = "/usr/bin:/bin";

/// The script switch as this process runs it (taken from the boot settings once).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scripts {
    /// The directory scripts are looked up in.
    pub dir: PathBuf,
    /// The user and group scripts run as when gammity runs as root.
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

impl Scripts {
    /// The switch of `settings`, `None` while it is off.
    #[must_use]
    pub fn from_settings(settings: &HookScripts) -> Option<Arc<Self>> {
        settings.enabled.then(|| {
            Arc::new(Self {
                dir: PathBuf::from(&settings.dir),
                uid: settings.uid,
                gid: settings.gid,
            })
        })
    }

    /// The user id scripts run as.
    #[must_use]
    pub fn effective_uid(&self) -> u32 {
        let me = current_uid();
        match self.uid {
            Some(uid) if me == 0 => uid,
            _ => me,
        }
    }
}

/// The user id gammity runs as.
#[must_use]
pub fn current_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// The `warn` line of the start while the switch is on.
#[must_use]
pub fn startup_warning(scripts: &Scripts, script_endpoints: usize) -> String {
    let uid = scripts.effective_uid();
    let mut text = format!(
        "hook scripts are turned on (insecure): gammity runs the scripts of {} as uid {uid}; {script_endpoints} script endpoint(s) in the config",
        scripts.dir.display()
    );
    if uid == 0 {
        text.push_str(
            ". Scripts run as root: set settings.hook_scripts.uid and gid, or run gammity as its own user",
        );
    }
    text
}

/// One script endpoint.
pub(crate) struct ScriptTransport {
    scripts: Arc<Scripts>,
    hook: String,
    file: String,
    args: Vec<String>,
    env: Vec<(String, Zeroizing<String>)>,
}

impl std::fmt::Debug for ScriptTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptTransport")
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl ScriptTransport {
    /// The transport of `def`, whose `exec` is `exec`.
    ///
    /// # Errors
    ///
    /// Why the definition cannot be used (a bad file name, an unresolvable `env` secret).
    pub(crate) fn new(
        def: &HookEndpoint,
        exec: &HookExec,
        scripts: Arc<Scripts>,
    ) -> Result<Self, String> {
        if !valid_file_name(&exec.file) {
            return Err(format!(
                "`exec.file` must be a bare file name in {}",
                scripts.dir.display()
            ));
        }
        let mut env = Vec::with_capacity(exec.env.len());
        for (name, value) in &exec.env {
            let value = value.resolve().map_err(|e| format!("env `{name}`: {e}"))?;
            env.push((name.clone(), Zeroizing::new(value.into_owned())));
        }
        Ok(Self {
            scripts,
            hook: def.id().to_owned(),
            file: exec.file.clone(),
            args: exec.args.clone(),
            env,
        })
    }

    /// Runs the script once with `body` on stdin. The script is killed (with its whole
    /// process group) at `deadline`.
    pub(crate) async fn send(
        &self,
        point: &str,
        delivery: &str,
        body: Vec<u8>,
        reading: Reading,
        deadline: tokio::time::Instant,
    ) -> Result<HookAnswer, HookFailure> {
        let Reading {
            cap,
            default_cap,
            notify,
        } = reading;
        if tokio::time::Instant::now() >= deadline {
            return Err(HookFailure::Timeout);
        }
        let (dir, path) =
            checked_path(&self.scripts.dir, &self.file).map_err(HookFailure::Broken)?;
        let mut cmd = tokio::process::Command::new(&path);
        cmd.args(&self.args)
            .env_clear()
            .env("PATH", PATH)
            .env("LANG", "C.UTF-8")
            .env("GAMMITY_HOOK", point)
            .env("GAMMITY_HOOK_VERSION", PAYLOAD_VERSION.to_string())
            .env("GAMMITY_HOOK_DELIVERY", delivery)
            .env("GAMMITY_HOOK_ID", &self.hook)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        for (name, value) in &self.env {
            cmd.env(name, value.as_str());
        }
        if current_uid() == 0 {
            if let Some(gid) = self.scripts.gid {
                cmd.gid(gid);
            }
            if let Some(uid) = self.scripts.uid {
                cmd.uid(uid);
            }
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| HookFailure::Transport(format!("cannot start the script: {e}")))?;
        // Kills the whole group should this future be dropped (timeout of the caller,
        // cancellation) before the script was reaped.
        let mut group = GroupKill(child.id());
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let io = async {
            let write = async {
                if let Some(mut stdin) = stdin {
                    // A script that does not read its stdin is fine.
                    let _ = stdin.write_all(&body).await;
                    let _ = stdin.shutdown().await;
                }
                Ok::<(), HookFailure>(())
            };
            let (_, out, err) = tokio::try_join!(
                write,
                read_capped(stdout, cap),
                read_capped(stderr, STDERR_CAP)
            )?;
            Ok::<_, HookFailure>((out, err))
        };
        let outcome = match tokio::time::timeout_at(deadline, io).await {
            Ok(Ok(output)) => match tokio::time::timeout_at(deadline, child.wait()).await {
                Ok(Ok(status)) => Ok((status, output)),
                Ok(Err(e)) => Err(HookFailure::Transport(format!("the script failed: {e}"))),
                Err(_) => Err(HookFailure::Timeout),
            },
            Ok(Err(failure)) => Err(failure),
            Err(_) => Err(HookFailure::Timeout),
        };
        let (status, (stdout, stderr)) = match outcome {
            Ok(done) => {
                group.0 = None;
                done
            }
            Err(failure) => {
                group.kill();
                let _ = child.kill().await;
                group.0 = None;
                return Err(failure);
            }
        };
        match status.code() {
            // A notify call: exit status 0 acknowledges, whatever the script wrote.
            Some(0) if notify => Ok(HookAnswer::NoOpinion),
            Some(0) => classify_answer(stdout, default_cap),
            Some(REFUSAL_EXIT) => Ok(HookAnswer::Refused {
                status: 403,
                reason: refusal_reason(&stdout),
            }),
            code => {
                let mut message = match code {
                    Some(code) => format!("the script exited with status {code}"),
                    None => signal_text(&status),
                };
                let err = clean_text(&String::from_utf8_lossy(&stderr));
                if !err.is_empty() {
                    message.push_str(": ");
                    message.push_str(&err);
                }
                Err(HookFailure::Transport(clean_text(&message)))
            }
        }
    }
}

fn signal_text(status: &std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt as _;
    match status.signal() {
        Some(signal) => format!("the script was ended by signal {signal}"),
        None => "the script ended without an exit status".to_owned(),
    }
}

/// Kills a process group when dropped (unless disarmed).
struct GroupKill(Option<u32>);

impl GroupKill {
    fn kill(&mut self) {
        if let Some(pid) = self.0.take()
            && let Some(pid) = i32::try_from(pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
        {
            // The group may be gone already.
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Reads all of `pipe`; more than `cap` bytes is [`HookFailure::TooLarge`] at once.
async fn read_capped<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    cap: usize,
) -> Result<Vec<u8>, HookFailure> {
    let Some(mut pipe) = pipe else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = pipe
            .read(&mut buf)
            .await
            .map_err(|e| HookFailure::Transport(format!("cannot read the script's output: {e}")))?;
        if n == 0 {
            return Ok(out);
        }
        if out.len() + n > cap {
            return Err(HookFailure::TooLarge);
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`: no path, no hidden file.
fn valid_file_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The canonical directory and script path after the checks of AD-H2 (guard rail 4).
///
/// # Errors
///
/// Which rule the directory or the file breaks (no path in the message but the configured
/// directory).
pub(crate) fn checked_path(dir: &Path, file: &str) -> Result<(PathBuf, PathBuf), String> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    if !valid_file_name(file) {
        return Err("the script must be a bare file name".to_owned());
    }
    let shown = dir.display();
    let me = current_uid();
    let owned = |uid: u32| uid == 0 || uid == me;
    let dir = std::fs::canonicalize(dir)
        .map_err(|e| format!("the scripts directory {shown} cannot be used: {e}"))?;
    let meta = std::fs::metadata(&dir)
        .map_err(|e| format!("the scripts directory {shown} cannot be used: {e}"))?;
    if !meta.is_dir() {
        return Err(format!("the scripts directory {shown} is not a directory"));
    }
    if !owned(meta.uid()) {
        return Err(format!(
            "the scripts directory {shown} must be owned by root or by the user gammity runs as"
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "the scripts directory {shown} must not be writable by group or others"
        ));
    }
    let path = std::fs::canonicalize(dir.join(file))
        .map_err(|_| format!("script `{file}` not found in {shown}"))?;
    if path.parent() != Some(dir.as_path()) {
        return Err(format!(
            "script `{file}` leads out of {shown} (symbolic link)"
        ));
    }
    let meta =
        std::fs::metadata(&path).map_err(|e| format!("script `{file}` cannot be used: {e}"))?;
    if !meta.is_file() {
        return Err(format!("script `{file}` is not a regular file"));
    }
    if !owned(meta.uid()) {
        return Err(format!(
            "script `{file}` must be owned by root or by the user gammity runs as"
        ));
    }
    let mode = meta.permissions().mode();
    if mode & 0o022 != 0 {
        return Err(format!(
            "script `{file}` must not be writable by group or others"
        ));
    }
    if mode & 0o111 == 0 {
        return Err(format!("script `{file}` is not executable"));
    }
    Ok((dir, path))
}
