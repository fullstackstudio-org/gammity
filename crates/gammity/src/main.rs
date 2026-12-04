//! gammity: the open-source TV headend.

mod cli;
mod rlimit;

use std::{path::PathBuf, process::ExitCode};

use anyhow::Result;
use clap::{Parser, Subcommand};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, Parser)]
#[command(
    name = "gammity",
    about = "The open-source TV headend",
    long_about = "The open-source TV headend.\n\nBring channels in from DVB and IP, clean, transcode and record them, and deliver every one over the protocol each viewer needs.",
    disable_version_flag = true,
    arg_required_else_help = true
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
    ///
    /// Prints the verdict (valid or not, streams, warnings) and every finding by its path in
    /// the file, with a link to the docs page of its section. Exit code 0 when the file is
    /// usable (warnings allowed), 1 when it is not.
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
    /// Change the configuration file in a checked way.
    ///
    /// Commands that rewrite parts of the configuration file; each prints what it would
    /// change and only writes with `--write`.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Hash a password for use in the configuration file.
    HashPassword,
    /// Create API tokens; sign viewer tokens and manage their keys.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Unlock a dashboard user (edits the config file).
    ///
    /// For a user who is locked out: a new password, or no more two-factor authentication.
    /// Run it on the server itself, as root or as the service user.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
    /// Convert another restreamer's config (Cesbo Astra) to gammity.
    ///
    /// Prints the config (canonical JSON) on stdout or to `-o`, and a report of what could
    /// not be converted on stderr. Exit code 0: converted; 2: converted, but some items are
    /// unsupported (see the report); 1: the input could not be read.
    Import {
        /// Source platform: `astra`.
        #[arg(value_name = "PLATFORM", value_parser = platform_parser())]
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
    /// Print the version, commit and build date.
    Version {
        /// Also print the commit, build date and target when the output is not a terminal
        /// (a terminal always gets them).
        #[arg(short, long)]
        verbose: bool,
    },
    /// Download the text-recognition models for DVB subtitles (optional).
    ///
    /// Download the text-recognition models gammity needs to turn DVB picture subtitles into
    /// text subtitles (WebVTT for HLS and DASH). Only needed if you use that.
    ///
    /// Without `-c` and `--dir` gammity finds the config itself (the one of the systemd unit,
    /// else /etc/gammity/gammity.json) and says which directory it uses.
    #[command(
        visible_alias = "ocr",
        subcommand_required = true,
        arg_required_else_help = true
    )]
    Models {
        #[command(subcommand)]
        command: ModelsCommand,
    },
    /// Update gammity to the latest release, or roll back.
    ///
    /// Check for, install or roll back a gammity release from GitHub (Linux builds).
    ///
    /// Every update is verified before anything is replaced: the minisign signature of
    /// SHA256SUMS (release key embedded in this binary, see packaging/minisign.pub, with the
    /// tag in its trusted comment), the SHA-256 of the tarball, and `<new binary> version`.
    /// The previous binary stays as `<path>.old`. With `--check` the exit code is 0 when up to
    /// date and 10 when an update is available.
    Update(UpdateArgs),
    /// Show whether gammity runs, and what it serves.
    ///
    /// The systemd unit, version, listeners, streams and traffic.
    Status {
        /// The configuration file (default: the one the systemd unit uses).
        #[arg(short, long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// API address instead of the one in the config, for example `http://127.0.0.1:8000`.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// API token (any dashboard role) for streams, clients and bit rates
        /// [env: GAMMITY_TOKEN].
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Restart the service and wait until it is healthy.
    ///
    /// Restarts the gammity systemd unit (run as root).
    Restart,
    /// Re-read the config file without restarting.
    ///
    /// Makes the running gammity re-read its config file (SIGHUP) and waits until it is
    /// healthy (run as root). Enough for config changes; a restart is not needed.
    Reload,
    /// Install gammity as a systemd service.
    ///
    /// Install, remove or inspect gammity as a systemd service (Linux, run as root).
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Show the cluster this gammity belongs to.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Cluster {
        #[command(subcommand)]
        command: ClusterCommand,
    },
    /// Check the host: network settings, Let's Encrypt readiness.
    ///
    /// Read-only diagnostics; nothing is changed.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Doctor {
        #[command(subcommand)]
        command: DoctorCommand,
    },
    /// Record what a stream receives or sends.
    ///
    /// Packet captures of a running gammity: start one on an input or an output of a stream,
    /// list the captures, download one as a pcap file (Wireshark, tcpdump, TSDuck) or a plain
    /// .ts file. Needs the API token of an operator.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Capture {
        #[command(subcommand)]
        command: CaptureCommand,
    },
    /// Repair and retime transport stream files.
    ///
    /// Offline tools for TS files: fix continuity counters and broken packets, resync to
    /// 188-byte packets (also from 192 and 204-byte input), shift PCR, PTS and DTS. They
    /// read one file and write another; the input is never changed.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Ts {
        #[command(subcommand)]
        command: TsCommand,
    },
    /// Get and renew Let's Encrypt certificates.
    ///
    /// TLS certificates of the HTTP listeners (Let's Encrypt with certbot). See docs/tls.md.
    #[command(subcommand_required = true, arg_required_else_help = true)]
    Tls {
        #[command(subcommand)]
        command: TlsCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Write the other servers of a config as `nodes`.
    ///
    /// Moves the entries of `link.upstreams`, `link.peers`, `cluster.nodes` and `ui.servers`
    /// into `nodes[]` (relations `upstream`, `downstream`, `neighbor` and `managed`), and
    /// turns a mirror rule that is the only one of its upstream into the `take` of that
    /// upstream. Prints what would change as a unified diff, with secrets hidden; with
    /// `--write` the file is replaced atomically and the old one is kept as `<name>.bak`.
    /// Gammity checks that the converted config resolves to exactly the same servers before
    /// it writes. What stays where it is is listed with the reason. Exit code 0: converted or
    /// nothing to convert; 1: not possible.
    ConvertNodes {
        /// The configuration file (default: the one the systemd unit uses).
        #[arg(short, long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// Write the converted file; the current one is kept as `<name>.bak`.
        #[arg(long)]
        write: bool,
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

/// Where the running gammity is, for the commands that ask its API.
#[derive(Debug, clap::Args)]
struct ApiArgs {
    /// Configuration file: its first listener with the api role is asked.
    #[arg(short, long, value_name = "PATH", conflicts_with = "url")]
    config: Option<PathBuf>,
    /// Base URL of the API instead (default: http://127.0.0.1:8000).
    #[arg(long, value_name = "URL")]
    url: Option<String>,
    /// API token of an operator [env: GAMMITY_TOKEN]; create one with `gammity token create`.
    #[arg(long, value_name = "TOKEN")]
    token: Option<String>,
}

impl ApiArgs {
    fn resolve(self) -> Result<cli::capture::Api, String> {
        cli::capture::Api::resolve(self.config.as_deref(), self.url, self.token)
    }
}

/// The file format of a capture.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum CaptureFormatArg {
    /// A pcap file: the real UDP datagrams, or the TS in synthetic UDP/IP.
    Pcap,
    /// The transport stream bytes only.
    Ts,
}

#[derive(Debug, Subcommand)]
enum CaptureCommand {
    /// Start a capture of an input or an output of a stream.
    ///
    /// Records for --seconds (default 30, at most 600) or until --max-mb (default 128) is
    /// reached. A UDP input or output gives the real datagrams with their timestamps; every
    /// other protocol gives the TS as gammity sees it in synthetic UDP/IP datagrams, which
    /// Wireshark and TSDuck read. Without --wait it returns at once; with -o it waits and
    /// downloads the file.
    Start {
        /// The stream.
        stream: String,
        /// Capture this input (what gammity receives).
        #[arg(
            long,
            value_name = "ID",
            conflicts_with = "output_id",
            required_unless_present = "output_id"
        )]
        input: Option<String>,
        /// Capture this output (what gammity sends).
        #[arg(long = "output", value_name = "ID")]
        output_id: Option<String>,
        /// File format.
        #[arg(long, value_enum, default_value = "pcap")]
        format: CaptureFormatArg,
        /// How long to record, 1 to 600 seconds.
        #[arg(long, value_name = "SECONDS")]
        seconds: Option<u32>,
        /// Size limit in MiB, 1 to 1024.
        #[arg(long, value_name = "MIB")]
        max_mb: Option<u32>,
        /// Wait until the capture is over and print the result.
        #[arg(long)]
        wait: bool,
        /// Wait, then download the capture to this file.
        #[arg(short, long, value_name = "FILE")]
        output_file: Option<PathBuf>,
        /// Overwrite the file of -o when it exists.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        api: ApiArgs,
    },
    /// List the captures of this server.
    List {
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        api: ApiArgs,
    },
    /// Download a capture.
    Download {
        /// The id of the capture (see `capture list`).
        id: String,
        /// The file to write.
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,
        /// Overwrite the file when it exists.
        #[arg(short, long)]
        force: bool,
        #[command(flatten)]
        api: ApiArgs,
    },
    /// Stop a running capture; the file keeps what was recorded.
    Stop {
        /// The id of the capture.
        id: String,
        #[command(flatten)]
        api: ApiArgs,
    },
    /// Delete a capture and its file.
    Delete {
        /// The id of the capture.
        id: String,
        #[command(flatten)]
        api: ApiArgs,
    },
}

