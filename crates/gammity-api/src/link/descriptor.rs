//! The descriptor of a stream (AD-72 point 4): what a peer learns about it.
//!
//! The descriptor is a **hand-built whitelist document**, never a view of the config. The
//! split is deliberate:
//!
//! - [`FixedFacts`] are named fields copied out of the config once per config (name, tags,
//!   the guide's language, the segment length, ...). The copy is the whitelist: a field that
//!   is not named here cannot reach a peer, whatever the config grows later.
//! - [`DynamicFacts`] are named fields of the runtime state of the moment (on air, bitrate,
//!   the service and tracks the analyzer saw, the recorded ranges).
//! - [`build`] is a pure function of both, the peer's effective share, the generation numbers
//!   and the instance id. It never formats a URL from config except the absolute logo URL.
//!
//! The types of the answer ([`crate::dto::LinkDescriptor`] and friends) hold no field of a
//! secret, input, output or play-policy type, and the leak test (`tests/link_leak.rs` of the
//! `gammity` crate) plants markers in every such place of a config and scans every link
//! answer for them.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use gammity_config::model::{
    Component, ComponentFilter, Config, EpgCharset, LinkShare, LinkSrt, LinkTransport, Output,
    PidSelector, PreviewMode, PreviewSource, PsiMode, SelectKind, Stream, StreamEpg, TableKind,
    TdtMode,
};

use super::grants::{self, ShareSet};
use crate::dto::{
    LinkDescriptor, LinkDvrBlock, LinkEpgBlock, LinkFilterBlock, LinkFilterRule, LinkHints,
    LinkPreviewBlock, LinkService, LinkStateBlock, LinkStreamMeta, LinkTrack, LinkTransportOffer,
};
use crate::link::PREFIX;

/// Version of the descriptor format.
pub const DESCRIPTOR_VERSION: u32 = 1;

/// Largest descriptor, in bytes of JSON.
pub const MAX_DESCRIPTOR_BYTES: usize = 64 * 1024;

/// Most tracks in a service.
pub const MAX_TRACKS: usize = 32;

/// Most recorded ranges in a descriptor; older ones are merged across the smallest gaps.
pub const MAX_RANGES: usize = 256;

/// Longest text taken from the config into a descriptor, in characters.
const MAX_TEXT: usize = 256;
/// Longest logo URL.
const MAX_URL: usize = 2048;
/// Most tags.
const MAX_LIST: usize = 32;
/// Longest tag taken from the config, in characters.
const MAX_ITEM: usize = 64;

/// Suggested seconds without data before a pull is given up.
const HINT_TIMEOUT_S: u32 = 10;

/// SRT latency offered when the stream has no `link` output.
const DEFAULT_SRT_LATENCY_MS: u32 = 200;

/// What the maximum bitrate hint is rounded up to, in kbit/s.
const MAX_BITRATE_STEP_KBPS: u32 = 250;

pub(crate) fn clip(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

fn clip_list(list: &[String]) -> Vec<String> {
    list.iter()
        .take(MAX_LIST)
        .map(|s| s.chars().take(MAX_ITEM).collect())
        .collect()
}

/// The logo as an absolute `http(s)` URL, or `None` (a file path never travels, and nothing
/// that is not a plain URL).
fn logo_url(logo: Option<&str>) -> Option<String> {
    let logo = logo?.trim();
    let lower = logo.to_ascii_lowercase();
    let ok = (lower.starts_with("http://") || lower.starts_with("https://"))
        && logo.len() <= MAX_URL
        && !logo.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then(|| logo.to_owned())
}

fn charset_name(charset: EpgCharset) -> &'static str {
    match charset {
        EpgCharset::Utf8 => "utf-8",
        EpgCharset::Iso8859_1 => "iso-8859-1",
        EpgCharset::Iso6937 => "iso-6937",
    }
}

/// The guide settings of a stream, as the descriptor shows them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FixedEpg {
    /// Id of the guide source (only to look the channel up; never in a descriptor).
    pub source: String,
    /// Channel id in that source (only to look the channel up).
    pub channel: String,
    /// Language of the guide.
    pub language: String,
    /// Character set of the generated EIT.
    pub charset: &'static str,
    /// Days of schedule.
    pub days: u32,
    /// The config makes the stream carry EIT (present/following or schedule).
    pub eit_configured: bool,
    /// The config makes the stream carry TDT/TOT (it generates them).
    pub tot_configured: bool,
}

/// The preview of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FixedPreview {
    /// Seconds between pictures.
    pub interval_s: u32,
    /// Width in pixels.
    pub width: u32,
}

/// The archive of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FixedDvr {
    /// Retention in hours.
    pub retention_h: Option<u32>,
    /// Segment length in seconds.
    pub segment_s: u32,
}

/// The fields of a stream that come from the config, copied by name. Rebuilt when the config
/// changes, shared between ticks otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FixedFacts {
    /// Stream id.
    pub id: String,
    /// Display name (the id when the config has none).
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// Category.
    pub category: Option<String>,
    /// Tags.
    pub tags: Vec<String>,
    /// Guide id for playlists.
    pub tvg_id: Option<String>,
    /// Logo, only a plain `http(s)` URL.
    pub logo_url: Option<String>,
    /// The stream runs on demand.
    pub on_demand: bool,
    /// The HTTP-TS transport is offered.
    pub http_ts: bool,
    /// The SRT port to offer, when the transport is offered and exists.
    pub srt_port: Option<u16>,
    /// SRT latency offered, in milliseconds.
    pub srt_latency_ms: u32,
    /// The SRT port is the stream's own `srt` output (`link.srt: outputs`), not the listener
    /// of the link.
    pub srt_via_output: bool,
    /// A caller needs the link SRT passphrase (`link.srt_passphrase`).
    pub srt_passphrase: bool,
    /// `link.srt: outputs` and the stream has no `srt` output the link can offer: a subscriber
    /// asked to pull over SRT takes HTTP-TS instead.
    pub srt_http_fallback: bool,
    /// The guide, when the stream has one.
    pub epg: Option<FixedEpg>,
    /// The preview, when the stream has an enabled preview output.
    pub preview: Option<FixedPreview>,
    /// The archive, when the stream records or relays catch-up from its own upstream.
    pub dvr: Option<FixedDvr>,
    /// Segment target of the first enabled HLS output.
    pub hls_segment_s: Option<u32>,
    /// Inside a cluster: the stage this node runs the stream as (`local` for a stream of its
    /// own config, the job's stage once the scheduler assigns stages); `None` outside one.
    pub stage: Option<String>,
}

