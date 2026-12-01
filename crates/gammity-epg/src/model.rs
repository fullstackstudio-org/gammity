//! The EPG data model shared by all sources, the store and its consumers.
//!
//! All times are Unix seconds (UTC). Strings are boxed and language tags are shared, so a
//! programme with a few texts stays small: the store keeps many thousands of them.

use std::sync::Arc;

/// A text with an optional language tag (`lang` attribute, as in the source).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LangText {
    /// Language tag, shared between all texts with the same tag.
    pub lang: Option<Arc<str>>,
    /// The text.
    pub text: Box<str>,
}

/// A channel as declared by a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    /// Channel id, after the id maps of the source.
    pub id: Arc<str>,
    /// Display names (in XMLTV order).
    pub display_names: Box<[LangText]>,
    /// URL of the channel icon.
    pub icon: Option<Box<str>>,
    /// The DVB service, for channels of `eit` sources (exports build their channel id
    /// templates from it).
    pub service: Option<Arc<DvbService>>,
}

/// A DVB service as an `eit` source saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DvbService {
    /// `original_network_id`.
    pub onid: u16,
    /// `transport_stream_id`.
    pub tsid: u16,
    /// `service_id`.
    pub service_id: u16,
    /// Service name from the SDT.
    pub name: Option<Box<str>>,
    /// Provider name from the SDT.
    pub provider: Option<Box<str>>,
}

impl Channel {
    /// A channel that is only known by its id (a source used it in a programme but never
    /// declared it).
    #[must_use]
    pub fn bare(id: Arc<str>) -> Self {
        Self {
            id,
            display_names: Box::default(),
            icon: None,
            service: None,
        }
    }

    /// The first display name, which is what a person should see.
    #[must_use]
    pub fn primary_name(&self) -> Option<&str> {
        self.display_names.first().map(|n| &*n.text)
    }
}

/// A `(system, value)` pair: the age rating or the episode number of a programme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemValue {
    /// The rating or numbering system (`system` attribute), for example `dd_progres`.
    pub system: Option<Box<str>>,
    /// The value, for example `PG` or `S01E02`.
    pub value: Box<str>,
}

/// One programme (event) on a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Programme {
    /// Channel id, after the id maps of the source.
    pub channel: Arc<str>,
    /// Start, Unix seconds.
    pub start: i64,
    /// End, Unix seconds; always after `start`.
    pub stop: i64,
    /// Titles.
    pub titles: Box<[LangText]>,
    /// Sub-titles.
    pub sub_titles: Box<[LangText]>,
    /// Descriptions.
    pub descs: Box<[LangText]>,
    /// Categories (genres).
    pub categories: Box<[LangText]>,
    /// The first age rating.
    pub rating: Option<SystemValue>,
    /// Episode numbers.
    pub episode_nums: Box<[SystemValue]>,
}

impl Programme {
    /// The first title.
    #[must_use]
    pub fn primary_title(&self) -> Option<&str> {
        self.titles.first().map(|t| &*t.text)
    }

    /// Whether the programme is on air at `now`.
    #[must_use]
    pub fn is_on_air(&self, now: i64) -> bool {
        self.start <= now && now < self.stop
    }
}

/// One channel with its programmes: what a consumer of the store gets.
///
/// Programmes are sorted by start time and never overlap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSnapshot {
    /// The channel.
    pub channel: Channel,
    /// Programmes in the window the store keeps for this channel.
    pub programmes: Arc<[Programme]>,
}

/// The programme on air and the one after it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NowNext {
    /// On air at the requested time, if any.
    pub now: Option<Programme>,
    /// The first programme that starts after the requested time.
    pub next: Option<Programme>,
}

impl ChannelSnapshot {
    /// The programme on air at `at` and the first one starting after it.
    #[must_use]
    pub fn now_next(&self, at: i64) -> NowNext {
        // Programmes are sorted and disjoint, so `start` is monotonic.
        let after = self.programmes.partition_point(|p| p.start <= at);
        let now = after
            .checked_sub(1)
            .and_then(|i| self.programmes.get(i))
            .filter(|p| p.is_on_air(at))
            .cloned();
        let next = self.programmes.get(after).cloned();
        NowNext { now, next }
    }

    /// The programmes that overlap `[from, to)` (Unix seconds), in start order. A programme
    /// that ends exactly at `from`, or starts exactly at `to`, does not overlap. An empty or
    /// inverted range gives nothing.
    #[must_use]
    pub fn overlapping(&self, from: i64, to: i64) -> &[Programme] {
        if to <= from {
            return &[];
        }
        // Programmes are sorted and disjoint, so `stop` is monotonic too.
        let first = self.programmes.partition_point(|p| p.stop <= from);
        let end = self.programmes.partition_point(|p| p.start < to);
        self.programmes.get(first..end.max(first)).unwrap_or(&[])
    }
}

