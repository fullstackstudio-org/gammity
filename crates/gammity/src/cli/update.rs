//! `gammity update`: check for, install or roll back a release (see `gammity_update` for the
//! verification chain).
//!
//! Exit codes of `--check`: 0 up to date, 10 an update is available, 1 an error.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use gammity_update::{
    Comparison, GitHub, RELEASE_PUBLIC_KEY, Release, compare, install, parse_version, systemd,
};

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
    let verb = if relation == Comparison::Older {
        "Downgrade to"
    } else {
        "Install"
    };
    println!(
        "{verb} gammity {} (running {running}) at {}.",
        release.tag_name,
        exe.display()
    );
    if !release.html_url.is_empty() {
        println!("Release notes: {}", release.html_url);
    }
    if !options.yes && !confirm("Continue?")? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }

    println!("Downloading and verifying the release for {arch}...");
    let verified =
        gammity_update::download_verified(&github, &release, arch, RELEASE_PUBLIC_KEY).await?;
    println!(
        "Verified: the signature of SHA256SUMS (release key in packaging/minisign.pub) and the checksum of the tarball."
    );
    let done = install::install(&exe, &verified.bytes, &verified.version)?;
    println!(
        "Installed {} at {}; the previous binary is kept at {} (undo with `gammity update --rollback`).",
        done.reported,
        done.path.display(),
        done.backup.display()
    );
    restart_after(options, &exe)?;
    Ok(ExitCode::SUCCESS)
}

fn report_check(running: &semver::Version, release: &Release, relation: Comparison) -> ExitCode {
    match relation {
        Comparison::Newer => {
            println!(
                "Update available: gammity {} (running {running}).",
                release.tag_name
            );
            if !release.html_url.is_empty() {
                println!("Release notes: {}", release.html_url);
            }
            println!("Install it with `sudo gammity update`.");
            ExitCode::from(EXIT_UPDATE_AVAILABLE)
        }
        Comparison::Same => {
            println!(
                "gammity {running} is up to date (latest release {}).",
                release.tag_name
            );
            ExitCode::SUCCESS
        }
        Comparison::Older => {
            println!(
                "gammity {running} is newer than release {}; nothing to update.",
                release.tag_name
            );
            ExitCode::SUCCESS
        }
    }
}

fn rollback(options: &Options) -> Result<ExitCode> {
    gammity_update::release_arch()?;
    let exe = install::current_exe()?;
    let restored = install::rollback(&exe)?;
    println!("Restored {restored} at {}.", exe.display());
    restart_after(options, &exe)?;
    Ok(ExitCode::SUCCESS)
}

/// Restarts the systemd unit when it runs this binary (or `--restart`), unless `--no-restart`.
fn restart_after(options: &Options, exe: &Path) -> Result<()> {
    if options.no_restart {
        println!("Not restarting; restart gammity to run the new binary.");
        return Ok(());
    }
    if options.restart || systemd::unit_runs(systemd::UNIT, exe) {
        println!("Restarting the systemd unit {}...", systemd::UNIT);
        systemd::restart(systemd::UNIT)?;
        println!(
            "Restarted. Follow it with `journalctl -u {} -f`.",
            systemd::UNIT
        );
    } else {
        println!(
            "Restart gammity to run the new binary (under systemd: `sudo systemctl restart {}`).",
            systemd::UNIT
        );
    }
    Ok(())
}

fn confirm(question: &str) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("standard input is not a terminal; pass --yes to update without asking");
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    stdin.lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes"))
}
