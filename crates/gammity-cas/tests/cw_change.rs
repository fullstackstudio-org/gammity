//! Trust in control-word changes (lead decision 6), on the descramble stage in a real
//! processor pipeline with a hand-driven key provider.
//!
//! A synthetic program (one video PID, a PES every 7 packets) changes its key every 100
//! packets, so every parity switch falls in the middle of a PES packet. The test writes the
//! key slot itself, the way the softcam service does: current and next control word, tagged
//! with the identity of their source.
//!
//! - A changed half from the source that already proved itself is applied at once: nothing is
//!   lost after the first key.
//! - The first key of a slot, a key after `bad_key` and a key from another source must first
//!   produce a PES start: the packets before it count as missing a key.
//! - A wrong half from the trusted source is caught within the existing threshold of ten PES
//!   starts, turns into `bad_key` and asks the provider again.

// Helpers of these tests panic on purpose when a fixture cannot be built.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use gammity_cas::{
    DescrambleFactory, DescrambleMode, DescrambleState, DescrambleStats, InputDescramble,
    KeyProvider, KeyRouting, KeySlot, KeyStatus,
};
use gammity_config::model::OnMissingKey;
use gammity_core::stream::stages::{
    CaSelect, ProcessingSpec, ProcessorFactory, ProgramPlan, StageSlot,
};
use gammity_core::{HealthSignal, Pipeline, PipelineFactory, StageCtx, TsBatch, TsChunk};
use gammity_csa::{Key, KeyPair, Packet, Parity, scramble_packets_where};
use gammity_ts::{Pat, PatEntry, Pmt, PmtStream, SectionPacketizer, TsPacket};
use tokio::time::Instant;

const PMT_PID: u16 = 0x100;
const VIDEO: u16 = 0x101;
/// Packets per PES (not a divisor of the cryptoperiod).
const PES_LEN: u64 = 7;
/// Video packets per cryptoperiod.
const PERIOD: u64 = 100;
const PERIODS: u64 = 8;
const SOURCE_A: u64 = 0xA;
const SOURCE_B: u64 = 0xB;

#[derive(Debug, Default)]
struct Manual {
    slot: KeySlot,
    bad_keys: AtomicU64,
}

impl KeyProvider for Manual {
    fn routing(&self, _plan: Option<&ProgramPlan>) -> KeyRouting {
        KeyRouting {
            default: Some(self.slot.clone()),
            per_pid: Vec::new(),
        }
    }

    fn on_bad_key(&self, _slot: &KeySlot) {
        self.bad_keys.fetch_add(1, Ordering::Relaxed);
    }
}

fn cw(k: u64) -> Key {
    Key::new(core::array::from_fn(|i| {
        ((k as u8).wrapping_mul(53) ^ (i as u8).wrapping_mul(17)) | 0x21
    }))
}

fn parity(k: u64) -> Parity {
    if k.is_multiple_of(2) {
        Parity::Even
    } else {
        Parity::Odd
    }
}

/// The pair an ECM of period `j` answers: current and next key, each in its parity's half.
fn pair(j: u64) -> KeyPair {
    let (cur, next) = (cw(j), cw(j + 1));
    if j.is_multiple_of(2) {
        KeyPair::new(cur, next)
    } else {
        KeyPair::new(next, cur)
    }
}

/// One period of the program: PSI, then `PERIOD` video packets, scrambled and clear.
struct Synth {
    /// Per period: (scrambled, clear) packets.
    periods: Vec<(Vec<Packet>, Vec<Packet>)>,
}

fn synth() -> Synth {
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: 1,
            pid: PMT_PID,
        }],
    )
    .to_section()
    .unwrap();
    let pmt = Pmt {
        program_number: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: VIDEO,
        program_descriptors: Vec::new(),
        streams: vec![PmtStream {
            stream_type: 0x02,
            pid: VIDEO,
            descriptors: Vec::new(),
        }],
    }
    .to_section()
    .unwrap();
    let mut n = 0u64;
    let mut cc = 0u8;
    let mut psi_cc = [0u8; 2];
    let mut periods = Vec::new();
    for j in 0..PERIODS {
        let (mut sc, mut cl) = (Vec::new(), Vec::new());
        for (k, (pid, s)) in [(0u16, &pat), (PMT_PID, &pmt)].into_iter().enumerate() {
            let mut out = Vec::new();
            psi_cc[k] = SectionPacketizer::new(pid)
                .unwrap()
                .packetize(s, psi_cc[k], &mut out);
            for p in out.as_chunks::<188>().0 {
                sc.push(*p);
                cl.push(*p);
            }
        }
        for _ in 0..PERIOD {
            let start = n.is_multiple_of(PES_LEN);
            let mut p = [0u8; 188];
            p[0] = 0x47;
            p[1] = (if start { 0x40 } else { 0 }) | (VIDEO >> 8) as u8;
            p[2] = VIDEO as u8;
            p[3] = 0x10 | cc;
            cc = (cc + 1) & 0x0F;
            for (i, b) in p[4..].iter_mut().enumerate() {
                *b = (n as u8).wrapping_add(i as u8).wrapping_mul(11) | 0x80;
            }
            if start {
                p[4..13].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0, 0]);
            }
            n += 1;
            cl.push(p);
            let mut s = [p];
            scramble_packets_where(&mut s, &cw(j), parity(j), |_| true);
            sc.push(s[0]);
        }
        periods.push((sc, cl));
    }
    Synth { periods }
}

