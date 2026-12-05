//! Process-wide settings, HTTP listeners, logging.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

use super::{
    align::AlignDefaults,
    clients::KnownClient,
    defaults::{self as d, is_default, is_false},
    dvr::DvrSettings,
    net::Cidr,
    quality::QualityDefaults,
    stream::Failover,
    transcode::TranscodingSettings,
};

/// Process-wide tuning. Changing `threads` or the bus sizes needs a process restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// Number of tokio worker threads. Default: the number of CPU cores.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub threads: Option<u32>,
    /// Flush an incomplete chunk after this many milliseconds.
    #[serde(skip_serializing_if = "d::flush_ms::is")]
    #[schemars(transform = d::flush_ms::schema)]
    #[schemars(range(min = 1, max = 1000))]
    pub flush_ms: u32,
    /// How often UDP outputs without a constant bit rate send a batch of packets. Data that
    /// arrives in between waits for the end of the window; 0 sends every chunk at once.
    ///
    /// One batch is one `sendmmsg` call on Linux. Applies live.
    #[serde(skip_serializing_if = "d::udp_flush_ms::is")]
    #[schemars(transform = d::udp_flush_ms::schema)]
    #[schemars(range(max = 100))]
    pub udp_flush_ms: u32,
    /// UDP inputs read their socket at most once per this many milliseconds while data keeps
    /// coming; what arrives in between waits in the socket buffer and is read in one go (one
    /// `recvmmsg` call on Linux), so a stream wakes up once per window instead of once per
    /// datagram. Arrival times come from the kernel, so the input analysis (PCR jitter) is
    /// not affected; the stream is delayed by up to this much, and an output without CBR sends
    /// in bursts of up to one window (use `cbr_kbps` for set-top boxes and IRDs, or 0 to 5 ms).
    /// The window is shortened when the socket's receive buffer cannot hold it at the
    /// stream's bitrate (with a warning once per input), and a socket that delivered more than
    /// 64 KiB in one read is read again at once. `0` reads every datagram as it arrives (as
    /// before the window; arrival times still come from the kernel). At most 20. Applies live.
    #[serde(skip_serializing_if = "d::udp_read_ms::is")]
    #[schemars(transform = d::udp_read_ms::schema)]
    #[schemars(range(max = 20))]
    pub udp_read_ms: u32,
    /// HTTP-TS outputs collect the stream for this many milliseconds and then hand it to all
    /// their clients as one piece: each client is woken and written to once per window (one
    /// `writev`), not once per chunk. The clients get the stream this much later. The window is
    /// shortened for streams so fast that it would fill half the stream bus. `0` turns the
    /// shared reader off: every client then reads the stream bus itself and gets every chunk
    /// at once, with its queue counted in chunks (the behaviour before the shared reader).
    /// At most 100. Applies to clients that connect after the change.
    #[serde(skip_serializing_if = "d::http_flush_ms::is")]
    #[schemars(transform = d::http_flush_ms::schema)]
    #[schemars(range(max = 100))]
    pub http_flush_ms: u32,
    /// Capacity of a source bus, in chunks.
    #[serde(skip_serializing_if = "d::source_bus_chunks::is")]
    #[schemars(transform = d::source_bus_chunks::schema)]
    #[schemars(range(min = 16))]
    pub source_bus_chunks: u32,
    /// Capacity of a stream bus, in chunks.
    #[serde(skip_serializing_if = "d::stream_bus_chunks::is")]
    #[schemars(transform = d::stream_bus_chunks::schema)]
    #[schemars(range(min = 16))]
    pub stream_bus_chunks: u32,
    /// Whether the API may write changes back to the config file.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub config_writable: bool,
    /// Path of the ffmpeg binary used for previews and quality monitoring. Default: `ffmpeg` from `PATH`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "ffmpeg"))]
    pub ffmpeg_path: Option<String>,
    /// Directory for files gammity keeps itself, such as uploaded stream pictures
    /// (`images/`). A relative path is resolved against the directory of the config file.
    /// Default: `data` next to the config file.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "data"))]
    pub data_dir: Option<String>,
    /// Maximum number of concurrent preview decodes.
    #[serde(skip_serializing_if = "d::preview_concurrency::is")]
    #[schemars(transform = d::preview_concurrency::schema)]
    #[schemars(range(min = 1))]
    pub preview_concurrency: u32,
    /// Failover defaults for every stream; `streams[].backup` overrides them per stream.
    /// Changes apply to running streams without a restart.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Failover>)]
    pub failover: Failover,
    /// Cluster alignment defaults for every stream with an `align` section;
    /// `streams[].align` overrides them per stream. Changes apply live.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<AlignDefaults>)]
    pub align: AlignDefaults,
    /// Picture and audio quality monitoring defaults (black, frozen picture, silence,
    /// loudness); `streams[].quality` overrides them per stream. Needs ffmpeg. Applies live:
    /// only the monitors restart, never the streams. See `docs/quality.md`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<QualityDefaults>)]
    pub quality: QualityDefaults,
    /// Check GitHub for a newer gammity release (once at start-up after a minute, then every
    /// 12 hours) and show an "update available" notice in the dashboard and in
    /// `GET /api/v1/system/update`. Nothing is ever installed automatically: updating stays a
    /// manual `gammity update`. The check only queries the GitHub releases API and sends
    /// nothing about this server. Set to `false` to turn it off (for example on hosts without
    /// internet access). Applies live.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub update_check: bool,
    /// Updates started from the API and the dashboard (`POST /api/v1/system/update`, the
    /// "Update now" button). On by default; the host also needs the update helper that
    /// `gammity service install` sets up. See `docs/operations.md` ("Updating from the
    /// dashboard"). Applies live.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<UpdateSettings>)]
    pub update: UpdateSettings,
    /// Allow operators to start and end ad breaks by hand: the "Ad break now" and "Return now"
    /// controls on a stream page and `POST /api/v1/streams/{id}/scte35`. Off by default; a
    /// stream also needs `processing.scte35.insert`. Applies live.
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub manual_ad_breaks: bool,
    /// Per-session viewing statistics: one record per finished client session, kept as JSON
    /// Lines files under `data_dir/sessions/`. Applies live.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<SessionStats>)]
    pub sessions: SessionStats,
    /// GeoIP: the country of a client address, for the session statistics only (viewers per
    /// country). It never takes part in access decisions. A free country database is
    /// downloaded in the background and renewed monthly. Applies live. See `docs/geoip.md`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<GeoIpSettings>)]
    pub geoip: GeoIpSettings,
    /// The media library: pictures and videos uploaded for fallbacks, kept under
    /// `data_dir/media/`. Applies live. See `docs/media-library.md`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<MediaSettings>)]
    pub media: MediaSettings,
    /// The audit log: who changed what, when and from where, kept as JSON Lines files under
    /// `data_dir/audit/` (one per month). Applies live.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<AuditSettings>)]
    pub audit: AuditSettings,
    /// Config versions: a copy of the config file for every accepted change, kept under
    /// `data_dir/config-history/` so an earlier version can be inspected and restored.
    /// Applies live.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ConfigHistorySettings>)]
    pub config_history: ConfigHistorySettings,
    /// Subtitle conversion: OCR of DVB bitmap subtitles.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<SubtitleSettings>)]
    pub subtitles: SubtitleSettings,
    /// Transcoding on this node: the process limit, the nice value and the GPU limits.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<TranscodingSettings>)]
    pub transcoding: TranscodingSettings,
    /// The DVR archives of the streams: directory, writer threads and disk limits. See
    /// `docs/dvr.md`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<DvrSettings>)]
    pub dvr: DvrSettings,
    /// Socket-level offload of the UDP datapath (Linux only). Changes apply to sockets opened
    /// after the change (a restarted output or input), not to running ones.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<NetSettings>)]
    pub net: NetSettings,
    /// The ClearKey licence endpoint of the outputs with `drm`: present switches it on.
    /// It hands out content keys in the clear, so it is for tests and players under your
    /// control; by default only loopback clients get keys. Default: off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clearkey_licence: Option<super::drm::ClearKeyLicence>,
    /// Names for the machines that pull streams, by IP address or network: sessions from a
    /// listed address show the name (API field `client`, the dashboard, the session records
    /// and statistics) without any change on the consumer side. The first matching entry
    /// wins. Changes relabel open sessions at once and restart nothing. Default: none. See
    /// `docs/known-clients.md`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub known_clients: Vec<KnownClient>,
    /// Names for players by their `User-Agent`: sessions whose user agent contains one of an
    /// entry's texts show its name as the player. A `player` query parameter on the play URL
    /// wins. Informational only. Default: none. See `docs/known-clients.md`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub known_players: Vec<super::clients::KnownPlayer>,
    /// Defaults for the SDT service description of every stream (a stream's own
    /// `processing.service` wins). Applies live: the SDT of the running streams gets a new
    /// version, nothing restarts.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<ServiceDefaults>)]
    pub service: ServiceDefaults,
    /// Whether hook endpoints may run local scripts (`hooks.endpoints[].exec`). **Insecure**:
    /// a script runs with the rights of the user gammity runs as. Off by default. This setting
    /// is read from the config file once, at start: it cannot be changed through the
    /// dashboard, the API, an import, a restore or the cluster, and a change in the file needs
    /// a restart. See docs/hooks.md.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<super::hooks::HookScripts>)]
    pub hook_scripts: super::hooks::HookScripts,
}

