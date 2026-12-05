//! Health of the inputs of a stream, for the failover controller.
//!
//! Every input that runs has an input monitor ([`InputMonitor`]): a task that subscribes to the
//! shared source and feeds an [`Analyzer`] with the raw TS. The subscription is what keeps the
//! source running, so starting and stopping monitors is how the stream task starts and stops
//! standby inputs. The analyzer publishes into the input's [`AnalyzerHandle`], which the API
//! reads as well.
//!
//! [`HealthProbe`] turns what the handle publishes into the failover [`Conditions`] of the
//! input. It is pure: the caller passes the time, so it is tested without a runtime.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::analyzer::{Analyzer, AnalyzerHandle, PsiSnapshot};
use crate::bus::RecvError;
use crate::registry::SourceRegistry;
use crate::source::{Demand, SourceFactory};
use crate::stream::backup::{Conditions, LowBitrate};

/// An input counts as `no_data` when no packet, or no elementary-stream packet, arrived for
/// this long. This is the default for local inputs (udp, dvb, file, stream); network inputs
/// default to [`NO_DATA_AFTER_NETWORK`] and the failover policy can override both.
pub const NO_DATA_AFTER: Duration = Duration::from_secs(1);

/// Default `no_data` window of network inputs (http, hls, srt, rtsp, rtmp): short TCP stalls
/// of a source are common there and recover by themselves.
pub const NO_DATA_AFTER_NETWORK: Duration = Duration::from_secs(2);

/// The data of an input counts as stalled once nothing (or no elementary-stream data) arrived
/// for this long, before the `no_data` window declares it failed. A stall of the input on air
/// can start the standby inputs (`start_delay`), so a network input with a long `no_data`
/// window still has a warm backup when it fails over.
pub const STALL_AFTER: Duration = Duration::from_millis(500);

/// An input counts as `cc_errors` with at least this many continuity errors per second.
pub const CC_ERRORS_PER_S: u64 = 10;

/// Time constant of the average bitrate the `low_bitrate` condition compares with.
const BITRATE_AVERAGE_S: f64 = 30.0;

/// One-second windows at the start of probing that do not count at all (a source that just
/// started often delivers a burst of buffered data first).
const BITRATE_SKIP_WINDOWS: u32 = 2;

/// One-second windows measured (after the skipped ones) before `low_bitrate` can hold (the
/// average must mean something first).
const BITRATE_WARMUP_WINDOWS: u32 = 5;

/// Wait before an input monitor subscribes again after its source bus closed.
const MONITOR_RETRY: Duration = Duration::from_secs(1);

/// The `scrambled` judgement of an input as seen after a processing stage (CAS-AD-7): a
/// descrambler writes whether packets stayed scrambled; the failover controller reads it
/// instead of the raw analyzer's flag for an input that has one.
///
/// It only means something while the input is on air (only then does the stage see its
/// packets). For an input that is not on air the judgement is unknown and never counts as
/// unhealthy. Lock-free; cloning shares the value.
#[derive(Debug, Clone, Default)]
pub struct HealthSignal(Arc<AtomicU8>);

const SIGNAL_UNKNOWN: u8 = 0;
const SIGNAL_CLEAR: u8 = 1;
const SIGNAL_SCRAMBLED: u8 = 2;

impl HealthSignal {
    /// A signal with an unknown judgement.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the judgement: `Some(true)` scrambled, `Some(false)` clear, `None` unknown.
    pub fn set_scrambled(&self, scrambled: Option<bool>) {
        let v = match scrambled {
            None => SIGNAL_UNKNOWN,
            Some(false) => SIGNAL_CLEAR,
            Some(true) => SIGNAL_SCRAMBLED,
        };
        self.0.store(v, Ordering::Relaxed);
    }

    /// The judgement: `Some(true)` scrambled, `Some(false)` clear, `None` unknown.
    pub fn scrambled(&self) -> Option<bool> {
        match self.0.load(Ordering::Relaxed) {
            SIGNAL_CLEAR => Some(false),
            SIGNAL_SCRAMBLED => Some(true),
            _ => None,
        }
    }
}

