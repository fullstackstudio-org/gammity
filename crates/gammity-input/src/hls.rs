//! HLS input: follows a live (or plays a finished) HLS playlist and delivers its MPEG-TS
//! segments as one paced transport stream.
//!
//! # Structure
//!
//! Two halves run inside one source task and are joined by a small queue:
//!
//! - the *fetcher* loads the playlist (choosing a variant of a master playlist), reloads it
//!   every half target duration, downloads new segments in order and queues them;
//! - the *player* takes segments from the queue and publishes their packets spread evenly
//!   over the `EXTINF` duration, so the output is a steady stream and not one burst per
//!   segment. This is also what keeps the failover health probe (`no_data` after one second
//!   without packets) from flapping on an HLS input.
//!
//! The fetcher runs ahead of the player by the queue (a few segments); a source that starts
//! `live_edge_segments` from the end therefore plays that many segments late, which is what
//! live edge means for HLS.
//!
//! In stable mode (`stable` on the input, or as a redundant partner of one) the player does not
//! pace and does not touch the packets: every segment is published as soon as it is
//! downloaded, and the stable source ([`gammity_core::stable`]) paces on the PCR and keeps the
//! output continuous. A segment that does not continue the one before is preceded by a
//! [`discontinuity_marker`](gammity_core::stable::cutter::discontinuity_marker), so the stable
//! source cuts right at the segment start.
//!
//! # Following the live edge
//!
//! - Start: the last `live_edge_segments` segments of the playlist. A playlist with
//!   `#EXT-X-ENDLIST` (VOD) starts at its first segment.
//! - Reload: every half target duration (between 0.5 and 10 s). A reload that fails moves to
//!   the next mirror and is retried a few times; then the connection counts as lost, the
//!   status becomes `Failed` and the source starts over with exponential backoff. Segments
//!   that are already queued keep playing meanwhile.
//! - Stuck playlist: when the media sequence does not advance for 1.5 target durations, the
//!   playlist is fetched again with `Cache-Control: no-cache` (and, with `cache_buster`, a
//!   `_gammity=<n>` query parameter on a playlist URL without a query of its own; a URL with a
//!   query may be signed and is never changed); when it is still stuck at the next check, the
//!   mirror counts as failed and the next one is used.
//! - Sequence gap: when the playlist moved past the next wanted segment (we were too slow, or
//!   the connection was down), the missing segments are counted in `segments_missed` and the
//!   next segment is marked as a discontinuity. A playlist whose sequence jumped backwards
//!   (an encoder restart) restarts at the live edge, also with a discontinuity.
//! - A segment that cannot be downloaded is retried with backoff (on the next healthy mirror)
//!   while it is still useful. Every attempt may take up to `segment_timeout_s`; a new attempt
//!   only starts within the retry budget: the segment's duration or `segment_timeout_s`,
//!   whichever is longer, or in stable mode 60 % of the delay. Then it is skipped and counted in
//!   `segments_failed`; the following segment is marked as a discontinuity.
//! - Another mirror is asked for a segment by its own media playlist (loaded from that mirror,
//!   through its own master playlist and with its own query), so redirects and per-mirror
//!   tokens work. A refusal (401, 403, 410) from such a mirror counts as a failure of that
//!   mirror; only a refusal from the mirror whose playlist is followed reloads the playlist.
//! - Expiring URLs: a 401, 403 or 410 on a segment or the media playlist reloads the master
//!   playlist right away (fresh tokens) and continues at the same media sequence.
//! - Adaptive variant (`abr: true`): when segments download at less than 1.2 times real time
//!   for three segments in a row, the next lower variant of the master playlist is played; a
//!   minute later, while downloads run at twice real time, it moves back up step by step (not
//!   above the configured `variant`). The media sequence carries over.
//! - Discontinuities (`#EXT-X-DISCONTINUITY`, gaps, skipped segments, restarts) are passed on
//!   like the looping file input does: the first PCR packet of every PCR PID after one gets the
//!   `discontinuity_indicator` and the continuity counters are shifted so they continue, so
//!   the output stays a valid transport stream.
//! - A playlist with `#EXT-X-ENDLIST` plays once. When the last segment has been played the
//!   status becomes `Stopped` and the source idles until it is cancelled (returning would
//!   make the registry restart it, which would replay the file).
//!
//! Mirrors (`mirrors`) and the use of every address of a host are described in
//! [`crate::fetch`].
//!
//! # Not supported
//!
//! AES-128 / SAMPLE-AES encryption (`#EXT-X-KEY`) and fMP4 segments (`#EXT-X-MAP`) are not
//! decoded: the status becomes `Failed` with a reason starting with `unsupported:`, and the
//! source retries slowly in case the playlist changes. Alternate renditions (`#EXT-X-MEDIA`
//! audio groups) are ignored; the chosen variant must carry its audio itself.
//!
//! # Limits
//!
//! Playlists are limited to 1 MiB, segments to 64 MiB, redirects to 5 per request.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{HlsInput, HlsVariant, HlsVariantName};
use gammity_core::repeat::{RetryLog, RetryNote};
use gammity_core::stable::FetchReport;
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_ts::aligner::TsAligner;
use gammity_ts::packet::TS_PACKET_SIZE;
use reqwest::header::{CACHE_CONTROL, HeaderMap, HeaderValue, PRAGMA};
use reqwest::{Client, Url};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::fetch::{Failure, Mirrors, POOL_IDLE, RotatingResolver, TCP_KEEPALIVE};
use crate::file::LoopFixer;
use crate::hls_playlist::{
    self, Choice, MasterPlaylist, MediaPlaylist, MediaSegment, Playlist, Variant,
};
use crate::http_ts::{install_crypto_provider, resolve_headers};
use crate::resolve::{Binding, GuardSlot, HttpResolving, Target, key_suffix, redirect_policy};
use crate::{AlignStats, AlignerSync, InputError};
use gammity_core::{ResolveOutcome, ResolveReason, ResolvedTarget};

/// Largest playlist accepted.
pub const MAX_PLAYLIST_BYTES: usize = 1024 * 1024;
/// Largest segment accepted.
pub const MAX_SEGMENT_BYTES: usize = 64 * 1024 * 1024;
/// Redirects followed per request.
const MAX_REDIRECTS: usize = 5;
/// Largest wait between two attempts to (re)start after a failure.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Smallest wait, so a failing server cannot make the source spin.
const MIN_BACKOFF: Duration = Duration::from_millis(500);
/// Wait before retrying a playlist that uses something unsupported.
const UNSUPPORTED_RETRY: Duration = Duration::from_secs(30);
/// Playlist reloads in a row that may fail before the connection counts as lost.
const MAX_RELOAD_FAILURES: u32 = 3;
/// Bounds of the reload interval (half the target duration).
const MIN_RELOAD: Duration = Duration::from_millis(500);
const MAX_RELOAD: Duration = Duration::from_secs(10);
/// Retry delay after a failed reload.
const RELOAD_RETRY: Duration = Duration::from_secs(1);
/// Downloaded segments waiting for the player.
const QUEUE: usize = 3;
/// Downloaded segments waiting for the stable source (it does its own buffering).
const STABLE_QUEUE: usize = 16;
/// Packets per published chunk (matches the stream bus limit).
const PACKETS_PER_CHUNK: usize = 7;
/// Packets per published chunk in stable mode (the stable source re-chunks).
const STABLE_PACKETS_PER_CHUNK: usize = 1024;
/// When the schedule is this far behind real time, the clock is reset instead of bursting.
const MAX_LAG: Duration = Duration::from_millis(250);
/// Waits shorter than this are skipped (the chunk goes out a little early).
const SLEEP_FLOOR: Duration = Duration::from_millis(1);
/// While two or more segments wait in the queue the player runs this much faster than the
/// playlist says, so a source whose `EXTINF` values are a little long does not fall behind
/// until the queue overflows.
const CATCH_UP: f64 = 0.9;
/// First wait between two attempts at one segment; doubles per attempt.
const SEGMENT_RETRY: Duration = Duration::from_millis(200);
/// Longest wait between two attempts at one segment.
const MAX_SEGMENT_RETRY: Duration = Duration::from_secs(2);
/// A playlist that does not advance for this many target durations is stuck.
const STUCK_AFTER: f64 = 1.5;
/// Adaptive variant: download speed (times real time) below which a segment is slow.
const ABR_SLOW: f64 = 1.2;
/// Slow segments in a row before moving down.
const ABR_SLOW_SEGMENTS: u32 = 3;
/// Download speed at which a move up is considered.
const ABR_FAST: f64 = 2.0;
/// A refused URL this soon after the last one, despite a fresh playlist, is a failure.
const DENIED_AGAIN: Duration = Duration::from_secs(10);
/// Time after a variant change before moving up.
const ABR_UP_AFTER: Duration = Duration::from_secs(60);