/// `settings.service`: the service description every stream inherits.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct ServiceDefaults {
    /// Service provider name written to the SDT of every stream that does not set
    /// `processing.service.provider`. Default: none (the provider of the input passes
    /// through). Also the default provider of multiplex services, after the multiplex's own
    /// `provider`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// `settings.update`: updates started from the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct UpdateSettings {
    /// Let admins start an update from the API and the dashboard. The service only writes a
    /// request; the root helper `gammity-update.service` downloads, verifies and installs the
    /// signed release and rolls back when the new version does not come up healthy. On by
    /// default; it still needs the update helper on the host (`gammity service install`).
    /// Set to `false` to take the possibility away.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub api: bool,
    /// Also offer and allow releases that GitHub marks as pre-releases (for the update check
    /// and for updates from the API).
    #[serde(skip_serializing_if = "is_false")]
    pub pre: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            api: d::yes::get(),
            pre: false,
        }
    }
}

/// `settings.net`: socket-level offload of the UDP datapath. Both options are Linux-only and
/// off by default; with them off the datapath behaves exactly as without this section. See
/// `docs/operations.md` ("UDP offload").
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct NetSettings {
    /// Let the kernel time the packets of UDP outputs with a constant bit rate, which is more
    /// even than gammity can do itself. It needs a suitable queue on the network interface; an
    /// output whose interface has none falls back to gammity's own timing and logs why.
    ///
    /// The pacer hands datagrams to the kernel up to 8 ms ahead with a transmit time each
    /// (`SO_TXTIME`), and the `fq` (or `etf`) qdisc of the outgoing interface sends them on
    /// time. Multiplex outputs stay on the user-space pacer.
    #[serde(skip_serializing_if = "is_false")]
    pub txtime: bool,
    /// How long the kernel keeps polling the network card for UDP input before it sleeps. That
    /// lowers latency and interrupt load on a host that only receives streams, at the cost of CPU.
    /// 0 (the default) leaves it off.
    ///
    /// This is `SO_BUSY_POLL`, in microseconds; it needs `CAP_NET_ADMIN`.
    #[serde(skip_serializing_if = "is_default")]
    pub busy_poll_us: u32,
}