/// The codecs of the video and audio tracks the analyzer saw, each once, in track order (for
/// the stream pickers; task 15.4).
#[must_use]
pub fn codecs(facts: &StreamFacts) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(service) = &facts.dynamic.service {
        for t in &service.tracks {
            if matches!(t.kind, "video" | "audio") && !t.codec.is_empty() && !out.contains(&t.codec)
            {
                out.push(t.codec.clone());
            }
        }
    }
    out
}

impl FixedFacts {
    /// Copies the whitelisted fields of `stream` out of `config`, with `link.srt_port` as
    /// the port of the SRT listener.
    #[must_use]
    pub fn from_config(config: &Config, stream: &Stream) -> Self {
        Self::with_srt_port(
            config,
            stream,
            config.link.srt_port.filter(|port| *port != 0),
        )
    }

    /// Copies the whitelisted fields of `stream` out of `config`; `listener` is the UDP port
    /// of the link SRT listener (configured or automatic), `None` while there is none.
    #[must_use]
    pub fn with_srt_port(config: &Config, stream: &Stream, listener: Option<u16>) -> Self {
        let link = grants::link_output(stream);
        let offered = |t: LinkTransport| link.is_none_or(|o| o.transports.contains(&t));
        // The SRT listener runs while there are peers or a cluster (task 15L.11); a
        // descriptor must not offer what does not exist.
        let serving = config.link.publishes() || config.cluster.is_some();
        let link_latency = link.map_or(DEFAULT_SRT_LATENCY_MS, |o| o.srt_latency_ms);
        let link_pass = config.link.srt_passphrase.as_ref();
        let (mut srt_port, mut srt_latency_ms, mut srt_via_output) = (None, link_latency, false);
        let (mut srt_passphrase, mut srt_http_fallback) = (false, false);
        if serving && offered(LinkTransport::Srt) {
            match config.link.srt_mode() {
                // The SRT listener of the link runs while there are peers or a cluster (task
                // 15L.11); a descriptor must not offer what does not exist.
                LinkSrt::Auto => {
                    srt_port = listener;
                    srt_passphrase = listener.is_some() && link_pass.is_some();
                }
                LinkSrt::Outputs => match gammity_config::model::link_srt_output(stream, link_pass)
                {
                    Some((output, encrypted)) => {
                        srt_port = Some(output.port);
                        srt_latency_ms = link_latency.max(output.latency_ms);
                        srt_via_output = true;
                        srt_passphrase = encrypted;
                    }
                    None => srt_http_fallback = true,
                },
                LinkSrt::Off => {}
            }
        }
        Self {
            id: stream.id.clone(),
            name: clip(stream.name.as_deref().unwrap_or(&stream.id)),
            description: stream.description.as_deref().map(clip),
            category: stream.category.as_deref().map(clip),
            tags: clip_list(&stream.tags),
            tvg_id: stream.tvg_id.as_deref().map(clip),
            logo_url: logo_url(stream.logo.as_deref()),
            on_demand: stream.on_demand.is_some(),
            http_ts: offered(LinkTransport::Http),
            srt_port,
            srt_latency_ms,
            srt_via_output,
            srt_passphrase,
            srt_http_fallback,
            epg: stream.epg.as_ref().map(|e| fixed_epg(config, stream, e)),
            preview: grants::offered_preview(stream).map(|p| FixedPreview {
                // How long a picture stays current: the interval of the timer, or the cache
                // time of a picture made on request.
                interval_s: match p.mode {
                    PreviewMode::OnDemand if p.source == PreviewSource::Decode => p.cache_s,
                    _ => p.interval_s,
                },
                width: p.width,
            }),
            dvr: stream
                .dvr
                .as_ref()
                .filter(|d| d.serves())
                .map(|d| FixedDvr {
                    retention_h: d.retention_h,
                    segment_s: d.segment_s,
                }),
            hls_segment_s: stream.outputs.iter().find_map(|o| match o {
                Output::Hls(h) if h.enabled => Some(h.segment_s),
                _ => None,
            }),
            stage: config
                .cluster
                .as_ref()
                .map(|_| crate::cluster::catalogue::LOCAL_STAGE.to_owned()),
        }
    }
}

fn fixed_epg(config: &Config, stream: &Stream, epg: &StreamEpg) -> FixedEpg {
    let r = epg.resolve(&config.epg.defaults);
    FixedEpg {
        source: epg.source.clone(),
        channel: epg.channel.clone(),
        language: clip(&r.language),
        charset: charset_name(r.charset),
        days: r.schedule_days,
        // The EIT is only generated when PSI is regenerated (otherwise the input's passes).
        eit_configured: epg.generates_eit()
            && (r.present_following || r.schedule)
            && stream.processing.psi.mode != PsiMode::Passthrough,
        tot_configured: stream.processing.psi.mode != PsiMode::Passthrough
            && stream.processing.psi.tdt == TdtMode::Generate,
    }
}

/// One track of the service the analyzer saw.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrackFacts {
    /// `video`, `audio`, `subtitle` or `teletext`.
    pub kind: &'static str,
    /// Lower-case codec id.
    pub codec: String,
    /// ISO 639 language.
    pub language: Option<String>,
}

/// The service in the stream, from the PAT, PMT and SDT the analyzer saw.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ServiceFacts {
    /// Program number.
    pub pnr: Option<u16>,
    /// Service name.
    pub name: Option<String>,
    /// Service provider.
    pub provider: Option<String>,
    /// Transport stream id.
    pub tsid: Option<u16>,
    /// Original network id.
    pub onid: Option<u16>,
    /// Tracks, at most [`MAX_TRACKS`].
    pub tracks: Vec<TrackFacts>,
    /// The stream carries a TOT or TDT.
    pub tot_in_ts: bool,
    /// The stream carries present/following EIT for the service.
    pub eit_in_ts: bool,
}

