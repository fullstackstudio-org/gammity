//! Test doubles: a mock source, a mock output and a pipeline with a panic trigger.
//!
//! Available in this crate's tests and, with the `test-util` feature, to other crates.
//! Packets made by [`packet`] carry a sequence number in their payload, so tests can check
//! order and completeness with [`seq`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use gammity_ts::packet::{SYNC_BYTE, TS_PACKET_SIZE};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::batch::TsBatch;
use crate::bus::SourceBusTx;
use crate::chunk::TsChunk;
use crate::output::{Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputStatus};
use crate::source::{Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus};
use crate::stats::SourceStats;
use crate::stream::{PacketStage, PassAll, Pipeline, PipelineFactory, StageCtx};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A payload-only packet on `pid` with CC `seq & 0xF` and `seq` (big endian) at payload start.
pub fn packet(pid: u16, seq: u64) -> [u8; TS_PACKET_SIZE] {
    let mut p = [0xFFu8; TS_PACKET_SIZE];
    p[0] = SYNC_BYTE;
    p[1] = ((pid >> 8) & 0x1F) as u8;
    p[2] = (pid & 0xFF) as u8;
    p[3] = 0x10 | (seq & 0x0F) as u8;
    p[4..12].copy_from_slice(&seq.to_be_bytes());
    p
}

/// The sequence number of a packet made by [`packet`].
pub fn seq(packet: &[u8]) -> Option<u64> {
    let bytes: [u8; 8] = packet.get(4..12)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

/// A chunk of `n` packets on `pid` with sequence numbers `first..first + n`.
pub fn chunk(pid: u16, first: u64, n: usize) -> TsChunk {
    let mut v = Vec::with_capacity(n * TS_PACKET_SIZE);
    for i in 0..n as u64 {
        v.extend_from_slice(&packet(pid, first + i));
    }
    TsChunk::new_unchecked(Bytes::from(v), std::time::Instant::now())
}

/// Polls `cond` every millisecond until it holds or `timeout` passes. Returns the last result.
pub async fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[derive(Debug, Default)]
struct SourceShared {
    running: Option<(SourceBusTx, Arc<SourceStats>)>,
    start_times: Vec<Instant>,
}

#[derive(Debug)]
struct SourceInner {
    key: SourceKey,
    shared: Mutex<SourceShared>,
    fail_now: Notify,
    fail_on_start: AtomicBool,
    running: AtomicUsize,
}

/// Factory of a source that publishes whatever the test feeds it.
///
/// Every created source registers its bus while it runs; [`MockSourceFactory::feed`]
/// publishes on it. The source can be made to fail on demand or on every start. Clones
/// share state.
#[derive(Debug, Clone)]
pub struct MockSourceFactory {
    inner: Arc<SourceInner>,
}

impl MockSourceFactory {
    /// A mock source with the given key.
    pub fn new(key: &str) -> Self {
        Self {
            inner: Arc::new(SourceInner {
                key: SourceKey::new(key),
                shared: Mutex::new(SourceShared::default()),
                fail_now: Notify::new(),
                fail_on_start: AtomicBool::new(false),
                running: AtomicUsize::new(0),
            }),
        }
    }

    /// As a trait object for specs and the registry.
    pub fn as_factory(&self) -> Arc<dyn SourceFactory> {
        Arc::new(self.clone())
    }

    /// Publishes a chunk on the running source. Returns false when no source runs.
    pub fn feed(&self, chunk: TsChunk) -> bool {
        match &lock(&self.inner.shared).running {
            Some((bus, stats)) => {
                stats.record_chunk(chunk.packet_count());
                bus.send(chunk);
                true
            }
            None => false,
        }
    }

    /// Makes the running source return an error.
    pub fn fail(&self) {
        self.inner.fail_now.notify_waiters();
    }

    /// When true, every start fails right away.
    pub fn set_fail_on_start(&self, fail: bool) {
        self.inner.fail_on_start.store(fail, Ordering::SeqCst);
    }

    /// Number of source starts so far.
    pub fn starts(&self) -> usize {
        lock(&self.inner.shared).start_times.len()
    }

    /// Start times (tokio clock).
    pub fn start_times(&self) -> Vec<Instant> {
        lock(&self.inner.shared).start_times.clone()
    }

    /// Number of source tasks currently running (0 or 1 when shared correctly).
    pub fn running(&self) -> usize {
        self.inner.running.load(Ordering::SeqCst)
    }

    /// True when a source runs and accepts [`MockSourceFactory::feed`].
    pub fn is_running(&self) -> bool {
        lock(&self.inner.shared).running.is_some()
    }
}

impl SourceFactory for MockSourceFactory {
    fn key(&self) -> SourceKey {
        self.inner.key.clone()
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(MockSource {
            inner: Arc::clone(&self.inner),
        }))
    }
}

struct MockSource {
    inner: Arc<SourceInner>,
}

/// Unregisters the source when its run future ends or is dropped.
struct RunningGuard<'a>(&'a SourceInner);

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.shared).running = None;
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Source for MockSource {
    async fn run(self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        let f = &*self.inner;
        lock(&f.shared).start_times.push(Instant::now());
        if f.fail_on_start.load(Ordering::SeqCst) {
            return Err(SourceError::Other("mock start failure".to_owned()));
        }
        f.running.fetch_add(1, Ordering::SeqCst);
        lock(&f.shared).running = Some((ctx.bus.clone(), Arc::clone(&ctx.stats)));
        let _guard = RunningGuard(f);
        ctx.set_status(SourceStatus::Running);
        tokio::select! {
            _ = ctx.cancel.cancelled() => Ok(()),
            _ = f.fail_now.notified() => Err(SourceError::Other("mock failure".to_owned())),
        }
    }
}

