//! The `modulator` output: the stream is written to a DVB modulator card (experimental).
//!
//! The driver sits behind [`gammity_dvb::modulator::ModulatorBackend`]. The output opens the
//! device in a blocking task (the settings of the config are applied while opening) and hands
//! the chunks of the stream to a writer thread through a bounded queue: a write to a modulator
//! blocks while the card's FIFO is full, and that blocking is what paces the stream, so it
//! must never run on the async runtime. A full queue drops the newest chunk (counted in the
//! output's `dropped_chunks`) instead of stalling the stream.
//!
//! In a cluster (task 15.7) the device is open only while the output's send gate is open:
//! the writer asks the gate before every write, and once the gate has been closed for
//! [`SESSION_STOP`] the output mutes the card (when the driver supports it) and closes the
//! device, and opens it again when the gate opens.
//!
//! A host without the device (or with a driver that is not implemented) is not an error:
//! the output reports [`OutputStatus::Unavailable`] and waits to be cancelled, like a preview
//! output without `ffmpeg`.

use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use gammity_config::model::ModulatorOutput;
use gammity_core::gate::SESSION_STOP;
use gammity_core::{
    Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputStatus, StreamId,
};
use gammity_dvb::modulator::{
    ModulatorBackend, ModulatorDevice, ModulatorError, ModulatorParams, backend_for,
};

use crate::OutputBuildError;

/// Chunks the writer thread may be behind before new ones are dropped.
const QUEUE_CHUNKS: usize = 256;
/// How often the writer thread asks the card for its status.
const STATUS_EVERY: Duration = Duration::from_secs(5);

/// Builds [`ModulatorOutput`] instances.
#[derive(Debug, Clone)]
pub struct ModulatorFactory {
    stream: StreamId,
    params: ModulatorParams,
    backend: Arc<dyn ModulatorBackend>,
}

impl ModulatorFactory {
    /// A factory for `config` on `stream_id`, with the driver the config names.
    ///
    /// # Errors
    ///
    /// [`OutputBuildError::Invalid`] for settings no card accepts.
    pub fn new(stream_id: &str, config: &ModulatorOutput) -> Result<Self, OutputBuildError> {
        let params = ModulatorParams::from_config(config)
            .map_err(|e| OutputBuildError::Invalid(e.to_string()))?;
        Ok(Self {
            stream: StreamId::new(stream_id),
            params,
            backend: backend_for(config.backend),
        })
    }

    /// The same factory with another driver (tests use a fake card).
    #[must_use]
    pub fn with_backend(mut self, backend: Arc<dyn ModulatorBackend>) -> Self {
        self.backend = backend;
        self
    }
}

impl OutputFactory for ModulatorFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(ModulatorTask {
            factory: self.clone(),
        }))
    }
}

#[derive(Debug)]
struct ModulatorTask {
    factory: ModulatorFactory,
}

/// State shared with the writer thread.
#[derive(Default)]
struct Shared {
    /// Why the writer thread ended, when it ended because of a write error.
    error: Mutex<Option<String>>,
}

/// How one stretch with the device open ended.
enum Opened {
    /// Cancelled or the stream ended: the output ends.
    Stop,
    /// The send gate stayed closed for [`SESSION_STOP`]: the device was closed on purpose.
    Gated,
    /// The writer failed.
    Failed(String),
}

#[async_trait]
impl Output for ModulatorTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let f = self.factory;
        loop {
            // Open the card only while the send gate is open (task 15.7): a node whose
            // cluster fence ended, or one that waits for the job, has the device closed (and
            // muted first when the driver can).
            if !ctx.may_send() {
                ctx.set_status(OutputStatus::Idle);
                let gate = ctx.gate.clone();
                loop {
                    tokio::select! {
                        biased;
                        () = gate.opened() => break,
                        ev = ctx.next() => if matches!(ev, OutputEvent::Closed | OutputEvent::Cancelled) {
                            return Ok(());
                        },
                    }
                }
            }
            ctx.set_status(OutputStatus::Starting);
            let backend = Arc::clone(&f.backend);
            let params = f.params.clone();
            let opened = tokio::task::spawn_blocking(move || backend.open(&params))
                .await
                .map_err(|e| OutputError::Other(format!("modulator open task failed: {e}")))?;
            let device = match opened {
                Ok(device) => device,
                Err(ModulatorError::NotSupported(reason)) => {
                    tracing::warn!(
                        stream = %f.stream,
                        output = %ctx.output_id,
                        device = %f.params.device,
                        "modulator not available on this host: {reason}"
                    );
                    ctx.set_status(OutputStatus::Unavailable { reason });
                    // Not retried: nothing changes until the config does.
                    ctx.cancel.cancelled().await;
                    return Ok(());
                }
                Err(e) => return Err(OutputError::Other(e.to_string())),
            };
            match Self::with_device(device, &mut ctx).await? {
                Opened::Stop => return Ok(()),
                Opened::Failed(reason) => return Err(OutputError::Other(reason)),
                Opened::Gated => {
                    tracing::info!(stream = %f.stream, output = %ctx.output_id, "modulator closed: the cluster fence closed its gate");
                }
            }
        }
    }
}

