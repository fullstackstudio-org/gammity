//! Tests of the playout buffer on synthetic sources with a simulated clock: every moment is
//! an explicit [`Instant`], so runs are deterministic and a simulated day takes seconds.

use std::collections::BTreeMap;
use std::time::Duration;

use gammity_ts::TsPacket;
use gammity_ts::packet::TS_PACKET_SIZE;
use proptest::prelude::*;
use tokio::time::Instant;

use super::schedule::{PTS_WRAP, pts_add};
use super::*;
use crate::stable::cutter::GRID_90K;
use crate::stable::synth::{AUDIO_PID, PCR_LEAD_90K, SynthTs, VIDEO_PID, cc_errors};

/// Frames per GOP (one second at 25 fps).
const GOP: u64 = 25;
/// Frame duration.
const FRAME: Duration = Duration::from_millis(40);
/// Video packets per frame.
const PPF: usize = 3;
/// Where the frame number goes in every video packet that does not start a PES.
const TAG_AT: usize = 180;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// What a synthetic source carries, and so what the buffer keys its content by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Clear video: keyframes.
    Video,
    /// Radio (no video, the PCR on the audio PID): the PCR grid.
    Audio,
    /// Video and audio passed on scrambled: the PCR grid.
    Scrambled,
}

impl Mode {
    fn grid(self) -> bool {
        self != Self::Video
    }
}

/// One encoder: frame `n` with its number written into its video and audio packets, so the
/// output can be checked frame by frame. Two encoders made alike give byte-identical
/// elementary streams.
struct Encoder {
    ts: SynthTs,
    mode: Mode,
}

impl Encoder {
    fn new() -> Self {
        Self::with_base(900_000)
    }

    fn with_base(base: u64) -> Self {
        Self::of(Mode::Video, base)
    }

    fn of(mode: Mode, base: u64) -> Self {
        let ts = SynthTs::new(GOP, PPF).with_pts_base(base);
        let ts = match mode {
            Mode::Video => ts,
            Mode::Audio => ts.audio_only(),
            Mode::Scrambled => ts.scrambled(),
        };
        Self { ts, mode }
    }

    fn pts_of(&self, n: u64) -> u64 {
        self.ts.pts_of(n)
    }

    /// The content key of frame `n`: its PTS, or with the PCR grid the PCR base of its PCR
    /// packet (every frame carries one).
    fn key_of(&self, n: u64) -> u64 {
        if self.mode.grid() {
            pts_add(self.pts_of(n), -(PCR_LEAD_90K as i64))
        } else {
            self.pts_of(n)
        }
    }

    /// The cell of the PCR grid frame `n` falls in.
    fn cell(&self, n: u64) -> u64 {
        self.key_of(n) / GRID_90K
    }

    fn frame(&mut self, n: u64) -> Vec<u8> {
        self.frame_tagged(n, n)
    }

    /// Frame `n` of the encoder, tagged as frame `tag` of the feed (a looping source plays
    /// the same frames again under new tags).
    fn frame_tagged(&mut self, n: u64, tag: u64) -> Vec<u8> {
        if self.ts.next_frame() != n {
            self.ts.seek(n);
        }
        let mut data = self.ts.frames(1);
        for p in data.as_chunks_mut::<TS_PACKET_SIZE>().0 {
            let t = TsPacket::new(p);
            if (t.pid() == VIDEO_PID && !t.pusi()) || t.pid() == AUDIO_PID {
                p[TAG_AT..TAG_AT + 4].copy_from_slice(&(tag as u32).to_be_bytes());
            }
        }
        data
    }
}

/// The frame number of an emitted video packet that does not start a PES, or of an audio
/// packet.
fn tag(p: &[u8]) -> Option<u64> {
    let t = TsPacket::from_slice(p)?;
    ((t.pid() == VIDEO_PID && !t.pusi()) || t.pid() == AUDIO_PID).then(|| {
        u64::from(u32::from_be_bytes([
            p[TAG_AT],
            p[TAG_AT + 1],
            p[TAG_AT + 2],
            p[TAG_AT + 3],
        ]))
    })
}

/// PTS of a packet that starts a video PES.
fn video_pts(p: &[u8]) -> Option<u64> {
    let t = TsPacket::from_slice(p)?;
    if t.pid() != VIDEO_PID || !t.pusi() {
        return None;
    }
    let h = t.payload()?;
    if h.len() < 14 || h[..3] != [0, 0, 1] {
        return None;
    }
    let b = &h[9..14];
    Some(
        (u64::from(b[0] >> 1 & 0x07) << 30)
            | (u64::from(b[1]) << 22)
            | (u64::from(b[2] >> 1) << 15)
            | (u64::from(b[3]) << 7)
            | u64::from(b[4] >> 1),
    )
}

/// A feed: when each frame arrives at one server.
#[derive(Debug, Clone)]
struct Feed {
    /// `(arrival, frame number, encoder index)`.
    frames: Vec<(Instant, u64, usize)>,
    /// Moments of input switches (in order): the frames from then on come from another input.
    switches: Vec<Instant>,
    /// The ids of the inputs the switches go to (if given).
    names: Vec<&'static str>,
}

impl Feed {
    fn new(frames: Vec<(Instant, u64, usize)>) -> Self {
        Self {
            frames,
            switches: Vec::new(),
            names: Vec::new(),
        }
    }

    /// Frames `from..to` arriving `lag` after `t0` plus their content time.
    fn live(t0: Instant, lag: Duration, from: u64, to: u64) -> Self {
        Self::new(
            (from..to)
                .map(|n| (t0 + lag + FRAME * n as u32, n, 0))
                .collect(),
        )
    }

    /// Without the frames `from..to` (an outage of the input).
    fn without(mut self, from: u64, to: u64) -> Self {
        self.frames.retain(|&(_, n, _)| n < from || n >= to);
        self
    }

    /// Frames from `from` on come from encoder 1 (another timeline).
    fn switch_encoder(mut self, from: u64) -> Self {
        for f in &mut self.frames {
            if f.1 >= from {
                f.2 = 1;
            }
        }
        self
    }
}

/// One simulated server: a playout buffer fed from a [`Feed`].
struct Sim {
    p: Playout,
    t0: Instant,
    encoders: Vec<Encoder>,
    feed: Feed,
    next: usize,
    next_switch: usize,
    /// The encoder frame that frame `n` of the feed carries (the identity, or a loop).
    content: Box<dyn Fn(u64) -> u64>,
    /// `(frame, moment)` of the first emitted packet of every frame, in order.
    out: Vec<(u64, Instant)>,
    bytes: Vec<u8>,
    keep_bytes: bool,
    /// Largest time a frame was held: its first emitted packet minus its arrival.
    held_max: Duration,
    arrivals: BTreeMap<u64, Instant>,
    max_bytes_seen: usize,
    /// Moments a PAT packet and a PCR went out.
    pats: Vec<Instant>,
    pcrs: Vec<Instant>,
}

impl Sim {
    fn new(settings: PlayoutSettings, t0: Instant, feed: Feed) -> Self {
        Self::with_encoders(settings, t0, feed, vec![Encoder::new()])
    }

    fn with_encoders(
        settings: PlayoutSettings,
        t0: Instant,
        feed: Feed,
        encoders: Vec<Encoder>,
    ) -> Self {
        Self {
            p: Playout::new(settings, t0),
            t0,
            encoders,
            feed,
            next: 0,
            next_switch: 0,
            content: Box::new(|n| n),
            out: Vec::new(),
            bytes: Vec::new(),
            keep_bytes: true,
            held_max: Duration::ZERO,
            arrivals: BTreeMap::new(),
            max_bytes_seen: 0,
            pats: Vec::new(),
            pcrs: Vec::new(),
        }
    }

