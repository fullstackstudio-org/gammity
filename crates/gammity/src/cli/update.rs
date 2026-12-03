//! `gammity update`: check for, install or roll back a release (see `gammity_update` for the
//! verification chain).
//!
//! Exit codes of `--check`: 0 up to date, 10 an update is available, 1 an error.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use gammity::docs;
use gammity::term::{self, Header, Steps, Style};
use gammity_update::{
    Comparison, GitHub, RELEASE_PUBLIC_KEY, Release, Stage, compare, install, parse_version,
    systemd,
};

use super::ops::{self, Out};

/// Exit code of `gammity update --check` when a newer release exists.
pub const EXIT_UPDATE_AVAILABLE: u8 = 10;

/// Options of `gammity update`.
#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Options {
    /// Only report.
    pub check: bool,
    /// Restore `<path>.old`.
    pub rollback: bool,
    /// A specific release (`vX.Y.Z`) instead of the latest.
    pub version: Option<String>,
    /// Include pre-releases when looking for the latest.
    pub pre: bool,
    /// Do not ask before installing.
    pub yes: bool,
    /// `owner/name` instead of the official repository.
    pub repo: Option<String>,
    /// Another API address (tests).
    pub api_url: Option<String>,
    /// Restart the systemd unit even when it was not detected.
    pub restart: bool,
    /// Never restart the systemd unit.
    pub no_restart: bool,
}

/// Runs `gammity update`.
pub fn run(options: &Options) -> ExitCode {
    match run_inner(options) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            eprintln!("{}", docs::line(Style::detect_stderr(), docs::UPDATE));
            ExitCode::FAILURE
        }
    }
}

