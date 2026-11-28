//! The EIT of one stream at one moment: [`build`] turns a channel snapshot into an
//! [`EitFeed`] for the PSI carousel, and says when it has to be built again.
//!
//! - Present/following (`table_id` 0x4E): section 0 holds the programme on air (running), section
//!   1 the next one; without data both sections are empty, which is still a valid table.
//!   Repeated every [`PF_INTERVAL`].
//! - Schedule (0x50..): the programmes from the start of the current three-hour segment up to
//!   `schedule_days` ahead, placed as EN 300 468 / TS 101 211 describe (see
//!   [`gammity_ts::Eit::schedule`]): segments before the current one and segments without
//!   programmes get one empty section. A segment that would need more than eight sections is
//!   built again with less detail ([`Detail`]). Every segment is its own carousel part:
//!   segments within the next 24 hours repeat every [`SCHEDULE_TODAY_INTERVAL`], later ones
//!   every [`SCHEDULE_LATER_INTERVAL`].
//! - Bitrate: when the tables together would exceed `max_bitrate_kbps`, the schedule intervals
//!   are stretched by one factor until they fit; only when present/following alone is above
//!   the limit are its intervals stretched as well. The bitrate is computed from the section
//!   sizes as the carousel packetizes them ([`gammity_core::stream::stages::eit_feed`]).
//!
//! The ids in the sections are placeholders: the carousel writes the outgoing ids. The
//! version is decided by the carousel too, so building the same data twice is harmless.
//!
//! The feed changes when the data changes, at every programme boundary (present/following
//! moves on) and at every segment boundary (the schedule drops the past segment); [`EitBuild`]
//! carries the next of those moments.

use std::time::Duration;

use gammity_config::model::{EpgCharset, EpgResolved};
use gammity_core::stream::stages::{EitFeed, SiPart, SiTable};
use gammity_ts::psi::{PsiError, TABLE_ID_EIT_PF_ACTUAL};
use gammity_ts::text::Charset;
use gammity_ts::{Eit, EitEvent, EitService};

use crate::eit::{Detail, TextSettings, event, language};
use crate::model::{ChannelSnapshot, Programme};

/// Repetition of present/following (TS 101 211: at most 2 s).
pub const PF_INTERVAL: Duration = Duration::from_secs(2);
/// Repetition of the schedule segments of the next 24 hours.
pub const SCHEDULE_TODAY_INTERVAL: Duration = Duration::from_secs(10);
/// Repetition of the later schedule segments.
pub const SCHEDULE_LATER_INTERVAL: Duration = Duration::from_secs(30);
/// Length of one schedule segment, seconds.
pub const SEGMENT_S: i64 = 3 * 3600;
/// Segments of one schedule table.
const SEGMENTS_PER_TABLE: i64 = 32;
/// Sections per segment.
const SECTIONS_PER_SEGMENT: i64 = 8;
/// Segments that count as "today" (the next 24 hours, from the current segment on).
const TODAY_SEGMENTS: i64 = 8;

/// `running_status` "running".
const RUNNING: u8 = 4;
/// `running_status` "not running".
const NOT_RUNNING: u8 = 1;

/// The ids written into generated sections; the carousel replaces them.
const PLACEHOLDER: EitService = EitService {
    service_id: 0,
    transport_stream_id: 0,
    original_network_id: 0,
};

/// What the EIT of one stream contains (the stream's `epg` settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EitSettings {
    /// Language and text encoding of the event descriptors.
    pub text: TextSettings,
    /// Generate present/following.
    pub present_following: bool,
    /// Generate the schedule.
    pub schedule: bool,
    /// Days of schedule (1..=14; the schedule tables can hold up to 64 days).
    pub schedule_days: u32,
    /// Upper bound of the EIT bitrate, bit/s.
    pub max_bitrate_bps: u64,
}

impl EitSettings {
    /// The settings of a resolved stream `epg` section.
    #[must_use]
    pub fn from_config(r: &EpgResolved) -> Self {
        Self {
            text: TextSettings {
                language: language(&r.language),
                charset: match r.charset {
                    EpgCharset::Utf8 => Charset::Utf8,
                    EpgCharset::Iso8859_1 => Charset::Iso8859(1),
                    EpgCharset::Iso6937 => Charset::Iso6937,
                },
            },
            present_following: r.present_following,
            schedule: r.schedule,
            schedule_days: r.schedule_days.clamp(1, 64),
            max_bitrate_bps: u64::from(r.max_bitrate_kbps.max(1)) * 1000,
        }
    }
}