/// The runtime state of a stream at the moment of a tick.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DynamicFacts {
    /// On air.
    pub on_air: bool,
    /// A scrambled packet was seen.
    pub scrambled: bool,
    /// Unix seconds since when on air (volatile).
    pub since_s: Option<u64>,
    /// Bitrate of the moment (volatile).
    pub bitrate_kbps: u32,
    /// Highest bitrate since on air, rounded up (see [`quantize_peak`]).
    pub max_bitrate_kbps: Option<u32>,
    /// The service the analyzer saw.
    pub service: Option<Arc<ServiceFacts>>,
    /// Revision of the stream's channel in the guide data.
    pub epg_revision: Option<String>,
    /// State of the archive.
    pub dvr_state: Option<&'static str>,
    /// Recorded ranges in Unix seconds, at most [`MAX_RANGES`].
    pub ranges: Arc<Vec<(u64, u64)>>,
    /// Instance ids the stream passed through before this publisher.
    pub via: Vec<String>,
}

/// Everything the descriptor of one stream is built from.
#[derive(Debug, Clone)]
pub struct StreamFacts {
    /// From the config.
    pub fixed: Arc<FixedFacts>,
    /// From the runtime.
    pub dynamic: DynamicFacts,
}

impl StreamFacts {
    /// Hash of everything that moves the generation, except the recorded ranges (which move
    /// it at most once per 10 s) and the volatile `bitrate` and `since`.
    #[must_use]
    pub fn stable_hash(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.fixed.hash(&mut h);
        let d = &self.dynamic;
        d.on_air.hash(&mut h);
        d.scrambled.hash(&mut h);
        d.max_bitrate_kbps.hash(&mut h);
        d.service.hash(&mut h);
        d.epg_revision.hash(&mut h);
        d.dvr_state.hash(&mut h);
        d.via.hash(&mut h);
        h.finish()
    }

    /// Hash of the recorded ranges.
    #[must_use]
    pub fn ranges_hash(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.dynamic.ranges.hash(&mut h);
        h.finish()
    }
}

/// Rounds a bitrate peak up to the next step, so the hint moves only when a new plateau is
/// reached.
#[must_use]
pub fn quantize_peak(kbps: u32) -> u32 {
    kbps.div_ceil(MAX_BITRATE_STEP_KBPS)
        .saturating_mul(MAX_BITRATE_STEP_KBPS)
}

/// Merges the neighbouring ranges with the smallest gaps until at most [`MAX_RANGES`] are
/// left (the newest ranges stay as they are as long as possible: ties merge the older gap).
#[must_use]
pub fn limit_ranges(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    // Merge overlaps first.
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    if merged.len() <= MAX_RANGES {
        return merged;
    }
    // The gaps between range i and i + 1, smallest first; ties by age (older first).
    let mut gaps: Vec<(u64, usize)> = merged
        .windows(2)
        .enumerate()
        .map(|(i, w)| (w[1].0.saturating_sub(w[0].1), i))
        .collect();
    gaps.sort_unstable();
    let drop = merged.len() - MAX_RANGES;
    let mut join = vec![false; merged.len()];
    for (_, i) in gaps.into_iter().take(drop) {
        join[i] = true;
    }
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(MAX_RANGES);
    for (i, range) in merged.iter().enumerate() {
        match out.last_mut() {
            Some(last) if i > 0 && join[i - 1] => last.1 = range.1,
            _ => out.push(*range),
        }
    }
    out
}

/// Lower-case codec id of a codec name (`H.264` is `h264`, `AC-3` is `ac3`).
#[must_use]
pub fn codec_id(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .take(24)
        .collect()
}

/// Builds the descriptor of a stream for a peer whose effective share is `share`.
///
/// `generation` and `ranges_generation` come from the generation registry, `instance` is the
/// id of this publisher. Blocks are present only when `share` covers them (the share is
/// already limited to the facilities the stream has).
#[must_use]
pub fn build(
    facts: &StreamFacts,
    generation: u64,
    ranges_generation: u64,
    share: ShareSet,
    instance: &str,
) -> LinkDescriptor {
    let f = &*facts.fixed;
    let d = &facts.dynamic;
    let meta = share.contains(LinkShare::Meta);
    let ts = share.contains(LinkShare::Ts);
    let mut via = d.via.clone();
    if via.last().map(String::as_str) != Some(instance) {
        via.push(instance.to_owned());
    }

    let stream = if meta {
        LinkStreamMeta {
            id: f.id.clone(),
            name: Some(f.name.clone()),
            description: f.description.clone(),
            category: f.category.clone(),
            tags: f.tags.clone(),
            tvg_id: f.tvg_id.clone(),
            logo_url: f.logo_url.clone(),
        }
    } else {
        LinkStreamMeta {
            id: f.id.clone(),
            ..LinkStreamMeta::default()
        }
    };

    let service = ts.then(|| service_block(d));
    let hints = ts.then(|| LinkHints {
        cbr: None,
        max_bitrate_kbps: d.max_bitrate_kbps,
        keyframe_interval_ms: f.hls_segment_s.map(|s| s.saturating_mul(1000)),
        start_s: if f.on_demand {
            u32::try_from(gammity_core::stream::on_demand::WAKE_WAIT.as_secs()).unwrap_or(10)
        } else {
            0
        },
        timeout_s: HINT_TIMEOUT_S,
        srt_latency_ms: f.srt_latency_ms,
        srt_http_fallback: f.srt_http_fallback,
        segment_s: f.dvr.map(|v| v.segment_s).or(f.hls_segment_s),
    });
    let mut transports = Vec::new();
    if ts {
        if f.http_ts {
            transports.push(LinkTransportOffer {
                kind: "http_ts".to_owned(),
                path: Some(format!("{PREFIX}/streams/{}/ts", f.id)),
                port: None,
                latency_ms: None,
                passphrase: None,
            });
        }
        if let Some(port) = f.srt_port {
            transports.push(LinkTransportOffer {
                kind: if f.srt_via_output {
                    "srt_output"
                } else {
                    "srt"
                }
                .to_owned(),
                path: None,
                port: Some(port),
                latency_ms: Some(f.srt_latency_ms),
                passphrase: f.srt_passphrase.then_some(true),
            });
        }
    }

    let epg = f
        .epg
        .as_ref()
        .filter(|_| share.contains(LinkShare::Epg))
        .map(|e| LinkEpgBlock {
            revision: d.epg_revision.clone().unwrap_or_default(),
            channel: f.id.clone(),
            language: e.language.clone(),
            charset: Some(e.charset.to_owned()),
            days: e.days,
            eit_in_ts: e.eit_configured || d.service.as_ref().is_some_and(|s| s.eit_in_ts),
            tot_in_ts: e.tot_configured || d.service.as_ref().is_some_and(|s| s.tot_in_ts),
        });
    let preview = f
        .preview
        .filter(|_| share.contains(LinkShare::Preview))
        .map(|p| LinkPreviewBlock {
            interval_s: p.interval_s,
            width: p.width,
            path: format!("{PREFIX}/streams/{}/preview.jpg", f.id),
        });
    let dvr = f
        .dvr
        .filter(|_| share.contains(LinkShare::Dvr) || share.contains(LinkShare::DvrMirror))
        .map(|v| LinkDvrBlock {
            state: d.dvr_state.unwrap_or("starting").to_owned(),
            ranges_generation,
            ranges: d.ranges.iter().copied().collect(),
            retention_h: v.retention_h,
            segment_s: v.segment_s,
            thumbnails: false,
            mirror: share.contains(LinkShare::DvrMirror),
            base: format!("{PREFIX}/streams/{}/dvr/", f.id),
        });

    LinkDescriptor {
        v: DESCRIPTOR_VERSION,
        generation,
        instance: instance.to_owned(),
        via,
        stream,
        state: LinkStateBlock {
            on_air: d.on_air,
            on_demand: f.on_demand,
            since: d.since_s,
            bitrate_kbps: d.bitrate_kbps,
            stage: f.stage.clone(),
        },
        service,
        hints,
        transports,
        epg,
        preview,
        dvr,
        filter: None,
    }
}