/// What gammity records about the viewing sessions of its clients (HTTP-TS, HLS, DASH, SRT).
/// The records feed the statistics page, `GET /api/v1/stats/*` and the CSV export, and the
/// `session_start`/`session_end` webhook events, the InfluxDB `gammity_session` measurement
/// and the `gammity_sessions_ended_total` Prometheus counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct SessionStats {
    /// Record sessions. When off, nothing is written, pushed or counted.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Delete the record files of days older than this many days. `0` keeps everything.
    #[serde(skip_serializing_if = "d::session_retention_days::is")]
    #[schemars(transform = d::session_retention_days::schema)]
    pub retention_days: u32,
    /// Store the full client IP address. When off, only the network is kept (the /24 of an
    /// IPv4 address, the /48 of an IPv6 address), for privacy rules such as the GDPR.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub record_ip: bool,
}

impl Default for SessionStats {
    fn default() -> Self {
        Self {
            enabled: d::yes::get(),
            retention_days: d::session_retention_days::get(),
            record_ip: d::yes::get(),
        }
    }
}

/// `settings.geoip`: where the country of a client address comes from. The country is shown
/// on the sessions and counted in the session statistics; it is never used to admit or refuse
/// a client.
///
/// Off by default: nothing is downloaded until `enabled` is true. Then gammity downloads the
/// free DB-IP "IP to Country Lite" database (CC BY 4.0, see `docs/geoip.md`) into
/// `data_dir/geoip/` and renews it every month. Set `path` to use a database file of your own
/// instead, or `url` to download from another place (both only apply when `enabled` is true).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct GeoIpSettings {
    /// Look up the country of client addresses. Off by default: sessions then have no country
    /// and nothing is downloaded. Turn it on to download the free DB-IP database (or to use
    /// `path` or `url`).
    #[serde(default, skip_serializing_if = "d::is_false")]
    #[schemars(extend("default" = false))]
    pub enabled: bool,
    /// A MaxMind-format database (`.mmdb`) on this host, used instead of the download. A
    /// relative path is resolved against the directory of the config file. The file is read
    /// again when it changes. Not together with `url`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Download the database from this address instead of from DB-IP: a `.mmdb`, a `.mmdb.gz`
    /// or a `.tar.gz` that holds one (the form MaxMind serves, with the licence key in the
    /// address). It is fetched at the start and then every month. Not together with `path`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// `settings.media`: the media library (`POST /api/v1/media`), the uploaded pictures and
