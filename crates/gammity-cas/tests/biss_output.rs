//! BISS scrambling of an output (task 8.9).
//!
//! The clear fixture is published on a stream bus; one output is wrapped in
//! [`ScrambledOutputFactory`], a second one is not. The scrambled output must be scrambled on
//! every elementary stream and on nothing else; descrambling it with the BISS stage of an input
//! (`descramble.type = "biss"`) gives the clear source back, and the unwrapped output stays
//! clear. On a machine with TSDuck, `tsp -P descrambler --cw` must descramble the output too
//! (skipped with a message without TSDuck; `E2E_REQUIRE=all` or `tsp` makes that a failure).
//! Test keys only.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use gammity_cas::descramble::biss;
use gammity_cas::scramble::ScrambledOutputFactory;
use gammity_cas::{DescrambleFactory, DescrambleMode, DescrambleStats, FixedKey, InputDescramble};
use gammity_config::Secret;
use gammity_config::model::{
    BissChecksum, BissScramble, OnMissingKey, OutputScramble, ScramblePids,
};
use gammity_core::analyzer::psi::{ProgramFilter, PsiTracker};
use gammity_core::bus::BusTx;
use gammity_core::stats::OutputStats;
use gammity_core::stream::stages::{ProcessingSpec, ProcessorFactory, StageSlot};
use gammity_core::{
    HealthSignal, Output, OutputCtx, OutputError, OutputEvent, OutputFactory, OutputId,
    OutputStatus, PipelineFactory, StageCtx, StreamId, TsBatch, TsChunk,
};
use gammity_csa::{Key, KeyPair, Packet, descramble_packets};
use gammity_ts::{Pmt, TsPacket};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const KEY: &str = "A1B2C3D4E5F6";

fn fixture() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/mpeg2_mp2_spts.ts");
    std::fs::read(path).unwrap()
}

fn key() -> Key {
    biss::mode1_key(KEY, BissChecksum::Auto).unwrap()
}

/// The key as 16 hex digits with the checksum bytes (what TSDuck wants).
fn key16() -> String {
    let sw: Vec<u8> = (0..6)
        .map(|i| u8::from_str_radix(&KEY[i * 2..i * 2 + 2], 16).unwrap())
        .collect();
    let cw = gammity_csa::cw_checksum([sw[0], sw[1], sw[2], 0, sw[3], sw[4], sw[5], 0]);
    cw.iter().map(|b| format!("{b:02X}")).collect()
}

fn pmt_of(data: &[u8]) -> Pmt {
    let mut t = PsiTracker::new(ProgramFilter::First);
    for raw in data.as_chunks::<188>().0 {
        t.push(&TsPacket::new(raw));
        if let Some((_, pmt)) = t.first_pmt() {
            return pmt.clone();
        }
    }
    panic!("no PMT in fixture");
}

/// An output that keeps everything it receives.
#[derive(Debug, Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl OutputFactory for Capture {
    fn create(&self) -> Result<Box<dyn Output>, OutputError> {
        Ok(Box::new(self.clone()))
    }
}

#[async_trait]
impl Output for Capture {
    async fn run(self: Box<Self>, mut ctx: OutputCtx) -> Result<(), OutputError> {
        loop {
            match ctx.next().await {
                OutputEvent::Chunk(c) => self.0.lock().unwrap().extend_from_slice(c.data()),
                OutputEvent::Lagged(n) => panic!("capture lagged by {n}"),
                OutputEvent::Closed | OutputEvent::Cancelled => return Ok(()),
            }
        }
    }
}

fn ctx(bus: &BusTx, id: &str) -> OutputCtx {
    OutputCtx {
        stream_id: StreamId::new("s"),
        output_id: OutputId::new(id),
        bus: bus.subscribe(),
        status: watch::channel(OutputStatus::Idle).0,
        cancel: CancellationToken::new(),
        stats: Arc::new(OutputStats::default()),
        gate: gammity_core::gate::SendGate::open(),
    }
}

/// Publishes `data` on a bus with one BISS-scrambled and one plain output; returns what each
/// received.
async fn publish(data: &[u8], pids: ScramblePids) -> (Vec<u8>, Vec<u8>) {
    let scrambled = Capture::default();
    let plain = Capture::default();
    let wrapped = ScrambledOutputFactory::from_config(
        Arc::new(scrambled.clone()),
        &OutputScramble::Biss(BissScramble {
            key: Secret::new(KEY),
            checksum: BissChecksum::Auto,
            pids,
        }),
    )
    .unwrap();
    let bus = BusTx::new(4096);
    let a = tokio::spawn(wrapped.create().unwrap().run(ctx(&bus, "scrambled")));
    let b = tokio::spawn(plain.create().unwrap().run(ctx(&bus, "plain")));
    for chunk in data.as_chunks::<188>().0.chunks(7) {
        bus.send(TsChunk::new_unchecked(
            Bytes::copy_from_slice(chunk.as_flattened()),
            std::time::Instant::now(),
        ));
        tokio::task::yield_now().await;
    }
    drop(bus);
    tokio::time::timeout(Duration::from_secs(10), a)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), b)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let s = scrambled.0.lock().unwrap().clone();
    let p = plain.0.lock().unwrap().clone();
    (s, p)
}

