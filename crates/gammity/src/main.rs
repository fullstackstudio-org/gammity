//! gammity: an open-source MPEG-TS restreamer.

mod cli;

use std::{path::PathBuf, process::ExitCode};

use anyhow::Result;
use clap::{Parser, Subcommand};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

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
        /// Also print every input as it is understood after URL options (`#ua=...`) are
        /// applied. Secrets are hidden.
        #[arg(short, long)]
        verbose: bool,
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
        Command::Run { config } => report(gammity::run::run(&config)),
        Command::Check { path, verbose } => cli::check::run(&path, verbose),
        Command::Schema => report(cli::schema::run().map_err(Into::into)),
        Command::HashPassword => report(cli::hash_password::run()),
        Command::Init { path } => report(cli::init::run(&path)),
    }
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