fn factory(provider: Arc<Manual>, stats: Arc<DescrambleStats>) -> ProcessorFactory {
    let input = InputDescramble {
        mode: DescrambleMode::Cam,
        provider,
        on_missing_key: OnMissingKey::Drop,
        shift: Duration::ZERO,
        supported: true,
        stats,
        signal: HealthSignal::new(),
    };
    ProcessorFactory::new(ProcessingSpec {
        ca_select: vec![Some(CaSelect::default())],
        ..ProcessingSpec::default()
    })
    .with_stage(
        StageSlot::AfterSelect,
        Arc::new(DescrambleFactory::new(vec![Some(input)])),
    )
}

struct Driver {
    pipeline: Pipeline,
    batch: TsBatch,
    ctx: StageCtx,
    base: Instant,
    clock: Duration,
    out: Vec<Packet>,
}

impl Driver {
    fn new(f: &ProcessorFactory) -> Self {
        let base = Instant::now();
        Self {
            pipeline: f.build(),
            batch: TsBatch::new(),
            ctx: StageCtx::new(base, 0),
            base,
            clock: Duration::ZERO,
            out: Vec::new(),
        }
    }

    fn feed(&mut self, pkts: &[Packet]) {
        for p in pkts {
            self.clock += Duration::from_millis(1);
            self.ctx.now = self.base + self.clock;
            let c = TsChunk::new(Bytes::copy_from_slice(p), std::time::Instant::now()).unwrap();
            self.pipeline
                .selector
                .select(&c, &mut self.batch, &mut self.ctx);
            for stage in &mut self.pipeline.stages {
                stage.process(&mut self.batch, &mut self.ctx);
            }
            self.batch.commit();
            while let Some(b) = self.batch.take_chunk(7) {
                self.out.extend_from_slice(b.as_chunks::<188>().0);
            }
        }
    }

    fn video(&self) -> Vec<Packet> {
        video(&self.out)
    }
}

fn video(pkts: &[Packet]) -> Vec<Packet> {
    pkts.iter()
        .filter(|p| TsPacket::new(p).pid() == VIDEO)
        .map(|p| {
            let mut q = *p;
            q[3] &= 0x30;
            q
        })
        .collect()
}

/// The clear video packets of periods `from..`.
fn clear_from(s: &Synth, from: usize) -> Vec<Packet> {
    video(
        &s.periods[from..]
            .iter()
            .flat_map(|(_, c)| c.iter().copied())
            .collect::<Vec<_>>(),
    )
}

/// Every period's answer comes from the source that already proved itself: the half for the
/// next period is applied at its parity switch, in the middle of a PES. The stream starts on a
/// PES start, so even the first key loses nothing.
#[test]
fn changes_from_the_verified_source_lose_nothing_mid_pes() {
    let s = synth();
    let provider = Arc::new(Manual::default());
    let stats = Arc::new(DescrambleStats::new());
    let mut d = Driver::new(&factory(Arc::clone(&provider), Arc::clone(&stats)));
    for (j, (sc, _)) in s.periods.iter().enumerate() {
        // The ECM of a period is answered before its parity switch (current and next).
        provider.slot.set_from(pair(j as u64), SOURCE_A);
        d.feed(sc);
    }
    let want = clear_from(&s, 0);
    let have = d.video();
    assert_eq!(have.len(), want.len(), "no packet lost");
    assert!(have == want, "byte-exact after the first key");
    let st = stats.snapshot();
    assert_eq!(st.bad_key, 0);
    assert_eq!(st.undescrambled, 0, "{st:?}");
    assert!(st.provisional >= PERIODS - 1, "{st:?}");
    assert_eq!(st.state, DescrambleState::Descrambling);
    assert!(st.last_cw_change_ms.is_some());
    assert!(
        matches!(st.key, KeyStatus::Verified | KeyStatus::Provisional),
        "{st:?}"
    );
}

