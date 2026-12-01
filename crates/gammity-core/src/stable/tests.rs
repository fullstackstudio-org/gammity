use std::time::Duration;

use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::time::Instant;

use super::buffer::{Boundary, DelayBuffer, State, from_ticks, ticks};
use super::continuity::Continuity;
use super::cutter::{CLOCK_HZ, Cutter, Unit};
use super::merge::{Alignment, Merger};
use super::synth::{self, FRAME_90K, SynthTs};
use super::*;
use crate::mock::MockSourceFactory;

const GOP: u64 = 25; // one second

fn cut_all(cutter: &mut Cutter, data: &[u8], now: Instant) -> Vec<Unit> {
    let mut out = Vec::new();
    cutter.push(data, now, &mut out);
    out
}

#[test]
fn units_start_at_keyframes_with_their_pts_as_key() {
    let mut ts = SynthTs::new(GOP, 4);
    let mut cutter = Cutter::new(0);
    let units = cut_all(&mut cutter, &ts.frames(GOP * 5 + 1), Instant::now());
    // PAT and PMT go with the keyframe after them, so the first unit starts at frame 0.
    assert_eq!(
        units.len(),
        5,
        "{:?}",
        units.iter().map(|u| u.key).collect::<Vec<_>>()
    );
    for (k, u) in units.iter().enumerate() {
        assert!(u.clean);
        assert!(!u.jump());
        assert!(u.unit_start && u.tail_known);
        assert_eq!(u.key, Some(ts.pts_of(k as u64 * GOP)));
        assert_eq!(u.next_key, Some(ts.pts_of((k as u64 + 1) * GOP)));
        // One second of media per unit.
        let d = u.duration();
        assert!(
            d.abs_diff(CLOCK_HZ) < CLOCK_HZ / 20,
            "unit {k} lasts {d} ticks"
        );
        assert!(u.times.windows(2).all(|w| w[0] <= w[1]));
    }
}

#[test]
fn a_lost_packet_makes_its_unit_unclean() {
    let mut ts = SynthTs::new(GOP, 4);
    let mut data = ts.frames(GOP * 4 + 1);
    // Remove one packet in the middle of the third second.
    let at = data.len() / 2 / TS_PACKET_SIZE * TS_PACKET_SIZE;
    data.drain(at..at + TS_PACKET_SIZE);
    let mut cutter = Cutter::new(0);
    let units = cut_all(&mut cutter, &data, Instant::now());
    assert_eq!(units.iter().filter(|u| !u.clean).count(), 1);
    assert!(cutter.cc_errors() >= 1);
}

fn units(ts: &mut SynthTs, seconds: u64, source: usize, now: Instant) -> Vec<Unit> {
    let mut cutter = Cutter::new(source);
    let mut out = cut_all(&mut cutter, &ts.frames(GOP * seconds + 1), now);
    for u in &mut out {
        u.source = source;
    }
    out
}

/// Plays the buffer in 10 ms steps for `dur`, returning (wall offset, packets) per call that
/// played something.
async fn run_for(
    buffer: &mut DelayBuffer,
    dur: Duration,
    out: &mut Vec<u8>,
) -> Vec<(Duration, usize)> {
    let start = Instant::now();
    let mut log = Vec::new();
    while start.elapsed() < dur {
        tokio::time::advance(Duration::from_millis(10)).await;
        let mut n = 0;
        buffer.play(Instant::now(), |_, d| {
            n += d.len() / TS_PACKET_SIZE;
            out.extend_from_slice(d);
        });
        if n > 0 {
            log.push((start.elapsed(), n));
        }
    }
    log
}

#[tokio::test(start_paused = true)]
async fn playout_waits_for_the_delay_and_follows_the_pcr_not_the_arrival() {
    let mut ts = SynthTs::new(GOP, 4);
    let mut buffer = DelayBuffer::new(Duration::from_secs(5), Duration::from_secs(20), 64 << 20);
    // Twelve seconds arrive at once (a burst).
    for u in units(&mut ts, 12, 0, Instant::now()) {
        buffer.push(u, false);
    }
    assert!(buffer.fill() >= Duration::from_secs(10));
    let mut out = Vec::new();
    let log = run_for(&mut buffer, Duration::from_secs(4), &mut out).await;
    // Playing started right away (the delay was there) and four seconds of media came out
    // in four seconds of wall time, not twelve.
    assert!(!log.is_empty());
    let pcrs = synth::pcrs(&out);
    let span = pcrs.last().unwrap() - pcrs.first().unwrap();
    assert!(
        from_ticks(span).abs_diff(Duration::from_secs(4)) < Duration::from_millis(100),
        "{:?}",
        from_ticks(span)
    );
    // Spread out: no 10 ms step carried more than a frame and a bit.
    assert!(log.iter().all(|(_, n)| *n <= 12), "{log:?}");
}

