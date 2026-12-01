//! EPG tie-in of the DVR archive (AD-21, task 10.5): the guide of a stream joined with the
//! recorded ranges, on request.
//!
//! Programmes are never stored with the archive. This module holds the pure part of the
//! join, so the programmes list of the API (`GET /streams/{id}/dvr/programmes`) and the
//! `programme-{unix}.m3u8` redirect of the play routes answer the same way:
//!
//! - [`join`] takes the programmes and the recorded ranges as plain input. The ranges can come
//!   from several sources (the local archive, a remote one over the gammity link): the caller
//!   concatenates them and [`merge_ranges`] makes them one sorted list.
//! - [`catchup_range`] is the range a programme is played over: the programme with
//!   `streams[].dvr.epg_padding_s` on both sides, cut to `max_clip_h`.

use gammity_config::model::Stream;
use gammity_dvr::TimeRange;
use gammity_epg::{ChannelSnapshot, EpgStore, LangText, Programme};

use crate::dto::{DvrCoverage, DvrProgramme};

/// Most programmes one answer lists.
pub(crate) const MAX_PROGRAMMES: usize = 5000;
/// A programme counts as fully recorded when at most this much of it is missing: ranges end
/// at segment boundaries and guide times are whole seconds.
const FULL_TOLERANCE_MS: i64 = 1000;

/// The guide channel of a stream (`streams[].epg`) as the store holds it now; `None` when the
/// stream has no `epg` section or the source has not delivered the channel (yet).
pub(crate) fn channel_of(
    store: &EpgStore,
    stream: &Stream,
) -> Option<std::sync::Arc<ChannelSnapshot>> {
    let epg = stream.epg.as_ref()?;
    store.channel(&epg.source, &epg.channel)
}

/// Sorts `ranges` and merges the ones that overlap or touch.
pub(crate) fn merge_ranges(mut ranges: Vec<TimeRange>) -> Vec<TimeRange> {
    ranges.retain(|r| r.end_ms > r.start_ms);
    ranges.sort_by_key(|r| r.start_ms);
    let mut out: Vec<TimeRange> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match out.last_mut() {
            Some(last) if r.start_ms <= last.end_ms => last.end_ms = last.end_ms.max(r.end_ms),
            _ => out.push(r),
        }
    }
    out
}

/// Milliseconds of `[start_ms, end_ms)` that `ranges` (merged and sorted) cover.
pub(crate) fn covered_ms(ranges: &[TimeRange], start_ms: i64, end_ms: i64) -> i64 {
    ranges
        .iter()
        .map(|r| (r.end_ms.min(end_ms) - r.start_ms.max(start_ms)).max(0))
        .sum()
}

/// How much of a programme of `len_ms` is covered.
fn coverage(covered_ms: i64, len_ms: i64) -> DvrCoverage {
    if covered_ms <= 0 {
        DvrCoverage::Nothing
    } else if covered_ms + FULL_TOLERANCE_MS >= len_ms {
        DvrCoverage::Full
    } else {
        DvrCoverage::Partial
    }
}

/// The range a programme is played over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CatchupRange {
    /// Start, Unix seconds.
    pub from_s: i64,
    /// Length, seconds.
    pub duration_s: i64,
}

/// The programme with `padding_s` on both sides; a programme (with padding) longer than
/// `max_clip_h` hours is cut at that length, since the play routes refuse longer ranges.
pub(crate) fn catchup_range(p: &Programme, padding_s: u32, max_clip_h: u32) -> CatchupRange {
    let pad = i64::from(padding_s);
    let from_s = p.start - pad;
    let duration_s = (p.stop - p.start + 2 * pad).clamp(1, i64::from(max_clip_h) * 3600);
    CatchupRange { from_s, duration_s }
}

/// `index-{from}-{duration}.m3u8` of `range`.
pub(crate) fn vod_file(range: CatchupRange) -> String {
    format!("index-{}-{}.m3u8", range.from_s, range.duration_s)
}

/// `archive-{from}-{duration}.ts` of `range`.
pub(crate) fn clip_file(range: CatchupRange) -> String {
    format!("archive-{}-{}.ts", range.from_s, range.duration_s)
}

