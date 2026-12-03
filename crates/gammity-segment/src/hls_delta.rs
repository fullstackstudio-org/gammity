//! Playlist Delta Updates of live HLS media playlists (RFC 8216bis, `EXT-X-SKIP`).
//!
//! A client that already holds a recent copy of a long live media playlist can ask for a
//! delta update with the delivery directive `_HLS_skip=YES` (or `_HLS_skip=v2`, which also
//! leaves out the `EXT-X-DATERANGE` tags it already has). The server answers with the same
//! playlist in which the oldest media segments are replaced by one
//! `#EXT-X-SKIP:SKIPPED-SEGMENTS=n` tag. The client puts its own copy of those segments back.
//!
//! This module works on the text of a playlist that one of the renderers of
//! [`hls_playlist`](crate::hls_playlist) produced (so it covers the TS and fMP4 playlists,
//! plain and low-latency, alike):
//!
//! - [`advertise`] adds `CAN-SKIP-UNTIL` (the skip boundary, six target durations, the
//!   minimum the specification allows) and, when the output writes `EXT-X-DATERANGE` ad
//!   markers, `CAN-SKIP-DATERANGES=YES` to `EXT-X-SERVER-CONTROL`. A low-latency playlist
//!   always advertises it; a plain live playlist only once it is longer than the boundary
//!   (a DVR window where reloading the whole playlist costs something), with its own
//!   `EXT-X-SERVER-CONTROL` line.
//! - [`delta`] turns an advertised playlist into the delta update:
//!   - only segments that end at least the skip boundary before the end of the last complete
//!     segment are skipped (always a leading run; the open segment's parts, the preload hint
//!     and the rendition reports are never touched), so a playlist that is not longer than
//!     the boundary stays whole,
//!   - `EXT-X-MEDIA-SEQUENCE` and `EXT-X-DISCONTINUITY-SEQUENCE` keep their values (they
//!     describe the first, skipped, segment); `EXT-X-DISCONTINUITY` tags of skipped segments
//!     go with them,
//!   - the `EXT-X-MAP` and the `EXT-X-KEY` tags in effect at the first segment after the skip
//!     are repeated after `EXT-X-SKIP` (unless that segment sets its own), map first, so a
//!     key never applies to a clear init segment; an `EXT-X-KEY:METHOD=NONE` in the skipped
//!     range clears the keys, and keys are tracked per `KEYFORMAT` (common encryption lists
//!     one per DRM system),
//!   - the first segment after the skip gets an `EXT-X-PROGRAM-DATE-TIME` (computed from the
//!     last date in the skipped range and the `#EXTINF` durations) when it has none and the
//!     skipped range had one, so dates and `EXT-X-DATERANGE` keep an anchor,
//!   - with `_HLS_skip=YES` the `EXT-X-DATERANGE` tags of skipped segments stay in the
//!     playlist (right after `EXT-X-SKIP`); with `v2` (and `CAN-SKIP-DATERANGES=YES`) they
//!     are left out and `RECENTLY-REMOVED-DATERANGES` lists the ids of date ranges that left
//!     the playlist recently (the caller knows them; ids still in the playlist are dropped),
//!   - `EXT-X-VERSION` becomes at least 9 (`EXT-X-SKIP`), 10 with skipped date ranges.
//!
//! Everything else (the URIs with the client's query, parts, ad markers of kept segments) is
//! copied unchanged.

use std::fmt::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::mpd::xs_datetime;

/// The skip boundary in target durations (the minimum of RFC 8216bis: six).
pub const SKIP_BOUNDARY_TARGETS: u64 = 6;

/// The playlist delta update a client asks for with `_HLS_skip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// `_HLS_skip=YES`: skip media segments, keep every `EXT-X-DATERANGE`.
    Segments,
    /// `_HLS_skip=v2`: skip media segments and the `EXT-X-DATERANGE` tags of the skipped
    /// range (only when the playlist advertises `CAN-SKIP-DATERANGES=YES`; else as `YES`).
    SegmentsAndDateranges,
}