#[tokio::test(start_paused = true)]
async fn nothing_is_played_until_the_delay_is_buffered() {
    let mut ts = SynthTs::new(GOP, 4);
    let mut buffer = DelayBuffer::new(Duration::from_secs(5), Duration::from_secs(20), 64 << 20);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    let mut first_output = None;
    // Real time: one second of media per second.
    for s in 0..10u64 {
        for u in cut_all(&mut cutter, &ts.frames(GOP), Instant::now()) {
            buffer.push(u, false);
        }
        let log = run_for(&mut buffer, Duration::from_secs(1), &mut out).await;
        if first_output.is_none() && !log.is_empty() {
            first_output = Some(s);
        }
    }
    assert!(matches!(first_output, Some(5 | 6)), "{first_output:?}");
    assert!(matches!(buffer.state(), State::Playing { .. }));
}

#[tokio::test(start_paused = true)]
async fn an_outage_shorter_than_the_delay_is_invisible_and_a_longer_one_holds() {
    let mut ts = SynthTs::new(GOP, 4);
    let mut buffer = DelayBuffer::new(Duration::from_secs(4), Duration::from_secs(20), 64 << 20);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    let mut feed = |buffer: &mut DelayBuffer, secs: u64| {
        for u in cut_all(&mut cutter, &ts.frames(GOP * secs), Instant::now()) {
            buffer.push(u, false);
        }
    };
    feed(&mut buffer, 6);
    run_for(&mut buffer, Duration::from_secs(1), &mut out).await;
    // Three seconds without input: the buffer covers it.
    run_for(&mut buffer, Duration::from_secs(3), &mut out).await;
    assert_eq!(buffer.counters().underruns, 0);
    // Then six more without input: it runs dry.
    run_for(&mut buffer, Duration::from_secs(6), &mut out).await;
    assert_eq!(buffer.counters().underruns, 1);
    assert!(matches!(buffer.state(), State::Holding { .. }));
    // Back: it waits for half the delay, then plays on.
    feed(&mut buffer, 1);
    let log = run_for(&mut buffer, Duration::from_millis(500), &mut out).await;
    assert!(log.is_empty());
    feed(&mut buffer, 2);
    let log = run_for(&mut buffer, Duration::from_millis(500), &mut out).await;
    assert!(!log.is_empty());
    assert!(buffer.counters().stalled >= Duration::from_secs(1));
    // The media is continuous: no frame lost or doubled.
    assert_eq!(synth::cc_errors(&out), 0);
}

#[tokio::test(start_paused = true)]
async fn too_much_lag_skips_forward_at_a_keyframe_to_the_target() {
    let mut ts = SynthTs::new(GOP, 4);
    let mut buffer = DelayBuffer::new(Duration::from_secs(5), Duration::from_secs(10), 64 << 20);
    let mut out = Vec::new();
    let all = units(&mut ts, 16, 0, Instant::now());
    let mut it = all.into_iter();
    for u in it.by_ref().take(6) {
        buffer.push(u, false);
    }
    run_for(&mut buffer, Duration::from_millis(500), &mut out).await;
    // A backlog arrives: the buffer would hold 15 s.
    for u in it {
        buffer.push(u, false);
    }
    // It went over 10 s, dropped back to 5 s, and the rest of the backlog came on top.
    let fill = buffer.fill();
    assert!(fill <= Duration::from_secs(10), "{fill:?}");
    assert_eq!(buffer.counters().skips, 1);
    assert!(buffer.counters().skipped_ticks >= 5 * CLOCK_HZ);
    // The unit after the skip starts with a jump boundary.
    let mut jumps = 0;
    for _ in 0..300 {
        tokio::time::advance(Duration::from_millis(10)).await;
        buffer.play(Instant::now(), |b, _| jumps += usize::from(b.jump));
    }
    assert_eq!(jumps, 1);
}

