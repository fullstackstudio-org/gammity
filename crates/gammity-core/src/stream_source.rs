//! The `stream` input: the output of another stream of this server as a source, in process.
//!
//! [`StreamSourceFactory`] subscribes to the stream bus of the target stream (what its outputs
//! get, after processing) and publishes it on the source bus, like any other source. It is
//! keyed by the target id, so every stream that reads the same stream shares one subscriber.
//!
//! - **On demand**: an on-demand target is started by the first reader and kept running while
//!   the source runs ([`OnDemand::hold`]); a backup `stream` input that is not running holds
//!   nothing.
//! - **Restarts of the target**: a restart keeps the stream bus, so the subscription simply
//!   continues; a target that is removed and added again (a new bus) or that does not exist
//!   yet is looked up again every [`LOOKUP_INTERVAL`]. Meanwhile no data flows and the input
//!   counts as failed by the normal `fail_on` rules (no data, no PSI), like a source that
//!   reconnects.
//! - **Late join**: the target's latest PAT and PMT go out first, so the reading stream does not
//!   wait for the next PSI repetition.

use std::time::Duration;

use async_trait::async_trait;

use crate::bus::RecvError;
use crate::runtime::RuntimeRegistry;
use crate::source::{Source, SourceCtx, SourceError, SourceFactory, SourceKey, SourceStatus};
use crate::stream::StreamId;
use crate::stream::on_demand::DemandHold;

/// How often a source looks for a target that is missing, and checks that the bus it reads is
/// still the target's.
pub const LOOKUP_INTERVAL: Duration = Duration::from_millis(250);

/// The factory of a `stream` input: the output of stream `target` of this server.
#[derive(Debug, Clone)]
pub struct StreamSourceFactory {
    target: StreamId,
    runtime: RuntimeRegistry,
}

impl StreamSourceFactory {
    /// The factory of a source that reads stream `target` through `runtime` (its supervisor
    /// view and on-demand state).
    #[must_use]
    pub fn new(target: &str, runtime: &RuntimeRegistry) -> Self {
        Self {
            target: StreamId::new(target),
            runtime: runtime.clone(),
        }
    }

    /// The source key of a `stream` input reading `target`.
    #[must_use]
    pub fn key_of(target: &str) -> SourceKey {
        // Stream ids are `[a-z0-9_-]` (and `~` for internal parts): nothing secret.
        SourceKey::public(format!("stream://{target}"))
    }
}

impl SourceFactory for StreamSourceFactory {
    fn key(&self) -> SourceKey {
        Self::key_of(self.target.as_str())
    }

    fn create(&self) -> Result<Box<dyn Source>, SourceError> {
        Ok(Box::new(StreamSource {
            factory: self.clone(),
            hold: None,
        }))
    }
}

/// One running `stream` source.
#[derive(Debug)]
struct StreamSource {
    factory: StreamSourceFactory,
    /// Keeps an on-demand target running while this source runs.
    hold: Option<DemandHold>,
}

impl StreamSource {
    /// Holds an on-demand target and starts it when it is idle. Returns false when cancelled.
    async fn wake(&mut self, ctx: &SourceCtx) -> bool {
        let od = self.factory.runtime.on_demand();
        let target = &self.factory.target;
        if !od.is_on_demand(target) {
            return true;
        }
        if self.hold.is_none() {
            self.hold = Some(od.hold(target));
        }
        if od.is_idle(target) {
            tracing::debug!(stream = %target, "stream input starts its on-demand source stream");
            tokio::select! {
                () = ctx.cancel.cancelled() => return false,
                _ = od.ensure(target) => {}
            }
        }
        true
    }
}