impl Skip {
    /// Reads `_HLS_skip` from a raw query string (the first occurrence counts): `Ok(None)`
    /// without it, `Err` (the reason, for a 400) for a value other than `YES` or `v2`.
    ///
    /// # Errors
    ///
    /// The value is not `YES` or `v2`.
    pub fn parse(raw_query: Option<&str>) -> Result<Option<Self>, &'static str> {
        for pair in raw_query.unwrap_or("").split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if key == "_HLS_skip" {
                return match value {
                    "YES" => Ok(Some(Self::Segments)),
                    "v2" => Ok(Some(Self::SegmentsAndDateranges)),
                    _ => Err("_HLS_skip must be YES or v2"),
                };
            }
        }
        Ok(None)
    }
}

/// Tags of the playlist header (before the first media segment).
const HEADER_TAGS: [&str; 10] = [
    "#EXTM3U",
    "#EXT-X-VERSION:",
    "#EXT-X-TARGETDURATION:",
    "#EXT-X-SERVER-CONTROL:",
    "#EXT-X-PART-INF:",
    "#EXT-X-MEDIA-SEQUENCE:",
    "#EXT-X-DISCONTINUITY-SEQUENCE:",
    "#EXT-X-INDEPENDENT-SEGMENTS",
    "#EXT-X-PLAYLIST-TYPE:",
    "#EXT-X-START:",
];

/// One media segment: its lines (tags, then the URI line) and its `#EXTINF` duration.
struct Segment<'a> {
    lines: Vec<&'a str>,
    ms: u64,
}

/// A media playlist split into header, complete media segments and what follows them (parts
/// of the open segment, preload hint, rendition reports).
struct Playlist<'a> {
    header: Vec<&'a str>,
    segments: Vec<Segment<'a>>,
    trailer: Vec<&'a str>,
}

impl<'a> Playlist<'a> {
    /// `None` for anything but a live media playlist this module may change: a multivariant
    /// playlist, a finished (`EXT-X-ENDLIST`) or VOD playlist, or one that is already a
    /// delta update.
    fn parse(text: &'a str) -> Option<Self> {
        let mut lines = text.lines().peekable();
        let mut header = Vec::new();
        while let Some(line) = lines.next_if(|l| HEADER_TAGS.iter().any(|t| l.starts_with(t))) {
            header.push(line);
        }
        if !header
            .iter()
            .any(|l| l.starts_with("#EXT-X-TARGETDURATION:"))
            || header.contains(&"#EXT-X-PLAYLIST-TYPE:VOD")
        {
            return None;
        }
        let mut segments = Vec::new();
        let mut pending = Vec::new();
        let mut ms = 0;
        for line in lines {
            if line == "#EXT-X-ENDLIST" || line.starts_with("#EXT-X-SKIP:") {
                return None;
            }
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("#EXTINF:") {
                ms = parse_ms(rest.split(',').next().unwrap_or(""));
            }
            pending.push(line);
            if !line.starts_with('#') {
                segments.push(Segment {
                    lines: std::mem::take(&mut pending),
                    ms,
                });
                ms = 0;
            }
        }
        Some(Self {
            header,
            segments,
            trailer: pending,
        })
    }

    fn header_tag(&self, tag: &str) -> Option<&'a str> {
        self.header.iter().find_map(|l| l.strip_prefix(tag))
    }

    /// The target duration in seconds.
    fn target_duration(&self) -> u64 {
        self.header_tag("#EXT-X-TARGETDURATION:")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1)
    }

    /// The duration of the complete segments, milliseconds.
    fn duration_ms(&self) -> u64 {
        self.segments.iter().map(|s| s.ms).sum()
    }
}

/// Seconds as written in a playlist (`4.000`, `12`) to whole milliseconds.
fn parse_ms(value: &str) -> u64 {
    let (whole, frac) = value.trim().split_once('.').unwrap_or((value.trim(), ""));
    let whole: u64 = whole.parse().unwrap_or(0);
    let mut frac_ms = 0;
    let mut scale = 100;
    for b in frac.bytes().take(3) {
        if !b.is_ascii_digit() {
            break;
        }
        frac_ms += u64::from(b - b'0') * scale;
        scale /= 10;
    }
    whole.saturating_mul(1000).saturating_add(frac_ms)
}

/// Milliseconds as seconds with three decimals.
fn secs(out: &mut String, ms: u64) {
    let _ = write!(out, "{}.{:03}", ms / 1000, ms % 1000);
}