/// Counters of an HLS source; they survive restarts of the source.
#[derive(Debug, Default)]
pub struct HlsStats {
    /// Playlist loads that succeeded (including the first one).
    pub playlist_reloads: Counter,
    /// Playlist loads that failed (network, status, size, syntax).
    pub playlist_errors: Counter,
    /// Segments downloaded and queued.
    pub segments_fetched: Counter,
    /// Segments that could not be downloaded and were skipped.
    pub segments_failed: Counter,
    /// Segments that left the playlist before they could be downloaded.
    pub segments_missed: Counter,
    /// Discontinuities passed on to the output.
    pub discontinuities: Counter,
    /// Bytes of segments downloaded.
    pub bytes: Counter,
    /// Bandwidth (bits per second) of the playing variant as advertised by the master
    /// playlist; 0 when the URL is a media playlist.
    pub variant_bandwidth: Counter,
    /// Download rate of the last segment in bits per second.
    pub download_bps: Counter,
    /// Times the source started over after losing the playlist.
    pub reconnects: Counter,
    /// TS alignment counters.
    pub align: AlignStats,
}

/// Creates HLS sources from an [`HlsInput`].
#[derive(Debug, Clone)]
pub struct HlsFactory {
    input: HlsInput,
    url: Url,
    mirrors: Vec<Url>,
    choice: Choice,
    key: SourceKey,
    stats: Arc<HlsStats>,
    report: Arc<FetchReport>,
    /// The hook the address comes from (`resolve`).
    resolve: Option<Arc<Binding>>,
}

fn parse_url(raw: &str) -> Result<Url, InputError> {
    let mut url = Url::parse(raw).map_err(|e| InputError::Invalid(format!("invalid URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(InputError::Invalid(
            "URL must be http:// or https://".into(),
        ));
    }
    url.set_fragment(None);
    Ok(url)
}

impl HlsFactory {
    /// Validates the input and builds the factory.
    ///
    /// Secrets in the headers are resolved on every (re)start, so a changed environment
    /// variable is picked up at the next restart.
    pub fn new(input: &HlsInput) -> Result<Self, InputError> {
        let url = parse_url(&input.url)?;
        let mirrors = input
            .mirrors
            .iter()
            .map(|m| parse_url(m))
            .collect::<Result<Vec<_>, _>>()?;
        if input.live_edge_segments == 0 || input.segment_timeout_s == 0 {
            return Err(InputError::Invalid(
                "live_edge_segments and segment_timeout_s must be at least 1".into(),
            ));
        }
        let choice = match &input.variant {
            HlsVariant::Named(HlsVariantName::Highest) => Choice::Highest,
            HlsVariant::Named(HlsVariantName::Lowest) => Choice::Lowest,
            HlsVariant::MaxBandwidth(m) => Choice::MaxBandwidth(m.max_bandwidth),
            HlsVariant::Index(i) => Choice::Index(i.index as usize),
        };
        install_crypto_provider();
        Ok(Self {
            key: key_of(&url, &mirrors, input),
            url,
            mirrors,
            choice,
            input: input.clone(),
            stats: Arc::new(HlsStats::default()),
            report: FetchReport::new(),
            resolve: None,
        })
    }

    /// Binds the factory to the `resolve` hook of its input: every session asks `binding`
    /// for the address first, and an answer with a TTL is refreshed shortly before it ends.
    pub(crate) fn bind(mut self, binding: Arc<Binding>) -> Self {
        if let Some(r) = &self.input.resolve {
            self.key = SourceKey::new(format!("{}{}", self.key.as_str(), key_suffix(r)));
            self.resolve = Some(binding);
        }
        self
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<HlsStats> {
        Arc::clone(&self.stats)
    }

    /// Delay of the stable mode, when the input has one.
    fn stable_delay(&self) -> Option<Duration> {
        self.input
            .stable
            .as_ref()
            .map(|s| Duration::from_secs(u64::from(s.delay_s)))
    }
}

/// Key: the URL plus a hash of everything else that changes what is played. Headers may hold
/// credentials, so only a keyed hash ([`crate::secret_hasher`]) of the raw values goes in.
fn key_of(url: &Url, mirrors: &[Url], input: &HlsInput) -> SourceKey {
    let mut hasher = crate::secret_hasher();
    for (name, value) in &input.headers {
        name.to_ascii_lowercase().hash(&mut hasher);
        value.raw().hash(&mut hasher);
    }
    input.user_agent.hash(&mut hasher);
    format!("{:?}", input.variant).hash(&mut hasher);
    input.live_edge_segments.hash(&mut hasher);
    input.segment_timeout_s.hash(&mut hasher);
    for m in mirrors {
        m.as_str().hash(&mut hasher);
    }
    input.abr.hash(&mut hasher);
    input.cache_buster.hash(&mut hasher);
    // Stable mode changes what the driver publishes (unpaced, untouched).
    input.stable.as_ref().map(|s| s.delay_s).hash(&mut hasher);
    // A guarded input never shares a source with an unguarded one.
    input
        .guard
        .as_ref()
        .map(|g| &g.allowed_hosts)
        .hash(&mut hasher);
    SourceKey::new(format!("{url} #{:016x}", hasher.finish()))
}

impl SourceFactory for HlsFactory {
    fn key(&self) -> SourceKey {
        self.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        let headers = resolve_headers(&self.input.headers)?;
        let user_agent = self
            .input
            .user_agent
            .clone()
            .unwrap_or_else(|| gammity_core::USER_AGENT.to_owned());
        let timeout = Duration::from_secs(u64::from(self.input.segment_timeout_s));
        // A bound input sends its configured headers only to addresses that may have them, so
        // they go per request. The DNS resolver, the redirects and every playlist and segment
        // request of a bound or guarded input follow its guard (the target's, or the input's
        // own `guard`).
        let guard = (self.resolve.is_some() || self.input.guard.is_some())
            .then(|| Arc::new(GuardSlot::new(self.input.guard.as_ref())));
        let (dns, redirect) = match &guard {
            None => (
                RotatingResolver::new(),
                reqwest::redirect::Policy::limited(MAX_REDIRECTS),
            ),
            Some(guard) => (
                RotatingResolver::guarded(Arc::clone(guard)),
                redirect_policy(MAX_REDIRECTS, Arc::clone(guard)),
            ),
        };
        let (headers, resolve) = match (&self.resolve, &guard) {
            (Some(binding), Some(guard)) => (
                HeaderMap::new(),
                Some(HlsResolving {
                    http: HttpResolving::new(Arc::clone(binding), Arc::clone(guard), headers),
                    refresh: None,
                    current: None,
                }),
            ),
            _ => (headers, None),
        };
        let client = Client::builder()
            .user_agent(user_agent)
            .default_headers(headers)
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .pool_idle_timeout(POOL_IDLE)
            .tcp_keepalive(TCP_KEEPALIVE)
            .dns_resolver(dns)
            .redirect(redirect)
            .build()
            .map_err(|e| SourceError::Other(format!("cannot build HTTP client: {e}")))?;
        let stable = self.stable_delay();
        let (tx, rx) = mpsc::channel(if stable.is_some() {
            STABLE_QUEUE
        } else {
            QUEUE
        });
        Ok(Box::new(HlsSource {
            fetcher: Fetcher {
                client,
                mirrors: Mirrors::new(
                    self.url.clone(),
                    self.mirrors.clone(),
                    Arc::clone(&self.report),
                ),
                choice: self.choice,
                abr: self.input.abr.then(Abr::default),
                cache_buster: self.input.cache_buster,
                busts: 0,
                mirror_masters: HashMap::new(),
                mirror_media: HashMap::new(),
                live_edge: u64::from(self.input.live_edge_segments),
                timeout,
                stable,
                stats: Arc::clone(&self.stats),
                report: Arc::clone(&self.report),
                tx,
                aligner: TsAligner::new(),
                aligner_sync: AlignerSync::default(),
                position: None,
                started: false,
                pending_discontinuity: false,
                configured: (self.url.clone(), self.mirrors.clone()),
                resolve,
                guard,
            },
            player: Player {
                rx,
                stats: Arc::clone(&self.stats),
                looping: LoopFixer::new(),
                sched_end: tokio::time::Instant::now(),
                first: true,
                paced: stable.is_none(),
            },
        }))
    }

