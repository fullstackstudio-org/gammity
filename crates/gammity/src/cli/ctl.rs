//! `gammity status`, `gammity restart` and `gammity reload`: look at, restart or reload the
//! systemd unit of gammity, with the same output style as `gammity update`.

use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use gammity::docs;
use gammity::term::{self, Steps, Style};
use gammity_api::dto::SystemInfo;
use gammity_config::model::ListenerRole;
use gammity_update::{health, systemd};
use serde::Serialize;

use super::ops;

/// Exit code of `status` when gammity is not running.
pub const EXIT_NOT_RUNNING: u8 = 3;

/// Options of `gammity status`.
#[derive(Debug)]
pub struct StatusOptions {
    /// Config file whose listeners are shown (default: the one of the unit).
    pub config: Option<PathBuf>,
    /// API address instead of the one in the config.
    pub url: Option<String>,
    /// API token for the live numbers.
    pub token: Option<String>,
    /// Print JSON.
    pub json: bool,
}

/// The systemd side of the status.
#[derive(Debug, Default, Clone, Serialize)]
pub struct UnitStatus {
    /// `active`, `inactive`, `failed`, ...
    pub state: String,
    /// Since when it is in this state, as systemd prints it.
    pub since: Option<String>,
    /// Main process id.
    pub pid: Option<u32>,
    /// Memory of the unit in bytes.
    pub memory_bytes: Option<u64>,
    /// Whether the unit starts at boot.
    pub enabled: Option<String>,
    /// Restarts since the unit was loaded.
    pub restarts: Option<u32>,
}

/// One listener of the config.
#[derive(Debug, Clone, Serialize)]
pub struct ListenerInfo {
    /// Bind address.
    pub bind: String,
    /// Roles served.
    pub roles: Vec<String>,
    /// HTTPS.
    pub tls: bool,
}

/// Everything `status` shows.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Report {
    /// The systemd unit, when systemd is there.
    pub unit: Option<UnitStatus>,
    /// Version of the installed binary (the one you ran).
    pub installed_version: String,
    /// Version of the running process, when it could be asked.
    pub running_version: Option<String>,
    /// The config file.
    pub config: Option<String>,
    /// Listeners of the config.
    pub listeners: Vec<ListenerInfo>,
    /// Address of the API.
    pub api_url: Option<String>,
    /// Whether the health endpoint answered.
    pub healthy: Option<bool>,
    /// Live numbers (need a token).
    pub system: Option<SystemInfo>,
    /// Why there are no live numbers.
    pub system_note: Option<String>,
    /// Things to look at.
    pub problems: Vec<String>,
}

impl Report {
    /// Whether gammity runs: the unit is active (or, without systemd, the API answers).
    #[must_use]
    pub fn running(&self) -> bool {
        match &self.unit {
            Some(u) => u.state == "active",
            None => self.healthy == Some(true),
        }
    }
}

/// The unit as `systemctl show` describes it.
#[must_use]
pub fn unit_from_show(show: &str) -> UnitStatus {
    let m = ops::parse_show(show);
    let get = |k: &str| m.get(k).map(String::as_str).filter(|v| !v.is_empty());
    UnitStatus {
        state: get("ActiveState").unwrap_or("unknown").to_owned(),
        since: get("ActiveEnterTimestamp").map(str::to_owned),
        pid: get("MainPID")
            .and_then(|v| v.parse().ok())
            .filter(|p| *p != 0),
        memory_bytes: get("MemoryCurrent").and_then(|v| v.parse().ok()),
        enabled: get("UnitFileState").map(str::to_owned),
        restarts: get("NRestarts").and_then(|v| v.parse().ok()),
    }
}

