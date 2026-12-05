//! The configuration model: plain serde types with `deny_unknown_fields`, defaults and a JSON
//! schema. Everything is `Clone + PartialEq` so two configs can be diffed.

mod adapter;
mod align;
mod auth;
mod cas;
mod clients;
mod cluster;
mod custom_table;
mod defaults;
mod drm;
mod dvr;
mod epg;
mod fallback;
mod filter;
mod hooks;
mod input;
mod link;
mod monitoring;
mod multiplex;
mod net;
mod node;
mod output;
mod pid;
mod provisioning;
mod push;
mod quality;
mod rist;
mod rtmp;
mod rtsp;
mod settings;
mod srt;
mod stream;
mod t2mi;
mod transcode;
mod ui;
mod webrtc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use adapter::{
    Adapter, AdapterCi, AdapterType, Annex, BandChoice, CableModulation, CiTsNode, Diseqc,
    DiseqcOrder, DvbcTune, Dvbs2Tune, DvbsTune, Dvbt2Tune, DvbtTune, Fec, GuardInterval, Hierarchy,
    IF_MAX_MHZ, IF_MIN_MHZ, Lnb, LnbBands, LnbTone, LnbType, LnbVoltage, PLS_CODE_MAX,
    PidFilterMode, Pilot, Pls, PlsMode, Polarization, Rolloff, SatModulation, Satip,
    SatipTransport, TerrModulation, ToneBurst, TransmissionMode, Tune, Unicable, UnicableLetter,
    UnicablePosition, parse_hex_command,
};
pub use align::{
    AlignDefaults, AlignRetarget, EffectiveAlign, StreamAlign, aligned_stable_delay_s,
    aligned_stable_max_delay_s, effective_align, resolve_align_with,
};
pub use auth::{
    ApiToken, Auth, AuthBackend, AuthFormat, AuthMethod, AuthOnError, HttpAuthBackend,
    OnViewerLimit, PlayPolicy, PlayRequire, Require2fa, Role, SignedAuthBackend, SigningAlg,
    SigningKey, StaticAuthBackend, StaticToken, StaticUser, User, UserTotp, ViewerLimits,
};
pub use cas::{
    BissChecksum, BissDescramble, BissEDescramble, BissScramble, CaMode, Caid, CamDescramble,
    CamMode, Cas, CasFail, CiDescramble, DEFAULT_NEWCAMD_DES_KEY, Descramble, DescrambleSource,
    Ecmg, EffectiveDescramble, Emmg, EmmgProtocol, NoDescramble, OnMissingKey, OutputScramble,
    Scramble, ScrambleAlgorithm, ScrambleCas, ScramblePids, Softcam, SoftcamType, SuperCasId,
    effective_descramble, hex_bytes,
};
pub use clients::{
    KnownClient, KnownPlayer, MAX_CLIENT_DESCRIPTION, MAX_CLIENT_MATCHES, MAX_CLIENT_NAME,
    MAX_CLIENT_PATTERN, MAX_CLIENT_PATTERNS, MAX_KNOWN_CLIENTS, MAX_KNOWN_PLAYERS,
    MAX_PLAYER_PATTERN, MAX_PLAYER_PATTERNS, MatchCombine,
};
pub use cluster::{
    AllOrNone, BalancerSettings, BalancerZone, Cluster, ClusterGroup, ClusterNode, ClusterRole,
    ClusterStandby, ClusterSync, ClusterTls, ClusterTransport, DvrFallback, DvrPlacement, Hop,
    HopSource, MAX_BALANCER_ZONES, MAX_CLUSTER_NODES, MAX_DVR_REPLICAS, MAX_GPU_UPGRADE_AFTER_S,
    MAX_LEASE_MS, MAX_PLACEMENT_PRIORITY, MAX_STANDBY_DEAD_AFTER_MS, MAX_STANDBY_PREEMPT_DELAY_MS,
    MAX_STANDBY_WITNESSES, MAX_TRANSPORT_RULES, MIN_CLUSTER_SECRET_LEN, MIN_GPU_UPGRADE_AFTER_S,
    MIN_LEASE_MS, MIN_STANDBY_DEAD_AFTER_MS, MuxPlacement, NodeCapacity, NodeDvr, NodeRecord,
    NodeSelection, NodeSync, NoneKeyword, RebalanceMode, SchedulerSettings, StreamPart,
    StreamPlacement, TranscoderPlacement, TransportRule, WitnessTarget, ZONE_SELECTOR,
};
pub use custom_table::{
    AitApplicationDef, AitDef, AppNameDef, AppProfileDef, BatDef, CatDef, ContentEntryDef,
    CustomTable, CustomTableMode, DescriptorDef, EitDef, EitEventDef, ExtendedEventItemDef,
    GenericLongDef, GenericShortDef, HttpUrlDef, LanguageEntryDef, LcnEntryDef,
    LocalTimeOffsetRegionDef, NitDef, ParentalRatingDef, PatDef, PatProgram, PmtDef, PmtStreamDef,
    SdtDef, SdtServiceDef, ServiceListEntryDef, TableDef, TdtDef, TotDef, TransportStreamDef,
};
pub use drm::{
    ClearKeyLicence, CpixDrmProvider, CpixPreset, DrmConfig, DrmProvider, DrmScheme, DrmSystem,
    KeyFetch, OutputDrm, PlayreadyDrmProvider, ProviderTls, PsshData, StaticDrmProvider, StaticKey,
    WidevineDrmProvider,
};
pub use dvr::{
    DvrOnFull, DvrProgrammeFiles, DvrSettings, DvrSync, DvrSyncFrom, DvrSyncKeyword, DvrSyncMode,
    ProgrammeFileFormat, StreamDvr,
};
pub use epg::{
    AllKeyword, EpgChannels, EpgCharset, EpgConfig, EpgDefaults, EpgExport, EpgResolved,
    EpgServices, EpgSource, EpgSourceType, EpgTables, StreamEpg,
};
pub use fallback::{Fallback, FallbackFile, FallbackGammity, FallbackImage};
pub use filter::{Component, ComponentFilter, StreamCluster, TableKind};
pub use hooks::{
    AlertEnrich, AlertEnrichHook, BalancerRedirect, ConfigChangeOrigin, ConfigChangedHook,
    ConfigChangedInclude, ConfigValidateHook, DEFAULT_EXEC_CONCURRENCY, DEFAULT_URL_CONCURRENCY,
    EpgFetchHook, HookEndpoint, HookExec, HookScripts, Hooks, InputResolve, InputResolveHook,
    InputSelect, InputSelectHook, MAX_EXEC_ARG_LEN, MAX_EXEC_ARGS, MAX_EXEC_CONCURRENCY,
    MAX_EXEC_ENV, MAX_RESOLVE_PARAM_LEN, MAX_RESOLVE_PARAMS, MAX_SESSION_BATCH,
    MAX_URL_CONCURRENCY, OutputResolve, OutputResolveHook, PlayRedirectHook, RecordDoneHook,
    RecordUnit, RedirectCacheKey, ResolveOnError, Scte35Decide, Scte35DecideHook,
    SessionEventsHook, SessionHookEvent, SourceDiscoverHook, StreamMetadataHook, ValidateOnError,
};
pub use input::{
    CAPTURE_RENDITION, CaptureFormat, CaptureInput, DvbInput, FallbackInput, FallbackSource,
    FileInput, FilePace, GammityDvrMirror, GammityInput, GammityMirror, HlsIndex, HlsInput,
    HlsMaxBandwidth, HlsVariant, HlsVariantName, HttpInput, ImageAudioCodec, ImageInput, Input,
    InputGuard, PcapInput, RtmpInput, RtmpMode, RtspInput, RtspTracks, RtspTransport, SrtInput,
    SrtMode, StableMode, StableRefill, StreamInput, TranscodeInput, UdpInput, inline_upstream_id,
};
pub use link::{
    Link, LinkMirror, LinkOutput, LinkPeer, LinkPull, LinkSelector, LinkShare, LinkSrt,
    LinkStreams, LinkStreamsKeyword, LinkTransport, LinkUpstream, MAX_LINK_HOPS, MAX_LINK_MIRRORS,
    MAX_LINK_PEERS, MAX_LINK_UPSTREAMS, MIN_LINK_KEY_LEN, MirrorOnDemand, link_srt_output,
    link_srt_passphrase_matches, srt_output_callable,
};
pub use monitoring::{
    AlertRouting, AlertRule, AlertSeverity, EmailExporter, EmailTls, Exporter, InfluxApi,
    InfluxExporter, Monitoring, OpsgenieExporter, OpsgenieRegion, PagerDutyExporter, QuietHours,
    RuleMetric, RuleOp, RuleScope, SlackExporter, SlackStyle, TeamsExporter, TelegramExporter,
    Tr101290Alerts, WebhookEvent, WebhookExporter, ZabbixExporter,
};
pub use multiplex::{
    CableDelivery, CableModulation as MuxCableModulation, CodeRate, Constellation, Delivery,
    FecInner, GuardInterval as MuxGuardInterval, LcnMode, Multiplex, MuxEit, MuxNit, MuxPids,
    MuxService, MuxSi, MuxTime, MuxTot, NitMode, NitScope, PidMode,
    Polarization as MuxPolarization, RollOff, SatModulation as MuxSatModulation, SatelliteDelivery,
    ServiceEit, TerrestrialDelivery, TransmissionMode as MuxTransmissionMode, WestEast,
};
pub use net::{Cidr, IpRule, RtpMode};
pub use node::{
    Authored, Made, ManagedNode, Marked, MirrorCeiling, Node, NodeManage, NodeMark, NodeTake,
    NodeTakeStreams, Relation, TAKE_RULE_PREFIX,
};
pub use output::{
    DashAdMarkers, DashOutput, HlsAdMarkers, HlsContainer, HlsEncryption, HlsEncryptionMethod,
    HlsKeyServer, HlsLowLatency, HlsOutput, HttpTsOutput, IcecastOutput, ModulatorBackendKind,
    ModulatorModulation, ModulatorOutput, ModulatorStandard, Output, OutputStage, OutputStandby,
    PreviewMode, PreviewOutput, PreviewSource, RtmpAdMarkers, RtmpOutput, RtmpOutputMode,
    SrtOutput, SubtitleConfig, SubtitleFormat, SubtitleInsert, SubtitleMode, SubtitleTrack,
    SubtitleTracks, Subtitles, TsSubtitles, UdpOutput, check_packetfilter, parse_hhmm,
};
pub use pid::{
    CODEC_NAMES, CODECS, ISO_639_1, MAX_PID, PidSelector, SELECTOR_PATTERN, SelectKind,
    StreamSelect, codec_canonical, normalize_lang,
};
pub use provisioning::{
    DiscoverSource, MAX_PROVISION_CHANNELS, MAX_PROVISION_IGNORE, MetadataSource, ProvisionApply,
    ProvisionField, ProvisionOnMissing, Provisioned, Provisioning, ProvisioningSource,
};
pub use push::{HttpPush, HttpPushOutput, PushAuth, PushMethod};
pub use quality::{
    AudioCheck, BlackCheck, EffectiveQuality, FreezeCheck, LoudnessCheck, QualityDefaults,
    SilenceCheck, StreamQuality, VideoCheck, defaults as quality_defaults,
};
pub use rist::{
    RIST_BUFFER_RANGE_MS, RIST_MAX_PEERS, RIST_MAX_SECRET_LEN, RIST_MAX_SRP_LEN, RIST_MAX_USERS,
    RistAes, RistInput, RistLink, RistMode, RistOutput, RistPath, RistPeer, RistProfile, RistUser,
};
pub use rtmp::{RtmpConfig, RtmpListener};
pub use rtsp::{RtspConfig, RtspListener, RtspOutput};
pub use settings::{
    AuditSettings, ConfigHistorySettings, GeoIpSettings, HttpConfig, Listener, ListenerRole,
    LogFile, LogFormat, LogLevel, LogRotate, Logging, MediaSettings, NetSettings, Playlist,
    PlaylistOutput, ServiceDefaults, SessionStats, Settings, SubtitleSettings, Syslog,
    SyslogFacility, SyslogTarget, Tls, TlsAcme, UpdateSettings,
};
pub use srt::{
    MAX_SRT_PATH_WEIGHT, MAX_SRT_PATHS, SrtBonding, SrtIpVersion, SrtPath, SrtSharedConfig,
    srt_route_key,
};
pub use stream::{
    Backup, BackupMode, EffectiveFailover, FailOn, Failover, Languages, OnAllFailed, OnDemand,
    PassDrop, PidLayout, PidMapEntry, Processing, Psi, PsiMode, Scte35, ServiceInfo, Stream,
    StreamTot, TdtMode, Timestamps, default_initial_delay_s, default_no_data_after_ms,
    parse_fixed_offset,
};
pub use webrtc::{IceServer, WebRtcConfig, WebRtcOutput};

