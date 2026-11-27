//! The history ring of the stats hub: one bucket per minute for the last hour.
//!
//! The hub feeds [`History::record`] once per second. Every [`BUCKET_SECONDS`] samples the
//! bucket closes and is stored (the oldest bucket falls off after [`MAX_BUCKETS`]). Memory is
//! bounded: a bucket holds five fleet numbers plus a row for each stream that had a problem in
//! that minute. Streams without continuity errors and without signal loss are left out, so a
//! healthy fleet of 500 channels costs nothing per minute.
//!
//! How a minute is summarised:
//!
//! - `onair` is the value of the last second, `errors` the highest number of streams in error,
//!   `clients` and the bit rates are averages over the minute;
//! - per stream `cc_errors` is the sum of continuity errors, `no_signal_seconds` the seconds
//!   the stream was in the `error` state and `avg_bitrate_bps` the mean outgoing bit rate.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use crate::dto::{HistoryBucket, HistoryFleet, HistoryStream};

/// Samples (ticks of one second) per bucket.
pub const BUCKET_SECONDS: u32 = 60;
/// Buckets kept: one hour.
pub const MAX_BUCKETS: usize = 60;

/// What one stream did during one second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSecond<'a> {
    /// Stream id.
    pub id: &'a str,
    /// New continuity errors since the previous second.
    pub cc_delta: u64,
    /// The stream is in the `error` state.
    pub error: bool,
    /// Outgoing bit rate.
    pub bitrate_bps: u64,
}

/// Fleet numbers of one second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FleetSecond {
    /// Streams on air.
    pub onair: u32,
    /// Streams in error.
    pub errors: u32,
    /// Client sessions.
    pub clients: u32,
    /// Sum of the bit rates of the active inputs.
    pub in_bps: u64,
    /// Bits sent to clients and destinations during this second.
    pub out_bps: u64,
}

#[derive(Debug, Default)]
struct StreamAcc {
    cc: u64,
    no_signal: u32,
    bitrate_sum: u64,
}

#[derive(Debug, Default)]
struct Acc {
    ts_ms: u64,
    seconds: u32,
    onair_last: u32,
    errors_max: u32,
    clients_sum: u64,
    in_sum: u64,
    out_sum: u64,
    streams: HashMap<String, StreamAcc>,
}

/// The ring of closed buckets plus the bucket being filled.
#[derive(Debug, Default)]
pub struct History {
    buckets: VecDeque<Arc<HistoryBucket>>,
    acc: Acc,
}

impl History {
    /// An empty history.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one second. Returns the bucket when this second closed it.
    pub fn record(
        &mut self,
        now_ms: u64,
        fleet: FleetSecond,
        streams: &[StreamSecond<'_>],
    ) -> Option<Arc<HistoryBucket>> {
        let acc = &mut self.acc;
        if acc.seconds == 0 {
            acc.ts_ms = now_ms;
        }
        acc.seconds += 1;
        acc.onair_last = fleet.onair;
        acc.errors_max = acc.errors_max.max(fleet.errors);
        acc.clients_sum += u64::from(fleet.clients);
        acc.in_sum += fleet.in_bps;
        acc.out_sum += fleet.out_bps;
        for s in streams {
            // Only a stream that has something to report gets an accumulator, so a healthy
            // stream never allocates here.
            if s.cc_delta == 0 && !s.error && !acc.streams.contains_key(s.id) {
                continue;
            }
            let entry = acc.streams.entry(s.id.to_owned()).or_default();
            entry.cc += s.cc_delta;
            entry.no_signal += u32::from(s.error);
            entry.bitrate_sum += s.bitrate_bps;
        }
        if acc.seconds < BUCKET_SECONDS {
            return None;
        }
        let bucket = Arc::new(self.close());
        if self.buckets.len() >= MAX_BUCKETS {
            self.buckets.pop_front();
        }
        self.buckets.push_back(Arc::clone(&bucket));
        Some(bucket)
    }

    fn close(&mut self) -> HistoryBucket {
        let acc = std::mem::take(&mut self.acc);
        let seconds = u64::from(acc.seconds.max(1));
        let streams: BTreeMap<String, HistoryStream> = acc
            .streams
            .into_iter()
            .map(|(id, s)| {
                (
                    id,
                    HistoryStream {
                        cc_errors: u32::try_from(s.cc).unwrap_or(u32::MAX),
                        no_signal_seconds: s.no_signal,
                        // Mean over the whole minute. Seconds before the stream first had
                        // something to report count as zero; the figure sits next to the
                        // error cells and is only an indication.
                        avg_bitrate_bps: s.bitrate_sum / seconds,
                    },
                )
            })
            .collect();
        HistoryBucket {
            ts_ms: acc.ts_ms,
            seconds: acc.seconds,
            fleet: HistoryFleet {
                onair: acc.onair_last,
                errors: acc.errors_max,
                clients: u32::try_from(acc.clients_sum / seconds).unwrap_or(u32::MAX),
                in_bps: acc.in_sum / seconds,
                out_bps: acc.out_sum / seconds,
            },
            streams,
        }
    }

    /// The closed buckets of the last `minutes` minutes, oldest first.
    #[must_use]
    pub fn last(&self, minutes: usize) -> Vec<HistoryBucket> {
        let skip = self.buckets.len().saturating_sub(minutes);
        self.buckets
            .iter()
            .skip(skip)
            .map(|b| (**b).clone())
            .collect()
    }

    /// Number of closed buckets.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    /// True before the first minute closed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fleet(errors: u32) -> FleetSecond {
        FleetSecond {
            onair: 9,
            errors,
            clients: 4,
            in_bps: 8_000_000,
            out_bps: 2_000_000,
        }
    }