/// The files of a `gammity ts` command.
#[derive(Debug, clap::Args)]
struct TsFiles {
    /// The transport stream file to read.
    input: PathBuf,
    /// The file to write (it must not exist yet, unless `--force`).
    output: PathBuf,
    /// Overwrite the output file when it exists.
    #[arg(short, long)]
    force: bool,
}

impl From<TsFiles> for cli::ts::Files {
    fn from(f: TsFiles) -> Self {
        Self {
            input: f.input,
            output: f.output,
            force: f.force,
        }
    }
}

#[derive(Debug, Subcommand)]
enum TsCommand {
    /// Repair continuity counters and drop broken packets.
    ///
    /// Makes the continuity counter of every PID count on, drops packets without a sync byte,
    /// with the error flag, with a reserved or too long adaptation field, and exact duplicates
    /// of the packet before. Packets are found by their sync bytes first, as `resync` does.
    Fix {
        #[command(flatten)]
        files: TsFiles,
    },
    /// Cut a file into whole 188-byte packets again.
    ///
    /// Finds the packet size itself (188, 192 with a 4-byte time stamp as in .m2ts, or 204
    /// with 16 bytes of parity) and skips damaged stretches.
    Resync {
        #[command(flatten)]
        files: TsFiles,
        /// The packet size of the input instead of detecting it.
        #[arg(long, value_name = "BYTES", value_parser = clap::value_parser!(u16).range(188..=204))]
        packet_size: Option<u16>,
    },
    /// Shift PCR, PTS and DTS by a fixed time.
    ///
    /// Give `--offset` (added to every timestamp) or `--start` (the first timestamp of the
    /// file becomes this). A time is seconds (`10`, `-2.5`), milliseconds (`500ms`) or
    /// `hh:mm:ss`.
    Retime {
        #[command(flatten)]
        files: TsFiles,
        /// Add this time to every timestamp (negative: earlier).
        #[arg(
            long,
            value_name = "TIME",
            allow_hyphen_values = true,
            conflicts_with = "start",
            required_unless_present = "start"
        )]
        offset: Option<String>,
        /// Make the first timestamp of the file this time.
        #[arg(long, value_name = "TIME", allow_hyphen_values = true)]
        start: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum DoctorCommand {
    /// Check the host's network settings against what gammity wants.
    ///
    /// Compares them with what gammity's datapath wants. Reads /proc and /sys (and the qdiscs over rtnetlink); never changes anything and works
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
    /// Check what Let's Encrypt needs.
    ///
    /// DNS of the domains against this host's addresses, port 80 and certbot. No network
    /// access beyond DNS and this host. Exit code 1 on a problem.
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
    /// Download the models (pinned versions, SHA-256 checked).
    ///
    /// They go into `<settings.data_dir>/models` of the config file, or into `--dir`. Files
    /// that are already there and intact are left alone.
    Fetch {
        /// The configuration file whose `settings.data_dir` holds the models (default: the
        /// one of the systemd unit, else /etc/gammity/gammity.json).
        #[arg(short, long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// Store the models in this directory instead.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// Check that the models are present and intact, and whether any stream needs them.
    Status {
        /// The configuration file whose `settings.data_dir` holds the models (default: the
        /// one of the systemd unit, else /etc/gammity/gammity.json).
        #[arg(short, long, value_name = "PATH")]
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
    /// Sign a viewer token with a signed access backend of the config (prints the token).
    Sign {
        /// Path to the JSON configuration file.
        #[arg(short, long, value_name = "PATH")]
        config: PathBuf,
        /// The signed backend (default: the only one in the config).
        #[arg(long, value_name = "ID")]
        backend: Option<String>,
        /// The viewer id (`sub`), for example the user id of your CMS.
        #[arg(long)]
        viewer: Option<String>,
        /// A stream the token opens (repeat it; `*` for all, `sport-*` for a prefix). Without
        /// it: every stream of the policy.
        #[arg(long = "stream", value_name = "ID")]
        streams: Vec<String>,
        /// Lifetime in seconds.
        #[arg(long, default_value_t = 3600)]
        ttl: u64,
        /// Bind the token to this client address, network or range.
        #[arg(long)]
        ip: Option<String>,
        /// Most streams the viewer may watch at once.
        #[arg(long)]
        max_streams: Option<u32>,
        /// Bind the token to one play session: the first client that plays it keeps it.
        #[arg(long)]
        bind_session: bool,
        /// Token id for revocation (default: random).
        #[arg(long)]
        jti: Option<String>,
    },
    /// Generate a key for a signed access backend (prints a `keys` entry).
    Keygen {
        /// The algorithm.
        #[arg(long, value_enum, default_value = "hs256")]
        alg: AlgArg,
        /// The key id (default: k<YYYYMMDD>).
        #[arg(long)]
        kid: Option<String>,
    },
    /// Rotate the keys of a signed access backend in the config file: a new key signs, the
    /// old ones keep checking tokens for the overlap.
    Rotate {
        /// Path to the JSON configuration file.
        #[arg(short, long, value_name = "PATH")]
        config: PathBuf,
        /// The signed backend (default: the only one in the config).
        #[arg(long, value_name = "ID")]
        backend: Option<String>,
        /// The algorithm of the new key (default: that of the current key).
        #[arg(long, value_enum)]
        alg: Option<AlgArg>,
        /// Seconds the previous keys keep checking tokens (at least the lifetime of your
        /// tokens).
        #[arg(long, default_value_t = 86_400)]
        overlap: u64,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum AlgArg {
    /// HMAC-SHA256 with a shared secret (JWT HS256).
    Hs256,
    /// Ed25519 signatures (JWT EdDSA).
    Ed25519,
}

impl From<AlgArg> for gammity_config::model::SigningAlg {
    fn from(a: AlgArg) -> Self {
        match a {
            AlgArg::Hs256 => Self::Hs256,
            AlgArg::Ed25519 => Self::Ed25519,
        }
    }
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

/// The platforms `gammity import` knows, listed in `--help` and in the error of a wrong value.
fn platform_parser() -> impl clap::builder::TypedValueParser<Value = gammity_import::Platform> {
    use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
    PossibleValuesParser::new([PossibleValue::new("astra").help("Cesbo Astra .conf / .json")])
        .map(|s| s.parse().unwrap_or(gammity_import::Platform::Astra))
}

/// What `gammity models --help` says, in plain words.
const MODELS_ABOUT: &str = "Download the text-recognition models gammity needs to turn DVB picture subtitles into text subtitles (WebVTT for HLS/DASH). Only needed if you use that.\n\nWithout -c and --dir gammity finds the config itself (the one of the systemd unit, else /etc/gammity/gammity.json) and says which directory it uses.";

/// The commands by what people use them for, in the order of the top-level help.
const GROUPS: &[(&str, &[&str])] = &[
    ("Run", &["run", "init"]),
    (
        "Configure",
        &[
            "check",
            "config",
            "schema",
            "import",
            "hash-password",
            "token",
            "user",
            "tls",
            "models",
        ],
    ),
    (
        "Operate",
        &["status", "restart", "reload", "cluster", "capture"],
    ),
    ("Diagnose", &["doctor", "version"]),
    ("Tools", &["ts"]),
    ("Install and update", &["service", "update"]),
];

/// Examples under the help of a command (and after an error in its arguments), by the words of
/// the command.
const EXAMPLES: &[(&str, &str)] = &[
    ("run", "gammity run -c /etc/gammity/gammity.json"),
    ("init", "gammity init gammity.json"),
    (
        "check",
        "gammity check /etc/gammity/gammity.json\n  gammity check gammity.json --verbose",
    ),
    (
        "config convert-nodes",
        "gammity config convert-nodes -c /etc/gammity/gammity.json\n  gammity config convert-nodes -c /etc/gammity/gammity.json --write",
    ),
    ("schema", "gammity schema > gammity.schema.json"),
    ("hash-password", "gammity hash-password"),
    (
        "import",
        "gammity import astra /etc/astra/astra.conf > gammity.json",
    ),
    (
        "token create",
        "gammity token create --name ci --role operator",
    ),
    (
        "token sign",
        "gammity token sign -c /etc/gammity/gammity.json --viewer user42 --stream news --ttl 3600 --max-streams 1",
    ),
    ("token keygen", "gammity token keygen --alg ed25519"),
    (
        "token rotate",
        "sudo gammity token rotate -c /etc/gammity/gammity.json --overlap 86400",
    ),
    (
        "user",
        "sudo gammity user reset-password admin -c /etc/gammity/gammity.json",
    ),
    (
        "tls letsencrypt",
        "sudo gammity tls letsencrypt --domain tv.example.com --email you@example.com",
    ),
    (
        "doctor net",
        "gammity doctor net\n  gammity doctor net -c /etc/gammity/gammity.json --strict",
    ),
    ("doctor tls", "gammity doctor tls --domain tv.example.com"),
    (
        "models",
        "gammity models status\n  sudo gammity models fetch\n  gammity models fetch --dir /var/lib/gammity/models",
    ),
    (
        "update",
        "gammity update --check\n  sudo gammity update\n  sudo gammity update --rollback",
    ),
    (
        "capture start",
        "gammity capture start news --input udp --seconds 30 -o news.pcap\n  gammity capture start news --output srt --format ts --wait",
    ),
    ("capture list", "gammity capture list"),
    (
        "capture download",
        "gammity capture download news-input-udp-20261203T101500Z -o news.pcap",
    ),
    ("ts fix", "gammity ts fix broken.ts fixed.ts"),
    (
        "ts resync",
        "gammity ts resync recording.m2ts recording.ts\n  gammity ts resync --packet-size 204 asi.bin asi.ts",
    ),
    (
        "ts retime",
        "gammity ts retime in.ts out.ts --offset 10\n  gammity ts retime in.ts out.ts --start 0:00:00",
    ),
    ("status", "gammity status\n  gammity status --json"),
    ("restart", "sudo gammity restart"),
    ("reload", "sudo gammity reload"),
    ("service install", "sudo gammity service install"),
    (
        "cluster status",
        "gammity cluster status -c /etc/gammity/gammity.json",
    ),
];

/// The docs page of a command, by the words of the command.
const PAGES: &[(&str, &str)] = &[
    ("run", gammity::docs::QUICK_START),
    ("init", gammity::docs::QUICK_START),
    ("check", gammity::docs::CHECK),
    ("config", gammity::docs::CONVERT_NODES),
    ("schema", gammity::docs::CONFIG),
    ("import", gammity::docs::IMPORT),
    ("token", gammity::docs::API_AUTH),
    ("token sign", gammity::docs::VIEWER_TOKENS),
    ("token keygen", gammity::docs::VIEWER_TOKENS),
    ("token rotate", gammity::docs::VIEWER_TOKENS),
    ("user", gammity::docs::USERS),
    ("tls", gammity::docs::TLS),
    ("tls letsencrypt", gammity::docs::LETSENCRYPT),
    ("models", gammity::docs::OCR),
    ("update", gammity::docs::UPDATE),
    ("status", gammity::docs::SERVICE),
    ("restart", gammity::docs::SERVICE),
    ("reload", gammity::docs::RELOAD),
    ("service", gammity::docs::SERVICE),
    ("cluster", gammity::docs::CLUSTER),
    ("ts", gammity::docs::TS_TOOLS),
    ("capture", gammity::docs::PACKET_CAPTURE),
    ("doctor", gammity::docs::DOCTOR),
    ("doctor net", gammity::docs::DOCTOR_NET),
    ("doctor tls", gammity::docs::DOCTOR_TLS),
    ("version", gammity::docs::CLI),
];

/// The entry for the longest prefix of `path` (`doctor net` finds `doctor net`, `models fetch`
/// finds `models`).
fn lookup<'a>(table: &'a [(&str, &str)], path: &str) -> Option<&'a str> {
    let mut words: Vec<&str> = path.split(' ').filter(|w| !w.is_empty()).collect();
    while !words.is_empty() {
        let key = words.join(" ");
        if let Some((_, v)) = table.iter().find(|(k, _)| *k == key) {
            return Some(v);
        }
        words.pop();
    }
    None
}

/// "Examples:" with the lines of `example` indented, and the docs line.
fn help_footer(style: gammity::term::Style, path: &str) -> Option<String> {
    use gammity::docs;
    let mut out = String::new();
    if let Some(example) = lookup(EXAMPLES, path) {
        let label = if example.contains('\n') {
            "Examples"
        } else {
            "Example"
        };
        out.push_str(&format!("{label}:\n  {example}\n"));
    }
    if let Some(page) = lookup(PAGES, path) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&docs::line(style, page));
    }
    (!out.is_empty()).then_some(out)
}

/// Examples and the docs link under the help of every command that has them.
fn decorate(cmd: clap::Command, path: &str, style: gammity::term::Style) -> clap::Command {
    let names: Vec<String> = cmd
        .get_subcommands()
        .map(|c| c.get_name().to_owned())
        .collect();
    let mut cmd = cmd;
    for name in names {
        let sub = if path.is_empty() {
            name.clone()
        } else {
            format!("{path} {name}")
        };
        cmd = cmd.mut_subcommand(name, |c| decorate(c, &sub, style));
    }
    if path == "models" {
        cmd = cmd.about(MODELS_ABOUT).long_about(MODELS_ABOUT);
    }
    match help_footer(style, path) {
        Some(footer) if !path.is_empty() => cmd.after_help(footer),
        _ => cmd,
    }
}

/// The commands of the top-level help by group, with their one-line descriptions.
fn overview(style: gammity::term::Style, cmd: &clap::Command) -> String {
    let about = |name: &str| {
        cmd.get_subcommands()
            .find(|c| c.get_name() == name)
            .and_then(|c| c.get_about())
            .map(|a| a.to_string())
            .unwrap_or_default()
    };
    let width = GROUPS
        .iter()
        .flat_map(|(_, names)| names.iter())
        .map(|n| n.len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (group, names) in GROUPS {
        out.push_str(&format!("{}\n", style.bold(group)));
        for name in *names {
            out.push_str(&format!(
                "  {name:<width$}  {}\n",
                about(name).trim_end_matches('.')
            ));
        }
        out.push('\n');
    }
    out.push_str(
        "Run `gammity <command> --help` for the details, options and examples of a command.",
    );
    out
}

/// The command line: the grouped help, and examples with a docs link under each command.
fn command() -> clap::Command {
    use clap::CommandFactory;
    use gammity::{docs, term::Style};
    let style = Style::detect();
    let base = Cli::command();
    let groups = overview(style, &base);
    decorate(base, "", style)
        .help_template("{about-with-newline}\n{usage-heading} {usage}\n\n{before-help}Options:\n{options}{after-help}")
        .before_help(groups)
        .after_help(format!(
            "{}\n  gammity init gammity.json\n  gammity run -c gammity.json\n\n{}\n{}",
            style.bold("Get started"),
            docs::line(style, docs::HOME),
            docs::line(style, docs::QUICK_START).replacen("Docs:", "Quick start:", 1)
        ))
}

/// The command a command line names: its words up to the first one that is not a command.
fn command_path(root: &clap::Command, args: &[String]) -> String {
    let mut cmd = root;
    let mut path = Vec::new();
    for arg in args.iter().skip(1) {
        if arg.starts_with('-') {
            continue;
        }
        match cmd.find_subcommand(arg) {
            Some(sub) => {
                path.push(sub.get_name().to_owned());
                cmd = sub;
            }
            None => break,
        }
    }
    path.join(" ")
}

/// Parses the command line; a mistake gets the usage of the command, an example and the docs.
fn parse() -> Cli {
    use clap::FromArgMatches;
    let root = command();
    let args: Vec<String> = std::env::args().collect();
    let matches = match root.clone().try_get_matches() {
        Ok(m) => m,
        Err(e) => {
            let code = e.exit_code();
            let _ = e.print();
            // The help that comes with a missing subcommand has its footer already.
            let shows_help =
                e.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand;
            if e.use_stderr() && !shows_help {
                let path = command_path(&root, &args);
                if let Some(footer) = help_footer(gammity::term::Style::detect_stderr(), &path) {
                    eprintln!("\n{footer}");
                }
            }
            std::process::exit(code);
        }
    };
    Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit())
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum RoleArg {
    /// Full access.
    Admin,
    /// Read access and stream actions (restart, switch input, close sessions); no config changes.
    Operator,
    /// Read-only access; secrets are hidden.
    Observer,
    /// Stream delivery only (play routes that require a user); no API.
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
    let cli = parse();
    match cli.command {
        Command::Version { verbose } => {
            let style = gammity::term::Style::detect();
            print!(
                "{}",
                gammity::build_info::render(
                    style,
                    &gammity::build_info::Info::current(),
                    verbose || style.fancy
                )
            );
            ExitCode::SUCCESS
        }
        Command::Run {
            config,
            read_only_config,
        } => {
            // Raise first (no thread yet); the log line waits for the logger that `run` builds.
            let rlimit_outcome = rlimit::raise();
            limit_ocr_threads(&config);
            keep_cuda_kernels(&config);
            rlimit::log_when_ready(rlimit_outcome);
            report(gammity::run::run(&config, read_only_config))
        }
        Command::Models { command } => match command {
            ModelsCommand::Fetch { config, dir } => {
                report(cli::models::fetch(config.as_deref(), dir.as_deref()))
            }
            ModelsCommand::Status { config, dir } => {
                match cli::models::status(config.as_deref(), dir.as_deref()) {
                    Ok(code) => code,
                    Err(err) => report(Err(err)),
                }
            }
        },
        Command::Check { path, verbose } => cli::check::run(&path, verbose),
        Command::Config { command } => match command {
            ConfigCommand::ConvertNodes { config, write } => {
                cli::convert_nodes::run(&cli::convert_nodes::Options { config, write })
            }
        },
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
        Command::Status {
            config,
            url,
            token,
            json,
        } => cli::ctl::status(&cli::ctl::StatusOptions {
            config,
            url,
            token: token.or_else(|| std::env::var("GAMMITY_TOKEN").ok()),
            json,
        }),
        Command::Restart => cli::ctl::restart(),
        Command::Reload => cli::ctl::reload(),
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
        Command::Capture { command } => {
            let resolved = |api: ApiArgs| match api.resolve() {
                Ok(a) => Ok(a),
                Err(e) => {
                    eprintln!("error: {e}");
                    Err(ExitCode::from(1))
                }
            };
            match command {
                CaptureCommand::Start {
                    stream,
                    input,
                    output_id,
                    format,
                    seconds,
                    max_mb,
                    wait,
                    output_file,
                    force,
                    api,
                } => {
                    let api = match resolved(api) {
                        Ok(a) => a,
                        Err(code) => return code,
                    };
                    let (side, target) = match (input, output_id) {
                        (Some(id), _) => (gammity_api::dto::PacketCaptureSide::Input, id),
                        (None, Some(id)) => (gammity_api::dto::PacketCaptureSide::Output, id),
                        (None, None) => return ExitCode::from(2),
                    };
                    cli::capture::start(
                        &api,
                        &cli::capture::StartOptions {
                            stream,
                            side,
                            target,
                            format: match format {
                                CaptureFormatArg::Pcap => {
                                    gammity_api::dto::PacketCaptureFormat::Pcap
                                }
                                CaptureFormatArg::Ts => gammity_api::dto::PacketCaptureFormat::Ts,
                            },
                            seconds,
                            max_mb,
                            wait,
                            output: output_file,
                            force,
                        },
                    )
                }
                CaptureCommand::List { json, api } => match resolved(api) {
                    Ok(api) => cli::capture::list(&api, json),
                    Err(code) => code,
                },
                CaptureCommand::Download {
                    id,
                    output,
                    force,
                    api,
                } => match resolved(api) {
                    Ok(api) => cli::capture::download(&api, &id, &output, force),
                    Err(code) => code,
                },
                CaptureCommand::Stop { id, api } => match resolved(api) {
                    Ok(api) => cli::capture::act(&api, &id, false),
                    Err(code) => code,
                },
                CaptureCommand::Delete { id, api } => match resolved(api) {
                    Ok(api) => cli::capture::act(&api, &id, true),
                    Err(code) => code,
                },
            }
        }
        Command::Ts { command } => match command {
            TsCommand::Fix { files } => report(cli::ts::fix(&files.into(), None)),
            TsCommand::Resync { files, packet_size } => {
                report(cli::ts::resync(&files.into(), packet_size.map(usize::from)))
            }
            TsCommand::Retime {
                files,
                offset,
                start,
            } => {
                let shift = match (offset, start) {
                    (Some(t), _) => cli::ts::parse_time(&t).map(cli::ts::Shift::Offset),
                    (None, Some(t)) => cli::ts::parse_time(&t).map(cli::ts::Shift::Start),
                    (None, None) => Err(anyhow::anyhow!("give --offset or --start")),
                };
                report(shift.and_then(|shift| cli::ts::retime(&files.into(), None, shift)))
            }
        },
        Command::Token { command } => match command {
            TokenCommand::Create { name, role } => report(cli::token::create(&name, role.into())),
            TokenCommand::Sign {
                config,
                backend,
                viewer,
                streams,
                ttl,
                ip,
                max_streams,
                bind_session,
                jti,
            } => report(cli::token::sign(&cli::token::SignOptions {
                config,
                backend,
                request: gammity_api::dto::SignTokenRequest {
                    viewer,
                    streams: (!streams.is_empty()).then_some(streams),
                    ttl_s: Some(ttl),
                    ip,
                    max_streams,
                    bind_session: bind_session.then_some(true),
                    jti,
                },
            })),
            TokenCommand::Keygen { alg, kid } => {
                report(cli::token::keygen(alg.into(), kid.as_deref()))
            }
            TokenCommand::Rotate {
                config,
                backend,
                alg,
                overlap,
            } => report(cli::token::rotate(
                &config,
                backend.as_deref(),
                alg.map(Into::into),
                overlap,
            )),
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

#[cfg(test)]
mod help_tests {
    use super::*;

    #[test]
    fn the_command_tree_is_consistent() {
        command().debug_assert();
    }

    #[test]
    fn every_command_is_in_exactly_one_group() {
        let root = Cli::command_for_test();
        for sub in root.get_subcommands().filter(|c| !c.is_hide_set()) {
            let name = sub.get_name();
            if name == "help" {
                continue;
            }
            let n = GROUPS
                .iter()
                .filter(|(_, names)| names.contains(&name))
                .count();
            assert_eq!(n, 1, "`{name}` is in {n} groups of the top-level help");
        }
        for (_, names) in GROUPS {
            for name in *names {
                assert!(
                    root.find_subcommand(name).is_some(),
                    "group lists `{name}`, which is not a command"
                );
            }
        }
    }

    impl Cli {
        fn command_for_test() -> clap::Command {
            use clap::CommandFactory;
            Self::command()
        }
    }

    #[test]
    fn every_command_has_a_short_one_line_description() {
        let root = Cli::command_for_test();
        for sub in root.get_subcommands().filter(|c| c.get_name() != "help") {
            let about = sub.get_about().map(ToString::to_string).unwrap_or_default();
            assert!(!about.is_empty(), "`{}` has no description", sub.get_name());
            assert!(!about.contains('\n'), "`{}`: {about}", sub.get_name());
            assert!(
                about.len() <= 80,
                "`{}` is too long for the overview: {about}",
                sub.get_name()
            );
        }
    }

    #[test]
    fn the_overview_lists_every_group_with_its_commands() {
        let text = overview(gammity::term::Style::plain(), &Cli::command_for_test());
        for (group, names) in GROUPS {
            assert!(text.contains(group), "{text}");
            for name in *names {
                assert!(
                    text.contains(&format!("  {name} ")),
                    "{name} missing: {text}"
                );
            }
        }
        assert!(text.contains("Check the host"), "{text}");
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn examples_and_docs_are_found_by_the_longest_matching_command() {
        assert_eq!(
            lookup(EXAMPLES, "token create"),
            Some("gammity token create --name ci --role operator")
        );
        assert!(lookup(EXAMPLES, "models fetch").is_some_and(|e| e.contains("models status")));
        assert_eq!(lookup(PAGES, "doctor net"), Some(gammity::docs::DOCTOR_NET));
        assert_eq!(lookup(PAGES, "doctor"), Some(gammity::docs::DOCTOR));
        assert_eq!(lookup(PAGES, ""), None);
        let footer = help_footer(gammity::term::Style::plain(), "doctor tls").unwrap_or_default();
        assert!(
            footer.contains("Example:\n  gammity doctor tls --domain"),
            "{footer}"
        );
        assert!(
            footer.ends_with("Docs: https://gammity.com/docs/tls#gammity-doctor-tls"),
            "{footer}"
        );
    }

    #[test]
    fn the_command_of_a_command_line_is_found_among_flags_and_values() {
        let root = Cli::command_for_test();
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            command_path(
                &root,
                &args(&["gammity", "token", "create", "--role", "boss"])
            ),
            "token create"
        );
        assert_eq!(
            command_path(&root, &args(&["gammity", "-x", "import", "nope"])),
            "import"
        );
        assert_eq!(command_path(&root, &args(&["gammity"])), "");
    }

    #[test]
    fn enumerated_values_are_listed_in_help_and_errors() {
        let root = Cli::command_for_test();
        let err = root
            .clone()
            .try_get_matches_from([
                "gammity", "token", "create", "--name", "x", "--role", "boss",
            ])
            .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("admin") && text.contains("operator") && text.contains("observer"),
            "{text}"
        );
        let err = root
            .clone()
            .try_get_matches_from(["gammity", "import", "foo", "x"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("astra"), "{err}");
        let err = root
            .try_get_matches_from(["gammity", "import", "astra", "x", "--report-format", "xml"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("text") && err.contains("json"), "{err}");
    }
}
