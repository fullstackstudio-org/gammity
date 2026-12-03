//! The `ci` adapter: an external CI card (Astra's "external CI").
//!
//! The transport stream of a multiplex is written to the TS device of the card
//! (`/dev/dvb/adapterN/ciM` or `secM`, see [`CiTsNode`](gammity_config::model::CiTsNode)) and
//! read back from it, descrambled by the CAM in the card. What comes back goes through the
//! same pump, SI monitor and planner as a tuner's DVR, so the adapter is an ordinary DVB
//! source: streams read it with `{"type": "dvb", "adapter": "<id>", "pnr": ..}`, and the CA
//! hook sends `ca_pmt` for the programs they want, like on a tuner with a CI slot.
//!
//! - The feeder (a task) follows the bus of the multiplex ([`MuxFeeds`]) and hands chunks to
//!   the control thread through a bounded queue (dropped when full, never blocking the mux).
//! - The control thread opens the TS device, writes the queued chunks (blocking writes, at
//!   most one second each) and reopens the device after an error, a restart or the watchdog.
//! - There is no tuning: the state is `locked` while the device is open and the multiplex
//!   runs, `no_lock` while the multiplex is missing, `no_device`/`error` when the device
//!   cannot be opened. A scan is refused.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use gammity_config::{diff::AdapterChange, model::Adapter};
use gammity_core::{RecvError, StreamBusTx, TsChunk};
use tokio::sync::mpsc;

use crate::{
    adapter::{ControlCmd, PumpMsg, Shared, TaskEnv},
    backend::{TsSink, TunerBackend},
    scan::ScanState,
    status::AdapterEventKind,
    tune::{AdapterState, Failure},
};

/// Chunks queued between the feeder and the writer.
pub(crate) const CI_QUEUE: usize = 512;
/// How long one write to the card may take.
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// Where `ci` adapters find the bus of their multiplex (the binary looks it up among the
/// running multiplexes).
pub trait MuxFeeds: Send + Sync + 'static {
    /// The bus of multiplex `id`, while it runs.
    fn bus(&self, id: &str) -> Option<StreamBusTx>;
}

/// Follows the bus of the configured multiplex and queues its chunks for the writer.
pub(crate) async fn feeder(
    shared: Arc<Shared>,
    feeds: Option<Arc<dyn MuxFeeds>>,
    queue: std_mpsc::SyncSender<TsChunk>,
    mux_ok: Arc<AtomicBool>,
    unit: Duration,
) {
    let mut config_rx = shared.config.subscribe();
    let retry = unit.max(Duration::from_millis(10));
    loop {
        let multiplex = config_rx.borrow_and_update().multiplex.clone();
        let bus = multiplex
            .as_deref()
            .and_then(|id| feeds.as_ref().and_then(|f| f.bus(id)));
        let Some(bus) = bus else {
            mux_ok.store(false, Ordering::Relaxed);
            tokio::select! {
                () = shared.stopped.cancelled() => return,
                () = tokio::time::sleep(retry) => {}
            }
            continue;
        };
        mux_ok.store(true, Ordering::Relaxed);
        let mut rx = bus.subscribe();
        loop {
            tokio::select! {
                biased;
                () = shared.stopped.cancelled() => return,
                changed = config_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    if config_rx.borrow().multiplex != multiplex {
                        break;
                    }
                }
                chunk = rx.recv() => match chunk {
                    Ok(chunk) => match queue.try_send(chunk) {
                        Ok(()) | Err(std_mpsc::TrySendError::Full(_)) => {}
                        Err(std_mpsc::TrySendError::Disconnected(_)) => return,
                    },
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                },
            }
        }
    }
}

/// The control thread of a `ci` adapter. See the [module documentation](self).
pub(crate) struct CiControl {
    shared: Arc<Shared>,
    backend: Arc<dyn TunerBackend>,
    unit: Duration,
    adapter: Arc<Adapter>,
    rx: std_mpsc::Receiver<ControlCmd>,
    pump: mpsc::UnboundedSender<PumpMsg>,
    abort: Arc<AtomicBool>,
    chunks: std_mpsc::Receiver<TsChunk>,
    mux_ok: Arc<AtomicBool>,
    sink: Option<Box<dyn TsSink>>,
    next_open: Instant,
    error: Option<(AdapterState, String)>,
    restarts: u64,
    stop: bool,
}

