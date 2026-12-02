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
    Schema {
        /// Print the allow-list of the transcoder `extra_args` instead (the table the
        /// dashboard checks with: ui/src/lib/transcode/extra-args.json).
        #[arg(long)]
        extra_args: bool,
    },
    /// Hash a password for use in the configuration file.
    HashPassword,
    /// API tokens and signed play URLs.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Fix the account of a dashboard user that is locked out (edits the config file).
    User {
        #[command(subcommand)]
        command: UserCommand,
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
    /// The OCR models for DVB subtitles (not part of the binary).
    Models {
        #[command(subcommand)]
        command: ModelsCommand,
    },
    /// Check for, install or roll back a gammity release from GitHub (Linux builds).
    ///
    /// Every update is verified before anything is replaced: the minisign signature of
    /// SHA256SUMS (release key embedded in this binary, see packaging/minisign.pub, with the
    /// tag in its trusted comment), the SHA-256 of the tarball, and `<new binary> version`.
    /// The previous binary stays as `<path>.old`. With `--check` the exit code is 0 when up to
    /// date and 10 when an update is available.
    Update(UpdateArgs),
    /// Install, remove or inspect gammity as a systemd service (Linux, run as root).
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// The cluster this gammity belongs to.
    Cluster {
        #[command(subcommand)]
        command: ClusterCommand,
    },
    /// Read-only diagnostics of the host.
    Doctor {
        #[command(subcommand)]
        command: DoctorCommand,
    },
    /// TLS certificates of the HTTP listeners (Let's Encrypt with certbot). See docs/tls.md.
    Tls {
        #[command(subcommand)]
        command: TlsCommand,
    },
}