    fn fetch_report(&self) -> Option<Arc<FetchReport>> {
        Some(Arc::clone(&self.report))
    }

    fn resolve_report(&self) -> Option<Arc<gammity_core::ResolveReport>> {
        self.resolve.as_ref().map(|b| b.report())
    }
}

/// The resolve state of an HLS source bound to a hook.
struct HlsResolving {
    http: HttpResolving,
    /// The `expiring` refresh of the target in use, running next to the fetch loop.
    refresh: Option<Refresh>,
    /// The target in use (`None`: the configured address).
    current: Option<Arc<ResolvedTarget>>,
}

/// A refresh of the target before it expires.
struct Refresh {
    task: tokio::task::JoinHandle<()>,
    rx: tokio::sync::oneshot::Receiver<ResolveOutcome>,
}

impl Drop for Refresh {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// How long before the end of an answer its refresh starts: 10 % of its TTL, at least 5 s,
/// at most 60 s.
fn refresh_lead(ttl: Duration) -> Duration {
    (ttl / 10).clamp(Duration::from_secs(5), Duration::from_secs(60))
}

/// The shortest time between an answer and its refresh: a hook with a very short `ttl_s`
/// does not get asked about every second (a refused address is asked for anyway).
const MIN_REFRESH_AFTER: Duration = Duration::from_secs(5);

/// When the refresh of an answer valid until `until` starts, seen at `now`.
fn refresh_at(until: Instant, now: Instant) -> Instant {
    let ttl = until.saturating_duration_since(now);
    until
        .checked_sub(refresh_lead(ttl))
        .unwrap_or(now)
        .max(now + MIN_REFRESH_AFTER)
}

impl HlsResolving {
    /// Schedules the `expiring` refresh of the target in use, when it has a TTL (replacing a
    /// refresh that was scheduled before).
    fn schedule_refresh(&mut self, cancel: &CancellationToken) {
        self.refresh = None;
        let Some(until) = self.current.as_ref().and_then(|t| t.valid_until) else {
            return;
        };
        let at = refresh_at(until, Instant::now());
        let binding = Arc::clone(&self.http.binding);
        let cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
            if let Some(outcome) = binding.ask(&cancel, ResolveReason::Expiring, 0, None).await {
                let _ = tx.send(outcome);
            }
        });
        self.refresh = Some(Refresh { task, rx });
    }
}

struct HlsSource {
    fetcher: Fetcher,
    player: Player,
}

#[async_trait]
impl Source for HlsSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let HlsSource {
            mut fetcher,
            mut player,
        } = *self;
        // Both halves end when the source is cancelled.
        tokio::join!(fetcher.run(&ctx), player.run(&ctx));
        Ok(())
    }
}

/// What the fetcher hands the player.
enum Item {
    Segment(Segment),
    /// A finished playlist was played to its end.
    End,
}

/// A downloaded segment: aligned TS packets.
struct Segment {
    data: Vec<u8>,
    duration: Duration,
    /// The packets do not continue the previous segment.
    discontinuity: bool,
}

// ---------------------------------------------------------------- fetcher

