//! What `gammity update`, `status`, `restart` and `reload` share: finding the config of the
//! systemd unit and its API address, restarting the unit and waiting until it is healthy, and
//! the failure block with the last log lines.

use std::collections::HashMap;
use std::io::Stdout;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use gammity::term::{self, Steps, Style};
use gammity_update::{health, systemd};

/// The checklist type the commands print to.
pub type Out = Steps<Stdout>;

/// `systemctl` output of `args`, trimmed; `None` when it cannot run or prints nothing.
pub fn systemctl(args: &[&str]) -> Option<String> {
    let out = Command::new("systemctl")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The `Key=Value` lines of `systemctl show` as a map.
pub fn parse_show(show: &str) -> HashMap<String, String> {
    show.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// The config file the unit runs with (`-c` in its `ExecStart`).
pub fn unit_config() -> Option<PathBuf> {
    let show = systemctl(&["show", "--property=ExecStart", "--value", systemd::UNIT])?;
    term::config_from_exec_start(&show)
}

/// The API address of the unit: the first api listener of its config.
pub fn unit_api_url() -> Option<String> {
    super::cluster::url_of_config(&unit_config()?).ok()
}

/// Whether this process runs as root.
pub fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
}

/// The last `n` log lines of the unit (best effort, empty without journald).
pub fn recent_logs(n: usize) -> Vec<String> {
    Command::new("journalctl")
        .args([
            "-u",
            systemd::UNIT,
            "-n",
            &n.to_string(),
            "--no-pager",
            "-o",
            "cat",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// One health probe of the unit: it is active, still the same process, and answers the health
/// endpoint when its address is known.
async fn probe(url: Option<health::Url>, pid: Option<u32>) -> Result<(), String> {
    if !systemd::is_active(systemd::UNIT) {
        return Err("the unit is not active".to_owned());
    }
    if pid.is_some() && systemd::main_pid(systemd::UNIT) != pid {
        return Err("the service restarted again".to_owned());
    }
    match url {
        Some(url) => {
            health::wait_healthy(
                &url,
                std::time::Duration::ZERO,
                std::time::Duration::ZERO,
                || true,
            )
            .await
        }
        None => Ok(()),
    }
}

/// Waits until the unit is healthy (see [`term::wait_for_healthy`]), as a checklist step.
pub async fn wait_service(
    steps: &mut Out,
    base_url: Option<&str>,
    pid: Option<u32>,
) -> Result<(), String> {
    let url = base_url.and_then(|b| health::health_url(b).ok());
    steps.start("Waiting for gammity to become healthy");
    let result = term::wait_for_healthy(
        || probe(url.clone(), pid),
        term::WAIT_TIMEOUT,
        term::WAIT_INTERVAL,
        term::WAIT_SETTLE,
    )
    .await;
    match result {
        Ok(()) => {
            match (&url, base_url) {
                (Some(_), Some(base)) => steps.done(&format!("Healthy (answers on {base})")),
                _ => steps.done("Running (the unit stays active)"),
            }
            Ok(())
        }
        Err(e) => {
            steps.failed("Not healthy");
            Err(e)
        }
    }
}

/// Restarts the unit and waits until it is healthy.
pub async fn restart_and_wait(steps: &mut Out, base_url: Option<&str>) -> Result<(), String> {
    let unit = format!("{}.service", systemd::UNIT);
    steps.start(&format!("Restarting {unit}"));
    systemd::reset_failed(systemd::UNIT);
    if let Err(e) = systemd::restart(systemd::UNIT) {
        steps.failed(&format!("Could not restart {unit}"));
        return Err(e.to_string());
    }
    let pid = systemd::main_pid(systemd::UNIT);
    steps.done(&format!("Restarted {unit}"));
    wait_service(steps, base_url, pid).await
}

/// The failure block: what failed, why, the last log lines and what to do next.
pub fn failure_block(
    style: Style,
    headline: &str,
    reason: &str,
    hints: &[(&str, String)],
) -> String {
    let mut out = format!("\n{}", term::boxed(style, false, headline));
    out.push_str(&format!("\n  {reason}\n"));
    let logs = recent_logs(20);
    if !logs.is_empty() {
        out.push_str(&format!(
            "\n  {}\n",
            style.dim(&format!(
                "Last log lines (journalctl -u {} -n 20):",
                systemd::UNIT
            ))
        ));
        for line in logs {
            out.push_str(&format!("    {}\n", style.dim(&line)));
        }
    }
    if !hints.is_empty() {
        out.push('\n');
        out.push_str(&term::rows(style, hints));
    }
    out
}

/// The "needs root" message of a command.
pub fn need_root(command: &str) -> String {
    format!(
        "`gammity {command}` controls the systemd unit and needs root: run `sudo gammity {command}`"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_output_becomes_a_map() {
        let m = parse_show(
            "ActiveState=active\nMainPID=42\nExecStart={ path=/a ; argv[]=/a run -c /b ; }\n",
        );
        assert_eq!(m["ActiveState"], "active");
        assert_eq!(m["MainPID"], "42");
        assert!(m["ExecStart"].contains("argv[]="));
    }

    #[test]
    fn root_message_names_the_command() {
        assert!(need_root("restart").contains("sudo gammity restart"));
    }

    #[test]
    fn failure_block_has_reason_and_hints() {
        let out = failure_block(
            Style::plain(),
            "Restart failed",
            "not healthy within 30 s",
            &[("Roll back", "sudo gammity update --rollback".to_owned())],
        );
        assert!(out.contains("[fail] Restart failed"));
        assert!(out.contains("not healthy within 30 s"));
        assert!(out.contains("Roll back  sudo gammity update --rollback"));
    }
}
