//! The modulator output against a fake card: the settings reach the driver, the stream is
//! written in order, a host without the device reports `unavailable`, and a failing card
//! fails the output so the supervisor retries it.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use gammity_config::model::ModulatorOutput;
use gammity_core::mock::wait_until;
use gammity_core::stats::OutputStats;
use gammity_core::{
    OutputCtx, OutputError, OutputFactory, OutputId, OutputStatus, StreamBusTx, StreamId, TsChunk,
};
use gammity_dvb::modulator::{
    ModulatorBackend, ModulatorDevice, ModulatorError, ModulatorParams, ModulatorStatus,
};
use gammity_output::ModulatorFactory;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(5);

/// What the fake card saw.
#[derive(Default)]
struct Card {
    opened_with: Mutex<Option<ModulatorParams>>,
    written: Mutex<Vec<u8>>,
    /// Times the device was opened, muted and closed.
    opens: std::sync::atomic::AtomicUsize,
    mutes: std::sync::atomic::AtomicUsize,
    closes: std::sync::atomic::AtomicUsize,
}

#[derive(Debug)]
enum Behaviour {
    Works,
    NoDevice,
    WriteFails,
}

struct FakeBackend {
    card: Arc<Card>,
    behaviour: Behaviour,
}

impl std::fmt::Debug for FakeBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeBackend")
            .field("behaviour", &self.behaviour)
            .finish_non_exhaustive()
    }
}

struct FakeDevice {
    card: Arc<Card>,
    fails: bool,
}

impl ModulatorDevice for FakeDevice {
    fn write(&mut self, ts: &[u8]) -> std::io::Result<usize> {
        if self.fails {
            return Err(std::io::Error::other("fifo underrun"));
        }
        // A card that takes at most 376 bytes per call.
        let n = ts.len().min(376);
        self.card
            .written
            .lock()
            .unwrap()
            .extend_from_slice(&ts[..n]);
        Ok(n)
    }

    fn status(&mut self) -> Result<ModulatorStatus, ModulatorError> {
        Ok(ModulatorStatus::default())
    }