/// How a session (one run through master/media playlist loading) ended.
enum Ended {
    Cancelled,
    /// A finished playlist was fully queued.
    Finished,
    /// Lost the playlist; `healthy` tells whether segments were queued (resets the backoff).
    Lost {
        reason: String,
        healthy: bool,
    },
    /// The hook gave a new target (`expiring` refresh): load the playlists from it at once.
    Retarget(Arc<ResolvedTarget>),
    /// The server refused a URL (expired token): load the master playlist again at once.
    Denied(String),
    /// The playlist uses something this input cannot play.
    Unsupported(&'static str),
}

/// Why a download failed.
enum FetchError {
    Cancelled,
    Failed(Failure),
}

impl FetchError {
    fn failed(reason: impl Into<String>) -> Self {
        Self::Failed(Failure::Other(reason.into()))
    }
}

/// Where the fetcher is in the media sequence.
struct Position {
    /// Sequence number of the next segment to fetch.
    next: u64,
}

/// The media playlist being followed.
struct Media {
    /// Mirror the playlist URL belongs to.
    mirror: usize,
    /// The media playlist (final URL after redirects).
    url: Url,
    /// The master playlist it came from, with its final URL and the chosen variant (index
    /// into `master.variants`).
    master: Option<(MasterPlaylist, Url, usize)>,
}

/// State of the adaptive variant choice.
#[derive(Debug, Default)]
struct Abr {
    /// Steps below the configured variant (0 = the configured one).
    down: usize,
    slow: u32,
    last_change: Option<tokio::time::Instant>,
}

/// A media playlist loaded from a mirror other than the followed one.
struct MirrorMedia {
    loaded: tokio::time::Instant,
    url: Url,
    playlist: MediaPlaylist,
}

struct Fetcher {
    client: Client,
    mirrors: Mirrors,
    choice: Choice,
    abr: Option<Abr>,
    /// Add a counter query parameter to a stuck playlist URL without a query.
    cache_buster: bool,
    busts: u64,
    /// Master playlists of other mirrors (final URL, playlist).
    mirror_masters: HashMap<usize, (Url, MasterPlaylist)>,
    /// Media playlists of other mirrors.
    mirror_media: HashMap<usize, MirrorMedia>,
    live_edge: u64,
    timeout: Duration,
    /// Delay of the stable mode: segments may be retried for longer.
    stable: Option<Duration>,
    stats: Arc<HlsStats>,
    report: Arc<FetchReport>,
    tx: mpsc::Sender<Item>,
    aligner: TsAligner,
    aligner_sync: AlignerSync,
    /// Kept across sessions so a reconnect continues at the same media sequence.
    position: Option<Position>,
    /// A segment was queued before (the next first segment is not the start of the stream).
    started: bool,
    /// The next queued segment must be flagged as a discontinuity.
    pending_discontinuity: bool,
    /// The configured URL and mirrors.
    configured: (Url, Vec<Url>),
    resolve: Option<HlsResolving>,
    /// The address guard of a bound or guarded input.
    guard: Option<Arc<GuardSlot>>,
}

/// The variants of a master playlist from the highest to the lowest bandwidth.
fn by_bandwidth(master: &MasterPlaylist) -> Vec<usize> {
    let mut order: Vec<usize> = (0..master.variants.len()).collect();
    order.sort_by(|&a, &b| {
        master.variants[b]
            .bandwidth
            .cmp(&master.variants[a].bandwidth)
    });
    order
}

impl Fetcher {
    async fn run(&mut self, ctx: &SourceCtx) {
        let mut delay = MIN_BACKOFF;
        let mut retry_log = RetryLog::new();
        let mut last_denied: Option<tokio::time::Instant> = None;
        let mut retarget: Option<Arc<ResolvedTarget>> = None;
        loop {
            ctx.set_status(SourceStatus::Connecting);
            let ended = match self.target(ctx, retarget.take()).await {
                Target::Cancelled => return,
                Target::Unavailable(reason) => Ended::Lost {
                    reason,
                    healthy: false,
                },
                Target::Ready(_) => self.session(ctx).await,
            };
            if let Some(r) = &mut self.resolve {
                r.http.rejected = match &ended {
                    Ended::Denied(reason) => Some(denied_status(reason)),
                    _ => None,
                };
                match &ended {
                    Ended::Lost { healthy: false, .. } | Ended::Denied(_) => {
                        r.http.failures = r.http.failures.saturating_add(1);
                    }
                    _ => r.http.failures = 0,
                }
            }
            let wait = match ended {
                Ended::Retarget(target) => {
                    tracing::debug!(source = %ctx.key, "HLS input: the hook gave a new address, loading the playlist from it");
                    retarget = Some(target);
                    Duration::ZERO
                }
                Ended::Cancelled => return,
                Ended::Finished => {
                    // Tell the player, then idle until cancelled (see the module docs).
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return,
                        _ = self.tx.send(Item::End) => {}
                    }
                    ctx.cancel.cancelled().await;
                    return;
                }
                Ended::Unsupported(what) => {
                    let reason = format!("unsupported: {what}");
                    warn_on_air!(ctx, source = %ctx.key, "HLS input: {reason}");
                    ctx.set_status(SourceStatus::Failed { reason });
                    UNSUPPORTED_RETRY
                }
                Ended::Denied(reason) => {
                    // A fresh master playlist brings fresh tokens: no backoff, unless the
                    // fresh tokens were refused too (then this is a plain failure).
                    self.report.refetches.inc();
                    let now = tokio::time::Instant::now();
                    let again = last_denied
                        .is_some_and(|t| now.saturating_duration_since(t) < DENIED_AGAIN);
                    last_denied = Some(now);
                    if again {
                        warn_on_air!(ctx, source = %ctx.key, "HLS input: {reason} again after a playlist reload, retrying in {delay:?}");
                        ctx.set_status(SourceStatus::Failed { reason });
                        let wait = delay;
                        delay = (delay * 2).min(MAX_BACKOFF);
                        wait
                    } else {
                        tracing::debug!(source = %ctx.key, "HLS input: {reason}, loading the playlist again");
                        Duration::ZERO
                    }
                }
                Ended::Lost { reason, healthy } => {
                    self.stats.reconnects.inc();
                    self.report.reconnects.inc();
                    if healthy {
                        delay = MIN_BACKOFF;
                        retry_log.recovered();
                    }
                    match retry_log.failed(ctx.on_air(), std::time::Instant::now()) {
                        RetryNote::Lost => {
                            tracing::warn!(source = %ctx.key, "HLS input lost ({reason}), retrying in {delay:?}");
                        }
                        RetryNote::Summary { attempts } => {
                            tracing::warn!(source = %ctx.key, "HLS input still retrying ({reason}): {attempts} more failed attempts, retrying in {delay:?}");
                        }
                        RetryNote::Quiet => {
                            tracing::debug!(source = %ctx.key, "HLS input unavailable ({reason}), retrying in {delay:?}");
                        }
                    }
                    ctx.set_status(SourceStatus::Failed { reason });
                    let wait = delay;
                    delay = (delay * 2).min(MAX_BACKOFF);
                    wait
                }
            };
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// Points the fetcher at the address of the next session (bound inputs only): the target
    /// of an `expiring` refresh, else what the hook says now. Schedules the refresh of a
    /// target with a TTL.
    async fn target(&mut self, ctx: &SourceCtx, refreshed: Option<Arc<ResolvedTarget>>) -> Target {
        let Some(r) = &mut self.resolve else {
            return Target::Ready(None);
        };
        let target = match refreshed {
            Some(t) => r.http.apply(
                ResolveOutcome::Resolved(t),
                &mut self.mirrors,
                &self.configured,
            ),
            None => {
                r.http
                    .next(&ctx.cancel, &mut self.mirrors, &self.configured)
                    .await
            }
        };
        if let Target::Ready(current) = &target {
            r.current.clone_from(current);
            r.schedule_refresh(&ctx.cancel);
        }
        target
    }

    /// A new target from the `expiring` refresh, when it brought one. The same address with
    /// new headers or a new TTL is taken over in place (no reload) and its own refresh is
    /// scheduled. A failed refresh keeps the current target until it is refused.
    fn refreshed(&mut self, cancel: &CancellationToken) -> Option<Arc<ResolvedTarget>> {
        let r = self.resolve.as_mut()?;
        let refresh = r.refresh.as_mut()?;
        let outcome = refresh.rx.try_recv().ok()?;
        r.refresh = None;
        match outcome {
            ResolveOutcome::Resolved(t)
                if r.current
                    .as_ref()
                    .is_none_or(|c| c.url != t.url || c.mirrors != t.mirrors) =>
            {
                Some(t)
            }
            // The same address: its headers, guard and TTL from now on.
            ResolveOutcome::Resolved(t) => {
                if let Target::Ready(current) = r.http.apply(
                    ResolveOutcome::Resolved(t),
                    &mut self.mirrors,
                    &self.configured,
                ) {
                    r.current = current;
                    r.schedule_refresh(cancel);
                }
                None
            }
            _ => None,
        }
    }

    /// Loads the top playlist from the best mirror, moving on to the next mirror when one
    /// fails. Returns the mirror, the final URL and the text.
    async fn load_top(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<(usize, Url, String), FetchError> {
        let mut tried = 0;
        let mut mirror = self.mirrors.best(tokio::time::Instant::now());
        loop {
            let url = self.mirrors.url(mirror).clone();
            match self.get_playlist(&url, mirror, cancel, false).await {
                Ok((final_url, text)) => {
                    self.mirrors.success(mirror);
                    return Ok((mirror, final_url, text));
                }
                Err(FetchError::Cancelled) => return Err(FetchError::Cancelled),
                Err(FetchError::Failed(e)) => {
                    self.mirrors.failure(mirror, tokio::time::Instant::now());
                    tried += 1;
                    if tried >= self.mirrors.len() {
                        return Err(FetchError::Failed(e));
                    }
                    self.report.retries.inc();
                    mirror = self
                        .mirrors
                        .best_except(tokio::time::Instant::now(), Some(mirror));
                }
            }
        }
    }

    /// Loads the playlists and follows the media playlist until something goes wrong.
    async fn session(&mut self, ctx: &SourceCtx) -> Ended {
        let cancel = &ctx.cancel;
        let lost = |reason: String| Ended::Lost {
            reason,
            healthy: false,
        };

        let (mirror, final_url, text) = match self.load_top(cancel).await {
            Ok(r) => r,
            Err(FetchError::Cancelled) => return Ended::Cancelled,
            Err(FetchError::Failed(e)) => return lost(e.reason().to_owned()),
        };
        let (mut src, mut media) = match hls_playlist::parse(&text) {
            Ok(Playlist::Media(m)) => {
                self.stats.variant_bandwidth.set(0);
                (
                    Media {
                        mirror,
                        url: final_url,
                        master: None,
                    },
                    m,
                )
            }
            Ok(Playlist::Master(master)) => {
                match self.load_variant(master, final_url, mirror, cancel).await {
                    Ok(r) => r,
                    Err(other) => return other,
                }
            }
            Err(e) => {
                self.stats.playlist_errors.inc();
                return lost(e.to_string());
            }
        };
        self.stats.playlist_reloads.inc();

        let mut healthy = false;
        let mut failures = 0u32;
        let mut last_next = media.next_sequence();
        let mut advanced_at = tokio::time::Instant::now();
        let mut stuck_checks = 0u32;
        loop {
            if let Some(what) = media.unsupported {
                return Ended::Unsupported(what);
            }
            match self.fetch_new(&media, &src, ctx).await {
                Err(FetchError::Cancelled) => return Ended::Cancelled,
                Err(FetchError::Failed(Failure::Denied(e))) => return Ended::Denied(e),
                Err(FetchError::Failed(Failure::Other(e))) => {
                    return Ended::Lost { reason: e, healthy };
                }
                Ok(queued) => healthy |= queued > 0,
            }
            if media.end_list {
                return Ended::Finished;
            }
            // A variant change of the adaptive choice: load the other media playlist now.
            if let Some(target) = self.abr_target(&src) {
                match self.switch_variant(&mut src, target, cancel).await {
                    Ok(Some(m)) => {
                        media = m;
                        last_next = media.next_sequence();
                        advanced_at = tokio::time::Instant::now();
                        continue;
                    }
                    Ok(None) => {}
                    Err(FetchError::Cancelled) => return Ended::Cancelled,
                    Err(FetchError::Failed(Failure::Denied(e))) => return Ended::Denied(e),
                    Err(FetchError::Failed(Failure::Other(_))) => {}
                }
            }

            // Wait, then reload (moving to another mirror and retrying a failed reload).
            let mut wait = (media.target_duration / 2).clamp(MIN_RELOAD, MAX_RELOAD);
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Ended::Cancelled,
                    () = tokio::time::sleep(wait) => {}
                }
                if let Some(target) = self.refreshed(cancel) {
                    return Ended::Retarget(target);
                }
                let no_cache = stuck_checks > 0;
                let reload = if no_cache {
                    self.busted(&src.url)
                } else {
                    src.url.clone()
                };
                match self
                    .get_playlist(&reload, src.mirror, cancel, no_cache)
                    .await
                {
                    Err(FetchError::Cancelled) => return Ended::Cancelled,
                    Err(FetchError::Failed(Failure::Denied(e))) => return Ended::Denied(e),
                    Err(FetchError::Failed(Failure::Other(e))) => {
                        failures += 1;
                        self.move_mirror(&mut src, cancel).await;
                        if failures >= MAX_RELOAD_FAILURES.max(self.mirrors.len() as u32) {
                            return Ended::Lost { reason: e, healthy };
                        }
                        self.report.retries.inc();
                        wait = RELOAD_RETRY;
                    }
                    Ok((url, text)) => match hls_playlist::parse(&text) {
                        Ok(Playlist::Media(m)) => {
                            failures = 0;
                            self.mirrors.success(src.mirror);
                            self.stats.playlist_reloads.inc();
                            src.url = url;
                            media = m;
                            break;
                        }
                        Ok(Playlist::Master(_)) => {
                            self.stats.playlist_errors.inc();
                            return Ended::Lost {
                                reason: "media playlist turned into a master playlist".into(),
                                healthy,
                            };
                        }
                        Err(e) => {
                            self.stats.playlist_errors.inc();
                            failures += 1;
                            if failures >= MAX_RELOAD_FAILURES {
                                return Ended::Lost {
                                    reason: e.to_string(),
                                    healthy,
                                };
                            }
                            wait = RELOAD_RETRY;
                        }
                    },
                }
            }

            // Stuck playlist: the sequence does not advance.
            let now = tokio::time::Instant::now();
            if media.next_sequence() != last_next {
                last_next = media.next_sequence();
                advanced_at = now;
                stuck_checks = 0;
            } else if !media.end_list
                && now.saturating_duration_since(advanced_at)
                    > media.target_duration.mul_f64(STUCK_AFTER)
            {
                stuck_checks += 1;
                self.report.stuck_playlists.inc();
                self.report.refetches.inc();
                warn_on_air!(
                    ctx,
                    source = %ctx.key,
                    "HLS playlist does not advance, fetching it again"
                );
                if stuck_checks >= 2 {
                    // The edge serves a stale copy: another mirror.
                    self.move_mirror(&mut src, cancel).await;
                }
                advanced_at = now;
            }
        }
    }