/// videos that stream fallbacks use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct MediaSettings {
    /// Largest video (TS or MP4) the library accepts, in MiB. Pictures are limited to
    /// 16 MiB, like the picture input.
    #[serde(skip_serializing_if = "d::media_max_video_mb::is")]
    #[schemars(transform = d::media_max_video_mb::schema)]
    #[schemars(range(min = 1, max = 102_400))]
    pub max_video_mb: u32,
}

impl Default for MediaSettings {
    fn default() -> Self {
        Self {
            max_video_mb: d::media_max_video_mb::get(),
        }
    }
}

/// `settings.audit`: the audit log of configuration changes, logins and operator actions.
/// Read with `GET /api/v1/audit` (administrators only); secrets never enter the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct AuditSettings {
    /// Write the audit log. When off, nothing is recorded.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub enabled: bool,
    /// Delete the monthly files that ended more than this many days ago. `0` keeps
    /// everything.
    #[serde(skip_serializing_if = "d::audit_retention_days::is")]
    #[schemars(transform = d::audit_retention_days::schema)]
    pub retention_days: u32,
}

impl Default for AuditSettings {
    fn default() -> Self {
        Self {
            enabled: d::yes::get(),
            retention_days: d::audit_retention_days::get(),
        }
    }
}

/// `settings.config_history`: the versions of the config file that gammity keeps.
/// Read with `GET /api/v1/config/history` (administrators only); versions hold secrets
/// exactly as the config file does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct ConfigHistorySettings {
    /// How many versions to keep; the oldest are deleted when there are more. `0` switches
    /// the versions off (nothing new is saved).
    #[serde(skip_serializing_if = "d::config_history_keep::is")]
    #[schemars(transform = d::config_history_keep::schema)]
    pub keep: u32,
}

impl Default for ConfigHistorySettings {
    fn default() -> Self {
        Self {
            keep: d::config_history_keep::get(),
        }
    }
}

/// `settings.subtitles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct SubtitleSettings {
    /// With `subtitles: "auto"`, also offer the DVB bitmap subtitles of a stream as text
    /// tracks, read with OCR. Off by default: OCR costs CPU. Needs the OCR models in
    /// `<data_dir>/models` (`gammity models fetch`). Tracks listed with `"source": "dvb"`
    /// use OCR whatever this setting says.
    #[serde(skip_serializing_if = "is_false")]
    #[schemars(extend("default" = false))]
    pub ocr: bool,
    /// Worker threads for OCR, shared by all streams. A subtitle that finds every worker
    /// busy is skipped (counted), so OCR never holds up a stream. Read at start-up.
    #[serde(skip_serializing_if = "d::ocr_threads::is")]
    #[schemars(transform = d::ocr_threads::schema)]
    #[schemars(range(min = 1, max = 64))]
    pub ocr_threads: u32,
}