#[derive(Debug, Subcommand)]
enum TlsCommand {
    /// Get a Let's Encrypt certificate with certbot and point a listener at it (run as root).
    ///
    /// Checks DNS, runs `certbot certonly` (webroot challenge served by gammity on a listener
    /// on port 80, or certbot's standalone server when port 80 is free), installs a deploy hook
    /// that copies every renewal to `<data_dir>/tls/<domain>/` (mode 0600, owned by the service
    /// user) and points the listener at the copy. certbot's timer renews; gammity reloads the
    /// files on its own and alerts when a renewal is late.
    Letsencrypt {
        /// Configuration file of the running gammity.
        #[arg(short, long, value_name = "PATH", default_value = cli::service::DEFAULT_CONFIG)]
        config: PathBuf,
        /// Domain(s) of the certificate: `--domain a.example.com,b.example.com` (the first
        /// names the certificate).
        #[arg(long = "domain", value_name = "DOMAIN", required = true)]
        domains: Vec<String>,
        /// E-mail address of the Let's Encrypt account (expiry notices).
        #[arg(long, value_name = "EMAIL")]
        email: String,
        /// The listener (bind address) that gets the certificate; added when the config has
        /// none on this address. Default: the only listener with TLS, or the only one on 443.
        #[arg(long, value_name = "ADDR")]
        listener: Option<std::net::SocketAddr>,
        /// Use the Let's Encrypt staging CA (test certificates, not trusted by browsers).
        #[arg(long)]
        staging: bool,
        /// Use certbot's standalone server even when gammity serves port 80.
        #[arg(long)]
        standalone: bool,
        /// Without a gammity listener on port 80: add one (0.0.0.0:80, role `acme`) that
        /// serves only the challenge.
        #[arg(long)]
        create_http_listener: bool,
        /// certbot's live directory.
        #[arg(long, value_name = "DIR", default_value = cli::tls::LETSENCRYPT_LIVE, hide = true)]
        live_dir: PathBuf,
    },
    /// certbot's deploy hook: copy a new certificate into `<data_dir>/tls/<name>/`.
    DeployHook {
        /// Configuration file of the running gammity.
        #[arg(short, long, value_name = "PATH", default_value = cli::service::DEFAULT_CONFIG)]
        config: PathBuf,
        /// Directory name under `<data_dir>/tls/` (the certificate name).
        #[arg(long, value_name = "NAME")]
        name: String,
        /// The certificate's directory (default: `$RENEWED_LINEAGE`, set by certbot).
        #[arg(long, value_name = "DIR")]
        lineage: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum DoctorCommand {
    /// Check the host's network settings against what gammity's datapath wants.
    ///
    /// Reads /proc and /sys (and the qdiscs over rtnetlink); never changes anything and works
    /// without root (what cannot be read is reported as skipped). Every finding has a severity,
    /// the recommended value, the reason and the command that fixes it; see "Tuning guide" in
    /// docs/perf.md. Exit code 2 when a critical item fails (with `--strict` 1 for warnings), 1
    /// when the config file is invalid, else 0.
    Net {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Configuration file: with `settings.net.txtime` on, a missing fq qdisc is a warning
        /// instead of information.
        #[arg(short, long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// Exit with 1 when there are warnings (critical items always exit 2).
        #[arg(long)]
        strict: bool,
    },
    /// Check what Let's Encrypt needs: DNS of the domains against this host's addresses, port
    /// 80 and certbot. No network access beyond DNS and this host. Exit code 1 on a problem.
    Tls {
        /// Domain(s) to check: `--domain a.example.com,b.example.com`.
        #[arg(long = "domain", value_name = "DOMAIN", required = true)]
        domains: Vec<String>,
        /// Configuration file, for its listeners.
        #[arg(short, long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ClusterCommand {
    /// Show the nodes of the cluster as the running gammity sees them (its API).
    Status {
        /// Configuration file: its first listener with the api role is asked.
        #[arg(short, long, value_name = "PATH", conflicts_with = "url")]
        config: Option<PathBuf>,
        /// Base URL of the API instead (default: http://127.0.0.1:8000).
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// API token (any dashboard role) [env: GAMMITY_TOKEN]; create one with
        /// `gammity token create`.
        #[arg(long, value_name = "TOKEN", conflicts_with = "token_file")]
        token: Option<String>,
        /// Read the API token from this file (first line), for scripts such as a keepalived
        /// `vrrp_script` that should not carry the token in their own config.
        #[arg(long, value_name = "PATH")]
        token_file: Option<PathBuf>,
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
        /// Exit with the role of this node of a hot-standby pair instead (for keepalived's
        /// `vrrp_script`): 0 active, 3 passive, 4 undecided (deciding at start, or no
        /// `cluster.standby`), 1 when the API could not be asked.
        #[arg(long)]
        exit_code: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ServiceCommand {
    /// Install this binary as the systemd service `gammity`.
    ///
    /// Copies the running binary to --bin, creates the system user and the config directory,
    /// writes a starter config (and prints the generated admin password once) when --config does
    /// not exist, installs the systemd unit and the socket buffer sysctl file, then enables and
    /// (re)starts the service. Safe to run again: finished steps are reported as "already ...",
    /// and a re-run restarts the service so a new binary is picked up.
    Install(ServiceInstallArgs),
    /// Stop and remove the service. Config, data and the binary stay unless --purge is given.
    Uninstall {
        /// Also remove the config directory, /var/lib/gammity, /var/log/gammity, the sysctl
        /// file, the binary and the service user.
        #[arg(long)]
        purge: bool,
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
    },
    /// Show whether the service is enabled and active. Exit code 0 when active, 3 when not.
    Status,
}

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct ServiceInstallArgs {
    /// Configuration file of the service. Created with a starter config when missing.
    #[arg(long, value_name = "PATH", default_value = cli::service::DEFAULT_CONFIG)]
    config: PathBuf,
    /// Address of the dashboard/API listener in a newly created config.
    #[arg(long, value_name = "ADDR", default_value = cli::service::DEFAULT_LISTEN)]
    listen: std::net::SocketAddr,
    /// Where the binary is installed.
    #[arg(long, value_name = "PATH", default_value = cli::service::DEFAULT_BIN)]
    bin: PathBuf,
    /// System user the service runs as (created when missing).
    #[arg(long, value_name = "NAME", default_value = cli::service::DEFAULT_USER)]
    user: String,
    /// Enable the service but do not start it.
    #[arg(long)]
    no_start: bool,
    /// Do not write /etc/sysctl.d/90-gammity.conf (socket buffer limits).
    #[arg(long)]
    no_sysctl: bool,
    /// Replace an existing systemd unit that differs (the old one is saved as `.bak`).
    #[arg(long)]
    force: bool,
    /// Do not ask for confirmation.
    #[arg(short, long)]
    yes: bool,
    /// Do not install the update helper (gammity-update.path and gammity-update.service) that
    /// lets admins start an update from the API and the dashboard; removes it when present.
    #[arg(long)]
    no_api_update: bool,
}

#[derive(Debug, Subcommand)]
enum ModelsCommand {
    /// Download the OCR models (pinned versions, SHA-256 checked) into
    /// `<settings.data_dir>/models` of the config file, or into `--dir`.
    Fetch {
        /// The configuration file whose `settings.data_dir` holds the models.
        #[arg(short, long, value_name = "PATH", required_unless_present = "dir")]
        config: Option<PathBuf>,
        /// Store the models in this directory instead.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// Check that the OCR models are present and intact.
    Status {
        /// The configuration file whose `settings.data_dir` holds the models.
        #[arg(short, long, value_name = "PATH", required_unless_present = "dir")]
        config: Option<PathBuf>,
        /// Look in this directory instead.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
}

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
struct UpdateArgs {
    /// Only report whether a newer release exists (exit code 10 if so, 0 if not).
    #[arg(long, conflicts_with = "rollback")]
    check: bool,
    /// Put the previous binary (`<path>.old`) back.
    #[arg(long, conflicts_with_all = ["version", "pre"])]
    rollback: bool,
    /// Install (or check) this release instead of the latest, for example `v0.2.0`.
    #[arg(long, value_name = "vX.Y.Z")]
    version: Option<String>,
    /// Include pre-releases when looking for the latest release.
    #[arg(long)]
    pre: bool,
    /// Do not ask for confirmation.
    #[arg(short, long)]
    yes: bool,
    /// GitHub repository (`owner/name`) to take releases from [env: GAMMITY_UPDATE_REPO].
    /// Default: fullstackstudio-org/gammity.
    #[arg(long, value_name = "OWNER/NAME")]
    repo: Option<String>,
    /// GitHub API address, for testing against a fake server [env: GAMMITY_UPDATE_API_URL].
    #[arg(long, value_name = "URL", hide = true)]
    api_url: Option<String>,
    /// Restart the systemd unit `gammity` afterwards even when it was not detected. By default
    /// it is restarted when it is active and runs this binary.
    #[arg(long, conflicts_with = "no_restart")]
    restart: bool,
    /// Never restart the systemd unit.
    #[arg(long)]
    no_restart: bool,
    /// Install the release named in an update request written by the API (root only; run by
    /// gammity-update.service). Only the version in the file is used; the file must belong to
    /// root or --request-user and must not be writable by others.
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = ["check", "rollback", "version", "pre", "repo", "api_url", "restart", "no_restart"]
    )]
    from_request: Option<PathBuf>,
    /// The service user that may own the request file.
    #[arg(
        long,
        value_name = "NAME",
        default_value = "gammity",
        requires = "from_request"
    )]
    request_user: String,
    /// Config file of the service; its api listener is asked for `/api/v1/health` after the
    /// restart (default: http://127.0.0.1:8000).
    #[arg(short, long, value_name = "PATH", requires = "from_request")]
    config: Option<PathBuf>,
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
}

#[derive(Debug, Subcommand)]
enum UserCommand {
    /// Give the user a new random password (printed once) that must be changed at the next
    /// login.
    ResetPassword {
        /// The user name.
        name: String,
        /// Path to the JSON configuration file.
        #[arg(short, long, value_name = "PATH")]
        config: PathBuf,
    },
    /// Turn off the two-factor authentication of the user (lost phone and recovery codes).
    #[command(name = "reset-2fa")]
    Reset2fa {
        /// The user name.
        name: String,
        /// Path to the JSON configuration file.
        #[arg(short, long, value_name = "PATH")]
        config: PathBuf,
    },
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
        } => {
            limit_ocr_threads(&config);
            keep_cuda_kernels(&config);
            report(gammity::run::run(&config, read_only_config))
        }
        Command::Models { command } => match command {
            ModelsCommand::Fetch { config, dir } => {
                report(cli::models::fetch(config.as_deref(), dir.as_deref()))
            }
            ModelsCommand::Status { config, dir } => {
                report(cli::models::status(config.as_deref(), dir.as_deref()))
            }
        },
        Command::Check { path, verbose } => cli::check::run(&path, verbose),
        Command::Schema { extra_args } => report(cli::schema::run(extra_args).map_err(Into::into)),
        Command::HashPassword => report(cli::hash_password::run()),
        Command::Init { path } => report(cli::init::run(&path)),
        Command::Update(UpdateArgs {
            from_request: Some(request),
            request_user,
            config,
            ..
        }) => cli::update_helper::run(&cli::update_helper::Options {
            request,
            user: request_user,
            config,
        }),
        Command::Update(args) => cli::update::run(&cli::update::Options {
            check: args.check,
            rollback: args.rollback,
            version: args.version,
            pre: args.pre,
            yes: args.yes,
            repo: args.repo,
            api_url: args.api_url,
            restart: args.restart,
            no_restart: args.no_restart,
        }),
        Command::Service { command } => match command {
            ServiceCommand::Install(args) => {
                report(cli::service::install(&cli::service::InstallOptions {
                    config: args.config,
                    listen: args.listen,
                    bin: args.bin,
                    user: args.user,
                    no_start: args.no_start,
                    no_sysctl: args.no_sysctl,
                    force: args.force,
                    yes: args.yes,
                    no_api_update: args.no_api_update,
                }))
            }
            ServiceCommand::Uninstall { purge, yes } => {
                report(cli::service::uninstall(cli::service::UninstallOptions {
                    purge,
                    yes,
                }))
            }
            ServiceCommand::Status => cli::service::status(),
        },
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
        Command::Doctor { command } => match command {
            DoctorCommand::Net {
                json,
                config,
                strict,
            } => cli::doctor::run_net(&cli::doctor::NetOptions {
                json,
                config: config.as_deref(),
                strict,
            }),
            DoctorCommand::Tls { domains, config } => {
                cli::tls::doctor(&cli::tls::DoctorOptions { domains, config })
            }
        },
        Command::Tls { command } => match command {
            TlsCommand::Letsencrypt {
                config,
                domains,
                email,
                listener,
                staging,
                standalone,
                create_http_listener,
                live_dir,
            } => report(cli::tls::letsencrypt(&cli::tls::LetsEncryptOptions {
                config,
                domains,
                email,
                listener,
                staging,
                standalone,
                create_http_listener,
                live_dir,
            })),
            TlsCommand::DeployHook {
                config,
                name,
                lineage,
            } => report(cli::tls::deploy_hook(&cli::tls::DeployHookOptions {
                config,
                name,
                lineage,
            })),
        },
        Command::Cluster { command } => match command {
            ClusterCommand::Status {
                config,
                url,
                token,
                token_file,
                json,
                exit_code,
            } => {
                let token = match token_file {
                    Some(path) => match cli::cluster::read_token_file(&path) {
                        Ok(t) => Some(t),
                        Err(e) => {
                            eprintln!("error: {e}");
                            return ExitCode::from(1);
                        }
                    },
                    None => token.or_else(|| std::env::var("GAMMITY_TOKEN").ok()),
                };
                cli::cluster::status(&cli::cluster::StatusOptions {
                    config,
                    url,
                    token,
                    json,
                    exit_code,
                })
            }
        },
        Command::Token { command } => match command {
            TokenCommand::Create { name, role } => report(cli::token::create(&name, role.into())),
        },
        Command::User { command } => match command {
            UserCommand::ResetPassword { name, config } => {
                report(cli::user::reset_password(&config, &name))
            }
            UserCommand::Reset2fa { name, config } => report(cli::user::reset_2fa(&config, &name)),
        },
    }
}

/// Sizes the thread pool of the OCR inference runtime (rten) to
/// `settings.subtitles.ocr_threads`, so OCR never uses more cores than configured. rten reads
/// `RTEN_NUM_THREADS` once, when it first runs a model; an explicit environment value wins.
/// The config is only peeked at here (a broken file is reported later by `run`).
#[allow(unsafe_code)] // `set_var` is unsafe because other threads may read the environment.
fn limit_ocr_threads(config: &std::path::Path) {
    if std::env::var_os("RTEN_NUM_THREADS").is_some() {
        return;
    }
    let threads = std::fs::read_to_string(config)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.pointer("/settings/subtitles/ocr_threads")?.as_u64())
        .unwrap_or(1)
        .clamp(1, 64);
    // SAFETY: called first thing in `main`, before the tokio runtime, the logger or any
    // other thread exists, so nothing can read the environment concurrently.
    unsafe { std::env::set_var("RTEN_NUM_THREADS", threads.to_string()) };
}

