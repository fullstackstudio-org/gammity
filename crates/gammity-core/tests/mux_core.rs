//! Acceptance tests of the multiplexer core (task 6.2c) on a fake clock.
//!
//! Synthetic SPTS sources run on their own encoder clock (with drift), are delivered in chunks
//! of 7 packets with arrival jitter, and are pushed into a [`MuxCore`] that is polled every
//! 5 ms, as the mux task will do. The output is then checked packet by packet.
//!
//! Set `GAMMITY_MUX_TS_OUT=<file>` to also write the output of the five-service scenario for
//! TSDuck (`tsp -I file <file> -P pcrverify ...`).

use std::collections::{HashMap, VecDeque};

use gammity_core::mux::{
    MuxCore, MuxPidMode, MuxPidSpec, MuxServiceSpec, MuxSiSpec, MuxSpec, MuxView, ServiceState,
    SiSource, TICKS_PER_SECOND, Ticks,
};
use gammity_ts::packet::{PID_NULL, TS_PACKET_SIZE};
use gammity_ts::pcr::PCR_WRAP;
use gammity_ts::{Pat, PatEntry, Pcr, Pmt, PmtStream, SectionPacketizer, TsPacket};
use proptest::prelude::*;

const S: Ticks = TICKS_PER_SECOND;
const MS: Ticks = S / 1000;
const VIDEO: u16 = 0x100;
const AUDIO: u16 = 0x101;
const PMT_PID: u16 = 0x1000;
/// 500 ns in 27 MHz ticks.
const PCR_TOLERANCE: f64 = 13.5;

// ---------------------------------------------------------------------------------------
// Synthetic sources

fn psi_packets(program: u16, pcr_pid: u16, streams: &[(u16, u8)]) -> Vec<[u8; TS_PACKET_SIZE]> {
    let pat = Pat::new(
        1,
        0,
        vec![PatEntry {
            program_number: program,
            pid: PMT_PID,
        }],
    );
    let pmt = Pmt {
        program_number: program,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid,
        program_descriptors: Vec::new(),
        streams: streams
            .iter()
            .map(|&(pid, stream_type)| PmtStream {
                stream_type,
                pid,
                descriptors: Vec::new(),
            })
            .collect(),
    };
    let mut out = Vec::new();
    for (pid, section) in [
        (0u16, pat.to_section().expect("pat")),
        (PMT_PID, pmt.to_section().expect("pmt")),
    ] {
        SectionPacketizer::new(pid)
            .expect("pid")
            .packetize(&section, 0, &mut out);
    }
    out.as_chunks::<TS_PACKET_SIZE>().0.to_vec()
}

/// A CBR SPTS (video with PCR, audio, PAT/PMT) on its own encoder clock.
struct Source {
    /// Encoder bitrate.
    rate: u64,
    drift_ppm: f64,
    /// Encoder time (27 MHz) of packet 0.
    pcr_base: u64,
    /// Local time of packet 0.
    start: Ticks,
    n: u64,
    ccs: HashMap<u16, u8>,
    psi: Vec<[u8; TS_PACKET_SIZE]>,
    pcr_every: u64,
    psi_every: u64,
    with_pcr: bool,
    jitter: Ticks,
    rng: u64,
    last_arrival: Ticks,
    /// From packet `n` on, the encoder time jumps by this many ticks.
    jump: Option<(u64, i64)>,
    /// Delivery gap `[from, until)` in local time: `live` drops the packets of the gap, a
    /// paused source sends them after it.
    stall: Option<(Ticks, Ticks, bool)>,
    /// Encoder PCRs sent, in order.
    pcrs: Vec<u64>,
}

impl Source {
    fn new(rate: u64, drift_ppm: f64, seed: u64) -> Self {
        let packets_per_second = rate / 1504;
        Self {
            rate,
            drift_ppm,
            pcr_base: 1_000_000 + seed * 977_777_777,
            start: 0,
            n: 0,
            ccs: HashMap::new(),
            psi: psi_packets(1, VIDEO, &[(VIDEO, 0x1B), (AUDIO, 0x0F)]),
            pcr_every: (packets_per_second / 25).max(3),
            psi_every: (packets_per_second / 10).max(10),
            with_pcr: true,
            jitter: 5 * MS,
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            last_arrival: 0,
            jump: None,
            stall: None,
            pcrs: Vec::new(),
        }
    }

