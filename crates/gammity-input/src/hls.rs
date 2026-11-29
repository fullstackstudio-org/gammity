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
//! # Following the live edge
//!
//! - Start: the last `live_edge_segments` segments of the playlist. A playlist with
//!   `#EXT-X-ENDLIST` (VOD) starts at its first segment.
//! - Reload: every half target duration (between 0.5 and 10 s). A reload that fails is retried
//!   a few times; then the connection counts as lost, the status becomes `Failed` and the
//!   source starts over with exponential backoff. Segments that are already queued keep
//!   playing meanwhile.
//! - Sequence gap: when the playlist moved past the next wanted segment (we were too slow, or
//!   the connection was down), the missing segments are counted in `segments_missed` and the
//!   next segment is marked as a discontinuity. A playlist whose sequence jumped backwards
//!   (an encoder restart) restarts at the live edge, also with a discontinuity.
//! - A segment that cannot be downloaded (HTTP error, timeout of `segment_timeout_s`, over
//!   the size limit, not MPEG-TS) is skipped and counted in `segments_failed`; the following
//!   segment is marked as a discontinuity.
//! - Discontinuities (`#EXT-X-DISCONTINUITY`, gaps, skipped segments, restarts) are passed on
//!   like the looping file input does: the first PCR packet of every PCR PID after one gets the
//!   `discontinuity_indicator` and the continuity counters are shifted so they continue, so
//!   the output stays a valid transport stream.
//! - A playlist with `#EXT-X-ENDLIST` plays once. When the last segment has been played the
//!   status becomes `Stopped` and the source idles until it is cancelled (returning would
//!   make the registry restart it, which would replay the file).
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

use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::{HlsInput, HlsVariant, HlsVariantName};
use gammity_core::repeat::{RetryLog, RetryNote};
use gammity_core::stats::Counter;
use gammity_core::{
    Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus, TsChunk,
};
use gammity_ts::aligner::TsAligner;
use gammity_ts::packet::TS_PACKET_SIZE;
use reqwest::{Client, Url};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::file::LoopFixer;
use crate::hls_playlist::{self, Choice, MasterPlaylist, MediaPlaylist, Playlist};
use crate::http_ts::{install_crypto_provider, resolve_headers};
use crate::{AlignStats, AlignerSync, InputError};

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
/// Packets per published chunk (matches the stream bus limit).
const PACKETS_PER_CHUNK: usize = 7;
/// When the schedule is this far behind real time, the clock is reset instead of bursting.
const MAX_LAG: Duration = Duration::from_millis(250);
/// Waits shorter than this are skipped (the chunk goes out a little early).
const SLEEP_FLOOR: Duration = Duration::from_millis(1);
/// While two or more segments wait in the queue the player runs this much faster than the
/// playlist says, so a source whose `EXTINF` values are a little long does not fall behind
/// until the queue overflows.
const CATCH_UP: f64 = 0.9;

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
    choice: Choice,
    key: SourceKey,
    stats: Arc<HlsStats>,
}

impl HlsFactory {
    /// Validates the input and builds the factory.
    ///
    /// Secrets in the headers are resolved on every (re)start, so a changed environment
    /// variable is picked up at the next restart.
    pub fn new(input: &HlsInput) -> Result<Self, InputError> {
        let mut url =
            Url::parse(&input.url).map_err(|e| InputError::Invalid(format!("invalid URL: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(InputError::Invalid(
                "URL must be http:// or https://".into(),
            ));
        }
        url.set_fragment(None);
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
            key: key_of(&url, input),
            url,
            choice,
            input: input.clone(),
            stats: Arc::new(HlsStats::default()),
        })
    }

    /// Counters shared by every source this factory creates.
    pub fn stats(&self) -> Arc<HlsStats> {
        Arc::clone(&self.stats)
    }
}