/// The version a running process reports, by asking its (possibly replaced) executable.
fn running_version(pid: u32) -> Option<String> {
    let out = Command::new(format!("/proc/{pid}/exe"))
        .arg("version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .nth(1)
        .map(str::to_owned)
}

fn listeners_of(config: &gammity_config::Config) -> Vec<ListenerInfo> {
    gammity::http::effective(&config.http.listeners)
        .iter()
        .map(|l| ListenerInfo {
            bind: l.bind.to_string(),
            roles: l
                .roles
                .iter()
                .map(|r| {
                    match r {
                        ListenerRole::Api => "api",
                        ListenerRole::Ui => "ui",
                        ListenerRole::Play => "play",
                        ListenerRole::Cluster => "cluster",
                        ListenerRole::Link => "link",
                        ListenerRole::Acme => "acme",
                    }
                    .to_owned()
                })
                .collect(),
            tls: l.tls.is_some(),
        })
        .collect()
}

async fn gather(options: &StatusOptions) -> Report {
    let mut r = Report {
        installed_version: env!("CARGO_PKG_VERSION").to_owned(),
        ..Report::default()
    };
    if let Some(show) = ops::systemctl(&[
        "show",
        systemd::UNIT,
        "-p",
        "ActiveState,ActiveEnterTimestamp,MainPID,MemoryCurrent,UnitFileState,NRestarts",
    ]) {
        let unit = unit_from_show(&show);
        if let Some(pid) = unit.pid {
            r.running_version = running_version(pid);
        }
        r.unit = Some(unit);
    }
    let config = options.config.clone().or_else(ops::unit_config);
    if let Some(path) = &config {
        r.config = Some(path.display().to_string());
        match gammity_config::load_file(path) {
            Ok(loaded) => r.listeners = listeners_of(&loaded.config),
            Err(e) => r.problems.push(format!(
                "the config {} does not load: {}",
                path.display(),
                e.issues()
                    .first()
                    .map_or_else(String::new, ToString::to_string)
            )),
        }
    }
    r.api_url = options
        .url
        .clone()
        .or_else(|| {
            config
                .as_deref()
                .and_then(|c| super::cluster::url_of_config(c).ok())
        })
        .or_else(|| {
            r.unit
                .is_none()
                .then(|| gammity::http::DEFAULT_API_URL.to_owned())
        });
    if let Some(base) = r.api_url.clone()
        && let Ok(url) = health::health_url(&base)
    {
        r.healthy = Some(matches!(
            health::get_json(&url, None).await,
            Ok((200, ref body)) if health::is_healthy_answer(200, body.to_string().as_bytes())
        ));
        if r.healthy == Some(true) {
            fetch_system(&mut r, &base, options.token.as_deref()).await;
        }
    }
    if let (Some(run), true) = (
        &r.running_version,
        r.running_version.as_deref() != Some(env!("CARGO_PKG_VERSION")),
    ) {
        r.problems.push(format!(
            "running {run}, installed {}: restart to run the installed binary (sudo gammity restart)",
            r.installed_version
        ));
    }
    if r.unit.as_ref().is_some_and(|u| u.state == "active") && r.healthy == Some(false) {
        r.problems
            .push("the unit is active but the API does not answer".to_owned());
    }
    if let Some(sys) = &r.system
        && sys.stats.streams_error > 0
    {
        r.problems
            .push(format!("{} stream(s) in error", sys.stats.streams_error));
    }
    r
}

async fn fetch_system(r: &mut Report, base: &str, token: Option<&str>) {
    let Ok(url) = health::Url::parse(&format!("{}/api/v1/system", base.trim_end_matches('/')))
    else {
        return;
    };
    match health::get_json(&url, token).await {
        Ok((200, body)) => match serde_json::from_value::<SystemInfo>(body["data"].clone()) {
            Ok(info) => r.system = Some(info),
            Err(e) => r.system_note = Some(format!("unexpected answer: {e}")),
        },
        Ok((401 | 403, _)) => {
            r.system_note = Some(if token.is_some() {
                "the token was refused".to_owned()
            } else {
                "pass --token (or set GAMMITY_TOKEN) for streams, clients and bit rates".to_owned()
            });
        }
        Ok((code, _)) => r.system_note = Some(format!("HTTP {code} from the API")),
        Err(e) => r.system_note = Some(e),
    }
}

/// The text of `gammity status`.
#[must_use]
pub fn render(style: Style, r: &Report) -> String {
    let mut out = term::title(style, "gammity status");
    let headline = match (&r.unit, r.running()) {
        (Some(u), true) => {
            let since = u
                .since
                .as_deref()
                .map(|s| format!(" since {s}"))
                .unwrap_or_default();
            format!(
                "{} Running   {}.service active{since}",
                style.ok(),
                systemd::UNIT
            )
        }
        (Some(u), false) => format!(
            "{} Not running   {}.service is {}",
            style.fail(),
            systemd::UNIT,
            u.state
        ),
        (None, true) => format!("{} Running   the API answers", style.ok()),
        (None, false) => format!("{} Not running   the API does not answer", style.fail()),
    };
    out.push_str(&format!("{headline}\n\n"));
    let mut rows: Vec<(&str, String)> = Vec::new();
    let version = match &r.running_version {
        Some(run) if *run != r.installed_version => {
            format!("{run} running, {} installed", r.installed_version)
        }
        Some(run) => run.clone(),
        None => format!("{} (installed)", r.installed_version),
    };
    rows.push(("Version", version));
    if let Some(u) = &r.unit {
        let mut p = u.pid.map_or_else(|| "-".to_owned(), |p| format!("pid {p}"));
        if let Some(m) = u.memory_bytes {
            p.push_str(&format!(", {}", term::format_mem(m)));
        }
        if u.state == "active" {
            rows.push(("Process", p));
        }
        if let Some(e) = &u.enabled {
            rows.push(("At boot", e.clone()));
        }
    }
    if let Some(c) = &r.config {
        rows.push(("Config", c.clone()));
    }
    for (i, l) in r.listeners.iter().enumerate() {
        let scheme = if l.tls { "https" } else { "http" };
        rows.push((
            if i == 0 { "Listeners" } else { "" },
            format!("{scheme}://{} ({})", l.bind, l.roles.join(", ")),
        ));
    }
    if let Some(url) = &r.api_url {
        rows.push(("Dashboard", format!("{url} (on this host)")));
    }
    if let Some(sys) = &r.system {
        let s = &sys.stats;
        rows.push((
            "Streams",
            format!(
                "{} on air of {}{}",
                s.streams_onair,
                s.streams_total,
                if s.streams_error > 0 {
                    format!(", {} failing", s.streams_error)
                } else {
                    String::new()
                }
            ),
        ));
        rows.push(("Clients", s.sessions.to_string()));
        rows.push((
            "Traffic",
            format!(
                "in {}, out {}",
                term::format_bps(s.in_bps),
                term::format_bps(s.out_bps)
            ),
        ));
        rows.push(("Uptime", term::format_uptime(s.uptime_s)));
    } else if let Some(note) = &r.system_note {
        rows.push(("Live numbers", style.dim(note)));
    }
    out.push_str(&term::rows(style, &rows));
    if !r.problems.is_empty() {
        out.push_str(&format!("\n  {}\n", style.bold("Problems")));
        for p in &r.problems {
            out.push_str(&format!("    {} {p}\n", style.warn()));
        }
    }
    out.push_str(&format!("\n  {}\n", docs::line(style, docs::SERVICE)));
    out
}

/// Runs `gammity status`.
pub fn status(options: &StatusOptions) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: cannot start the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let report = runtime.block_on(gather(options));
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        print!("{}", render(Style::detect(), &report));
    }
    if report.running() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(EXIT_NOT_RUNNING)
    }
}