/// What a [`HealthProbe`] reads from an analyzer handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HealthSample {
    /// Packets analyzed.
    pub packets: u64,
    /// Elementary-stream packets analyzed.
    pub es_packets: u64,
    /// Continuity errors.
    pub cc_errors: u64,
    /// Scrambled packets in the last window.
    pub scrambled: bool,
    /// PAT and the PMT of the selected program are known.
    pub psi: bool,
}

impl HealthSample {
    /// Reads `handle`; `pnr` is the selected program (`None`: the first program of the PAT).
    pub fn read(handle: &AnalyzerHandle, pnr: Option<u16>) -> Self {
        Self {
            packets: handle.packets(),
            es_packets: handle.es_packets(),
            cc_errors: handle.cc_errors(),
            scrambled: handle.scrambled(),
            psi: handle.psi().is_some_and(|psi| program_known(&psi, pnr)),
        }
    }

    /// Takes the `scrambled` judgement from `signal` instead of the raw analyzer (CAS-AD-7):
    /// scrambled only while the input is on air and the signal says so.
    #[must_use]
    pub fn with_signal(mut self, signal: &HealthSignal, on_air: bool) -> Self {
        self.scrambled = on_air && signal.scrambled() == Some(true);
        self
    }
}

/// Whether the PAT and the PMT of the program (`pnr`, or the first program of the PAT) are
/// known.
pub fn program_known(psi: &PsiSnapshot, pnr: Option<u16>) -> bool {
    let Some(pat) = &psi.pat else {
        return false;
    };
    let number = match pnr {
        Some(n) => n,
        None => match pat.entries.iter().find(|e| e.program_number != 0) {
            Some(e) => e.program_number,
            None => return false,
        },
    };
    psi.pmt(number).is_some()
}

/// Derives [`Conditions`] from successive [`HealthSample`]s.
#[derive(Debug, Clone)]
pub struct HealthProbe {
    started: Instant,
    /// How long without data counts as `no_data`.
    no_data_after: Duration,
    last: HealthSample,
    data_at: Option<Instant>,
    es_at: Option<Instant>,
    cc_window: (Instant, u64),
    cc_bad: bool,
    low: LowBitrate,
    /// Start and packet count of the current bitrate window.
    rate_window: (Instant, u64),
    /// Average bitrate (bit/s), exponentially weighted over [`BITRATE_AVERAGE_S`].
    avg_bps: f64,
    windows: u32,
    /// Since when the bitrate is below the `low_bitrate` share of the average.
    low_since: Option<Instant>,
}

impl HealthProbe {
    /// Starts probing at `now`; `baseline` are the counters at that moment (handles keep their
    /// counters across restarts, so only growth counts).
    pub fn new(baseline: HealthSample, now: Instant) -> Self {
        Self {
            started: now,
            no_data_after: NO_DATA_AFTER,
            last: baseline,
            data_at: None,
            es_at: None,
            cc_window: (now, baseline.cc_errors),
            cc_bad: false,
            low: LowBitrate::default(),
            rate_window: (now, baseline.packets),
            avg_bps: 0.0,
            windows: 0,
            low_since: None,
        }
    }

    /// Sets how long without data counts as `no_data` (the failover policy can change live).
    pub fn set_no_data_after(&mut self, after: Duration) {
        self.no_data_after = after;
    }

    /// Sets when the input counts as `low_bitrate` (the failover policy can change live).
    pub fn set_low_bitrate(&mut self, low: LowBitrate) {
        self.low = low;
    }

    /// Updates the bitrate windows; returns whether the input is `low_bitrate` at `now`.
    #[allow(clippy::cast_precision_loss)]
    fn low_bitrate(&mut self, sample: &HealthSample, now: Instant) -> bool {
        let (since, base) = self.rate_window;
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= Duration::from_secs(1) {
            let secs = elapsed.as_secs_f64();
            let bps = sample.packets.saturating_sub(base) as f64 * 188.0 * 8.0 / secs;
            self.windows = self.windows.saturating_add(1);
            if self.windows <= BITRATE_SKIP_WINDOWS {
                self.rate_window = (now, sample.packets);
                return false;
            }
            let counted = self.windows - BITRATE_SKIP_WINDOWS;
            if counted > BITRATE_WARMUP_WINDOWS {
                let below = bps < self.avg_bps * f64::from(self.low.percent) / 100.0;
                if below {
                    self.low_since.get_or_insert(since);
                } else {
                    self.low_since = None;
                }
            }
            let alpha = if counted <= BITRATE_WARMUP_WINDOWS {
                1.0 / f64::from(counted)
            } else {
                (secs / BITRATE_AVERAGE_S).min(1.0)
            };
            self.avg_bps += alpha * (bps - self.avg_bps);
            self.rate_window = (now, sample.packets);
        }
        self.low_since
            .is_some_and(|t| now.saturating_duration_since(t) >= self.low.after)
    }

