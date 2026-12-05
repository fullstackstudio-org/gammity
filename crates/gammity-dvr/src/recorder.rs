//! [`DvrRecorder`]: the output that records the outgoing TS of a stream into its archive
//! (AD-16).
//!
//! The recorder subscribes to the stream bus like any other output, cuts the stream with its
//! own [`Cutter`] and pushes every segment, stamped with the wall clock, to the
//! [`ArchiveHandle`] of its archive. It never slows the stream down:
//!
//! - reading the bus is all it does on the async runtime; `push` never blocks (a full queue
//!   drops the segment and the archive records the gap);
//! - a lagged bus read is a discontinuity in the archive, never backpressure;
//! - while the [`DvrManager`] is not ready yet (boot-time recovery of the archives runs off the
//!   runtime) the segments are dropped and the stream carries on;
//! - an archive that fails (disk full, write error) leaves every other output running; the
//!   recorder only reports the state.
//!
//! Wall-clock stamps. A segment is stamped when the cutter delivers it: the end of the segment
//! is the arrival time of the chunk that closed it, the start is the end minus the duration
//! (taken from the stream's timestamps). Consecutive segments of an unbroken timeline are
//! chained (the start of one is the end of the previous), so the archive has no overlaps or
//! tiny gaps from chunk delivery jitter; the chain follows the wall clock again as soon as the
//! two drift more than [`SNAP_MS`] apart or the timeline breaks.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputStatus, StreamEvent,
    StreamEventKind, StreamEvents,
};
use gammity_segment::{Cutter, CutterConfig, Segment};

use crate::manager::{ArchiveHandle, ArchiveState, DvrManager};
use crate::retention::RetentionConfig;
use crate::{Clock, DvrError, SegmentData, SystemClock};

/// A chained segment start may differ this much from the wall clock before the chain is
/// dropped and the wall clock is followed again.
const SNAP_MS: i64 = 1500;
/// Without a chunk for this long the stream is off air and the archive is paused: the extent
/// in progress is sealed instead of staying open.
const IDLE_AFTER: Duration = Duration::from_secs(5);
/// How often the recorder looks at the state of its archive.
const TICK: Duration = Duration::from_secs(1);

/// The [`DvrManager`] of the process, shared between the engine (which builds it at start
/// while the streams already run), the recorders and the API.
#[derive(Debug, Clone, Default)]
pub struct DvrHandle(Arc<RwLock<HandleState>>);

#[derive(Debug, Default)]
struct HandleState {
    manager: Option<Arc<DvrManager>>,
    /// Why the manager could not be built.
    error: Option<String>,
    /// The subscriber of the sealed extents; kept here so it survives a manager that is built
    /// later or replaced.
    sealed: Option<tokio::sync::mpsc::Sender<crate::sealed::SealedExtent>>,
}

impl DvrHandle {
    /// A handle without a manager (DVR not started or not ready).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The manager, once it is ready.
    #[must_use]
    pub fn get(&self) -> Option<Arc<DvrManager>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .manager
            .clone()
    }

    /// Installs (or removes) the manager.
    pub fn set(&self, manager: Option<Arc<DvrManager>>) {
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if let (Some(m), Some(tx)) = (&manager, &state.sealed) {
            m.sealed().connect(tx.clone());
        }
        state.manager = manager;
        state.error = None;
    }

    /// Subscribes to the extents the recorders seal, also before the manager exists. A new
    /// subscription replaces the old one. A full channel drops the notification (counted by
    /// [`SealedHub::dropped`](crate::SealedHub::dropped) of the manager).
    pub fn subscribe_sealed(
        &self,
        capacity: usize,
    ) -> tokio::sync::mpsc::Receiver<crate::sealed::SealedExtent> {
        let (tx, rx) = tokio::sync::mpsc::channel(capacity.max(1));
        let mut state = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(m) = &state.manager {
            m.sealed().connect(tx.clone());
        }
        state.sealed = Some(tx);
        rx
    }

    /// Records that the manager could not be built: the recorders report it and retry.
    pub fn fail(&self, reason: impl Into<String>) {
        self.0.write().unwrap_or_else(PoisonError::into_inner).error = Some(reason.into());
    }

    /// Why the manager could not be built, if it could not.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .error
            .clone()
    }
}

/// What a recorder needs to know about its archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecorderConfig {
    /// Archive name (the stream id).
    pub archive: String,
    /// Target segment length in seconds.
    pub segment_s: u32,
    /// Retention of the archive.
    pub retention: RetentionConfig,
}

/// Source of the wall-clock stamp of a chunk. Tests replace it.
pub trait WallClock: Send + Sync + std::fmt::Debug + 'static {
    /// Unix milliseconds at which a chunk that arrived at `recv` was received.
    fn wall_ms(&self, recv: Instant) -> i64;
}

/// The system clock minus the age of the chunk.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemWall;

