//! Filtering and aggregation of session records: the `GET /stats/summary` maths.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::ops::ControlFlow;
use std::path::Path;

use super::store::{Order, Select, scan};
use super::zone::StatsZone;
use crate::dto::{SessionRecord, SessionSummary, SummaryRow, SummaryTotals};

/// Most groups a summary returns.
pub const MAX_GROUPS: usize = 20_000;

/// Conditions on a record; an empty list does not restrict. A record must match every
/// non-empty list (any value of the list will do).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Stream ids.
    pub streams: Vec<String>,
    /// User or token names.
    pub users: Vec<String>,
    /// Protocols (`http_ts`, `hls`, `dash`, `srt`, `rtmp`).
    pub protocols: Vec<String>,
    /// Client names: a known client (`settings.known_clients`) or the name a client claimed.
    pub clients: Vec<String>,
}

impl Filter {
    /// Whether `r` passes.
    #[must_use]
    pub fn matches(&self, r: &SessionRecord) -> bool {
        (self.streams.is_empty() || self.streams.contains(&r.stream))
            && (self.users.is_empty()
                || self
                    .users
                    .iter()
                    .any(|u| Some(u.as_str()) == r.user.as_deref()))
            && (self.protocols.is_empty() || self.protocols.contains(&r.protocol))
            && (self.clients.is_empty()
                || self.clients.iter().any(|c| {
                    Some(c.as_str()) == r.client.as_deref()
                        || Some(c.as_str()) == r.client_claimed.as_deref()
                }))
    }
}

/// What a summary groups by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dim {
    /// The calendar day the session ended on, in the zone of the summary.
    Day,
    /// The clock hour the session ended in, in the zone of the summary.
    Hour,
    /// The stream.
    Stream,
    /// The user or token.
    User,
    /// The delivery protocol.
    Protocol,
    /// The known client (`settings.known_clients`), else the name the client claimed.
    Client,
    /// The country of the client address (`settings.geoip`); sessions without one are grouped
    /// under the empty name.
    Country,
}

impl Dim {
    /// The name used in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Hour => "hour",
            Self::Stream => "stream",
            Self::User => "user",
            Self::Protocol => "protocol",
            Self::Client => "client",
            Self::Country => "country",
        }
    }

    /// Parses an API name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "day" => Self::Day,
            "hour" => Self::Hour,
            "stream" => Self::Stream,
            "user" => Self::User,
            "protocol" => Self::Protocol,
            "client" => Self::Client,
            "country" => Self::Country,
            _ => return None,
        })
    }
}

/// The values of one session along each dimension.
fn keys(r: &SessionRecord, end_ms: i64, dims: &[Dim], zone: &StatsZone) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![Vec::with_capacity(dims.len())];
    for dim in dims {
        let values: Vec<String> = match dim {
            Dim::Day => vec![zone.day_name(end_ms)],
            Dim::Hour => vec![zone.hour_name(end_ms)],
            Dim::Stream => vec![r.stream.clone()],
            Dim::User => vec![r.user.clone().unwrap_or_default()],
            Dim::Protocol => vec![r.protocol.clone()],
            Dim::Client => vec![
                r.client
                    .clone()
                    .or_else(|| r.client_claimed.clone())
                    .unwrap_or_default(),
            ],
            Dim::Country => vec![r.country.clone().unwrap_or_default()],
        };
        out = out
            .into_iter()
            .flat_map(|prefix| {
                values.iter().map(move |v| {
                    let mut k = prefix.clone();
                    k.push(v.clone());
                    k
                })
            })
            .collect();
    }
    out
}

/// The numbers of one group, collected while the records stream by.
#[derive(Debug, Default)]
struct Acc {
    sessions: u64,
    users: HashSet<String>,
    streams: HashSet<String>,
    watch_seconds: u64,
    bytes: u64,
    /// `(time, +1)` at a start and `(time, -1)` at an end.
    edges: Vec<(i64, i8)>,
}