    /// Runs every event up to `until`.
    fn run(&mut self, until: Instant) {
        loop {
            let tf = self.feed.frames.get(self.next).map(|f| f.0);
            let t = match (tf, self.p.next_due()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let Some(t) = t.filter(|&t| t <= until) else {
                break;
            };
            while let Some(&(at, n, e)) = self.feed.frames.get(self.next) {
                if at != t {
                    break;
                }
                while self
                    .feed
                    .switches
                    .get(self.next_switch)
                    .is_some_and(|&s| s <= at)
                {
                    self.p.input_switched();
                    if let Some(name) = self.feed.names.get(self.next_switch) {
                        self.p.set_input(Some(name));
                    }
                    self.next_switch += 1;
                }
                let content = (self.content)(n);
                let data = self.encoders[e].frame_tagged(content, n);
                self.arrivals.insert(n, at);
                self.p.push(&data, at, &mut |_| 0);
                self.next += 1;
            }
            self.max_bytes_seen = self.max_bytes_seen.max(self.p.bytes());
            self.play(t);
        }
    }

    fn play(&mut self, t: Instant) {
        let Self {
            p,
            out,
            bytes,
            keep_bytes,
            held_max,
            arrivals,
            pats,
            pcrs,
            ..
        } = self;
        p.play(t, |run| {
            if *keep_bytes {
                bytes.extend_from_slice(run);
            }
            for packet in run.as_chunks::<TS_PACKET_SIZE>().0 {
                let view = TsPacket::new(packet);
                if view.pid() == 0 {
                    pats.push(t);
                }
                if view.pcr().is_some() {
                    pcrs.push(t);
                }
                if let Some(n) = tag(packet)
                    && out.last().is_none_or(|&(last, _)| last != n)
                {
                    out.push((n, t));
                    if let Some(&a) = arrivals.get(&n) {
                        *held_max = (*held_max).max(t.saturating_duration_since(a));
                    }
                }
            }
        });
    }

    /// Moment of the first packet of every keyframe that was played.
    fn keyframes(&self) -> BTreeMap<u64, Instant> {
        self.out
            .iter()
            .filter(|(n, _)| n % GOP == 0)
            .map(|&(n, t)| (n, t))
            .collect()
    }

    fn frames(&self) -> Vec<u64> {
        self.out.iter().map(|&(n, _)| n).collect()
    }

    /// The frames of the feed that start a unit (a keyframe, or the first PCR packet of a
    /// cell of the PCR grid after a step of at most a second), in the order the buffer
    /// receives them.
    fn starts(&self) -> std::collections::BTreeSet<u64> {
        let mut starts = std::collections::BTreeSet::new();
        let mut prev: Option<u64> = None;
        for &(_, n, e) in &self.feed.frames {
            let enc = &self.encoders[e];
            let c = (self.content)(n);
            let start = if enc.mode.grid() {
                let key = enc.key_of(c);
                let crossed = prev.is_some_and(|p| {
                    let step = super::schedule::pts_diff(key, p);
                    step > 0 && step <= 90_000 && p / GRID_90K != key / GRID_90K
                });
                prev = Some(key);
                crossed
            } else {
                c.is_multiple_of(GOP)
            };
            if start {
                starts.insert(n);
            }
        }
        starts
    }

    /// The first frame at or after `n` that starts a unit.
    fn start_from(&self, n: u64) -> u64 {
        self.starts().range(n..).next().copied().unwrap_or(u64::MAX)
    }
}

fn settings(floor_s: f64, max_s: u64) -> PlayoutSettings {
    PlayoutSettings::new(
        Duration::from_secs_f64(floor_s),
        secs(max_s),
        20_000_000,
        ms(250),
        200,
    )
}

/// The schedule that sends frame 0 (of `enc`) at `at`.
fn plan(generation: u64, enc: &Encoder, at: Instant) -> Schedule {
    Schedule::new(
        generation,
        Anchor {
            pts: enc.key_of(0),
            at,
            rate_ppb: 0,
        },
    )
}

/// Every keyframe both played went out within `tol` of each other; returns how many.
fn assert_aligned(a: &Sim, b: &Sim, from: u64, tol: Duration) -> usize {
    let ka = a.keyframes();
    let kb = b.keyframes();
    let mut n = 0;
    for (frame, ta) in ka.range(from..) {
        if let Some(tb) = kb.get(frame) {
            let d = if ta > tb { *ta - *tb } else { *tb - *ta };
            assert!(d <= tol, "keyframe {frame}: {d:?} apart");
            n += 1;
        }
    }
    n
}

/// Output frames strictly increase, every discontinuity lands on a keyframe, PTS never goes
/// back and continuity counters never break.
/// The PCRs of the output, each with the frames of the last tagged packet before it and the
/// first one after it.
fn pcr_trace(bytes: &[u8]) -> Vec<(Option<u64>, Option<u64>, gammity_ts::Pcr)> {
    let mut frame = None;
    let mut out: Vec<(Option<u64>, Option<u64>, gammity_ts::Pcr)> = Vec::new();
    let mut open = 0;
    for p in bytes.as_chunks::<TS_PACKET_SIZE>().0 {
        if let Some(n) = tag(p) {
            frame = Some(n);
            for o in &mut out[open..] {
                o.1 = Some(n);
            }
            open = out.len();
        }
        if let Some(pcr) = TsPacket::new(p).pcr() {
            out.push((frame, None, pcr));
        }
    }
    out
}

/// Video PTS steps of the output that do not go forward.
fn pts_backward(bytes: &[u8]) -> Option<(u64, u64)> {
    let pts: Vec<u64> = bytes
        .as_chunks::<TS_PACKET_SIZE>()
        .0
        .iter()
        .filter_map(|p| video_pts(p))
        .collect();
    pts.windows(2)
        .find(|w| super::schedule::pts_diff(w[1], w[0]) <= 0)
        .map(|w| (w[0], w[1]))
}

fn assert_clean_output(s: &Sim) {
    let frames = s.frames();
    let starts = s.starts();
    for w in frames.windows(2) {
        assert!(w[1] > w[0], "frame {} after {}", w[1], w[0]);
        if w[1] != w[0] + 1 {
            assert!(
                starts.contains(&w[1]),
                "jump from {} to {} not at a keyframe or grid packet",
                w[0],
                w[1]
            );
        }
    }
    assert_eq!(cc_errors(&s.bytes), 0, "continuity errors in the output");
    assert_eq!(pts_backward(&s.bytes), None, "video PTS went back");
    for w in pcr_trace(&s.bytes).windows(2) {
        let step = w[1].2.signed_ticks_since(w[0].2);
        assert!(step > 0, "PCR went back after frame {:?}", w[0].0);
    }
}

/// The checks below run for every [`Mode`]: on clear video the buffer keys by keyframes, on
/// radio and on a channel passed on scrambled by the PCR grid.
macro_rules! in_every_mode {
    ($($check:ident),* $(,)?) => {
        mod every_mode {
            $(
                mod $check {
                    use super::super::{Mode, $check};

                    #[test]
                    fn video() {
                        $check(Mode::Video);
                    }

                    #[test]
                    fn audio() {
                        $check(Mode::Audio);
                    }

                    #[test]
                    fn scrambled() {
                        $check(Mode::Scrambled);
                    }
                }
            )*
        }
    };
}

in_every_mode!(
    without_a_plan_the_buffer_plays_with_its_floor,
    two_servers_with_lags_0_and_12_s_send_every_keyframe_together,
    an_input_outage_leaves_a_gap_of_its_length_and_alignment_after_it,
    a_late_start_joins_on_schedule,
    a_plan_that_arrives_later_is_met_with_one_step,
    a_rise_of_the_target_pauses_every_member_at_the_same_picture,
    a_fall_of_the_target_skips_the_same_stretch_on_every_member,
    alignment_holds_across_the_pts_wrap,
    a_switch_to_an_input_that_lags_does_not_repeat_content,
    source_offsets_map_output_timestamps_back_to_the_source,
    covered_backups_switch_without_a_wait,
);

impl Sim {
    /// A server fed by one encoder of `mode`.
    fn of(mode: Mode, settings: PlayoutSettings, t0: Instant, feed: Feed) -> Self {
        Self::with_encoders(settings, t0, feed, vec![Encoder::of(mode, 900_000)])
    }
}

fn without_a_plan_the_buffer_plays_with_its_floor(mode: Mode) {
    let t0 = Instant::now();
    let mut s = Sim::of(mode, settings(2.0, 30), t0, Feed::live(t0, secs(0), 0, 500));
    s.run(t0 + secs(25));
    // Frame 100 arrived at 4 s; it goes out 2 s after the live edge (one frame interval
    // after its own arrival, when the cutter hands it out).
    let k = s.keyframes();
    let at = k[&100] - t0;
    assert!(
        at >= ms(6000) && at <= ms(6060),
        "frame 100 played at {at:?}"
    );
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::NoPlan);
    let delay = f.delay.unwrap();
    assert!(delay >= ms(1990) && delay <= ms(2010), "{delay:?}");
    assert_clean_output(&s);
}

fn two_servers_with_lags_0_and_12_s_send_every_keyframe_together(mode: Mode) {
    let t0 = Instant::now();
    let enc = Encoder::of(mode, 900_000);
    let schedule = plan(1, &enc, t0 + ms(15_500));
    let mut fast = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(0), 0, 2000),
    );
    let mut slow = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(12), 0, 2000),
    );
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    // The samples of the same keyframes, seen by each server once they arrived there.
    fast.run(t0 + secs(40));
    slow.run(t0 + secs(52));
    let (a, b) = (fast.p.facts().samples, slow.p.facts().samples);
    let end = t0 + secs(70);
    fast.run(end);
    slow.run(end);
    let n = assert_aligned(&fast, &slow, 0, ms(5));
    assert!(n >= 50, "only {n} keyframes compared");
    for (s, delay) in [(&fast, 15_500), (&slow, 3_500)] {
        let f = s.p.facts();
        assert_eq!(f.state, AlignState::Aligned, "{f:?}");
        let d = f.delay.unwrap().as_millis() as i64;
        assert!((d - delay).abs() <= 50, "delay {d} ms, expected {delay}");
        assert!(f.error_ns.unwrap().abs() < 5_000_000);
        assert_eq!(s.p.counters().steps_wait + s.p.counters().steps_drop, 0);
        assert_clean_output(s);
    }
    // Both report samples of the same keyframes (grid packets) with the same digests and
    // live edges 12 s apart.
    let kind = if mode.grid() {
        SampleKind::Pcr
    } else {
        SampleKind::Keyframe
    };
    assert!(a.iter().chain(&b).all(|s| s.kind == kind));
    let common: Vec<_> = a
        .iter()
        .filter_map(|x| b.iter().find(|y| y.pts == x.pts).map(|y| (x, y)))
        .collect();
    assert!(!common.is_empty());
    for (x, y) in common {
        assert_eq!(x.digest, y.digest);
        let lag = y.arrival - x.arrival;
        assert!(lag.abs_diff(secs(12)) < ms(5), "{lag:?}");
    }
    // Different content has different digests.
    let digests: std::collections::BTreeSet<u64> = a.iter().map(|s| s.digest).collect();
    assert_eq!(digests.len(), a.len());
    if mode.grid() {
        // The samples are on the grid: the first PCR packet of every half second.
        for s in &a {
            let n = (0..2000).find(|&n| enc.key_of(n) == s.pts).unwrap();
            assert_ne!(enc.cell(n), enc.cell(n - 1), "frame {n} is not on the grid");
        }
    }
}

fn an_input_outage_leaves_a_gap_of_its_length_and_alignment_after_it(mode: Mode) {
    let t0 = Instant::now();
    let enc = Encoder::of(mode, 900_000);
    let schedule = plan(1, &enc, t0 + ms(15_500));
    // Fast loses frames 410..490 (3.2 s, from the middle of one GOP into another); slow has
    // all of them.
    let mut fast = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(0), 0, 1500).without(410, 490),
    );
    let mut slow = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(12), 0, 1500),
    );
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    let end = t0 + secs(60);
    fast.run(end);
    slow.run(end);
    assert_aligned(&fast, &slow, 0, ms(5));
    let frames = fast.frames();
    // Up to the outage, then nothing until the next keyframe (grid packet) after it.
    let next = fast.start_from(490);
    assert!(frames.contains(&409));
    assert!(!frames.iter().any(|n| (410..next).contains(n)));
    assert!(frames.contains(&next));
    // The gap: from frame 409 to the next one as long as their content distance.
    let t = |n: u64| fast.out.iter().find(|x| x.0 == n).unwrap().1;
    let gap = t(next) - t(409);
    assert!(gap.abs_diff(FRAME * (next - 409) as u32) < ms(5), "{gap:?}");
    assert_eq!(fast.p.facts().state, AlignState::Aligned);
    assert_eq!(fast.p.counters().gaps, 1);
    assert_clean_output(&fast);
}

fn a_late_start_joins_on_schedule(mode: Mode) {
    let t0 = Instant::now();
    let enc = Encoder::of(mode, 900_000);
    let schedule = plan(1, &enc, t0 + ms(15_500));
    let mut fast = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(0), 0, 1500),
    );
    // Slow starts 10 s into the content, late.
    let mut slow = Sim::of(
        mode,
        settings(3.0, 45),
        t0 + secs(22),
        Feed::live(t0, secs(12), 250, 1500),
    );
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    let end = t0 + secs(60);
    fast.run(end);
    slow.run(end);
    assert_eq!(slow.frames().first(), Some(&slow.start_from(250)));
    let n = assert_aligned(&fast, &slow, 0, ms(5));
    assert!(n >= 30);
    assert_eq!(slow.p.facts().state, AlignState::Aligned);
    assert_clean_output(&slow);
}