    fn feed(
        h: &mut History,
        n: u32,
        errors: u32,
        streams: &[StreamSecond<'_>],
    ) -> Option<Arc<HistoryBucket>> {
        let mut last = None;
        for i in 0..n {
            last = h.record(1_000 + u64::from(i) * 1000, fleet(errors), streams);
        }
        last
    }

    #[test]
    fn a_bucket_closes_after_sixty_seconds() {
        let mut h = History::new();
        assert!(feed(&mut h, BUCKET_SECONDS - 1, 0, &[]).is_none());
        assert!(h.is_empty());
        let bucket = h.record(0, fleet(0), &[]).expect("closed");
        assert_eq!(bucket.seconds, BUCKET_SECONDS);
        assert_eq!(bucket.fleet.onair, 9);
        assert_eq!(bucket.fleet.clients, 4);
        assert_eq!(bucket.fleet.in_bps, 8_000_000);
        assert_eq!(bucket.fleet.out_bps, 2_000_000);
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn only_streams_with_problems_are_stored() {
        let mut h = History::new();
        let streams = [
            StreamSecond {
                id: "ok",
                cc_delta: 0,
                error: false,
                bitrate_bps: 4_000_000,
            },
            StreamSecond {
                id: "bad",
                cc_delta: 2,
                error: false,
                bitrate_bps: 3_000_000,
            },
            StreamSecond {
                id: "dead",
                cc_delta: 0,
                error: true,
                bitrate_bps: 0,
            },
        ];
        let bucket = feed(&mut h, BUCKET_SECONDS, 1, &streams).expect("closed");
        assert_eq!(bucket.streams.len(), 2);
        assert!(!bucket.streams.contains_key("ok"));
        assert_eq!(bucket.streams["bad"].cc_errors, 120);
        assert_eq!(bucket.streams["bad"].avg_bitrate_bps, 3_000_000);
        assert_eq!(bucket.streams["dead"].no_signal_seconds, 60);
        assert_eq!(bucket.fleet.errors, 1);
    }

    #[test]
    fn the_ring_is_bounded_to_an_hour() {
        let mut h = History::new();
        for _ in 0..(MAX_BUCKETS + 25) {
            feed(&mut h, BUCKET_SECONDS, 0, &[]);
        }
        assert_eq!(h.len(), MAX_BUCKETS);
        assert_eq!(h.last(10).len(), 10);
        assert_eq!(h.last(500).len(), MAX_BUCKETS);
    }

    #[test]
    fn errors_are_the_peak_of_the_minute() {
        let mut h = History::new();
        for i in 0..BUCKET_SECONDS {
            let errors = u32::from(i == 30) * 3;
            h.record(u64::from(i), fleet(errors), &[]);
        }
        assert_eq!(h.last(1)[0].fleet.errors, 3);
    }
}