/// Runs `gammity restart`.
pub fn restart() -> ExitCode {
    control("restart", "Restart")
}

/// Runs `gammity reload`.
pub fn reload() -> ExitCode {
    control("reload", "Reload")
}

fn control(command: &str, word: &str) -> ExitCode {
    let style = Style::detect();
    if !ops::is_root() {
        eprintln!("error: {}", ops::need_root(command));
        return ExitCode::FAILURE;
    }
    print!("{}", term::title(style, &format!("gammity {command}")));
    let mut steps = Steps::new(std::io::stdout(), style);
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: cannot start the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let base = ops::unit_api_url();
    let result = runtime.block_on(async {
        if command == "reload" {
            reload_unit(&mut steps).await?;
            let pid = systemd::main_pid(systemd::UNIT);
            ops::wait_service(&mut steps, base.as_deref(), pid).await
        } else {
            ops::restart_and_wait(&mut steps, base.as_deref()).await
        }
    });
    match result {
        Ok(()) => {
            let verb = if command == "reload" {
                "reloaded"
            } else {
                "restarted"
            };
            println!(
                "\n{}",
                term::boxed(
                    style,
                    true,
                    &format!(
                        "{word} complete {} gammity is {verb} and healthy",
                        style.dash()
                    )
                )
            );
            let mut rows = vec![("Status", "gammity status".to_owned())];
            rows.push(("Logs", format!("journalctl -u {} -f", systemd::UNIT)));
            if command == "restart" {
                rows.push((
                    "Config only?",
                    "gammity reload applies config changes without a restart".to_owned(),
                ));
            }
            print!("{}", term::rows(style, &rows));
            println!("\n  {}", docs::line(style, docs::RELOAD));
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprint!(
                "{}",
                ops::failure_block(
                    style,
                    &format!("{word} failed"),
                    &reason,
                    &[("Docs", docs::link(style, docs::SERVICE))],
                )
            );
            ExitCode::FAILURE
        }
    }
}