/// Gives the CUDA driver a kernel cache below the data directory (`CUDA_CACHE_PATH`), for every
/// ffmpeg that gammity starts. The CUDA filters of ffmpeg (`scale_cuda`, `bwdif_cuda`, ...)
/// carry PTX that the driver compiles for the GPU each time a filter instance loads it, unless
/// the result is in the cache. The driver's default cache is `$HOME/.nv/ComputeCache`, and a
/// systemd service without `User=` has no `HOME`: without a cache every filter instance of a
/// worker compiles again (a three-rendition ladder took more than 30 s to start on a GTX 1080
/// Ti, and its start was taken for a stall), and the probe's filter tests time out. An
/// explicit environment value wins. The config is only peeked at here (a broken file is
/// reported later by `run`).
#[allow(unsafe_code)] // `set_var` is unsafe because other threads may read the environment.
fn keep_cuda_kernels(config: &std::path::Path) {
    if std::env::var_os("CUDA_CACHE_PATH").is_some() {
        return;
    }
    let data_dir = std::fs::read_to_string(config)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.pointer("/settings/data_dir")?.as_str().map(str::to_owned));
    let dir = cuda_cache_dir(config, data_dir.as_deref());
    // SAFETY: called first thing in `main` (after `limit_ocr_threads`, which is the same),
    // before the tokio runtime, the logger or any other thread exists, so nothing can read the
    // environment concurrently.
    unsafe { std::env::set_var("CUDA_CACHE_PATH", dir) };
}

