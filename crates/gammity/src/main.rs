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
    /// Convert the configuration of another restreamer (Cesbo Astra) to a gammity config.
    ///
    /// Prints the config (canonical JSON) on stdout or to `-o`, and a report of what could
    /// not be converted on stderr. Exit code 0: converted; 2: converted, but some items are
    /// unsupported (see the report); 1: the input could not be read.
    Import {
        /// Source platform: `astra`.
        #[arg(value_parser = parse_platform)]
        platform: gammity_import::Platform,
        /// The source configuration file, or `-` for stdin.
        file: PathBuf,
        /// Write the config to this file instead of stdout.
        #[arg(short, long, value_name = "PATH")]
        output: Option<PathBuf>,
        /// Add the import to this gammity config and print the result.
        #[arg(long, value_name = "PATH")]
        merge_into: Option<PathBuf>,
        /// With --merge-into: what happens to imported objects whose id already exists.
        /// `replace` replaces the streams, adapters, softcams and EPG and keeps listeners,
        /// access settings and users.
        #[arg(long, value_enum, default_value = "rename", requires = "merge_into")]
        on_collision: CollisionArg,
        /// Also write the report as JSON to this file.
        #[arg(long, value_name = "PATH")]
        report: Option<PathBuf>,
        /// Format of the report on stderr.
        #[arg(long, value_enum, default_value = "text")]
        report_format: cli::import::ReportFormat,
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
        /// Token format of the policy (`token_format`).
        #[arg(long, value_enum, default_value = "gammity")]
        format: TokenFormatArg,
        /// Path the token is valid for (the formats `md5_secret_path_expiry` and
        /// `nginx_secure_link_md5`); for HLS and DASH the directory of the files, ending in `/`.
        /// Default: `/play/<stream>`.
        #[arg(long)]
        path: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum TokenFormatArg {
    Gammity,
    Md5SecretPathExpiry,
    NginxSecureLinkMd5,
    FlussonicSha1,
}

impl From<TokenFormatArg> for gammity_config::model::TokenFormat {
    fn from(f: TokenFormatArg) -> Self {
        match f {
            TokenFormatArg::Gammity => Self::Gammity,
            TokenFormatArg::Md5SecretPathExpiry => Self::Md5SecretPathExpiry,
            TokenFormatArg::NginxSecureLinkMd5 => Self::NginxSecureLinkMd5,
            TokenFormatArg::FlussonicSha1 => Self::FlussonicSha1,
        }
    }
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum CollisionArg {
    /// Leave the existing object, do not add the imported one.
    Skip,
    /// Add the imported object under a new id (`-2`, `-3`, ...).
    Rename,
    /// Replace streams, adapters, softcams and EPG of the existing config.
    Replace,
}

impl From<CollisionArg> for gammity_import::MergeMode {
    fn from(c: CollisionArg) -> Self {
        match c {
            CollisionArg::Skip => Self::Skip,
            CollisionArg::Rename => Self::Rename,
            CollisionArg::Replace => Self::Replace,
        }
    }
}

fn parse_platform(s: &str) -> Result<gammity_import::Platform, String> {
    s.parse()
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
        Command::Import {
            platform,
            file,
            output,
            merge_into,
            on_collision,
            report,
            report_format,
        } => cli::import::run(&cli::import::Options {
            platform,
            input: file,
            output,
            merge_into,
            on_collision: on_collision.into(),
            report,
            report_format,
        }),
        Command::Token { command } => match command {
            TokenCommand::Create { name, role } => report(cli::token::create(&name, role.into())),
            TokenCommand::Sign {
                stream,
                ttl,
                ip,
                format,
                path,
            } => report(cli::token::sign(
                &stream,
                ttl,
                ip,
                format.into(),
                path.as_deref(),
            )),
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