/// A server that starts without a plan and holds its output back for up to 8 s.
fn held(floor_s: f64, max_s: u64) -> PlayoutSettings {
    settings(floor_s, max_s).with_start_hold(secs(8))
}

#[test]
fn a_restarted_server_holds_back_until_the_plan_and_starts_on_it() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    let schedule = plan(1, &enc, t0 + ms(15_500));
    let mut fast = Sim::new(settings(3.0, 45), t0, Feed::live(t0, secs(0), 0, 1500));
    fast.p.set_schedule(Some(schedule));
    // The slowest server (plan 3.5 s, floor 3 s) starts without a plan; its content arrives
    // from 12 s on and the plan comes at 16.2 s, 4.2 s after its first GOP.
    let mut slow = Sim::new(held(3.0, 45), t0, Feed::live(t0, secs(12), 0, 1500));
    slow.run(t0 + ms(16_200));
    assert!(
        slow.out.is_empty(),
        "output before the plan: {:?}",
        slow.out
    );
    assert_eq!(slow.p.facts().state, AlignState::NoPlan);
    slow.p.set_schedule(Some(schedule));
    // The task plays at once (the simulation would otherwise go back to earlier moments).
    slow.play(t0 + ms(16_200));
    let end = t0 + secs(60);
    fast.run(end);
    slow.run(end);
    // Every keyframe it sent was on the plan, the first one included; what was overdue on
    // the plan when it came (the GOP due at 15.5 s) was skipped, the next one went out.
    let n = assert_aligned(&fast, &slow, 0, ms(5));
    assert!(n >= 40, "only {n} keyframes compared");
    assert_eq!(slow.keyframes().keys().next(), Some(&GOP));
    assert_eq!(
        slow.p.counters().steps_wait + slow.p.counters().steps_drop,
        0
    );
    assert_eq!(slow.p.facts().state, AlignState::Aligned);
    assert_clean_output(&slow);
}

#[test]
fn a_restarted_server_ahead_of_the_slowest_starts_on_the_plan_without_a_skip() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    let schedule = plan(1, &enc, t0 + ms(15_500));
    let mut slow = Sim::new(settings(3.0, 45), t0, Feed::live(t0, secs(12), 0, 1500));
    slow.p.set_schedule(Some(schedule));
    // The fast server (plan 15.5 s) restarts: the plan comes 4 s after its first GOP.
    let mut fast = Sim::new(held(3.0, 45), t0, Feed::live(t0, secs(0), 0, 1500));
    fast.run(t0 + secs(4));
    assert!(fast.out.is_empty());
    fast.p.set_schedule(Some(schedule));
    fast.play(t0 + secs(4));
    let end = t0 + secs(60);
    fast.run(end);
    slow.run(end);
    assert_aligned(&fast, &slow, 0, ms(5));
    // Nothing skipped: the first keyframe is the first one it received, at 15.5 s (its
    // first tagged packet follows the packet that carries the moment).
    let first = fast.keyframes().into_iter().next().unwrap();
    assert_eq!(first.0, 0);
    assert!(
        (first.1 - t0).abs_diff(ms(15_500)) < ms(20),
        "first keyframe at {:?}",
        first.1 - t0
    );
    assert_eq!(fast.p.facts().state, AlignState::Aligned);
    assert_clean_output(&fast);
}

#[test]
fn without_a_plan_in_time_the_start_hold_ends_on_the_floor() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    let schedule = plan(1, &enc, t0 + ms(15_500));
    let mut s = Sim::new(held(3.0, 45), t0, Feed::live(t0, secs(12), 0, 1500));
    // The first GOP arrived at 12 s: nothing goes out before 20 s.
    s.run(t0 + ms(19_990));
    assert!(s.out.is_empty());
    s.run(t0 + secs(30));
    let first = s.out.first().copied().unwrap();
    assert!(first.1 - t0 >= secs(20), "{first:?}");
    // From then on with the floor: content that was overdue is skipped, not burst out.
    assert!(s.held_max <= ms(3_100), "a frame was held {:?}", s.held_max);
    assert_eq!(s.p.facts().state, AlignState::NoPlan);
    // A plan that comes later is met with one step, as without the hold.
    s.p.set_schedule(Some(schedule));
    s.run(t0 + secs(60));
    assert_eq!(s.p.counters().steps_wait, 1);
    assert_eq!(s.p.facts().state, AlignState::Aligned);
    assert_clean_output(&s);
}

fn a_plan_that_arrives_later_is_met_with_one_step(mode: Mode) {
    let t0 = Instant::now();
    let enc = Encoder::of(mode, 900_000);
    let schedule = plan(1, &enc, t0 + ms(15_500));
    let mut fast = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(0), 0, 1500),
    );
    let mut slow = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(12), 0, 1500),
    );
    // Both play with their floor until the plan comes at 30 s.
    fast.run(t0 + secs(30));
    slow.run(t0 + secs(30));
    assert_eq!(fast.p.facts().state, AlignState::NoPlan);
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    fast.run(t0 + secs(70));
    slow.run(t0 + secs(70));
    // The fast one waited once for 12.5 s, the slow one for half a second.
    assert_eq!(fast.p.counters().steps_wait, 1);
    assert_eq!(slow.p.counters().steps_wait, 1);
    let n = assert_aligned(&fast, &slow, 1000, ms(5));
    assert!(n >= 10);
    assert_eq!(fast.p.facts().state, AlignState::Aligned);
    assert_clean_output(&fast);
    assert_clean_output(&slow);
}

/// A change of the target through `next`: every member pauses (or skips) at the same picture,
/// the first keyframe (grid packet) at or after frame 1500, which is returned.
fn coordinated_change(mode: Mode, shift_ms: i64) -> (Sim, Sim, u64) {
    let t0 = Instant::now();
    let enc = Encoder::of(mode, 900_000);
    let base = t0 + ms(20_000);
    let mut schedule = plan(1, &enc, base);
    let later = Anchor {
        pts: enc.key_of(0),
        at: if shift_ms >= 0 {
            base + ms(shift_ms as u64)
        } else {
            base - ms((-shift_ms) as u64)
        },
        rate_ppb: 0,
    };
    let mut fast = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(0), 0, 3000),
    );
    let mut slow = Sim::of(
        mode,
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(12), 0, 3000),
    );
    let from = fast.start_from(1500);
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    fast.run(t0 + secs(30));
    slow.run(t0 + secs(30));
    // At 30 s the decider announces the change from frame 1500 (60 s into the content) on.
    schedule.generation = 2;
    schedule.next = Some((enc.key_of(1500), later));
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    let end = t0 + secs(110);
    fast.run(end);
    slow.run(end);
    (fast, slow, from)
}

fn a_rise_of_the_target_pauses_every_member_at_the_same_picture(mode: Mode) {
    let (fast, slow, from) = coordinated_change(mode, 2000);
    assert_eq!(fast.frames(), slow.frames()[..fast.frames().len()].to_vec());
    let n = assert_aligned(&fast, &slow, 0, ms(5));
    assert!(n >= 60);
    for s in [&fast, &slow] {
        let t = |n: u64| s.out.iter().find(|x| x.0 == n).unwrap().1;
        let pause = t(from) - t(from - 1);
        assert!(pause.abs_diff(ms(2040)) < ms(5), "{pause:?}");
        assert_eq!(s.p.counters().steps_wait, 1);
        assert_eq!(s.p.facts().state, AlignState::Aligned);
        assert_clean_output(s);
    }
}

fn a_fall_of_the_target_skips_the_same_stretch_on_every_member(mode: Mode) {
    let (fast, slow, from) = coordinated_change(mode, -2000);
    let n = assert_aligned(&fast, &slow, 0, ms(5));
    assert!(n >= 60);
    for s in [&fast, &slow] {
        let frames = s.frames();
        // 2 s (50 frames) from the change on are skipped; the frame after them follows the
        // one before the change without a pause.
        let resume = from + 50;
        assert!(frames.contains(&(from - 1)) && frames.contains(&resume));
        assert!(!frames.iter().any(|n| (from..resume).contains(n)));
        let t = |n: u64| s.out.iter().find(|x| x.0 == n).unwrap().1;
        assert!((t(resume) - t(from - 1)).abs_diff(FRAME) < ms(5));
        assert_eq!(s.p.counters().steps_drop, 1);
        assert_eq!(s.p.facts().state, AlignState::Aligned);
        assert_clean_output(s);
    }
    let common = fast.frames().len().min(slow.frames().len());
    assert_eq!(fast.frames()[..common], slow.frames()[..common]);
}

fn alignment_holds_across_the_pts_wrap(mode: Mode) {
    let t0 = Instant::now();
    // The PTS (and the PCR) wraps 20 s into the content.
    let base = PTS_WRAP - 90_000 * 20;
    let enc = Encoder::of(mode, base);
    let schedule = plan(1, &enc, t0 + ms(15_500));
    let mut fast = Sim::with_encoders(
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(0), 0, 1500),
        vec![Encoder::of(mode, base)],
    );
    let mut slow = Sim::with_encoders(
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(12), 0, 1500),
        vec![Encoder::of(mode, base)],
    );
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    fast.run(t0 + secs(60));
    slow.run(t0 + secs(60));
    let n = assert_aligned(&fast, &slow, 0, ms(5));
    assert!(n >= 40);
    for s in [&fast, &slow] {
        assert_eq!(s.p.facts().state, AlignState::Aligned);
        assert_eq!(s.p.counters().steps_wait + s.p.counters().steps_drop, 0);
        // Every frame after the first keyframe went out.
        let frames = s.frames();
        assert!(frames.windows(2).all(|w| w[1] == w[0] + 1));
    }
}