/// The value of attribute `name` of a tag's attribute list (quotes removed).
fn attribute<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=')?;
        let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
            let end = quoted.find('"')?;
            (&quoted[..end], quoted[end + 1..].trim_start_matches(','))
        } else {
            after.split_once(',').unwrap_or((after, ""))
        };
        if key == name {
            return Some(value);
        }
        rest = next;
    }
    None
}

/// Adds `CAN-SKIP-UNTIL` (and `CAN-SKIP-DATERANGES=YES` when `dateranges`) to a live media
/// playlist (see the module documentation). Anything else, a playlist that already
/// advertises it, and a plain playlist that is not longer than the skip boundary come back
/// unchanged.
#[must_use]
pub fn advertise(text: String, dateranges: bool) -> String {
    let Some(playlist) = Playlist::parse(&text) else {
        return text;
    };
    let boundary_ms = SKIP_BOUNDARY_TARGETS * playlist.target_duration() * 1000;
    let mut attrs = String::from("CAN-SKIP-UNTIL=");
    secs(&mut attrs, boundary_ms);
    if dateranges {
        attrs.push_str(",CAN-SKIP-DATERANGES=YES");
    }
    let control = playlist.header_tag("#EXT-X-SERVER-CONTROL:");
    if control.is_some_and(|c| attribute(c, "CAN-SKIP-UNTIL").is_some())
        || (control.is_none() && playlist.duration_ms() <= boundary_ms)
    {
        return text;
    }
    let mut out = String::with_capacity(text.len() + 80);
    for line in &playlist.header {
        match line.strip_prefix("#EXT-X-SERVER-CONTROL:") {
            Some(c) => {
                out.push_str("#EXT-X-SERVER-CONTROL:");
                match c.strip_prefix("CAN-BLOCK-RELOAD=YES") {
                    Some(rest) => {
                        let _ = write!(out, "CAN-BLOCK-RELOAD=YES,{attrs}{rest}");
                    }
                    None => {
                        let _ = write!(out, "{c},{attrs}");
                    }
                }
                out.push('\n');
            }
            None => {
                out.push_str(line);
                out.push('\n');
                if control.is_none() && line.starts_with("#EXT-X-TARGETDURATION:") {
                    let _ = writeln!(out, "#EXT-X-SERVER-CONTROL:{attrs}");
                }
            }
        }
    }
    push_body(&mut out, &playlist.segments, &playlist.trailer);
    out
}