#[async_trait]
impl Source for StreamSource {
    async fn run(mut self: Box<Self>, ctx: SourceCtx) -> Result<(), SourceError> {
        ctx.set_status(SourceStatus::Connecting);
        let target = self.factory.target.clone();
        loop {
            if !self.wake(&ctx).await {
                return Ok(());
            }
            let Some(info) = self.factory.runtime.view().stream(&target) else {
                ctx.set_status(SourceStatus::Connecting);
                tokio::select! {
                    () = ctx.cancel.cancelled() => return Ok(()),
                    () = tokio::time::sleep(LOOKUP_INTERVAL) => continue,
                }
            };
            let bus = info.bus.clone();
            let mut rx = bus.subscribe();
            tracing::debug!(stream = %target, "stream input subscribed");
            let mut joined = false;
            let mut check = tokio::time::interval(LOOKUP_INTERVAL);
            check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Created once: a new cancellation future per chunk registers and removes a
            // waiter under a lock every time.
            let cancelled = ctx.cancel.clone().cancelled_owned();
            tokio::pin!(cancelled);
            loop {
                tokio::select! {
                    biased;
                    () = &mut cancelled => return Ok(()),
                    _ = check.tick() => {
                        let same = self
                            .factory
                            .runtime
                            .view()
                            .stream(&target)
                            .is_some_and(|i| i.bus.same_bus(&bus));
                        if !same {
                            break;
                        }
                        // A target that became on demand (or was stopped) is held and woken.
                        if !self.wake(&ctx).await {
                            return Ok(());
                        }
                    }
                    r = rx.recv() => match r {
                        Ok(chunk) => {
                            if !joined {
                                // PAT and PMT first, with counters that lead into the live
                                // packets.
                                for c in info.psi.chunks() {
                                    ctx.publish(c);
                                }
                                joined = true;
                                ctx.set_status(SourceStatus::Running);
                            }
                            ctx.publish(chunk);
                        }
                        // The reading stream sees the gap as a continuity problem.
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => break,
                    },
                }
            }
            ctx.set_status(SourceStatus::Connecting);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::mock::{self, MockOutputFactory, MockOutputMode, MockSourceFactory};
    use crate::{
        ApplyPlan, Demand, InputSlotSpec, OutputId, OutputSpec, PassthroughPipeline,
        SessionRegistry, SourceRegistry, StreamMeta, StreamSettings, StreamSpec, Supervisor,
        SupervisorConfig, TaskTracker,
    };

    const PID: u16 = 0x100;
    const WAIT: Duration = Duration::from_secs(20);

    fn spec(id: &str, inputs: Vec<InputSlotSpec>, outputs: Vec<OutputSpec>) -> StreamSpec {
        StreamSpec {
            id: StreamId::new(id),
            meta: StreamMeta {
                name: id.to_owned(),
            },
            inputs,
            backup: Default::default(),
            pipeline: Arc::new(PassthroughPipeline),
            outputs,
            settings: StreamSettings::default(),
            align: None,
        }
    }

    fn output(f: &MockOutputFactory) -> OutputSpec {
        OutputSpec {
            id: OutputId::new("out"),
            fingerprint: 1,
            factory: f.as_factory(),
            gate: crate::gate::SendGate::open(),
        }
    }

    /// Feeds chunk `n` (7 packets on `pid`, sequence numbers from `n * 7`).
    fn feed(source: &MockSourceFactory, pid: u16, n: u64) -> bool {
        source.feed(mock::chunk(pid, n * 7, 7))
    }

    #[tokio::test]
    async fn a_stream_reads_another_stream_and_survives_its_restart() {
        let tracker = TaskTracker::new();
        let registry = SourceRegistry::new(tracker.clone());
        let mut sup = Supervisor::new(registry.clone(), SupervisorConfig::default());
        let runtime = RuntimeRegistry::new(sup.view(), SessionRegistry::new());

        let source_a = MockSourceFactory::new("mock://a");
        sup.apply(ApplyPlan::Add(spec(
            "a",
            vec![InputSlotSpec::new(
                "in",
                source_a.as_factory(),
                Demand::all(),
            )],
            Vec::new(),
        )))
        .await;
        let reader = MockOutputFactory::new(MockOutputMode::Reading);
        let factory: Arc<dyn SourceFactory> = Arc::new(StreamSourceFactory::new("a", &runtime));
        assert_eq!(factory.key().as_str(), "stream://a");
        sup.apply(ApplyPlan::Add(spec(
            "b",
            vec![InputSlotSpec::new("from-a", factory, Demand::all())],
            vec![output(&reader)],
        )))
        .await;
        assert!(mock::wait_until(WAIT, || source_a.is_running()).await);
        assert!(mock::wait_until(WAIT, || reader.running() == 1).await);
        let mut n = 0;
        assert!(
            mock::wait_until(WAIT, || {
                feed(&source_a, PID, n);
                n += 1;
                !reader.seqs().is_empty()
            })
            .await,
            "what A sends reaches B's output"
        );

        // A restarts (same bus): B keeps reading without a new subscription.
        let restarted = spec(
            "a",
            vec![InputSlotSpec::new(
                "in",
                source_a.as_factory(),
                Demand::all(),
            )],
            Vec::new(),
        );
        sup.apply(ApplyPlan::Restart(restarted)).await;
        let before = reader.seqs().len();
        assert!(
            mock::wait_until(WAIT, || {
                feed(&source_a, PID, n);
                n += 1;
                reader.seqs().len() > before + 70
            })
            .await,
            "B reads A again after A restarted"
        );

        // A is removed and added again (a new bus): B finds it.
        sup.apply(ApplyPlan::Remove(StreamId::new("a"))).await;
        sup.apply(ApplyPlan::Add(spec(
            "a",
            vec![InputSlotSpec::new(
                "in",
                source_a.as_factory(),
                Demand::all(),
            )],
            Vec::new(),
        )))
        .await;
        let before = reader.seqs().len();
        assert!(
            mock::wait_until(WAIT, || {
                feed(&source_a, PID, n);
                n += 1;
                reader.seqs().len() > before + 70
            })
            .await,
            "B reads the new A"
        );

        sup.shutdown().await;
        registry.shutdown().await;
    }
}