/// Keys from an unknown source (no identity) are never trusted provisionally: every
/// cryptoperiod waits for its first PES start, as before decision 6.
#[test]
fn unknown_source_waits_for_a_pes_start_every_period() {
    let s = synth();
    let provider = Arc::new(Manual::default());
    let stats = Arc::new(DescrambleStats::new());
    let mut d = Driver::new(&factory(Arc::clone(&provider), Arc::clone(&stats)));
    for (j, (sc, _)) in s.periods.iter().enumerate() {
        provider.slot.set(pair(j as u64));
        d.feed(sc);
    }
    let st = stats.snapshot();
    assert_eq!(st.provisional, 0);
    assert!(st.undescrambled > 0, "mid-PES switches wait: {st:?}");
    assert_eq!(st.bad_key, 0);
}

/// After a source switch (failover to another softcam) the new half must prove itself first;
/// once it has, changes from the new source are trusted again.
#[test]
fn a_source_switch_needs_a_pes_start_first() {
    let s = synth();
    let provider = Arc::new(Manual::default());
    let stats = Arc::new(DescrambleStats::new());
    let mut d = Driver::new(&factory(Arc::clone(&provider), Arc::clone(&stats)));
    let switch_at = 3usize;
    let mut lost_before = 0;
    for (j, (sc, _)) in s.periods.iter().enumerate() {
        let source = if j < switch_at { SOURCE_A } else { SOURCE_B };
        provider.slot.set_from(pair(j as u64), source);
        if j == switch_at {
            lost_before = stats.snapshot().undescrambled;
        }
        d.feed(sc);
        if j == switch_at + 1 {
            // Period `switch_at + 1` starts with the half that came from B in the answer of
            // period `switch_at`: it waited for a PES start.
            let lost = stats.snapshot().undescrambled - lost_before;
            assert!(
                lost > 0 && lost < PES_LEN,
                "packets until the first PES start: {lost}"
            );
        }
    }
    let st = stats.snapshot();
    assert_eq!(st.bad_key, 0);
    // Lost only at the switch: the periods after it are byte-exact.
    let tail = clear_from(&s, switch_at + 2);
    let have = d.video();
    assert!(
        have[have.len() - tail.len()..] == tail[..],
        "clean after B proved itself"
    );
}

/// A wrong half from the trusted source is used provisionally, caught within ten PES starts as
/// `bad_key` (the provider is asked again), and the corrected key must prove itself before it
/// descrambles.
#[test]
fn a_wrong_provisional_half_falls_back_to_bad_key_and_recovers() {
    let s = synth();
    let provider = Arc::new(Manual::default());
    let stats = Arc::new(DescrambleStats::new());
    let mut d = Driver::new(&factory(Arc::clone(&provider), Arc::clone(&stats)));
    let wrong_at = 2u64;
    for (j, (sc, _)) in s.periods.iter().enumerate() {
        let j = j as u64;
        if j == wrong_at - 1 {
            // The answer for period 1 carries a wrong "next" half (period 2's key).
            let mut p = pair(j);
            let wrong = Key::new([0x5A; 8]);
            match parity(j + 1) {
                Parity::Even => p.even = Some(wrong),
                Parity::Odd => p.odd = Some(wrong),
            }
            provider.slot.set_from(p, SOURCE_A);
        } else if j == wrong_at {
            // The wrong half stays until bad_key asks again (checked below).
            d.feed(&sc[..sc.len() / 2 + 40]);
            let st = stats.snapshot();
            assert_eq!(st.bad_key, 1, "caught within the threshold: {st:?}");
            assert_eq!(provider.bad_keys.load(Ordering::Relaxed), 1);
            assert_eq!(st.state, DescrambleState::BadKey);
            // The provider answers again, correctly, from the same source.
            provider.slot.set_from(pair(j), SOURCE_A);
            d.feed(&sc[sc.len() / 2 + 40..]);
            let st = stats.snapshot();
            assert_eq!(st.state, DescrambleState::Descrambling, "{st:?}");
            continue;
        } else {
            provider.slot.set_from(pair(j), SOURCE_A);
        }
        d.feed(sc);
    }
    let st = stats.snapshot();
    assert_eq!(st.bad_key, 1, "{st:?}");
    // Garbage passed for at most the threshold of PES starts, then nothing scrambled.
    let tail = clear_from(&s, usize::try_from(wrong_at).unwrap() + 1);
    let have = d.video();
    assert!(have.iter().all(|p| p[3] >> 6 == 0));
    assert!(have[have.len() - tail.len()..] == tail[..], "recovered");
    let clear: std::collections::HashSet<Packet> = clear_from(&s, 0).into_iter().collect();
    let garbage = have.iter().filter(|p| !clear.contains(*p)).count();
    assert!(garbage > 0, "the wrong half was used provisionally");
    assert!(
        garbage as u64 <= 10 * PES_LEN + PES_LEN,
        "{garbage} wrong packets"
    );
}