/// Applies the component filters of a peer's pull (the stream's `link` output filter and the
/// peer's own, `filters`) to its descriptor: the `filter` block says what is removed, the
/// tracks that a filter removes leave `service.tracks`, `epg.eit_in_ts` is false when the
/// filter removes either EIT kind (the subscriber then generates the whole EIT, see 15L.6's
/// `derive`) and `epg.tot_in_ts` when it removes both time tables. Only with the `ts` share.
pub fn apply_filter(d: &mut LinkDescriptor, filters: &[&ComponentFilter]) {
    let filters: Vec<&ComponentFilter> =
        filters.iter().copied().filter(|f| !f.is_empty()).collect();
    if filters.is_empty() || d.service.is_none() {
        return;
    }
    let passes = |t: TableKind| filters.iter().all(|f| f.passes_table(t));
    let removed: Vec<String> = TableKind::ALL
        .into_iter()
        .filter(|t| !passes(*t))
        .map(|t| t.as_str().to_owned())
        .collect();
    if let Some(service) = &mut d.service {
        let all = service.tracks.clone();
        let mut kept = Vec::new();
        for (i, t) in all.iter().enumerate() {
            if filters.iter().all(|f| track_passes(f, &all, i)) {
                kept.push(t.clone());
            }
        }
        service.tracks = kept;
    }
    if let Some(epg) = &mut d.epg {
        // The flag composes with what the stream carries (task 15L.6): it can only be cleared.
        // Any removed EIT kind clears it, because a subscriber that generates EIT replaces the
        // EIT of the input as a whole: it then sends present/following and schedule itself.
        if !passes(TableKind::EitPf) || !passes(TableKind::EitSchedule) {
            epg.eit_in_ts = false;
        }
        if !passes(TableKind::Tdt) && !passes(TableKind::Tot) {
            epg.tot_in_ts = false;
        }
    }
    let names = |list: &[Component]| list.iter().map(ToString::to_string).collect();
    d.filter = Some(LinkFilterBlock {
        scope: "ts".to_owned(),
        rules: filters
            .iter()
            .map(|f| LinkFilterRule {
                drop: names(&f.drop),
                keep: names(&f.keep),
            })
            .collect(),
        removed_tables: removed,
    });
}

/// Whether track `i` of `all` passes `f`.
fn track_passes(f: &ComponentFilter, all: &[LinkTrack], i: usize) -> bool {
    let named = |list: &[Component]| list.iter().any(|c| track_matches(c, all, i));
    !named(&f.drop) && (f.keep.is_empty() || named(&f.keep))
}

/// Whether track `i` of `all` is one a component selects.
fn track_matches(c: &Component, all: &[LinkTrack], i: usize) -> bool {
    let Component::Es(sel) = c else {
        return false;
    };
    // Fallbacks: the first alternative that names any track decides.
    let alts = sel.alternatives();
    let chosen = alts
        .iter()
        .find(|a| (0..all.len()).any(|j| selector_matches_track(a, all, j)))
        .or_else(|| alts.last());
    chosen.is_some_and(|a| selector_matches_track(a, all, i))
}

/// Whether track `i` of `all` is one a single (non-fallback) selector selects.
fn selector_matches_track(sel: &PidSelector, all: &[LinkTrack], i: usize) -> bool {
    let Some(t) = all.get(i) else {
        return false;
    };
    if let PidSelector::Codec(name) = sel {
        return codec_id(name) == t.codec;
    }
    // The descriptor lists video, audio, subtitle and teletext tracks only (see
    // `facts::service_of`): SCTE-35 and other data streams are never tracks, so those
    // selectors have nothing to narrow. A PID number, `pmt` and `pcr` name no track.
    let Some(s) = sel.as_select() else {
        return false;
    };
    let kind = match s.kind {
        SelectKind::Video => "video",
        SelectKind::Audio => "audio",
        SelectKind::Subtitle => "subtitle",
        SelectKind::Teletext => "teletext",
        SelectKind::Data | SelectKind::Scte35 => return false,
    };
    let parts = |t: &LinkTrack| {
        t.kind == kind
            && s.codec.as_deref().is_none_or(|c| codec_id(c) == t.codec)
            && s.lang.as_deref().is_none_or(|l| {
                let want: Option<[u8; 3]> = l.as_bytes().try_into().ok();
                let have: Option<[u8; 3]> =
                    t.language.as_deref().and_then(|x| x.as_bytes().try_into().ok());
                matches!((want, have), (Some(w), Some(h)) if gammity_core::stream::stages::lang_eq(w, h))
            })
    };
    if !parts(t) {
        return false;
    }
    match s.index {
        // The position counts the tracks before this one that match the other parts.
        Some(n) => {
            all.get(..i)
                .map_or(0, |before| before.iter().filter(|b| parts(b)).count())
                == usize::try_from(n).unwrap_or(usize::MAX)
        }
        None => true,
    }
}

