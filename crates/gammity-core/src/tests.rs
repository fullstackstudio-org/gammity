//! End-to-end tests of the datapath and lifecycle with mock sources and outputs.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::task::TaskTracker;

use crate::mock::{self, MockOutputFactory, MockOutputMode, MockPipeline, MockSourceFactory};
use crate::{
    ApplyPlan, Demand, InputSlotSpec, OutputId, OutputSpec, PassthroughPipeline, PipelineFactory,
    RegistryConfig, SourceRegistry, StreamId, StreamMeta, StreamSettings, StreamSpec, Supervisor,
    SupervisorConfig,
};

const PID: u16 = 0x100;
const WAIT: Duration = Duration::from_secs(10);

fn output(id: &str, f: &MockOutputFactory) -> OutputSpec {
    OutputSpec {
        id: OutputId::new(id),
        fingerprint: 1,
        factory: f.as_factory(),
        gate: crate::gate::SendGate::open(),
    }
}

fn spec(
    id: &str,
    source: &MockSourceFactory,
    pipeline: Arc<dyn PipelineFactory>,
    outputs: Vec<OutputSpec>,
    settings: StreamSettings,
) -> StreamSpec {
    StreamSpec {
        id: StreamId::new(id),
        meta: StreamMeta {
            name: id.to_owned(),
        },
        inputs: vec![InputSlotSpec::new("in", source.as_factory(), Demand::all())],
        backup: Default::default(),
        pipeline,
        outputs,
        settings,
        align: None,
    }
}

fn setup() -> (TaskTracker, SourceRegistry, Supervisor) {
    let tracker = TaskTracker::new();
    let registry = SourceRegistry::new(tracker.clone());
    let sup = Supervisor::new(registry.clone(), SupervisorConfig::default());
    (tracker, registry, sup)
}