/// `<data_dir>/cache/cuda`, with the data directory resolved as `gammity_config::data_dir`
/// does (relative to the config file, `data` by default), made absolute: ffmpeg may run in
/// another directory.
fn cuda_cache_dir(config: &std::path::Path, data_dir: Option<&str>) -> std::path::PathBuf {
    use std::path::{Path, PathBuf};
    let base = config
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let data = match data_dir {
        Some(dir) if Path::new(dir).is_absolute() => PathBuf::from(dir),
        Some(dir) => base.join(dir),
        None => base.join("data"),
    };
    let dir = data.join("cache").join("cuda");
    std::path::absolute(&dir).unwrap_or(dir)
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

#[cfg(test)]
mod cuda_cache_tests {
    use std::path::{Path, PathBuf};

    use super::cuda_cache_dir;

    #[test]
    fn the_cuda_cache_lives_below_the_data_directory() {
        let config = Path::new("/etc/gammity/gammity.json");
        assert_eq!(
            cuda_cache_dir(config, None),
            PathBuf::from("/etc/gammity/data/cache/cuda")
        );
        assert_eq!(
            cuda_cache_dir(config, Some("state")),
            PathBuf::from("/etc/gammity/state/cache/cuda")
        );
        assert_eq!(
            cuda_cache_dir(config, Some("/var/lib/gammity")),
            PathBuf::from("/var/lib/gammity/cache/cuda")
        );
        // A relative config path gives an absolute directory.
        assert!(cuda_cache_dir(Path::new("gammity.json"), None).is_absolute());
    }
}