fn service_block(d: &DynamicFacts) -> LinkService {
    let Some(s) = d.service.as_deref() else {
        return LinkService {
            scrambled: d.scrambled,
            ..LinkService::default()
        };
    };
    LinkService {
        pnr: s.pnr,
        name: s.name.clone(),
        provider: s.provider.clone(),
        tsid: s.tsid,
        onid: s.onid,
        scrambled: d.scrambled,
        tracks: s
            .tracks
            .iter()
            .take(MAX_TRACKS)
            .map(|t| LinkTrack {
                kind: t.kind.to_owned(),
                codec: t.codec.clone(),
                width: None,
                height: None,
                fps: None,
                language: t.language.clone(),
            })
            .collect(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixed(extra: &str) -> Arc<FixedFacts> {
        let config: Config = serde_json::from_str(&format!(
            r#"{{ "version": 1, "link": {{ "peers": [] }}, "streams": [ {{
                "id": "ch1", "name": "Channel 1", "description": "d", "category": "tv",
                "tags": ["hd"], "tvg_id": "ch1.example", "logo": "https://cdn.example.net/ch1.png",
                "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                "epg": {{ "source": "s", "channel": "c" }},
                "dvr": {{ "retention_h": 168 }},
                "outputs": [ {{ "type": "preview", "id": "pv" }}, {{ "type": "link", "id": "l" }},
                             {{ "type": "hls", "id": "h" }} ] {extra} }} ] }}"#
        ))
        .unwrap();
        Arc::new(FixedFacts::from_config(&config, &config.streams[0]))
    }

    fn facts() -> StreamFacts {
        StreamFacts {
            fixed: fixed(""),
            dynamic: DynamicFacts {
                on_air: true,
                since_s: Some(1_764_490_000),
                bitrate_kbps: 8120,
                max_bitrate_kbps: Some(9000),
                service: Some(Arc::new(ServiceFacts {
                    pnr: Some(1),
                    name: Some("Channel 1".into()),
                    provider: Some("example".into()),
                    tsid: Some(1),
                    onid: Some(1),
                    tracks: vec![
                        TrackFacts {
                            kind: "video",
                            codec: "h264".into(),
                            language: None,
                        },
                        TrackFacts {
                            kind: "audio",
                            codec: "aac".into(),
                            language: Some("nld".into()),
                        },
                    ],
                    tot_in_ts: true,
                    eit_in_ts: false,
                })),
                epg_revision: Some("a1b2c3".into()),
                dvr_state: Some("recording"),
                ranges: Arc::new(vec![(1_764_300_000, 1_764_490_012)]),
                via: Vec::new(),
                scrambled: false,
            },
        }
    }

    fn share(shares: &[LinkShare]) -> ShareSet {
        ShareSet::of(shares)
    }

    #[test]
    fn a_filter_is_told_and_narrows_tracks_and_guide_flags() {
        let output: ComponentFilter =
            serde_json::from_value(serde_json::json!({ "drop": ["scte35", "eit"] })).unwrap();
        let peer: ComponentFilter =
            serde_json::from_value(serde_json::json!({ "drop": ["audio:nld", "tdt", "tot"] }))
                .unwrap();
        let mut d = build(&facts(), 418, 77, ShareSet::all(), "inst");
        assert!(d.filter.is_none());
        assert!(d.epg.as_ref().unwrap().tot_in_ts);
        apply_filter(&mut d, &[&output, &peer]);
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(
            json["filter"]["rules"],
            serde_json::json!([{ "drop": ["scte35", "eit"] }, { "drop": ["audio:nld", "tdt", "tot"] }])
        );
        assert_eq!(json["filter"]["scope"], "ts");
        assert_eq!(
            json["filter"]["removed_tables"],
            serde_json::json!(["eit_pf", "eit_schedule", "tdt", "tot"])
        );
        let tracks = &d.service.as_ref().unwrap().tracks;
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].kind, "video");
        let epg = d.epg.as_ref().unwrap();
        assert!(!epg.eit_in_ts && !epg.tot_in_ts);
        // The guide flag is only ever cleared: by either EIT kind, not by other tables.
        let mut carried = build(&facts(), 418, 77, ShareSet::all(), "inst");
        carried.epg.as_mut().unwrap().eit_in_ts = true;
        let mut tdt_only = carried.clone();
        let tdt: ComponentFilter =
            serde_json::from_value(serde_json::json!({ "drop": ["tdt"] })).unwrap();
        apply_filter(&mut tdt_only, &[&tdt]);
        assert!(tdt_only.epg.as_ref().unwrap().eit_in_ts);
        assert!(
            tdt_only.epg.as_ref().unwrap().tot_in_ts,
            "the TOT still arrives"
        );
        let pf: ComponentFilter =
            serde_json::from_value(serde_json::json!({ "drop": ["eit_pf"] })).unwrap();
        apply_filter(&mut carried, &[&pf]);
        assert!(!carried.epg.as_ref().unwrap().eit_in_ts);
        // Without the ts share there is nothing to filter and nothing is told.
        let mut meta_only = build(&facts(), 418, 77, share(&[LinkShare::Meta]), "inst");
        apply_filter(&mut meta_only, &[&output]);
        assert!(meta_only.filter.is_none());
        // A keep that names no audio removes the audio track.
        let keep: ComponentFilter =
            serde_json::from_value(serde_json::json!({ "keep": ["video"] })).unwrap();
        let mut k = build(&facts(), 418, 77, ShareSet::all(), "inst");
        apply_filter(&mut k, &[&keep]);
        assert_eq!(k.service.as_ref().unwrap().tracks.len(), 1);
    }

    #[test]
    fn compound_selectors_narrow_tracks_by_every_part() {
        let track = |kind: &str, codec: &str, lang: Option<&str>| LinkTrack {
            kind: kind.to_owned(),
            codec: codec.to_owned(),
            width: None,
            height: None,
            fps: None,
            language: lang.map(str::to_owned),
        };
        let all = vec![
            track("video", "h264", None),
            track("audio", "aac", Some("dut")),
            track("audio", "mp2", Some("nld")),
            track("audio", "aac", Some("eng")),
        ];
        let picks = |sel: &str| -> Vec<usize> {
            let c: Component = sel.parse().unwrap();
            (0..all.len())
                .filter(|&i| track_matches(&c, &all, i))
                .collect()
        };
        assert_eq!(picks("audio:aac"), vec![1, 3]);
        // `dut` on the track equals `nld` in the selector.
        assert_eq!(picks("audio:aac:nld"), vec![1]);
        assert_eq!(picks("audio:nld"), vec![1, 2]);
        assert_eq!(picks("audio:nld#1"), vec![2]);
        assert_eq!(picks("audio:aac#1"), vec![3]);
        assert_eq!(picks("audio#2"), vec![3]);
        assert_eq!(picks("video#0"), vec![0]);
        assert_eq!(picks("video:hevc"), Vec::<usize>::new());
        // Fallbacks: the first alternative that names a track decides.
        assert_eq!(picks("audio:fra | audio:nld | audio"), vec![1, 2]);
        assert_eq!(picks("audio:eng | audio:nld"), vec![3]);
        assert_eq!(picks("audio:fra | teletext"), Vec::<usize>::new());
    }

    /// The transports a stream offers, for a config with `link` and a `link` output with
    /// `output` keys.
    fn offered_transports(link: &str, output: &str) -> Vec<(String, Option<u16>, Option<u32>)> {
        let config: Config = serde_json::from_str(&format!(
            r#"{{ "version": 1, "link": {link}, "streams": [ {{
                "id": "ch1",
                "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                "outputs": [ {{ "type": "link", "id": "l" {output} }} ] }} ] }}"#
        ))
        .unwrap();
        let fixed = Arc::new(FixedFacts::from_config(&config, &config.streams[0]));
        let facts = StreamFacts { fixed, ..facts() };
        build(&facts, 1, 1, ShareSet::all(), "inst")
            .transports
            .into_iter()
            .map(|t| (t.kind, t.port, t.latency_ms))
            .collect()
    }

    /// The descriptor of a stream with `outputs` next to its `link` output, under `link`.
    fn described(link: &str, outputs: &str) -> LinkDescriptor {
        let config: Config = serde_json::from_str(&format!(
            r#"{{ "version": 1, "link": {link}, "streams": [ {{
                "id": "ch1",
                "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                "outputs": [ {{ "type": "link", "id": "l" }} {outputs} ] }} ] }}"#
        ))
        .unwrap();
        let fixed = Arc::new(FixedFacts::with_srt_port(
            &config,
            &config.streams[0],
            Some(8890),
        ));
        let facts = StreamFacts { fixed, ..facts() };
        build(&facts, 1, 1, ShareSet::all(), "inst")
    }

    #[test]
    fn the_srt_mode_decides_what_is_offered_and_the_passphrase_never_travels() {
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        const PASS: &str = "cluster-srt-passphrase-1";
        let peers = format!(r#""peers": [{{ "id": "edge", "key": "{KEY}" }}]"#);
        let srt = |extra: &str| {
            format!(
                r#", {{ "type": "srt", "id": "s", "mode": "listener", "port": 9300, "latency_ms": 400 {extra} }}"#
            )
        };
        let kinds = |d: &LinkDescriptor| -> Vec<(String, Option<u16>, Option<bool>)> {
            d.transports
                .iter()
                .map(|t| (t.kind.clone(), t.port, t.passphrase))
                .collect()
        };
        let http = ("http_ts".to_owned(), None, None);
        // auto: the listener of the link, with the passphrase flag when one is set.
        let d = described(&format!("{{ {peers} }}"), &srt(""));
        assert_eq!(kinds(&d)[1], ("srt".to_owned(), Some(8890), None));
        let d = described(&format!(r#"{{ {peers}, "srt_passphrase": "{PASS}" }}"#), "");
        assert_eq!(kinds(&d)[1], ("srt".to_owned(), Some(8890), Some(true)));
        // outputs: the stream's own SRT output, at the larger latency.
        let d = described(&format!(r#"{{ {peers}, "srt": "outputs" }}"#), &srt(""));
        assert_eq!(kinds(&d)[1], ("srt_output".to_owned(), Some(9300), None));
        assert_eq!(d.transports[1].latency_ms, Some(400));
        assert!(!d.hints.as_ref().unwrap().srt_http_fallback);
        // An output with the link passphrase: offered, encrypted.
        let d = described(
            &format!(r#"{{ {peers}, "srt": "outputs", "srt_passphrase": "{PASS}" }}"#),
            &srt(&format!(r#", "passphrase": "{PASS}""#)),
        );
        assert_eq!(
            kinds(&d)[1],
            ("srt_output".to_owned(), Some(9300), Some(true))
        );
        let json = serde_json::to_string(&d).unwrap();
        assert!(!json.contains(PASS), "the passphrase never travels: {json}");
        // Another passphrase, or none while the link has one, or a caller: not offered, and
        // a subscriber that asks for SRT takes HTTP-TS.
        for (link_extra, output) in [
            (
                format!(r#", "srt_passphrase": "{PASS}""#),
                srt(r#", "passphrase": "another-passphrase""#),
            ),
            (format!(r#", "srt_passphrase": "{PASS}""#), srt("")),
            (String::new(), srt(r#", "passphrase": "another-passphrase""#)),
            (String::new(), srt(r#", "streamid": "needs-this""#)),
            (String::new(), srt(r#", "host": "127.0.0.1""#)),
            (
                String::new(),
                r#", { "type": "srt", "id": "s", "mode": "caller", "host": "192.0.2.1", "port": 9300 }"#
                    .to_owned(),
            ),
        ] {
            let d = described(
                &format!(r#"{{ {peers}, "srt": "outputs" {link_extra} }}"#),
                &output,
            );
            assert_eq!(kinds(&d), vec![http.clone()], "{output}");
            assert!(d.hints.as_ref().unwrap().srt_http_fallback, "{output}");
        }
        // off (or the older srt_port 0): HTTP only, and no fallback hint.
        for link in [
            format!(r#"{{ {peers}, "srt": "off" }}"#),
            format!(r#"{{ {peers}, "srt_port": 0 }}"#),
        ] {
            let d = described(&link, &srt(""));
            assert_eq!(kinds(&d), vec![http.clone()], "{link}");
            assert!(!d.hints.as_ref().unwrap().srt_http_fallback);
        }
    }

    #[test]
    fn srt_is_offered_only_while_the_listener_exists_and_the_output_allows_it() {
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        let peers = format!(r#""peers": [{{ "id": "edge", "key": "{KEY}" }}]"#);
        let http = ("http_ts".to_owned(), None, None);
        // No port: HTTP only.
        let only_http = offered_transports(&format!("{{ {peers} }}"), "");
        assert_eq!(only_http, vec![http.clone()]);
        // A port: SRT too, with the output's latency.
        let both = offered_transports(&format!(r#"{{ {peers}, "srt_port": 9100 }}"#), "");
        assert_eq!(
            both,
            vec![http.clone(), ("srt".to_owned(), Some(9100), Some(200))]
        );
        let slow = offered_transports(
            &format!(r#"{{ {peers}, "srt_port": 9100 }}"#),
            r#", "srt_latency_ms": 500"#,
        );
        assert_eq!(slow[1], ("srt".to_owned(), Some(9100), Some(500)));
        // The output can leave SRT out, or HTTP.
        let no_srt = offered_transports(
            &format!(r#"{{ {peers}, "srt_port": 9100 }}"#),
            r#", "transports": ["http"]"#,
        );
        assert_eq!(no_srt, vec![http]);
        let no_http = offered_transports(
            &format!(r#"{{ {peers}, "srt_port": 9100 }}"#),
            r#", "transports": ["srt"]"#,
        );
        assert_eq!(no_http, vec![("srt".to_owned(), Some(9100), Some(200))]);
        // Without peers there is no listener, so nothing is offered.
        let none = offered_transports(r#"{ "srt_port": 9100 }"#, "");
        assert_eq!(none, vec![("http_ts".to_owned(), None, None)]);
    }

    #[test]
    fn the_full_share_shows_every_block() {
        let d = build(&facts(), 418, 77, ShareSet::all(), "inst");
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["v"], 1);
        assert_eq!(json["generation"], 418);
        assert_eq!(json["via"], serde_json::json!(["inst"]));
        assert_eq!(json["stream"]["name"], "Channel 1");
        assert_eq!(json["stream"]["tvg_id"], "ch1.example");
        assert_eq!(
            json["stream"]["logo_url"],
            "https://cdn.example.net/ch1.png"
        );
        assert_eq!(json["state"]["on_air"], true);
        assert_eq!(json["state"]["bitrate_kbps"], 8120);
        assert_eq!(json["service"]["tracks"][1]["language"], "nld");
        assert_eq!(json["hints"]["segment_s"], 6);
        assert_eq!(
            json["hints"]["keyframe_interval_ms"], 4000,
            "the default HLS segment"
        );
        assert_eq!(
            json["transports"][0]["path"], "/link/v1/streams/ch1/ts",
            "{json}"
        );
        assert_eq!(
            json["transports"].as_array().unwrap().len(),
            1,
            "no SRT port configured"
        );
        assert_eq!(json["epg"]["revision"], "a1b2c3");
        assert_eq!(json["epg"]["channel"], "ch1");
        assert_eq!(json["epg"]["tot_in_ts"], true);
        assert_eq!(json["preview"]["path"], "/link/v1/streams/ch1/preview.jpg");
        assert_eq!(json["dvr"]["ranges_generation"], 77);
        assert_eq!(
            json["dvr"]["ranges"],
            serde_json::json!([[1_764_300_000u64, 1_764_490_012u64]])
        );
        assert_eq!(json["dvr"]["mirror"], true);
        assert_eq!(json["dvr"]["base"], "/link/v1/streams/ch1/dvr/");
        assert!(serde_json::to_vec(&d).unwrap().len() < MAX_DESCRIPTOR_BYTES);
    }

    /// `(eit_in_ts, tot_in_ts)` of the descriptor of a stream with this `epg` and
    /// `processing`, when the analyzer saw EIT and TOT in the stream (or not).
    fn flags(epg: &str, processing: &str, seen_eit: bool, seen_tot: bool) -> (bool, bool) {
        let config: Config = serde_json::from_str(&format!(
            r#"{{ "version": 1, "streams": [ {{ "id": "ch1",
                "inputs": [{{ "type": "udp", "id": "in", "address": "239.255.0.1", "port": 5000 }}],
                "epg": {epg}, "processing": {processing} }} ] }}"#
        ))
        .unwrap();
        let facts = StreamFacts {
            fixed: Arc::new(FixedFacts::from_config(&config, &config.streams[0])),
            dynamic: DynamicFacts {
                service: Some(Arc::new(ServiceFacts {
                    pnr: Some(1),
                    name: None,
                    provider: None,
                    tsid: None,
                    onid: None,
                    tracks: Vec::new(),
                    tot_in_ts: seen_tot,
                    eit_in_ts: seen_eit,
                })),
                ..DynamicFacts::default()
            },
        };
        let d = build(&facts, 1, 1, ShareSet::all(), "inst");
        let e = d.epg.unwrap();
        (e.eit_in_ts, e.tot_in_ts)
    }

    #[test]
    fn eit_and_tot_in_ts_follow_what_the_stream_generates_or_passes_through() {
        let epg = r#"{ "source": "s", "channel": "c" }"#;
        let off =
            r#"{ "source": "s", "channel": "c", "present_following": false, "schedule": false }"#;
        let none = "{}";
        // The stream generates EIT (the default of an `epg` section): at once, before the
        // analyzer saw anything.
        assert_eq!(flags(epg, none, false, false), (true, false));
        assert_eq!(
            flags(
                r#"{ "source": "s", "channel": "c", "present_following": false }"#,
                none,
                false,
                false
            ),
            (true, false),
            "schedule alone is EIT"
        );
        // A section that generates nothing leaves the EIT of the input: it counts only when
        // the analyzer saw present/following EIT for the service in the stream.
        assert_eq!(flags(off, none, false, false), (false, false));
        assert_eq!(flags(off, none, true, false), (true, false));
        // Without PSI regeneration nothing is generated either.
        let passthrough = r#"{ "psi": { "mode": "passthrough" } }"#;
        assert_eq!(flags(epg, passthrough, false, false), (false, false));
        assert_eq!(flags(epg, passthrough, true, true), (true, true));
        // TDT/TOT: generated, or seen.
        let tdt = r#"{ "psi": { "tdt": "generate" } }"#;
        assert_eq!(flags(off, tdt, false, false), (false, true));
        assert_eq!(flags(off, none, false, true), (false, true));
    }

    #[test]
    fn blocks_are_absent_when_the_share_does_not_cover_them() {
        // The default peer share: no raw archive.
        let d = build(&facts(), 1, 1, share(&LinkShare::DEFAULT_PEER), "inst");
        assert!(!d.dvr.as_ref().unwrap().mirror);
        assert!(d.epg.is_some() && d.preview.is_some());

        // Nothing but the transport stream: the id, no metadata and no facilities.
        let d = build(&facts(), 1, 1, share(&[LinkShare::Ts]), "inst");
        assert_eq!(d.stream.id, "ch1");
        assert_eq!(d.stream.name, None);
        assert!(
            d.stream.tags.is_empty() && d.stream.tvg_id.is_none() && d.stream.logo_url.is_none()
        );
        assert!(d.epg.is_none() && d.preview.is_none() && d.dvr.is_none());
        assert!(d.service.is_some() && d.hints.is_some() && !d.transports.is_empty());

        // Metadata only: no transports, no technical blocks.
        let d = build(&facts(), 1, 1, share(&[LinkShare::Meta]), "inst");
        assert_eq!(d.stream.name.as_deref(), Some("Channel 1"));
        assert!(d.service.is_none() && d.hints.is_none() && d.transports.is_empty());
        assert!(
            d.state.on_air,
            "the state is always there (failover needs it)"
        );

        // A raw archive share alone shows the block (with the mirror flag).
        let d = build(&facts(), 1, 1, share(&[LinkShare::DvrMirror]), "inst");
        assert!(d.dvr.unwrap().mirror);
    }

    #[test]
    fn via_ends_with_the_publisher_once() {
        let mut f = facts();
        f.dynamic.via = vec!["origin".into()];
        assert_eq!(
            build(&f, 1, 1, ShareSet::all(), "me").via,
            vec!["origin", "me"]
        );
        f.dynamic.via = vec!["origin".into(), "me".into()];
        assert_eq!(
            build(&f, 1, 1, ShareSet::all(), "me").via,
            vec!["origin", "me"]
        );
    }

    #[test]
    fn only_plain_web_urls_are_logos() {
        assert_eq!(
            logo_url(Some("https://a.example.net/x.png")).as_deref(),
            Some("https://a.example.net/x.png")
        );
        assert_eq!(logo_url(Some("/etc/gammity/logos/a.png")), None);
        assert_eq!(logo_url(Some("file:///etc/passwd")), None);
        assert_eq!(logo_url(Some("javascript:alert(1)")), None);
        assert_eq!(logo_url(Some("https://a.example.net/a b.png")), None);
        assert_eq!(logo_url(None), None);
    }

    #[test]
    fn the_volatile_fields_do_not_move_the_stable_hash() {
        let a = facts();
        let mut b = facts();
        b.dynamic.bitrate_kbps = 100;
        b.dynamic.since_s = Some(5);
        assert_eq!(a.stable_hash(), b.stable_hash());
        let mut c = facts();
        c.dynamic.on_air = false;
        assert_ne!(a.stable_hash(), c.stable_hash());
        let mut e = facts();
        e.dynamic.ranges = Arc::new(vec![(1, 2)]);
        assert_eq!(
            a.stable_hash(),
            e.stable_hash(),
            "ranges have their own throttle"
        );
        assert_ne!(a.ranges_hash(), e.ranges_hash());
    }

    #[test]
    fn the_peak_hint_only_moves_in_steps() {
        assert_eq!(quantize_peak(0), 0);
        assert_eq!(quantize_peak(1), 250);
        assert_eq!(quantize_peak(250), 250);
        assert_eq!(quantize_peak(8120), 8250);
    }

    #[test]
    fn ranges_are_limited_by_merging_the_smallest_gaps() {
        // 258 ranges of 10 s with gaps of 100 s, except the gaps after 7 and after 20: two
        // merges are needed and those are the smallest gaps.
        let mut ranges: Vec<(u64, u64)> = (0..258u64).map(|i| (i * 110, i * 110 + 10)).collect();
        ranges[8].0 = ranges[7].1 + 5;
        ranges[21].0 = ranges[20].1 + 10;
        let limited = limit_ranges(ranges.clone());
        assert_eq!(limited.len(), MAX_RANGES);
        assert!(
            limited.windows(2).all(|w| w[0].1 < w[1].0),
            "sorted, disjoint"
        );
        assert_eq!(limited.first().unwrap().0, ranges.first().unwrap().0);
        assert_eq!(limited.last().unwrap().1, ranges.last().unwrap().1);
        assert!(
            limited.contains(&(ranges[7].0, ranges[8].1)),
            "the 5 s gap was merged"
        );
        assert!(
            limited.contains(&(ranges[20].0, ranges[21].1)),
            "the 10 s gap was merged"
        );
        // Few ranges are only sorted and merged where they overlap.
        assert_eq!(
            limit_ranges(vec![(20, 30), (0, 10), (5, 12)]),
            vec![(0, 12), (20, 30)]
        );
    }

    #[test]
    fn codec_names_become_ids() {
        assert_eq!(codec_id("H.264"), "h264");
        assert_eq!(codec_id("AC-3"), "ac3");
        assert_eq!(codec_id("MPEG-2 video"), "mpeg2video");
    }

    #[test]
    fn text_from_the_config_is_bounded() {
        let long = "x".repeat(10_000);
        assert_eq!(clip(&long).len(), MAX_TEXT);
        let many: Vec<String> = (0..500).map(|i| i.to_string()).collect();
        assert_eq!(clip_list(&many).len(), MAX_LIST);
    }
}