#[tokio::test(start_paused = true)]
async fn memory_stays_within_the_byte_cap() {
    let mut ts = SynthTs::new(GOP, 40);
    let cap = 400_000;
    let mut buffer = DelayBuffer::new(Duration::from_secs(10), Duration::from_secs(30), cap);
    let mut max_unit = 0;
    for u in units(&mut ts, 30, 0, Instant::now()) {
        max_unit = max_unit.max(u.data.len());
        buffer.push(u, false);
        // The cap does not leave room for 10 s at this rate: it plays with what fits instead
        // of waiting for ever.
        buffer.play(Instant::now(), |_, _| {});
        assert!(
            buffer.bytes() <= cap + 2 * max_unit,
            "{} > {cap}",
            buffer.bytes()
        );
    }
    assert!(buffer.capped());
    assert!(matches!(buffer.state(), State::Playing { .. }));
    assert!(buffer.counters().skips > 0);
}

#[test]
fn settings_bound_memory_by_max_delay_and_bit_rate() {
    let s = StableSettings::new(
        Duration::from_secs(15),
        Duration::from_secs(30),
        Duration::from_secs(5),
        20_000_000,
    );
    assert_eq!(s.max_bytes, 75_000_000);
    assert_eq!(ticks(Duration::from_secs(1)), CLOCK_HZ);
}

fn merged_keys(decided: &[merge::Decided]) -> Vec<Option<u64>> {
    decided.iter().map(|d| d.unit.key).collect()
}

#[tokio::test(start_paused = true)]
async fn the_first_clean_unit_wins_and_losses_on_one_source_do_not_show() {
    let now = Instant::now();
    let mut a = units(&mut SynthTs::new(GOP, 4), 10, 0, now);
    let b = units(&mut SynthTs::new(GOP, 4), 10, 1, now);
    // Source a loses units 3 and 4 (dirty), source b loses 6 entirely.
    a[3].clean = false;
    a[4].clean = false;
    let mut merger = Merger::new(2, Duration::from_secs(2), Duration::from_secs(20));
    let mut out = Vec::new();
    for (k, (ua, ub)) in a.into_iter().zip(b).enumerate() {
        merger.push(ua);
        if k != 6 {
            merger.push(ub);
        }
        merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
    }
    tokio::time::advance(Duration::from_secs(3)).await;
    merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
    let keys = merged_keys(&out);
    assert_eq!(keys.len(), 10, "{keys:?}");
    assert!(out.iter().all(|d| d.unit.clean && !d.jump));
    // Units 3 and 4 came from b; unit 6 from a.
    assert_eq!(out[3].unit.source, 1);
    assert_eq!(out[4].unit.source, 1);
    assert_eq!(out[6].unit.source, 0);
    assert_eq!(merger.counters().gaps, 0);
    assert_eq!(merger.member(1).alignment, Alignment::Aligned);
}

#[tokio::test(start_paused = true)]
async fn a_unit_missing_everywhere_is_skipped() {
    let now = Instant::now();
    let a = units(&mut SynthTs::new(GOP, 4), 8, 0, now);
    let b = units(&mut SynthTs::new(GOP, 4), 8, 1, now);
    let mut merger = Merger::new(2, Duration::from_secs(2), Duration::from_secs(20));
    let mut out = Vec::new();
    for (k, (ua, ub)) in a.into_iter().zip(b).enumerate() {
        if k != 4 {
            merger.push(ua);
            merger.push(ub);
        }
    }
    // Both sources are past the missing unit: no point in waiting.
    merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
    assert_eq!(out.len(), 7);
    assert!(out[4].jump);
    assert_eq!(merger.counters().gaps, 1);
}