impl Default for SubtitleSettings {
    fn default() -> Self {
        Self {
            ocr: false,
            ocr_threads: d::ocr_threads::get(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            threads: None,
            flush_ms: d::flush_ms::get(),
            udp_flush_ms: d::udp_flush_ms::get(),
            udp_read_ms: d::udp_read_ms::get(),
            http_flush_ms: d::http_flush_ms::get(),
            source_bus_chunks: d::source_bus_chunks::get(),
            stream_bus_chunks: d::stream_bus_chunks::get(),
            config_writable: d::yes::get(),
            ffmpeg_path: None,
            data_dir: None,
            preview_concurrency: d::preview_concurrency::get(),
            failover: Failover::default(),
            align: AlignDefaults::default(),
            quality: QualityDefaults::default(),
            update_check: d::yes::get(),
            update: UpdateSettings::default(),
            manual_ad_breaks: false,
            sessions: SessionStats::default(),
            geoip: GeoIpSettings::default(),
            media: MediaSettings::default(),
            audit: AuditSettings::default(),
            config_history: ConfigHistorySettings::default(),
            subtitles: SubtitleSettings::default(),
            transcoding: TranscodingSettings::default(),
            dvr: DvrSettings::default(),
            net: NetSettings::default(),
            clearkey_licence: None,
            known_clients: Vec::new(),
            known_players: Vec::new(),
            service: ServiceDefaults::default(),
            hook_scripts: super::hooks::HookScripts::default(),
        }
    }
}

/// HTTP server configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct HttpConfig {
    /// Addresses to listen on. Each listener serves the roles it lists. Without listeners
    /// gammity listens on `0.0.0.0:8000` (all interfaces) with every role.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<Listener>,
    /// Networks whose `X-Forwarded-For` header is trusted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<Cidr>,
    /// Origins (`https://dash.example.net`) whose pages may call the API with a Bearer
    /// token (CORS), for example another gammity dashboard that lists this server in
    /// `ui.servers`. Cookie sessions are never accepted from these origins. Default: none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cors_origins: Vec<String>,
    /// Origins (`https://www.example.net`, or `https://*.example.net` for every subdomain) whose
    /// pages may show the embeddable player (`/embed/{stream}`, `/{stream}/embed.html`) in a
    /// frame. The player page sends
    /// `Content-Security-Policy: frame-ancestors` with these origins (and its own); without
    /// any, only pages of the same origin can frame it. Default: none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub embed_origins: Vec<String>,
    /// Serve `/metrics` (Prometheus) on listeners with the `play` role without any
    /// authentication. Off by default: `/metrics` is then only served on listeners with the
    /// `api` role, to API tokens and users of any dashboard role (and to localhost while no
    /// users are configured).
    #[serde(skip_serializing_if = "is_false")]
    #[schemars(extend("default" = false))]
    pub metrics_public: bool,
    /// M3U playlists of the streams (`/playlist.m3u8`) on listeners with the `play` role.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<Playlist>)]
    pub playlist: Playlist,
}

/// Stream type a playlist entry points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistOutput {
    /// The HLS output of the stream.
    #[default]
    Hls,
    /// The HTTP-TS output of the stream.
    Ts,
}

/// M3U playlist of the streams a client may play.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Playlist {
    /// Serve `/playlist.m3u8` and `/playlist.m3u`. Off by default: the playlist lists stream
    /// names to everybody the access policy admits.
    #[serde(skip_serializing_if = "is_false")]
    #[schemars(extend("default" = false))]
    pub enabled: bool,
    /// Which output entries point to when the request has no `?type=hls|ts`. A stream without
    /// that output uses the other one.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<PlaylistOutput>)]
    pub default_output: PlaylistOutput,
    /// Also list streams that are disabled in the config.
    #[serde(skip_serializing_if = "is_false")]
    pub include_disabled: bool,
}

/// What a listener serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListenerRole {
    /// The REST API and WebSocket.
    Api,
    /// The dashboard.
    Ui,
    /// Stream delivery (HTTP-TS, HLS, DASH, preview).
    Play,
    /// Node-to-node traffic of the cluster (`/cluster/v1/`): only requests signed with
    /// the cluster secret. Never part of the default roles; needs a `cluster` section.
    Cluster,
    /// The gammity link (`/link/v1/`): only requests signed with the key of a
    /// `link.peers` entry. Never part of the default roles; serves nothing without peers.
    Link,
    /// Only the ACME HTTP-01 challenge of Let's Encrypt (`/.well-known/acme-challenge/`: the
    /// built-in client's answers, and certbot's files in `<data_dir>/acme-webroot`). Never part
    /// of the default roles. Every listener on port 80 serves the challenge as well, whatever
    /// its roles.
    Acme,
}