#[test]
fn a_timeline_jump_keeps_both_playing_aligned_until_a_new_plan() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    let schedule = plan(1, &enc, t0 + ms(15_500));
    // At frame 750 (30 s) the encoder restarts with timestamps an hour further on.
    let restart = || vec![Encoder::new(), Encoder::with_base(900_000 + 90_000 * 3600)];
    let mut fast = Sim::with_encoders(
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(0), 0, 2500).switch_encoder(750),
        restart(),
    );
    let mut slow = Sim::with_encoders(
        settings(3.0, 45),
        t0,
        Feed::live(t0, secs(12), 0, 2500).switch_encoder(750),
        restart(),
    );
    fast.p.set_schedule(Some(schedule));
    slow.p.set_schedule(Some(schedule));
    fast.run(t0 + secs(60));
    slow.run(t0 + secs(60));
    for s in [&fast, &slow] {
        let f = s.p.facts();
        assert_eq!(f.state, AlignState::DifferentSource, "{f:?}");
        assert_eq!(f.reason, Some(AlignReason::TimelineJump));
        // Played on without a pause or a skip: 749 then 750, one frame apart.
        let t = |n: u64| s.out.iter().find(|x| x.0 == n).unwrap().1;
        assert!((t(750) - t(749)).abs_diff(FRAME) < ms(5));
        assert_clean_output(s);
    }
    assert_aligned(&fast, &slow, 0, ms(5));
    // The decider issues a plan for the new timeline: the same moment for frame 1500.
    let new = Encoder::with_base(900_000 + 90_000 * 3600);
    let k = fast.keyframes();
    let at = *k.get(&1000).unwrap() + secs(20);
    let plan2 = Schedule::new(
        2,
        Anchor {
            pts: new.pts_of(1500),
            at,
            rate_ppb: 0,
        },
    );
    fast.p.set_schedule(Some(plan2));
    slow.p.set_schedule(Some(plan2));
    fast.run(t0 + secs(100));
    slow.run(t0 + secs(100));
    for s in [&fast, &slow] {
        assert_eq!(s.p.facts().state, AlignState::Aligned);
        assert_eq!(s.p.counters().steps_wait + s.p.counters().steps_drop, 0);
    }
    assert_aligned(&fast, &slow, 0, ms(5));
}

#[test]
fn a_drift_of_100_ppm_holds_the_delay_for_a_day() {
    let t0 = Instant::now();
    // The source clock runs 100 ppm fast: 25.0025 frames per local second.
    let frame_ns = 40_000_000u64 * 1_000_000 / 1_000_100;
    let day = 24 * 3600 * 25;
    let frames: Vec<(Instant, u64, usize)> = (0..day)
        .map(|n| (t0 + Duration::from_nanos(n * frame_ns), n, 0))
        .collect();
    let mut s = Sim::new(settings(2.0, 30), t0, Feed::new(frames));
    s.keep_bytes = false;
    let mut worst = Duration::ZERO;
    let mut hour = t0;
    while hour < t0 + secs(24 * 3600) {
        hour += secs(600);
        s.run(hour);
        s.out.clear();
        let d = s.p.facts().delay.unwrap();
        worst = worst.max(d.abs_diff(secs(2)));
    }
    assert!(worst < ms(20), "delay off by {worst:?}");
    // About the delay of content in memory, never creeping up.
    assert!(s.max_bytes_seen < 400_000, "{} bytes", s.max_bytes_seen);
    assert_eq!(s.p.counters().steps_wait + s.p.counters().steps_drop, 0);
}

#[test]
fn the_byte_cap_holds_and_reports_the_server_ahead() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    // Planned 25 s after the live edge; the cap (50 kbit/s for 30 s, the stream is about
    // 150 kbit/s with these frames) leaves room for about 9 s.
    let schedule = plan(1, &enc, t0 + secs(25));
    let s = PlayoutSettings::new(secs(2), secs(30), 50_000, ms(250), 200);
    let mut sim = Sim::new(s, t0, Feed::live(t0, secs(0), 0, 2000));
    sim.p.set_schedule(Some(schedule));
    sim.run(t0 + secs(75));
    let f = sim.p.facts();
    assert_eq!(f.state, AlignState::Ahead, "{f:?}");
    assert_eq!(f.reason, Some(AlignReason::ByteCap));
    let gop_bytes = (PPF + 1) * TS_PACKET_SIZE * GOP as usize + 4 * TS_PACKET_SIZE;
    assert!(
        sim.max_bytes_seen <= s.max_bytes + gop_bytes,
        "{} > {}",
        sim.max_bytes_seen,
        s.max_bytes
    );
    assert_clean_output(&sim);
}

#[test]
fn the_maximum_is_never_exceeded_and_the_server_reports_ahead() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    // The plan asks for 40 s; this server may hold 30 at most.
    let schedule = plan(1, &enc, t0 + secs(40));
    let mut s = Sim::new(settings(2.0, 30), t0, Feed::live(t0, secs(0), 0, 2000));
    s.p.set_schedule(Some(schedule));
    s.run(t0 + secs(75));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::Ahead);
    assert_eq!(f.reason, Some(AlignReason::MaxReached));
    let need = f.reason_ms.unwrap();
    assert!((9_990..=10_200).contains(&need), "{need}");
    assert!(s.held_max <= secs(30), "held {:?}", s.held_max);
    // A server too late for its plan plays with its floor.
    let schedule = plan(1, &enc, t0 + secs(1));
    let mut late = Sim::new(settings(2.0, 30), t0, Feed::live(t0, secs(0), 0, 500));
    late.p.set_schedule(Some(schedule));
    late.run(t0 + secs(15));
    let f = late.p.facts();
    assert_eq!(f.state, AlignState::Behind);
    assert_eq!(f.reason, Some(AlignReason::TooFarBehind));
    assert!(f.delay.unwrap().abs_diff(secs(2)) < ms(10));
}

#[test]
fn a_plan_a_hair_before_the_floor_is_on_the_edge_not_behind() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    // The plan asks for 2 s less 5 ms: what the slowest server of a group gets when the
    // decider's lag is a few milliseconds off the server's own.
    let schedule = plan(1, &enc, t0 + secs(2) - ms(5));
    let mut s = Sim::new(settings(2.0, 30), t0, Feed::live(t0, secs(0), 0, 2000));
    s.p.set_schedule(Some(schedule));
    s.run(t0 + secs(30));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::Aligned, "{f:?}");
    assert!(f.delay.unwrap().abs_diff(secs(2)) < ms(10));
}

#[test]
fn lowering_the_maximum_while_holding_more_skips_at_a_keyframe() {
    let t0 = Instant::now();
    let mut s = Sim::new(settings(20.0, 30), t0, Feed::live(t0, secs(0), 0, 2000));
    s.run(t0 + secs(40));
    s.p.set_settings(settings(2.0, 10));
    s.run(t0 + secs(70));
    assert!(s.p.counters().steps_drop >= 1);
    let d = s.p.facts().delay.unwrap();
    assert!(d.abs_diff(secs(2)) < ms(20), "{d:?}");
    assert_clean_output(&s);
}

fn a_switch_to_an_input_that_lags_does_not_repeat_content(mode: Mode) {
    let t0 = Instant::now();
    // From frame 500 on the frames come 3 s later (a backup input that lags): with a delay
    // of 10 s that still fits, so nothing is lost and nothing repeats.
    let mut feed = Feed::live(t0, secs(0), 0, 1500);
    for f in &mut feed.frames {
        if f.1 >= 500 {
            f.0 += secs(3);
        }
    }
    // The switch delivers the 3 s before it again (the backup's own live edge).
    let mut again: Vec<(Instant, u64, usize)> = (425..500)
        .map(|n| (t0 + secs(3) + FRAME * n as u32, n, 0))
        .collect();
    feed.frames.append(&mut again);
    feed.frames.sort_by_key(|f| (f.0, f.1));
    feed.switches.push(t0 + secs(20));
    let mut s = Sim::of(mode, settings(10.0, 30), t0, feed);
    s.run(t0 + secs(70));
    let frames = s.frames();
    // Nothing repeats. Nothing is lost either when the switch falls on a keyframe; on the PCR
    // grid (units of half a second) the unit the switch falls in goes with the overlap, up
    // to the next grid packet.
    let resume = s.start_from(500);
    let jumps: Vec<(u64, u64)> = frames
        .windows(2)
        .filter(|w| w[1] != w[0] + 1)
        .map(|w| (w[0], w[1]))
        .collect();
    let expected = if resume == 500 {
        vec![]
    } else {
        vec![(499, resume)]
    };
    assert_eq!(
        jumps,
        expected,
        "lost or repeated frames ({:?})",
        s.p.counters()
    );
    assert!(s.p.counters().overlaps >= 3);
    assert_clean_output(&s);
}

/// Frames `0..count` of inputs `a` (lag 0) and `b` (lag 5 s) of one encoder, joined by
/// content at every switch (the stream task drops the overlap): on `b` for frames 500..1000
/// and from 1500 on. At the switch back to `a` (45 s) the target leads: the 5 s it buffered
/// arrive at once when the cut is made.
fn joined_feed(t0: Instant, count: u64) -> Feed {
    let mut feed = Feed::new(
        (0..count)
            .map(|n| {
                let at = t0 + FRAME * n as u32;
                let at = if (500..1000).contains(&n) || n >= 1500 {
                    at + secs(5)
                } else if (1000..1125).contains(&n) {
                    at.max(t0 + secs(45))
                } else {
                    at
                };
                (at, n, 0)
            })
            .collect(),
    );
    feed.frames.sort_by_key(|f| (f.0, f.1));
    feed.switches = vec![t0 + secs(25), t0 + secs(45), t0 + secs(65)];
    feed.names = vec!["b", "a", "b"];
    feed
}

/// The joined feed through a buffer with floor 2 s that covers `covered`, for 90 s; with its
/// facts at 60 s (on `a`).
fn covered_switches(mode: Mode, covered: &[&str]) -> (Sim, Facts) {
    let t0 = Instant::now();
    let mut s = Sim::of(mode, settings(2.0, 30), t0, joined_feed(t0, 2250));
    let covered: Vec<String> = covered.iter().map(|c| (*c).to_owned()).collect();
    s.p.set_covered(&covered);
    s.p.set_input(Some("a"));
    s.run(t0 + secs(60));
    let on_a = s.p.facts();
    s.run(t0 + secs(90));
    (s, on_a)
}

/// With `cover_backups` the buffer learns at the first switch that `b` lags 5 s and from then
/// on holds that much more: the later switches neither wait nor skip, and no picture repeats.
fn covered_backups_switch_without_a_wait(mode: Mode) {
    let (s, on_a) = covered_switches(mode, &["a", "b"]);
    let frames = s.frames();
    assert_eq!(frames.first(), Some(&s.start_from(0)));
    for w in frames.windows(2) {
        assert_eq!(
            w[1],
            w[0] + 1,
            "lost or repeated frames ({:?})",
            s.p.counters()
        );
    }
    // Only the first switch (the lag of `b` not known yet) made the output wait.
    let c = s.p.counters();
    assert_eq!((c.steps_wait, c.steps_drop), (1, 0), "{c:?}");
    // On `a` the floor allows for the 5 s of `b`; on `b` itself nothing is left to cover.
    assert!(on_a.cover.abs_diff(secs(5)) < ms(100), "{on_a:?}");
    assert_eq!(on_a.floor, secs(2) + on_a.cover);
    assert_eq!(s.p.facts().cover, Duration::ZERO);
    // The output plays on evenly after the first switch.
    let t: BTreeMap<u64, Instant> = s.out.iter().copied().collect();
    let gap = (600..2000)
        .map(|n| t[&(n + 1)].saturating_duration_since(t[&n]))
        .max()
        .unwrap_or_default();
    assert!(gap < ms(120), "longest output gap {gap:?}");
    assert_clean_output(&s);
}