    /// When the data stopped, while the input is `no_data`: the last packet (or the last
    /// elementary-stream packet, whichever is older), or the start of probing if none came. A
    /// failover timer counts from there, so detecting the gap (the `no_data` window) does not delay
    /// the switch.
    pub fn no_data_since(&self, now: Instant) -> Option<Instant> {
        let stale = |at: Option<Instant>| match at {
            Some(t) if now.saturating_duration_since(t) < self.no_data_after => None,
            Some(t) => Some(t),
            None => Some(self.started),
        };
        match (stale(self.data_at), stale(self.es_at)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// When the data stopped, while it has been missing for at least [`STALL_AFTER`] (whether
    /// or not the `no_data` window has passed yet): like [`Self::no_data_since`], but without
    /// waiting for the window. `None` while data flows.
    pub fn stalled_since(&self, now: Instant) -> Option<Instant> {
        let last = match (self.data_at, self.es_at) {
            (Some(a), Some(b)) => a.min(b),
            _ => self.started,
        };
        (now.saturating_duration_since(last) >= STALL_AFTER).then_some(last)
    }

    /// Takes a new sample and returns the conditions at `now`.
    pub fn update(&mut self, sample: HealthSample, now: Instant) -> Conditions {
        if sample.packets > self.last.packets {
            self.data_at = Some(now);
        }
        if sample.es_packets > self.last.es_packets {
            self.es_at = Some(now);
        }
        let (since, base) = self.cc_window;
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= Duration::from_secs(1) {
            let errors = sample.cc_errors.saturating_sub(base);
            let secs = elapsed.as_secs_f64();
            #[allow(clippy::cast_precision_loss)]
            let rate = errors as f64 / secs;
            #[allow(clippy::cast_precision_loss)]
            let threshold = CC_ERRORS_PER_S as f64;
            self.cc_bad = rate >= threshold;
            self.cc_window = (now, sample.cc_errors);
        }
        let low_bitrate = self.low_bitrate(&sample, now);
        self.last = sample;
        let window = self.no_data_after;
        let fresh =
            |at: Option<Instant>| at.is_some_and(|t| now.saturating_duration_since(t) < window);
        Conditions {
            no_data: !fresh(self.data_at) || !fresh(self.es_at),
            no_psi: !sample.psi,
            scrambled: sample.scrambled,
            cc_errors: self.cc_bad,
            low_bitrate,
        }
    }
}

/// A running input monitor; dropping it stops the task (and with it the subscription).
#[derive(Debug)]
pub(crate) struct InputMonitor {
    cancel: CancellationToken,
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl InputMonitor {
    /// Starts a monitor of `factory`'s source that analyzes into `handle`. The handle's live
    /// state is cleared right away, so nothing stale from an earlier run is read as current.
    pub(crate) fn spawn(
        registry: &SourceRegistry,
        factory: Arc<dyn SourceFactory>,
        demand: Demand,
        handle: AnalyzerHandle,
        parent: &CancellationToken,
    ) -> Self {
        handle.clear_live();
        let cancel = parent.child_token();
        registry.tracker().spawn(run_monitor(
            registry.clone(),
            factory,
            demand,
            handle,
            cancel.clone(),
        ));
        Self { cancel }
    }
}

/// Feeds the raw TS of one source into an analyzer until cancelled.
async fn run_monitor(
    registry: SourceRegistry,
    factory: Arc<dyn SourceFactory>,
    demand: Demand,
    handle: AnalyzerHandle,
    cancel: CancellationToken,
) {
    let mut analyzer = Analyzer::new(handle.clone());
    // TR 101 290 expects what this input selects (a DVB adapter with a hardware PID filter
    // passes nothing else), not every program of the PAT.
    analyzer.set_tr101290_scope(crate::analyzer::Tr101290Scope {
        programs: demand.programs.clone(),
        pids: demand.pids.clone(),
    });
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    while !cancel.is_cancelled() {
        let mut sub = match registry.subscribe(&factory, demand.clone()) {
            Ok(sub) => sub,
            Err(e) => {
                tracing::debug!(source = %factory.key(), "input monitor cannot subscribe: {e}");
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(MONITOR_RETRY) => continue,
                }
            }
        };
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = tick.tick() => analyzer.tick(tokio::time::Instant::now()),
                received = sub.rx().recv() => match received {
                    Ok(chunk) => analyzer.feed_chunk(&chunk, tokio::time::Instant::now()),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                },
            }
        }
        analyzer.reset();
        tokio::select! {
            () = cancel.cancelled() => break,
            () = tokio::time::sleep(MONITOR_RETRY) => {}
        }
    }
    handle.clear_live();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_ts::{Pat, PatEntry, Pmt};

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn sample(packets: u64, es: u64, cc: u64, psi: bool) -> HealthSample {
        HealthSample {
            packets,
            es_packets: es,
            cc_errors: cc,
            scrambled: false,
            psi,
        }
    }