impl CiControl {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        shared: Arc<Shared>,
        adapter: Arc<Adapter>,
        env: &TaskEnv,
        rx: std_mpsc::Receiver<ControlCmd>,
        pump: mpsc::UnboundedSender<PumpMsg>,
        abort: Arc<AtomicBool>,
        chunks: std_mpsc::Receiver<TsChunk>,
        mux_ok: Arc<AtomicBool>,
    ) -> Self {
        Self {
            shared,
            backend: Arc::clone(&env.backend),
            unit: env.time_unit,
            adapter,
            rx,
            pump,
            abort,
            chunks,
            mux_ok,
            sink: None,
            next_open: Instant::now(),
            error: None,
            restarts: 0,
            stop: false,
        }
    }

    pub(crate) fn run(mut self) {
        tracing::debug!(adapter = %self.shared.id, "ci adapter thread started");
        while !self.stop && !self.abort.load(Ordering::SeqCst) {
            while let Ok(cmd) = self.rx.try_recv() {
                self.handle(cmd);
            }
            if self.stop {
                break;
            }
            if self.sink.is_none() && Instant::now() >= self.next_open {
                self.open();
            }
            self.publish();
            match self.chunks.recv_timeout(Duration::from_millis(50)) {
                Ok(chunk) => self.write(&chunk),
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        self.close();
        tracing::debug!(adapter = %self.shared.id, "ci adapter thread stopped");
    }

    fn handle(&mut self, cmd: ControlCmd) {
        match cmd {
            ControlCmd::Config(adapter, change) => {
                self.adapter = adapter;
                if change == AdapterChange::Restart {
                    self.restart("config changed");
                }
            }
            ControlCmd::Filters(_) => {}
            ControlCmd::NoData => self.restart("no data from the CI card"),
            ControlCmd::ReadFailed(failure) => {
                let reason = match failure {
                    Failure::DeviceGone => "the CI card vanished".to_owned(),
                    Failure::Unsupported(r)
                    | Failure::Busy(r)
                    | Failure::Config(r)
                    | Failure::Other(r) => r,
                };
                self.restart(&reason);
            }
            ControlCmd::Restart(reason) => self.restart(&reason),
            ControlCmd::Scan(job) => job.finish(
                ScanState::Failed,
                Some("a ci adapter has no tuner to scan with".to_owned()),
            ),
            ControlCmd::Stop => self.stop = true,
        }
    }

    fn restart(&mut self, reason: &str) {
        if self.sink.is_some() {
            self.restarts += 1;
            self.shared
                .emit(AdapterEventKind::Restart, Some(reason.to_owned()));
        }
        self.close();
        self.next_open = Instant::now();
    }

    fn close(&mut self) {
        if self.sink.take().is_some() {
            let _ = self.pump.send(PumpMsg::Drop);
        }
    }

    fn open(&mut self) {
        let ci = self.adapter.ci.clone().unwrap_or_default();
        let node = ci.ts_node.unwrap_or_default();
        match self
            .backend
            .open_ci_ts(self.adapter.adapter, node, ci.device)
        {
            Ok(pipe) => {
                tracing::info!(
                    adapter = %self.shared.id,
                    device = %format!("adapter{}/{}{}", self.adapter.adapter, node.as_str(), ci.device),
                    "CI card opened"
                );
                // A new stream: the SI monitor (and with it the CA hook) starts over.
                let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
                self.shared.generation_tx.send_replace(generation);
                let _ = self.pump.send(PumpMsg::Reader(pipe.reader));
                self.sink = Some(pipe.sink);
                self.error = None;
                // Whatever queued while the device was closed is stale.
                while self.chunks.try_recv().is_ok() {}
            }
            Err(err) => {
                let failure = Failure::of(&err);
                let (state, reason) = match failure {
                    Failure::DeviceGone => (AdapterState::NoDevice, "no such CI card".to_owned()),
                    Failure::Unsupported(r)
                    | Failure::Busy(r)
                    | Failure::Config(r)
                    | Failure::Other(r) => (AdapterState::Error, r),
                };
                if self.error.as_ref().map(|e| &e.1) != Some(&reason) {
                    tracing::warn!(adapter = %self.shared.id, "cannot open the CI card: {reason}");
                }
                self.error = Some((state, reason));
                self.next_open = Instant::now() + self.unit.max(Duration::from_millis(10));
            }
        }
    }

    fn write(&mut self, chunk: &TsChunk) {
        let Some(sink) = self.sink.as_mut() else {
            return;
        };
        if let Err(err) = sink.write_all(chunk.data(), WRITE_TIMEOUT) {
            tracing::warn!(adapter = %self.shared.id, "writing to the CI card failed: {err}");
            self.restart(&format!("write failed: {err}"));
            self.next_open = Instant::now() + self.unit.max(Duration::from_millis(10));
        }
    }

    fn publish(&self) {
        let (state, error) = if self.sink.is_some() {
            if self.mux_ok.load(Ordering::Relaxed) {
                (AdapterState::Locked, None)
            } else {
                (
                    AdapterState::NoLock,
                    Some(format!(
                        "multiplex {:?} is not running",
                        self.adapter.multiplex.as_deref().unwrap_or("")
                    )),
                )
            }
        } else {
            match &self.error {
                Some((state, reason)) => (*state, Some(reason.clone())),
                None => (AdapterState::Tuning, None),
            }
        };
        let restarts = self.restarts;
        let lock = state == AdapterState::Locked;
        let mut became_locked = false;
        self.shared.update(|s| {
            let mut changed = false;
            if s.state != state || s.error != error {
                if s.state != state {
                    s.since = SystemTime::now();
                    became_locked = lock;
                }
                s.state = state;
                s.error = error;
                changed = true;
            }
            if s.restarts != restarts {
                s.restarts = restarts;
                changed = true;
            }
            changed
        });
        if became_locked {
            self.shared.emit(AdapterEventKind::Lock, None);
        }
    }
}
