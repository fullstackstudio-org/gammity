//! BISS descrambling through a real processor pipeline (task 8.4).
//!
//! A clear fixture is scrambled with `gammity_csa` (every packet with payload on its
//! elementary-stream PIDs, even parity), run through `select -> descramble -> filter_remap ->
//! psi_carousel -> cc_fix` and compared with the same pipeline fed the clear fixture. The
//! clock is the packet clock: 5 ms per packet.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use gammity_cas::descramble::biss;
use gammity_cas::{
    DescrambleFactory, DescrambleMode, DescrambleState, DescrambleStats, FixedKey, InputDescramble,
};
use gammity_config::model::{BissChecksum, OnMissingKey};
use gammity_core::analyzer::psi::{ProgramFilter, PsiTracker};
use gammity_core::stream::stages::{CaSelect, ProcessingSpec, ProcessorFactory, StageSlot};
use gammity_core::{
    Analyzer, AnalyzerHandle, HealthSignal, Pipeline, PipelineFactory, StageCtx, TsBatch, TsChunk,
};
use gammity_csa::{Key, KeyPair, Packet, Parity, scramble_packets_where};
use gammity_ts::{Pmt, TsPacket};
use tokio::time::Instant;

const FX: &str = "mpeg2_mp2_spts.ts";
/// Packet clock step.
const STEP: Duration = Duration::from_millis(5);
const KEY: &str = "A1B2C3D4E5F6";
const WRONG: &str = "0102030405AA";

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn packets(data: &[u8]) -> Vec<Packet> {
    data.as_chunks::<188>().0.to_vec()
}

fn input_pmt(data: &[u8]) -> (u16, Pmt) {
    let mut t = PsiTracker::new(ProgramFilter::First);
    for raw in data.as_chunks::<188>().0 {
        t.push(&TsPacket::new(raw));
        if let Some((pid, pmt)) = t.first_pmt() {
            return (pid, pmt.clone());
        }
    }
    panic!("no PMT in fixture");
}

/// The fixture with its elementary streams scrambled under `key`.
fn scrambled(data: &[u8], key: &Key) -> Vec<Packet> {
    let (_, pmt) = input_pmt(data);
    let es: Vec<u16> = pmt.streams.iter().map(|s| s.pid).collect();
    let mut pkts = packets(data);
    let stats = scramble_packets_where(&mut pkts, key, Parity::Even, |p| {
        es.contains(&TsPacket::new(p).pid())
    });
    assert!(stats.scrambled > 300, "fixture scrambled: {stats:?}");
    pkts
}

fn biss_input(provider: FixedKey, missing: OnMissingKey) -> InputDescramble {
    InputDescramble {
        mode: DescrambleMode::Biss,
        provider: Arc::new(provider),
        on_missing_key: missing,
        shift: Duration::ZERO,
        supported: true,
        stats: Arc::new(DescrambleStats::new()),
        signal: HealthSignal::new(),
    }
}

fn key_provider(hex: &str) -> FixedKey {
    FixedKey::new(KeyPair::same(
        biss::mode1_key(hex, BissChecksum::Auto).expect("key"),
    ))
}

/// Output of a run: packets and the time (since start) each was emitted at.
#[derive(Default)]
struct Run {
    out: Vec<Packet>,
    at: Vec<Duration>,
}

struct Driver {
    pipeline: Pipeline,
    batch: TsBatch,
    ctx: StageCtx,
    base: Instant,
    clock: Duration,
}

impl Driver {
    fn new(factory: &ProcessorFactory) -> Self {
        let base = Instant::now();
        Self {
            pipeline: factory.build(),
            batch: TsBatch::new(),
            ctx: StageCtx::new(base, 0),
            base,
            clock: Duration::ZERO,
        }
    }

    /// Feeds one packet per [`STEP`].
    fn feed(&mut self, pkts: &[Packet], run: &mut Run) {
        for p in pkts {
            self.clock += STEP;
            self.ctx.now = self.base + self.clock;
            let c = TsChunk::new(Bytes::copy_from_slice(p), std::time::Instant::now())
                .expect("aligned chunk");
            self.pipeline
                .selector
                .select(&c, &mut self.batch, &mut self.ctx);
            for stage in &mut self.pipeline.stages {
                stage.process(&mut self.batch, &mut self.ctx);
            }
            self.batch.commit();
            while let Some(b) = self.batch.take_chunk(7) {
                for q in b.as_chunks::<188>().0 {
                    run.out.push(*q);
                    run.at.push(self.clock);
                }
            }
        }
    }

    fn switch(&mut self, input: usize) {
        self.ctx.input = input;
        self.pipeline.input_switch(&mut self.ctx);
    }
}

fn spec(inputs: usize) -> ProcessingSpec {
    ProcessingSpec {
        ca_select: (0..inputs).map(|_| Some(CaSelect::default())).collect(),
        ..ProcessingSpec::default()
    }
}

fn run(pkts: &[Packet], factory: &ProcessorFactory) -> Run {
    let mut run = Run::default();
    Driver::new(factory).feed(pkts, &mut run);
    run
}