#[tokio::test(start_paused = true)]
async fn an_unaligned_source_is_only_a_hot_standby() {
    let now = Instant::now();
    let a = units(&mut SynthTs::new(GOP, 4), 12, 0, now);
    let b = units(
        &mut SynthTs::new(GOP, 4).with_pts_base(5_000_000),
        12,
        1,
        now,
    );
    let mut merger = Merger::new(2, Duration::from_secs(1), Duration::from_secs(30));
    let mut out = Vec::new();
    let mut b = b.into_iter();
    // The primary delivers 8 units, then stops; b delivers all along.
    for (k, ua) in a.into_iter().enumerate() {
        if k < 8 {
            merger.push(ua);
        }
        if let Some(ub) = b.next() {
            merger.push(ub);
        }
        merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
        tokio::time::advance(Duration::from_millis(100)).await;
    }
    assert_eq!(merger.member(1).alignment, Alignment::Unaligned);
    let sources: Vec<usize> = out.iter().map(|d| d.unit.source).collect();
    assert!(
        out.iter().take(8).all(|d| d.unit.source == 0),
        "{sources:?}"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
    assert!(out.len() > 8);
    assert_eq!(out[8].unit.source, 1);
    assert!(out[8].jump);
    assert_eq!(merger.counters().standby_switches, 1);
}

#[test]
fn continuity_keeps_counters_and_pcr_going_across_a_jump() {
    let mut ts = SynthTs::new(GOP, 4);
    let mut first = ts.frames(GOP * 2);
    // Skip ahead three seconds (lost content), then go on.
    ts.seek(GOP * 5 + 7);
    let mut second = ts.frames(GOP * 2);
    let mut c = Continuity::new();
    c.process(&mut first);
    c.boundary(Boundary {
        switch: false,
        jump: true,
    });
    c.process(&mut second);
    let mut all = first.clone();
    all.extend_from_slice(&second);
    assert_eq!(synth::cc_errors(&all), 0);
    let pcrs = synth::pcrs(&all);
    for w in pcrs.windows(2) {
        let step = w[1].wrapping_sub(w[0]);
        assert!(step > 0 && step < CLOCK_HZ / 2, "PCR step {step}");
    }
    assert_eq!(c.jumps(), 1);
}

#[test]
fn continuity_renumbers_counters_on_a_switch_without_touching_timestamps() {
    let mut a = SynthTs::new(GOP, 4);
    let mut first = a.frames(GOP);
    // Another mux of the same pictures: other counters.
    let mut b = SynthTs::new(GOP, 3);
    b.seek(GOP);
    let mut second = b.frames(GOP);
    let pcr_before = synth::pcrs(&second);
    let mut c = Continuity::new();
    c.process(&mut first);
    c.boundary(Boundary {
        switch: true,
        jump: false,
    });
    c.process(&mut second);
    let mut all = first;
    all.extend_from_slice(&second);
    assert_eq!(synth::cc_errors(&all), 0);
    assert_eq!(synth::pcrs(&second), pcr_before);
}

// ------------------------------------------------------------------ the source itself

fn ctx_for(key: &str, cancel: &CancellationToken) -> (SourceCtx, crate::bus::BusRx) {
    let bus = BusTx::new(65536);
    let rx = bus.subscribe();
    let (status, _) = watch::channel(SourceStatus::Idle);
    let (_dtx, demand) = watch::channel(crate::source::Demand::all());
    let ctx = SourceCtx {
        key: SourceKey::new(key),
        bus,
        status,
        demand,
        cancel: cancel.clone(),
        stats: Arc::new(SourceStats::default()),
        air: crate::source::AirState::default(),
    };
    (ctx, rx)
}

fn drain(rx: &mut crate::bus::BusRx, out: &mut Vec<u8>) {
    while let Ok(c) = rx.try_recv() {
        out.extend_from_slice(c.data());
    }
}

async fn feed_realtime(mock: &MockSourceFactory, ts: &mut SynthTs, seconds: u64) {
    for _ in 0..seconds * 25 {
        let frame = ts.frames(1);
        mock.feed(TsChunk::new_unchecked(
            bytes::Bytes::from(frame),
            std::time::Instant::now(),
        ));
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_stable_source_delays_absorbs_an_outage_and_stays_continuous() {
    let mock = MockSourceFactory::new("mock://a");
    let settings = StableSettings::new(
        Duration::from_secs(4),
        Duration::from_secs(12),
        Duration::from_secs(2),
        20_000_000,
    );
    let factory = StableFactory::new(mock.as_factory(), Vec::new(), settings);
    assert!(factory.key().display().contains("(stable)"));
    let report = factory.report();
    let cancel = CancellationToken::new();
    let (ctx, mut rx) = ctx_for("stable", &cancel);
    let source = factory.create().unwrap();
    let task = tokio::spawn(source.run(ctx));
    while !mock.is_running() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut ts = SynthTs::new(GOP, 4);
    let mut out = Vec::new();
    feed_realtime(&mock, &mut ts, 3).await;
    drain(&mut rx, &mut out);
    assert!(out.is_empty(), "played before the delay was buffered");
    feed_realtime(&mock, &mut ts, 4).await;
    drain(&mut rx, &mut out);
    assert!(!out.is_empty());
    assert_eq!(report.state(), BufferState::Playing);
    // A 3 s outage: the 4 s buffer covers it.
    tokio::time::sleep(Duration::from_secs(3)).await;
    feed_realtime(&mock, &mut ts, 6).await;
    drain(&mut rx, &mut out);
    assert_eq!(report.underruns.get(), 0);
    assert_eq!(synth::cc_errors(&out), 0);
    // Output is gap-free: consecutive frames.
    let frames: Vec<u8> = out
        .as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter(|p| gammity_ts::TsPacket::new(p).pusi())
        .filter_map(|p| synth::frame_tag(p))
        .collect();
    for w in frames.windows(2) {
        assert_eq!(w[1], (w[0] + 1) % 200, "frames {frames:?}");
    }
    let buffered = report.buffer_ms.get();
    // The outage used up three of the four seconds; a live source does not refill it.
    assert!((500..=6000).contains(&buffered), "{buffered}");
    cancel.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn two_redundant_sources_with_complementary_losses_give_a_clean_output() {
    let a = MockSourceFactory::new("mock://a");
    let b = MockSourceFactory::new("mock://b");
    let settings = StableSettings::new(
        Duration::from_secs(4),
        Duration::from_secs(12),
        Duration::from_secs(2),
        20_000_000,
    );
    let factory = StableFactory::new(a.as_factory(), vec![b.as_factory()], settings);
    let report = factory.report();
    let cancel = CancellationToken::new();
    let (ctx, mut rx) = ctx_for("stable", &cancel);
    let task = tokio::spawn(factory.create().unwrap().run(ctx));
    while !a.is_running() || !b.is_running() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut ta = SynthTs::new(GOP, 4);
    let mut tb = SynthTs::new(GOP, 4);
    let mut out = Vec::new();
    for second in 0..16u64 {
        for f in 0..25u64 {
            let fa = ta.frames(1);
            let fb = tb.frames(1);
            // a loses every third second, b every third second shifted by one; b also drops a
            // packet now and then (dirty units).
            if second % 3 != 1 {
                a.feed(TsChunk::new_unchecked(fa.into(), std::time::Instant::now()));
            }
            if second % 3 != 2 {
                let mut fb = fb;
                if f == 10 && second % 3 == 0 && second >= 3 {
                    fb.drain(TS_PACKET_SIZE..2 * TS_PACKET_SIZE);
                }
                b.feed(TsChunk::new_unchecked(fb.into(), std::time::Instant::now()));
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        drain(&mut rx, &mut out);
    }
    drain(&mut rx, &mut out);
    assert!(out.len() > 100 * TS_PACKET_SIZE);
    assert_eq!(synth::cc_errors(&out), 0);
    let frames: Vec<u8> = out
        .as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter(|p| gammity_ts::TsPacket::new(p).pusi())
        .filter_map(|p| synth::frame_tag(p))
        .collect();
    for w in frames.windows(2) {
        assert_eq!(w[1], (w[0] + 1) % 200, "gap in the merged output");
    }
    assert_eq!(
        (report.gaps.get(), report.damaged_units.get()),
        (0, 0),
        "{frames:?}"
    );
    assert!(report.members[0].won.get() > 0 && report.members[1].won.get() > 0);
    assert_eq!(report.members[1].alignment(), Alignment::Aligned);
    // PCR never steps backwards.
    let pcrs = synth::pcrs(&out);
    assert!(pcrs.windows(2).all(|w| w[1] > w[0]));
    let _ = FRAME_90K;
    cancel.cancel();
    task.await.unwrap().unwrap();
}
