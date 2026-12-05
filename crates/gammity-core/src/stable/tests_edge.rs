//! Awkward inputs: no or misplaced PCR, changed PMTs, wraps, jumps, odd merges.

use std::time::Duration;

use gammity_ts::packet::TS_PACKET_SIZE;
use tokio::time::Instant;

use super::buffer::DelayBuffer;
use super::continuity::Continuity;
use super::cutter::{CLOCK_HZ, Cutter, MAX_UNTIMED_BYTES, Unit, discontinuity_marker};
use super::merge::{Alignment, Merger};
use super::synth::{self, FRAME_90K, PcrMode, SynthTs};

const GOP: u64 = 25;

/// Feeds `data` in chunks of 50 packets.
fn feed(cutter: &mut Cutter, data: &[u8], out: &mut Vec<Unit>) {
    for chunk in data.chunks(50 * TS_PACKET_SIZE) {
        cutter.push(chunk, Instant::now(), out);
    }
}

fn about_a_second(u: &Unit) -> bool {
    u.duration().abs_diff(CLOCK_HZ) < CLOCK_HZ / 20
}

#[test]
fn without_any_pcr_memory_stays_bounded_and_units_still_come() {
    let mut ts = SynthTs::new(GOP, 40).with_pcr(PcrMode::None);
    let cap = 2 << 20;
    let mut cutter = Cutter::new(0).with_cap(cap);
    let mut out = Vec::new();
    let mut most = 0;
    for _ in 0..60 {
        feed(&mut cutter, &ts.frames(GOP), &mut out);
        most = most.max(cutter.held_bytes());
    }
    assert!(most <= MAX_UNTIMED_BYTES + cap, "{most}");
    assert!(cutter.rate_timed() > 0);
    assert!(out.len() >= 40, "{}", out.len());
    let times: Vec<u64> = out.iter().flat_map(|u| u.times.iter().copied()).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]));
}

#[test]
fn a_pcr_on_another_pid_than_the_pmt_names_is_followed() {
    let mut ts = SynthTs::new(GOP, 40).with_pcr(PcrMode::Audio);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    feed(&mut cutter, &ts.frames(GOP * 12 + 1), &mut out);
    assert!(out.len() >= 10);
    // Once the audio PID is followed, every GOP lasts its second.
    for u in out.iter().skip(5) {
        assert!(about_a_second(u), "{}", u.duration());
        assert!(u.key.is_some());
    }
    assert!(cutter.held_bytes() < 1 << 20);
}

#[test]
fn a_sparse_pcr_still_gives_seconds() {
    let mut ts = SynthTs::new(GOP, 10).with_pcr_every(10);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    feed(&mut cutter, &ts.frames(GOP * 8 + 10), &mut out);
    for u in out.iter().skip(1) {
        assert!(about_a_second(u), "{}", u.duration());
    }
}

#[test]
fn a_pmt_with_other_pids_is_followed() {
    let mut ts = SynthTs::new(GOP, 10);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    feed(&mut cutter, &ts.frames(GOP * 5), &mut out);
    ts.change_pids(0x200, 0x201, 0x1100);
    feed(&mut cutter, &ts.frames(GOP * 6 + 1), &mut out);
    let after: Vec<&Unit> = out
        .iter()
        .filter(|u| u.key.is_some_and(|k| k > ts.pts_of(GOP * 5)))
        .collect();
    assert!(after.len() >= 4, "units after the change: {}", after.len());
    for (k, u) in after.iter().enumerate() {
        assert_eq!(u.key, Some(ts.pts_of(GOP * (6 + k as u64))));
        assert!(about_a_second(u), "{}", u.duration());
    }
}

#[test]
fn the_pcr_wrap_is_no_jump() {
    let base = (1u64 << 33) - FRAME_90K * 60;
    let mut ts = SynthTs::new(GOP, 10).with_pts_base(base);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    feed(&mut cutter, &ts.frames(GOP * 6 + 1), &mut out);
    assert_eq!(out.len(), 6);
    assert!(out.iter().all(|u| !u.jump() && about_a_second(u)));
    // The keys wrap with the PTS.
    assert!(out[5].key.unwrap() < out[0].key.unwrap());
}

#[test]
fn a_pcr_going_backwards_is_a_jump_and_time_goes_on() {
    let mut ts = SynthTs::new(GOP, 10);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    feed(&mut cutter, &ts.frames(GOP * 4), &mut out);
    ts.seek(GOP); // an encoder restart: earlier timestamps
    feed(&mut cutter, &ts.frames(GOP * 4 + 1), &mut out);
    let times: Vec<u64> = out.iter().flat_map(|u| u.times.iter().copied()).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]));
    let jumps: usize = out.iter().map(|u| u.jumps.len()).sum();
    assert_eq!(jumps, 1);
    let total = times.last().unwrap() - times.first().unwrap();
    assert!(total < 9 * CLOCK_HZ, "the clock went on, not back: {total}");
}