/// Behaviour of a mock output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockOutputMode {
    /// Reads every chunk as soon as it arrives.
    Reading,
    /// Subscribes but does not read until [`MockOutputFactory::release`] is called.
    Stalled,
    /// Ignores cancellation (a task stuck in a blocking call): only an abort ends it.
    IgnoresCancel,
}

/// Something a mock output observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockEvent {
    /// A packet with this sequence number.
    Packet(u64),
    /// A lag notice with the number of missed chunks.
    Lagged(u64),
}

#[derive(Debug)]
struct OutputShared {
    mode: MockOutputMode,
    events: Mutex<Vec<MockEvent>>,
    release: Notify,
    released: AtomicBool,
    starts: AtomicUsize,
    running: AtomicUsize,
}

/// Factory of an output that records what it receives.
#[derive(Debug, Clone)]
pub struct MockOutputFactory {
    shared: Arc<OutputShared>,
}

impl MockOutputFactory {
    /// A mock output in the given mode.
    pub fn new(mode: MockOutputMode) -> Self {
        Self {
            shared: Arc::new(OutputShared {
                mode,
                events: Mutex::new(Vec::new()),
                release: Notify::new(),
                released: AtomicBool::new(false),
                starts: AtomicUsize::new(0),
                running: AtomicUsize::new(0),
            }),
        }
    }

    /// As a trait object for specs.
    pub fn as_factory(&self) -> Arc<dyn OutputFactory> {
        Arc::new(self.clone())
    }

    /// Lets a stalled output start reading.
    pub fn release(&self) {
        self.shared.released.store(true, Ordering::SeqCst);
        self.shared.release.notify_waiters();
    }

    /// Everything observed so far.
    pub fn events(&self) -> Vec<MockEvent> {
        lock(&self.shared.events).clone()
    }

    /// Sequence numbers of the received packets, in order.
    pub fn seqs(&self) -> Vec<u64> {
        lock(&self.shared.events)
            .iter()
            .filter_map(|e| match e {
                MockEvent::Packet(s) => Some(*s),
                MockEvent::Lagged(_) => None,
            })
            .collect()
    }

    /// Total missed chunks reported by `Lagged` events.
    pub fn lagged_chunks(&self) -> u64 {
        lock(&self.shared.events)
            .iter()
            .map(|e| match e {
                MockEvent::Lagged(n) => *n,
                MockEvent::Packet(_) => 0,
            })
            .sum()
    }

    /// Number of output starts so far.
    pub fn starts(&self) -> usize {
        self.shared.starts.load(Ordering::SeqCst)
    }

    /// Number of output tasks currently running.
    pub fn running(&self) -> usize {
        self.shared.running.load(Ordering::SeqCst)
    }
}

impl OutputFactory for MockOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(MockOutput {
            shared: Arc::clone(&self.shared),
        }))
    }
}

struct MockOutput {
    shared: Arc<OutputShared>,
}

struct OutputRunningGuard<'a>(&'a OutputShared);

impl Drop for OutputRunningGuard<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Output for MockOutput {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let s = &*self.shared;
        s.starts.fetch_add(1, Ordering::SeqCst);
        s.running.fetch_add(1, Ordering::SeqCst);
        let _guard = OutputRunningGuard(s);
        ctx.set_status(OutputStatus::Running);
        if s.mode == MockOutputMode::IgnoresCancel {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
        }
        if s.mode == MockOutputMode::Stalled && !s.released.load(Ordering::SeqCst) {
            let released = s.release.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if !s.released.load(Ordering::SeqCst) {
                tokio::select! {
                    _ = ctx.cancel.cancelled() => return Ok(()),
                    _ = released => {}
                }
            }
        }
        loop {
            match ctx.next().await {
                OutputEvent::Chunk(c) => {
                    let mut ev = lock(&s.events);
                    ev.extend(c.packets().filter_map(|p| seq(p)).map(MockEvent::Packet));
                }
                OutputEvent::Lagged(n) => lock(&s.events).push(MockEvent::Lagged(n)),
                OutputEvent::Closed | OutputEvent::Cancelled => return Ok(()),
            }
        }
    }
}

/// Stage that panics once when its trigger is set.
#[derive(Debug)]
struct PanicStage {
    trigger: Arc<AtomicBool>,
}

impl PacketStage for PanicStage {
    fn process(&mut self, _batch: &mut TsBatch, _ctx: &mut StageCtx) {
        if self.trigger.swap(false, Ordering::SeqCst) {
            panic!("mock stage panic");
        }
    }
}

/// Passthrough pipeline with a stage that panics on the next batch after [`MockPipeline::trigger_panic`].
#[derive(Debug, Clone, Default)]
pub struct MockPipeline {
    trigger: Arc<AtomicBool>,
    builds: Arc<AtomicUsize>,
}

impl MockPipeline {
    /// A new pipeline factory.
    pub fn new() -> Self {
        Self::default()
    }

    /// As a trait object for specs.
    pub fn as_factory(&self) -> Arc<dyn PipelineFactory> {
        Arc::new(self.clone())
    }

    /// Makes the stage panic on the next batch.
    pub fn trigger_panic(&self) {
        self.trigger.store(true, Ordering::SeqCst);
    }

    /// Number of pipelines built (one per stream task start).
    pub fn builds(&self) -> usize {
        self.builds.load(Ordering::SeqCst)
    }
}

impl PipelineFactory for MockPipeline {
    fn build(&self) -> Pipeline {
        self.builds.fetch_add(1, Ordering::SeqCst);
        Pipeline {
            selector: Box::new(PassAll),
            stages: vec![Box::new(PanicStage {
                trigger: Arc::clone(&self.trigger),
            })],
        }
    }
}