    fn rand(&mut self, max: Ticks) -> Ticks {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        if max == 0 { 0 } else { self.rng % max }
    }

    fn encoder_ticks(&self, n: u64) -> u64 {
        (u128::from(n) * 1504 * u128::from(S) / u128::from(self.rate)) as u64
    }

    fn local_time(&self, n: u64) -> Ticks {
        self.start + (self.encoder_ticks(n) as f64 / (1.0 + self.drift_ppm * 1e-6)) as u64
    }

    fn cc(&mut self, pid: u16) -> u8 {
        let c = self.ccs.entry(pid).or_insert(15);
        *c = (*c + 1) & 0x0F;
        *c
    }

    fn packet(&mut self, n: u64) -> [u8; TS_PACKET_SIZE] {
        let phase = n % self.psi_every;
        if phase < self.psi.len() as u64 {
            let mut p = self.psi[phase as usize];
            let pid = TsPacket::new(&p).pid();
            p[3] = (p[3] & 0xF0) | self.cc(pid);
            return p;
        }
        let mut p = [0xABu8; TS_PACKET_SIZE];
        p[0] = 0x47;
        if self.with_pcr && n % self.pcr_every == 2 {
            let mut enc = self.pcr_base + self.encoder_ticks(n);
            if let Some((at, by)) = self.jump
                && n >= at
            {
                enc = enc.wrapping_add_signed(by);
            }
            self.pcrs.push(enc);
            p[1] = (VIDEO >> 8) as u8;
            p[2] = VIDEO as u8;
            p[3] = 0x30 | self.cc(VIDEO);
            p[4] = 7;
            p[5] = 0x10;
            p[6..12].copy_from_slice(&Pcr::from_27mhz(enc).to_bytes());
            return p;
        }
        let pid = if n.is_multiple_of(5) { AUDIO } else { VIDEO };
        p[1] = (pid >> 8) as u8;
        p[2] = pid as u8;
        p[3] = 0x10 | self.cc(pid);
        p
    }

    /// The next chunk of 7 packets and its arrival time.
    fn next_chunk(&mut self) -> (Ticks, Vec<u8>) {
        loop {
            let mut data = Vec::with_capacity(7 * TS_PACKET_SIZE);
            let mut sent = self.local_time(self.n + 6);
            for _ in 0..7 {
                let n = self.n;
                self.n += 1;
                let p = self.packet(n);
                data.extend_from_slice(&p);
            }
            if let Some((from, until, live)) = self.stall
                && sent >= from
            {
                if live && sent < until {
                    continue;
                }
                if !live {
                    sent += until - from;
                }
            }
            let jitter = self.rand(self.jitter);
            let arrival = (sent + jitter).max(self.last_arrival);
            self.last_arrival = arrival;
            return (arrival, data);
        }
    }
}

// ---------------------------------------------------------------------------------------
// A small SI source: PAT and PMTs every 100 ms (6.2d builds the real one).

#[derive(Debug, Default)]
struct TestSi {
    packets: Vec<[u8; TS_PACKET_SIZE]>,
    queue: VecDeque<[u8; TS_PACKET_SIZE]>,
    next: Ticks,
    ccs: HashMap<u16, u8>,
    /// Bumped on every update, so receivers take the new tables.
    version: u8,
}

impl SiSource for TestSi {
    fn update(&mut self, view: &MuxView<'_>, _now: Ticks) {
        self.version = (self.version + 1) & 0x1F;
        let mut entries = Vec::new();
        let mut out = Vec::new();
        for s in &view.services {
            if let (Some(pid), Some(pmt)) = (s.pmt_pid, s.pmt) {
                entries.push(PatEntry {
                    program_number: s.spec.service_id,
                    pid,
                });
                let mut pmt = pmt.clone();
                pmt.version = self.version;
                SectionPacketizer::new(pid).expect("pid").packetize(
                    &pmt.to_section().expect("pmt"),
                    0,
                    &mut out,
                );
            }
        }
        let mut pat = Vec::new();
        let section = Pat::new(view.spec.tsid, self.version, entries)
            .to_section()
            .expect("pat");
        SectionPacketizer::new(0)
            .expect("pid")
            .packetize(&section, 0, &mut pat);
        pat.extend_from_slice(&out);
        self.packets = pat.as_chunks::<TS_PACKET_SIZE>().0.to_vec();
    }