/// One HTTP listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Listener {
    /// Address and port to bind, for example `127.0.0.1:8000`.
    pub bind: SocketAddr,
    /// Roles served on this listener. Default: all roles.
    #[serde(
        default = "d::listener_roles::get",
        skip_serializing_if = "d::listener_roles::is"
    )]
    #[schemars(transform = d::listener_roles::schema)]
    #[schemars(length(min = 1))]
    pub roles: Vec<ListenerRole>,
    /// TLS certificate and key. Without it the listener speaks plain HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<Tls>,
}

/// TLS material for a listener (PEM files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    /// Path of the certificate chain (PEM).
    pub cert: String,
    /// Path of the private key (PEM).
    pub key: String,
    /// Get and renew the certificate from Let's Encrypt (or another ACME CA) with the
    /// built-in client: gammity writes `cert` and `key` itself and renews them from 30 days
    /// before they expire. Without it the files come from elsewhere (an upload, certbot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acme: Option<TlsAcme>,
}

/// The built-in ACME client of a listener (`http.listeners[].tls.acme`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TlsAcme {
    /// The domains of the certificate; the first one names it. HTTP-01 only: no wildcards.
    /// Internationalised names in their punycode form (`xn--...`).
    #[schemars(length(min = 1))]
    pub domains: Vec<String>,
    /// The e-mail address of the ACME account (expiry notices of the CA go there).
    pub email: String,
    /// Use the Let's Encrypt staging CA: test certificates browsers do not trust, with high
    /// rate limits.
    #[serde(default, skip_serializing_if = "is_false")]
    pub staging: bool,
    /// The ACME directory URL of another CA. Default: Let's Encrypt (or its staging CA).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// Do not refuse to request a certificate when the DNS records of a domain do not point
    /// at this host (a NAT or proxy gammity cannot see through).
    #[serde(default, skip_serializing_if = "is_false")]
    pub skip_dns_check: bool,
}

impl TlsAcme {
    /// The Let's Encrypt production directory.
    pub const LETS_ENCRYPT: &'static str = "https://acme-v02.api.letsencrypt.org/directory";
    /// The Let's Encrypt staging directory.
    pub const LETS_ENCRYPT_STAGING: &'static str =
        "https://acme-staging-v02.api.letsencrypt.org/directory";

    /// The directory URL this client talks to.
    #[must_use]
    pub fn directory_url(&self) -> &str {
        match &self.directory {
            Some(d) if !d.trim().is_empty() => d.trim(),
            _ if self.staging => Self::LETS_ENCRYPT_STAGING,
            _ => Self::LETS_ENCRYPT,
        }
    }

    /// Why `name` cannot be in a certificate requested with the HTTP-01 challenge, or `None`
    /// when it can: a lowercase ASCII DNS name with at least two labels, no wildcard (that
    /// needs the DNS challenge), no IP address. Internationalised names must be given in
    /// punycode (`xn--...`).
    #[must_use]
    pub fn domain_problem(name: &str) -> Option<&'static str> {
        if name.starts_with("*.") || name.contains('*') {
            return Some("wildcard names need the DNS challenge, which gammity does not do");
        }
        if !name.is_ascii() {
            return Some("write internationalised names in their punycode form (xn--...)");
        }
        if name.parse::<std::net::IpAddr>().is_ok() {
            return Some("an IP address, not a domain name");
        }
        if name.is_empty() || name.len() > 253 || !name.contains('.') {
            return Some("not a fully qualified domain name");
        }
        if name.bytes().any(|b| b.is_ascii_uppercase()) {
            return Some("write it in lowercase");
        }
        let labels_ok = name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        if !labels_ok {
            return Some("not a valid domain name");
        }
        if name
            .rsplit('.')
            .next()
            .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
        {
            return Some("not a valid domain name");
        }
        None
    }
}