/// Result of [`build`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EitBuild {
    /// The tables.
    pub feed: EitFeed,
    /// When the tables have to be built again even if the data does not change (Unix
    /// seconds): the next programme boundary or segment boundary.
    pub next_change: Option<i64>,
}

/// Start of the schedule segment that contains `t`.
fn segment_start(t: i64) -> i64 {
    t - t.rem_euclid(SEGMENT_S)
}

/// The EIT of `snapshot` (or of no data) at `now` (Unix seconds); see the module docs.
#[must_use]
pub fn build(snapshot: Option<&ChannelSnapshot>, s: &EitSettings, now: i64) -> EitBuild {
    let programmes: &[Programme] = snapshot.map_or(&[], |c| &c.programmes);
    let mut tables = Vec::new();
    let mut next_change: Option<i64> = None;
    let mut sooner = |t: i64| {
        if t > now {
            next_change = Some(next_change.map_or(t, |n| n.min(t)));
        }
    };

    let mut pf_table = None;
    if s.present_following {
        let after = programmes.partition_point(|p| p.start <= now);
        let present = after
            .checked_sub(1)
            .and_then(|i| programmes.get(i))
            .filter(|p| p.is_on_air(now));
        let following = programmes.get(after);
        if let Some(p) = present {
            sooner(p.stop);
        }
        if let Some(f) = following {
            sooner(f.start);
        }
        let ev = |p: &Programme, status: u8| {
            let mut e = event(p, s.text, Detail::Full);
            e.running_status = status;
            e
        };
        let [a, b] = Eit::present_following(
            PLACEHOLDER,
            true,
            0,
            present.map(|p| ev(p, RUNNING)),
            following.map(|p| ev(p, NOT_RUNNING)),
        );
        let sections: Vec<Vec<u8>> = [a, b]
            .iter()
            .filter_map(|eit| match eit.to_section() {
                Ok(section) => Some(section),
                Err(e) => {
                    tracing::warn!(error = %e, "EIT present/following section left out");
                    None
                }
            })
            .collect();
        if sections.len() == 2 {
            pf_table = Some(SiTable {
                table_id: TABLE_ID_EIT_PF_ACTUAL,
                parts: vec![SiPart {
                    interval: PF_INTERVAL,
                    sections,
                }],
            });
        }
    }

    let mut schedule = Vec::new();
    if s.schedule {
        let current = segment_start(now);
        sooner(current + SEGMENT_S);
        let end = now + i64::from(s.schedule_days) * 86_400;
        let window: Vec<&Programme> = programmes
            .iter()
            .filter(|p| p.stop > current && p.start < end)
            .collect();
        schedule = schedule_tables(&window, s, now);
    }

    tables.extend(pf_table);
    tables.extend(schedule);
    limit_bitrate(&mut tables, s.max_bitrate_bps);
    EitBuild {
        feed: EitFeed {
            present_following: s.present_following,
            schedule: s.schedule,
            tables,
        },
        next_change,
    }
}

/// The schedule tables of `window`, with as much detail as fits.
fn schedule_tables(window: &[&Programme], s: &EitSettings, now: i64) -> Vec<SiTable> {
    if window.is_empty() {
        return Vec::new();
    }
    for detail in [Detail::Full, Detail::NoExtended, Detail::Minimal] {
        let events: Vec<EitEvent> = window.iter().map(|p| event(p, s.text, detail)).collect();
        match Eit::schedule(PLACEHOLDER, true, 0, now, &events) {
            Ok(sections) => return split_schedule(&sections, now),
            Err(PsiError::TooLong(_)) => continue,
            Err(e) => {
                tracing::warn!(error = %e, "EIT schedule left out");
                return Vec::new();
            }
        }
    }
    tracing::warn!("EIT schedule left out: a three-hour segment does not fit in eight sections");
    Vec::new()
}