    /// Follows the media playlist on another mirror (the best other one that is up): its own
    /// media playlist, loaded through its own master playlist.
    async fn move_mirror(&mut self, src: &mut Media, cancel: &CancellationToken) {
        let now = tokio::time::Instant::now();
        self.mirrors.failure(src.mirror, now);
        let next = self.mirrors.best_except(now, Some(src.mirror));
        if next == src.mirror {
            return;
        }
        match self.media_url_on(next, src, cancel).await {
            Ok(url) => {
                if let Some((_, master_url, _)) = &mut src.master
                    && let Some((m, _)) = self.mirror_masters.get(&next)
                {
                    *master_url = m.clone();
                }
                src.url = url;
                src.mirror = next;
                self.mirror_media.clear();
            }
            Err(_) => self.mirrors.failure(next, tokio::time::Instant::now()),
        }
    }

    /// The URL of the followed media playlist on mirror `m`.
    async fn media_url_on(
        &mut self,
        m: usize,
        src: &Media,
        cancel: &CancellationToken,
    ) -> Result<Url, FetchError> {
        if m == src.mirror {
            return Ok(src.url.clone());
        }
        let Some((master, _, chosen)) = &src.master else {
            return Ok(self.mirrors.url(m).clone());
        };
        let want = master.variants[*chosen].clone();
        if !self.mirror_masters.contains_key(&m) {
            let url = self.mirrors.url(m).clone();
            let (final_url, text) = self.get_playlist(&url, m, cancel, false).await?;
            let Ok(Playlist::Master(other)) = hls_playlist::parse(&text) else {
                return Err(FetchError::failed("the mirror has no master playlist"));
            };
            self.mirror_masters.insert(m, (final_url, other));
        }
        let (base, other) = &self.mirror_masters[&m];
        // The same variant: same URI, else same bandwidth, else same place.
        let variant = other
            .variants
            .iter()
            .find(|v| v.uri == want.uri)
            .or_else(|| {
                other
                    .variants
                    .iter()
                    .find(|v| v.bandwidth == want.bandwidth)
            })
            .or_else(|| other.variants.get(*chosen))
            .ok_or_else(|| FetchError::failed("the mirror lacks the variant"))?;
        base.join(&variant.uri)
            .map_err(|e| FetchError::failed(format!("invalid variant URI: {e}")))
    }

    /// The URL of segment `seq` on mirror `m`, from that mirror's own media playlist.
    async fn segment_url_on(
        &mut self,
        m: usize,
        src: &Media,
        seg: &MediaSegment,
        cancel: &CancellationToken,
    ) -> Result<Url, FetchError> {
        let lookup = |mm: &MirrorMedia| {
            mm.playlist
                .segments
                .iter()
                .find(|s| s.sequence == seg.sequence)
                .and_then(|s| mm.url.join(&s.uri).ok())
        };
        if let Some(url) = self.mirror_media.get(&m).and_then(lookup) {
            return Ok(url);
        }
        let media_url = self.media_url_on(m, src, cancel).await?;
        let (final_url, text) = self.get_playlist(&media_url, m, cancel, false).await?;
        let Ok(Playlist::Media(playlist)) = hls_playlist::parse(&text) else {
            return Err(FetchError::failed(
                "the mirror's media playlist is not usable",
            ));
        };
        let mm = MirrorMedia {
            loaded: tokio::time::Instant::now(),
            url: final_url,
            playlist,
        };
        let url = lookup(&mm);
        self.mirror_media.insert(m, mm);
        self.mirror_media
            .retain(|_, mm| mm.loaded.elapsed() < Duration::from_secs(60));
        url.ok_or_else(|| FetchError::failed("the mirror does not list the segment (yet)"))
    }

    /// `url` with a cache-busting query parameter, when allowed (see the module docs).
    fn busted(&mut self, url: &Url) -> Url {
        if !self.cache_buster || url.query().is_some() {
            return url.clone();
        }
        self.busts += 1;
        let mut out = url.clone();
        out.set_query(Some(&format!("_gammity={}", self.busts)));
        out
    }