fn run_inner(options: &Options) -> Result<ExitCode> {
    if options.rollback {
        return rollback(options);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    runtime.block_on(check_or_update(options))
}

fn github(options: &Options) -> Result<GitHub> {
    let repo = options
        .repo
        .clone()
        .or_else(|| std::env::var(gammity_update::ENV_REPO).ok())
        .unwrap_or_else(|| gammity_update::DEFAULT_REPO.to_owned());
    let api = options
        .api_url
        .clone()
        .or_else(|| std::env::var(gammity_update::ENV_API_URL).ok())
        .unwrap_or_else(|| gammity_update::DEFAULT_API_URL.to_owned());
    Ok(GitHub::new(
        &api,
        &repo,
        std::env::var(gammity_update::ENV_TOKEN).ok(),
    )?)
}

async fn find_release(github: &GitHub, options: &Options) -> Result<Release> {
    Ok(match &options.version {
        Some(tag) => {
            let tag = if tag.starts_with('v') {
                tag.clone()
            } else {
                format!("v{tag}")
            };
            github.by_tag(&tag).await?
        }
        None => github.latest(options.pre).await?,
    })
}

async fn check_or_update(options: &Options) -> Result<ExitCode> {
    // Installing is Linux-only; fail before any network traffic.
    if !options.check {
        gammity_update::release_arch()?;
    }
    let github = github(options)?;
    let running = parse_version(env!("CARGO_PKG_VERSION"))?;
    let release = find_release(&github, options).await?;
    let target = parse_version(&release.tag_name)?;
    let relation = compare(&running, &target);

    if options.check {
        return Ok(report_check(&running, &release, relation));
    }
    let arch = gammity_update::release_arch()?;

    match (relation, options.version.is_some()) {
        (Comparison::Same, _) => {
            println!(
                "gammity {running} is already installed (release {}).",
                release.tag_name
            );
            return Ok(ExitCode::SUCCESS);
        }
        (Comparison::Older, false) => {
            println!(
                "gammity {running} is newer than the latest release {}; nothing to do.",
                release.tag_name
            );
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }

    let exe = install::current_exe()?;
    install::check_writable(&exe)?;
    let style = Style::detect();
    let downgrade = relation == Comparison::Older;
    let to = target.to_string();
    let highlights = release
        .body
        .as_deref()
        .map(|b| term::highlights(b, 4))
        .unwrap_or_default();
    print!(
        "{}",
        term::header(
            style,
            &Header {
                from: &running.to_string(),
                to: &to,
                path: &exe,
                notes_url: &release.html_url,
                highlights: &highlights,
                downgrade,
            }
        )
    );
    if !options.yes && !confirm(&term::prompt(&to, downgrade))? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    println!();

    let mut steps = Steps::new(std::io::stdout(), style);
    let size = release
        .assets
        .iter()
        .find(|a| a.name.ends_with(&format!("-{arch}-linux-musl.tar.gz")))
        .map(|a| term::format_size(a.size));
    let downloaded = size.map_or_else(
        || "Downloaded".to_owned(),
        |size| format!("Downloaded ({size})"),
    );
    let verified = gammity_update::download_verified_with(
        &github,
        &release,
        arch,
        RELEASE_PUBLIC_KEY,
        |stage| match stage {
            Stage::Downloading => steps.start(&format!("Downloading gammity {to} for {arch}")),
            Stage::Verifying => {
                steps.done(&downloaded);
                steps.start("Verifying signature and checksum");
            }
        },
    )
    .await;
    let verified = match verified {
        Ok(v) => v,
        Err(e) => {
            steps.failed("Download or verification failed");
            return Err(e.into());
        }
    };
    steps.done("Signature verified (release key, packaging/minisign.pub)");
    steps.done("Checksum verified (SHA-256 of the tarball)");
    steps.start("Installing");
    let done = match install::install(&exe, &verified.bytes, &verified.version) {
        Ok(d) => d,
        Err(e) => {
            steps.failed("Install failed");
            return Err(e.into());
        }
    };
    steps.done(&format!(
        "Installed at {} (previous kept as {})",
        done.path.display(),
        file_name(&done.backup)
    ));
    finish(
        options,
        &exe,
        &mut steps,
        &format!("gammity {to}"),
        "Update successful",
    )
    .await
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Restarts the unit when it runs this binary and prints the closing block.
async fn finish(
    options: &Options,
    exe: &Path,
    steps: &mut Out,
    what: &str,
    success: &str,
) -> Result<ExitCode> {
    let style = steps.style();
    let unit = format!("{}.service", systemd::UNIT);
    if options.no_restart || !(options.restart || systemd::unit_runs(systemd::UNIT, exe)) {
        let reason = if options.no_restart {
            "restart skipped (--no-restart)"
        } else {
            "the systemd unit does not run this binary"
        };
        println!(
            "\n{}",
            term::boxed(
                style,
                true,
                &format!("Installed {what} {} {reason}", style.dash())
            )
        );
        print!(
            "{}",
            term::rows(
                style,
                &[(
                    "Restart",
                    format!("sudo systemctl restart {}", systemd::UNIT)
                )]
            )
        );
        return Ok(ExitCode::SUCCESS);
    }
    let base = ops::unit_api_url();
    match ops::restart_and_wait(steps, base.as_deref()).await {
        Ok(()) => {
            println!(
                "\n{}",
                term::boxed(
                    style,
                    true,
                    &format!("{success} {} {what} is running", style.dash())
                )
            );
            let mut rows = Vec::new();
            if let Some(base) = &base {
                rows.push(("Dashboard", format!("{base} (on this host)")));
            }
            rows.push(("Logs", format!("journalctl -u {} -f", systemd::UNIT)));
            rows.push(("Roll back", "sudo gammity update --rollback".to_owned()));
            rows.push(("Rollback docs", docs::link(style, docs::ROLLBACK)));
            print!("{}", term::rows(style, &rows));
            let _ = &unit;
            Ok(ExitCode::SUCCESS)
        }
        Err(reason) => {
            eprint!(
                "{}",
                ops::failure_block(
                    style,
                    &format!("{what} did not start cleanly"),
                    &reason,
                    &[
                        ("Roll back", "sudo gammity update --rollback".to_owned()),
                        ("Rollback docs", docs::link(style, docs::ROLLBACK)),
                    ],
                )
            );
            Ok(ExitCode::FAILURE)
        }
    }
}

fn report_check(running: &semver::Version, release: &Release, relation: Comparison) -> ExitCode {
    let style = Style::detect();
    print!("{}", term::title(style, "gammity update --check"));
    match relation {
        Comparison::Newer => {
            println!(
                "{} Update available: gammity {} (running {running})",
                style.warn(),
                release.tag_name
            );
            let mut rows = Vec::new();
            if !release.html_url.is_empty() {
                rows.push(("Release notes", release.html_url.clone()));
            }
            rows.push(("Install it", "sudo gammity update".to_owned()));
            print!("\n{}", term::rows(style, &rows));
            ExitCode::from(EXIT_UPDATE_AVAILABLE)
        }
        Comparison::Same => {
            println!(
                "{} gammity {running} is up to date (latest release {})",
                style.ok(),
                release.tag_name
            );
            ExitCode::SUCCESS
        }
        Comparison::Older => {
            println!(
                "{} gammity {running} is newer than release {}; nothing to update",
                style.ok(),
                release.tag_name
            );
            ExitCode::SUCCESS
        }
    }
}

fn rollback(options: &Options) -> Result<ExitCode> {
    gammity_update::release_arch()?;
    let exe = install::current_exe()?;
    let style = Style::detect();
    print!("{}", term::title(style, "gammity update --rollback"));
    let mut steps = Steps::new(std::io::stdout(), style);
    steps.start("Restoring the previous binary");
    let restored = match install::rollback(&exe) {
        Ok(r) => r,
        Err(e) => {
            steps.failed("Rollback failed");
            return Err(anyhow::anyhow!("{e} (see {})", docs::url(docs::ROLLBACK)));
        }
    };
    steps.done(&format!("Restored {restored} at {}", exe.display()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let what = format!("gammity {restored}");
    runtime.block_on(finish(options, &exe, &mut steps, &what, "Rolled back"))
}

fn confirm(question: &str) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("standard input is not a terminal; pass --yes to update without asking");
    }
    print!("{question}");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    stdin.lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes"))
}