fn with_descrambler(inputs: Vec<Option<InputDescramble>>) -> ProcessorFactory {
    ProcessorFactory::new(spec(inputs.len())).with_stage(
        StageSlot::AfterSelect,
        Arc::new(DescrambleFactory::new(inputs)),
    )
}

/// The packets of `pid` in `run`, with the continuity counter masked.
fn on_pid(run: &Run, pid: u16) -> Vec<Packet> {
    run.out
        .iter()
        .filter(|p| TsPacket::new(p).pid() == pid)
        .map(|p| {
            let mut q = *p;
            q[3] &= 0xF0;
            q
        })
        .collect()
}

fn cc_errors(run: &Run) -> u64 {
    let h = AnalyzerHandle::new();
    let mut a = Analyzer::new(h.clone());
    let base = Instant::now();
    for (p, t) in run.out.iter().zip(&run.at) {
        a.feed(p, base + *t);
    }
    h.snapshot().cc_errors
}

/// Descrambled output equals the clear output per ES PID, apart from a short prefix that was
/// dropped until the key was confirmed by the first PES start.
fn assert_matches_clear(got: &Run, clear: &Run, pmt: &Pmt, what: &str) {
    for s in &pmt.streams {
        let want = on_pid(clear, s.pid);
        let have = on_pid(got, s.pid);
        assert!(!have.is_empty(), "{what}: PID {:#x} passes", s.pid);
        let skipped = want.len() - have.len();
        assert!(
            skipped < 64,
            "{what}: {skipped} packets of {:#x} lost",
            s.pid
        );
        assert!(
            want[skipped..] == have[..],
            "{what}: PID {:#x} differs from the clear source",
            s.pid
        );
        assert!(
            have.iter().all(|p| p[3] >> 6 == 0),
            "{what}: scrambled packets left"
        );
    }
    assert_eq!(cc_errors(got), 0, "{what}: CC errors");
}

#[test]
fn biss_mode_1_descrambles_to_the_clear_source() {
    let data = fixture(FX);
    let (_, pmt) = input_pmt(&data);
    let clear = run(&packets(&data), &ProcessorFactory::new(spec(1)));
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    let input = biss_input(key_provider(KEY), OnMissingKey::Drop);
    let stats = Arc::clone(&input.stats);
    let got = run(
        &scrambled(&data, &key),
        &with_descrambler(vec![Some(input)]),
    );
    assert_matches_clear(&got, &clear, &pmt, "mode 1");
    let s = stats.snapshot();
    assert_eq!(s.state, DescrambleState::Descrambling);
    assert_eq!(s.bad_key, 0);
    assert!(s.descrambled > 300, "{s:?}");
    assert!(s.undescrambled < 64, "{s:?}");
}

#[test]
fn biss_mode_e_descrambles_to_the_clear_source() {
    let data = fixture(FX);
    let (_, pmt) = input_pmt(&data);
    let clear = run(&packets(&data), &ProcessorFactory::new(spec(1)));
    // Head-end side: encrypt the session word under the injected ID.
    let id = "00451338957377";
    let sw = gammity_csa::cw_checksum([0x13, 0x57, 0x9B, 0, 0x24, 0x68, 0xAC, 0]);
    let esw = biss::mode_e_encrypt(sw, id).unwrap();
    let esw: String = esw.iter().map(|b| format!("{b:02X}")).collect();
    let key = biss::mode_e_key(&esw, id).unwrap();
    assert_eq!(key, Key::with_checksum(sw));
    let mut input = biss_input(
        FixedKey::new(KeyPair::same(key.clone())),
        OnMissingKey::Drop,
    );
    input.mode = DescrambleMode::BissE;
    assert!(!input.mode.hardware_verified());
    let got = run(
        &scrambled(&data, &key),
        &with_descrambler(vec![Some(input)]),
    );
    assert_matches_clear(&got, &clear, &pmt, "mode E");
}

#[test]
fn wrong_key_drops_or_passes_unchanged_and_reports_bad_key() {
    let data = fixture(FX);
    let (_, pmt) = input_pmt(&data);
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    let src = scrambled(&data, &key);

    let input = biss_input(key_provider(WRONG), OnMissingKey::Drop);
    let (stats, signal) = (Arc::clone(&input.stats), input.signal.clone());
    let got = run(&src, &with_descrambler(vec![Some(input)]));
    for s in &pmt.streams {
        assert_eq!(
            on_pid(&got, s.pid).len(),
            0,
            "nothing of {:#x} passes",
            s.pid
        );
    }
    let s = stats.snapshot();
    assert_eq!(s.state, DescrambleState::BadKey);
    assert_eq!(s.bad_key, 1, "one bad_key event");
    assert_eq!(s.descrambled, 0);
    assert_eq!(s.undescrambled, s.scrambled_in);
    assert_eq!(s.dropped, s.scrambled_in);
    assert_eq!(
        signal.scrambled(),
        Some(true),
        "input unhealthy (scrambled)"
    );

    let input = biss_input(key_provider(WRONG), OnMissingKey::Pass);
    let got = run(&src, &with_descrambler(vec![Some(input)]));
    let scrambled_run = Run {
        out: src.clone(),
        at: vec![Duration::ZERO; src.len()],
    };
    for s in &pmt.streams {
        let want = on_pid(&scrambled_run, s.pid);
        let have = on_pid(&got, s.pid);
        assert_eq!(want, have, "{:#x} passes unchanged", s.pid);
    }
}