impl Acc {
    fn add(&mut self, r: &SessionRecord, start_ms: i64, end_ms: i64) {
        self.sessions += 1;
        if let Some(u) = r.user.as_deref().filter(|u| !u.is_empty()) {
            self.users.insert(u.to_owned());
        }
        self.streams.insert(r.stream.clone());
        self.watch_seconds += r.duration_s;
        self.bytes += r.bytes;
        // A session that lasted less than a millisecond still counts as present for one.
        self.edges.push((start_ms, 1));
        self.edges.push((end_ms.max(start_ms + 1), -1));
    }

    fn peak(mut self_edges: Vec<(i64, i8)>) -> u64 {
        peak_concurrent(&mut self_edges)
    }

    fn average(&self) -> f64 {
        average(self.watch_seconds, self.sessions)
    }

    /// Bits per second over the watch time.
    fn bitrate(&self) -> u64 {
        if self.watch_seconds == 0 {
            return 0;
        }
        self.bytes.saturating_mul(8) / self.watch_seconds
    }
}

fn average(seconds: u64, sessions: u64) -> f64 {
    if sessions == 0 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let avg = seconds as f64 / sessions as f64;
    (avg * 10.0).round() / 10.0
}

/// The highest number of sessions open at the same moment, from their start (+1) and end (-1)
/// edges. A session that ends at the moment another starts does not overlap it.
#[must_use]
pub fn peak_concurrent(edges: &mut [(i64, i8)]) -> u64 {
    edges.sort_unstable();
    let mut now = 0i64;
    let mut peak = 0i64;
    for (_, delta) in edges.iter() {
        now += i64::from(*delta);
        peak = peak.max(now);
    }
    u64::try_from(peak).unwrap_or(0)
}