    fn mute(&mut self, on: bool) -> Result<bool, ModulatorError> {
        if on {
            self.card
                .mutes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(true)
    }
}

impl Drop for FakeDevice {
    fn drop(&mut self) {
        self.card
            .closes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl ModulatorBackend for FakeBackend {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn open(&self, params: &ModulatorParams) -> Result<Box<dyn ModulatorDevice>, ModulatorError> {
        match self.behaviour {
            Behaviour::NoDevice => Err(ModulatorError::NotSupported(format!(
                "{}: no such device",
                params.device
            ))),
            Behaviour::Works | Behaviour::WriteFails => {
                *self.card.opened_with.lock().unwrap() = Some(params.clone());
                self.card
                    .opens
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Box::new(FakeDevice {
                    card: Arc::clone(&self.card),
                    fails: matches!(self.behaviour, Behaviour::WriteFails),
                }))
            }
        }
    }
}

fn config(extra: serde_json::Value) -> ModulatorOutput {
    let mut v = serde_json::json!({
        "id": "qam", "device": "/dev/dvb/adapter1/mod0", "frequency_mhz": 114.0,
        "symbol_rate_kbd": 6875, "attenuation_db": 4
    });
    for (k, val) in extra.as_object().into_iter().flatten() {
        v[k] = val.clone();
    }
    serde_json::from_value(v).unwrap()
}

struct Running {
    bus: StreamBusTx,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), OutputError>>,
    status: watch::Receiver<OutputStatus>,
    stats: Arc<OutputStats>,
}

fn start(behaviour: Behaviour) -> (Running, Arc<Card>) {
    start_gated(behaviour, gammity_core::gate::SendGate::open())
}

fn start_gated(behaviour: Behaviour, gate: gammity_core::gate::SendGate) -> (Running, Arc<Card>) {
    let card = Arc::new(Card::default());
    let backend = Arc::new(FakeBackend {
        card: Arc::clone(&card),
        behaviour,
    });
    let factory = ModulatorFactory::new("news", &config(serde_json::json!({})))
        .unwrap()
        .with_backend(backend);
    let bus = StreamBusTx::new(1 << 12);
    let cancel = CancellationToken::new();
    let (status_tx, status) = watch::channel(OutputStatus::Idle);
    let stats = Arc::new(OutputStats::default());
    let ctx = OutputCtx {
        stream_id: StreamId::new("news"),
        output_id: OutputId::new("qam"),
        bus: bus.subscribe(),
        status: status_tx,
        cancel: cancel.clone(),
        stats: Arc::clone(&stats),
        gate,
    };
    let task = tokio::spawn(factory.create().unwrap().run(ctx));
    (
        Running {
            bus,
            cancel,
            task,
            status,
            stats,
        },
        card,
    )
}

fn packets(seed: u8, n: usize) -> Bytes {
    let mut v = Vec::with_capacity(n * 188);
    for i in 0..n {
        let mut p = [seed; 188];
        p[0] = 0x47;
        p[1] = u8::try_from(i % 250).unwrap();
        v.extend_from_slice(&p);
    }
    Bytes::from(v)
}

#[tokio::test]
async fn the_stream_reaches_the_card_in_order_with_the_configured_settings() {
    let (run, card) = start(Behaviour::Works);
    let mut status = run.status.clone();
    assert!(
        wait_until(WAIT, || *status.borrow_and_update()
            == OutputStatus::Running)
        .await,
        "never running"
    );
    let params = card.opened_with.lock().unwrap().clone().unwrap();
    assert_eq!(params.device, "/dev/dvb/adapter1/mod0");
    assert_eq!(params.frequency_hz, 114_000_000);
    assert_eq!(params.symbol_rate, 6_875_000);
    assert_eq!(params.attenuation_db, Some(4));

    let mut expected = Vec::new();
    for seed in 1..=20u8 {
        let chunk = packets(seed, 7);
        expected.extend_from_slice(&chunk);
        run.bus.send(TsChunk::new_unchecked(chunk, Instant::now()));
    }
    assert!(
        wait_until(WAIT, || card.written.lock().unwrap().len()
            == expected.len())
        .await,
        "card got {} of {} bytes",
        card.written.lock().unwrap().len(),
        expected.len()
    );
    assert_eq!(*card.written.lock().unwrap(), expected);
    assert_eq!(run.stats.snapshot().chunks, 20);
    assert_eq!(run.stats.snapshot().dropped_chunks, 0);

    run.cancel.cancel();
    run.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_host_without_the_device_reports_unavailable_and_is_not_retried() {
    let (run, card) = start(Behaviour::NoDevice);
    let mut status = run.status.clone();
    assert!(
        wait_until(WAIT, || matches!(
            &*status.borrow_and_update(),
            OutputStatus::Unavailable { reason } if reason.contains("no such device")
        ))
        .await,
        "status: {:?}",
        *run.status.borrow()
    );
    // The task stays alive (waiting to be cancelled) instead of failing into a retry loop.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!run.task.is_finished());
    assert!(card.opened_with.lock().unwrap().is_none());
    run.cancel.cancel();
    run.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_failing_card_fails_the_output() {
    let (run, _card) = start(Behaviour::WriteFails);
    let mut status = run.status.clone();
    assert!(
        wait_until(WAIT, || *status.borrow_and_update()
            == OutputStatus::Running)
        .await
    );
    // The first chunk makes the writer fail; later chunks find the queue closed.
    let result = tokio::time::timeout(WAIT, async {
        loop {
            run.bus
                .send(TsChunk::new_unchecked(packets(9, 7), Instant::now()));
            if run.task.is_finished() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(result.is_ok(), "the output did not fail");
    let err = run.task.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("fifo underrun"), "{err}");
}

#[test]
fn invalid_settings_do_not_build() {
    let bad = config(serde_json::json!({ "attenuation_db": 40 }));
    assert!(ModulatorFactory::new("news", &bad).is_err());
}

#[tokio::test]
async fn an_unimplemented_driver_reports_unavailable() {
    for backend in ["hides", "tbs"] {
        let factory =
            ModulatorFactory::new("news", &config(serde_json::json!({ "backend": backend })))
                .unwrap();
        let bus = StreamBusTx::new(1 << 12);
        let cancel = CancellationToken::new();
        let (status_tx, mut status) = watch::channel(OutputStatus::Idle);
        let ctx = OutputCtx {
            stream_id: StreamId::new("news"),
            output_id: OutputId::new("qam"),
            bus: bus.subscribe(),
            status: status_tx,
            cancel: cancel.clone(),
            stats: Arc::new(OutputStats::default()),
            gate: gammity_core::gate::SendGate::open(),
        };
        let task = tokio::spawn(factory.create().unwrap().run(ctx));
        assert!(
            wait_until(WAIT, || matches!(
                &*status.borrow_and_update(),
                OutputStatus::Unavailable { reason } if reason.contains("not implemented")
            ))
            .await,
            "{backend}: {:?}",
            *status.borrow()
        );
        cancel.cancel();
        task.await.unwrap().unwrap();
    }
}

static GATE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

fn gate_now() -> u64 {
    GATE_NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// Task 15.7: the card is opened only while the gate is open; once the gate has been closed
/// for the stop budget it is muted and closed, and opened again when the gate opens.
#[tokio::test]
async fn the_card_is_open_only_while_the_gate_is_open() {
    use std::sync::atomic::Ordering::SeqCst;
    let gates = gammity_core::gate::Gates::new(gate_now);
    let cell = gates.cell("news/qam");
    let (run, card) = start_gated(Behaviour::Works, gates.gate("news/qam"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        card.opens.load(SeqCst),
        0,
        "closed gate: the card stays closed"
    );
    assert_eq!(*run.status.borrow(), OutputStatus::Idle);
    cell.set_until(gate_now() + 60_000);
    assert!(wait_until(WAIT, || *run.status.borrow() == OutputStatus::Running).await);
    let chunk = packets(9, 7);
    let len = chunk.len();
    run.bus.send(TsChunk::new_unchecked(chunk, Instant::now()));
    assert!(wait_until(WAIT, || card.written.lock().unwrap().len() == len).await);
    assert_eq!(card.opens.load(SeqCst), 1);
    GATE_NOW.fetch_add(120_000, SeqCst);
    for seed in 10..=15u8 {
        run.bus
            .send(TsChunk::new_unchecked(packets(seed, 7), Instant::now()));
    }
    assert!(
        wait_until(WAIT, || card.closes.load(SeqCst) == 1).await,
        "closed after the stop budget"
    );
    assert_eq!(card.mutes.load(SeqCst), 1, "muted before it was closed");
    assert_eq!(
        card.written.lock().unwrap().len(),
        len,
        "nothing written after the deadline"
    );
    assert!(wait_until(WAIT, || *run.status.borrow() == OutputStatus::Idle).await);
    cell.set_until(gate_now() + 60_000);
    assert!(
        wait_until(WAIT, || card.opens.load(SeqCst) == 2).await,
        "opened again"
    );
    run.cancel.cancel();
    run.task.await.unwrap().unwrap();
}