impl WallClock for SystemWall {
    fn wall_ms(&self, recv: Instant) -> i64 {
        let age = i64::try_from(recv.elapsed().as_millis()).unwrap_or(0);
        SystemClock.now_ms().saturating_sub(age)
    }
}

/// Creates [`DvrRecorder`]s for one stream. The supervisor calls it again on every restart.
#[derive(Debug)]
pub struct DvrRecorderFactory {
    handle: DvrHandle,
    cfg: RecorderConfig,
    events: StreamEvents,
    wall: Arc<dyn WallClock>,
}

impl DvrRecorderFactory {
    /// A factory recording into the archive of `cfg` once `handle` has a manager. State
    /// changes of the archive are published on `events`.
    #[must_use]
    pub fn new(handle: DvrHandle, cfg: RecorderConfig, events: StreamEvents) -> Self {
        Self {
            handle,
            cfg,
            events,
            wall: Arc::new(SystemWall),
        }
    }

    /// The same factory with another wall clock (tests).
    #[must_use]
    pub fn with_wall(mut self, wall: Arc<dyn WallClock>) -> Self {
        self.wall = wall;
        self
    }
}

impl OutputFactory for DvrRecorderFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(DvrRecorder {
            handle: self.handle.clone(),
            cfg: self.cfg.clone(),
            events: self.events.clone(),
            wall: Arc::clone(&self.wall),
        }))
    }
}

/// The recording output of a stream.
#[derive(Debug)]
pub struct DvrRecorder {
    handle: DvrHandle,
    cfg: RecorderConfig,
    events: StreamEvents,
    wall: Arc<dyn WallClock>,
}

/// Wall-clock starts of the segments the cutter delivers, chained over an unbroken timeline.
#[derive(Debug, Default)]
pub(crate) struct Timeline {
    /// Where the next segment of an unbroken timeline starts.
    chain: Option<i64>,
}

impl Timeline {
    /// The start (Unix ms) of each of `segments`, the last of which ended at `end_ms`.
    pub(crate) fn starts(&mut self, segments: &[Segment], end_ms: i64) -> Vec<i64> {
        let durations: Vec<i64> = segments
            .iter()
            .map(|s| i64::try_from(s.duration_90k * 1000 / 90_000).unwrap_or(i64::MAX))
            .collect();
        // The wall clock of every start, counted back from the end.
        let mut ideal = vec![0i64; segments.len()];
        let mut end = end_ms;
        for i in (0..segments.len()).rev() {
            end = end.saturating_sub(durations[i]);
            ideal[i] = end;
        }
        let mut out = Vec::with_capacity(segments.len());
        for (i, seg) in segments.iter().enumerate() {
            let start = match self.chain {
                Some(next) if !seg.discontinuity && (ideal[i] - next).abs() <= SNAP_MS => next,
                _ => ideal[i],
            };
            self.chain = Some(start.saturating_add(durations[i]));
            out.push(start);
        }
        out
    }

    /// The timeline broke (lost chunks): the next segment follows the wall clock.
    pub(crate) fn broken(&mut self) {
        self.chain = None;
    }
}

/// The archive side of a running recorder.
struct Run {
    cfg: RecorderConfig,
    events: StreamEvents,
    handle: DvrHandle,
    archive: Option<ArchiveHandle>,
    timeline: Timeline,
    /// The last state reported as an event.
    reported: Option<ArchiveState>,
    paused_idle: bool,
    /// Segments dropped while the manager was not ready.
    unready_drops: u64,
}

impl Run {
    fn event(&self, kind: StreamEventKind, reason: String) {
        self.events.send(StreamEvent {
            stream: gammity_core::StreamId::new(&self.cfg.archive),
            kind,
            input: None,
            from: None,
            reason,
            at_ms: u64::try_from(SystemClock.now_ms()).unwrap_or(0),
            switch: None,
        });
    }

    /// Opens the archive once the manager is ready. `Ok(false)`: not ready yet.
    async fn ensure_archive(&mut self) -> Result<bool, OutputError> {
        if self.archive.is_some() {
            return Ok(true);
        }
        let Some(manager) = self.handle.get() else {
            return match self.handle.error() {
                Some(e) => Err(OutputError::Other(format!(
                    "the DVR archive is unavailable: {e}"
                ))),
                None => Ok(false),
            };
        };
        match manager
            .open_archive_async(&self.cfg.archive, self.cfg.retention)
            .await
        {
            Ok(a) => {
                self.archive = Some(a);
                // A previous recorder may have left the archive paused (stream off air).
                let _ = manager.set_idle(&self.cfg.archive, false);
                self.paused_idle = false;
                Ok(true)
            }
            Err(DvrError::ShuttingDown) => Ok(false),
            Err(e) => Err(OutputError::Other(format!(
                "opening the archive {:?} failed: {e}",
                self.cfg.archive
            ))),
        }
    }