    fn next_packet(&mut self, now: Ticks, packet: &mut [u8; TS_PACKET_SIZE]) -> bool {
        if self.queue.is_empty() && now >= self.next {
            self.queue.extend(self.packets.iter().copied());
            self.next = now + 100 * MS;
        }
        let Some(mut p) = self.queue.pop_front() else {
            return false;
        };
        let pid = TsPacket::new(&p).pid();
        let cc = self.ccs.entry(pid).or_insert(0);
        p[3] = (p[3] & 0xF0) | *cc;
        *cc = (*cc + 1) & 0x0F;
        *packet = p;
        true
    }
}

// ---------------------------------------------------------------------------------------
// Driver and analysis

fn spec(bitrate: u64, services: &[u16]) -> MuxSpec {
    MuxSpec {
        ca: None,
        id: "mux-test".into(),
        tsid: 1001,
        onid: 8720,
        bitrate_bps: bitrate,
        delay: std::time::Duration::from_millis(250),
        pids: MuxPidSpec::default(),
        services: services
            .iter()
            .map(|&id| MuxServiceSpec::new(id, format!("stream-{id}")))
            .collect(),
        si: MuxSiSpec::default(),
    }
}

struct Feed {
    service_id: u16,
    source: Source,
    next: (Ticks, Vec<u8>),
    active: bool,
}

struct Sim {
    core: MuxCore,
    feeds: Vec<Feed>,
    now: Ticks,
    out: Vec<u8>,
}

impl Sim {
    fn new(spec: MuxSpec) -> Self {
        Self {
            core: MuxCore::new(spec, 0).with_si(Box::new(TestSi::default())),
            feeds: Vec::new(),
            now: 0,
            out: Vec::new(),
        }
    }

    fn add(&mut self, service_id: u16, mut source: Source) {
        source.start = self.now;
        source.last_arrival = self.now;
        let next = source.next_chunk();
        self.feeds.push(Feed {
            service_id,
            source,
            next,
            active: true,
        });
    }

    fn run_until(&mut self, end: Ticks) {
        while self.now < end {
            self.now += 5 * MS;
            for f in &mut self.feeds {
                while f.active && f.next.0 <= self.now {
                    let (arrival, data) = std::mem::take(&mut f.next);
                    self.core.push(f.service_id, &data, arrival);
                    f.next = f.source.next_chunk();
                }
            }
            self.core.poll(self.now, &mut self.out);
        }
    }

    fn feed(&mut self, service_id: u16) -> &mut Feed {
        self.feeds
            .iter_mut()
            .find(|f| f.service_id == service_id)
            .expect("feed")
    }
}

#[derive(Debug, Default)]
struct PidInfo {
    packets: u64,
    last_cc: Option<u8>,
    cc_errors: u64,
    /// `(slot index, pcr, discontinuity)`.
    pcrs: Vec<(u64, u64, bool)>,
}

fn analyze(out: &[u8], first_slot: u64) -> HashMap<u16, PidInfo> {
    let mut pids: HashMap<u16, PidInfo> = HashMap::new();
    for (i, raw) in out.as_chunks::<TS_PACKET_SIZE>().0.iter().enumerate() {
        let p = TsPacket::new(raw);
        assert!(p.has_sync(), "lost sync at packet {i}");
        let info = pids.entry(p.pid()).or_default();
        info.packets += 1;
        if let Some(pcr) = p.pcr() {
            info.pcrs
                .push((first_slot + i as u64, pcr.to_27mhz(), p.discontinuity()));
        }
        if p.pid() != PID_NULL && p.has_payload() {
            if let Some(last) = info.last_cc
                && p.cc() != (last + 1) & 0x0F
            {
                info.cc_errors += 1;
            }
            info.last_cc = Some(p.cc());
        }
    }
    pids
}

