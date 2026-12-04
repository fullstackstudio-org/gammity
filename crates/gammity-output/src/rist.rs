//! RIST output on the shared [`gammity_rist`] transport (librist, see docs/rist.md).
//!
//! One librist sender context with all paths of the output (the main one and `peers`):
//! callers send to their receiver, listeners wait for receivers to connect. librist
//! reconnects by itself, so the context lives as long as the output; a context that cannot
//! be created (port in use, host not resolvable) fails the output, and the supervisor
//! restarts it with backoff.
//!
//! Every bus chunk (at most 7 packets) becomes one RIST payload, sent without waiting
//! (librist queues and retransmits from its own buffer of `buffer_ms`). The link figures (peers,
//! RTT, bitrate, packets sent and retransmitted) go to the output's
//! [`TransportStats`](gammity_core::stats::TransportStats).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gammity_config::model::RistOutput;
use gammity_core::stats::{Counter, TransportStats};
use gammity_core::{Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputStatus};
use gammity_rist::{RistSender, RistStats};
use tokio::time::MissedTickBehavior;

use crate::{OutputBuildError, net};

/// How often the link figures are copied into the output's stats.
const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// Counters of a RIST output besides the link figures; they survive restarts.
#[derive(Debug, Default)]
pub struct RistOutputStats {
    /// Payloads librist refused (normally none).
    pub refused: Counter,
}

/// Creates RIST outputs.
#[derive(Debug, Clone)]
pub struct RistOutputFactory {
    cfg: RistOutput,
    label: Arc<str>,
    stats: Arc<RistOutputStats>,
}

impl RistOutputFactory {
    /// Validates the output and builds the factory. The passphrase is resolved at every
    /// start.
    pub fn new(stream_id: &str, cfg: &RistOutput) -> Result<Self, OutputBuildError> {
        cfg.link().check().map_err(OutputBuildError::Invalid)?;
        Ok(Self {
            cfg: cfg.clone(),
            label: format!("{stream_id}/{}", cfg.id).into(),
            stats: Arc::new(RistOutputStats::default()),
        })
    }

    /// Counters shared by every output this factory creates.
    pub fn stats(&self) -> Arc<RistOutputStats> {
        Arc::clone(&self.stats)
    }
}

impl OutputFactory for RistOutputFactory {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(RistOutputTask {
            factory: self.clone(),
        }))
    }
}

struct RistOutputTask {
    factory: RistOutputFactory,
}

/// Clears the listening addresses and the link gauges when the output stops (also when its
/// task is aborted).
struct Stopped(Arc<gammity_core::stats::OutputStats>, Arc<TransportStats>);

impl Drop for Stopped {
    fn drop(&mut self) {
        self.0.listening.clear();
        self.1.link_down();
    }
}

#[async_trait]
impl Output for RistOutputTask {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        let f = &self.factory;
        ctx.set_status(OutputStatus::Starting);
        let transport = Arc::clone(ctx.stats.transport.get_or_init());
        let _ = transport.protocol.set("rist");
        let opts = gammity_rist::options_from_link(&f.cfg.link(), &f.label, net::interface_ipv4)
            .map_err(|e| OutputError::Other(e.to_string()))?;
        let listen: Vec<SocketAddr> = opts
            .peers
            .iter()
            .filter(|p| p.listen)
            .filter_map(|p| {
                let ip = p.host.as_deref().unwrap_or("0.0.0.0").parse().ok()?;
                Some(SocketAddr::new(ip, p.port))
            })
            .collect();
        let addresses: Vec<String> = opts.peers.iter().map(gammity_rist::Peer::address).collect();
        let started = tokio::task::spawn_blocking(move || RistSender::start(&opts));
        let tx = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return Ok(()),
            r = started => r
                .map_err(|e| OutputError::Other(format!("RIST start failed: {e}")))?
                .map_err(|e| OutputError::Other(e.to_string()))?,
        };
        let _stopped = Stopped(Arc::clone(&ctx.stats), Arc::clone(&transport));
        ctx.stats.listening.set(&listen);
        tracing::info!(output = %f.label, "RIST output on {}", addresses.join(", "));
        ctx.set_status(OutputStatus::Running);

        let mut sync = LinkSync::default();
        let mut tick = tokio::time::interval(STATS_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                ev = ctx.next() => match ev {
                    OutputEvent::Chunk(chunk) => {
                        let refused = tx.send(chunk.data());
                        if refused > 0 {
                            f.stats.refused.add(refused as u64);
                        }
                    }
                    OutputEvent::Lagged(_) => {}
                    OutputEvent::Closed | OutputEvent::Cancelled => break,
                },
                _ = tick.tick() => sync.sync(&tx.stats(), &transport),
            }
        }
        sync.sync(&tx.stats(), &transport);
        tx.close().await;
        Ok(())
    }
}

/// Copies the cumulative figures of one sender into [`TransportStats`] as deltas.
#[derive(Debug, Default)]
struct LinkSync {
    last: RistStats,
}

impl LinkSync {
    fn sync(&mut self, now: &RistStats, t: &TransportStats) {
        t.packets.add(now.packets.saturating_sub(self.last.packets));
        t.retransmitted
            .add(now.retransmitted.saturating_sub(self.last.retransmitted));
        t.peers.set(u64::from(now.peers));
        t.rtt_us.set(now.rtt_us);
        t.bitrate_bps.set(now.bitrate_bps);
        t.quality_centi
            .set((now.quality * 100.0).clamp(0.0, 10_000.0) as u64);
        self.last = *now;
    }
}