#[test]
fn a_flagged_pcr_is_a_jump_at_that_packet() {
    let mut ts = SynthTs::new(GOP, 10);
    let mut cutter = Cutter::new(0);
    let mut out = Vec::new();
    feed(&mut cutter, &ts.frames(GOP * 3 + 10), &mut out);
    ts.seek(GOP * 40 + 10);
    ts.flag_next_pcr();
    feed(&mut cutter, &ts.frames(GOP * 3), &mut out);
    let unit = out.iter().find(|u| u.jump()).expect("a unit with the jump");
    let at = unit.jumps[0];
    let packet = gammity_ts::TsPacket::new(unit.data[at * 188..at * 188 + 188].try_into().unwrap());
    assert!(packet.pcr().is_some() && packet.discontinuity());
}

#[test]
fn a_marked_discontinuity_jumps_at_the_segment_start_and_the_output_stays_clean() {
    let mut ts = SynthTs::new(GOP, 10);
    let mut cutter = Cutter::new(0).streaming();
    let mut out = Vec::new();
    let mut data = ts.frames(GOP * 4);
    // A segment is lost: the driver marks the next one.
    ts.seek(GOP * 5);
    let after = data.len() / TS_PACKET_SIZE;
    data.extend_from_slice(&discontinuity_marker());
    data.extend_from_slice(&ts.frames(GOP * 4));
    feed(&mut cutter, &data, &mut out);
    let positions: Vec<usize> = {
        let mut seen = 0;
        let mut p = Vec::new();
        for u in &out {
            p.extend(u.jumps.iter().map(|j| seen + j));
            seen += u.packets();
        }
        p
    };
    assert_eq!(
        positions,
        vec![after],
        "the jump is the first packet after the marker"
    );
    // Through a buffer and the continuity stage: counters and PCR continue.
    let mut buffer = DelayBuffer::new(
        Duration::from_millis(100),
        Duration::from_secs(60),
        64 << 20,
    );
    for u in out {
        buffer.push(u, false);
    }
    let mut c = Continuity::new();
    let mut played = Vec::new();
    let mut now = Instant::now();
    for _ in 0..1000 {
        buffer.play(now, |b, d| {
            c.boundary(b);
            let mut d = d.to_vec();
            c.process(&mut d);
            played.extend_from_slice(&d);
        });
        now += Duration::from_millis(20);
    }
    assert!(played.len() > 100 * TS_PACKET_SIZE);
    assert_eq!(synth::cc_errors(&played), 0);
    let pcrs = synth::pcrs(&played);
    for w in pcrs.windows(2) {
        let step = w[1].wrapping_sub(w[0]);
        assert!(step > 0 && step < CLOCK_HZ / 2, "PCR step {step}");
    }
}

fn units(ts: &mut SynthTs, seconds: u64, source: usize) -> Vec<Unit> {
    let mut cutter = Cutter::new(source);
    let mut out = Vec::new();
    cutter.push(&ts.frames(GOP * seconds + 1), Instant::now(), &mut out);
    out
}

#[tokio::test(start_paused = true)]
async fn merge_keys_survive_the_pts_wrap() {
    let base = (1u64 << 33) - FRAME_90K * GOP * 3;
    let a = units(&mut SynthTs::new(GOP, 4).with_pts_base(base), 8, 0);
    let b = units(&mut SynthTs::new(GOP, 4).with_pts_base(base), 8, 1);
    let mut merger = Merger::new(2, Duration::from_secs(2), Duration::from_secs(20));
    let mut out = Vec::new();
    for (k, (ua, ub)) in a.into_iter().zip(b).enumerate() {
        // a loses the GOPs right after the wrap.
        if k != 3 && k != 4 {
            merger.push(ua);
        }
        merger.push(ub);
        merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
    }
    assert_eq!(out.len(), 8);
    assert!(out.iter().all(|d| !d.jump));
    assert_eq!(out[3].unit.source, 1);
    assert_eq!(out[4].unit.source, 1);
    assert_eq!(merger.counters().gaps, 0);
}

#[tokio::test(start_paused = true)]
async fn sources_with_different_gop_sizes_merge_without_gaps() {
    let a = units(&mut SynthTs::new(GOP, 4), 12, 0);
    let b = units(&mut SynthTs::new(GOP * 2, 4), 12, 1);
    let mut merger = Merger::new(2, Duration::from_secs(2), Duration::from_secs(20));
    let mut out = Vec::new();
    let mut b = b.into_iter();
    for (k, ua) in a.into_iter().enumerate() {
        // b (two-second GOPs) is complete first now and then.
        if k % 2 == 0
            && let Some(mut ub) = b.next()
        {
            ub.arrived = Instant::now() - Duration::from_millis(10);
            merger.push(ub);
        }
        merger.push(ua);
        merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
    }
    tokio::time::advance(Duration::from_secs(3)).await;
    merger.poll(Instant::now(), Duration::from_secs(10), &mut out);
    // Continuous: every unit starts where the previous one ended.
    for w in out.windows(2) {
        assert_eq!(w[1].unit.key, w[0].unit.next_key, "chain broken");
    }
    assert!(out.iter().all(|d| !d.jump));
    assert!(merger.member(1).won > 0);
    assert_ne!(merger.member(1).alignment, Alignment::Unaligned);
}

