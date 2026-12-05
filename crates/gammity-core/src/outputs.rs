//! [`OutputSet`]: the supervised outputs of one publisher (a stream or a multiplex).
//!
//! Every output runs in its own runner task, which subscribes to the publisher's bus and
//! restarts the output (with backoff) when it fails or panics; only that output is affected.
//! [`OutputSet::reconcile`] stops outputs that are gone or whose fingerprint changed and
//! starts the new ones. The [`Supervisor`](crate::Supervisor) keeps one set per stream, the
//! [`MuxManager`](crate::mux::MuxManager) one per multiplex.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::bus::{RecvError, StreamBusTx};
use crate::component_filter::{ComponentFilter, FilterState};
use crate::gate::SendGate;
use crate::output::{CaptureFeed, OutputCtx, OutputId, OutputSpec, OutputStatus};
use crate::restart::{Backoff, Exit, RestartPolicy, TaskHandle, classify, sleep_or_cancel};
use crate::stats::OutputStats;
use crate::stream::StreamId;
use crate::supervisor::OutputInfo;

/// How the outputs of a set are run.
#[derive(Debug, Clone)]
pub(crate) struct OutputEnv {
    /// Id of the publisher (`OutputCtx::stream_id`).
    pub(crate) publisher: StreamId,
    /// The bus the outputs subscribe to.
    pub(crate) bus: StreamBusTx,
    /// Parent of the outputs' tokens.
    pub(crate) cancel: CancellationToken,
    pub(crate) tracker: TaskTracker,
    pub(crate) restart: RestartPolicy,
    pub(crate) stop_timeout: Duration,
}

#[derive(Debug)]
struct OutputSlot {
    fingerprint: u64,
    handle: TaskHandle,
    stats: Arc<OutputStats>,
    status: watch::Receiver<OutputStatus>,
    gate: crate::gate::SendGate,
}

/// The running outputs of one publisher. See the module docs.
#[derive(Debug, Default)]
pub(crate) struct OutputSet {
    outputs: HashMap<OutputId, OutputSlot>,
}

impl OutputSet {
    /// An empty set.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Starts every output of `specs` that is not running yet.
    pub(crate) fn start(&mut self, env: &OutputEnv, specs: &[OutputSpec]) {
        for spec in specs {
            if !self.outputs.contains_key(&spec.id) {
                let slot = spawn(env, spec.clone());
                self.outputs.insert(spec.id.clone(), slot);
            }
        }
    }