fn push_body(out: &mut String, segments: &[Segment<'_>], trailer: &[&str]) {
    for line in segments
        .iter()
        .flat_map(|s| s.lines.iter())
        .chain(trailer.iter())
    {
        out.push_str(line);
        out.push('\n');
    }
}

/// The ids of the `EXT-X-DATERANGE` tags in `text`.
pub fn daterange_ids(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter_map(|l| l.strip_prefix("#EXT-X-DATERANGE:"))
        .filter_map(|attrs| attribute(attrs, "ID"))
}

/// The `EXT-X-MEDIA-SEQUENCE` of a media playlist.
#[must_use]
pub fn media_sequence(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .and_then(|v| v.trim().parse().ok())
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fff]Z` (what [`xs_datetime`] writes).
fn parse_datetime(text: &str) -> Option<SystemTime> {
    let text = text.trim().strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut date = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let (time, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut time = time.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (time.next()??, time.next()??, time.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = u64::try_from(days * 86_400 + h * 3600 + m * 60 + s).ok()?;
    let ms = parse_ms(&format!("0.{frac}"));
    Some(UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(ms))
}

/// What applies to the segment after a run of skipped segments.
#[derive(Default)]
struct Carried<'a> {
    map: Option<&'a str>,
    /// The key tags in effect, one per `KEYFORMAT`, in the order they were set.
    keys: Vec<(&'a str, &'a str)>,
    /// The date of the next segment, if a date is known.
    date: Option<SystemTime>,
    dateranges: Vec<&'a str>,
}

impl<'a> Carried<'a> {
    fn take(&mut self, segment: &Segment<'a>) {
        for line in &segment.lines {
            if line.starts_with("#EXT-X-MAP:") {
                self.map = Some(line);
            } else if let Some(attrs) = line.strip_prefix("#EXT-X-KEY:") {
                if attribute(attrs, "METHOD") == Some("NONE") {
                    self.keys.clear();
                } else {
                    let format = attribute(attrs, "KEYFORMAT").unwrap_or("identity");
                    match self.keys.iter_mut().find(|(f, _)| *f == format) {
                        Some(entry) => entry.1 = line,
                        None => self.keys.push((format, line)),
                    }
                }
            } else if let Some(t) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
                self.date = parse_datetime(t);
            } else if line.starts_with("#EXT-X-DATERANGE:") {
                self.dateranges.push(line);
            }
        }
        self.date = self.date.map(|d| d + Duration::from_millis(segment.ms));
    }
}

/// The delta update of `text` for `skip` (see the module documentation), or `None` when the
/// playlist does not advertise `CAN-SKIP-UNTIL` or has nothing old enough to skip: then the
/// full playlist is the answer. `removed` are the ids of date ranges that left the playlist
/// recently (for `RECENTLY-REMOVED-DATERANGES`; only used with `v2`).
#[must_use]
pub fn delta(text: &str, skip: Skip, removed: &[String]) -> Option<String> {
    let playlist = Playlist::parse(text)?;
    let control = playlist.header_tag("#EXT-X-SERVER-CONTROL:")?;
    let boundary_ms = parse_ms(attribute(control, "CAN-SKIP-UNTIL")?);
    if boundary_ms == 0 {
        return None;
    }
    let skip_dateranges = skip == Skip::SegmentsAndDateranges
        && attribute(control, "CAN-SKIP-DATERANGES") == Some("YES");
    // Skip the leading segments that end at least the boundary before the end.
    let total = playlist.duration_ms();
    let mut end = 0;
    let skipped = playlist
        .segments
        .iter()
        .take_while(|s| {
            end += s.ms;
            total - end >= boundary_ms
        })
        .count();
    if skipped == 0 {
        return None;
    }
    let (gone, kept) = playlist.segments.split_at(skipped);
    let mut carried = Carried::default();
    for s in gone {
        carried.take(s);
    }

    let mut out = String::with_capacity(text.len() / 2 + 200);
    let version = if skip_dateranges { 10 } else { 9 };
    for line in &playlist.header {
        match line
            .strip_prefix("#EXT-X-VERSION:")
            .and_then(|v| v.trim().parse::<u32>().ok())
        {
            Some(v) => {
                let _ = writeln!(out, "#EXT-X-VERSION:{}", v.max(version));
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    let _ = write!(out, "#EXT-X-SKIP:SKIPPED-SEGMENTS={skipped}");
    if skip_dateranges {
        let present: Vec<&str> = daterange_ids(text).collect();
        let mut ids: Vec<&str> = Vec::new();
        for id in removed {
            let id = id.as_str();
            if !id.is_empty()
                && !id.contains(['"', '\t', '\n', '\r'])
                && !present.contains(&id)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        let _ = write!(out, ",RECENTLY-REMOVED-DATERANGES=\"{}\"", ids.join("\t"));
    }
    out.push('\n');
    if !skip_dateranges {
        for line in &carried.dateranges {
            out.push_str(line);
            out.push('\n');
        }
    }
    // What the first kept segment sets itself is not repeated.
    let own: Vec<&str> = kept.first().map_or_else(Vec::new, |s| {
        s.lines
            .iter()
            .copied()
            .filter(|l| l.starts_with('#'))
            .collect()
    });
    let own_date = own
        .iter()
        .any(|l| l.starts_with("#EXT-X-PROGRAM-DATE-TIME:"));
    if let Some(date) = carried.date.filter(|_| !own_date) {
        let _ = writeln!(out, "#EXT-X-PROGRAM-DATE-TIME:{}", xs_datetime(date));
    }
    if let Some(map) = carried
        .map
        .filter(|_| !own.iter().any(|l| l.starts_with("#EXT-X-MAP:")))
    {
        out.push_str(map);
        out.push('\n');
    }
    let own_keys: Vec<&str> = own
        .iter()
        .filter_map(|l| l.strip_prefix("#EXT-X-KEY:"))
        .collect();
    if !own_keys
        .iter()
        .any(|k| attribute(k, "METHOD") == Some("NONE"))
    {
        for (format, line) in &carried.keys {
            if !own_keys
                .iter()
                .any(|k| attribute(k, "KEYFORMAT").unwrap_or("identity") == *format)
            {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    push_body(&mut out, kept, &playlist.trailer);
    Some(out)
}

#[cfg(test)]
#[path = "hls_delta_tests.rs"]
mod tests;