/// Groups schedule sections per table and per segment, with the interval of the segment.
fn split_schedule(sections: &[Eit], now: i64) -> Vec<SiTable> {
    let midnight = now - now.rem_euclid(86_400);
    let current = (segment_start(now) - midnight) / SEGMENT_S;
    let mut tables: Vec<SiTable> = Vec::new();
    let mut last_segment = None;
    for eit in sections {
        let Some(index) = eit.schedule_index() else {
            continue;
        };
        let segment = i64::from(index) * SEGMENTS_PER_TABLE
            + i64::from(eit.section_number) / SECTIONS_PER_SEGMENT;
        let section = match eit.to_section() {
            Ok(section) => section,
            Err(e) => {
                tracing::warn!(error = %e, "EIT schedule section left out");
                continue;
            }
        };
        let interval = if segment < current + TODAY_SEGMENTS {
            SCHEDULE_TODAY_INTERVAL
        } else {
            SCHEDULE_LATER_INTERVAL
        };
        if tables.last().is_none_or(|t| t.table_id != eit.table_id) {
            tables.push(SiTable {
                table_id: eit.table_id,
                parts: Vec::new(),
            });
            last_segment = None;
        }
        let Some(table) = tables.last_mut() else {
            continue;
        };
        if last_segment == Some(segment)
            && let Some(part) = table.parts.last_mut()
        {
            part.sections.push(section);
        } else {
            table.parts.push(SiPart {
                interval,
                sections: vec![section],
            });
            last_segment = Some(segment);
        }
    }
    tables
}

