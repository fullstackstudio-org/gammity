//! A streaming XMLTV parser.
//!
//! The parser reads events from any [`BufRead`] with `quick-xml` and never builds a document
//! tree: memory use is bounded by what it keeps, not by the file size. It keeps
//!
//! - every declared channel (id, display names, icon), and
//! - the programmes of the channels in the [`Demand`], inside the requested window.
//!
//! Everything else (programmes of unused channels, `credits`, `video`, ...) is skipped without
//! allocating. Entities other than the predefined ones and character references are never
//! expanded, and a `DOCTYPE` is ignored, so a hostile file cannot pull in external entities or
//! blow up through nested entity definitions.
//!
//! The XMLTV time format (`20260131203000 +0100`, partial forms, naive times) is handled by
//! [`parse_time`].

use std::collections::HashMap;
use std::io::BufRead;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jiff::civil::DateTime;
use jiff::tz::{Offset, TimeZone};
use quick_xml::XmlVersion;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::reader::Reader;

use crate::demand::{DAY_S, Demand};
use crate::idmap::SourceIdMap;
use crate::model::{Channel, LangText, Programme, SystemValue};

/// Limits on what one XMLTV document may contain (Security Considerations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Largest download or file, compressed bytes.
    pub max_download_bytes: u64,
    /// Largest document after decompression.
    pub max_uncompressed_bytes: u64,
    /// Most channels kept.
    pub max_channels: usize,
    /// Most programmes kept; more are dropped with a warning.
    pub max_programmes: usize,
    /// Longest text kept per element; the rest is cut off.
    pub max_text_bytes: usize,
    /// Deepest element nesting.
    pub max_depth: usize,
    /// Most texts kept per kind (titles, descriptions, ...) per programme.
    pub max_texts_per_programme: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_download_bytes: 200 * 1024 * 1024,
            max_uncompressed_bytes: 2 * 1024 * 1024 * 1024,
            max_channels: 100_000,
            max_programmes: 1_000_000,
            max_text_bytes: 16 * 1024,
            max_depth: 32,
            max_texts_per_programme: 8,
        }
    }
}

/// Everything the parser needs besides the bytes.
#[derive(Debug)]
pub struct ParseOptions<'a> {
    /// The current time, Unix seconds; the window starts here.
    pub now: i64,
    /// Time zone for times without an offset; UTC when `None`.
    pub tz: Option<&'a TimeZone>,
    /// The id maps that apply to this source.
    pub id_map: &'a SourceIdMap,
    /// The channels to keep programmes of.
    pub demand: &'a Demand,
    /// Size limits.
    pub limits: &'a Limits,
    /// Set to abort the parse (shutdown, source removed).
    pub cancel: &'a AtomicBool,
}

/// The result of parsing one document.
#[derive(Debug, Default)]
pub struct Parsed {
    /// Declared channels, in file order.
    pub channels: Vec<Channel>,
    /// Programmes per channel id (after the id maps), not yet sorted or cleaned.
    pub programmes: HashMap<Arc<str>, Vec<Programme>>,
    /// Programme elements in the document.
    pub programmes_seen: u64,
    /// Things worth telling the operator (capped).
    pub warnings: Vec<String>,
}

/// Why a document could not be parsed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum XmltvError {
    /// Malformed XML or a read error.
    #[error("{0}")]
    Xml(String),
    /// Well-formed XML that is not an XMLTV document.
    #[error("not an XMLTV document: {0}")]
    NotXmltv(String),
    /// The document ends before the root element is closed.
    #[error("the document is incomplete (unexpected end of file)")]
    Truncated,
    /// More levels of nesting than allowed.
    #[error("elements are nested deeper than {0} levels")]
    TooDeep(usize),
    /// The parse was cancelled.
    #[error("cancelled")]
    Cancelled,
}

/// Most warnings kept per parse.
const MAX_WARNINGS: usize = 20;
/// How many events pass between two checks of the cancel flag.
const CANCEL_CHECK_EVERY: u32 = 1024;
/// A programme without `stop` is only kept when it started less than this long ago.
const MISSING_STOP_GRACE_S: i64 = DAY_S;

/// Elements the parser distinguishes; everything else is [`El::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum El {
    Tv,
    Channel,
    DisplayName,
    Icon,
    Programme,
    Title,
    SubTitle,
    Desc,
    Category,
    Rating,
    RatingValue,
    EpisodeNum,
    Other,
}

