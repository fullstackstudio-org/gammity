//! Sources of type `hook`: a guide that is not XMLTV, delivered by a hook of the embedding
//! application (`epg.fetch`, docs/hooks.md) as **gammity EPG JSON, version 1**.
//!
//! This crate knows nothing about the hook engine: the application supplies an [`EpgHook`]
//! per hook id through [`EpgHooks`] (the pattern of [`crate::remote`]). The manager asks the
//! hook on the source's `refresh_s` and parses the answer here, on the blocking pool, into the
//! same [`Parsed`] an XMLTV document gives: the id maps, the demand window and the
//! [`Limits`] of the XMLTV path apply unchanged.
//!
//! ```json
//! { "etag": "2026-12-03T05:00Z",
//!   "channels": [ { "id": "101", "name": "Example News", "icon": "https://img.example.net/news.png" } ],
//!   "programmes": [ { "channel": "101", "start": "2026-12-03T18:00:00Z", "stop": 1764788400,
//!                     "title": "Evening News", "sub_title": [ { "lang": "en", "text": "Thursday" } ],
//!                     "desc": "The news of the day.", "categories": ["News"],
//!                     "rating": { "system": "NICAM", "value": "AL" },
//!                     "episode": [ { "system": "xmltv_ns", "value": "1.4." } ] } ] }
//! ```
//!
//! `{ "unchanged": true }` keeps the data in use. Unknown fields are ignored; a programme
//! that breaks a rule is skipped and counted, and the first reason is reported.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::Value;

use crate::demand::{DAY_S, Demand};
use crate::idmap::SourceIdMap;
use crate::model::{Channel, LangText, Programme, SystemValue};
use crate::xmltv::{Limits, Parsed};

/// Most warnings kept per parse (as for XMLTV).
const MAX_WARNINGS: usize = 20;
/// Days of programmes asked for when nobody says how many.
const DEFAULT_DAYS: u32 = 7;
/// Longest icon URL kept (as for XMLTV).
const MAX_ICON: usize = 2048;

/// What a `hook` source asks its hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpgHookRequest {
    /// The source id.
    pub source: String,
    /// The source's `params`.
    pub params: BTreeMap<String, String>,
    /// The channel ids streams and exports ask this source for, before the id maps; empty
    /// means "all you have".
    pub channels: Vec<String>,
    /// Start of the window gammity keeps, Unix seconds.
    pub from: i64,
    /// End of the window gammity keeps, Unix seconds.
    pub to: i64,
    /// The `etag` of the answer in use.
    pub etag: Option<String>,
}

/// What the hook answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpgHookAnswer {
    /// A gammity EPG JSON document (parsed by [`parse`]; it may still say `unchanged`).
    Document(Bytes),
    /// Keep the data in use (`204`, an empty answer).
    Unchanged,
}

/// One hook that delivers guides.
#[async_trait]
pub trait EpgHook: Send + Sync + fmt::Debug {
    /// Asks the hook. The error is a message for people; it never holds a URL or a secret.
    async fn fetch(&self, request: EpgHookRequest) -> Result<EpgHookAnswer, String>;
}

/// Finds the hook a `hook` source names.
pub trait EpgHooks: Send + Sync + fmt::Debug {
    /// The hook with id `id`, or why there is none to ask (unknown, disabled).
    ///
    /// # Errors
    ///
    /// A message for people.
    fn hook(&self, id: &str) -> Result<Arc<dyn EpgHook>, String>;
}

/// The request of a source with `demand`, `id_map` and `params` at `now`.
#[must_use]
pub fn request(
    source: &str,
    params: &BTreeMap<String, String>,
    id_map: &SourceIdMap,
    demand: &Demand,
    etag: Option<String>,
    now: i64,
) -> EpgHookRequest {
    let channels = if demand.all_days.is_some() {
        Vec::new()
    } else {
        raw_ids(id_map, demand.channels.keys())
    };
    let days = demand
        .all_days
        .into_iter()
        .chain(demand.channels.values().copied())
        .max()
        .unwrap_or(DEFAULT_DAYS)
        .max(1);
    let past = demand.past.values().copied().max().unwrap_or(0);
    EpgHookRequest {
        source: source.to_owned(),
        params: params.clone(),
        channels,
        from: now.saturating_sub(i64::from(past) * DAY_S),
        to: now.saturating_add(i64::from(days) * DAY_S),
        etag,
    }
}

