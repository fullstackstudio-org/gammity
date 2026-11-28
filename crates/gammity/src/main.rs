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
        /// Never write the configuration file from the API (for GitOps): config, stream and
        /// user changes answer 403 `config_read_only`; runtime actions still work. Same as
        /// `settings.config_writable: false`.
        #[arg(long)]
        read_only_config: bool,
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
    /// API tokens and signed play URLs.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Write a starter configuration file.
    Init {
        /// Where to write the configuration file.
        path: PathBuf,
    },
    /// Print the version.
    Version,
}

#[derive(Debug, Subcommand)]
enum TokenCommand {
    /// Create an API token: prints the token once and the `api_tokens` entry to add.
    Create {
        /// Name of the token (unique).
        #[arg(long)]
        name: String,
        /// Role of the token.
        #[arg(long, value_enum, default_value = "observer")]
        role: RoleArg,
    },
    /// Print `token=...&expires=...` for a stream with `play.require = "token"`. The secret
    /// comes from GAMMITY_TOKEN_SECRET or stdin.
    Sign {
        /// Stream id.
        #[arg(long)]
        stream: String,
        /// Validity in seconds.
        #[arg(long, default_value_t = 3600)]
        ttl: u64,
        /// Bind the token to this client address (for `token_bind_ip`).
        #[arg(long)]
        ip: Option<std::net::IpAddr>,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum RoleArg {
    Admin,
    Operator,
    Observer,
    Stream,
}

impl From<RoleArg> for gammity_config::model::Role {
    fn from(r: RoleArg) -> Self {
        match r {
            RoleArg::Admin => Self::Admin,
            RoleArg::Operator => Self::Operator,
            RoleArg::Observer => Self::Observer,
            RoleArg::Stream => Self::Stream,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Version => {
            println!("gammity {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Run {
            config,
            read_only_config,
        } => report(gammity::run::run(&config, read_only_config)),
        Command::Check { path, verbose } => cli::check::run(&path, verbose),
        Command::Schema => report(cli::schema::run().map_err(Into::into)),
        Command::HashPassword => report(cli::hash_password::run()),
        Command::Init { path } => report(cli::init::run(&path)),
        Command::Token { command } => match command {
            TokenCommand::Create { name, role } => report(cli::token::create(&name, role.into())),
            TokenCommand::Sign { stream, ttl, ip } => report(cli::token::sign(&stream, ttl, ip)),
        },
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