impl El {
    fn is_text(self) -> bool {
        matches!(
            self,
            Self::DisplayName
                | Self::Title
                | Self::SubTitle
                | Self::Desc
                | Self::Category
                | Self::RatingValue
                | Self::EpisodeNum
        )
    }
}

/// What the id maps and the demand decided about one channel id of the file.
#[derive(Debug, Clone)]
struct Resolved {
    id: Arc<str>,
    /// Days to keep programmes for; `None` when nobody uses the channel.
    days: Option<u32>,
    /// Days of programmes that have ended to keep as well.
    past_days: u32,
}

#[derive(Default)]
struct ChannelBuilder {
    id: Option<Arc<str>>,
    /// Whether this declaration is a duplicate and is ignored.
    ignored: bool,
    names: Vec<LangText>,
    icon: Option<Box<str>>,
}

#[derive(Default)]
struct ProgrammeBuilder {
    channel: Option<Arc<str>>,
    start: i64,
    stop: i64,
    titles: Vec<LangText>,
    sub_titles: Vec<LangText>,
    descs: Vec<LangText>,
    categories: Vec<LangText>,
    rating: Option<SystemValue>,
    rating_system: Option<Box<str>>,
    episode_nums: Vec<SystemValue>,
}

struct State<'a> {
    opts: &'a ParseOptions<'a>,
    out: Parsed,
    stack: Vec<El>,
    root_seen: bool,
    root_closed: bool,
    /// Text of the text element being read.
    text: String,
    /// `lang` / `system` attribute of the text element being read.
    cur_lang: Option<Arc<str>>,
    cur_system: Option<Box<str>>,
    channel: ChannelBuilder,
    programme: Option<ProgrammeBuilder>,
    langs: HashMap<String, Arc<str>>,
    resolved: HashMap<String, Resolved>,
    declared: HashMap<Arc<str>, ()>,
    kept: usize,
    dropped_over_limit: u64,
    bad_times: u64,
}

