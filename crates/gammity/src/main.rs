//! gammity: an open-source MPEG-TS restreamer.

mod cli;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const DEFAULT_BIND: &str = "127.0.0.1:8000";

#[derive(Debug, Parser)]
#[command(
    name = "gammity",
    about = "An open-source MPEG-TS restreamer",
    disable_version_flag = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the server with the given configuration file.
    Run {
        /// Path to the JSON configuration file.
        #[arg(short, long, value_name = "PATH")]
        config: PathBuf,
    },
    /// Validate a configuration file.
    Check {
        /// Path to the JSON configuration file.
        path: PathBuf,
    },
    /// Print the JSON schema of the configuration file.
    Schema,
    /// Hash a password for use in the configuration file.
    HashPassword,
    /// Write a starter configuration file.
    Init {
        /// Where to write the configuration file.
        path: PathBuf,
    },
    /// Print the version.
    Version,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Version => {
            println!("gammity {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Run { config } => report(run(&config)),
        Command::Check { path } => cli::check::run(&path),
        Command::Schema => report(cli::schema::run().map_err(Into::into)),
        Command::HashPassword => report(cli::hash_password::run()),
        Command::Init { path } => report(cli::init::run(&path)),
    }
}

/// Settings taken from the validated config that are needed before the server starts.
#[derive(Debug)]
struct BootSettings {
    bind: SocketAddr,
    threads: usize,
}

/// Load and validate the config file, then pick the boot settings from it.
///
/// Until the API task (1.9) wires up all listeners, only the first one is served; without a
/// listener the default address is used.
fn load_boot_settings(path: &Path) -> Result<BootSettings> {
    let loaded = match gammity_config::load_file(path) {
        Ok(loaded) => loaded,
        Err(err) => {
            cli::print_config_error(&err);
            anyhow::bail!("{}: configuratie is ongeldig", path.display());
        }
    };
    cli::print_issues(&loaded.warnings);
    let config = loaded.config;

    let bind = config.http.listeners.first().map_or_else(
        || DEFAULT_BIND.parse().context("invalid default bind"),
        |l| Ok(l.bind),
    )?;
    if config.http.listeners.len() > 1 {
        eprintln!("waarschuwing: alleen de eerste listener wordt gebruikt tot taak 1.9");
    }
    let threads = config
        .settings
        .threads
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(default_threads);

    Ok(BootSettings { bind, threads })
}

/// Turn a subcommand result into an exit code, printing the error.
fn report(result: Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

fn run(config_path: &Path) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stdout)
        .init();

    let settings = load_boot_settings(config_path)?;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        threads = settings.threads,
        "starting gammity"
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(settings.threads)
        .enable_all()
        .thread_name("gammity-worker")
        .build()
        .context("cannot build tokio runtime")?;

    runtime.block_on(serve(settings.bind))?;

    // Do not wait for blocking tasks: shutdown must stay fast.
    runtime.shutdown_background();
    tracing::info!("stopped");
    Ok(())
}

async fn serve(bind: SocketAddr) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("cannot bind {bind}"))?;
    tracing::info!(%bind, "listening");

    let cancel = CancellationToken::new();
    tokio::spawn({
        let cancel = cancel.clone();
        async move {
            wait_for_shutdown_signal().await;
            tracing::info!("shutdown requested");
            cancel.cancel();
        }
    });

    gammity_api::serve(listener, cancel)
        .await
        .context("HTTP server failed")
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    let (Ok(mut sigint), Ok(mut sigterm)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        tracing::error!("cannot install signal handlers");
        return;
    };
    tokio::select! {
        _ = sigint.recv() => {}
        _ = sigterm.recv() => {}
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
