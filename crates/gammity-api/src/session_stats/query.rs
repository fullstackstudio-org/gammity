//! Filtering and aggregation of session records: the `GET /stats/summary` maths.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::ops::ControlFlow;
use std::path::Path;

use super::record::{day_name, day_of};
use super::store::{Order, Select, scan};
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
    /// Packages (a record matches when any of its packages is listed).
    pub packages: Vec<String>,
    /// Protocols (`http_ts`, `hls`, `dash`, `srt`, `rtmp`).
    pub protocols: Vec<String>,
    /// Country codes (upper case); an empty string stands for sessions without a known
    /// country.
    pub countries: Vec<String>,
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
            && (self.packages.is_empty() || self.packages.iter().any(|p| r.packages.contains(p)))
            && (self.protocols.is_empty() || self.protocols.contains(&r.protocol))
            && (self.countries.is_empty()
                || self
                    .countries
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(r.country.as_deref().unwrap_or(""))))
    }
}

/// What a summary groups by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dim {
    /// The UTC day the session ended on.
    Day,
    /// The stream.
    Stream,
    /// The user or token.
    User,
    /// The package of the stream (a session counts in each of them).
    Package,
    /// The delivery protocol.
    Protocol,
    /// The country of the client address.
    Country,
}

impl Dim {
    /// The name used in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Stream => "stream",
            Self::User => "user",
            Self::Package => "package",
            Self::Protocol => "protocol",
            Self::Country => "country",
        }
    }

    /// Parses an API name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "day" => Self::Day,
            "stream" => Self::Stream,
            "user" => Self::User,
            "package" => Self::Package,
            "protocol" => Self::Protocol,
            "country" => Self::Country,
            _ => return None,
        })
    }
}