/// Parses an XMLTV document.
///
/// # Errors
///
/// Fails on malformed or truncated XML, on a root element other than `tv`, on nesting deeper
/// than the limit, on a read error of `input` and when `opts.cancel` is set.
pub fn parse<R: BufRead>(input: R, opts: &ParseOptions<'_>) -> Result<Parsed, XmltvError> {
    let mut reader = Reader::from_reader(input);
    let mut buf = Vec::with_capacity(8 * 1024);
    let mut st = State {
        opts,
        out: Parsed::default(),
        stack: Vec::new(),
        root_seen: false,
        root_closed: false,
        text: String::new(),
        cur_lang: None,
        cur_system: None,
        channel: ChannelBuilder::default(),
        programme: None,
        langs: HashMap::new(),
        resolved: HashMap::new(),
        declared: HashMap::new(),
        kept: 0,
        dropped_over_limit: 0,
        bad_times: 0,
    };
    let mut tick = 0u32;
    loop {
        tick = tick.wrapping_add(1);
        if tick.is_multiple_of(CANCEL_CHECK_EVERY) && opts.cancel.load(Ordering::Relaxed) {
            return Err(XmltvError::Cancelled);
        }
        buf.clear();
        let event = reader.read_event_into(&mut buf).map_err(|e| {
            XmltvError::Xml(format!(
                "invalid XML near byte {}: {e}",
                reader.buffer_position()
            ))
        })?;
        match event {
            Event::Start(e) => st.start(&e)?,
            Event::Empty(e) => {
                st.start(&e)?;
                st.end();
            }
            Event::End(_) => st.end(),
            Event::Text(t) => {
                if st.collecting() {
                    st.append(&t.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::CData(c) => {
                if st.collecting() {
                    st.append(&c.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(r) => {
                if st.collecting() {
                    st.reference(&r);
                }
            }
            Event::Eof => break,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => {}
        }
    }
    if !st.root_seen {
        return Err(XmltvError::NotXmltv("the document is empty".to_owned()));
    }
    if !st.root_closed || !st.stack.is_empty() {
        return Err(XmltvError::Truncated);
    }
    Ok(st.finish())
}

impl State<'_> {
    fn collecting(&self) -> bool {
        self.stack.last().is_some_and(|el| el.is_text())
    }

    fn warn(&mut self, message: String) {
        if self.out.warnings.len() < MAX_WARNINGS {
            self.out.warnings.push(message);
        }
    }

    fn finish(mut self) -> Parsed {
        if self.bad_times > 0 {
            let n = self.bad_times;
            self.warn(format!(
                "{n} programmes with an unreadable time were skipped"
            ));
        }
        if self.dropped_over_limit > 0 {
            let (n, max) = (self.dropped_over_limit, self.opts.limits.max_programmes);
            self.warn(format!(
                "more than {max} programmes are wanted; {n} were dropped (use fewer channels or days)"
            ));
        }
        self.out
    }

    fn append(&mut self, piece: &str) {
        let room = self
            .opts
            .limits
            .max_text_bytes
            .saturating_sub(self.text.len());
        if room == 0 {
            return;
        }
        if piece.len() <= room {
            self.text.push_str(piece);
        } else {
            let mut cut = room;
            while cut > 0 && !piece.is_char_boundary(cut) {
                cut -= 1;
            }
            self.text.push_str(&piece[..cut]);
        }
    }

    fn reference(&mut self, r: &BytesRef<'_>) {
        if let Ok(Some(c)) = r.resolve_char_ref() {
            let mut b = [0u8; 4];
            self.append(c.encode_utf8(&mut b));
        } else if let Some(s) = resolve_predefined_entity(r) {
            self.append(s);
        }
        // Any other entity is not expanded: dropped.
    }

    fn intern_lang(&mut self, lang: &str) -> Arc<str> {
        if let Some(l) = self.langs.get(lang) {
            return Arc::clone(l);
        }
        let l: Arc<str> = Arc::from(lang);
        // A hostile file with endless distinct tags must not grow this table without bound.
        if self.langs.len() < 1024 {
            self.langs.insert(lang.to_owned(), Arc::clone(&l));
        }
        l
    }

    /// The store id and demand of a channel id as written in the file.
    fn resolve(&mut self, raw: &str) -> Option<Resolved> {
        if let Some(r) = self.resolved.get(raw) {
            return Some(r.clone());
        }
        let mapped = self.opts.id_map.map(raw);
        let r = Resolved {
            id: Arc::from(mapped.as_ref()),
            days: self.opts.demand.days_for(&mapped),
            past_days: self.opts.demand.past_days_for(&mapped),
        };
        if self.resolved.len() < self.opts.limits.max_channels {
            self.resolved.insert(raw.to_owned(), r.clone());
            Some(r)
        } else if r.days.is_some() {
            Some(r)
        } else {
            None
        }
    }

    fn start(&mut self, e: &BytesStart<'_>) -> Result<(), XmltvError> {
        if self.stack.len() >= self.opts.limits.max_depth {
            return Err(XmltvError::TooDeep(self.opts.limits.max_depth));
        }
        let name = e.name();
        let name: &str = name.as_ref();
        let el = match (self.stack.last().copied(), name) {
            (None, "tv") if !self.root_seen => {
                self.root_seen = true;
                El::Tv
            }
            (None, other) => {
                return Err(XmltvError::NotXmltv(format!(
                    "the root element is <{other}>, expected <tv>"
                )));
            }
            (Some(El::Tv), "channel") => {
                self.begin_channel(e);
                El::Channel
            }
            (Some(El::Tv), "programme") => {
                self.begin_programme(e);
                El::Programme
            }
            (Some(El::Channel), "display-name") => {
                self.begin_text(e);
                El::DisplayName
            }
            (Some(El::Channel), "icon") => {
                if self.channel.icon.is_none()
                    && let Some(src) = attr(e, "src")
                {
                    let src: String = src.chars().take(2048).collect();
                    self.channel.icon = Some(src.into_boxed_str());
                }
                El::Icon
            }
            (Some(El::Programme), "title") => {
                self.begin_text(e);
                El::Title
            }
            (Some(El::Programme), "sub-title") => {
                self.begin_text(e);
                El::SubTitle
            }
            (Some(El::Programme), "desc") => {
                self.begin_text(e);
                El::Desc
            }
            (Some(El::Programme), "category") => {
                self.begin_text(e);
                El::Category
            }
            (Some(El::Programme), "episode-num") => {
                self.begin_text(e);
                El::EpisodeNum
            }
            (Some(El::Programme), "rating") => {
                if let Some(p) = &mut self.programme
                    && p.rating.is_none()
                {
                    p.rating_system = attr(e, "system").map(String::into_boxed_str);
                }
                El::Rating
            }
            (Some(El::Rating), "value") => {
                self.begin_text(e);
                El::RatingValue
            }
            _ => El::Other,
        };
        self.stack.push(el);
        Ok(())
    }

    fn begin_text(&mut self, e: &BytesStart<'_>) {
        self.text.clear();
        self.cur_lang = attr(e, "lang").map(|l| self.intern_lang(&l));
        self.cur_system = attr(e, "system").map(String::into_boxed_str);
    }

    fn begin_channel(&mut self, e: &BytesStart<'_>) {
        self.channel = ChannelBuilder::default();
        let Some(raw) = attr(e, "id").filter(|id| !id.is_empty()) else {
            self.channel.ignored = true;
            return;
        };
        let Some(resolved) = self.resolve(&raw) else {
            self.channel.ignored = true;
            return;
        };
        if self.out.channels.len() >= self.opts.limits.max_channels
            || self.declared.contains_key(&resolved.id)
        {
            if self.declared.contains_key(&resolved.id) {
                let id = Arc::clone(&resolved.id);
                self.warn(format!(
                    "channel {id:?} is declared more than once (after id_map); the first one is kept"
                ));
            }
            self.channel.ignored = true;
            return;
        }
        self.channel.id = Some(resolved.id);
    }

    fn begin_programme(&mut self, e: &BytesStart<'_>) {
        self.programme = None;
        self.out.programmes_seen += 1;
        let (mut raw, mut start, mut stop) = (None, None, None);
        for a in e.attributes().flatten() {
            let value = || attr_value(&a);
            match a.key.as_ref() {
                "channel" => raw = Some(value()),
                "start" => start = Some(value()),
                "stop" => stop = Some(value()),
                _ => {}
            }
        }
        let (Some(raw), Some(start)) = (raw, start) else {
            self.bad_times += 1;
            return;
        };
        let Some(resolved) = self.resolve(&raw) else {
            return;
        };
        let Some(days) = resolved.days else {
            return;
        };
        let tz = self.opts.tz;
        let Some(start) = parse_time(&start, tz) else {
            self.bad_times += 1;
            return;
        };
        let stop = match stop {
            Some(s) => match parse_time(&s, tz) {
                Some(t) => Some(t),
                None => {
                    self.bad_times += 1;
                    return;
                }
            },
            None => None,
        };
        let now = self.opts.now;
        let window_end = now.saturating_add(i64::from(days) * DAY_S);
        let past_s = i64::from(resolved.past_days) * DAY_S;
        let over = match stop {
            Some(stop) => stop <= now - past_s,
            None => start < now - MISSING_STOP_GRACE_S.max(past_s),
        };
        if over || start >= window_end {
            return;
        }
        if self.kept >= self.opts.limits.max_programmes {
            self.dropped_over_limit += 1;
            return;
        }
        self.programme = Some(ProgrammeBuilder {
            channel: Some(resolved.id),
            start,
            // `stop == start` marks an unknown end; `clean_overlaps` fills it in.
            stop: stop.unwrap_or(start),
            ..ProgrammeBuilder::default()
        });
    }

    fn end(&mut self) {
        let Some(el) = self.stack.pop() else {
            return;
        };
        match el {
            El::Tv => self.root_closed = true,
            El::Channel => self.commit_channel(),
            El::Programme => self.commit_programme(),
            el if el.is_text() => self.commit_text(el),
            _ => {}
        }
    }

    fn commit_channel(&mut self) {
        let b = std::mem::take(&mut self.channel);
        if b.ignored {
            return;
        }
        if let Some(id) = b.id {
            self.declared.insert(Arc::clone(&id), ());
            self.out.channels.push(Channel {
                id,
                display_names: b.names.into_boxed_slice(),
                icon: b.icon,
                service: None,
            });
        }
    }

    fn commit_programme(&mut self) {
        let Some(b) = self.programme.take() else {
            return;
        };
        let Some(channel) = b.channel else { return };
        self.kept += 1;
        self.out
            .programmes
            .entry(Arc::clone(&channel))
            .or_default()
            .push(Programme {
                channel,
                start: b.start,
                stop: b.stop,
                titles: b.titles.into_boxed_slice(),
                sub_titles: b.sub_titles.into_boxed_slice(),
                descs: b.descs.into_boxed_slice(),
                categories: b.categories.into_boxed_slice(),
                rating: b.rating,
                episode_nums: b.episode_nums.into_boxed_slice(),
            });
    }

    fn commit_text(&mut self, el: El) {
        let text = self.text.trim();
        if text.is_empty() {
            return;
        }
        let max_texts = self.opts.limits.max_texts_per_programme;
        let lang = self.cur_lang.clone();
        let item = || LangText {
            lang: lang.clone(),
            text: Box::from(text),
        };
        match el {
            El::DisplayName => {
                if !self.channel.ignored && self.channel.names.len() < max_texts {
                    let item = item();
                    self.channel.names.push(item);
                }
            }
            El::Title | El::SubTitle | El::Desc | El::Category => {
                let Some(p) = &mut self.programme else { return };
                let list = match el {
                    El::Title => &mut p.titles,
                    El::SubTitle => &mut p.sub_titles,
                    El::Desc => &mut p.descs,
                    _ => &mut p.categories,
                };
                if list.len() < max_texts {
                    list.push(item());
                }
            }
            El::RatingValue => {
                if let Some(p) = &mut self.programme
                    && p.rating.is_none()
                {
                    p.rating = Some(SystemValue {
                        system: p.rating_system.take(),
                        value: Box::from(text),
                    });
                }
            }
            El::EpisodeNum => {
                let system = self.cur_system.clone();
                if let Some(p) = &mut self.programme
                    && p.episode_nums.len() < max_texts
                {
                    p.episode_nums.push(SystemValue {
                        system,
                        value: Box::from(text),
                    });
                }
            }
            _ => {}
        }
    }
}

/// The value of attribute `name`, with the predefined entities resolved.
fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name)
        .map(|a| attr_value(&a))
}

fn attr_value(a: &quick_xml::events::attributes::Attribute<'_>) -> String {
    match a.normalized_value(XmlVersion::Implicit1_0) {
        Ok(v) => v.into_owned(),
        // An unknown entity in an attribute: keep the raw text rather than fail the document.
        Err(_) => a.value.to_string(),
    }
}

/// Parses an XMLTV time: `YYYYMMDDHHMMSS`, optionally followed by an offset (`+0100`,
/// `-05:00`, `Z`, `UTC`), with or without a space in between.
///
/// Shorter forms down to `YYYYMMDD` are accepted (missing parts are zero). Without an offset
/// the time is local time in `tz` (UTC when `None`). Returns Unix seconds, or `None` when the
/// text is not a valid time.
#[must_use]
pub fn parse_time(text: &str, tz: Option<&TimeZone>) -> Option<i64> {
    let text = text.trim();
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if !matches!(digits, 8 | 10 | 12 | 14) {
        return None;
    }
    let (date, rest) = text.split_at(digits);
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        match date.get(range) {
            Some(s) => s.parse().ok(),
            None => Some(0),
        }
    };
    let dt = DateTime::new(
        i16::try_from(num(0..4)?).ok()?,
        i8::try_from(num(4..6)?).ok()?,
        i8::try_from(num(6..8)?).ok()?,
        i8::try_from(num(8..10)?).ok()?,
        i8::try_from(num(10..12)?).ok()?,
        i8::try_from(num(12..14)?).ok()?,
        0,
    )
    .ok()?;
    let rest = rest.trim();
    let ts = if rest.is_empty() {
        match tz {
            Some(tz) => tz.to_timestamp(dt).ok()?,
            None => Offset::UTC.to_timestamp(dt).ok()?,
        }
    } else {
        parse_offset(rest)?.to_timestamp(dt).ok()?
    };
    Some(ts.as_second())
}

fn parse_offset(text: &str) -> Option<Offset> {
    if text.eq_ignore_ascii_case("z")
        || text.eq_ignore_ascii_case("utc")
        || text.eq_ignore_ascii_case("gmt")
    {
        return Some(Offset::UTC);
    }
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let digits: String = digits.chars().filter(|c| *c != ':').collect();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hours, minutes) = match digits.len() {
        2 => (digits.parse::<i32>().ok()?, 0),
        4 => (
            digits[..2].parse::<i32>().ok()?,
            digits[2..].parse::<i32>().ok()?,
        ),
        _ => return None,
    };
    if minutes >= 60 || hours > 23 {
        return None;
    }
    Offset::from_seconds(sign * (hours * 3600 + minutes * 60)).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::idmap::IdTable;

    fn utc(text: &str) -> Option<i64> {
        parse_time(text, None)
    }

    #[test]
    fn times_with_offsets() {
        // 2026-01-31 20:30:00 UTC
        let base = 1_769_891_400;
        assert_eq!(utc("20260131203000 +0000"), Some(base));
        assert_eq!(utc("20260131203000+0000"), Some(base));
        assert_eq!(utc("20260131213000 +0100"), Some(base));
        assert_eq!(utc("20260131153000 -0500"), Some(base));
        assert_eq!(utc("20260131153000 -05:00"), Some(base));
        assert_eq!(utc("20260131203000 Z"), Some(base));
        assert_eq!(utc("20260131203000"), Some(base));
        // Partial forms.
        assert_eq!(utc("202601312030"), Some(base));
        assert_eq!(utc("2026013120"), Some(base - 30 * 60));
        assert_eq!(utc("20260131"), Some(base - (20 * 3600 + 30 * 60)));
    }

    #[test]
    fn naive_times_use_the_zone() {
        let amsterdam = TimeZone::get("Europe/Amsterdam").unwrap();
        // Winter: UTC+1.
        assert_eq!(
            parse_time("20260131213000", Some(&amsterdam)),
            Some(1_769_891_400)
        );
        // Summer: UTC+2 (2026-07-01 12:00 UTC is 14:00 in Amsterdam).
        assert_eq!(
            parse_time("20260701140000", Some(&amsterdam)),
            parse_time("20260701120000 +0000", None)
        );
        // An explicit offset beats the zone.
        assert_eq!(
            parse_time("20260131203000 +0000", Some(&amsterdam)),
            Some(1_769_891_400)
        );
    }

    #[test]
    fn bad_times_are_rejected() {
        for bad in [
            "",
            "soon",
            "2026",
            "202601",
            "20261301000000",
            "20260132000000",
            "20260131250000",
            "20260131203000 +25",
            "20260131203000 +0160",
            "20260131203000 later",
            "20260131203000 +01:0",
        ] {
            assert_eq!(utc(bad), None, "{bad:?}");
        }
    }

    struct Fixture {
        now: i64,
        demand: Demand,
        id_map: SourceIdMap,
        limits: Limits,
        cancel: AtomicBool,
    }

    impl Fixture {
        fn new(wanted: &[(&str, u32)]) -> Self {
            Self {
                now: utc("20260131120000").unwrap(),
                demand: Demand {
                    all_days: None,
                    channels: wanted.iter().map(|(c, d)| ((*c).to_owned(), *d)).collect(),
                    ..Demand::default()
                },
                id_map: SourceIdMap::default(),
                limits: Limits::default(),
                cancel: AtomicBool::new(false),
            }
        }

        fn parse(&self, xml: &str) -> Result<Parsed, XmltvError> {
            parse(
                xml.as_bytes(),
                &ParseOptions {
                    now: self.now,
                    tz: None,
                    id_map: &self.id_map,
                    demand: &self.demand,
                    limits: &self.limits,
                    cancel: &self.cancel,
                },
            )
        }
    }

    const DOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE tv SYSTEM "xmltv.dtd">
<tv generator-info-name="test">
  <channel id="one.example">
    <display-name lang="nl">Een</display-name>
    <display-name>One &amp; Co</display-name>
    <icon src="http://img.example/one.png"/>
    <url>http://one.example</url>
  </channel>
  <channel id="two.example"><display-name>Two</display-name></channel>
  <programme start="20260131110000 +0000" stop="20260131130000 +0000" channel="one.example">
    <title lang="nl">Nieuws &#233;n weer</title>
    <sub-title>Aflevering</sub-title>
    <desc lang="nl"><![CDATA[Met <b>veel</b> nieuws]]></desc>
    <category lang="nl">Nieuws</category>
    <credits><director>X</director></credits>
    <episode-num system="xmltv_ns">0.1.</episode-num>
    <rating system="kijkwijzer"><value>12</value></rating>
  </programme>
  <programme start="20260131130000 +0000" stop="20260131140000 +0000" channel="one.example">
    <title>Late</title>
  </programme>
  <programme start="20260131130000 +0000" stop="20260131140000 +0000" channel="two.example">
    <title>Not wanted</title>
  </programme>
  <programme start="20260131130000 +0000" stop="20260131140000 +0000" channel="undeclared">
    <title>Unknown channel</title>
  </programme>
</tv>"#;

    #[test]
    fn parses_channels_and_wanted_programmes() {
        let f = Fixture::new(&[("one.example", 3)]);
        let parsed = f.parse(DOC).unwrap();
        assert_eq!(parsed.channels.len(), 2);
        let one = &parsed.channels[0];
        assert_eq!(&*one.id, "one.example");
        assert_eq!(one.display_names.len(), 2);
        assert_eq!(&*one.display_names[0].text, "Een");
        assert_eq!(one.display_names[0].lang.as_deref(), Some("nl"));
        assert_eq!(&*one.display_names[1].text, "One & Co");
        assert_eq!(one.icon.as_deref(), Some("http://img.example/one.png"));
        assert_eq!(parsed.programmes_seen, 4);
        assert_eq!(parsed.programmes.len(), 1);
        let progs = &parsed.programmes["one.example"];
        assert_eq!(progs.len(), 2);
        let p = &progs[0];
        assert_eq!(p.start, utc("20260131110000").unwrap());
        assert_eq!(p.stop, utc("20260131130000").unwrap());
        assert_eq!(p.primary_title(), Some("Nieuws \u{e9}n weer"));
        assert_eq!(&*p.sub_titles[0].text, "Aflevering");
        assert_eq!(&*p.descs[0].text, "Met <b>veel</b> nieuws");
        assert_eq!(&*p.categories[0].text, "Nieuws");
        assert_eq!(p.rating.as_ref().map(|r| &*r.value), Some("12"));
        assert_eq!(
            p.rating.as_ref().and_then(|r| r.system.as_deref()),
            Some("kijkwijzer")
        );
        assert_eq!(p.episode_nums[0].system.as_deref(), Some("xmltv_ns"));
        assert_eq!(&*p.episode_nums[0].value, "0.1.");
    }

    #[test]
    fn window_keeps_only_programmes_that_matter() {
        let mut f = Fixture::new(&[("c", 1)]);
        f.now = utc("20260131120000").unwrap();
        let xml = r#"<tv><channel id="c"/>
          <programme start="20260131000000" stop="20260131110000" channel="c"><title>past</title></programme>
          <programme start="20260131110000" stop="20260131120001" channel="c"><title>running</title></programme>
          <programme start="20260201110000" stop="20260201115959" channel="c"><title>last</title></programme>
          <programme start="20260201120000" stop="20260201130000" channel="c"><title>beyond</title></programme>
        </tv>"#;
        let parsed = f.parse(xml).unwrap();
        let titles: Vec<_> = parsed.programmes["c"]
            .iter()
            .filter_map(Programme::primary_title)
            .collect();
        assert_eq!(titles, vec!["running", "last"]);
    }

    #[test]
    fn a_past_demand_keeps_ended_programmes_inside_its_days() {
        let mut f = Fixture::new(&[("c", 1)]);
        f.now = utc("20260131120000").unwrap();
        f.demand.past.insert("c".to_owned(), 2);
        let xml = r#"<tv><channel id="c"/>
          <programme start="20260128000000" stop="20260128100000" channel="c"><title>too old</title></programme>
          <programme start="20260129110000" stop="20260129120001" channel="c"><title>two days ago</title></programme>
          <programme start="20260131000000" stop="20260131110000" channel="c"><title>this morning</title></programme>
          <programme start="20260131110000" stop="20260131120001" channel="c"><title>running</title></programme>
        </tv>"#;
        let parsed = f.parse(xml).unwrap();
        let titles: Vec<_> = parsed.programmes["c"]
            .iter()
            .filter_map(Programme::primary_title)
            .collect();
        assert_eq!(titles, vec!["two days ago", "this morning", "running"]);
    }

    #[test]
    fn id_maps_rename_channels_and_programmes() {
        let mut f = Fixture::new(&[("new-one", 3)]);
        f.id_map = SourceIdMap {
            source: IdTable::from([("one.example".to_owned(), "mid".to_owned())]),
            global: IdTable::from([("mid".to_owned(), "new-one".to_owned())]),
        };
        let parsed = f.parse(DOC).unwrap();
        assert_eq!(&*parsed.channels[0].id, "new-one");
        assert_eq!(&*parsed.channels[1].id, "two.example");
        assert_eq!(parsed.programmes["new-one"].len(), 2);
        assert_eq!(&*parsed.programmes["new-one"][0].channel, "new-one");
    }

    #[test]
    fn missing_stop_is_marked_for_filling() {
        let f = Fixture::new(&[("c", 2)]);
        let xml = r#"<tv><programme start="20260131130000" channel="c"><title>t</title></programme></tv>"#;
        let parsed = f.parse(xml).unwrap();
        let p = &parsed.programmes["c"][0];
        assert_eq!(p.stop, p.start);
        assert_eq!(parsed.channels.len(), 0);
    }

    #[test]
    fn duplicate_channel_declarations_keep_the_first() {
        let f = Fixture::new(&[]);
        let xml = r#"<tv><channel id="a"><display-name>First</display-name></channel>
          <channel id="a"><display-name>Second</display-name></channel></tv>"#;
        let parsed = f.parse(xml).unwrap();
        assert_eq!(parsed.channels.len(), 1);
        assert_eq!(&*parsed.channels[0].display_names[0].text, "First");
        assert_eq!(parsed.warnings.len(), 1);
    }

    #[test]
    fn broken_documents_are_errors() {
        let f = Fixture::new(&[("c", 3)]);
        let cases = [
            ("", "empty"),
            ("<tv><channel id=\"a\"></tv>", "mismatched end tag"),
            ("<tv><channel id=\"a\"/>", "truncated"),
            ("<tv><programme start=\"2026", "cut inside a tag"),
            ("<html><body/></html>", "not xmltv"),
            ("plain text", "not xml"),
        ];
        for (xml, why) in cases {
            assert!(f.parse(xml).is_err(), "{why}: {xml:?}");
        }
        assert!(matches!(f.parse("<tv>"), Err(XmltvError::Truncated)));
        assert!(matches!(f.parse("<html/>"), Err(XmltvError::NotXmltv(_))));
    }

    #[test]
    fn entities_are_never_expanded() {
        let f = Fixture::new(&[("c", 3)]);
        let xml = r#"<!DOCTYPE tv [<!ENTITY boom "BOOM"><!ENTITY ext SYSTEM "file:///etc/passwd">]>
          <tv><programme start="20260131130000 +0000" stop="20260131140000 +0000" channel="c">
          <title>a&boom;b&ext;c &lt;&#x41;</title></programme></tv>"#;
        let parsed = f.parse(xml).unwrap();
        assert_eq!(parsed.programmes["c"][0].primary_title(), Some("abc <A"));
    }

    #[test]
    fn nesting_and_text_are_bounded() {
        let mut f = Fixture::new(&[("c", 3)]);
        f.limits.max_depth = 4;
        assert_eq!(
            f.parse("<tv><a><b><c><d></d></c></b></a></tv>").map(|_| ()),
            Err(XmltvError::TooDeep(4))
        );
        f.limits = Limits {
            max_text_bytes: 8,
            ..Limits::default()
        };
        let xml = r#"<tv><programme start="20260131130000 +0000" stop="20260131140000 +0000" channel="c">
          <title>0123456789abcdef</title></programme></tv>"#;
        let parsed = f.parse(xml).unwrap();
        assert_eq!(parsed.programmes["c"][0].primary_title(), Some("01234567"));
    }

    #[test]
    fn programme_limit_drops_with_a_warning() {
        let mut f = Fixture::new(&[("c", 3)]);
        f.limits.max_programmes = 2;
        let mut xml = String::from("<tv>");
        for i in 0..5 {
            xml.push_str(&format!(
                r#"<programme start="2026013113{i:02}00 +0000" stop="2026013113{i:02}59 +0000" channel="c"><title>t</title></programme>"#
            ));
        }
        xml.push_str("</tv>");
        let parsed = f.parse(&xml).unwrap();
        assert_eq!(parsed.programmes["c"].len(), 2);
        assert!(parsed.warnings.iter().any(|w| w.contains("dropped")));
    }

    #[test]
    fn cancel_flag_aborts() {
        let f = Fixture::new(&[("c", 3)]);
        f.cancel.store(true, Ordering::Relaxed);
        let mut xml = String::from("<tv>");
        for _ in 0..3000 {
            xml.push_str("<x/>");
        }
        xml.push_str("</tv>");
        assert_eq!(f.parse(&xml).map(|_| ()), Err(XmltvError::Cancelled));
    }
}