/// Length given to a programme without an end when no programme follows it, seconds.
pub const DEFAULT_PROGRAMME_S: i64 = 30 * 60;

/// Sorts `programmes` by start time, fills in unknown ends and removes overlaps.
///
/// A programme with `stop == start` has an unknown end (XMLTV `stop` is optional): it ends
/// where the next programme starts, or after [`DEFAULT_PROGRAMME_S`] when none follows.
/// Programmes with `stop < start` are dropped. A programme that starts before its predecessor
/// ends cuts the predecessor short; when that leaves the predecessor empty (same start), the
/// predecessor is dropped. The sort is stable, so of two programmes with the same start the
/// one later in the file wins.
pub fn clean_overlaps(programmes: &mut Vec<Programme>) {
    programmes.retain(|p| p.stop >= p.start);
    programmes.sort_by_key(|p| p.start);
    for i in 0..programmes.len() {
        if programmes[i].stop != programmes[i].start {
            continue;
        }
        let start = programmes[i].start;
        let next = programmes
            .get(i + 1..)
            .and_then(|rest| rest.iter().map(|p| p.start).find(|&s| s > start));
        programmes[i].stop = next.unwrap_or(start + DEFAULT_PROGRAMME_S);
    }
    let mut cleaned: Vec<Programme> = Vec::with_capacity(programmes.len());
    for p in programmes.drain(..) {
        while let Some(last) = cleaned.last_mut() {
            if p.start >= last.stop {
                break;
            }
            if last.start >= p.start {
                cleaned.pop();
            } else {
                last.stop = p.start;
                break;
            }
        }
        cleaned.push(p);
    }
    *programmes = cleaned;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn p(start: i64, stop: i64, title: &str) -> Programme {
        Programme {
            channel: Arc::from("c"),
            start,
            stop,
            titles: Box::new([LangText {
                lang: None,
                text: title.into(),
            }]),
            sub_titles: Box::default(),
            descs: Box::default(),
            categories: Box::default(),
            rating: None,
            episode_nums: Box::default(),
        }
    }

    fn spans(v: &[Programme]) -> Vec<(i64, i64, &str)> {
        v.iter()
            .map(|p| (p.start, p.stop, p.primary_title().unwrap_or("")))
            .collect()
    }

    #[test]
    fn overlaps_are_cut_and_duplicates_dropped() {
        let mut v = vec![
            p(100, 200, "b"),
            p(0, 150, "a"),
            p(300, 400, "x"),
            p(300, 350, "y"),
            p(500, 400, "backwards"),
        ];
        clean_overlaps(&mut v);
        // "a" is cut at 100; "b" runs to 200; of the two programmes at 300 the later wins.
        assert_eq!(
            spans(&v),
            vec![(0, 100, "a"), (100, 200, "b"), (300, 350, "y")]
        );
    }

    #[test]
    fn unknown_ends_are_filled_in() {
        let mut v = vec![
            p(0, 0, "a"),
            p(100, 100, "b"),
            p(100, 100, "c"),
            p(500, 600, "d"),
        ];
        clean_overlaps(&mut v);
        // "a" ends where "b" starts; "b" and "c" start together, the later one wins and ends
        // where "d" starts.
        assert_eq!(
            spans(&v),
            vec![(0, 100, "a"), (100, 500, "c"), (500, 600, "d")]
        );
        let mut last = vec![p(1000, 1000, "z")];
        clean_overlaps(&mut last);
        assert_eq!(spans(&last), vec![(1000, 1000 + DEFAULT_PROGRAMME_S, "z")]);
    }

    #[test]
    fn now_next_finds_the_current_and_following_programme() {
        let snap = ChannelSnapshot {
            channel: Channel::bare(Arc::from("c")),
            programmes: Arc::from(vec![p(0, 100, "a"), p(100, 200, "b"), p(300, 400, "c")]),
        };
        let nn = snap.now_next(150);
        assert_eq!(
            nn.now.as_ref().and_then(Programme::primary_title),
            Some("b")
        );
        assert_eq!(
            nn.next.as_ref().and_then(Programme::primary_title),
            Some("c")
        );
        // In a gap there is no current programme.
        let nn = snap.now_next(250);
        assert!(nn.now.is_none());
        assert_eq!(
            nn.next.as_ref().and_then(Programme::primary_title),
            Some("c")
        );
        // At the exact stop time the next one is current.
        let nn = snap.now_next(100);
        assert_eq!(
            nn.now.as_ref().and_then(Programme::primary_title),
            Some("b")
        );
        // Before everything and after everything.
        assert!(snap.now_next(-5).now.is_none());
        assert!(snap.now_next(1000).next.is_none());
    }
}