/// Without the cover every switch to the lagging input waits for it.
#[test]
fn uncovered_backups_wait_at_every_switch_to_the_lagging_one() {
    let (s, on_a) = covered_switches(Mode::Video, &[]);
    let c = s.p.counters();
    assert!(c.steps_wait >= 2, "{c:?}");
    assert_eq!(on_a.cover, Duration::ZERO);
}

/// The lags are measured on one timeline: a jump of the source forgets them.
#[test]
fn a_timeline_jump_forgets_the_lags() {
    let t0 = Instant::now();
    let mut feed = joined_feed(t0, 2500).switch_encoder(1400);
    feed.switches.truncate(2);
    let restart = vec![Encoder::new(), Encoder::with_base(900_000 + 90_000 * 3600)];
    let mut s = Sim::with_encoders(settings(2.0, 30), t0, feed, restart);
    s.p.set_covered(&["a".to_owned(), "b".to_owned()]);
    s.p.set_input(Some("a"));
    s.run(t0 + secs(54));
    assert!(s.p.facts().cover > secs(4), "{:?}", s.p.facts());
    s.run(t0 + secs(62));
    assert!(s.p.counters().timeline_jumps >= 1);
    assert_eq!(s.p.facts().cover, Duration::ZERO);
}

#[test]
fn late_content_on_a_plan_is_dropped_until_the_plan_is_met() {
    let t0 = Instant::now();
    let enc = Encoder::new();
    let schedule = plan(1, &enc, t0 + ms(5_500));
    // Frames 500..550 arrive 4 s late (a backlog), the rest on time.
    let mut feed = Feed::live(t0, secs(0), 0, 1500);
    for f in &mut feed.frames {
        if (500..550).contains(&f.1) {
            f.0 = t0 + FRAME * 550;
        }
    }
    feed.frames.sort_by_key(|f| (f.0, f.1));
    let mut s = Sim::new(settings(3.0, 30), t0, feed);
    s.p.set_schedule(Some(schedule));
    s.run(t0 + secs(60));
    let frames = s.frames();
    // Late but within the 5.5 s delay: everything plays, on time.
    assert!(frames.windows(2).all(|w| w[1] == w[0] + 1));
    assert_eq!(s.p.counters().late, 0);
    // The input stalls at frame 500 until 28 s and then delivers the backlog at once: the
    // GOPs whose moment passed (500, 525, 550) are dropped, the plan stays.
    let mut feed = Feed::live(t0, secs(0), 0, 1500);
    for f in &mut feed.frames {
        if (500..700).contains(&f.1) {
            f.0 = t0 + FRAME * 700;
        }
    }
    feed.frames.sort_by_key(|f| (f.0, f.1));
    let mut s = Sim::new(settings(3.0, 30), t0, feed);
    s.p.set_schedule(Some(schedule));
    s.run(t0 + secs(60));
    let frames = s.frames();
    assert!(!frames.iter().any(|n| (500..575).contains(n)));
    assert!(frames.contains(&575));
    assert_eq!(s.p.counters().late, 3);
    assert_eq!(s.p.counters().steps_wait, 0);
    assert_eq!(s.p.facts().state, AlignState::Aligned);
    assert_clean_output(&s);
}

#[test]
fn a_radio_programme_without_a_pcr_is_unsupported() {
    use crate::stable::synth::PcrMode;
    let t0 = Instant::now();
    // Radio without any PCR: nothing to sample.
    let mut ts = SynthTs::new(GOP, 1).audio_only().with_pcr(PcrMode::None);
    let mut p = Playout::new(settings(2.0, 30), t0);
    for n in 0..12_000u64 {
        let at = t0 + FRAME * n as u32;
        p.push(&ts.frames(1), at, &mut |_| 0);
        p.play(at, |_| {});
    }
    let f = p.facts();
    assert_eq!(f.state, AlignState::Unsupported);
    assert_eq!(f.reason, Some(AlignReason::NoPcr));
    assert!(f.samples.is_empty());
    // With a PCR the same programme is sampled on the PCR grid.
    let mut ts = SynthTs::new(GOP, 1).audio_only();
    let mut p = Playout::new(settings(2.0, 30), t0);
    for n in 0..500u64 {
        let at = t0 + FRAME * n as u32;
        p.push(&ts.frames(1), at, &mut |_| 0);
        p.play(at, |_| {});
    }
    let f = p.facts();
    assert_eq!(f.state, AlignState::NoPlan);
    assert_eq!(f.samples.len(), 6);
    assert!(f.samples.iter().all(|s| s.kind == SampleKind::Pcr));
}

#[test]
fn a_channel_whose_scrambling_ends_jumps_to_another_timeline() {
    // Passed on scrambled up to frame 750, then in the clear (the same encoder): the content
    // is keyed by the PCR grid, then by keyframes. The two keys differ by the decoder delay,
    // so that is another timeline: it plays on end to end until a plan for it comes.
    let t0 = Instant::now();
    let enc = Encoder::of(Mode::Scrambled, 900_000);
    let mut s = Sim::with_encoders(
        settings(3.0, 30),
        t0,
        Feed::live(t0, secs(0), 0, 1500).switch_encoder(750),
        vec![Encoder::of(Mode::Scrambled, 900_000), Encoder::new()],
    );
    s.p.set_schedule(Some(plan(1, &enc, t0 + ms(5_500))));
    s.run(t0 + secs(28));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::Aligned, "{f:?}");
    assert!(f.samples.iter().all(|s| s.kind == SampleKind::Pcr));
    s.run(t0 + secs(50));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::DifferentSource, "{f:?}");
    assert_eq!(f.reason, Some(AlignReason::TimelineJump));
    assert!(f.samples.iter().all(|s| s.kind == SampleKind::Keyframe));
    assert_eq!(s.p.counters().timeline_jumps, 1);
    let frames = s.frames();
    assert!(frames.windows(2).all(|w| w[1] > w[0]));
    assert_eq!(cc_errors(&s.bytes), 0);
    // A plan for the keyframe timeline.
    s.p.set_schedule(Some(plan(2, &Encoder::new(), t0 + ms(5_500))));
    s.run(t0 + secs(80));
    assert_eq!(s.p.facts().state, AlignState::Aligned);
    assert_eq!(cc_errors(&s.bytes), 0);
}

fn source_offsets_map_output_timestamps_back_to_the_source(mode: Mode) {
    // The stream's timeline stage added 7 s to every timestamp (PTS and PCR): the plan, which
    // is in source time, still applies.
    let t0 = Instant::now();
    let enc = Encoder::of(mode, 900_000);
    let schedule = plan(1, &enc, t0 + ms(5_500));
    let mut shifted = Encoder::of(mode, pts_add(900_000, 90_000 * 7));
    let mut p = Playout::new(settings(3.0, 30), t0);
    p.set_schedule(Some(schedule));
    let mut first_key = None;
    let mut asked = Vec::new();
    for n in 0..300u64 {
        let at = t0 + FRAME * n as u32;
        p.push(&shifted.frame(n), at, &mut |key| {
            asked.push(key);
            match key {
                OutKey::Pts(_) => 90_000 * 7,
                OutKey::Pcr(_) => 90_000 * 7 * 300,
            }
        });
        p.play(at, |run| {
            for packet in run.as_chunks::<TS_PACKET_SIZE>().0 {
                if first_key.is_none() && tag(packet) == Some(0) {
                    first_key = Some(at);
                }
            }
        });
        if first_key.is_none() && n > 200 {
            break;
        }
    }
    assert_eq!(p.facts().state, AlignState::Aligned, "{:?}", p.facts());
    // The ledger was asked for the kind of key the content is keyed by, and the samples are
    // in source time.
    assert!(!asked.is_empty());
    assert!(
        asked
            .iter()
            .all(|k| matches!(k, OutKey::Pcr(_)) == mode.grid())
    );
    let samples = p.facts().samples;
    assert!(!samples.is_empty());
    assert!(
        samples
            .iter()
            .all(|s| (0..300).any(|n| enc.key_of(n) == s.pts))
    );
}

/// One random scenario for the properties.
#[derive(Debug, Clone)]
struct Scenario {
    lag_ms: u64,
    floor_s: u64,
    max_s: u64,
    /// Plan: delay after the earliest arrival (`None`: no plan).
    plan_ms: Option<u64>,
    outages: Vec<(u64, u64)>,
    /// A coordinated change: frame and shift.
    change: Option<(u64, i64)>,
    /// Byte cap (bit/s).
    cap_bps: u64,
    jitter: Vec<u64>,
    /// From this frame on the input lags this much more (negative: less), as after a switch
    /// to another input of the same content.
    lag_change: Option<(u64, i64)>,
    /// From this frame on the encoder runs on another timeline.
    timeline_jump: Option<u64>,
    /// After this many frames on the other timeline it comes back on the first (a backup that
    /// covered for the primary): the buffer returns to the plan.
    timeline_back: Option<u64>,
    /// The source clock runs this many ppm fast.
    drift_ppm: u64,
    /// The source loops every this many GOPs (a looping file), without an input switch.
    loop_gops: Option<u64>,
    /// What the source carries.
    mode: Mode,
}

fn scenario() -> impl Strategy<Value = Scenario> {
    (
        0u64..15_000,
        1u64..6,
        8u64..40,
        proptest::option::of(0u64..50_000),
        proptest::collection::vec((25u64..1400, 1u64..150), 0..3),
        proptest::option::of((400u64..1400, -5_000i64..5_000)),
        prop_oneof![Just(20_000_000u64), 200_000u64..2_000_000],
        proptest::collection::vec(0u64..30, 40),
        proptest::option::of((100u64..1400, -8_000i64..8_000)),
        proptest::option::of((100u64..1400, proptest::option::of(100u64..600))),
        0u64..300,
        proptest::option::of(4u64..40),
    )
        .prop_flat_map(|t| {
            (
                Just(t),
                prop_oneof![Just(Mode::Video), Just(Mode::Audio), Just(Mode::Scrambled)],
            )
        })
        .prop_map(
            |(
                (
                    lag_ms,
                    floor_s,
                    extra,
                    plan_ms,
                    outages,
                    change,
                    cap_bps,
                    jitter,
                    lag_change,
                    timeline,
                    drift_ppm,
                    loop_gops,
                ),
                mode,
            )| Scenario {
                lag_ms,
                floor_s,
                max_s: floor_s + extra.min(40),
                plan_ms,
                outages,
                change,
                cap_bps,
                jitter,
                lag_change,
                timeline_jump: timeline.map(|t| t.0),
                timeline_back: timeline.and_then(|t| t.1),
                drift_ppm,
                loop_gops,
                mode,
            },
        )
}