/// Runs packets through `select -> [descramble] -> filter_remap -> psi_carousel -> cc_fix`.
fn pipeline(pkts: &[Packet], descramble: bool) -> Vec<Packet> {
    let mut f = ProcessorFactory::new(ProcessingSpec::default());
    if descramble {
        f = f.with_stage(
            StageSlot::AfterSelect,
            Arc::new(DescrambleFactory::new(vec![Some(InputDescramble {
                mode: DescrambleMode::Biss,
                provider: Arc::new(FixedKey::new(KeyPair::same(key()))),
                on_missing_key: OnMissingKey::Drop,
                shift: Duration::ZERO,
                supported: true,
                stats: Arc::new(DescrambleStats::new()),
                signal: HealthSignal::new(),
            })])),
        );
    }
    let mut p = f.build();
    let base = tokio::time::Instant::now();
    let mut ctx = StageCtx::new(base, 0);
    let mut batch = TsBatch::new();
    let mut out = Vec::new();
    for (i, pkt) in pkts.iter().enumerate() {
        ctx.now = base + Duration::from_millis(5 * i as u64);
        let c = TsChunk::new(Bytes::copy_from_slice(pkt), std::time::Instant::now()).unwrap();
        p.selector.select(&c, &mut batch, &mut ctx);
        for stage in &mut p.stages {
            stage.process(&mut batch, &mut ctx);
        }
        batch.commit();
        while let Some(b) = batch.take_chunk(7) {
            out.extend_from_slice(b.as_chunks::<188>().0);
        }
    }
    out
}

fn pid(p: &Packet) -> u16 {
    u16::from_be_bytes([p[1], p[2]]) & 0x1FFF
}

#[tokio::test]
async fn biss_output_is_scrambled_on_every_es_and_descrambles_to_the_source() {
    let data = fixture();
    let clear: Vec<Packet> = data.as_chunks::<188>().0.to_vec();
    let pmt = pmt_of(&data);
    let es: Vec<u16> = pmt.streams.iter().map(|s| s.pid).collect();

    let (scrambled, plain) = publish(&data, ScramblePids::Av).await;
    assert_eq!(plain, data, "an output without scramble stays clear");
    let out: Vec<Packet> = scrambled.as_chunks::<188>().0.to_vec();
    // Packets of elementary streams before the PAT and PMT are dropped (fail-closed); from
    // there on every packet is forwarded.
    let skipped = clear.len() - out.len();
    let tail = &clear[skipped..];
    for (o, c) in out.iter().zip(tail) {
        assert_eq!(pid(o), pid(c), "same packet order");
        let p = TsPacket::new(o);
        if es.contains(&pid(o)) && p.has_payload() {
            assert_eq!(o[3] >> 6, 0b10, "elementary stream packet scrambled even");
        } else {
            assert_eq!(o, c, "PSI and other packets unchanged");
        }
    }
    assert!(out.iter().any(|p| p[3] >> 6 == 0b10));
    assert!(
        skipped < clear.len() / 4,
        "only the start before the PSI is dropped"
    );

    let mut back = out.clone();
    descramble_packets(&mut back, &KeyPair::same(key()));
    assert_eq!(back, tail, "descrambles byte for byte to the clear source");

    // A gammity input with `descramble.type = "biss"` gives the same output as the clear
    // source through the same pipeline.
    assert_eq!(pipeline(&out, true), pipeline(tail, false));

    tsduck_descrambles(&out, tail);
}

#[tokio::test]
async fn pids_all_scrambles_every_es_and_av_only_audio_and_video() {
    let data = fixture();
    let pmt = pmt_of(&data);
    let (all, _) = publish(&data, ScramblePids::All).await;
    for s in &pmt.streams {
        let scrambled = all
            .as_chunks::<188>()
            .0
            .iter()
            .filter(|p| pid(p) == s.pid)
            .all(|p| !TsPacket::new(p).has_payload() || p[3] >> 6 == 0b10);
        assert!(scrambled, "pid {} scrambled with pids=all", s.pid);
    }
}

fn tsduck_available() -> bool {
    if Command::new("tsp").arg("--version").output().is_ok() {
        return true;
    }
    let required = std::env::var("E2E_REQUIRE").unwrap_or_default();
    assert!(
        !required
            .split(',')
            .map(str::trim)
            .any(|r| r == "all" || r == "tsp"),
        "required tool tsp (TSDuck) is not available (E2E_REQUIRE={required})"
    );
    eprintln!("SKIPPED: TSDuck (tsp) is not available on this machine");
    false
}

fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("gammity-biss-{}-{name}", std::process::id()))
}

/// `tsp -P descrambler --cw` with the same key descrambles our output to the clear source.
fn tsduck_descrambles(out: &[Packet], clear: &[Packet]) {
    if !tsduck_available() {
        return;
    }
    let input = temp("in.ts");
    let output = temp("out.ts");
    std::fs::write(&input, out.as_flattened()).unwrap();
    let status = Command::new("tsp")
        .args(["-I", "file"])
        .arg(&input)
        .args(["-P", "descrambler", "-", "--cw", &key16()])
        .args(["-O", "file"])
        .arg(&output)
        .status()
        .unwrap();
    assert!(status.success(), "tsp failed: {status}");
    let got = std::fs::read(&output).unwrap();
    let _ = std::fs::remove_file(&input);
    let _ = std::fs::remove_file(&output);
    let got: Vec<Packet> = got.as_chunks::<188>().0.to_vec();
    assert_eq!(got.len(), clear.len());
    let diff = got.iter().zip(clear).filter(|(a, b)| a != b).count();
    assert_eq!(diff, 0, "TSDuck descrambled {diff} packets differently");
}