#[tokio::test(start_paused = true)]
async fn a_permanently_lagging_source_neither_delays_nor_fills_the_merge() {
    let a = units(&mut SynthTs::new(GOP, 4), 20, 0);
    let b = units(&mut SynthTs::new(GOP, 4), 20, 1);
    let mut merger =
        Merger::new(2, Duration::from_secs(2), Duration::from_secs(20)).with_budget(400_000);
    let mut out = Vec::new();
    let mut late: std::collections::VecDeque<Unit> = std::collections::VecDeque::new();
    for (ua, ub) in a.into_iter().zip(b) {
        let now = Instant::now();
        let mut ua = ua;
        ua.arrived = now;
        merger.push(ua);
        let mut ub = ub;
        ub.arrived = now;
        late.push_back(ub);
        // b delivers each GOP three seconds late.
        if late.len() > 3
            && let Some(mut old) = late.pop_front()
        {
            old.arrived = now;
            merger.push(old);
        }
        let before = out.len();
        merger.poll(now, Duration::from_secs(10), &mut out);
        assert_eq!(out.len(), before + 1, "a perfect GOP of a is taken at once");
        assert!(merger.held_bytes() <= 400_000);
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    assert!(out.iter().all(|d| d.unit.source == 0));
    assert_eq!(merger.counters().gaps, 0);
}

/// Keys of the units that start a unit, with whether they are on the PCR grid.
fn starts(units: &[Unit]) -> Vec<(u64, bool)> {
    units
        .iter()
        .filter(|u| u.unit_start)
        .filter_map(|u| Some((u.key?, u.clock_key)))
        .collect()
}

#[test]
fn radio_is_cut_on_a_grid_of_the_pcr_wherever_the_receiver_started() {
    use super::cutter::GRID_90K;
    let mut ts = SynthTs::new(GOP, 1).audio_only();
    let data = ts.frames(400);
    // One receiver from the start, one that joined 37 frames (and a few packets) in.
    let mut a = Cutter::new(0).streaming();
    let mut b = Cutter::new(0).streaming();
    let (mut ua, mut ub) = (Vec::new(), Vec::new());
    feed(&mut a, &data, &mut ua);
    let late = (37 * 2 + 3) * TS_PACKET_SIZE;
    feed(&mut b, &data[late..], &mut ub);
    assert!(a.clock_keyed() && b.clock_keyed());
    let (ka, kb) = (starts(&ua), starts(&ub));
    assert!(ka.len() >= 30, "{}", ka.len());
    assert!(ka.iter().all(|&(_, clock)| clock));
    // Every key is the first PCR (one per frame) at or after a multiple of half a second.
    for &(key, _) in &ka {
        assert!(
            key % GRID_90K < FRAME_90K,
            "{key} is not the first PCR of its half second"
        );
    }
    // The late receiver cuts at the same packets from its first cut on.
    let first = kb[0].0;
    let from = ka.iter().position(|k| k.0 == first).unwrap();
    assert_eq!(ka[from..from + 20], kb[..20]);
}

#[test]
fn scrambled_video_is_cut_on_the_pcr_grid_and_clear_video_on_keyframes() {
    // Passed on scrambled for 200 frames, then in the clear.
    let mut scrambled = SynthTs::new(GOP, 3).scrambled();
    let mut clear = SynthTs::new(GOP, 3);
    let mut cutter = Cutter::new(0).streaming();
    let mut out = Vec::new();
    feed(&mut cutter, &scrambled.frames(200), &mut out);
    assert!(cutter.video_scrambled() && cutter.clock_keyed());
    let grid = starts(&out);
    assert!(grid.len() >= 14, "{grid:?}");
    assert!(grid.iter().all(|&(_, clock)| clock));
    out.clear();
    clear.seek(200);
    feed(&mut cutter, &clear.frames(200), &mut out);
    assert!(!cutter.video_scrambled() && !cutter.clock_keyed());
    // After the switch (32 clear video packets) the units start at keyframes again.
    let keys = starts(&out);
    let video: Vec<u64> = keys.iter().filter(|k| !k.1).map(|k| k.0).collect();
    assert!(video.len() >= 6, "{keys:?}");
    assert!(
        video
            .iter()
            .all(|&k| (k - 900_000).is_multiple_of(GOP * FRAME_90K))
    );
}