    /// Chooses a variant of `master` and loads its media playlist.
    async fn load_variant(
        &mut self,
        master: MasterPlaylist,
        master_url: Url,
        mirror: usize,
        cancel: &CancellationToken,
    ) -> Result<(Media, MediaPlaylist), Ended> {
        let lost = |reason: String| Ended::Lost {
            reason,
            healthy: false,
        };
        let Some(chosen) = self.variant_index(&master) else {
            return Err(lost(format!(
                "variant {:?} does not exist: the master playlist lists {} variants",
                self.choice,
                master.variants.len()
            )));
        };
        let variant = &master.variants[chosen];
        let variant_url = master_url
            .join(&variant.uri)
            .map_err(|e| lost(format!("invalid variant URI: {e}")))?;
        if !matches!(variant_url.scheme(), "http" | "https") {
            return Err(lost("variant URI is not http(s)".into()));
        }
        self.stats.variant_bandwidth.set(variant.bandwidth);
        log_variant(variant);
        let (url, text) = match self.get_playlist(&variant_url, mirror, cancel, false).await {
            Ok(r) => r,
            Err(FetchError::Cancelled) => return Err(Ended::Cancelled),
            Err(FetchError::Failed(Failure::Denied(e))) => return Err(Ended::Denied(e)),
            Err(FetchError::Failed(Failure::Other(e))) => {
                self.mirrors.failure(mirror, tokio::time::Instant::now());
                return Err(lost(e));
            }
        };
        match hls_playlist::parse(&text) {
            Ok(Playlist::Media(m)) => Ok((
                Media {
                    mirror,
                    url,
                    master: Some((master, master_url, chosen)),
                },
                m,
            )),
            Ok(Playlist::Master(_)) => {
                self.stats.playlist_errors.inc();
                Err(lost("variant is a master playlist again".into()))
            }
            Err(e) => {
                self.stats.playlist_errors.inc();
                Err(lost(e.to_string()))
            }
        }
    }

    /// The variant to play: the configured choice, moved down by the adaptive choice.
    fn variant_index(&self, master: &MasterPlaylist) -> Option<usize> {
        let configured = master.choose(self.choice)?;
        let configured = master
            .variants
            .iter()
            .position(|v| std::ptr::eq(v, configured))?;
        let down = self.abr.as_ref().map_or(0, |a| a.down);
        if down == 0 {
            return Some(configured);
        }
        let order = by_bandwidth(master);
        let at = order.iter().position(|&i| i == configured)?;
        Some(order[(at + down).min(order.len() - 1)])
    }

    /// The variant the adaptive choice wants now, when it differs from the playing one.
    fn abr_target(&self, src: &Media) -> Option<usize> {
        let (master, _, playing) = src.master.as_ref()?;
        let want = self.variant_index(master)?;
        (want != *playing).then_some(want)
    }

    /// Loads the media playlist of variant `target` and follows it from now on.
    async fn switch_variant(
        &mut self,
        src: &mut Media,
        target: usize,
        cancel: &CancellationToken,
    ) -> Result<Option<MediaPlaylist>, FetchError> {
        let Some((master, master_url, playing)) = src.master.as_mut() else {
            return Ok(None);
        };
        let variant = master.variants[target].clone();
        let Ok(url) = master_url.join(&variant.uri) else {
            return Ok(None);
        };
        let (final_url, text) = self.get_playlist(&url, src.mirror, cancel, false).await?;
        let Ok(Playlist::Media(m)) = hls_playlist::parse(&text) else {
            return Ok(None);
        };
        *playing = target;
        src.url = final_url;
        self.stats.variant_bandwidth.set(variant.bandwidth);
        self.report.variant_switches.inc();
        log_variant(&variant);
        Ok(Some(m))
    }

    /// Notes the download speed of a segment for the adaptive choice.
    fn abr_note(&mut self, duration: Duration, took: Duration, variants: usize) {
        let Some(abr) = &mut self.abr else { return };
        let speed = duration.as_secs_f64() / took.as_secs_f64().max(0.001);
        let now = tokio::time::Instant::now();
        if speed < ABR_SLOW {
            abr.slow += 1;
            if abr.slow >= ABR_SLOW_SEGMENTS && abr.down + 1 < variants {
                abr.down += 1;
                abr.slow = 0;
                abr.last_change = Some(now);
            }
        } else {
            abr.slow = 0;
            let settled = abr
                .last_change
                .is_none_or(|t| now.saturating_duration_since(t) >= ABR_UP_AFTER);
            if speed >= ABR_FAST && abr.down > 0 && settled {
                abr.down -= 1;
                abr.last_change = Some(now);
            }
        }
    }

    /// How long a segment may be retried.
    fn retry_budget(&self, duration: Duration) -> Duration {
        match self.stable {
            Some(delay) => delay.mul_f64(0.6).max(duration),
            None => duration.max(self.timeout),
        }
    }

    /// Downloads and queues the segments of `media` that were not queued before. Returns how
    /// many were queued.
    async fn fetch_new(
        &mut self,
        media: &MediaPlaylist,
        src: &Media,
        ctx: &SourceCtx,
    ) -> Result<usize, FetchError> {
        let first = media.media_sequence;
        let end = media.next_sequence();
        let at_edge = |this: &Self| {
            if media.end_list {
                first
            } else {
                end.saturating_sub(this.live_edge).max(first)
            }
        };
        let start = match self.position.as_ref().map(|p| p.next) {
            None => {
                if self.started {
                    // A restart without a position: not a continuation of what was queued.
                    self.pending_discontinuity = true;
                }
                at_edge(self)
            }
            Some(next) if next < first => {
                self.stats.segments_missed.add(first - next);
                warn_on_air!(
                    ctx,
                    missed = first - next,
                    "HLS segments left the playlist unfetched"
                );
                self.pending_discontinuity = true;
                first
            }
            Some(next) if next > end => {
                warn_on_air!(
                    ctx,
                    "HLS media sequence went backwards: restarting at the live edge"
                );
                self.pending_discontinuity = true;
                at_edge(self)
            }
            Some(next) => next,
        };
        self.position = Some(Position { next: start });
        let variants = src.master.as_ref().map_or(1, |(m, _, _)| m.variants.len());

        let mut queued = 0;
        for seg in media.segments.iter().filter(|s| s.sequence >= start) {
            let fetched = match src.url.join(&seg.uri) {
                Ok(url) if matches!(url.scheme(), "http" | "https") => {
                    self.fetch_segment(&url, seg, src, &ctx.cancel).await
                }
                _ => Err(FetchError::failed("invalid segment URI")),
            };
            match fetched {
                Err(FetchError::Cancelled) => return Err(FetchError::Cancelled),
                Err(FetchError::Failed(Failure::Denied(e))) => {
                    // Keep the position: the segment is fetched again with a fresh token.
                    return Err(FetchError::Failed(Failure::Denied(e)));
                }
                Err(FetchError::Failed(Failure::Other(e))) => {
                    if let Some(p) = &mut self.position {
                        p.next = seg.sequence + 1;
                    }
                    self.stats.segments_failed.inc();
                    self.report.segment_failures.inc();
                    self.pending_discontinuity = true;
                    warn_on_air!(ctx, sequence = seg.sequence, "HLS segment skipped: {e}");
                }
                Ok((data, took)) => {
                    if let Some(p) = &mut self.position {
                        p.next = seg.sequence + 1;
                    }
                    self.stats.segments_fetched.inc();
                    self.report.segments.inc();
                    self.abr_note(seg.duration, took, variants);
                    let discontinuity =
                        self.started && (seg.discontinuity || self.pending_discontinuity);
                    self.pending_discontinuity = false;
                    self.started = true;
                    let item = Item::Segment(Segment {
                        data,
                        duration: seg.duration,
                        discontinuity,
                    });
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return Err(FetchError::Cancelled),
                        r = self.tx.send(item) => {
                            if r.is_err() {
                                return Err(FetchError::Cancelled);
                            }
                        }
                    }
                    ctx.set_status(SourceStatus::Running);
                    queued += 1;
                    if self.abr_target(src).is_some() {
                        // Load the other variant before the next segment.
                        break;
                    }
                }
            }
        }
        Ok(queued)
    }