fn run_scenario(sc: &Scenario) -> Sim {
    let t0 = Instant::now();
    let enc = Encoder::of(sc.mode, 900_000);
    let mut feed = Feed::live(t0, ms(sc.lag_ms), 0, 1600);
    for &(from, len) in &sc.outages {
        feed = feed.without(from, from + len);
    }
    if let Some(from) = sc.timeline_jump {
        feed = feed.switch_encoder(from);
        if let Some(len) = sc.timeline_back {
            for f in &mut feed.frames {
                if f.1 >= from + len {
                    f.2 = 0;
                }
            }
        }
    }
    // Drift, a change of the lag (another input), and arrival jitter of up to 30 ms (order
    // kept).
    let mut last = t0;
    for (k, f) in feed.frames.iter_mut().enumerate() {
        let content = (f.0 - t0).as_nanos() as u64;
        f.0 = t0 + Duration::from_nanos(content - content / 1_000_000 * sc.drift_ppm);
        if let Some((from, delta)) = sc.lag_change
            && f.1 >= from
        {
            f.0 = if delta >= 0 {
                f.0 + ms(delta as u64)
            } else {
                f.0.checked_sub(ms((-delta) as u64)).unwrap_or(t0)
            };
        }
        f.0 += ms(sc.jitter[k % sc.jitter.len()]);
        f.0 = f.0.max(last);
        if sc.lag_change.is_some_and(|(from, _)| f.1 == from) {
            // The switch falls between this frame and the one before, also when the new
            // input delivers it at the same moment.
            f.0 = f.0.max(last + Duration::from_nanos(1));
            feed.switches.push(f.0);
        }
        last = f.0;
    }
    let settings = PlayoutSettings::new(secs(sc.floor_s), secs(sc.max_s), sc.cap_bps, ms(250), 200);
    let encoders = vec![
        Encoder::of(sc.mode, 900_000),
        Encoder::of(sc.mode, 900_000 + 90_000 * 7200),
    ];
    let mut s = Sim::with_encoders(settings, t0, feed, encoders);
    if let Some(gops) = sc.loop_gops {
        s.content = Box::new(move |n| n % (gops * GOP));
    }
    if let Some(plan_ms) = sc.plan_ms {
        let mut schedule = plan(1, &enc, t0 + ms(plan_ms));
        s.p.set_schedule(Some(schedule));
        s.run(t0 + secs(20));
        if let Some((frame, shift)) = sc.change {
            let base = schedule.anchor.at;
            let at = if shift >= 0 {
                base + ms(shift as u64)
            } else {
                base.checked_sub(ms((-shift) as u64)).unwrap_or(base)
            };
            schedule.generation = 2;
            schedule.next = Some((
                enc.key_of(frame),
                Anchor {
                    pts: enc.key_of(0),
                    at,
                    rate_ppb: 0,
                },
            ));
            s.p.set_schedule(Some(schedule));
        }
    }
    s.run(t0 + secs(120));
    s
}

/// On a plan that fits the window, with a source without gaps or loops, the keyframes on the
/// planned timeline go out within the tolerance of the plan once it is met (after the first
/// 20 s), also after a stretch on another timeline (10 s after the return).
fn on_plan_keyframes(sc: &Scenario, s: &Sim) -> Result<(), TestCaseError> {
    let delay_ms = sc.plan_ms.map(|p| p as i64 - sc.lag_ms as i64);
    let fits = delay_ms.is_some_and(|d| {
        d >= (sc.floor_s * 1000 + 500) as i64 && d <= (sc.max_s * 1000 - 1000) as i64
    });
    let steady = sc.outages.is_empty()
        && sc.change.is_none()
        && sc.lag_change.is_none()
        && sc.loop_gops.is_none()
        && sc.cap_bps == 20_000_000;
    if let (Some(plan_ms), true, true) = (sc.plan_ms, fits, steady) {
        let back = match (sc.timeline_jump, sc.timeline_back) {
            (Some(from), Some(len)) => Some(from + len),
            _ => None,
        };
        let on_plan = |n: u64| match (sc.timeline_jump, back) {
            (Some(from), Some(back)) => n < from || n >= back + 250,
            (Some(from), None) => n < from,
            _ => true,
        };
        for (n, t) in s.keyframes() {
            if n < 500 || !on_plan(n) {
                continue;
            }
            let planned = s.t0 + ms(plan_ms) + FRAME * n as u32;
            let error = if t > planned {
                t - planned
            } else {
                planned - t
            };
            prop_assert!(
                error <= ms(300),
                "keyframe {} off the plan by {:?}",
                n,
                error
            );
        }
    }
    Ok(())
}