    #[test]
    fn no_data_after_a_second_without_packets_or_es() {
        let t0 = Instant::now();
        let mut p = HealthProbe::new(sample(100, 80, 0, false), t0);
        // Counters that do not grow are no data, even if they are large.
        assert!(p.update(sample(100, 80, 0, true), at(t0, 100)).no_data);
        let c = p.update(sample(200, 150, 0, true), at(t0, 200));
        assert!(!c.no_data);
        assert!(!c.no_psi);
        // Data stops: within a second still fine, after a second no data.
        assert!(!p.update(sample(200, 150, 0, true), at(t0, 1100)).no_data);
        assert!(p.update(sample(200, 150, 0, true), at(t0, 1200)).no_data);
        // The failure is dated back to the last packet.
        assert_eq!(p.no_data_since(at(t0, 1200)), Some(at(t0, 200)));
        // Only PSI keeps flowing (a stalled upstream with a carousel): still no data.
        p.update(sample(300, 150, 0, true), at(t0, 1300));
        assert!(p.update(sample(400, 150, 0, true), at(t0, 2300)).no_data);
        assert!(!p.update(sample(500, 160, 0, true), at(t0, 2400)).no_data);
    }

    #[test]
    fn a_stall_is_known_before_the_no_data_window() {
        let t0 = Instant::now();
        let mut p = HealthProbe::new(sample(0, 0, 0, true), t0);
        p.set_no_data_after(NO_DATA_AFTER_NETWORK);
        assert!(!p.update(sample(10, 10, 0, true), at(t0, 100)).no_data);
        assert_eq!(p.stalled_since(at(t0, 400)), None, "data is fresh");
        // 1.1 s without data: stalled, not yet no_data under the 2 s window.
        assert!(!p.update(sample(10, 10, 0, true), at(t0, 1200)).no_data);
        assert_eq!(p.stalled_since(at(t0, 1200)), Some(at(t0, 100)));
        assert_eq!(p.no_data_since(at(t0, 1200)), None);
        // Data again: no stall.
        assert!(!p.update(sample(20, 20, 0, true), at(t0, 1300)).no_data);
        assert_eq!(p.stalled_since(at(t0, 1300)), None);
        // Nothing ever arrived: stalled since probing began.
        let q = HealthProbe::new(sample(0, 0, 0, true), t0);
        assert_eq!(q.stalled_since(at(t0, 600)), Some(t0));
    }

    #[test]
    fn no_data_window_is_configurable_and_live() {
        let t0 = Instant::now();
        let mut p = HealthProbe::new(sample(0, 0, 0, true), t0);
        p.set_no_data_after(NO_DATA_AFTER_NETWORK);
        assert!(!p.update(sample(10, 10, 0, true), at(t0, 100)).no_data);
        // A 1.5 s stall is within the 2 s window of a network input ...
        assert!(!p.update(sample(10, 10, 0, true), at(t0, 1600)).no_data);
        // ... but beyond the 1 s window of a local input (changed live).
        p.set_no_data_after(NO_DATA_AFTER);
        assert!(p.update(sample(10, 10, 0, true), at(t0, 1600)).no_data);
        p.set_no_data_after(Duration::from_millis(3000));
        assert!(!p.update(sample(10, 10, 0, true), at(t0, 2900)).no_data);
        assert!(p.update(sample(10, 10, 0, true), at(t0, 3200)).no_data);
        assert_eq!(p.no_data_since(at(t0, 3200)), Some(at(t0, 100)));
    }