/// The first text in `language` when there is one, else the first text.
fn pick(texts: &[LangText], language: Option<&str>) -> Option<String> {
    language
        .and_then(|l| texts.iter().find(|t| t.lang.as_deref() == Some(l)))
        .or_else(|| texts.first())
        .map(|t| t.text.to_string())
}

/// What [`join`] needs besides the data.
#[derive(Debug, Clone, Copy)]
pub(crate) struct JoinOptions<'a> {
    /// URL directory of the archive (`/dvr/{stream}/`).
    pub dir: &'a str,
    /// `streams[].dvr.epg_padding_s`.
    pub padding_s: u32,
    /// `streams[].dvr.max_clip_h`.
    pub max_clip_h: u32,
    /// `streams[].epg.language`.
    pub language: Option<&'a str>,
}

/// Joins `programmes` with the recorded `ranges` (any order, they are merged first): the
/// coverage of every programme and, where something is recorded, its play URLs.
pub(crate) fn join(
    programmes: &[Programme],
    ranges: Vec<TimeRange>,
    opts: &JoinOptions<'_>,
) -> Vec<DvrProgramme> {
    let ranges = merge_ranges(ranges);
    programmes
        .iter()
        .take(MAX_PROGRAMMES)
        .map(|p| {
            let len_ms = (p.stop - p.start) * 1000;
            let covered = covered_ms(&ranges, p.start * 1000, p.stop * 1000);
            let recorded = coverage(covered, len_ms);
            let range = catchup_range(p, opts.padding_s, opts.max_clip_h);
            let playable = recorded != DvrCoverage::Nothing;
            DvrProgramme {
                start: p.start,
                stop: p.stop,
                title: pick(&p.titles, opts.language),
                sub_title: pick(&p.sub_titles, opts.language),
                description: pick(&p.descs, opts.language),
                categories: p.categories.iter().map(|c| c.text.to_string()).collect(),
                recorded,
                recorded_s: u32::try_from(covered / 1000).unwrap_or(u32::MAX),
                url: playable.then(|| format!("{}{}", opts.dir, vod_file(range))),
                clip_url: playable.then(|| format!("{}{}", opts.dir, clip_file(range))),
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use super::*;

    const T: i64 = 1_796_000_000;

    fn programme(start: i64, stop: i64, title: &str) -> Programme {
        Programme {
            channel: Arc::from("c"),
            start,
            stop,
            titles: Box::new([
                LangText {
                    lang: Some(Arc::from("en")),
                    text: format!("{title} (en)").into(),
                },
                LangText {
                    lang: Some(Arc::from("nl")),
                    text: title.into(),
                },
            ]),
            sub_titles: Box::default(),
            descs: Box::default(),
            categories: Box::new([LangText {
                lang: None,
                text: "News".into(),
            }]),
            rating: None,
            episode_nums: Box::default(),
        }
    }

    fn range(from_s: i64, to_s: i64) -> TimeRange {
        TimeRange {
            start_ms: from_s * 1000,
            end_ms: to_s * 1000,
        }
    }

    fn opts(padding_s: u32) -> JoinOptions<'static> {
        JoinOptions {
            dir: "/dvr/news/",
            padding_s,
            max_clip_h: 6,
            language: Some("nl"),
        }
    }

    #[test]
    fn coverage_is_full_partial_or_none() {
        let list = [
            programme(T, T + 600, "full"),
            programme(T + 600, T + 1200, "partial"),
            programme(T + 1200, T + 1800, "none"),
            programme(T - 600, T, "before"),
        ];
        // Recorded from T to T + 900 (segment boundaries, so half a second early is fine).
        let rows = join(&list, vec![range(T, T + 900)], &opts(0));
        let got: Vec<_> = rows.iter().map(|r| (r.recorded, r.recorded_s)).collect();
        assert_eq!(
            got,
            [
                (DvrCoverage::Full, 600),
                (DvrCoverage::Partial, 300),
                (DvrCoverage::Nothing, 0),
                (DvrCoverage::Nothing, 0),
            ]
        );
        // URLs only where something is recorded.
        assert_eq!(
            rows[0].url.as_deref(),
            Some(format!("/dvr/news/index-{T}-600.m3u8").as_str())
        );
        assert_eq!(
            rows[1].clip_url.as_deref(),
            Some(format!("/dvr/news/archive-{}-600.ts", T + 600).as_str())
        );
        assert!(rows[2].url.is_none() && rows[2].clip_url.is_none());
    }

    #[test]
    fn a_programme_missing_a_second_is_still_full_but_not_two() {
        let list = [programme(T, T + 600, "p")];
        let one = join(&list, vec![range(T + 1, T + 600)], &opts(0));
        assert_eq!(one[0].recorded, DvrCoverage::Full);
        let two = join(&list, vec![range(T + 2, T + 600)], &opts(0));
        assert_eq!(two[0].recorded, DvrCoverage::Partial);
    }

    #[test]
    fn a_gap_in_the_recording_makes_a_programme_partial() {
        let list = [programme(T, T + 600, "p")];
        let rows = join(
            &list,
            vec![range(T, T + 200), range(T + 400, T + 600)],
            &opts(0),
        );
        assert_eq!(rows[0].recorded, DvrCoverage::Partial);
        assert_eq!(rows[0].recorded_s, 400);
    }

    #[test]
    fn padding_widens_the_url_range_but_not_the_coverage() {
        let list = [programme(T, T + 600, "p")];
        let rows = join(&list, vec![range(T, T + 600)], &opts(30));
        assert_eq!(rows[0].recorded, DvrCoverage::Full);
        assert_eq!(
            rows[0].url.as_deref(),
            Some(format!("/dvr/news/index-{}-660.m3u8", T - 30).as_str())
        );
        assert_eq!(
            rows[0].clip_url.as_deref(),
            Some(format!("/dvr/news/archive-{}-660.ts", T - 30).as_str())
        );
    }

    #[test]
    fn a_long_programme_is_cut_at_max_clip() {
        let p = programme(T, T + 8 * 3600, "marathon");
        let r = catchup_range(&p, 60, 6);
        assert_eq!(r.from_s, T - 60);
        assert_eq!(r.duration_s, 6 * 3600);
    }

    #[test]
    fn ranges_from_two_sources_merge_into_one() {
        // A local range and a remote one that continues it, in any order.
        let merged = merge_ranges(vec![
            range(T + 300, T + 600),
            range(T, T + 300),
            range(T + 100, T + 200),
            range(T + 900, T + 950),
            range(T + 5, T + 5),
        ]);
        assert_eq!(merged, [range(T, T + 600), range(T + 900, T + 950)]);
        let list = [programme(T, T + 600, "p")];
        let rows = join(
            &list,
            vec![range(T + 300, T + 600), range(T, T + 300)],
            &opts(0),
        );
        assert_eq!(rows[0].recorded, DvrCoverage::Full);
    }

    #[test]
    fn texts_follow_the_language_of_the_stream() {
        let list = [programme(T, T + 60, "Journaal")];
        let nl = join(&list, vec![], &opts(0));
        assert_eq!(nl[0].title.as_deref(), Some("Journaal"));
        assert_eq!(nl[0].categories, ["News"]);
        let mut o = opts(0);
        o.language = None;
        assert_eq!(
            join(&list, vec![], &o)[0].title.as_deref(),
            Some("Journaal (en)")
        );
        o.language = Some("de");
        assert_eq!(
            join(&list, vec![], &o)[0].title.as_deref(),
            Some("Journaal (en)")
        );
    }

    #[test]
    fn the_generated_files_are_play_routes() {
        let r = CatchupRange {
            from_s: T,
            duration_s: 600,
        };
        assert!(matches!(
            crate::play::dvr_parse_file(&vod_file(r)),
            Some(crate::play::DvrFile::Vod { .. })
        ));
        assert!(matches!(
            crate::play::dvr_parse_file(&clip_file(r)),
            Some(crate::play::DvrFile::Export { .. })
        ));
    }
}