/// The values of one session along each dimension (a package dimension gives one entry per
/// package, or one empty entry when the stream has none).
fn keys(r: &SessionRecord, end_ms: i64, dims: &[Dim]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![Vec::with_capacity(dims.len())];
    for dim in dims {
        let values: Vec<String> = match dim {
            Dim::Day => vec![day_name(day_of(end_ms))],
            Dim::Stream => vec![r.stream.clone()],
            Dim::User => vec![r.user.clone().unwrap_or_default()],
            Dim::Package if r.packages.is_empty() => vec![String::new()],
            Dim::Package => r.packages.clone(),
            Dim::Protocol => vec![r.protocol.clone()],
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

/// Streams the selected records and sums them per group.
pub fn summarize(dir: &Path, select: &Select, dims: &[Dim]) -> io::Result<(SessionSummary, u64)> {
    let mut groups: BTreeMap<Vec<String>, Acc> = BTreeMap::new();
    let mut total = Acc::default();
    let mut truncated = false;
    let report = scan(dir, select, Order::Asc, None, &mut |l| {
        total.add(&l.record, l.start_ms, l.end_ms);
        if !dims.is_empty() {
            for key in keys(&l.record, l.end_ms, dims) {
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
                stream: None,
                user: None,
                package: None,
                protocol: None,
                country: None,
                sessions: acc.sessions,
                unique_users: acc.users.len() as u64,
                watch_seconds: acc.watch_seconds,
                avg_watch_seconds: acc.average(),
                bytes: acc.bytes,
                peak_concurrent: Acc::peak(acc.edges),
            };
            for (dim, value) in dims.iter().zip(key) {
                match dim {
                    Dim::Day => row.day = Some(value),
                    Dim::Stream => row.stream = Some(value),
                    Dim::User => row.user = Some(value),
                    Dim::Package => row.package = Some(value),
                    Dim::Protocol => row.protocol = Some(value),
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
        peak_concurrent: Acc::peak(total.edges),
    };
    Ok((
        SessionSummary {
            from: super::record::rfc3339_ms(select.from_ms),
            to: super::record::rfc3339_ms(select.to_ms),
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
        let mut r = record("news", "ann", 1_000_000, 10);
        r.packages = vec!["gold".into(), "news".into()];
        let f = |s: &[&str], u: &[&str], p: &[&str], pr: &[&str]| Filter {
            streams: s.iter().map(|x| (*x).to_owned()).collect(),
            users: u.iter().map(|x| (*x).to_owned()).collect(),
            packages: p.iter().map(|x| (*x).to_owned()).collect(),
            protocols: pr.iter().map(|x| (*x).to_owned()).collect(),
            countries: Vec::new(),
        };
        assert!(f(&[], &[], &[], &[]).matches(&r));
        assert!(f(&["x", "news"], &[], &[], &[]).matches(&r));
        assert!(!f(&["x"], &[], &[], &[]).matches(&r));
        assert!(f(&[], &["ann"], &["silver", "gold"], &["http_ts"]).matches(&r));
        assert!(!f(&[], &["bob"], &[], &[]).matches(&r));
        assert!(!f(&[], &[], &["silver"], &[]).matches(&r));
        assert!(!f(&[], &[], &[], &["hls"]).matches(&r));
    }

    #[test]
    fn the_country_filter_matches_a_code_or_no_country() {
        let mut nl = record("news", "ann", 1_000_000, 10);
        nl.country = Some("NL".into());
        let unknown = record("news", "bob", 1_000_000, 10);
        let by = |codes: &[&str]| Filter {
            countries: codes.iter().map(|c| (*c).to_owned()).collect(),
            ..Filter::default()
        };
        assert!(by(&[]).matches(&nl) && by(&[]).matches(&unknown));
        assert!(by(&["NL"]).matches(&nl));
        assert!(by(&["nl", "BE"]).matches(&nl), "case does not matter");
        assert!(!by(&["BE"]).matches(&nl));
        assert!(!by(&["NL"]).matches(&unknown));
        // An empty code selects the sessions whose country is unknown.
        assert!(by(&[""]).matches(&unknown));
        assert!(!by(&[""]).matches(&nl));
    }

    #[test]
    fn a_summary_groups_by_country() {
        let dir = temp_dir("summary-country");
        let base = 20_400 * DAY;
        let mut nl1 = record("news", "ann", base + 100_000, 60);
        let mut nl2 = record("news", "bob", base + 200_000, 40);
        let mut be = record("sport", "ann", base + 300_000, 30);
        let unknown = record("news", "cy", base + 400_000, 20);
        nl1.country = Some("NL".into());
        nl2.country = Some("NL".into());
        be.country = Some("BE".into());
        write(&dir, &[nl1, nl2, be, unknown]);
        let mut sel = Select {
            from_ms: base,
            to_ms: base + DAY,
            filter: Filter::default(),
        };
        let (by_country, _) = summarize(&dir, &sel, &[Dim::Country]).unwrap();
        assert_eq!(by_country.group_by, ["country"]);
        let row = |c: &str| {
            by_country
                .rows
                .iter()
                .find(|r| r.country.as_deref() == Some(c))
                .unwrap()
        };
        assert_eq!(row("NL").sessions, 2);
        assert_eq!(row("NL").watch_seconds, 100);
        assert_eq!(row("NL").unique_users, 2);
        assert_eq!(row("BE").sessions, 1);
        assert_eq!(row("").sessions, 1);
        assert_eq!(by_country.totals.sessions, 4);

        sel.filter.countries = vec!["NL".into()];
        let (only_nl, _) = summarize(&dir, &sel, &[Dim::Stream]).unwrap();
        assert_eq!(only_nl.totals.sessions, 2);
        assert_eq!(only_nl.rows.len(), 1);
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
        let mut a2 = record("sport", "ann", base + 160_000, 50); // 110..160
        let mut b1 = record("news", "bob", base + 150_000, 30); // 120..150
        // day 1: ann again, anonymous viewer.
        let mut a3 = record("news", "ann", base + DAY + 60_000, 60);
        let mut anon = record("news", "", base + DAY + 90_000, 40); // overlaps a3
        for r in [&mut a1, &mut a3] {
            r.packages = vec!["gold".into()];
            r.bytes = 4000;
        }
        a2.packages = vec!["gold".into(), "sport".into()];
        b1.protocol = "hls".into();
        anon.protocol = "hls".into();
        write(&dir, &[a1, a2, b1, a3, anon]);
        let sel = Select {
            from_ms: base,
            to_ms: base + 2 * DAY,
            filter: Filter::default(),
        };

        let (all, corrupt) = summarize(&dir, &sel, &[]).unwrap();
        assert_eq!(corrupt, 0);
        assert!(all.rows.is_empty());
        assert_eq!(all.totals.sessions, 5);
        assert_eq!(all.totals.unique_users, 2);
        assert_eq!(all.totals.watch_seconds, 100 + 50 + 30 + 60 + 40);
        assert_eq!(all.totals.avg_watch_seconds, 56.0);
        // ann news (100-200), ann sport (110-160) and bob (120-150) overlap at 120-150.
        assert_eq!(all.totals.peak_concurrent, 3);

        let (by_day, _) = summarize(&dir, &sel, &[Dim::Day]).unwrap();
        assert_eq!(by_day.rows.len(), 2);
        assert_eq!(by_day.rows[0].day, Some(day_name(day_of(base))));
        assert_eq!(by_day.rows[0].sessions, 3);
        assert_eq!(by_day.rows[0].unique_users, 2);
        assert_eq!(by_day.rows[0].peak_concurrent, 3);
        assert_eq!(by_day.rows[1].sessions, 2);
        assert_eq!(by_day.rows[1].peak_concurrent, 2);

        let (by_stream_user, _) = summarize(&dir, &sel, &[Dim::Stream, Dim::User]).unwrap();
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
        let (one, _) = summarize(&dir2, &sel, &[]).unwrap();
        assert_eq!(one.totals.peak_concurrent, 1);

        // A session in two packages counts in both, and once in the totals.
        let (by_package, _) = summarize(&dir, &sel, &[Dim::Package]).unwrap();
        let pkg = |p: &str| {
            by_package
                .rows
                .iter()
                .find(|r| r.package.as_deref() == Some(p))
                .unwrap()
        };
        assert_eq!(pkg("gold").sessions, 3);
        assert_eq!(pkg("sport").sessions, 1);
        assert_eq!(pkg("").sessions, 2);
        assert_eq!(by_package.totals.sessions, 5);

        let (by_protocol, _) = summarize(&dir, &sel, &[Dim::Protocol]).unwrap();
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
        let (ann, _) = summarize(&dir, &narrowed, &[Dim::Stream]).unwrap();
        assert_eq!(ann.totals.sessions, 3);
        assert_eq!(ann.rows.len(), 2);
    }
}