    #[test]
    fn scrambled_follows_the_stage_signal_when_there_is_one() {
        let t0 = Instant::now();
        let raw = HealthSample {
            scrambled: true,
            ..sample(100, 80, 0, true)
        };
        let signal = HealthSignal::new();
        // Unknown (no window judged yet) does not count as scrambled, raw flag or not.
        assert!(!raw.with_signal(&signal, true).scrambled);
        signal.set_scrambled(Some(false));
        assert!(
            !raw.with_signal(&signal, true).scrambled,
            "descrambled fine"
        );
        signal.set_scrambled(Some(true));
        let mut p = HealthProbe::new(sample(0, 0, 0, true), t0);
        assert!(
            p.update(raw.with_signal(&signal, true), at(t0, 100))
                .scrambled
        );
        // A standby input is not descrambled: its judgement is unknown, never unhealthy.
        assert!(!raw.with_signal(&signal, false).scrambled);
        let clear = HealthSample {
            scrambled: false,
            ..raw
        };
        assert!(
            clear.with_signal(&signal, true).scrambled,
            "stayed scrambled after the stage"
        );
    }

    #[test]
    fn cc_errors_per_second() {
        let t0 = Instant::now();
        let mut p = HealthProbe::new(sample(0, 0, 0, true), t0);
        assert!(!p.update(sample(10, 10, 5, true), at(t0, 1000)).cc_errors);
        assert!(p.update(sample(20, 20, 25, true), at(t0, 2000)).cc_errors);
        // The flag holds until the next full window.
        assert!(p.update(sample(30, 30, 25, true), at(t0, 2500)).cc_errors);
        assert!(!p.update(sample(40, 40, 26, true), at(t0, 3000)).cc_errors);
    }

    #[test]
    fn program_known_follows_pnr() {
        let mut psi = PsiSnapshot::default();
        assert!(!program_known(&psi, None));
        psi.pat = Some(Pat::new(
            1,
            0,
            vec![
                PatEntry {
                    program_number: 0,
                    pid: 0x10,
                },
                PatEntry {
                    program_number: 7,
                    pid: 0x100,
                },
                PatEntry {
                    program_number: 8,
                    pid: 0x200,
                },
            ],
        ));
        assert!(!program_known(&psi, None));
        psi.pmts.push(crate::analyzer::PmtEntry {
            pid: 0x200,
            pmt: Pmt {
                program_number: 8,
                version: 0,
                current_next: true,
                section_number: 0,
                last_section_number: 0,
                pcr_pid: 0x201,
                program_descriptors: Vec::new(),
                streams: Vec::new(),
            },
        });
        assert!(program_known(&psi, Some(8)));
        assert!(!program_known(&psi, Some(7)));
        // Without a pnr the first program of the PAT counts.
        assert!(!program_known(&psi, None));
    }

    #[test]
    fn low_bitrate_after_a_drop_below_half_of_the_average() {
        let t0 = Instant::now();
        let mut p = HealthProbe::new(sample(0, 0, 0, true), t0);
        p.set_low_bitrate(LowBitrate {
            percent: 50,
            after: Duration::from_secs(3),
        });
        // 1000 packets per second for 20 s (about 1.5 Mbit/s).
        let mut packets = 0;
        let mut ms = 0;
        let mut feed = |p: &mut HealthProbe, per_s: u64, secs: u64| {
            let mut last = Conditions::default();
            for _ in 0..secs * 10 {
                ms += 100;
                packets += per_s / 10;
                last = p.update(sample(packets, packets, 0, true), at(t0, ms));
            }
            last
        };
        assert!(!feed(&mut p, 1000, 20).low_bitrate);
        // A drop to 40 %: low after three seconds, not before.
        assert!(!feed(&mut p, 400, 2).low_bitrate);
        assert!(feed(&mut p, 400, 2).low_bitrate);
        // Back to normal.
        assert!(!feed(&mut p, 1000, 2).low_bitrate);
        // A dip to 60 % is not low.
        assert!(!feed(&mut p, 600, 6).low_bitrate);
    }
}
