//! A one-off probe of a source: open it on its own, read for a few seconds, close it again.
//!
//! [`probe_source`] runs the source of a [`SourceFactory`] outside the [`crate::SourceRegistry`]:
//! with a private bus, no subscribers of the engine and no restart. It is what "does this input
//! work?" of the dashboard uses (`POST /api/v1/inputs/probe`): nothing of the running config is
//! touched, and the source is cancelled (and aborted when it does not stop in time) when the
//! window ends.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::bus::{RecvError, SourceBusTx};
use crate::chunk::TsChunk;
use crate::source::{AirState, Demand, SourceCtx, SourceFactory, SourceStatus};
use crate::stats::SourceStats;

/// How a probe ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeEnd {
    /// The source published its first data after this long (`None`: no data at all).
    pub first_data: Option<Duration>,
    /// Transport stream bytes received.
    pub bytes: u64,
    /// The source ended (or never started) with this error before the window was over.
    pub error: Option<String>,
    /// The last status the source reported (`Running` once it connected and receives).
    pub status: SourceStatus,
}

/// Opens the source of `factory` and calls `on_chunk` for every chunk it publishes during
/// `window` (`Some(chunk)`), and about every 250 ms with `None` so a caller can tick an
/// analyzer. Returns early when the source fails.
pub async fn probe_source<F>(
    factory: &Arc<dyn SourceFactory>,
    window: Duration,
    mut on_chunk: F,
) -> ProbeEnd
where
    F: FnMut(Option<&TsChunk>),
{
    let source = match factory.create() {
        Ok(source) => source,
        Err(e) => {
            return ProbeEnd {
                first_data: None,
                bytes: 0,
                error: Some(e.to_string()),
                status: SourceStatus::Failed {
                    reason: e.to_string(),
                },
            };
        }
    };
    let bus = SourceBusTx::new(crate::bus::SOURCE_BUS_CAPACITY);
    let mut rx = bus.subscribe();
    let (status_tx, status_rx) = watch::channel(SourceStatus::Connecting);
    let (_demand_tx, demand) = watch::channel(Demand::all());
    let cancel = CancellationToken::new();
    let ctx = SourceCtx {
        key: factory.key(),
        bus,
        status: status_tx,
        demand,
        cancel: cancel.clone(),
        stats: Arc::new(SourceStats::default()),
        // A probe is "on air": its connection trouble is its answer, not a log line at debug.
        air: AirState::default(),
    };
    let started = Instant::now();
    let mut task = tokio::spawn(source.run(ctx));
    let deadline = started + window;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut first_data = None;
    let mut bytes = 0u64;
    let mut error = None;
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => break,
            _ = tick.tick() => on_chunk(None),
            chunk = rx.recv() => match chunk {
                Ok(chunk) => {
                    first_data.get_or_insert_with(|| started.elapsed());
                    bytes += chunk.len() as u64;
                    on_chunk(Some(&chunk));
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
            ended = &mut task => {
                error = match ended {
                    Ok(Ok(())) => Some("the source ended".to_owned()),
                    Ok(Err(e)) => Some(e.to_string()),
                    Err(e) => Some(format!("the source task failed: {e}")),
                };
                // Take what the source published just before it ended.
                while let Ok(chunk) = rx.try_recv() {
                    first_data.get_or_insert_with(|| started.elapsed());
                    bytes += chunk.len() as u64;
                    on_chunk(Some(&chunk));
                }
                on_chunk(None);
                return ProbeEnd {
                    first_data,
                    bytes,
                    error,
                    status: status_rx.borrow().clone(),
                };
            }
        }
    }
    on_chunk(None);
    let status = status_rx.borrow().clone();
    cancel.cancel();
    if tokio::time::timeout(Duration::from_secs(2), &mut task)
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
    }
    if let SourceStatus::Failed { reason } = &status {
        error = Some(reason.clone());
    }
    ProbeEnd {
        first_data,
        bytes,
        error,
        status,
    }
}