impl ModulatorTask {
    /// Writes the stream to the open `device` until the output ends, the writer fails or the
    /// gate has been closed for [`SESSION_STOP`].
    async fn with_device(
        device: Box<dyn ModulatorDevice>,
        ctx: &mut OutputCtx,
    ) -> Result<Opened, OutputError> {
        let shared = Arc::new(Shared::default());
        let (tx, handle) = spawn_writer(device, ctx, Arc::clone(&shared))?;
        ctx.set_status(OutputStatus::Running);
        let gate = ctx.gate.clone();
        let gated = gate.closed_for(SESSION_STOP);
        tokio::pin!(gated);
        let end = loop {
            tokio::select! {
                () = &mut gated => break Opened::Gated,
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => match tx.try_send(chunk.into_data()) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => ctx.stats.dropped_chunks.inc(),
                        Err(TrySendError::Disconnected(_)) => {
                            let reason = shared
                                .error
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .take()
                                .unwrap_or_else(|| "the modulator writer stopped".to_owned());
                            break Opened::Failed(reason);
                        }
                    },
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed | OutputEvent::Cancelled => break Opened::Stop,
                },
            }
        };
        // Closing the queue ends the writer thread once its current write returns; it mutes
        // (when the driver can) and closes the device then. It is not joined: a write
        // blocked on a stuck card must not hold up the shutdown.
        drop(tx);
        drop(handle);
        Ok(end)
    }
}

/// Starts the thread that writes the queued chunks to the card.
fn spawn_writer(
    mut device: Box<dyn ModulatorDevice>,
    ctx: &OutputCtx,
    shared: Arc<Shared>,
) -> Result<(SyncSender<Bytes>, std::thread::JoinHandle<()>), OutputError> {
    let (tx, rx) = sync_channel::<Bytes>(QUEUE_CHUNKS);
    let name = format!("modulator-{}-{}", ctx.stream_id, ctx.output_id);
    let log_name = name.clone();
    // The cluster fence of the output (task 15.7): asked right before every write.
    let gate = ctx.gate.clone();
    let gated = Arc::clone(&ctx.stats);
    let handle = std::thread::Builder::new()
        .name(name)
        .spawn(move || {
            let mut last_status = Instant::now();
            let mut warned = (false, false);
            let mute_on_close = gate.clone();
            while let Ok(chunk) = rx.recv() {
                let mut rest: &[u8] = &chunk;
                while !rest.is_empty() {
                    if !gate.is_open() {
                        gated.gated_chunks.inc();
                        break;
                    }
                    match device.write(rest) {
                        Ok(0) => {
                            fail(&shared, "the modulator accepted no data".to_owned());
                            return;
                        }
                        Ok(n) => rest = &rest[n.min(rest.len())..],
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => {
                            fail(&shared, format!("write to the modulator failed: {e}"));
                            return;
                        }
                    }
                }
                if last_status.elapsed() >= STATUS_EVERY {
                    last_status = Instant::now();
                    if let Ok(status) = device.status() {
                        // Warn once per condition, not every poll.
                        if status.over_temperature && !warned.0 {
                            tracing::warn!(thread = %log_name, "modulator reports over-temperature");
                        }
                        if status.lock_lost && !warned.1 {
                            tracing::warn!(thread = %log_name, "modulator lost its PLL lock");
                        }
                        warned = (status.over_temperature, status.lock_lost);
                    }
                }
            }
            // The queue closed: when that was the gate, take the carrier off first if the
            // driver can (the device is closed right after, when it is dropped).
            if gate_is_closed(&mute_on_close) {
                match device.mute(true) {
                    Ok(true) => tracing::debug!(thread = %log_name, "modulator muted"),
                    Ok(false) => {}
                    Err(e) => tracing::debug!(thread = %log_name, "modulator cannot be muted: {e}"),
                }
            }
        })
        .map_err(OutputError::Io)?;
    Ok((tx, handle))
}

fn gate_is_closed(gate: &gammity_core::gate::SendGate) -> bool {
    gate.is_gated() && !gate.is_open()
}

fn fail(shared: &Shared, reason: String) {
    *shared.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason);
}