/// Worst deviation (ticks) of the PCRs from a straight line against the byte position,
/// per segment between discontinuities.
fn pcr_error(pcrs: &[(u64, u64, bool)], bitrate: u64) -> f64 {
    let mut worst = 0.0f64;
    let mut seg: Vec<(f64, f64)> = Vec::new();
    let mut flush = |seg: &mut Vec<(f64, f64)>| {
        if seg.len() >= 3 {
            let n = seg.len() as f64;
            let mx = seg.iter().map(|p| p.0).sum::<f64>() / n;
            let my = seg.iter().map(|p| p.1).sum::<f64>() / n;
            let sxx: f64 = seg.iter().map(|p| (p.0 - mx).powi(2)).sum();
            let sxy: f64 = seg.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
            let slope = sxy / sxx;
            for p in seg.iter() {
                let r = p.1 - (my + slope * (p.0 - mx));
                worst = worst.max(r.abs());
            }
        }
        seg.clear();
    };
    let mut base: Option<(u64, u64)> = None;
    for &(k, pcr, disc) in pcrs {
        if disc {
            flush(&mut seg);
            base = None;
        }
        let (k0, p0) = *base.get_or_insert((k, pcr));
        // Byte position as time (seconds) and PCR unwrapped against the first of the segment.
        let x = (k - k0) as f64 * 1504.0 / bitrate as f64;
        let y = ((pcr + PCR_WRAP - p0) % PCR_WRAP) as f64;
        seg.push((x, y));
    }
    flush(&mut seg);
    worst
}

fn output_pid(core: &MuxCore, service_id: u16, offset: u16) -> u16 {
    core.block_of(service_id).expect("block").base + offset
}

// ---------------------------------------------------------------------------------------
// Tests

const BITRATE: u64 = 20_000_000;

fn five_services(seconds: u64) -> Sim {
    let ids = [101u16, 102, 103, 104, 105];
    let mut sim = Sim::new(spec(BITRATE, &ids));
    let drifts = [-20.0, -10.0, 0.0, 10.0, 20.0];
    for (i, (&id, &d)) in ids.iter().zip(&drifts).enumerate() {
        sim.add(
            id,
            Source::new(2_500_000 + i as u64 * 100_000, d, i as u64 + 1),
        );
    }
    sim.run_until(seconds * S);
    sim
}