/// Streams the selected records and sums them per group; `Dim::Day` buckets by calendar day
/// of `zone`.
pub fn summarize(
    dir: &Path,
    select: &Select,
    dims: &[Dim],
    zone: &StatsZone,
) -> io::Result<(SessionSummary, u64)> {
    let mut groups: BTreeMap<Vec<String>, Acc> = BTreeMap::new();
    let mut total = Acc::default();
    let mut truncated = false;
    let report = scan(dir, select, Order::Asc, None, &mut |l| {
        total.add(&l.record, l.start_ms, l.end_ms);
        if !dims.is_empty() {
            for key in keys(&l.record, l.end_ms, dims, zone) {
                if let Some(acc) = groups.get_mut(&key) {
                    acc.add(&l.record, l.start_ms, l.end_ms);
                } else if groups.len() < MAX_GROUPS {
                    groups
                        .entry(key)
                        .or_default()
                        .add(&l.record, l.start_ms, l.end_ms);
                } else {
                    truncated = true;
                }
            }
        }
        ControlFlow::Continue(())
    })?;
    let rows = groups
        .into_iter()
        .map(|(key, acc)| {
            let mut row = SummaryRow {
                day: None,
                hour: None,
                stream: None,
                user: None,
                protocol: None,
                client: None,
                country: None,
                sessions: acc.sessions,
                unique_users: acc.users.len() as u64,
                watch_seconds: acc.watch_seconds,
                avg_watch_seconds: acc.average(),
                bytes: acc.bytes,
                streams: acc.streams.len() as u64,
                avg_bitrate_bps: acc.bitrate(),
                peak_concurrent: Acc::peak(acc.edges),
            };
            for (dim, value) in dims.iter().zip(key) {
                match dim {
                    Dim::Day => row.day = Some(value),
                    Dim::Hour => row.hour = Some(value),
                    Dim::Stream => row.stream = Some(value),
                    Dim::User => row.user = Some(value),
                    Dim::Protocol => row.protocol = Some(value),
                    Dim::Client => row.client = Some(value),
                    Dim::Country => row.country = Some(value),
                }
            }
            row
        })
        .collect();
    let totals = SummaryTotals {
        sessions: total.sessions,
        unique_users: total.users.len() as u64,
        watch_seconds: total.watch_seconds,
        avg_watch_seconds: total.average(),
        bytes: total.bytes,
        streams: total.streams.len() as u64,
        avg_bitrate_bps: total.bitrate(),
        peak_concurrent: Acc::peak(total.edges),
    };
    Ok((
        SessionSummary {
            from: super::record::rfc3339_ms(select.from_ms),
            to: super::record::rfc3339_ms(select.to_ms),
            time_zone: zone.name().to_owned(),
            group_by: dims.iter().map(|d| d.as_str().to_owned()).collect(),
            rows,
            totals,
            truncated,
        },
        report.corrupt_lines,
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::session_stats::record::{day_name, day_of};
    use crate::session_stats::store::Appender;
    use crate::session_stats::testutil::{DAY, line, record, temp_dir};

    #[test]
    fn peak_counts_overlap_and_not_touching_ends() {
        // a: 0..10, b: 5..15, c: 10..20 (starts as a ends), d: 30..40
        let mut edges = vec![
            (0, 1),
            (10, -1),
            (5, 1),
            (15, -1),
            (10, 1),
            (20, -1),
            (30, 1),
            (40, -1),
        ];
        assert_eq!(peak_concurrent(&mut edges), 2);
        let mut three = vec![(0, 1), (1, 1), (2, 1), (3, -1), (4, -1), (5, -1)];
        assert_eq!(peak_concurrent(&mut three), 3);
        assert_eq!(peak_concurrent(&mut []), 0);
        // Ends sort before starts at the same moment, so the count never goes negative.
        let mut same = vec![(5, 1), (5, -1), (5, 1), (5, -1)];
        assert_eq!(peak_concurrent(&mut same), 0);
    }

    #[test]
    fn filters_combine_with_and_and_match_any_value_of_a_list() {
        let r = record("news", "ann", 1_000_000, 10);
        let f = |s: &[&str], u: &[&str], pr: &[&str]| Filter {
            streams: s.iter().map(|x| (*x).to_owned()).collect(),
            users: u.iter().map(|x| (*x).to_owned()).collect(),
            protocols: pr.iter().map(|x| (*x).to_owned()).collect(),
            clients: Vec::new(),
        };
        assert!(f(&[], &[], &[]).matches(&r));
        assert!(f(&["x", "news"], &[], &[]).matches(&r));
        assert!(!f(&["x"], &[], &[]).matches(&r));
        assert!(f(&[], &["ann", "bob"], &["http_ts"]).matches(&r));
        assert!(!f(&[], &["bob"], &[]).matches(&r));
        assert!(!f(&[], &[], &["hls"]).matches(&r));
        // Known client names narrow like the other lists; a record without one never matches.
        let mut named = r.clone();
        named.client = Some("transcoder80".into());
        let by_client = Filter {
            clients: vec!["transcoder80".into(), "DVR server".into()],
            ..Filter::default()
        };
        assert!(by_client.matches(&named));
        assert!(!by_client.matches(&r));
    }

    #[test]
    fn a_summary_per_client_counts_streams_and_bandwidth() {
        let dir = temp_dir("summary-client");
        let base = 20_400 * DAY;
        let mut a1 = record("news", "", base + 100_000, 100);
        let mut a2 = record("sport", "", base + 200_000, 100);
        let mut a3 = record("news", "", base + 300_000, 100);
        let other = record("news", "", base + 400_000, 100);
        for r in [&mut a1, &mut a2, &mut a3] {
            r.client = Some("transcoder80".into());
            r.bytes = 1_250_000; // 10 Mbit over 100 s
        }
        write(&dir, &[a1, a2, a3, other]);
        let sel = Select {
            from_ms: base,
            to_ms: base + DAY,
            filter: Filter::default(),
        };
        let (by_client, _) = summarize(&dir, &sel, &[Dim::Client], &StatsZone::utc()).unwrap();
        let row = |name: &str| {
            by_client
                .rows
                .iter()
                .find(|r| r.client.as_deref() == Some(name))
                .unwrap()
        };
        assert_eq!(row("transcoder80").sessions, 3);
        assert_eq!(row("transcoder80").streams, 2);
        assert_eq!(row("transcoder80").bytes, 3_750_000);
        assert_eq!(row("transcoder80").avg_bitrate_bps, 100_000);
        // Sessions from an address that is not listed are grouped under the empty name.
        assert_eq!(row("").sessions, 1);
        assert_eq!(by_client.group_by, ["client"]);
        assert_eq!(by_client.totals.streams, 2);
    }

    #[test]
    fn a_summary_per_country_counts_viewers_and_groups_the_unknown_under_the_empty_name() {
        let dir = temp_dir("summary-country");
        let base = 20_400 * DAY;
        let mut nl1 = record("news", "ann", base + 100_000, 100);
        let mut nl2 = record("sport", "bob", base + 200_000, 100);
        let mut be = record("news", "cy", base + 300_000, 100);
        let unknown = record("news", "dee", base + 400_000, 100);
        nl1.country = Some("NL".into());
        nl2.country = Some("NL".into());
        be.country = Some("BE".into());
        write(&dir, &[nl1, nl2, be, unknown]);
        let sel = Select {
            from_ms: base,
            to_ms: base + DAY,
            filter: Filter::default(),
        };
        let (by_country, _) = summarize(&dir, &sel, &[Dim::Country], &StatsZone::utc()).unwrap();
        assert_eq!(by_country.group_by, ["country"]);
        let row = |code: &str| {
            by_country
                .rows
                .iter()
                .find(|r| r.country.as_deref() == Some(code))
                .unwrap()
        };
        assert_eq!(row("NL").sessions, 2);
        assert_eq!(row("NL").unique_users, 2);
        assert_eq!(row("BE").sessions, 1);
        assert_eq!(row("").sessions, 1);
        assert_eq!(by_country.totals.sessions, 4);
        assert_eq!(Dim::parse("country"), Some(Dim::Country));
    }

    fn write(dir: &Path, records: &[crate::dto::SessionRecord]) {
        let mut app = Appender::new();
        for r in records {
            let end = crate::session_stats::record::parse_rfc3339(&r.ended_at).unwrap();
            app.append(dir, day_of(end), &line(r)).unwrap();
        }
        app.close().unwrap();
    }

    #[test]
    fn summary_groups_and_counts() {
        let dir = temp_dir("summary");
        let base = 20_400 * DAY;
        // day 0: ann watches news 100 s and sport 50 s, overlapping; bob watches news 30 s.
        let mut a1 = record("news", "ann", base + 200_000, 100); // 100..200 s
        let a2 = record("sport", "ann", base + 160_000, 50); // 110..160
        let mut b1 = record("news", "bob", base + 150_000, 30); // 120..150
        // day 1: ann again, anonymous viewer.
        let mut a3 = record("news", "ann", base + DAY + 60_000, 60);
        let mut anon = record("news", "", base + DAY + 90_000, 40); // overlaps a3
        for r in [&mut a1, &mut a3] {
            r.bytes = 4000;
        }
        b1.protocol = "hls".into();
        anon.protocol = "hls".into();
        write(&dir, &[a1, a2, b1, a3, anon]);
        let sel = Select {
            from_ms: base,
            to_ms: base + 2 * DAY,
            filter: Filter::default(),
        };

        let (all, corrupt) = summarize(&dir, &sel, &[], &StatsZone::utc()).unwrap();
        assert_eq!(corrupt, 0);
        assert!(all.rows.is_empty());
        assert_eq!(all.totals.sessions, 5);
        assert_eq!(all.totals.unique_users, 2);
        assert_eq!(all.totals.watch_seconds, 100 + 50 + 30 + 60 + 40);
        assert_eq!(all.totals.avg_watch_seconds, 56.0);
        // ann news (100-200), ann sport (110-160) and bob (120-150) overlap at 120-150.
        assert_eq!(all.totals.peak_concurrent, 3);

        let (by_day, _) = summarize(&dir, &sel, &[Dim::Day], &StatsZone::utc()).unwrap();
        assert_eq!(by_day.rows.len(), 2);
        assert_eq!(by_day.rows[0].day, Some(day_name(day_of(base))));
        assert_eq!(by_day.rows[0].sessions, 3);
        assert_eq!(by_day.rows[0].unique_users, 2);
        assert_eq!(by_day.rows[0].peak_concurrent, 3);
        assert_eq!(by_day.rows[1].sessions, 2);
        assert_eq!(by_day.rows[1].peak_concurrent, 2);

        let (by_stream_user, _) =
            summarize(&dir, &sel, &[Dim::Stream, Dim::User], &StatsZone::utc()).unwrap();
        let row = |s: &str, u: &str| {
            by_stream_user
                .rows
                .iter()
                .find(|r| r.stream.as_deref() == Some(s) && r.user.as_deref() == Some(u))
                .unwrap()
        };
        assert_eq!(row("news", "ann").sessions, 2);
        assert_eq!(row("news", "ann").watch_seconds, 160);
        assert_eq!(row("news", "ann").avg_watch_seconds, 80.0);
        assert_eq!(row("news", "").sessions, 1);
        assert_eq!(row("news", "").unique_users, 0);
        assert_eq!(by_stream_user.group_by, ["stream", "user"]);

        // A session that took no time at all is still one viewer, for a moment.
        let mut blip = record("news", "carl", base + 5_000, 0);
        blip.started_at = blip.ended_at.clone();
        let dir2 = temp_dir("summary-blip");
        write(&dir2, &[blip]);
        let (one, _) = summarize(&dir2, &sel, &[], &StatsZone::utc()).unwrap();
        assert_eq!(one.totals.peak_concurrent, 1);

        let (by_protocol, _) = summarize(&dir, &sel, &[Dim::Protocol], &StatsZone::utc()).unwrap();
        assert_eq!(
            by_protocol
                .rows
                .iter()
                .find(|r| r.protocol.as_deref() == Some("hls"))
                .unwrap()
                .sessions,
            2
        );

        // A filter narrows both rows and totals.
        let mut narrowed = sel;
        narrowed.filter.users = vec!["ann".into()];
        let (ann, _) = summarize(&dir, &narrowed, &[Dim::Stream], &StatsZone::utc()).unwrap();
        assert_eq!(ann.totals.sessions, 3);
        assert_eq!(ann.rows.len(), 2);
    }

    #[test]
    fn days_follow_the_zone_and_a_dst_day_is_one_bucket() {
        let dir = temp_dir("zone-days");
        let ams = StatsZone::named("Europe/Amsterdam").unwrap();
        let ms = |t: &str| crate::session_stats::record::parse_rfc3339(t).unwrap();
        // Ends: 23:30 UTC on the 24th (already the 25th in Amsterdam, UTC+2), 22:30 UTC on the
        // 25th (23:30 local, UTC+1: still the 25th) and 23:30 UTC on the 25th (the 26th).
        let records: Vec<_> = [
            "2026-10-24T23:30:00Z",
            "2026-10-25T22:30:00Z",
            "2026-10-25T23:30:00Z",
        ]
        .into_iter()
        .map(|end| record("a", "u", ms(end), 60))
        .collect();
        write(&dir, &records);
        let sel = Select {
            from_ms: ms("2026-10-24T00:00:00Z"),
            to_ms: ms("2026-10-27T00:00:00Z"),
            filter: Filter::default(),
        };
        let (utc, _) = summarize(&dir, &sel, &[Dim::Day], &StatsZone::utc()).unwrap();
        assert_eq!(utc.time_zone, "UTC");
        let utc_days: Vec<_> = utc
            .rows
            .iter()
            .map(|r| (r.day.clone().unwrap(), r.sessions))
            .collect();
        assert_eq!(
            utc_days,
            [("2026-10-24".to_owned(), 1), ("2026-10-25".to_owned(), 2)]
        );
        let (local, _) = summarize(&dir, &sel, &[Dim::Day], &ams).unwrap();
        assert_eq!(local.time_zone, "Europe/Amsterdam");
        let local_days: Vec<_> = local
            .rows
            .iter()
            .map(|r| (r.day.clone().unwrap(), r.sessions))
            .collect();
        assert_eq!(
            local_days,
            [("2026-10-25".to_owned(), 2), ("2026-10-26".to_owned(), 1)]
        );
    }
}