/// The ids as the hook knows them (before the id maps) of the store ids `wanted`: the keys of
/// the tables that map to a wanted id, else the id itself when no table renames it.
fn raw_ids<'a>(map: &SourceIdMap, wanted: impl Iterator<Item = &'a String>) -> Vec<String> {
    let keys: Vec<&str> = map
        .source
        .keys()
        .chain(map.global.keys())
        .map(String::as_str)
        .collect();
    let mut out: Vec<String> = Vec::new();
    for w in wanted {
        let renamed: Vec<&str> = keys
            .iter()
            .copied()
            .filter(|k| map.map(k).as_ref() == w.as_str())
            .collect();
        if renamed.is_empty() {
            if map.map(w).as_ref() == w.as_str() {
                out.push(w.clone());
            }
        } else {
            out.extend(renamed.into_iter().map(str::to_owned));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// What the answer said.
#[derive(Debug)]
pub enum HookParsed {
    /// `{ "unchanged": true }`: keep the data in use.
    Unchanged,
    /// A new guide.
    Data {
        /// The channels and programmes, as an XMLTV document gives them.
        parsed: Parsed,
        /// The answer's `etag`.
        etag: Option<String>,
    },
}

/// Why an answer could not be used. The message is for people.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HookParseError {
    /// Not a gammity EPG JSON document.
    #[error("the answer is not gammity EPG JSON: {0}")]
    Invalid(String),
    /// Larger than the limits allow.
    #[error("the answer is larger than {0} bytes")]
    TooLarge(u64),
    /// The parse was cancelled.
    #[error("cancelled")]
    Cancelled,
}

/// The parts of a parse besides the bytes.
#[derive(Debug)]
pub struct HookParseOptions<'a> {
    /// The current time, Unix seconds; the window starts here.
    pub now: i64,
    /// The id maps that apply to this source.
    pub id_map: &'a SourceIdMap,
    /// The channels to keep programmes of.
    pub demand: &'a Demand,
    /// Size limits.
    pub limits: &'a Limits,
    /// Set to abort the parse (shutdown, source removed).
    pub cancel: &'a AtomicBool,
}

/// A text, or a list of texts with languages.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Texts {
    One(String),
    Many(Vec<TextItem>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum TextItem {
    Plain(String),
    Lang {
        #[serde(default)]
        lang: Option<String>,
        text: String,
    },
}

#[derive(Debug, Deserialize)]
struct SysValue {
    #[serde(default)]
    system: Option<String>,
    value: String,
}

/// A time: RFC 3339 with an offset, or Unix seconds.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Time {
    Seconds(i64),
    Float(f64),
    Text(String),
}

#[derive(Debug, Deserialize)]
struct JsonChannel {
    id: String,
    #[serde(default)]
    name: Option<Texts>,
    #[serde(default)]
    icon: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JsonProgramme {
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    start: Option<Time>,
    #[serde(default)]
    stop: Option<Time>,
    #[serde(default)]
    title: Option<Texts>,
    #[serde(default)]
    sub_title: Option<Texts>,
    #[serde(default)]
    desc: Option<Texts>,
    #[serde(default)]
    categories: Option<Vec<TextItem>>,
    #[serde(default)]
    rating: Option<SysValue>,
    #[serde(default)]
    episode: Option<Vec<SysValue>>,
}

/// One entry of a list: what it is, or why it is not usable.
#[derive(Debug)]
enum Entry<T> {
    Ok(T),
    Bad(String),
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Entry<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // One entry at a time goes through a `Value`, so a bad entry is skipped instead of
        // failing the whole document.
        let value = Value::deserialize(d)?;
        Ok(match serde_json::from_value::<T>(value) {
            Ok(t) => Self::Ok(t),
            Err(e) => Self::Bad(short(&e.to_string())),
        })
    }
}

#[derive(Debug, Deserialize)]
struct Document {
    #[serde(default)]
    unchanged: bool,
    #[serde(default)]
    etag: Option<Value>,
    #[serde(default)]
    channels: Vec<Entry<JsonChannel>>,
    #[serde(default)]
    programmes: Vec<Entry<JsonProgramme>>,
}

/// A serde message without the line and column of the document it came from.
fn short(message: &str) -> String {
    message
        .split(" at line ")
        .next()
        .unwrap_or(message)
        .chars()
        .take(200)
        .collect()
}

/// Parses a gammity EPG JSON answer. Blocking; run it on the blocking pool.
///
/// # Errors
///
/// [`HookParseError`] when the answer is no gammity EPG JSON object, too large, or the parse
/// was cancelled.
pub fn parse(bytes: &[u8], opts: &HookParseOptions<'_>) -> Result<HookParsed, HookParseError> {
    let max = opts.limits.max_download_bytes;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max {
        return Err(HookParseError::TooLarge(max));
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(HookParsed::Unchanged);
    }
    let document: Document = serde_json::from_slice(bytes)
        .map_err(|e| HookParseError::Invalid(short(&e.to_string())))?;
    if document.unchanged {
        return Ok(HookParsed::Unchanged);
    }
    if opts.cancel.load(Ordering::Relaxed) {
        return Err(HookParseError::Cancelled);
    }
    let etag = match document.etag {
        Some(Value::String(s)) if !s.is_empty() => Some(s.chars().take(256).collect()),
        _ => None,
    };
    let mut st = Builder {
        opts,
        out: Parsed::default(),
        langs: HashMap::new(),
        declared: HashSet::new(),
        kept: 0,
        dropped_over_limit: 0,
        skipped: 0,
        first_skip: None,
        bad_channels: 0,
    };
    for entry in document.channels {
        match entry {
            Entry::Ok(c) => st.channel(c),
            Entry::Bad(_) => st.bad_channels += 1,
        }
    }
    for (i, entry) in document.programmes.into_iter().enumerate() {
        if i % 1024 == 1023 && opts.cancel.load(Ordering::Relaxed) {
            return Err(HookParseError::Cancelled);
        }
        match entry {
            Entry::Ok(p) => st.programme(p),
            Entry::Bad(why) => st.skip(format!("not a programme object ({why})")),
        }
    }
    Ok(HookParsed::Data {
        parsed: st.finish(),
        etag,
    })
}

/// Builds the [`Parsed`] of one answer.
struct Builder<'a, 'o> {
    opts: &'a HookParseOptions<'o>,
    out: Parsed,
    langs: HashMap<String, Arc<str>>,
    declared: HashSet<Arc<str>>,
    kept: usize,
    dropped_over_limit: u64,
    skipped: u64,
    first_skip: Option<String>,
    bad_channels: u64,
}

impl Builder<'_, '_> {
    fn warn(&mut self, message: String) {
        if self.out.warnings.len() < MAX_WARNINGS {
            self.out.warnings.push(message);
        }
    }

    fn skip(&mut self, why: String) {
        self.skipped += 1;
        if self.first_skip.is_none() {
            self.first_skip = Some(why);
        }
    }

    fn finish(mut self) -> Parsed {
        if self.bad_channels > 0 {
            let n = self.bad_channels;
            self.warn(format!("{n} channels without a usable id were skipped"));
        }
        if self.skipped > 0 {
            let (n, why) = (self.skipped, self.first_skip.take().unwrap_or_default());
            self.warn(format!("{n} programmes were skipped; the first: {why}"));
        }
        if self.dropped_over_limit > 0 {
            let (n, max) = (self.dropped_over_limit, self.opts.limits.max_programmes);
            self.warn(format!(
                "more than {max} programmes are wanted; {n} were dropped (use fewer channels or days)"
            ));
        }
        self.out
    }

    fn lang(&mut self, lang: Option<String>) -> Option<Arc<str>> {
        let lang = lang.filter(|l| !l.is_empty())?;
        if let Some(l) = self.langs.get(&lang) {
            return Some(Arc::clone(l));
        }
        let l: Arc<str> = Arc::from(lang.as_str());
        if self.langs.len() < 1024 {
            self.langs.insert(lang, Arc::clone(&l));
        }
        Some(l)
    }

    /// A text cut to the limit; `None` when it is empty.
    fn text(&self, text: &str) -> Option<Box<str>> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let max = self.opts.limits.max_text_bytes;
        let mut cut = text.len().min(max);
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        Some(Box::from(&text[..cut]))
    }

    fn texts(&mut self, texts: Option<Texts>) -> Vec<LangText> {
        let items = match texts {
            None => Vec::new(),
            Some(Texts::One(s)) => vec![TextItem::Plain(s)],
            Some(Texts::Many(list)) => list,
        };
        self.items(items)
    }

    fn items(&mut self, items: Vec<TextItem>) -> Vec<LangText> {
        let max = self.opts.limits.max_texts_per_programme;
        let mut out = Vec::new();
        for item in items {
            if out.len() >= max {
                break;
            }
            let (lang, text) = match item {
                TextItem::Plain(t) => (None, t),
                TextItem::Lang { lang, text } => (lang, text),
            };
            if let Some(text) = self.text(&text) {
                let lang = self.lang(lang);
                out.push(LangText { lang, text });
            }
        }
        out
    }

    fn system_value(&self, v: SysValue) -> Option<SystemValue> {
        Some(SystemValue {
            system: v
                .system
                .filter(|s| !s.is_empty())
                .and_then(|s| self.text(&s)),
            value: self.text(&v.value)?,
        })
    }

    fn channel(&mut self, c: JsonChannel) {
        if c.id.is_empty() {
            self.bad_channels += 1;
            return;
        }
        let id: Arc<str> = Arc::from(self.opts.id_map.map(&c.id).as_ref());
        if self.declared.contains(&id) {
            self.warn(format!(
                "channel {id:?} is declared more than once (after id_map); the first one is kept"
            ));
            return;
        }
        if self.out.channels.len() >= self.opts.limits.max_channels {
            return;
        }
        let names = self.texts(c.name);
        let icon = c
            .icon
            .filter(|i| i.starts_with("http://") || i.starts_with("https://"))
            .map(|i| {
                i.chars()
                    .take(MAX_ICON)
                    .collect::<String>()
                    .into_boxed_str()
            });
        self.declared.insert(Arc::clone(&id));
        self.out.channels.push(Channel {
            id,
            display_names: names.into_boxed_slice(),
            icon,
            service: None,
        });
    }

    fn programme(&mut self, p: JsonProgramme) {
        self.out.programmes_seen += 1;
        let Some(raw) = p.channel.filter(|c| !c.is_empty()) else {
            return self.skip("a programme without a channel".to_owned());
        };
        let Some(start) = p.start.as_ref().and_then(time) else {
            return self.skip(format!(
                "a programme of channel {raw:?} without a readable start"
            ));
        };
        let Some(stop) = p.stop.as_ref().and_then(time) else {
            return self.skip(format!(
                "a programme of channel {raw:?} without a readable stop"
            ));
        };
        if stop <= start {
            return self.skip(format!(
                "a programme of channel {raw:?} whose stop is not after its start"
            ));
        }
        let titles = self.texts(p.title);
        if titles.is_empty() {
            return self.skip(format!("a programme of channel {raw:?} without a title"));
        }
        let id = self.opts.id_map.map(&raw).into_owned();
        let Some(days) = self.opts.demand.days_for(&id) else {
            return;
        };
        let now = self.opts.now;
        let window_end = now.saturating_add(i64::from(days) * DAY_S);
        let past_s = i64::from(self.opts.demand.past_days_for(&id)) * DAY_S;
        if stop <= now - past_s || start >= window_end {
            return;
        }
        if self.kept >= self.opts.limits.max_programmes {
            self.dropped_over_limit += 1;
            return;
        }
        if self.out.programmes.len() >= self.opts.limits.max_channels
            && !self.out.programmes.contains_key(id.as_str())
        {
            return;
        }
        let sub_titles = self.texts(p.sub_title);
        let descs = self.texts(p.desc);
        let categories = self.items(p.categories.unwrap_or_default());
        let rating = p.rating.and_then(|r| self.system_value(r));
        let max = self.opts.limits.max_texts_per_programme;
        let episode_nums: Vec<SystemValue> = p
            .episode
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| self.system_value(e))
            .take(max)
            .collect();
        let channel: Arc<str> = match self.out.programmes.get_key_value(id.as_str()) {
            Some((k, _)) => Arc::clone(k),
            None => Arc::from(id.as_str()),
        };
        self.kept += 1;
        self.out
            .programmes
            .entry(Arc::clone(&channel))
            .or_default()
            .push(Programme {
                channel,
                start,
                stop,
                titles: titles.into_boxed_slice(),
                sub_titles: sub_titles.into_boxed_slice(),
                descs: descs.into_boxed_slice(),
                categories: categories.into_boxed_slice(),
                rating,
                episode_nums: episode_nums.into_boxed_slice(),
            });
    }
}

/// Unix seconds of a time: RFC 3339 with an offset, or a number of seconds.
fn time(t: &Time) -> Option<i64> {
    match t {
        Time::Seconds(s) => Some(*s),
        #[allow(
            clippy::cast_possible_truncation,
            reason = "seconds; fractions are dropped"
        )]
        Time::Float(f) if f.is_finite() && f.abs() < 1e15 => Some(f.trunc() as i64),
        Time::Float(_) => None,
        Time::Text(s) => s
            .trim()
            .parse::<jiff::Timestamp>()
            .ok()
            .map(jiff::Timestamp::as_second),
    }
}