#[test]
fn five_drifting_jittery_services_give_exact_cbr_accurate_pcr_and_no_cc_errors() {
    let sim = five_services(60);
    let core = &sim.core;
    // Exact bitrate: one packet per slot, as many slots as the grid has up to `now`.
    let packets = sim.out.len() / TS_PACKET_SIZE;
    assert_eq!(sim.out.len() % TS_PACKET_SIZE, 0);
    let grid = gammity_core::mux::SlotGrid::new(0, BITRATE);
    assert_eq!(packets as u64, grid.first_slot_at(sim.now + 1));
    assert_eq!(
        core.stats()
            .slot_skips
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    if let Ok(path) = std::env::var("GAMMITY_MUX_TS_OUT") {
        std::fs::write(&path, &sim.out).expect("write TS");
    }

    let pids = analyze(&sim.out, 0);
    for (pid, info) in &pids {
        assert_eq!(info.cc_errors, 0, "CC errors on PID {pid:#06x}");
    }
    for f in &sim.feeds {
        let id = f.service_id;
        let pcr_pid = output_pid(core, id, 1);
        let info = pids.get(&pcr_pid).expect("PCR PID on air");
        // Every source PCR made it out, none flagged.
        let sent: Vec<u64> = info.pcrs.iter().map(|p| p.1).collect();
        assert!(
            info.pcrs.iter().all(|p| !p.2),
            "unexpected discontinuity on {id}"
        );
        let n = sent.len();
        assert!(
            n + 20 >= f.source.pcrs.len() && n > 1400,
            "service {id}: {n} PCRs"
        );
        // The PCR values are the source's, plus at most the wait for a free slot.
        for (out, src) in sent.iter().zip(&f.source.pcrs) {
            let diff = (out + PCR_WRAP - src) % PCR_WRAP;
            assert!(diff < 2 * MS, "service {id}: PCR moved by {diff} ticks");
        }
        // Accurate against the byte position.
        let err = pcr_error(&info.pcrs, BITRATE);
        assert!(err < PCR_TOLERANCE, "service {id}: PCR error {err} ticks");
        // Queues do not grow: the last PCR waited about `delay`.
        let st = core.stats().service(id).expect("stats");
        let q = st.queue_time_us.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            (240_000..275_000).contains(&q),
            "service {id}: queue time {q} us"
        );
        assert_eq!(st.state(), ServiceState::Running);
        assert_eq!(
            st.clock_resync.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(
            st.overflow_dropped
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }
    // The services' blocks follow config order from 0x100.
    let bases: Vec<u16> = sim
        .feeds
        .iter()
        .map(|f| output_pid(core, f.service_id, 0))
        .collect();
    assert_eq!(bases, vec![0x100, 0x110, 0x120, 0x130, 0x140]);
}

#[test]
fn pcr_jump_gives_one_discontinuity_and_one_resync() {
    let mut sim = Sim::new(spec(BITRATE, &[101, 102]));
    let mut jumping = Source::new(3_000_000, 5.0, 1);
    jumping.jump = Some((jumping.rate / 1504 * 10, 270_000_000));
    sim.add(101, jumping);
    sim.add(102, Source::new(3_000_000, -5.0, 2));
    sim.run_until(20 * S);
    let pids = analyze(&sim.out, 0);
    let jump_pid = output_pid(&sim.core, 101, 1);
    let calm_pid = output_pid(&sim.core, 102, 1);
    let flagged = |pid: u16| pids[&pid].pcrs.iter().filter(|p| p.2).count();
    assert_eq!(flagged(jump_pid), 1);
    assert_eq!(flagged(calm_pid), 0);
    let st = sim.core.stats().service(101).expect("stats");
    assert_eq!(
        st.clock_resync.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    for (pid, info) in &pids {
        assert_eq!(info.cc_errors, 0, "CC errors on {pid:#06x}");
    }
    assert!(pcr_error(&pids[&jump_pid].pcrs, BITRATE) < PCR_TOLERANCE);
}

#[test]
fn adding_and_removing_a_service_leaves_the_others_alone() {
    let mut sim = Sim::new(spec(BITRATE, &[101, 102, 103]));
    for (i, id) in [101u16, 102, 103].into_iter().enumerate() {
        sim.add(id, Source::new(2_000_000, 3.0 * i as f64, i as u64 + 1));
    }
    sim.run_until(5 * S);
    let before: Vec<_> = [101u16, 102, 103]
        .iter()
        .map(|&id| (sim.core.block_of(id), sim.core.pids_of(id)))
        .collect();

    // Remove 102, add 104 (it takes the lowest free block: the one 102 had).
    sim.core
        .apply(spec(BITRATE, &[101, 103, 104]))
        .expect("live");
    sim.feed(102).active = false;
    sim.add(104, Source::new(2_000_000, 7.0, 9));
    sim.run_until(10 * S);
    assert_eq!(sim.core.block_of(104), before[1].0);
    // Add 102 back at the end: a new block.
    sim.core
        .apply(spec(BITRATE, &[101, 103, 104, 102]))
        .expect("live");
    sim.feeds.retain(|f| f.service_id != 102);
    sim.add(102, Source::new(2_000_000, 1.0, 2));
    sim.run_until(15 * S);

    for (i, id) in [(0usize, 101u16), (2, 103)] {
        assert_eq!(
            (sim.core.block_of(id), sim.core.pids_of(id)),
            before[i],
            "service {id} moved"
        );
    }
    assert_eq!(sim.core.block_of(102).map(|b| b.base), Some(0x130));
    let pids = analyze(&sim.out, 0);
    for id in [101u16, 103] {
        for off in [1u16, 2] {
            let pid = output_pid(&sim.core, id, off);
            let info = &pids[&pid];
            assert_eq!(info.cc_errors, 0, "CC errors on {pid:#06x}");
            assert!(
                info.pcrs.iter().all(|p| !p.2),
                "discontinuity on {pid:#06x}"
            );
        }
    }
    // The reused block continues its counters: no CC error where 104 took over from 102.
    for off in [1u16, 2] {
        let pid = output_pid(&sim.core, 104, off);
        assert_eq!(pids[&pid].cc_errors, 0, "CC errors on reused {pid:#06x}");
    }
    // And its PCR PID tells receivers the time base changed, once.
    let reused = output_pid(&sim.core, 104, 1);
    assert_eq!(pids[&reused].pcrs.iter().filter(|p| p.2).count(), 1);
}

#[test]
fn overload_drops_packets_but_never_moves_the_grid() {
    let bitrate = 5_000_000;
    let mut sim = Sim::new(spec(bitrate, &[101, 102, 103]));
    for (i, id) in [101u16, 102, 103].into_iter().enumerate() {
        sim.add(id, Source::new(2_500_000, 0.0, i as u64 + 1));
    }
    sim.run_until(10 * S);
    let grid = gammity_core::mux::SlotGrid::new(0, bitrate);
    assert_eq!(
        (sim.out.len() / TS_PACKET_SIZE) as u64,
        grid.first_slot_at(sim.now + 1)
    );
    let dropped: u64 = [101u16, 102, 103]
        .iter()
        .map(|&id| {
            let st = sim.core.stats().service(id).expect("stats");
            assert_eq!(st.state(), ServiceState::Overflow);
            st.overflow_dropped
                .load(std::sync::atomic::Ordering::Relaxed)
        })
        .sum();
    assert!(dropped > 10_000, "dropped {dropped}");
    // No nulls under overload (after the start-up delay), and the queues stay bounded.
    let half = sim.out.len() / TS_PACKET_SIZE / 2 * TS_PACKET_SIZE;
    let pids = analyze(&sim.out[half..], 0);
    assert!(pids.get(&PID_NULL).map_or(0, |i| i.packets) < 100);
    for id in [101u16, 102, 103] {
        let st = sim.core.stats().service(id).expect("stats");
        let q = st.queue_packets.load(std::sync::atomic::Ordering::Relaxed);
        assert!(q < 2 * 5_000_000 / 1504, "queue of {id}: {q}");
    }
}

#[test]
fn input_stalls() {
    let mut sim = Sim::new(spec(BITRATE, &[101, 102, 103]));
    let mut live = Source::new(2_000_000, 0.0, 1);
    live.stall = Some((5 * S, 8 * S, true));
    let mut paused = Source::new(2_000_000, 0.0, 2);
    paused.stall = Some((5 * S, 8 * S, false));
    sim.add(101, live);
    sim.add(102, paused);
    sim.add(103, Source::new(2_000_000, 0.0, 3));
    sim.run_until(7 * S);
    let state = |sim: &Sim, id: u16| sim.core.stats().service(id).expect("stats").state();
    assert_eq!(state(&sim, 101), ServiceState::Waiting);
    assert_eq!(state(&sim, 102), ServiceState::Waiting);
    assert_eq!(state(&sim, 103), ServiceState::Running);
    sim.run_until(15 * S);
    for id in [101, 102, 103] {
        assert_eq!(state(&sim, id), ServiceState::Running, "service {id}");
    }
    let resyncs = |id: u16| {
        sim.core
            .stats()
            .service(id)
            .expect("stats")
            .clock_resync
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    // A live source lost packets but its clock went on: the model holds. A paused source's
    // clock stood still: one re-anchor.
    assert_eq!(resyncs(101), 0);
    assert_eq!(resyncs(102), 1);
    assert_eq!(resyncs(103), 0);
    let pids = analyze(&sim.out, 0);
    let steady = output_pid(&sim.core, 103, 1);
    assert_eq!(pids[&steady].cc_errors, 0);
    assert!(pcr_error(&pids[&steady].pcrs, BITRATE) < PCR_TOLERANCE);
    for id in [101u16, 102] {
        assert!(pcr_error(&pids[&output_pid(&sim.core, id, 1)].pcrs, BITRATE) < PCR_TOLERANCE);
    }
}

#[test]
fn service_without_pcr_goes_by_arrival() {
    let mut sim = Sim::new(spec(BITRATE, &[101]));
    let mut src = Source::new(1_000_000, 0.0, 1);
    src.with_pcr = false;
    src.psi = psi_packets(1, PID_NULL, &[(VIDEO, 0x1B), (AUDIO, 0x0F)]);
    sim.add(101, src);
    sim.run_until(3 * S);
    let st = sim.core.stats().service(101).expect("stats");
    assert_eq!(st.state(), ServiceState::Running);
    let out = st.packets_out.load(std::sync::atomic::Ordering::Relaxed);
    // About 2.75 s of a 1 Mbit/s stream (minus PSI and the 250 ms delay).
    assert!(out > 1600, "sent {out}");
}

#[test]
fn restart_carries_pids_and_counters_and_flags_the_new_time_base() {
    let mut sim = Sim::new(spec(BITRATE, &[101, 102]));
    sim.add(101, Source::new(2_000_000, 0.0, 1));
    sim.add(102, Source::new(2_000_000, 0.0, 2));
    sim.run_until(4 * S);
    let carry = sim.core.suspend();
    let blocks = (sim.core.block_of(101), sim.core.block_of(102));
    let mut faster = spec(BITRATE * 2, &[101, 102]);
    faster.delay = std::time::Duration::from_millis(250);
    assert!(sim.core.apply(faster.clone()).is_err());
    sim.core = MuxCore::resume(faster, sim.now, &carry).with_si(Box::new(TestSi::default()));
    let first_slot = sim.out.len() / TS_PACKET_SIZE;
    sim.run_until(8 * S);
    assert_eq!((sim.core.block_of(101), sim.core.block_of(102)), blocks);
    let pids = analyze(&sim.out, 0);
    for id in [101u16, 102] {
        for off in [1u16, 2] {
            let pid = output_pid(&sim.core, id, off);
            assert_eq!(pids[&pid].cc_errors, 0, "CC errors on {pid:#06x}");
        }
        let pcr = &pids[&output_pid(&sim.core, id, 1)].pcrs;
        let flagged: Vec<_> = pcr.iter().filter(|p| p.2).collect();
        assert_eq!(flagged.len(), 1);
        assert!(flagged[0].0 >= first_slot as u64);
    }
}

#[test]
fn preserve_mode_refuses_the_later_service_on_a_clash() {
    let mut s = spec(BITRATE, &[101, 102]);
    s.pids.mode = MuxPidMode::Preserve;
    let mut sim = Sim::new(s);
    sim.add(101, Source::new(2_000_000, 0.0, 1));
    sim.run_until(S);
    sim.add(102, Source::new(2_000_000, 0.0, 2));
    sim.run_until(3 * S);
    let state = |id: u16| sim.core.stats().service(id).expect("stats").state();
    assert_eq!(state(101), ServiceState::Running);
    assert_eq!(state(102), ServiceState::PidConflict);
    assert_eq!(sim.core.owners().owner(VIDEO), Some(101));
    // Once the first one leaves, the second may go on air.
    let mut s = spec(BITRATE, &[102]);
    s.pids.mode = MuxPidMode::Preserve;
    sim.core.apply(s).expect("live");
    sim.feed(101).active = false;
    sim.run_until(4 * S);
    assert_eq!(
        sim.core.stats().service(102).expect("stats").state(),
        ServiceState::Running
    );
}

// ---------------------------------------------------------------------------------------
// PID collision freedom across reloads

#[derive(Debug, Clone)]
struct ProgramShape {
    /// Stream types of the elementary streams.
    streams: Vec<u8>,
    /// First input PID.
    first_pid: u16,
    dedicated_pcr: bool,
}

fn shape() -> impl Strategy<Value = ProgramShape> {
    (
        proptest::collection::vec(
            prop_oneof![Just(0x1Bu8), Just(0x0F), Just(0x06), Just(0x05)],
            1..12,
        ),
        0x20u16..0x1E00,
        any::<bool>(),
    )
        .prop_map(|(streams, first_pid, dedicated_pcr)| ProgramShape {
            streams,
            first_pid,
            dedicated_pcr,
        })
}

fn psi_chunk(shape: &ProgramShape) -> Vec<u8> {
    let streams: Vec<(u16, u8)> = shape
        .streams
        .iter()
        .enumerate()
        .map(|(i, &t)| (shape.first_pid + i as u16, t))
        .collect();
    let pcr = if shape.dedicated_pcr {
        0x1F80
    } else {
        shape.first_pid
    };
    psi_packets(1, pcr, &streams).concat()
}

fn config_step() -> impl Strategy<Value = Vec<(u16, Option<u16>, ProgramShape)>> {
    proptest::collection::vec(
        (
            1u16..40,
            prop_oneof![
                3 => Just(None),
                1 => (0x20u16..0x1E00).prop_map(Some),
            ],
            shape(),
        ),
        1..12,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn no_two_services_ever_share_an_output_pid(steps in proptest::collection::vec(config_step(), 1..6)) {
        let mut core = MuxCore::new(spec(BITRATE, &[]), 0);
        let mut now = 0;
        let mut kept: HashMap<u16, (Option<u16>, Option<gammity_core::mux::PidBlock>)> = HashMap::new();
        for step in steps {
            // Unique service ids; explicit bases that do not overlap (the validator's rule).
            let mut services: Vec<MuxServiceSpec> = Vec::new();
            let mut shapes = HashMap::new();
            let mut explicit: Vec<u16> = Vec::new();
            for (id, base, shape) in step {
                if services.iter().any(|s| s.service_id == id) {
                    continue;
                }
                let mut s = MuxServiceSpec::new(id, format!("s{id}"));
                if let Some(b) = base
                    && b + 16 <= 0x1F00
                    && !explicit.iter().any(|e| e.abs_diff(b) < 16)
                {
                    explicit.push(b);
                    s.pid_base = Some(b);
                }
                services.push(s);
                shapes.insert(id, shape);
            }
            let mut sp = spec(BITRATE, &[]);
            sp.services = services.clone();
            core.apply(sp).expect("live");
            for s in &services {
                now += MS;
                core.push(s.service_id, &psi_chunk(&shapes[&s.service_id]), now);
            }
            now += MS;
            let mut sink = Vec::new();
            core.poll(now, &mut sink);

            let view = core.view();
            let mut seen: HashMap<u16, u16> = HashMap::new();
            let mut blocks = Vec::new();
            for sv in &view.services {
                let id = sv.spec.service_id;
                let Some(block) = sv.block else { continue };
                prop_assert!(block.is_usable(), "block {block:?} reserved");
                for (other, b) in &blocks {
                    prop_assert!(!block.overlaps(*b), "blocks of {id} and {other} overlap");
                }
                blocks.push((id, block));
                if let Some(b) = sv.spec.pid_base {
                    prop_assert_eq!(block.base, b);
                }
                let Some(pmt) = sv.pmt else { continue };
                let mut pids = vec![sv.pmt_pid.expect("pmt pid")];
                pids.extend(pmt.streams.iter().map(|s| s.pid));
                if pmt.pcr_pid != PID_NULL {
                    pids.push(pmt.pcr_pid);
                }
                for pid in pids {
                    prop_assert!(block.contains(pid), "PID {pid:#06x} of {id} outside {block:?}");
                    if let Some(other) = seen.insert(pid, id) {
                        prop_assert_eq!(other, id, "PID {:#06x} shared", pid);
                    }
                }
            }
            // An automatic service that stayed kept its block, unless an explicit block of
            // another service now claims it.
            let mut next = HashMap::new();
            for s in &services {
                let block = core.block_of(s.service_id);
                if let Some((prev_base, Some(prev))) = kept.get(&s.service_id)
                    && prev_base.is_none()
                    && s.pid_base.is_none()
                    && !explicit
                        .iter()
                        .any(|&e| prev.overlaps(gammity_core::mux::PidBlock { base: e, size: 16 }))
                {
                    prop_assert_eq!(Some(*prev), block, "block of {} moved", s.service_id);
                }
                next.insert(s.service_id, (s.pid_base, block));
            }
            kept = next;
        }
    }
}