    /// Downloads one segment (retrying on other mirrors within its budget) and aligns it to
    /// TS packets. Returns the packets and how long the successful download took.
    ///
    /// Every attempt may take up to `segment_timeout_s`; the budget only decides whether
    /// another attempt starts.
    async fn fetch_segment(
        &mut self,
        url: &Url,
        seg: &MediaSegment,
        src: &Media,
        cancel: &CancellationToken,
    ) -> Result<(Vec<u8>, Duration), FetchError> {
        let deadline = tokio::time::Instant::now() + self.retry_budget(seg.duration);
        let mut mirror = self.mirrors.best(tokio::time::Instant::now());
        let mut pause = SEGMENT_RETRY;
        loop {
            let started = Instant::now();
            let result = if mirror == src.mirror {
                self.get(url, mirror, MAX_SEGMENT_BYTES, cancel, self.timeout)
                    .await
            } else {
                match self.segment_url_on(mirror, src, seg, cancel).await {
                    Ok(other) => {
                        self.get(&other, mirror, MAX_SEGMENT_BYTES, cancel, self.timeout)
                            .await
                    }
                    Err(e) => Err(e),
                }
            };
            let error = match result {
                Ok((_, raw)) => {
                    let took = started.elapsed();
                    let elapsed = took.as_secs_f64().max(0.001);
                    self.stats.bytes.add(raw.len() as u64);
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    self.stats
                        .download_bps
                        .set((raw.len() as f64 * 8.0 / elapsed) as u64);
                    let mut data = Vec::with_capacity(raw.len());
                    self.aligner.reset();
                    self.aligner.push_into(&raw, &mut data);
                    self.aligner_sync.sync(&self.aligner, &self.stats.align);
                    if data.is_empty() {
                        // Garbage from this mirror (an error page with status 200).
                        Failure::Other("not an MPEG-TS segment".into())
                    } else {
                        self.mirrors.success(mirror);
                        return Ok((data, took));
                    }
                }
                Err(FetchError::Cancelled) => return Err(FetchError::Cancelled),
                // Refused by the mirror whose playlist is followed: its tokens expired.
                Err(FetchError::Failed(f @ Failure::Denied(_))) if mirror == src.mirror => {
                    return Err(FetchError::Failed(f));
                }
                // Refused by another mirror: that mirror fails, the next one is tried.
                Err(FetchError::Failed(f)) => f,
            };
            let now = tokio::time::Instant::now();
            self.mirrors.failure(mirror, now);
            if mirror != src.mirror {
                self.mirror_media.remove(&mirror);
            }
            if now + pause >= deadline {
                return Err(FetchError::Failed(error));
            }
            self.report.retries.inc();
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(FetchError::Cancelled),
                () = tokio::time::sleep(pause) => {}
            }
            pause = (pause * 2).min(MAX_SEGMENT_RETRY);
            mirror = self
                .mirrors
                .best_except(tokio::time::Instant::now(), Some(mirror));
        }
    }

    /// Loads a playlist of mirror `via` (see [`Fetcher::get_with`]).
    async fn get_playlist(
        &self,
        url: &Url,
        via: usize,
        cancel: &CancellationToken,
        no_cache: bool,
    ) -> Result<(Url, String), FetchError> {
        let loaded = async {
            let (url, body) = self
                .get_with(url, via, MAX_PLAYLIST_BYTES, cancel, self.timeout, no_cache)
                .await?;
            let text = String::from_utf8(body)
                .map_err(|_| FetchError::failed("playlist is not valid UTF-8"))?;
            Ok((url, text))
        }
        .await;
        if matches!(loaded, Err(FetchError::Failed(_))) {
            self.stats.playlist_errors.inc();
        }
        loaded
    }

    async fn get(
        &self,
        url: &Url,
        via: usize,
        limit: usize,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> Result<(Url, Vec<u8>), FetchError> {
        self.get_with(url, via, limit, cancel, timeout, false).await
    }

    /// GET with an overall timeout and a size limit. Returns the final URL (after redirects,
    /// the base for relative URIs) and the body. `no_cache` asks caches for a fresh copy.
    ///
    /// `url` is the address of mirror `via` or one its playlists lead to. A bound input sends
    /// it the headers of that mirror's address: a host the hook named directly gets them by
    /// the per-host rule, a host the mirror's playlists refer to (variants, segments on a CDN)
    /// inherits them, as the origin that holds the credentials chose it.
    async fn get_with(
        &self,
        url: &Url,
        via: usize,
        limit: usize,
        cancel: &CancellationToken,
        timeout: Duration,
        no_cache: bool,
    ) -> Result<(Url, Vec<u8>), FetchError> {
        let work = async {
            // A playlist may name any address: an address literal is checked here, a name by
            // the DNS resolver.
            if self.guard.as_ref().is_some_and(|g| !g.allows_url(url)) {
                return Err(FetchError::failed("address not allowed"));
            }
            let mut request = self.client.get(url.clone());
            if let Some(r) = &self.resolve {
                request = request.headers(r.http.headers_for(self.mirrors.url(via)));
            }
            if no_cache {
                request = request
                    .header(CACHE_CONTROL, HeaderValue::from_static("no-cache"))
                    .header(PRAGMA, HeaderValue::from_static("no-cache"));
            }
            let mut response = request
                .send()
                .await
                .map_err(|e| FetchError::failed(e.without_url().to_string()))?;
            if !response.status().is_success() {
                return Err(FetchError::Failed(Failure::status(response.status())));
            }
            if response.content_length().is_some_and(|n| n > limit as u64) {
                return Err(FetchError::failed(format!("larger than {limit} bytes")));
            }
            let final_url = response.url().clone();
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| FetchError::failed(e.without_url().to_string()))?
            {
                if body.len() + chunk.len() > limit {
                    return Err(FetchError::failed(format!("larger than {limit} bytes")));
                }
                body.extend_from_slice(&chunk);
            }
            Ok((final_url, body))
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(FetchError::Cancelled),
            r = tokio::time::timeout(timeout, work) => match r {
                Ok(r) => r,
                Err(_) => Err(FetchError::failed(format!("timed out after {timeout:?}"))),
            },
        }
    }
}

/// The HTTP status of a refusal (`HTTP status 403 Forbidden`); 403 when the text has none.
fn denied_status(reason: &str) -> u16 {
    reason
        .strip_prefix("HTTP status ")
        .and_then(|r| r.get(..3))
        .and_then(|code| code.parse().ok())
        .unwrap_or(403)
}

fn log_variant(variant: &Variant) {
    tracing::debug!(
        bandwidth = variant.bandwidth,
        resolution = ?variant.resolution,
        codecs = ?variant.codecs,
        "HLS variant chosen"
    );
}

// ----------------------------------------------------------------- player

struct Player {
    rx: mpsc::Receiver<Item>,
    stats: Arc<HlsStats>,
    /// Rewrites continuity counters and flags PCR discontinuities after a discontinuity.
    looping: LoopFixer,
    /// When the segment that was scheduled last ends.
    sched_end: tokio::time::Instant,
    /// No segment has been played yet.
    first: bool,
    /// Pace and fix up the segments (off in stable mode).
    paced: bool,
}