    /// Stops outputs that are not in `wanted` (by id and fingerprint), then starts the new
    /// ones.
    pub(crate) async fn reconcile(&mut self, env: &OutputEnv, wanted: &[OutputSpec]) {
        let stale: Vec<OutputId> = self
            .outputs
            .iter()
            .filter(|(id, o)| {
                !wanted
                    .iter()
                    .any(|w| &w.id == *id && w.fingerprint == o.fingerprint)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            if let Some(out) = self.outputs.remove(&id) {
                tracing::info!(stream = %env.publisher, output = %id, "stopping output");
                out.handle.stop(env.stop_timeout).await;
            }
        }
        self.start(env, wanted);
    }

    /// Stops every output.
    pub(crate) async fn stop_all(&mut self, timeout: Duration) {
        crate::restart::stop_all(self.take_handles(), timeout).await;
    }

    /// Takes every output out of the set; the caller stops their tasks.
    pub(crate) fn take_handles(&mut self) -> Vec<TaskHandle> {
        self.outputs.drain().map(|(_, out)| out.handle).collect()
    }

    /// Read-only information, sorted by id.
    pub(crate) fn infos(&self) -> Vec<OutputInfo> {
        let mut outputs: Vec<OutputInfo> = self
            .outputs
            .iter()
            .map(|(oid, o)| OutputInfo {
                id: oid.clone(),
                stats: Arc::clone(&o.stats),
                status: o.status.clone(),
                gate: o.gate.clone(),
            })
            .collect();
        outputs.sort_by(|a, b| a.id.cmp(&b.id));
        outputs
    }
}

fn spawn(env: &OutputEnv, spec: OutputSpec) -> OutputSlot {
    tracing::info!(stream = %env.publisher, output = %spec.id, "starting output");
    let cancel = env.cancel.child_token();
    let stats = Arc::new(OutputStats::default());
    let (status_tx, status_rx) = watch::channel(OutputStatus::Idle);
    let fingerprint = spec.fingerprint;
    let gate = spec.gate.clone();
    if let CaptureFeed::Bus(filter) = spec.factory.capture_feed() {
        env.tracker.spawn(feed_capture(
            env.bus.clone(),
            filter,
            Arc::clone(&stats),
            gate.clone(),
            cancel.clone(),
        ));
    }
    let runner = OutputRunner {
        stream_id: env.publisher.clone(),
        spec,
        tracker: env.tracker.clone(),
        bus: env.bus.clone(),
        stats: Arc::clone(&stats),
        status: status_tx,
        restart: env.restart,
        stop_timeout: env.stop_timeout,
        cancel: cancel.clone(),
    };
    OutputSlot {
        fingerprint,
        handle: TaskHandle {
            cancel,
            join: env.tracker.spawn(runner.run()),
        },
        stats,
        status: status_rx,
        gate,
    }
}

/// Feeds the tap of an output that never reads its own bus ([`CaptureFeed::Bus`]): while a
/// capture is attached, reads the stream bus once for the output, through `filter`, and copies
/// every chunk to the tap (chunks are skipped while the send gate is closed, as
/// [`OutputCtx::next`] does). Without a capture it holds no receiver, so it costs nothing.
async fn feed_capture(
    bus: StreamBusTx,
    filter: Option<Arc<ComponentFilter>>,
    stats: Arc<OutputStats>,
    gate: SendGate,
    cancel: CancellationToken,
) {
    let tap = &stats.tap;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = tap.wait_active() => {}
        }
        let mut rx = bus.subscribe();
        if let Some(f) = filter.as_ref().filter(|f| !f.is_empty()) {
            rx = rx.with_filter(FilterState::new(Arc::clone(f)));
        }
        loop {
            let received = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                r = rx.recv() => r,
            };
            match received {
                Ok(chunk) => {
                    if !tap.is_active() {
                        // The capture is over: let go of the bus until the next one.
                        break;
                    }
                    if gate.is_open() {
                        tap.ts(chunk.data());
                    }
                }
                // The receiver's filter learns of the gap itself; a capture counts no lag.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    }
}

/// Waits for an attempt; on cancellation stops it within `stop_timeout`. Returns `None`
/// when cancelled, otherwise how the attempt ended.
pub(crate) async fn supervise_attempt<T, E: std::fmt::Display>(
    mut handle: tokio::task::JoinHandle<Result<T, E>>,
    cancel: &CancellationToken,
    stop_timeout: Duration,
) -> Option<(Exit, Option<T>)> {
    tokio::select! {
        result = &mut handle => {
            if cancel.is_cancelled() {
                return None;
            }
            Some(match result {
                Ok(Ok(v)) => (Exit::Ok, Some(v)),
                Ok(Err(e)) => (classify::<E>(Ok(Err(e))), None),
                Err(join) => (classify::<E>(Err(join)), None),
            })
        }
        _ = cancel.cancelled() => {
            // The attempt's token is a child of `cancel`, so it is already cancelled.
            if tokio::time::timeout(stop_timeout, &mut handle).await.is_err() {
                tracing::warn!("task did not stop within {stop_timeout:?}, aborting");
                handle.abort();
                let _ = handle.await;
            }
            None
        }
    }
}

/// Background task that keeps one output running.
struct OutputRunner {
    stream_id: StreamId,
    spec: OutputSpec,
    tracker: TaskTracker,
    bus: StreamBusTx,
    stats: Arc<OutputStats>,
    status: watch::Sender<OutputStatus>,
    restart: RestartPolicy,
    stop_timeout: Duration,
    cancel: CancellationToken,
}

impl OutputRunner {
    async fn run(self) {
        let mut backoff = Backoff::new(self.restart);
        while !self.cancel.is_cancelled() {
            self.stats.starts.inc();
            self.status.send_replace(OutputStatus::Starting);
            let ctx = OutputCtx {
                stream_id: self.stream_id.clone(),
                output_id: self.spec.id.clone(),
                bus: self.bus.subscribe(),
                status: self.status.clone(),
                cancel: self.cancel.child_token(),
                stats: Arc::clone(&self.stats),
                gate: self.spec.gate.clone(),
            };
            let factory = Arc::clone(&self.spec.factory);
            let started = Instant::now();
            let handle = self.tracker.spawn(async move {
                let output = factory.create()?;
                output.run(ctx).await
            });
            let Some((exit, _)) = supervise_attempt(handle, &self.cancel, self.stop_timeout).await
            else {
                break;
            };
            let reason = match exit {
                Exit::Ok => "output ended".to_owned(),
                Exit::Failed(e) => e,
                Exit::Panicked(p) => format!("output panicked: {p}"),
            };
            self.stats.failures.inc();
            let delay = backoff.next_delay(started.elapsed());
            tracing::warn!(stream = %self.stream_id, output = %self.spec.id, %reason, retry_in = ?delay, "output stopped, restarting");
            self.status.send_replace(OutputStatus::Failed { reason });
            if !sleep_or_cancel(delay, &self.cancel).await {
                break;
            }
        }
        self.status.send_replace(OutputStatus::Stopped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock;
    use crate::tap::{TapKind, TapMode, TapSink};

    async fn until(what: &str, mut f: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_bus_fed_capture_reads_the_bus_only_while_a_capture_runs() {
        let bus = StreamBusTx::new(64);
        let stats = Arc::new(OutputStats::default());
        let cancel = CancellationToken::new();
        let feeder = tokio::spawn(feed_capture(
            bus.clone(),
            None,
            Arc::clone(&stats),
            SendGate::open(),
            cancel.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(bus.receiver_count(), 0, "no capture: no reader of the bus");

        let (sink, rx) = TapSink::new(TapMode::Ts, 64);
        stats.tap.attach(&sink);
        until("the feeder subscribes", || bus.receiver_count() == 1).await;
        for n in 0..3 {
            bus.send(mock::chunk(0x100, n * 7, 7));
        }
        until("three chunks are copied", || sink.accepted() == 3).await;
        for _ in 0..3 {
            let record = rx.try_recv().unwrap();
            assert!(matches!(record.kind, TapKind::Ts(ref d) if d.len() == 7 * 188));
        }

        // A second capture of the same output shares the one reader.
        let (second, _rx2) = TapSink::new(TapMode::Ts, 64);
        stats.tap.attach(&second);
        bus.send(mock::chunk(0x100, 21, 7));
        until("both captures get the chunk", || second.accepted() == 1).await;
        assert_eq!(bus.receiver_count(), 1);

        stats.tap.detach(&sink);
        stats.tap.detach(&second);
        bus.send(mock::chunk(0x100, 28, 7));
        until("the feeder lets go of the bus", || {
            bus.receiver_count() == 0
        })
        .await;
        assert_eq!(sink.accepted(), 4);

        cancel.cancel();
        feeder.await.unwrap();
    }
}