/// Key: the URL plus a hash of everything else that changes what is played. Headers may hold
/// credentials, so only a keyed hash ([`crate::secret_hasher`]) of the raw values goes in.
fn key_of(url: &Url, input: &HlsInput) -> SourceKey {
    let mut hasher = crate::secret_hasher();
    for (name, value) in &input.headers {
        name.to_ascii_lowercase().hash(&mut hasher);
        value.raw().hash(&mut hasher);
    }
    input.user_agent.hash(&mut hasher);
    format!("{:?}", input.variant).hash(&mut hasher);
    input.live_edge_segments.hash(&mut hasher);
    input.segment_timeout_s.hash(&mut hasher);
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
            .unwrap_or_else(|| concat!("gammity/", env!("CARGO_PKG_VERSION")).to_owned());
        let timeout = Duration::from_secs(u64::from(self.input.segment_timeout_s));
        let client = Client::builder()
            .user_agent(user_agent)
            .default_headers(headers)
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
            .build()
            .map_err(|e| SourceError::Other(format!("cannot build HTTP client: {e}")))?;
        let (tx, rx) = mpsc::channel(QUEUE);
        Ok(Box::new(HlsSource {
            fetcher: Fetcher {
                client,
                url: self.url.clone(),
                choice: self.choice,
                live_edge: u64::from(self.input.live_edge_segments),
                timeout,
                stats: Arc::clone(&self.stats),
                tx,
                aligner: TsAligner::new(),
                aligner_sync: AlignerSync::default(),
                position: None,
                started: false,
                pending_discontinuity: false,
            },
            player: Player {
                rx,
                stats: Arc::clone(&self.stats),
                looping: LoopFixer::new(),
                sched_end: tokio::time::Instant::now(),
                first: true,
            },
        }))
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
    /// The playlist uses something this input cannot play.
    Unsupported(&'static str),
}

/// Why a download failed.
enum FetchError {
    Cancelled,
    Failed(String),
}

impl FetchError {
    fn failed(reason: impl Into<String>) -> Self {
        Self::Failed(reason.into())
    }
}

/// Where the fetcher is in a media playlist.
struct Position {
    /// The media playlist (final URL after redirects).
    media_url: Url,
    /// Sequence number of the next segment to fetch.
    next: u64,
}

struct Fetcher {
    client: Client,
    url: Url,
    choice: Choice,
    live_edge: u64,
    timeout: Duration,
    stats: Arc<HlsStats>,
    tx: mpsc::Sender<Item>,
    aligner: TsAligner,
    aligner_sync: AlignerSync,
    /// Kept across sessions so a reconnect to the same playlist continues without a restart.
    position: Option<Position>,
    /// A segment was queued before (the next first segment is not the start of the stream).
    started: bool,
    /// The next queued segment must be flagged as a discontinuity.
    pending_discontinuity: bool,
}

impl Fetcher {
    async fn run(&mut self, ctx: &SourceCtx) {
        let mut delay = MIN_BACKOFF;
        let mut retry_log = RetryLog::new();
        loop {
            ctx.set_status(SourceStatus::Connecting);
            let wait = match self.session(ctx).await {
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
                Ended::Lost { reason, healthy } => {
                    self.stats.reconnects.inc();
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

    /// Loads the playlists and follows the media playlist until something goes wrong.
    async fn session(&mut self, ctx: &SourceCtx) -> Ended {
        let cancel = &ctx.cancel;
        let lost = |reason: String| Ended::Lost {
            reason,
            healthy: false,
        };

        let (final_url, text) = match self.get_playlist(&self.url, cancel).await {
            Ok(r) => r,
            Err(FetchError::Cancelled) => return Ended::Cancelled,
            Err(FetchError::Failed(e)) => return lost(e),
        };
        let mut media_url = final_url;
        let mut media = match hls_playlist::parse(&text) {
            Ok(Playlist::Media(m)) => {
                self.stats.variant_bandwidth.set(0);
                m
            }
            Ok(Playlist::Master(master)) => {
                match self.load_variant(&master, &media_url, cancel).await {
                    Ok((url, m)) => {
                        media_url = url;
                        m
                    }
                    Err(Ended::Lost { reason, .. }) => return lost(reason),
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
        loop {
            if let Some(what) = media.unsupported {
                return Ended::Unsupported(what);
            }
            match self.fetch_new(&media, &media_url, ctx).await {
                Err(FetchError::Cancelled) => return Ended::Cancelled,
                Err(FetchError::Failed(e)) => {
                    return Ended::Lost { reason: e, healthy };
                }
                Ok(queued) => healthy |= queued > 0,
            }
            if media.end_list {
                return Ended::Finished;
            }

            // Wait, then reload (retrying a failed reload a few times).
            let mut wait = (media.target_duration / 2).clamp(MIN_RELOAD, MAX_RELOAD);
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Ended::Cancelled,
                    () = tokio::time::sleep(wait) => {}
                }
                match self.get_playlist(&media_url, cancel).await {
                    Err(FetchError::Cancelled) => return Ended::Cancelled,
                    Err(FetchError::Failed(e)) => {
                        failures += 1;
                        if failures >= MAX_RELOAD_FAILURES {
                            return Ended::Lost { reason: e, healthy };
                        }
                        wait = RELOAD_RETRY;
                    }
                    Ok((url, text)) => match hls_playlist::parse(&text) {
                        Ok(Playlist::Media(m)) => {
                            failures = 0;
                            self.stats.playlist_reloads.inc();
                            media_url = url;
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
        }
    }

    fn same_position(&self, media_url: &Url) -> Option<&Position> {
        self.position.as_ref().filter(|p| p.media_url == *media_url)
    }

    /// Chooses a variant of `master` and loads its media playlist.
    async fn load_variant(
        &mut self,
        master: &MasterPlaylist,
        master_url: &Url,
        cancel: &CancellationToken,
    ) -> Result<(Url, MediaPlaylist), Ended> {
        let lost = |reason: String| Ended::Lost {
            reason,
            healthy: false,
        };
        let Some(variant) = master.choose(self.choice) else {
            return Err(lost(format!(
                "variant {:?} does not exist: the master playlist lists {} variants",
                self.choice,
                master.variants.len()
            )));
        };
        let variant_url = master_url
            .join(&variant.uri)
            .map_err(|e| lost(format!("invalid variant URI: {e}")))?;
        if !matches!(variant_url.scheme(), "http" | "https") {
            return Err(lost("variant URI is not http(s)".into()));
        }
        self.stats.variant_bandwidth.set(variant.bandwidth);
        tracing::debug!(
            bandwidth = variant.bandwidth,
            resolution = ?variant.resolution,
            codecs = ?variant.codecs,
            "HLS variant chosen"
        );
        let (url, text) = match self.get_playlist(&variant_url, cancel).await {
            Ok(r) => r,
            Err(FetchError::Cancelled) => return Err(Ended::Cancelled),
            Err(FetchError::Failed(e)) => return Err(lost(e)),
        };
        match hls_playlist::parse(&text) {
            Ok(Playlist::Media(m)) => Ok((url, m)),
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

    /// Downloads and queues the segments of `media` that were not queued before. Returns how
    /// many were queued.
    async fn fetch_new(
        &mut self,
        media: &MediaPlaylist,
        media_url: &Url,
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
        let start = match self.same_position(media_url).map(|p| p.next) {
            None => {
                if self.started {
                    // Another playlist or a restart: not a continuation of what was queued.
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
        self.position = Some(Position {
            media_url: media_url.clone(),
            next: start,
        });

        let mut queued = 0;
        for seg in media.segments.iter().filter(|s| s.sequence >= start) {
            let fetched = match media_url.join(&seg.uri) {
                Ok(url) if matches!(url.scheme(), "http" | "https") => {
                    self.fetch_segment(&url, &ctx.cancel).await
                }
                _ => Err(FetchError::failed("invalid segment URI")),
            };
            if let Some(p) = &mut self.position {
                p.next = seg.sequence + 1;
            }
            match fetched {
                Err(FetchError::Cancelled) => return Err(FetchError::Cancelled),
                Err(FetchError::Failed(e)) => {
                    self.stats.segments_failed.inc();
                    self.pending_discontinuity = true;
                    warn_on_air!(ctx, sequence = seg.sequence, "HLS segment skipped: {e}");
                }
                Ok(data) => {
                    self.stats.segments_fetched.inc();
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
                }
            }
        }
        Ok(queued)
    }

    /// Downloads one segment and aligns it to TS packets.
    async fn fetch_segment(
        &mut self,
        url: &Url,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, FetchError> {
        let started = Instant::now();
        let (_, raw) = self.get(url, MAX_SEGMENT_BYTES, cancel).await?;
        let elapsed = started.elapsed().as_secs_f64().max(0.001);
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
            return Err(FetchError::failed("not an MPEG-TS segment"));
        }
        Ok(data)
    }

    async fn get_playlist(
        &self,
        url: &Url,
        cancel: &CancellationToken,
    ) -> Result<(Url, String), FetchError> {
        let loaded = async {
            let (url, body) = self.get(url, MAX_PLAYLIST_BYTES, cancel).await?;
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

    /// GET with the overall timeout and a size limit. Returns the final URL (after redirects,
    /// the base for relative URIs) and the body.
    async fn get(
        &self,
        url: &Url,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<(Url, Vec<u8>), FetchError> {
        let work = async {
            let mut response = self
                .client
                .get(url.clone())
                .send()
                .await
                .map_err(|e| FetchError::failed(e.without_url().to_string()))?;
            if !response.status().is_success() {
                return Err(FetchError::failed(format!(
                    "HTTP status {}",
                    response.status()
                )));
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
            r = tokio::time::timeout(self.timeout, work) => match r {
                Ok(r) => r,
                Err(_) => Err(FetchError::failed(format!("timed out after {:?}", self.timeout))),
            },
        }
    }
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
                    if !self.play(segment, ctx).await {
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
    fn key_distinguishes_the_variant() {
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
    }

    #[test]
    fn rejects_other_schemes() {
        assert!(HlsFactory::new(&input("ftp://example.test/a.m3u8")).is_err());
        assert!(HlsFactory::new(&input("not a url")).is_err());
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
}