/// Validates the config of the unit, then asks the unit to reload it (`systemctl reload`, which
/// sends SIGHUP). A config that does not validate is refused here: the running server would keep
/// its old config anyway.
async fn reload_unit(steps: &mut ops::Out) -> Result<(), String> {
    if let Some(config) = ops::unit_config() {
        steps.start(&format!("Checking {}", config.display()));
        match gammity_config::load_file(&config) {
            Ok(loaded) => {
                let n = loaded.warnings.len();
                if n > 0 {
                    steps.warned(&format!(
                        "Config is valid ({n} warnings; run `gammity check` for details)"
                    ));
                } else {
                    steps.done("Config is valid");
                }
            }
            Err(e) => {
                steps.failed("Config is not valid");
                let first = e
                    .issues()
                    .first()
                    .map_or_else(String::new, ToString::to_string);
                return Err(format!(
                    "the running gammity keeps its current config; fix the file first ({first}), see `gammity check {}`",
                    config.display()
                ));
            }
        }
    }
    steps.start(&format!("Reloading {}.service", systemd::UNIT));
    let ok = Command::new("systemctl")
        .args(["reload", systemd::UNIT])
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        steps.done(&format!(
            "Sent the reload signal to {}.service",
            systemd::UNIT
        ));
        Ok(())
    } else {
        steps.failed("Reload failed");
        Err(format!(
            "systemctl reload {} failed; is the unit running?",
            systemd::UNIT
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> Report {
        Report {
            unit: Some(UnitStatus {
                state: "active".to_owned(),
                since: Some("Thu 2026-12-03 10:00:12 UTC".to_owned()),
                pid: Some(1234),
                memory_bytes: Some(50_536_038),
                enabled: Some("enabled".to_owned()),
                restarts: Some(0),
            }),
            installed_version: "0.7.0".to_owned(),
            running_version: Some("0.4.0".to_owned()),
            config: Some("/etc/gammity/gammity.json".to_owned()),
            listeners: vec![ListenerInfo {
                bind: "0.0.0.0:8000".to_owned(),
                roles: vec!["api".to_owned(), "ui".to_owned()],
                tls: false,
            }],
            api_url: Some("http://127.0.0.1:8000".to_owned()),
            healthy: Some(true),
            system_note: Some("pass --token".to_owned()),
            problems: vec!["running 0.4.0, installed 0.7.0".to_owned()],
            ..Report::default()
        }
    }

    #[test]
    fn show_output_becomes_a_unit() {
        let u = unit_from_show(
            "ActiveState=active\nActiveEnterTimestamp=Thu 2026-12-03 10:00:12 UTC\nMainPID=1234\nMemoryCurrent=50536038\nUnitFileState=enabled\nNRestarts=2\n",
        );
        assert_eq!(u.state, "active");
        assert_eq!(u.pid, Some(1234));
        assert_eq!(u.memory_bytes, Some(50_536_038));
        assert_eq!(u.restarts, Some(2));
        let stopped = unit_from_show("ActiveState=inactive\nMainPID=0\nMemoryCurrent=[not set]\n");
        assert_eq!(stopped.pid, None);
        assert_eq!(stopped.memory_bytes, None);
    }

    #[test]
    fn plain_status_text() {
        let out = render(Style::plain(), &active());
        assert!(out.contains("[ok] Running"), "{out}");
        assert!(out.contains("0.4.0 running, 0.7.0 installed"), "{out}");
        assert!(out.contains("pid 1234, 48.2 MiB"), "{out}");
        assert!(out.contains("http://0.0.0.0:8000 (api, ui)"), "{out}");
        assert!(out.contains("[warn] running 0.4.0"), "{out}");
        assert!(out.contains("Docs: https://gammity.com/docs/"), "{out}");
        assert!(!out.contains('\x1b'));
    }

    #[test]
    fn not_running_and_fancy() {
        let mut r = active();
        r.unit.as_mut().expect("unit").state = "failed".to_owned();
        assert!(!r.running());
        assert!(render(Style::plain(), &r).contains("[fail] Not running"));
        assert!(render(Style::fancy(), &active()).contains('✓'));
        let bare = Report {
            healthy: Some(true),
            ..Report::default()
        };
        assert!(bare.running());
    }
}