/// Stretches intervals so the tables stay at or below `max_bps`: the schedule first, the
/// present/following table only when it alone is above the limit.
fn limit_bitrate(tables: &mut [SiTable], max_bps: u64) {
    // Aim a little below the limit: the parts of a table start spread over their interval and
    // a measurement over a finite window catches one emission more than the average.
    let max_bps = max_bps - max_bps / 32;
    let rate = |tables: &[SiTable], pf: bool| -> u64 {
        tables
            .iter()
            .filter(|t| (t.table_id == TABLE_ID_EIT_PF_ACTUAL) == pf)
            .map(SiTable::bitrate_bps)
            .sum()
    };
    let pf = rate(tables, true);
    let schedule = rate(tables, false);
    if pf + schedule <= max_bps {
        return;
    }
    let stretch = |table: &mut SiTable, factor: f64| {
        for part in &mut table.parts {
            let ms = (part.interval.as_secs_f64() * 1000.0 * factor).ceil() + 1.0;
            part.interval = Duration::from_millis(ms as u64);
        }
    };
    if pf < max_bps {
        let factor = schedule as f64 / (max_bps - pf) as f64;
        for t in tables
            .iter_mut()
            .filter(|t| t.table_id != TABLE_ID_EIT_PF_ACTUAL)
        {
            stretch(t, factor);
        }
    } else {
        // Present/following alone is too much: everything gets slower, the schedule gives up
        // all but a sliver of the budget.
        let factor = (pf + schedule) as f64 / max_bps as f64;
        for t in tables.iter_mut() {
            stretch(t, factor);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use gammity_ts::descriptor::Language;

    use super::*;
    use crate::model::{Channel, LangText};

    // 2025-11-28 00:00:00 UTC.
    const DAY: i64 = 1_764_288_000;

    fn settings() -> EitSettings {
        EitSettings {
            text: TextSettings {
                language: Language(*b"nld"),
                charset: Charset::Utf8,
            },
            present_following: true,
            schedule: true,
            schedule_days: 3,
            max_bitrate_bps: 100_000,
        }
    }

    fn programme(start: i64, stop: i64, title: &str) -> Programme {
        Programme {
            channel: Arc::from("c"),
            start,
            stop,
            titles: vec![LangText {
                lang: None,
                text: title.into(),
            }]
            .into(),
            sub_titles: Box::default(),
            descs: vec![LangText {
                lang: None,
                text: format!("Over {title}").into(),
            }]
            .into(),
            categories: Box::default(),
            rating: None,
            episode_nums: Box::default(),
        }
    }

    /// Half-hour programmes for `days` days from midnight.
    fn snapshot(days: i64) -> ChannelSnapshot {
        let programmes: Vec<Programme> = (0..days * 48)
            .map(|i| {
                let start = DAY + i * 1800;
                programme(start, start + 1800, &format!("Show {i}"))
            })
            .collect();
        ChannelSnapshot {
            channel: Channel::bare(Arc::from("c")),
            programmes: programmes.into(),
        }
    }

    fn parse(table: &SiTable) -> Vec<Eit> {
        table
            .parts
            .iter()
            .flat_map(|p| &p.sections)
            .map(|s| Eit::parse(s).unwrap())
            .collect()
    }

    #[test]
    fn no_data_gives_empty_present_following() {
        let b = build(None, &settings(), DAY + 100);
        assert_eq!(b.feed.tables.len(), 1);
        let pf = parse(&b.feed.tables[0]);
        assert_eq!(pf.len(), 2);
        assert!(pf.iter().all(|s| s.events.is_empty()));
        assert_eq!((pf[0].section_number, pf[1].section_number), (0, 1));
        assert!(b.feed.present_following && b.feed.schedule);
        // The schedule window still moves on at the segment boundary.
        assert_eq!(b.next_change, Some(DAY + SEGMENT_S));
    }

    #[test]
    fn present_following_and_boundaries() {
        let snap = snapshot(3);
        let now = DAY + 3 * 3600 + 600; // 03:10, "Show 6" runs 03:00-03:30.
        let b = build(Some(&snap), &settings(), now);
        let pf = parse(&b.feed.tables[0]);
        let title = |e: &EitEvent| e.short_event().unwrap().event_name.decode();
        assert_eq!(title(&pf[0].events[0]), "Show 6");
        assert_eq!(pf[0].events[0].running_status, RUNNING);
        assert_eq!(title(&pf[1].events[0]), "Show 7");
        assert_eq!(pf[1].events[0].running_status, NOT_RUNNING);
        assert_eq!(b.next_change, Some(DAY + 3 * 3600 + 1800));

        // Schedule: tables 0x50 (days 0-3); past segment 0 is empty, segment 1 starts now.
        let sched: Vec<&SiTable> = b.feed.tables.iter().skip(1).collect();
        assert_eq!(sched.len(), 1);
        assert_eq!(sched[0].table_id, 0x50);
        let sections = parse(sched[0]);
        assert!(sections[0].events.is_empty(), "past segment is empty");
        let first = sections.iter().find(|s| !s.events.is_empty()).unwrap();
        assert_eq!(first.section_number, 8);
        assert_eq!(title(&first.events[0]), "Show 6");
        // 3 days from now, cut at the window end.
        let last = sections.last().unwrap();
        assert!(last.events.last().unwrap().start_unix().unwrap() < now + 3 * 86_400);
        // Today's segments repeat faster.
        assert_eq!(sched[0].parts[1].interval, SCHEDULE_TODAY_INTERVAL);
        assert_eq!(
            sched[0].parts.last().unwrap().interval,
            SCHEDULE_LATER_INTERVAL
        );
        assert!(b.feed.bitrate_bps() <= 100_000);
    }

    #[test]
    fn gap_between_programmes() {
        let snap = ChannelSnapshot {
            channel: Channel::bare(Arc::from("c")),
            programmes: vec![
                programme(DAY, DAY + 600, "A"),
                programme(DAY + 1200, DAY + 1800, "B"),
            ]
            .into(),
        };
        let s = EitSettings {
            schedule: false,
            ..settings()
        };
        let b = build(Some(&snap), &s, DAY + 700);
        let pf = parse(&b.feed.tables[0]);
        assert!(pf[0].events.is_empty());
        assert_eq!(pf[1].events.len(), 1);
        assert_eq!(b.next_change, Some(DAY + 1200));
        assert!(!b.feed.schedule);
    }

    #[test]
    fn bitrate_limit_stretches_the_schedule() {
        let snap = snapshot(7);
        let s = EitSettings {
            schedule_days: 7,
            max_bitrate_bps: 8_000,
            ..settings()
        };
        let b = build(Some(&snap), &s, DAY + 60);
        assert!(b.feed.bitrate_bps() <= 8_000, "{}", b.feed.bitrate_bps());
        assert_eq!(b.feed.tables[0].parts[0].interval, PF_INTERVAL);
        assert!(b.feed.tables[1].parts[0].interval > SCHEDULE_TODAY_INTERVAL);
        // Two tables: 0x50 and 0x51 (day 4 on).
        assert_eq!(b.feed.tables.len(), 3);
        // A limit below present/following alone slows everything down.
        let tiny = EitSettings {
            max_bitrate_bps: 500,
            ..s
        };
        let b = build(Some(&snap), &tiny, DAY + 60);
        assert!(b.feed.bitrate_bps() <= 500);
        assert!(b.feed.tables[0].parts[0].interval > PF_INTERVAL);
    }

    /// What the carousel really sends of a limited feed stays under the limit.
    #[test]
    fn carousel_output_stays_under_the_limit() {
        use gammity_core::TsBatch;
        use gammity_core::stream::stages::{Carousel, TableKey, TablePart};
        use gammity_ts::packet::TS_PACKET_SIZE;
        use tokio::time::Instant;

        let snap = snapshot(7);
        for max in [3_000u64, 5_000, 200_000] {
            let s = EitSettings {
                schedule_days: 7,
                max_bitrate_bps: max,
                ..settings()
            };
            let b = build(Some(&snap), &s, DAY + 4 * 3600);
            let t0 = Instant::now();
            let mut c = Carousel::new();
            for table in &b.feed.tables {
                let refs: Vec<Vec<&[u8]>> = table
                    .parts
                    .iter()
                    .map(|p| p.sections.iter().map(Vec::as_slice).collect())
                    .collect();
                let parts: Vec<TablePart<'_>> = table
                    .parts
                    .iter()
                    .zip(&refs)
                    .map(|(p, sections)| TablePart {
                        interval: p.interval,
                        sections,
                    })
                    .collect();
                let key = TableKey {
                    table_id: table.table_id,
                    extension: 1,
                };
                c.set_table(key, 0x12, &parts, t0).unwrap();
            }
            // Ten minutes in 10 ms steps.
            let mut bytes = 0usize;
            for step in 0..60_000u64 {
                let mut batch = TsBatch::new();
                c.emit_due(t0 + Duration::from_millis(step * 10), &mut batch);
                bytes += batch.len() * TS_PACKET_SIZE;
            }
            let bps = (bytes * 8) as u64 / 600;
            assert!(bps <= max, "{bps} bit/s sent with a limit of {max}");
            // Below the limit the feed runs at its natural rate; above it, the limit is used.
            let natural = build(
                Some(&snap),
                &EitSettings {
                    max_bitrate_bps: u64::MAX,
                    ..s
                },
                DAY + 4 * 3600,
            )
            .feed
            .bitrate_bps();
            assert!(
                bps * 10 >= natural.min(max) * 8,
                "{bps} bit/s sent, natural {natural}, limit {max}"
            );
        }
    }

    #[test]
    fn crowded_segment_falls_back_to_less_detail() {
        // Two-minute programmes with long descriptions: 90 per segment.
        let long = "Lange tekst ".repeat(150);
        let programmes: Vec<Programme> = (0..200)
            .map(|i| {
                let start = DAY + i * 120;
                let mut p = programme(start, start + 120, &format!("P{i}"));
                p.descs = vec![LangText {
                    lang: None,
                    text: long.clone().into(),
                }]
                .into();
                p
            })
            .collect();
        let snap = ChannelSnapshot {
            channel: Channel::bare(Arc::from("c")),
            programmes: programmes.into(),
        };
        let b = build(Some(&snap), &settings(), DAY + 60);
        let sched = parse(&b.feed.tables[1]);
        let events: usize = sched.iter().map(|s| s.events.len()).sum();
        assert_eq!(events, 200);
        assert!(
            sched
                .iter()
                .all(|s| s.events.iter().all(|e| e.extended_text().is_empty()))
        );
    }

    #[test]
    fn settings_from_config() {
        let r = EpgResolved {
            language: "deu".into(),
            present_following: true,
            schedule: false,
            schedule_days: 2,
            charset: EpgCharset::Iso6937,
            max_bitrate_kbps: 50,
        };
        let s = EitSettings::from_config(&r);
        assert_eq!(s.text.language, Language(*b"deu"));
        assert_eq!(s.text.charset, Charset::Iso6937);
        assert_eq!(s.max_bitrate_bps, 50_000);
        assert!(!s.schedule);
    }
}