/// Scenarios on a plan that fits the window, without gaps, loops or changes: only the
/// timeline (and a return to it), drift and jitter vary.
fn steady_scenario() -> impl Strategy<Value = Scenario> {
    (scenario(), 0u64..30_000).prop_map(|(mut sc, x)| {
        sc.outages.clear();
        sc.change = None;
        sc.lag_change = None;
        sc.loop_gops = None;
        sc.cap_bps = 20_000_000;
        let room = (sc.max_s - sc.floor_s) * 1000 - 1500;
        sc.plan_ms = Some(sc.lag_ms + sc.floor_s * 1000 + 500 + x % room);
        sc
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn the_buffer_exceeds_max_only_by_1s_at_a_source_jump_never_reorders_and_changes_only_at_keyframes(sc in scenario()) {
        let s = run_scenario(&sc);
        let lost = |n: u64| sc.outages.iter().any(|&(f, l)| n >= f && n < f + l);
        // Never held longer than the maximum, with one exception (a product decision): the
        // frame right before a source jump of more than 1 s (an outage, a switch to an input
        // that lags) may be held up to a second more. The cutter holds its last packets until
        // the PCR after the gap, and the buffer catches up in one step instead of dropping
        // frames.
        for &(n, t) in &s.out {
            let arrived = s.arrivals[&n];
            let before_gap = lost(n + 1)
                || s.arrivals.get(&(n + 1)).is_some_and(|&a| a - arrived > ms(500));
            let max = secs(sc.max_s) + if before_gap { secs(1) } else { Duration::ZERO };
            let held = t - arrived;
            prop_assert!(
                held <= max,
                "frame {} held {:?} > {:?} (max, + 1 s only before a source jump)",
                n,
                held,
                max
            );
        }
        // Never more than the byte cap (plus the GOP being received and played).
        let gop_bytes = 2 * ((PPF + 1) * TS_PACKET_SIZE * GOP as usize + 4 * TS_PACKET_SIZE);
        prop_assert!(s.max_bytes_seen <= s.p.settings().max_bytes + gop_bytes);
        // In order, whole GOPs (grid units), continuous counters and timestamps.
        let frames = s.frames();
        let starts = s.starts();
        let unit_of = |n: u64| starts.range(..=n).next_back().copied().unwrap_or(0);
        for w in frames.windows(2) {
            prop_assert!(w[1] > w[0], "frame {} after {}", w[1], w[0]);
            // A change of content lands on a keyframe, unless the input itself lost the
            // frames in between.
            if w[1] != w[0] + 1 && !(w[0] + 1..w[1]).all(lost) {
                prop_assert!(starts.contains(&w[1]), "change from {} to {} not at a keyframe", w[0], w[1]);
            }
        }
        prop_assert_eq!(cc_errors(&s.bytes), 0);
        // Timestamps continuous: video PTS always forward, PCR always forward, in steps of at
        // most a second where the content continues, and never further than the content
        // left out (lost by the input, or skipped to keep the delay) where it does not.
        prop_assert_eq!(pts_backward(&s.bytes), None);
        let played: std::collections::BTreeSet<u64> = frames.iter().copied().collect();
        for w in pcr_trace(&s.bytes).windows(2) {
            let step = w[1].2.signed_ticks_since(w[0].2);
            prop_assert!(step > 0, "PCR went back after frame {:?}", w[0].0);
            let left_out = match (w[0].0, w[1].1) {
                (Some(a), Some(b)) if b > a => (a + 1..b).filter(|n| !played.contains(n)).count(),
                _ => 0,
            };
            let limit = 27_000_000 * 11 / 10 + left_out as i64 * 1_080_000;
            prop_assert!(
                step <= limit,
                "PCR step of {} ms after frame {:?} (next {:?})",
                step / 27_000,
                w[0].0,
                w[1].1
            );
        }
        // Nothing lost but whole GOPs (or the rest of a GOP the input lost frames of): every
        // GOP that went out starts at its keyframe (unless the input lost it), and is complete
        // when its input was.
        let last = frames.last().copied().unwrap_or(0);
        for &n in &frames {
            let gop = unit_of(n);
            prop_assert!(played.contains(&gop) || lost(gop), "frame {} without its keyframe", n);
        }
        // GOPs cut short to stay within the maximum are counted.
        let mut cut_short = 0;
        for gop in played.iter().filter(|n| starts.contains(n)) {
            let end = s.start_from(gop + 1);
            if end > last {
                continue;
            }
            // A jump of the source timeline inside a GOP ends it there, like a loss.
            let jumps = [
                sc.timeline_jump,
                sc.timeline_jump.zip(sc.timeline_back).map(|(f, l)| f + l),
            ];
            let jumped = jumps.iter().flatten().any(|&j| j > *gop && j < end);
            // So does a loop point (on the PCR grid a jump back is no grid packet).
            let looped = sc.loop_gops.is_some_and(|g| (gop + 1..end).any(|n| n % (g * GOP) == 0));
            let complete_in = !jumped && !looped && (*gop..end).all(|n| !lost(n));
            if complete_in && !(*gop..end).all(|n| played.contains(&n)) {
                cut_short += 1;
            }
        }
        prop_assert!(cut_short <= s.p.counters().max_cuts, "{} GOPs incomplete", cut_short);
        // The output never stops for good (a loop, a jump, an overlap): what arrived early
        // enough to be played within the maximum went out, or something at most 12 s of
        // arrivals before it (or the maximum and 2 s: a drop step onto the plan skips the
        // input for as long as the queue in front of it plays, and the feed may end first).
        // Not checked when the first keyframe after the input switch is a loop point: that
        // looks exactly like a switch to an input that lags by the loop, and such an overlap
        // is dropped for up to the maximum.
        let ambiguous = match (sc.loop_gops, sc.lag_change) {
            (Some(gops), Some((from, _))) => s.start_from(from).is_multiple_of(gops * GOP),
            _ => false,
        };
        let horizon = s.t0 + secs(120 - sc.max_s - 2);
        let last_in = s
            .arrivals
            .iter()
            .filter(|&(&n, &a)| a <= horizon && !lost(n))
            .map(|(_, &a)| a)
            .max();
        let last_out = s.out.iter().filter_map(|(n, _)| s.arrivals.get(n)).max();
        if let Some(last_in) = last_in.filter(|_| !ambiguous) {
            prop_assert!(
                last_out.is_some_and(|&o| o + secs(12).max(secs(sc.max_s + 2)) >= last_in),
                "output stopped: last played arrived {:?}, last in {:?}",
                last_out.map(|&o| o - s.t0),
                last_in - s.t0
            );
        }
        on_plan_keyframes(&sc, &s)?;
    }

    #[test]
    fn keyframes_on_the_planned_timeline_go_out_on_the_plan(sc in steady_scenario()) {
        let s = run_scenario(&sc);
        on_plan_keyframes(&sc, &s)?;
        assert_clean_output(&s);
    }
}

/// A source that loops (a file input, a looping fallback) every 10 s, without an input
/// switch, for 100 s.
fn looping(plan_at: Option<Duration>) -> Sim {
    let t0 = Instant::now();
    let enc = Encoder::new();
    let mut s = Sim::new(settings(2.0, 30), t0, Feed::live(t0, secs(0), 0, 2500));
    s.content = Box::new(|n| n % 250);
    if let Some(at) = plan_at {
        s.p.set_schedule(Some(plan(1, &enc, t0 + at)));
    }
    s.run(t0 + secs(110));
    s
}

/// Every frame of every loop went out, in order, each loop right after the one before.
fn assert_loops_play_through(s: &Sim) {
    let frames = s.frames();
    assert_eq!(frames.first(), Some(&0));
    assert_eq!(frames.last(), Some(&2498), "output stopped");
    assert!(
        frames.windows(2).all(|w| w[1] == w[0] + 1),
        "lost or repeated frames"
    );
    let t = |n: u64| s.out.iter().find(|x| x.0 == n).unwrap().1;
    for k in 1..10 {
        let pause = t(250 * k) - t(250 * k - 1);
        assert!(pause.abs_diff(FRAME) < ms(5), "loop {k}: {pause:?}");
    }
    assert_eq!(s.p.counters().timeline_jumps, 9);
    assert_eq!(s.p.counters().overlaps, 0);
    assert_clean_output(s);
}

#[test]
fn a_looping_source_keeps_playing() {
    let s = looping(None);
    assert_loops_play_through(&s);
    assert_eq!(s.p.facts().state, AlignState::NoPlan);
}

#[test]
fn a_looping_source_keeps_playing_with_a_plan() {
    let s = looping(Some(ms(5_000)));
    assert_loops_play_through(&s);
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::DifferentSource, "{f:?}");
    assert_eq!(f.reason, Some(AlignReason::TimelineJump));
}

#[test]
fn an_input_that_lags_more_than_the_maximum_plays_on_at_once() {
    // At 40 s the stream switches to an input 30 s behind: its content was played already
    // and, with a maximum of 8 s, it could never catch up. Rather than leave the output
    // silent, it is played on as another timeline at once.
    let t0 = Instant::now();
    let mut feed = Feed::live(t0, secs(0), 0, 2000);
    feed.switches.push(t0 + secs(40));
    let mut s = Sim::new(settings(2.0, 8), t0, feed);
    s.content = Box::new(|n| if n < 1000 { n } else { n - 750 });
    s.run(t0 + secs(85));
    let c = s.p.counters();
    assert_eq!((c.overlaps, c.timeline_jumps), (0, 1), "{c:?}");
    let frames = s.frames();
    assert_eq!(frames.first(), Some(&0));
    assert!(frames.windows(2).all(|w| w[1] == w[0] + 1));
    assert!(frames.contains(&1998));
    assert_clean_output(&s);
}

#[test]
fn an_overlap_that_lasts_longer_than_the_maximum_is_played_on() {
    // At 40 s the stream switches to an input 6 s behind that delivers at half speed: the
    // overlap would last 12 s of arrival. It is dropped for the maximum (8 s), then played
    // on as another timeline.
    let t0 = Instant::now();
    let mut feed = Feed::live(t0, secs(0), 0, 1000);
    feed.frames
        .extend((1000..1500u64).map(|n| (t0 + secs(40) + ms(80) * (n - 1000) as u32, n, 0)));
    feed.switches.push(t0 + secs(40));
    let mut s = Sim::new(settings(2.0, 8), t0, feed);
    s.content = Box::new(|n| if n < 1000 { n } else { n - 150 });
    s.run(t0 + secs(85));
    let c = s.p.counters();
    assert_eq!((c.overlaps, c.timeline_jumps), (5, 1), "{c:?}");
    let frames = s.frames();
    assert!(frames.contains(&999) && frames.contains(&1125) && frames.contains(&1498));
    assert!(!frames.iter().any(|n| (1000..1125).contains(n)));
    assert_clean_output(&s);
}

#[test]
fn back_on_the_planned_timeline_after_a_backup_on_another() {
    // Frames 750..1250 come from a backup on another timeline (an hour further on), then the
    // primary is back: the buffer steps onto the unchanged plan by itself.
    let t0 = Instant::now();
    let enc = Encoder::new();
    let frames: Vec<(Instant, u64, usize)> = (0..2500u64)
        .map(|k| {
            (
                t0 + FRAME * k as u32,
                k,
                usize::from((750..1250).contains(&k)),
            )
        })
        .collect();
    let mut feed = Feed::new(frames);
    feed.switches = vec![t0 + FRAME * 750, t0 + FRAME * 1250];
    let mut s = Sim::with_encoders(
        settings(3.0, 45),
        t0,
        feed,
        vec![Encoder::new(), Encoder::with_base(900_000 + 90_000 * 3600)],
    );
    let schedule = plan(1, &enc, t0 + ms(5_500));
    s.p.set_schedule(Some(schedule));
    s.run(t0 + secs(30));
    assert_eq!(s.p.facts().state, AlignState::Aligned);
    s.run(t0 + secs(45));
    assert_eq!(s.p.facts().state, AlignState::DifferentSource);
    s.run(t0 + secs(100));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::Aligned, "{f:?}");
    assert!(f.error_ns.unwrap().abs() < 5_000_000);
    // Every keyframe of the primary after its return goes out on the plan: as far from
    // keyframe 0 (which went out on the plan) as their content.
    let k = s.keyframes();
    for (n, t) in k.range(1250..) {
        let d = (*t - k[&0]).abs_diff(FRAME * *n as u32);
        assert!(d < ms(1), "keyframe {n} off the plan by {d:?}");
    }
    assert_eq!(s.p.counters().timeline_jumps, 2);
    assert!(s.frames().windows(2).all(|w| w[1] == w[0] + 1));
    assert_clean_output(&s);
}

/// PID of the SCTE-35 cues in [`scte35_cues_follow_the_fold_of_a_loop`].
const CUE_PID: u16 = 0x1F4;

/// The synthetic program's PMT with an SCTE-35 stream added.
fn pmt_with_cues() -> Vec<u8> {
    use gammity_ts::{Pmt, PmtStream, SectionPacketizer};
    let stream = |stream_type, pid| PmtStream {
        stream_type,
        pid,
        descriptors: Vec::new(),
    };
    let pmt = Pmt {
        program_number: 1,
        version: 0,
        current_next: true,
        section_number: 0,
        last_section_number: 0,
        pcr_pid: VIDEO_PID,
        program_descriptors: Vec::new(),
        streams: vec![
            stream(0x1B, VIDEO_PID),
            stream(0x03, crate::stable::synth::AUDIO_PID),
            stream(0x86, CUE_PID),
        ],
    };
    let mut out = Vec::new();
    let section = pmt.to_section().expect("PMT");
    SectionPacketizer::new(crate::stable::synth::PMT_PID)
        .expect("PID")
        .packetize(&section, 0, &mut out);
    out
}

/// One packet with a `time_signal` cue for source PTS `pts`.
fn cue_packet(pts: u64) -> Vec<u8> {
    use gammity_ts::scte35::{SpliceCommand, SpliceInfoSection};
    let section = SpliceInfoSection::new(SpliceCommand::TimeSignal(Some(pts)))
        .to_bytes()
        .expect("cue");
    let mut p = vec![0xFF; TS_PACKET_SIZE];
    p[..4].copy_from_slice(&[0x47, 0x40 | (CUE_PID >> 8) as u8, CUE_PID as u8, 0x10]);
    p[4] = 0;
    p[5..5 + section.len()].copy_from_slice(&section);
    p
}

#[test]
fn scte35_cues_follow_the_fold_of_a_loop() {
    // A 10 s loop: from frame 250 on the output timestamps are folded. A cue sent with frame
    // 300 names the picture of frame 310 (content frame 60 of the loop): after the fold it
    // must still name that picture.
    let t0 = Instant::now();
    let mut enc = Encoder::new();
    let mut p = Playout::new(settings(2.0, 30), t0);
    let mut out = Vec::new();
    for n in 0..600u64 {
        let frame = enc.frame_tagged(n % 250, n);
        let mut data = Vec::new();
        let mut pmt_done = false;
        for packet in frame.as_chunks::<TS_PACKET_SIZE>().0 {
            if TsPacket::new(packet).pid() == crate::stable::synth::PMT_PID {
                if !pmt_done {
                    data.extend_from_slice(&pmt_with_cues());
                    pmt_done = true;
                }
            } else {
                data.extend_from_slice(packet);
            }
        }
        if n == 300 {
            data.extend_from_slice(&cue_packet(enc.pts_of(60)));
        }
        let at = t0 + FRAME * n as u32;
        p.push(&data, at, &mut |_| 0);
        p.play(at, |run| out.extend_from_slice(run));
    }
    p.play(t0 + secs(60), |run| out.extend_from_slice(run));
    assert_eq!(p.counters().timeline_jumps, 2);
    // The output PTS of every frame, and the cue.
    let mut pts_of = BTreeMap::new();
    let mut last_pts = None;
    let mut splice = None;
    for packet in out.as_chunks::<TS_PACKET_SIZE>().0 {
        if let Some(pts) = video_pts(packet) {
            last_pts = Some(pts);
        }
        if let (Some(n), Some(pts)) = (tag(packet), last_pts) {
            pts_of.entry(n).or_insert(pts);
        }
        let t = TsPacket::new(packet);
        if t.pid() == CUE_PID {
            let payload = t.payload().expect("payload");
            let section = gammity_ts::scte35::SpliceInfoSection::parse(&payload[1..])
                .expect("a valid cue (CRC)");
            splice = section.splice_pts();
        }
    }
    let target = pts_of[&310];
    assert_ne!(target, enc.pts_of(60), "the timestamps were folded");
    assert_eq!(splice, Some(target), "the cue names the picture it named");
}