    /// Hands finished segments to the archive.
    async fn push(
        &mut self,
        finished: &mut Vec<Segment>,
        end_ms: i64,
        ctx: &OutputCtx,
    ) -> Result<(), OutputError> {
        if finished.is_empty() {
            return Ok(());
        }
        let starts = self.timeline.starts(finished, end_ms);
        let ready = self.ensure_archive().await?;
        for (seg, start) in finished.drain(..).zip(starts) {
            let Some(archive) = self.archive.as_ref().filter(|_| ready) else {
                self.unready_drops += 1;
                continue;
            };
            let data = SegmentData {
                parts: seg.parts,
                len: seg.len,
                duration_90k: seg.duration_90k,
                start_pts: seg.start_pts,
                discontinuity: seg.discontinuity,
                keyframe: seg.keyframe,
            };
            archive.push(data, start);
        }
        if ready {
            ctx.set_status(OutputStatus::Running);
        }
        Ok(())
    }

    /// Data arrived again: resumes an archive that was paused while the stream was off air.
    fn resume(&mut self) {
        if self.paused_idle
            && let Some(manager) = self.handle.get()
            && manager.set_idle(&self.cfg.archive, false).is_ok()
        {
            self.paused_idle = false;
        }
    }

    /// Looks at the archive state (once a second): publishes the events of the changes and
    /// pauses an archive whose stream is off air.
    fn tick(&mut self, idle: bool) {
        let Some(archive) = &self.archive else { return };
        if idle != self.paused_idle
            && let Some(manager) = self.handle.get()
            && manager.set_idle(&self.cfg.archive, idle).is_ok()
        {
            self.paused_idle = idle;
        }
        let state = archive.state();
        if self.reported == Some(state) {
            return;
        }
        let was = self.reported.replace(state);
        match state {
            ArchiveState::DiskFull => {
                let why = archive
                    .stats()
                    .last_error
                    .unwrap_or_else(|| "the archive disk is full".to_owned());
                self.event(StreamEventKind::DvrDiskFull, why);
            }
            ArchiveState::Recording => {
                let why = match was {
                    None => "recording started",
                    Some(ArchiveState::DiskFull) => "recording again after a full disk",
                    Some(ArchiveState::Error) => "recording again after a write error",
                    Some(_) => "recording again",
                };
                self.event(StreamEventKind::DvrRecording, why.to_owned());
            }
            _ => {}
        }
    }
}

#[async_trait]
impl Output for DvrRecorder {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let mut cutter = Cutter::new(CutterConfig::new(Duration::from_secs(u64::from(
            self.cfg.segment_s,
        ))));
        let mut run = Run {
            cfg: self.cfg.clone(),
            events: self.events.clone(),
            handle: self.handle.clone(),
            archive: None,
            timeline: Timeline::default(),
            reported: None,
            paused_idle: false,
            unready_drops: 0,
        };
        let mut finished: Vec<Segment> = Vec::new();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_data = Instant::now();
        ctx.set_status(OutputStatus::Starting);
        loop {
            tokio::select! {
                biased;
                _ = tick.tick() => {
                    run.tick(last_data.elapsed() >= IDLE_AFTER);
                    if run.archive.is_none()
                        && (run.handle.get().is_some() || run.handle.error().is_some())
                    {
                        // The manager became ready while the stream is quiet.
                        run.ensure_archive().await?;
                        if run.archive.is_some() {
                            ctx.set_status(OutputStatus::Running);
                        }
                    }
                }
                event = ctx.next() => match event {
                    OutputEvent::Chunk(chunk) => {
                        last_data = Instant::now();
                        run.resume();
                        cutter.push(chunk.data(), chunk.recv(), &mut finished);
                        let end = self.wall.wall_ms(chunk.recv());
                        run.push(&mut finished, end, &ctx).await?;
                    }
                    OutputEvent::Lagged(_) => {
                        // Lost chunks: close the segment in progress and start a new
                        // timeline; the archive marks the break.
                        cutter.discontinuity(&mut finished);
                        let end = self.wall.wall_ms(Instant::now());
                        run.push(&mut finished, end, &ctx).await?;
                        run.timeline.broken();
                    }
                    OutputEvent::Closed | OutputEvent::Cancelled => break,
                },
            }
        }
        // Leaving: the segment in progress is closed and queued; dropping the handle seals
        // the extent.
        cutter.discontinuity(&mut finished);
        let end = self.wall.wall_ms(Instant::now());
        run.push(&mut finished, end, &ctx).await?;
        if let Some(archive) = run.archive.take() {
            drop(archive);
        }
        if run.unready_drops > 0 {
            tracing::warn!(
                archive = %run.cfg.archive,
                segments = run.unready_drops,
                "DVR segments dropped while the archive was not ready"
            );
        }
        ctx.set_status(OutputStatus::Stopped);
        Ok(())
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;