/// Feeds `chunks` chunks of 7 packets, letting every task run between chunks.
async fn feed(source: &MockSourceFactory, first_chunk: u64, chunks: u64) {
    for i in first_chunk..first_chunk + chunks {
        assert!(
            source.feed(mock::chunk(PID, i * 7, 7)),
            "source not running"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn all_packets_in_order_and_a_stalled_output_lags_alone() {
    let (tracker, registry, mut sup) = setup();
    let source = MockSourceFactory::new("mock://a");
    let reading = MockOutputFactory::new(MockOutputMode::Reading);
    let stalled = MockOutputFactory::new(MockOutputMode::Stalled);
    let settings = StreamSettings {
        bus_capacity: 16,
        ..StreamSettings::default()
    };
    sup.apply(ApplyPlan::Add(spec(
        "s1",
        &source,
        Arc::new(PassthroughPipeline),
        vec![output("reading", &reading), output("stalled", &stalled)],
        settings,
    )))
    .await;
    assert!(mock::wait_until(WAIT, || source.is_running() && stalled.running() == 1).await);

    feed(&source, 0, 100).await;
    let expected: Vec<u64> = (0..700).collect();
    assert!(mock::wait_until(WAIT, || reading.seqs().len() == 700).await);
    assert_eq!(
        reading.seqs(),
        expected,
        "reading output got everything in order"
    );
    assert_eq!(reading.lagged_chunks(), 0);

    stalled.release();
    assert!(mock::wait_until(WAIT, || stalled.seqs().len() == 16 * 7).await);
    assert_eq!(stalled.lagged_chunks(), 100 - 16, "stalled output lagged");
    assert_eq!(stalled.seqs(), (84 * 7..700).collect::<Vec<u64>>());

    let view = sup.view();
    let info = view.stream(&StreamId::new("s1")).expect("stream in view");
    let by_id = |id: &str| {
        info.outputs
            .iter()
            .find(|o| o.id.as_str() == id)
            .map(|o| o.stats.snapshot())
            .expect("output in view")
    };
    assert_eq!(by_id("reading").dropped_chunks, 0);
    assert_eq!(by_id("stalled").dropped_chunks, 84);
    assert_eq!(info.stats.snapshot().output_packets, 700);

    sup.shutdown().await;
    registry.shutdown().await;
    assert_eq!(tracker.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn streams_with_the_same_source_key_share_one_source_task() {
    let (tracker, registry, mut sup) = setup();
    // Two factory instances with the same key, as two config entries would produce.
    let source_a = MockSourceFactory::new("udp://239.255.0.1:1234");
    let source_b = MockSourceFactory::new("udp://239.255.0.1:1234");
    let out_a = MockOutputFactory::new(MockOutputMode::Reading);
    let out_b = MockOutputFactory::new(MockOutputMode::Reading);
    sup.apply_all([
        ApplyPlan::Add(spec(
            "a",
            &source_a,
            Arc::new(PassthroughPipeline),
            vec![output("o", &out_a)],
            StreamSettings::default(),
        )),
        ApplyPlan::Add(spec(
            "b",
            &source_b,
            Arc::new(PassthroughPipeline),
            vec![output("o", &out_b)],
            StreamSettings::default(),
        )),
    ])
    .await;
    assert!(mock::wait_until(WAIT, || source_a.is_running() && out_b.running() == 1).await);
    tokio::time::sleep(Duration::from_millis(10)).await;

    assert_eq!(source_a.starts(), 1);
    assert_eq!(source_b.starts(), 0, "second factory never used");
    assert_eq!(registry.len(), 1);
    let stats = registry
        .source_stats(&crate::SourceKey::new("udp://239.255.0.1:1234"))
        .expect("registered");
    // Per stream: the input monitor and the pipeline.
    assert_eq!(stats.subscribers.get(), 4);

    feed(&source_a, 0, 3).await;
    assert!(
        mock::wait_until(WAIT, || out_a.seqs().len() == 21
            && out_b.seqs().len() == 21)
        .await
    );

    sup.shutdown().await;
    registry.shutdown().await;
    assert_eq!(tracker.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_panicking_stage_restarts_only_its_stream() {
    let (tracker, registry, mut sup) = setup();
    let source = MockSourceFactory::new("mock://shared");
    let pipeline = MockPipeline::new();
    let out_a = MockOutputFactory::new(MockOutputMode::Reading);
    let out_b = MockOutputFactory::new(MockOutputMode::Reading);
    sup.apply_all([
        ApplyPlan::Add(spec(
            "a",
            &source,
            pipeline.as_factory(),
            vec![output("o", &out_a)],
            StreamSettings::default(),
        )),
        ApplyPlan::Add(spec(
            "b",
            &source,
            Arc::new(PassthroughPipeline),
            vec![output("o", &out_b)],
            StreamSettings::default(),
        )),
    ])
    .await;
    assert!(mock::wait_until(WAIT, || source.is_running() && out_b.running() == 1).await);
    tokio::time::sleep(Duration::from_millis(10)).await;
    feed(&source, 0, 2).await;

    pipeline.trigger_panic();
    feed(&source, 2, 1).await; // lost in stream a: its stage panics on it
    let view = sup.view();
    let a = view.stream(&StreamId::new("a")).expect("a");
    let b = view.stream(&StreamId::new("b")).expect("b");
    assert!(mock::wait_until(WAIT, || a.stats.restarts.get() == 1).await);
    assert_eq!(a.stats.panics.get(), 1);
    assert_eq!(pipeline.builds(), 2, "pipeline rebuilt on restart");
    assert_eq!(b.stats.restarts.get(), 0);
    assert_eq!(b.stats.starts.get(), 1);
    // The source was shared and kept alive by linger and stream b.
    assert_eq!(source.starts(), 1);
    // Outputs of stream a were not restarted: the stream bus outlives the stream task.
    assert_eq!(out_a.starts(), 1);

    // Wait until stream a resubscribed, then check both streams deliver again.
    assert!(
        mock::wait_until(WAIT, || {
            registry
                .source_stats(&crate::SourceKey::new("mock://shared"))
                .is_some_and(|s| s.subscribers.get() == 4)
        })
        .await
    );
    feed(&source, 3, 2).await;
    assert!(mock::wait_until(WAIT, || out_b.seqs().len() == 35).await);
    assert_eq!(out_b.seqs(), (0..35).collect::<Vec<u64>>());
    assert!(mock::wait_until(WAIT, || out_a.seqs().len() == 28).await);
    let a_seqs = out_a.seqs();
    assert_eq!(&a_seqs[..14], &(0..14).collect::<Vec<u64>>()[..]);
    assert_eq!(&a_seqs[14..], &(21..35).collect::<Vec<u64>>()[..]);

    sup.shutdown().await;
    registry.shutdown().await;
    assert_eq!(tracker.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn stopping_leaves_no_tasks_behind() {
    let (tracker, registry, mut sup) = setup();
    let source = MockSourceFactory::new("mock://stop");
    let out = MockOutputFactory::new(MockOutputMode::Reading);
    let s = spec(
        "s",
        &source,
        Arc::new(PassthroughPipeline),
        vec![output("o1", &out), output("o2", &out)],
        StreamSettings::default(),
    );
    sup.apply(ApplyPlan::Add(s)).await;
    assert!(mock::wait_until(WAIT, || source.is_running() && out.running() == 2).await);
    // registry runner + source + stream runner + stream task + input monitor
    // + 2 x (output runner + output).
    assert_eq!(tracker.len(), 9);

    sup.apply(ApplyPlan::Remove(StreamId::new("s"))).await;
    assert_eq!(out.running(), 0);
    assert!(sup.view().streams().is_empty());
    // Only the lingering source remains, until the linger time passes.
    assert!(mock::wait_until(WAIT, || tracker.len() == 2).await);
    assert!(source.is_running());
    tokio::time::sleep(crate::registry::LINGER + Duration::from_millis(10)).await;
    assert!(!source.is_running());
    assert!(registry.is_empty());
    assert!(mock::wait_until(WAIT, || tracker.is_empty()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_stops_within_one_second() {
    let tracker = TaskTracker::new();
    let registry = SourceRegistry::with_config(
        tracker.clone(),
        RegistryConfig {
            linger: Duration::from_millis(10),
            ..RegistryConfig::default()
        },
    );
    let mut sup = Supervisor::new(registry.clone(), SupervisorConfig::default());
    let source = MockSourceFactory::new("mock://timing");
    let out = MockOutputFactory::new(MockOutputMode::Reading);
    sup.apply(ApplyPlan::Add(spec(
        "s",
        &source,
        Arc::new(PassthroughPipeline),
        vec![output("o", &out)],
        StreamSettings::default(),
    )))
    .await;
    assert!(mock::wait_until(WAIT, || source.is_running() && out.running() == 1).await);
    for i in 0..50 {
        source.feed(mock::chunk(PID, i * 7, 7));
    }
    let t = std::time::Instant::now();
    sup.apply(ApplyPlan::Remove(StreamId::new("s"))).await;
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "took {:?}",
        t.elapsed()
    );
    assert_eq!(out.running(), 0);
    assert!(mock::wait_until(WAIT, || tracker.is_empty()).await);
    registry.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn reconcile_outputs_and_update_meta_keep_the_stream_running() {
    let (tracker, registry, mut sup) = setup();
    let source = MockSourceFactory::new("mock://reconcile");
    let o1 = MockOutputFactory::new(MockOutputMode::Reading);
    let o2 = MockOutputFactory::new(MockOutputMode::Reading);
    let o3 = MockOutputFactory::new(MockOutputMode::Reading);
    let base = spec(
        "s",
        &source,
        Arc::new(PassthroughPipeline),
        vec![output("o1", &o1), output("o2", &o2)],
        StreamSettings::default(),
    );
    sup.apply(ApplyPlan::Add(base.clone())).await;
    assert!(mock::wait_until(WAIT, || o1.running() == 1 && o2.running() == 1).await);

    // o1 unchanged, o2 changed (fingerprint), o3 new.
    let mut next = base.clone();
    let mut o2_changed = output("o2", &o2);
    o2_changed.fingerprint = 2;
    next.outputs = vec![output("o1", &o1), o2_changed, output("o3", &o3)];
    next.meta.name = "renamed".to_owned();
    sup.apply(ApplyPlan::ReconcileOutputs(next.clone())).await;
    assert!(mock::wait_until(WAIT, || o2.running() == 1 && o3.running() == 1).await);
    assert_eq!((o1.starts(), o2.starts(), o3.starts()), (1, 2, 1));

    // Drop o3 again.
    let mut last = next.clone();
    last.outputs.truncate(2);
    sup.apply(ApplyPlan::ReconcileOutputs(last.clone())).await;
    assert_eq!(o3.running(), 0);

    let mut meta = last.clone();
    meta.meta.name = "again".to_owned();
    sup.apply(ApplyPlan::UpdateMeta(meta)).await;
    sup.apply(ApplyPlan::Unchanged(StreamId::new("s"))).await;
    let info = sup.view().stream(&StreamId::new("s")).expect("s");
    assert_eq!(info.meta.name, "again");
    assert_eq!(info.outputs.len(), 2);
    assert_eq!(info.stats.starts.get(), 1, "stream task never restarted");

    // A restart keeps outputs with unchanged fingerprints running.
    sup.apply(ApplyPlan::Restart(last)).await;
    assert!(mock::wait_until(WAIT, || info.stats.starts.get() == 2).await);
    assert_eq!((o1.starts(), o2.starts()), (1, 2));
    assert!(mock::wait_until(WAIT, || source.is_running()).await);
    feed(&source, 0, 1).await;
    assert!(mock::wait_until(WAIT, || o1.seqs().len() == 7).await);

    sup.shutdown().await;
    registry.shutdown().await;
    assert_eq!(tracker.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_restart_with_a_new_bus_capacity_replaces_the_slot() {
    let (tracker, registry, mut sup) = setup();
    let source = MockSourceFactory::new("mock://capacity");
    let o1 = MockOutputFactory::new(MockOutputMode::Reading);
    let base = spec(
        "s",
        &source,
        Arc::new(PassthroughPipeline),
        vec![output("o1", &o1)],
        StreamSettings::default(),
    );
    sup.apply(ApplyPlan::Add(base.clone())).await;
    let before = sup.view().stream(&StreamId::new("s")).expect("s");

    // Same capacity: the slot (and its stats) stay.
    sup.apply(ApplyPlan::Restart(base.clone())).await;
    let same = sup.view().stream(&StreamId::new("s")).expect("s");
    assert!(Arc::ptr_eq(&before.stats, &same.stats));

    // New capacity: a fresh slot with a new bus; the output restarts on it.
    let mut bigger = base.clone();
    bigger.settings.bus_capacity = StreamSettings::default().bus_capacity * 2;
    sup.apply(ApplyPlan::Restart(bigger)).await;
    let after = sup.view().stream(&StreamId::new("s")).expect("s");
    assert!(!Arc::ptr_eq(&before.stats, &after.stats));
    assert!(mock::wait_until(WAIT, || o1.starts() == 2 && o1.running() == 1).await);

    sup.shutdown().await;
    registry.shutdown().await;
    assert_eq!(tracker.len(), 0);
}

/// PAT (program 1 -> PMT 0x1000) and PMT (H.264 on 0x100, which is also the PCR PID) with
/// continuity counter `cc`, followed by five video packets with sequence numbers from `seq`.
fn program_chunk(cc: u8, seq: u64) -> crate::TsChunk {
    use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer};
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 1,
            pid: 0x1000,
        }],
    )
    .to_section()
    .expect("pat");
    let pmt = Pmt {
        program_number: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: PID,
        program_descriptors: Vec::new(),
        streams: vec![PmtStream {
            stream_type: 0x1B,
            pid: PID,
            descriptors: Vec::new(),
        }],
    }
    .to_section()
    .expect("pmt");
    let mut data = Vec::new();
    SectionPacketizer::new(0)
        .expect("pid")
        .packetize(&pat, cc, &mut data);
    SectionPacketizer::new(0x1000)
        .expect("pid")
        .packetize(&pmt, cc, &mut data);
    for i in 0..5 {
        data.extend_from_slice(&mock::packet(PID, seq + i));
    }
    crate::TsChunk::new_unchecked(bytes::Bytes::from(data), std::time::Instant::now())
}

#[tokio::test(start_paused = true)]
async fn a_stream_restart_keeps_continuity_counters_and_flags_the_discontinuity() {
    let (tracker, registry, mut sup) = setup();
    let source = MockSourceFactory::new("mock://cc-restart");
    let pipeline: Arc<dyn PipelineFactory> = Arc::new(crate::ProcessorFactory::new(
        crate::ProcessingSpec::default(),
    ));
    let base = spec(
        "s",
        &source,
        pipeline,
        Vec::new(),
        StreamSettings::default(),
    );
    sup.apply(ApplyPlan::Add(base.clone())).await;
    let info = sup.view().stream(&StreamId::new("s")).expect("s");
    // Stands in for an output: subscribed to the stream bus across the restart.
    let mut rx = info.bus.subscribe();

    assert!(mock::wait_until(WAIT, || source.is_running()).await);
    for round in 0..20u64 {
        assert!(source.feed(program_chunk((round & 0x0F) as u8, round * 5)));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    sup.apply(ApplyPlan::Restart(base)).await;
    assert!(mock::wait_until(WAIT, || info.stats.starts.get() == 2).await);
    assert!(mock::wait_until(WAIT, || source.is_running()).await);
    // The input continues with unrelated counters (as after a source reconnect).
    for round in 0..20u64 {
        assert!(source.feed(program_chunk(((round + 9) & 0x0F) as u8, 7777 + round * 5)));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let mut packets: Vec<[u8; 188]> = Vec::new();
    while let Ok(c) = rx.try_recv() {
        packets.extend(c.packets().copied());
    }
    let pid_of = |p: &[u8; 188]| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
    for pid in [0u16, 0x1000, PID] {
        let mut last: Option<u8> = None;
        let mut payload_packets = 0;
        for p in packets.iter().filter(|p| pid_of(p) == pid) {
            let cc = p[3] & 0x0F;
            let has_payload = p[3] & 0x10 != 0;
            if let Some(prev) = last {
                let want = if has_payload { (prev + 1) & 0x0F } else { prev };
                assert_eq!(cc, want, "CC break on PID {pid:#x}");
            }
            if has_payload {
                payload_packets += 1;
            }
            last = Some(cc);
        }
        assert!(
            payload_packets > 8,
            "PID {pid:#x}: {payload_packets} packets"
        );
    }
    let flagged = packets
        .iter()
        .filter(|p| pid_of(p) == PID && p[3] & 0x20 != 0 && p[4] > 0 && p[5] & 0x80 != 0)
        .count();
    assert_eq!(
        flagged, 1,
        "one discontinuity on the PCR PID after the restart"
    );

    sup.shutdown().await;
    registry.shutdown().await;
    assert_eq!(tracker.len(), 0);
}

/// A lock loss on a stream without a backup: when the input comes back with counters of its
/// own, the output continues its counters and flags the discontinuity on the PCR PID.
#[tokio::test(start_paused = true)]
async fn an_input_that_resumes_after_an_outage_keeps_the_counters_and_flags_the_discontinuity() {
    let (tracker, registry, mut sup) = setup();
    let source = MockSourceFactory::new("mock://cc-outage");
    let pipeline: Arc<dyn PipelineFactory> =
        Arc::new(crate::ProcessorFactory::new(crate::ProcessingSpec {
            // The time base is not rewritten, so the flag is what tells receivers.
            timestamps: crate::Timestamps::Passthrough,
            ..crate::ProcessingSpec::default()
        }));
    let base = spec(
        "s",
        &source,
        pipeline,
        Vec::new(),
        StreamSettings::default(),
    );
    sup.apply(ApplyPlan::Add(base)).await;
    let info = sup.view().stream(&StreamId::new("s")).expect("s");
    let mut rx = info.bus.subscribe();

    assert!(mock::wait_until(WAIT, || source.is_running()).await);
    for round in 0..20u64 {
        assert!(source.feed(program_chunk((round & 0x0F) as u8, round * 5)));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    // The outage: nothing arrives for longer than the no-data window.
    tokio::time::sleep(Duration::from_secs(4)).await;
    // The input returns with unrelated counters.
    for round in 0..20u64 {
        assert!(source.feed(program_chunk(((round + 9) & 0x0F) as u8, 7777 + round * 5)));
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let mut packets: Vec<[u8; 188]> = Vec::new();
    while let Ok(c) = rx.try_recv() {
        packets.extend(c.packets().copied());
    }
    let pid_of = |p: &[u8; 188]| (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
    for pid in [0u16, 0x1000, PID] {
        let mut last: Option<u8> = None;
        for p in packets.iter().filter(|p| pid_of(p) == pid) {
            let cc = p[3] & 0x0F;
            let has_payload = p[3] & 0x10 != 0;
            if let Some(prev) = last {
                let want = if has_payload { (prev + 1) & 0x0F } else { prev };
                assert_eq!(cc, want, "CC break on PID {pid:#x}");
            }
            last = Some(cc);
        }
    }
    let flagged = packets
        .iter()
        .filter(|p| pid_of(p) == PID && p[3] & 0x20 != 0 && p[4] > 0 && p[5] & 0x80 != 0)
        .count();
    assert_eq!(
        flagged, 1,
        "one discontinuity on the PCR PID after the outage"
    );

    sup.shutdown().await;
    registry.shutdown().await;
    assert_eq!(tracker.len(), 0);
}

/// Task 15.7: removing many streams at once (the tuner jobs of a node whose fence ended)
/// takes about one stop timeout in all, even when every output ignores its cancellation and
/// has to be aborted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn many_streams_are_removed_within_one_stop_timeout() {
    let registry = SourceRegistry::new(TaskTracker::new());
    let stop_timeout = Duration::from_millis(300);
    let mut sup = Supervisor::new(
        registry,
        SupervisorConfig {
            stop_timeout,
            ..SupervisorConfig::default()
        },
    );
    let mut sources = Vec::new();
    let mut outs = Vec::new();
    for i in 0..20 {
        let source = MockSourceFactory::new(&format!("mock://tuner{i}"));
        let out = MockOutputFactory::new(MockOutputMode::IgnoresCancel);
        sup.apply(ApplyPlan::Add(spec(
            &format!("tuner{i}"),
            &source,
            MockPipeline::new().as_factory(),
            vec![output("mc", &out)],
            StreamSettings::default(),
        )))
        .await;
        sources.push(source);
        outs.push(out);
    }
    assert!(mock::wait_until(WAIT, || outs.iter().all(|o| o.running() == 1)).await);
    let started = std::time::Instant::now();
    sup.apply_all((0..20).map(|i| ApplyPlan::Remove(StreamId::new(format!("tuner{i}")))))
        .await;
    let took = started.elapsed();
    assert!(
        took < stop_timeout * 3,
        "20 streams took {took:?} (one stop timeout is {stop_timeout:?})"
    );
    assert!(mock::wait_until(WAIT, || outs.iter().all(|o| o.running() == 0)).await);
}