#[test]
fn pat_and_pmt_go_out_during_an_output_gap() {
    // An outage of 3.6 s (frames 410..500): the output pauses for as long, and the PAT and
    // PMT go out every 400 ms in between (counters continuing), without a PCR.
    let t0 = Instant::now();
    let mut s = Sim::new(
        settings(3.0, 30),
        t0,
        Feed::live(t0, secs(0), 0, 1000).without(410, 490),
    );
    s.run(t0 + secs(45));
    let t = |n: u64| s.out.iter().find(|x| x.0 == n).unwrap().1;
    let (from, to) = (t(409), t(500));
    let in_gap: Vec<Instant> = s
        .pats
        .iter()
        .copied()
        .filter(|&a| a > from && a < to)
        .collect();
    assert!(in_gap.len() >= 7, "{} PATs in the gap", in_gap.len());
    // The first one 400 ms after the last packet of frame 409 (timed up to a PCR interval
    // after its first), then every 400 ms.
    assert!(in_gap[0] - from <= ms(700), "{:?}", in_gap[0] - from);
    let mut last = in_gap[0];
    for &a in &in_gap {
        assert!(a - last <= ms(450), "{:?} without a PAT", a - last);
        last = a;
    }
    assert!(to - last <= ms(850));
    assert!(s.p.counters().psi_repeats >= 7);
    // No PCR was invented: none between the last packets of 409 and frame 500.
    assert!(
        !s.pcrs
            .iter()
            .any(|&a| a > from + ms(100) && a < to - ms(100)),
        "a PCR in the gap"
    );
    assert_clean_output(&s);
}

#[test]
fn a_gop_cut_short_is_not_played_again_when_it_comes_again() {
    // A switch to an input 1.09 s ahead lands on the loop point of a 14 s loop, with a
    // maximum of 14 s: GOP 325 is cut short at the maximum after two frames, and when the
    // loop brings that GOP again its keyframe overlaps what went out by less than the
    // contiguity tolerance. It still counts as an overlap: the output never goes back.
    let sc = Scenario {
        lag_ms: 0,
        floor_s: 1,
        max_s: 14,
        plan_ms: Some(13_818),
        outages: vec![],
        change: None,
        cap_bps: 20_000_000,
        jitter: vec![0; 40],
        lag_change: Some((326, -1090)),
        timeline_jump: None,
        timeline_back: None,
        drift_ppm: 259,
        loop_gops: Some(14),
        mode: Mode::Video,
    };
    let s = run_scenario(&sc);
    assert!(s.p.counters().max_cuts >= 1, "{:?}", s.p.counters());
    assert_clean_output(&s);
}

#[test]
fn what_the_cutter_held_through_a_gap_longer_than_the_maximum_is_dropped() {
    // An outage of 12 s with a maximum of 8 s: the cutter holds the last packets before it
    // until the PCR after it. They never go out later than the maximum plus the 1 s exception
    // at a source jump after they arrived.
    for (from, to) in [(410, 710), (400, 700), (424, 724)] {
        let t0 = Instant::now();
        let mut s = Sim::new(
            settings(2.0, 8),
            t0,
            Feed::live(t0, secs(0), 0, 1200).without(from, to),
        );
        s.run(t0 + secs(60));
        for &(n, t) in &s.out {
            let held = t - s.arrivals[&n];
            assert!(
                held <= secs(9),
                "frame {n} held {held:?} > max + 1 s jump exception"
            );
        }
        let frames = s.frames();
        assert!(frames.contains(&(from - 2)) && frames.contains(&(to.div_ceil(GOP) * GOP)));
        assert_clean_output(&s);
    }
}

#[test]
fn zz_probe() {
    let sc = Scenario {
        lag_ms: 0,
        floor_s: 1,
        max_s: 22,
        plan_ms: Some(32998),
        outages: vec![],
        change: None,
        cap_bps: 20_000_000,
        jitter: vec![0; 40],
        lag_change: None,
        timeline_jump: Some(276),
        timeline_back: Some(180),
        drift_ppm: 40,
        loop_gops: Some(32),
        mode: Mode::Video,
    };
    let s = run_scenario(&sc);
    for (n, t) in s.keyframes() {
        eprintln!("key {n} at {:?} arr {:?}", t - s.t0, s.arrivals[&n] - s.t0);
    }
    eprintln!("{:?}", s.p.counters());
}

#[test]
fn a_forward_jump_below_far_is_another_source_too() {
    // At frame 750 the encoder restarts with timestamps 50 s further on: not far (the far
    // threshold is the maximum and a minute), but more than the maximum and a forward jump
    // the cutter saw. That is another source, not a plan the buffer is ahead of.
    let t0 = Instant::now();
    let enc = Encoder::new();
    let mut s = Sim::with_encoders(
        settings(3.0, 30),
        t0,
        Feed::live(t0, secs(0), 0, 1500).switch_encoder(750),
        vec![Encoder::new(), Encoder::with_base(900_000 + 90_000 * 50)],
    );
    s.p.set_schedule(Some(plan(1, &enc, t0 + ms(5_500))));
    s.run(t0 + secs(50));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::DifferentSource, "{f:?}");
    assert_eq!(f.reason, Some(AlignReason::TimelineJump));
    assert_eq!(s.p.counters().timeline_jumps, 1);
    assert_clean_output(&s);
}

// --- the memory budget -----------------------------------------------------------------------

/// A buffer with `schedule` that holds `delay` after the live edge, on the shared `budget`.
fn budgeted(budget: &AlignBudget, t0: Instant, delay: u64) -> Sim {
    let enc = Encoder::new();
    let mut sim = Sim::new(settings(2.0, 60), t0, Feed::live(t0, secs(0), 0, 4000));
    sim.p.set_budget(Some(budget));
    sim.p.set_schedule(Some(plan(1, &enc, t0 + secs(delay))));
    sim
}

#[test]
fn a_buffer_that_does_not_fit_the_budget_plays_with_its_floor_and_comes_back() {
    let t0 = Instant::now();
    // The stream is about 19 kB/s: 25 s are about 470 kB.
    let budget = AlignBudget::new(200_000);
    let mut s = budgeted(&budget, t0, 25);
    s.run(t0 + secs(60));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::NoMemory, "{f:?}");
    assert!(s.p.no_memory());
    assert!(f.delay.unwrap() < secs(5), "{:?}", f.delay);
    assert!(f.buffer_bytes <= 200_000, "{}", f.buffer_bytes);
    // The plan is kept while it waits.
    assert_eq!(s.p.schedule().map(|x| x.generation), Some(1));
    assert_clean_output(&s);
    // Memory comes back: the buffer returns to the plan.
    budget.set_cap(2_000_000);
    s.run(t0 + secs(180));
    let f = s.p.facts();
    assert_eq!(f.state, AlignState::Aligned, "{f:?}");
    assert!(
        f.delay.unwrap().abs_diff(secs(25)) < ms(100),
        "{:?}",
        f.delay
    );
    assert!(!s.p.no_memory());
}

#[test]
fn the_budget_is_shared_so_the_second_buffer_is_the_one_that_goes_short() {
    let t0 = Instant::now();
    // Each stream needs about 190 kB for 10 s; the budget holds about one and a half.
    let budget = AlignBudget::new(300_000);
    let mut a = budgeted(&budget, t0, 10);
    let mut b = budgeted(&budget, t0, 10);
    a.run(t0 + secs(30));
    b.run(t0 + secs(30));
    assert_eq!(a.p.facts().state, AlignState::Aligned, "{:?}", a.p.facts());
    assert_eq!(b.p.facts().state, AlignState::NoMemory, "{:?}", b.p.facts());
    assert!(budget.used() <= 300_000 + 100_000, "{}", budget.used());
    // The first one stops: its memory is free and the second comes back to its plan.
    drop(a);
    b.run(t0 + secs(120));
    assert_eq!(b.p.facts().state, AlignState::Aligned, "{:?}", b.p.facts());
    assert_eq!(budget.used(), b.p.bytes());
}

#[test]
fn a_buffer_within_the_budget_and_one_without_a_budget_are_unchanged() {
    let t0 = Instant::now();
    let budget = AlignBudget::new(10_000_000);
    let mut s = budgeted(&budget, t0, 25);
    s.run(t0 + secs(60));
    assert_eq!(s.p.facts().state, AlignState::Aligned);
    assert_eq!(budget.used(), s.p.bytes());
    s.p.set_budget(None);
    assert_eq!(budget.used(), 0);
    s.run(t0 + secs(80));
    assert_eq!(s.p.facts().state, AlignState::Aligned);
}

#[test]
fn a_budget_smaller_than_every_floor_still_plays_with_the_floors() {
    let t0 = Instant::now();
    let budget = AlignBudget::new(1);
    let mut s = budgeted(&budget, t0, 2);
    s.run(t0 + secs(30));
    assert_clean_output(&s);
    let f = s.p.facts();
    assert!(
        f.delay.unwrap().abs_diff(secs(2)) < ms(100),
        "{:?}",
        f.delay
    );
    assert!(!s.out.is_empty());
}

/// A looping radio source whose content, joined again after an outage and a skip, lands one
/// frame before where the output left it (the content of frame 553 is that of frame 278, and
/// frame 279 went out last): the output timestamps fold there, the PCR never goes back.
#[test]
fn content_joined_a_frame_back_after_a_skip_folds_the_timestamps() {
    let sc = Scenario {
        lag_ms: 2835,
        floor_s: 3,
        max_s: 33,
        plan_ms: Some(27_522),
        outages: vec![(280, 144)],
        change: Some((875, 642)),
        cap_bps: 20_000_000,
        jitter: vec![
            2, 29, 18, 0, 9, 18, 29, 28, 16, 10, 29, 14, 8, 7, 12, 2, 21, 16, 1, 6, 28, 20, 24, 1,
            17, 18, 7, 23, 28, 28, 21, 28, 4, 10, 12, 14, 28, 15, 24, 28,
        ],
        lag_change: None,
        timeline_jump: Some(1338),
        timeline_back: Some(311),
        drift_ppm: 215,
        loop_gops: Some(11),
        mode: Mode::Audio,
    };
    let s = run_scenario(&sc);
    let frames = s.frames();
    let at = frames
        .iter()
        .position(|&n| n == 279)
        .expect("frame 279 played");
    assert_eq!(frames.get(at + 1), Some(&553));
    for w in pcr_trace(&s.bytes).windows(2) {
        let step = w[1].2.signed_ticks_since(w[0].2);
        assert!(step > 0, "PCR went back after frame {:?}", w[0].0);
    }
    assert_eq!(cc_errors(&s.bytes), 0);
}