/// Log verbosity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    /// Errors only.
    Error,
    /// Warnings and errors.
    Warn,
    /// Normal operation.
    #[default]
    Info,
    /// Detailed diagnostics.
    Debug,
    /// Everything.
    Trace,
}

/// Log line format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    /// Human readable text.
    #[default]
    Text,
    /// One JSON object per line.
    Json,
}

/// Logging configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Logging {
    /// Minimum level.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LogLevel>)]
    pub level: LogLevel,
    /// Line format.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LogFormat>)]
    pub format: LogFormat,
    /// Write logs to standard output.
    #[serde(skip_serializing_if = "d::yes::is")]
    #[schemars(transform = d::yes::schema)]
    pub stdout: bool,
    /// The log file: on by default (`/var/log/gammity/gammity.log`, a new file every day, kept
    /// for 14 days). Leave it out for that default, give an object to change it, or write
    /// `null` to turn the file off. A directory that cannot be written is reported once and
    /// logging goes on to the other destinations.
    #[serde(
        default = "default_log_file",
        skip_serializing_if = "is_default_log_file"
    )]
    #[schemars(transform = log_file_schema)]
    pub file: Option<LogFile>,
    /// Optional syslog destination (RFC 5424).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub syslog: Option<Syslog>,
    /// Number of log lines kept in memory for the dashboard.
    #[serde(skip_serializing_if = "d::ring_size::is")]
    #[schemars(transform = d::ring_size::schema)]
    #[schemars(range(min = 1))]
    pub ring_size: u32,
}

impl Default for Logging {
    fn default() -> Self {
        Self {
            level: LogLevel::default(),
            format: LogFormat::default(),
            stdout: d::yes::get(),
            file: default_log_file(),
            syslog: None,
            ring_size: d::ring_size::get(),
        }
    }
}

/// The log file that is used when `logging.file` is left out.
fn default_log_file() -> Option<LogFile> {
    Some(LogFile::default())
}

fn is_default_log_file(file: &Option<LogFile>) -> bool {
    file.as_ref() == Some(&LogFile::default())
}

/// Records the default file in the JSON schema (`skip_serializing_if` hides it otherwise).
fn log_file_schema(schema: &mut schemars::Schema) {
    if let Ok(value) = serde_json::to_value(LogFile::default().explicit()) {
        schema.insert("default".to_owned(), value);
    }
}

/// When the log file starts a new file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogRotate {
    /// A new file every day (UTC): the day that ended is kept as `<path>.YYYY-MM-DD` and files
    /// older than `max_age_days` are deleted. A day that grows past `max_size_mb` is split
    /// (`<path>.YYYY-MM-DD.1`, `.2`, ...) so a runaway log cannot fill the disk.
    #[default]
    Daily,
    /// Only by size: past `max_size_mb` the file becomes `<path>.1`, an older `.1` becomes
    /// `.2`, and so on up to `keep` files.
    Size,
}

/// A rotating log file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct LogFile {
    /// Path of the active log file. The directory is created when missing.
    #[serde(skip_serializing_if = "d::log_path::is")]
    #[schemars(transform = d::log_path::schema)]
    pub path: String,
    /// `daily` starts a new file every day and deletes old ones after `max_age_days`;
    /// `size` rotates by `max_size_mb` and `keep`.
    #[serde(skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<LogRotate>)]
    pub rotate: LogRotate,
    /// Rotate after this many megabytes: the only trigger with `rotate: size`, and with
    /// `daily` a safety net within one day.
    #[serde(skip_serializing_if = "d::log_max_size_mb::is")]
    #[schemars(transform = d::log_max_size_mb::schema)]
    #[schemars(range(min = 1))]
    pub max_size_mb: u32,
    /// Number of rotated files to keep with `rotate: size` (ignored with `daily`).
    #[serde(skip_serializing_if = "d::log_keep::is")]
    #[schemars(transform = d::log_keep::schema)]
    pub keep: u32,
    /// Days to keep a daily file before it is deleted, with `rotate: daily` (ignored with
    /// `size`).
    #[serde(skip_serializing_if = "d::log_max_age_days::is")]
    #[schemars(transform = d::log_max_age_days::schema)]
    #[schemars(range(min = 1))]
    pub max_age_days: u32,
}