#[test]
fn right_key_judges_the_input_clear() {
    let data = fixture(FX);
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    let input = biss_input(key_provider(KEY), OnMissingKey::Drop);
    let signal = input.signal.clone();
    let _ = run(
        &scrambled(&data, &key),
        &with_descrambler(vec![Some(input)]),
    );
    assert_eq!(signal.scrambled(), Some(false));
}

#[test]
fn switching_between_a_biss_input_and_a_clear_input_keeps_cc() {
    let data = fixture(FX);
    let (_, pmt) = input_pmt(&data);
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    let src = scrambled(&data, &key);
    let biss_in = biss_input(key_provider(KEY), OnMissingKey::Drop);
    let signal = biss_in.signal.clone();
    let factory = with_descrambler(vec![Some(biss_in), None]);
    // Input 1 is clear and does not descramble.
    let mut d = Driver::new(&factory);
    let mut out = Run::default();
    let half = src.len() / 2;
    d.feed(&src[..half], &mut out);
    d.switch(1);
    assert_eq!(signal.scrambled(), None, "off air: unknown");
    d.feed(&packets(&data)[half..], &mut out);
    d.switch(0);
    d.feed(&src[..half], &mut out);
    assert_eq!(cc_errors(&out), 0, "no CC error across the switches");
    for s in &pmt.streams {
        assert!(
            on_pid(&out, s.pid).iter().all(|p| p[3] >> 6 == 0),
            "nothing scrambled on {:#x}",
            s.pid
        );
    }
}

#[test]
fn shift_delays_the_output_and_keeps_the_order() {
    let data = fixture(FX);
    let (_, pmt) = input_pmt(&data);
    let key = biss::mode1_key(KEY, BissChecksum::Auto).unwrap();
    let src = scrambled(&data, &key);
    let clear = run(&packets(&data), &ProcessorFactory::new(spec(1)));
    let mut input = biss_input(key_provider(KEY), OnMissingKey::Drop);
    input.shift = Duration::from_millis(500);
    let got = run(&src, &with_descrambler(vec![Some(input)]));
    // Same content in the same order, only later: a contiguous part of the clear output.
    for s in &pmt.streams {
        let want = on_pid(&clear, s.pid);
        let have = on_pid(&got, s.pid);
        assert!(!have.is_empty());
        assert!(
            (0..=want.len() - have.len()).any(|k| want[k..k + have.len()] == have[..]),
            "PID {:#x}: order or content changed",
            s.pid
        );
    }
    // The video's n-th packet leaves 500 ms (+/- 10 ms) after it arrived.
    let video = pmt.streams[0].pid;
    let arrivals: Vec<Duration> = src
        .iter()
        .enumerate()
        .filter(|(_, p)| TsPacket::new(p).pid() == video)
        .map(|(i, _)| STEP * (i as u32 + 1))
        .collect();
    let leaves: Vec<Duration> = got
        .out
        .iter()
        .zip(&got.at)
        .filter(|(p, _)| TsPacket::new(p).pid() == video)
        .map(|(_, t)| *t)
        .collect();
    // The packets still in the delay line at the end never left; the first ones may have been
    // dropped before the key was confirmed. Compare from the end of what left.
    let in_line = arrivals
        .iter()
        .filter(|t| **t + Duration::from_millis(500) > STEP * src.len() as u32)
        .count();
    let left = &arrivals[..arrivals.len() - in_line];
    let dropped_first = left.len() - leaves.len();
    assert!(dropped_first < 64);
    for (arrived, left_at) in left[dropped_first..].iter().zip(&leaves) {
        let delay = *left_at - *arrived;
        assert!(
            delay >= Duration::from_millis(490) && delay <= Duration::from_millis(510),
            "delay {delay:?}"
        );
    }
}

#[test]
fn a_backup_slot_that_is_on_air_first_uses_its_own_settings() {
    // The stream starts on input 1 (the primary is down): no switch announces it.
    let data = fixture(FX);
    let (_, pmt) = input_pmt(&data);
    let clear = run(&packets(&data), &ProcessorFactory::new(spec(1)));
    let key = biss::mode1_key(KEY, BissChecksum::Auto).expect("key");
    let factory = with_descrambler(vec![
        None,
        Some(biss_input(key_provider(KEY), OnMissingKey::Drop)),
    ]);
    let mut d = Driver::new(&factory);
    d.ctx.input = 1;
    let mut got = Run::default();
    d.feed(&scrambled(&data, &key), &mut got);
    assert_matches_clear(&got, &clear, &pmt, "first input on air is slot 1");
}