impl Player {
    async fn run(&mut self, ctx: &SourceCtx) {
        loop {
            let item = tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => return,
                item = self.rx.recv() => item,
            };
            match item {
                Some(Item::Segment(segment)) => {
                    let played = if self.paced {
                        self.play(segment, ctx).await
                    } else {
                        self.pass(segment, ctx)
                    };
                    if !played {
                        return;
                    }
                }
                Some(Item::End) => {
                    ctx.set_status(SourceStatus::Stopped);
                    ctx.cancel.cancelled().await;
                    return;
                }
                None => return,
            }
        }
    }

    /// Stable mode: publishes a segment at once, untouched.
    fn pass(&mut self, segment: Segment, ctx: &SourceCtx) -> bool {
        let mut data = segment.data;
        if segment.discontinuity && !self.first {
            self.stats.discontinuities.inc();
            // Tell the stable source that the data does not continue here.
            let marker = gammity_core::stable::cutter::discontinuity_marker();
            data.splice(0..0, marker);
        }
        self.first = false;
        let mut data = Bytes::from(data);
        let now = Instant::now();
        while !data.is_empty() {
            let n = data.len().min(STABLE_PACKETS_PER_CHUNK * TS_PACKET_SIZE);
            ctx.publish(TsChunk::new_unchecked(data.split_to(n), now));
        }
        !ctx.cancel.is_cancelled()
    }

    /// Publishes one segment spread over its duration. False when cancelled.
    async fn play(&mut self, segment: Segment, ctx: &SourceCtx) -> bool {
        let now = tokio::time::Instant::now();
        if self.sched_end + MAX_LAG < now {
            self.sched_end = now;
        }
        let Segment {
            mut data,
            duration,
            discontinuity,
        } = segment;
        if discontinuity && !self.first {
            self.looping.next_pass();
            self.stats.discontinuities.inc();
        }
        self.first = false;
        for packet in data.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            self.looping.process(packet);
        }
        let data = Bytes::from(data);

        let span = if self.rx.len() >= 2 {
            duration.mul_f64(CATCH_UP)
        } else {
            duration
        };
        let start = self.sched_end;
        self.sched_end = start + span;

        let total = data.len() / TS_PACKET_SIZE;
        let mut sent = 0usize;
        while sent < total {
            let count = (total - sent).min(PACKETS_PER_CHUNK);
            let from = sent * TS_PACKET_SIZE;
            sent += count;
            if !span.is_zero() {
                let offset = span.as_nanos() * sent as u128 / total as u128;
                let due = start + Duration::from_nanos(u64::try_from(offset).unwrap_or(u64::MAX));
                if due > tokio::time::Instant::now() + SLEEP_FLOOR {
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => return false,
                        () = tokio::time::sleep_until(due) => {}
                    }
                }
            }
            let chunk = data.slice(from..sent * TS_PACKET_SIZE);
            ctx.publish(TsChunk::new_unchecked(chunk, Instant::now()));
        }
        !ctx.cancel.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refresh_starts_before_the_end_but_never_within_five_seconds() {
        let now = Instant::now();
        let s = Duration::from_secs;
        // 10 % of the TTL before the end, at least 5 s and at most 60 s before it.
        assert_eq!(refresh_at(now + s(100), now), now + s(90));
        assert_eq!(refresh_at(now + s(3600), now), now + s(3540));
        assert_eq!(refresh_at(now + s(20), now), now + s(15));
        // A short TTL: not sooner than 5 s after the answer.
        assert_eq!(refresh_at(now + s(8), now), now + s(5));
        assert_eq!(refresh_at(now + s(2), now), now + s(5));
        assert_eq!(refresh_at(now, now), now + s(5));
    }

    fn input(url: &str) -> HlsInput {
        serde_json::from_value(serde_json::json!({ "id": "h", "url": url })).unwrap()
    }

    #[test]
    fn key_drops_fragment_and_hides_secrets() {
        let a = HlsFactory::new(&input("http://example.test/a.m3u8#frag")).unwrap();
        assert!(a.key().as_str().starts_with("http://example.test/a.m3u8 #"));

        let mut i = input("http://example.test/a.m3u8");
        i.headers.insert(
            "Authorization".into(),
            gammity_config::Secret::new("Bearer hunter2"),
        );
        let k = HlsFactory::new(&i).unwrap().key();
        assert!(!k.as_str().contains("hunter2"));
        assert_ne!(
            k,
            HlsFactory::new(&input("http://example.test/a.m3u8"))
                .unwrap()
                .key()
        );
    }

    #[test]
    fn key_distinguishes_the_variant_mirrors_and_stable_mode() {
        let mk = |v: serde_json::Value| {
            let mut i = input("http://example.test/a.m3u8");
            i.variant = serde_json::from_value(v).unwrap();
            HlsFactory::new(&i).unwrap().key()
        };
        assert_ne!(
            mk(serde_json::json!("highest")),
            mk(serde_json::json!("lowest"))
        );
        assert_ne!(
            mk(serde_json::json!({ "index": 1 })),
            mk(serde_json::json!({ "index": 2 }))
        );
        assert_eq!(
            mk(serde_json::json!("lowest")),
            mk(serde_json::json!("lowest"))
        );
        let plain = HlsFactory::new(&input("http://example.test/a.m3u8"))
            .unwrap()
            .key();
        let mut m = input("http://example.test/a.m3u8");
        m.mirrors = vec!["http://mirror.test/a.m3u8".into()];
        assert_ne!(HlsFactory::new(&m).unwrap().key(), plain);
        let mut s = input("http://example.test/a.m3u8");
        s.stable = Some(Default::default());
        assert_ne!(HlsFactory::new(&s).unwrap().key(), plain);
    }

    #[test]
    fn rejects_other_schemes() {
        assert!(HlsFactory::new(&input("ftp://example.test/a.m3u8")).is_err());
        assert!(HlsFactory::new(&input("not a url")).is_err());
        let mut m = input("http://example.test/a.m3u8");
        m.mirrors = vec!["ftp://mirror.test/a.m3u8".into()];
        assert!(HlsFactory::new(&m).is_err());
    }

    #[test]
    fn unresolved_secret_is_an_error_not_a_panic() {
        let mut i = input("http://example.test/a.m3u8");
        i.headers.insert(
            "X-Token".into(),
            gammity_config::Secret::new("${env:GAMMITY_TEST_SURELY_UNSET}"),
        );
        assert!(HlsFactory::new(&i).unwrap().create().is_err());
    }

    #[test]
    fn the_adaptive_choice_steps_down_after_slow_segments_and_never_below_the_last() {
        let master = match hls_playlist::parse(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000\nmid.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=300000\nlow.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=4000000\nhigh.m3u8\n",
        )
        .unwrap()
        {
            Playlist::Master(m) => m,
            Playlist::Media(_) => unreachable!(),
        };
        let mut i = input("http://example.test/a.m3u8");
        i.abr = true;
        let factory = HlsFactory::new(&i).unwrap();
        let (tx, _rx) = mpsc::channel(1);
        let mut f = Fetcher {
            client: Client::new(),
            mirrors: Mirrors::new(factory.url.clone(), Vec::new(), FetchReport::new()),
            choice: Choice::Highest,
            abr: Some(Abr::default()),
            cache_buster: false,
            busts: 0,
            mirror_masters: HashMap::new(),
            mirror_media: HashMap::new(),
            live_edge: 3,
            timeout: Duration::from_secs(1),
            stable: None,
            stats: factory.stats(),
            report: FetchReport::new(),
            tx,
            aligner: TsAligner::new(),
            aligner_sync: AlignerSync::default(),
            position: None,
            started: false,
            pending_discontinuity: false,
            configured: (factory.url, Vec::new()),
            resolve: None,
            guard: None,
        };
        assert_eq!(f.variant_index(&master), Some(2));
        let slow = || (Duration::from_secs(4), Duration::from_secs(4));
        for _ in 0..3 {
            let (d, t) = slow();
            f.abr_note(d, t, 3);
        }
        assert_eq!(f.variant_index(&master), Some(0));
        for _ in 0..10 {
            let (d, t) = slow();
            f.abr_note(d, t, 3);
        }
        assert_eq!(f.variant_index(&master), Some(1));
    }
}