pub use t2mi::{T2MI_PID_MAX, T2MI_PID_MIN, T2mi};
pub use transcode::{
    AudioCodec, AudioLoudness, AudioProfile, AudioTrack, Burn, BurnBox, BurnKind, ChannelLayout,
    CopyMarker, Crop, DecodeMode, Deinterlace, DeinterlaceRate, Fps, GpuLimit, HwKind, Interlace,
    Logo, LogoWhen, NodeProfileOverride, NodeTranscoding, Offset, OnFull, PassThrough, PixFmt,
    Position, RateControl, Rendition, RenditionOverride, Resize, StreamTranscode,
    TranscodeFallback, TranscodeProfile, TranscodeRecord, Transcoder, TranscodingSettings, Video,
    VideoCodec, VideoEncode, VideoOverride,
};
pub use ui::{UiConfig, UiFeatures, UiServer};

/// The schema version this build understands.
pub const SCHEMA_VERSION: u32 = 1;

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Path or URL of the JSON schema, for editors.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Schema version; currently `1`.
    pub version: u32,
    /// Process-wide settings.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<Settings>)]
    pub settings: Settings,
    /// HTTP listeners.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<HttpConfig>)]
    pub http: HttpConfig,
    /// Authentication and default stream access.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<Auth>)]
    pub auth: Auth,
    /// Dashboard/API users.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<User>,
    /// API tokens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_tokens: Vec<ApiToken>,
    /// Logging.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<Logging>)]
    pub logging: Logging,
    /// EPG sources and defaults.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<EpgConfig>)]
    pub epg: EpgConfig,
    /// Export of metrics and events to monitoring systems.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<Monitoring>)]
    pub monitoring: Monitoring,
    /// The streams.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streams: Vec<Stream>,
    /// DVB adapters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<Adapter>,
    /// Softcam servers that supply control words to `descramble` of type `cam`. Descrambling
    /// is only lawful for content you hold the rights to or have the provider's permission
    /// for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub softcam: Vec<Softcam>,
    /// Conditional access systems for DVB Simulcrypt scrambling (`scramble` of a stream).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cas: Vec<Cas>,
    /// Which key source unlocks the channels that set none of their own. Choose None to switch
    /// descrambling off.
    ///
    /// This is the default of every input that has none of its own and whose adapter has none:
    /// `biss`, `biss_e`, `cam`, or `ci` (which only the `dvb` inputs use). The chain for an
    /// input is its own `descramble`, then (`dvb` inputs) its adapter's, then this one;
    /// `{ "type": "none" }` at a level ends the chain there. Descrambling is only lawful for
    /// content you hold the rights to or have the provider's permission for; see docs/cas.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descramble: Option<Descramble>,
    /// Multiplexes: several streams combined into one constant-bitrate MPTS.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub multiplexes: Vec<Multiplex>,
    /// Dashboard settings.
    #[serde(default, skip_serializing_if = "crate::nodes::ui_unwritten")]
    #[schemars(transform = defaults::default_schema::<UiConfig>)]
    pub ui: UiConfig,
    /// The RTMP server that publishers connect to (inputs of type `rtmp`, mode `listener`).
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<RtmpConfig>)]
    pub rtmp: RtmpConfig,
    /// The RTSP playback server that players connect to (outputs of type `rtsp`).
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<RtspConfig>)]
    pub rtsp: RtspConfig,
    /// The WebRTC server (WHEP playback, outputs of type `webrtc`): its UDP port and the
    /// addresses it announces to viewers.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<WebRtcConfig>)]
    pub webrtc: WebRtcConfig,
    /// The shared SRT port: one UDP port for every `srt` output with `shared: true`; callers
    /// pick the stream with their SRT stream id. See docs/srt-shared-port.md.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<SrtSharedConfig>)]
    pub srt: SrtSharedConfig,
    /// Transcoders: one ffmpeg process each that turns a stream into a ladder of renditions
    /// (inputs of type `transcode` make a rendition a stream).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcoders: Vec<Transcoder>,
    /// Reusable transcoder settings that `transcoders[].profile` points at.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcode_profiles: Vec<TranscodeProfile>,
    /// Every other gammity server and what it is to this one (`relation`): `upstream` (this
    /// server takes channels from it), `downstream` (it takes channels from this server),
    /// `neighbor` (a member of this server's cluster, this server included) or `managed` (only
    /// opened from this dashboard). See docs/nodes.md. The older spelling (`link.upstreams`,
    /// `link.peers`, `cluster.nodes`, `ui.servers`) stays valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<Node>,
    /// The cluster this node belongs to. Without it gammity is a single
    /// server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<Cluster>,
    /// The gammity link: which peers may read which streams of this server over
    /// `/link/v1/`. Without peers nothing is offered.
    #[serde(default, skip_serializing_if = "crate::nodes::link_unwritten")]
    pub link: Link,
    /// DRM: the key providers that HLS (fMP4) and DASH outputs with `drm` take their
    /// keys from. See docs/drm.md.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    pub drm: DrmConfig,
    /// Hooks: external HTTP endpoints (or, when scripts are switched on in the config file,
    /// local scripts) that gammity asks for an input's address, for a verdict on a config
    /// change, or for a guide. See docs/hooks.md.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<Hooks>)]
    pub hooks: Hooks,
    /// Provisioning: sources that create and update streams from an external list, such as a
    /// provider's channels. See docs/hooks-source-discover.md.
    #[serde(default, skip_serializing_if = "defaults::is_default")]
    #[schemars(transform = defaults::default_schema::<Provisioning>)]
    pub provisioning: Provisioning,
    /// `nodes` as [`Config::resolve`] last resolved it: what tells a change made on a runtime
    /// list apart from one made on `nodes[]`. Not part of the config's value.
    #[serde(skip)]
    #[schemars(skip)]
    #[doc(hidden)]
    pub resolved: crate::nodes::Baseline,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema: None,
            version: SCHEMA_VERSION,
            settings: Settings::default(),
            http: HttpConfig::default(),
            auth: Auth::default(),
            users: Vec::new(),
            api_tokens: Vec::new(),
            logging: Logging::default(),
            epg: EpgConfig::default(),
            monitoring: Monitoring::default(),
            streams: Vec::new(),
            adapters: Vec::new(),
            softcam: Vec::new(),
            cas: Vec::new(),
            descramble: None,
            multiplexes: Vec::new(),
            ui: UiConfig::default(),
            rtmp: RtmpConfig::default(),
            rtsp: RtspConfig::default(),
            webrtc: WebRtcConfig::default(),
            srt: SrtSharedConfig::default(),
            transcoders: Vec::new(),
            transcode_profiles: Vec::new(),
            nodes: Vec::new(),
            cluster: None,
            link: Link::default(),
            drm: DrmConfig::default(),
            hooks: Hooks::default(),
            provisioning: Provisioning::default(),
            resolved: crate::nodes::Baseline::default(),
        }
    }
}