impl Default for LogFile {
    fn default() -> Self {
        Self {
            path: d::log_path::get(),
            rotate: LogRotate::default(),
            max_size_mb: d::log_max_size_mb::get(),
            keep: d::log_keep::get(),
            max_age_days: d::log_max_age_days::get(),
        }
    }
}

impl LogFile {
    /// Every field spelled out, for the schema's `default`.
    fn explicit(&self) -> serde_json::Value {
        serde_json::json!({
            "path": self.path,
            "rotate": self.rotate,
            "max_size_mb": self.max_size_mb,
            "max_age_days": self.max_age_days,
        })
    }
}

/// Syslog facility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyslogFacility {
    /// Kernel messages.
    Kern,
    /// User-level messages.
    User,
    /// Mail system.
    Mail,
    /// System daemons.
    #[default]
    Daemon,
    /// Security/authorization messages.
    Auth,
    /// Messages generated by syslogd itself.
    Syslog,
    /// Line printer subsystem.
    Lpr,
    /// Network news subsystem.
    News,
    /// UUCP subsystem.
    Uucp,
    /// Clock daemon.
    Cron,
    /// Private security/authorization messages.
    Authpriv,
    /// FTP daemon.
    Ftp,
    /// Local use 0.
    Local0,
    /// Local use 1.
    Local1,
    /// Local use 2.
    Local2,
    /// Local use 3.
    Local3,
    /// Local use 4.
    Local4,
    /// Local use 5.
    Local5,
    /// Local use 6.
    Local6,
    /// Local use 7.
    Local7,
}

impl SyslogFacility {
    /// The facility number of RFC 5424 (0..=23).
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            Self::Kern => 0,
            Self::User => 1,
            Self::Mail => 2,
            Self::Daemon => 3,
            Self::Auth => 4,
            Self::Syslog => 5,
            Self::Lpr => 6,
            Self::News => 7,
            Self::Uucp => 8,
            Self::Cron => 9,
            Self::Authpriv => 10,
            Self::Ftp => 11,
            Self::Local0 => 16,
            Self::Local1 => 17,
            Self::Local2 => 18,
            Self::Local3 => 19,
            Self::Local4 => 20,
            Self::Local5 => 21,
            Self::Local6 => 22,
            Self::Local7 => 23,
        }
    }
}

/// Where logs are sent as syslog messages (RFC 5424).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Syslog {
    /// `udp://host:port` (for example `udp://127.0.0.1:514`), `unix:///dev/log` or a bare
    /// socket path starting with `/`. A bare `host:port` means UDP.
    pub address: String,
    /// Facility of the messages. Default: `daemon`.
    #[serde(default, skip_serializing_if = "is_default")]
    #[schemars(transform = d::default_schema::<SyslogFacility>)]
    pub facility: SyslogFacility,
    /// `APP-NAME` field of the messages. Default: `gammity`.
    #[serde(
        default = "d::syslog_app_name::get",
        skip_serializing_if = "d::syslog_app_name::is"
    )]
    #[schemars(transform = d::syslog_app_name::schema)]
    pub app_name: String,
}

/// Where a [`Syslog`] address points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyslogTarget {
    /// A UDP receiver, `host:port`.
    Udp(String),
    /// A datagram Unix socket (for example `/dev/log`).
    Unix(String),
}

impl Syslog {
    /// Parses [`Syslog::address`]. The error is a message for people.
    pub fn target(&self) -> Result<SyslogTarget, String> {
        let a = self.address.trim();
        if let Some(path) = a.strip_prefix("unix://") {
            return if path.starts_with('/') {
                Ok(SyslogTarget::Unix(path.to_owned()))
            } else {
                Err("a unix:// address needs an absolute path (unix:///dev/log)".to_owned())
            };
        }
        if a.starts_with('/') {
            return Ok(SyslogTarget::Unix(a.to_owned()));
        }
        let hostport = a.strip_prefix("udp://").unwrap_or(a);
        match hostport.rsplit_once(':') {
            Some((host, port))
                if !host.is_empty()
                    && !host.contains(|c: char| c.is_whitespace() || c == '/')
                    && port.parse::<u16>().is_ok_and(|p| p > 0) =>
            {
                Ok(SyslogTarget::Udp(hostport.to_owned()))
            }
            _ => {
                Err("expected udp://host:port, unix:///path or an absolute socket path".to_owned())
            }
        }
    }
}