impl Config {
    /// Find a stream by id.
    #[must_use]
    pub fn stream(&self, id: &str) -> Option<&Stream> {
        self.streams.iter().find(|s| s.id == id)
    }

    /// The descrambling in force for `input` and where it comes from: see
    /// [`effective_descramble`](cas::effective_descramble).
    #[must_use]
    pub fn effective_descramble<'a>(&'a self, input: &'a Input) -> Option<EffectiveDescramble<'a>> {
        effective_descramble(input, &self.adapters, self.descramble.as_ref())
    }

    /// The descrambling that applies to `input`: its own `descramble`, else (for a `dvb` input)
    /// the `descramble` of its adapter, else the global default, else none.
    #[must_use]
    pub fn input_descramble<'a>(&'a self, input: &'a Input) -> Option<&'a Descramble> {
        self.effective_descramble(input).map(|e| e.descramble)
    }

    /// Find a softcam by id.
    #[must_use]
    pub fn softcam(&self, id: &str) -> Option<&Softcam> {
        self.softcam.iter().find(|s| s.id == id)
    }

    /// Find a CA system by id.
    #[must_use]
    pub fn cas_system(&self, id: &str) -> Option<&Cas> {
        self.cas.iter().find(|c| c.id == id)
    }

    /// Find a transcoder by id.
    #[must_use]
    pub fn transcoder(&self, id: &str) -> Option<&Transcoder> {
        self.transcoders.iter().find(|t| t.id == id)
    }

    /// Find a transcode profile by id.
    #[must_use]
    pub fn transcode_profile(&self, id: &str) -> Option<&TranscodeProfile> {
        self.transcode_profiles.iter().find(|p| p.id == id)
    }

    /// Find a multiplex by id.
    #[must_use]
    pub fn multiplex(&self, id: &str) -> Option<&Multiplex> {
        self.multiplexes.iter().find(|m| m.id == id)
    }

    /// Serialize in the canonical form: fixed key order, two-space indent, defaults omitted,
    /// trailing newline. Serializing the same config twice gives identical bytes.
    #[must_use]
    pub fn to_canonical_json(&self) -> String {
        // Serializing plain data into a String cannot fail.
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }
}
