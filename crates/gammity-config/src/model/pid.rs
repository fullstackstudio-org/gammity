//! PID selectors: a number or a symbolic selector that is resolved against the PMT at runtime.
//!
//! # Grammar
//!
//! ```text
//! selectors:= selector ("|" selector)*  (alternatives: the first that matches is used)
//! selector := <pid> | "pmt" | "pcr" | "codec:" <codec> | <kind> (":" <part>)* ("#" <n>)?
//! kind     := video | audio | subtitle | teletext | data | scte35
//! part     := <codec> | <language>        (at most one of each, in any order)
//! n        := position among the streams that match the rest, counted from 0
//! ```
//!
//! A part is a codec when it names one (or an alias of one, see [`CODECS`]), otherwise a
//! language: an ISO 639-2 code (three letters) or an ISO 639-1 code (two letters, normalised to
//! the ISO 639-2/T code: `nl` becomes `nld`). Input is case-insensitive; the canonical form is
//! lowercase `kind:codec:lang#n`. The single-part forms of earlier versions (`audio:nld`,
//! `audio#1`, `subtitle:eng`, ...) parse to the same variants as before and are written back
//! unchanged.
//!
//! Alternatives (`audio:aac:nld | audio:nld | audio#0`) are fallbacks: resolved against a PMT,
//! the first alternative that matches at least one stream of the program is used and the rest
//! are ignored. The canonical form separates them with ` | `. A selector without `|` is a plain
//! selector, exactly as before.

use std::{borrow::Cow, fmt, str::FromStr};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Highest PID that can carry user data (8191 is the null packet PID).
pub const MAX_PID: u16 = 8190;

/// Selects one or more PIDs of a program, by number or by role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidSelector {
    /// A literal PID (0..=8190).
    Pid(u16),
    /// The PMT PID of the selected program (`"pmt"`).
    Pmt,
    /// The PCR PID (`"pcr"`).
    Pcr,
    /// All video streams (`"video"`).
    Video,
    /// All audio streams (`"audio"`).
    Audio,
    /// Audio streams with a language, ISO 639-2 (`"audio:nld"`).
    AudioLang(String),
    /// The n-th audio stream, counted from 0 (`"audio#1"`).
    AudioIndex(u32),
    /// Subtitle streams with a language (`"subtitle:eng"`).
    SubtitleLang(String),
    /// All DVB subtitle streams (`"subtitle"`).
    Subtitle,
    /// Teletext streams (`"teletext"`).
    Teletext,
    /// Streams of one codec (`"codec:h264"`, see [`CODEC_NAMES`]).
    Codec(String),
    /// SCTE-35 cue streams (`"scte35"`: stream type `0x86` or a `CUEI` registration).
    Scte35,
    /// Other private data streams (`"data"`): every stream that is not video, audio, a DVB
    /// subtitle, teletext or SCTE-35.
    Data,
    /// A combination of kind, codec, language and position that no single-part form above
    /// expresses (`"audio:aac:nld"`, `"video#0"`, `"audio:mp2#1"`).
    Select(StreamSelect),
    /// Two or more alternatives (`"audio:aac:nld | audio:nld | audio#0"`): the first one that
    /// matches a stream of the current PMT is used, the others are fallbacks. Never nested and
    /// never a single alternative (that parses to the plain selector).
    Fallback(Vec<PidSelector>),
}

/// The kind of elementary stream a compound selector starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelectKind {
    /// Video streams.
    Video,
    /// Audio streams.
    Audio,
    /// DVB subtitle streams.
    Subtitle,
    /// Teletext streams.
    Teletext,
    /// Private data streams other than SCTE-35.
    Data,
    /// SCTE-35 cue streams.
    Scte35,
}

impl SelectKind {
    /// Every kind, in the order the documentation lists them.
    pub const ALL: [Self; 6] = [
        Self::Video,
        Self::Audio,
        Self::Subtitle,
        Self::Teletext,
        Self::Data,
        Self::Scte35,
    ];

    /// The keyword of the kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Subtitle => "subtitle",
            Self::Teletext => "teletext",
            Self::Data => "data",
            Self::Scte35 => "scte35",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

impl fmt::Display for SelectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A compound selector: a kind plus an optional codec, language and position.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StreamSelect {
    /// The kind of stream.
    pub kind: SelectKind,
    /// A canonical codec name from [`CODEC_NAMES`].
    pub codec: Option<String>,
    /// An ISO 639-2 language code, three lowercase letters.
    pub lang: Option<String>,
    /// The position among the streams that match kind, codec and language, counted from 0.
    pub index: Option<u32>,
}

impl StreamSelect {
    /// A selector of every stream of `kind`.
    #[must_use]
    pub const fn kind(kind: SelectKind) -> Self {
        Self {
            kind,
            codec: None,
            lang: None,
            index: None,
        }
    }
}

impl fmt::Display for StreamSelect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind.as_str())?;
        if let Some(codec) = &self.codec {
            write!(f, ":{codec}")?;
        }
        if let Some(lang) = &self.lang {
            write!(f, ":{lang}")?;
        }
        if let Some(n) = self.index {
            write!(f, "#{n}")?;
        }
        Ok(())
    }
}

/// Codec names accepted by the `codec:<name>` selector.
pub const CODEC_NAMES: &[&str] = &[
    "mpeg1video",
    "mpeg2video",
    "mpeg4video",
    "h264",
    "hevc",
    "mp1",
    "mp2",
    "aac",
    "aac_latm",
    "ac3",
    "eac3",
    "dts",
    "dvb_subtitle",
    "teletext",
];

/// Every codec a selector names: canonical name, the aliases accepted for it and the kind of
/// stream it belongs to. Aliases are normalised to the canonical name.
pub const CODECS: &[(&str, &[&str], SelectKind)] = &[
    ("mpeg1video", &["mpeg1", "m1v", "mp1v"], SelectKind::Video),
    (
        "mpeg2video",
        &["mpeg2", "m2v", "mp2v", "h262"],
        SelectKind::Video,
    ),
    ("mpeg4video", &["mp4v", "mpeg4part2"], SelectKind::Video),
    ("h264", &["avc", "mp4", "x264", "h.264"], SelectKind::Video),
    ("hevc", &["h265", "x265", "h.265"], SelectKind::Video),
    ("mp1", &["mp1a", "mpeg1audio"], SelectKind::Audio),
    ("mp2", &["mp2a", "mpeg2audio", "mpga"], SelectKind::Audio),
    ("aac", &["mp4a", "adts", "aac_adts"], SelectKind::Audio),
    ("aac_latm", &["latm"], SelectKind::Audio),
    ("ac3", &["ac-3", "a52"], SelectKind::Audio),
    ("eac3", &["ec3", "e-ac-3", "ec-3"], SelectKind::Audio),
    ("dts", &[], SelectKind::Audio),
    ("dvb_subtitle", &["dvbsub", "dvb_sub"], SelectKind::Subtitle),
    ("teletext", &["ttx"], SelectKind::Teletext),
];

/// The canonical codec name and kind for a codec name or alias (lowercase).
#[must_use]
pub fn codec_canonical(name: &str) -> Option<(&'static str, SelectKind)> {
    CODECS
        .iter()
        .find(|(n, aliases, _)| *n == name || aliases.contains(&name))
        .map(|(n, _, k)| (*n, *k))
}

/// ISO 639-1 codes with their ISO 639-2/T code.
pub const ISO_639_1: &[(&str, &str)] = &[
    ("af", "afr"),
    ("am", "amh"),
    ("ar", "ara"),
    ("az", "aze"),
    ("be", "bel"),
    ("bg", "bul"),
    ("bn", "ben"),
    ("bo", "bod"),
    ("br", "bre"),
    ("bs", "bos"),
    ("ca", "cat"),
    ("cs", "ces"),
    ("cy", "cym"),
    ("da", "dan"),
    ("de", "deu"),
    ("el", "ell"),
    ("en", "eng"),
    ("eo", "epo"),
    ("es", "spa"),
    ("et", "est"),
    ("eu", "eus"),
    ("fa", "fas"),
    ("fi", "fin"),
    ("fo", "fao"),
    ("fr", "fra"),
    ("fy", "fry"),
    ("ga", "gle"),
    ("gd", "gla"),
    ("gl", "glg"),
    ("gu", "guj"),
    ("he", "heb"),
    ("hi", "hin"),
    ("hr", "hrv"),
    ("hu", "hun"),
    ("hy", "hye"),
    ("id", "ind"),
    ("is", "isl"),
    ("it", "ita"),
    ("ja", "jpn"),
    ("ka", "kat"),
    ("kk", "kaz"),
    ("km", "khm"),
    ("kn", "kan"),
    ("ko", "kor"),
    ("ku", "kur"),
    ("ky", "kir"),
    ("la", "lat"),
    ("lb", "ltz"),
    ("lo", "lao"),
    ("lt", "lit"),
    ("lv", "lav"),
    ("mk", "mkd"),
    ("ml", "mal"),
    ("mn", "mon"),
    ("mr", "mar"),
    ("ms", "msa"),
    ("mt", "mlt"),
    ("my", "mya"),
    ("nb", "nob"),
    ("ne", "nep"),
    ("nl", "nld"),
    ("nn", "nno"),
    ("no", "nor"),
    ("pa", "pan"),
    ("pl", "pol"),
    ("ps", "pus"),
    ("pt", "por"),
    ("rm", "roh"),
    ("ro", "ron"),
    ("ru", "rus"),
    ("se", "sme"),
    ("si", "sin"),
    ("sk", "slk"),
    ("sl", "slv"),
    ("so", "som"),
    ("sq", "sqi"),
    ("sr", "srp"),
    ("sv", "swe"),
    ("sw", "swa"),
    ("ta", "tam"),
    ("te", "tel"),
    ("tg", "tgk"),
    ("th", "tha"),
    ("tk", "tuk"),
    ("tl", "tgl"),
    ("tr", "tur"),
    ("tt", "tat"),
    ("ug", "uig"),
    ("uk", "ukr"),
    ("ur", "urd"),
    ("uz", "uzb"),
    ("vi", "vie"),
    ("yi", "yid"),
    ("zh", "zho"),
    ("zu", "zul"),
];

/// Normalises a language code to three lowercase letters: an ISO 639-2 code as it is, an
/// ISO 639-1 code to its ISO 639-2/T code. `None` for anything else.
#[must_use]
pub fn normalize_lang(code: &str) -> Option<String> {
    let lower = code.to_ascii_lowercase();
    if !lower.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    match lower.len() {
        3 => Some(lower),
        2 => ISO_639_1
            .iter()
            .find(|(two, _)| *two == lower)
            .map(|(_, three)| (*three).to_owned()),
        _ => None,
    }
}

const HELP: &str = "use a PID number, pmt, pcr, codec:<codec>, or a kind (video, audio, subtitle, teletext, data, scte35) optionally followed by :<codec>, :<language> and #<position>, for example audio:aac:nld or video#0";

fn parse_selector(s: &str) -> Result<PidSelector, String> {
    if !s.contains('|') {
        return parse_one(s).map_err(|why| format!("invalid PID selector {s:?}: {why}"));
    }
    let mut alternatives = Vec::new();
    for (i, part) in s.split('|').enumerate() {
        let n = i + 1;
        if part.trim().is_empty() {
            return Err(format!(
                "invalid PID selector {s:?}: alternative {n} is empty; separate alternatives with |, for example audio:aac:nld | audio#0"
            ));
        }
        let sel = parse_one(part).map_err(|why| {
            format!(
                "invalid PID selector {s:?}: alternative {n} ({:?}): {why}",
                part.trim()
            )
        })?;
        alternatives.push(sel);
    }
    Ok(PidSelector::Fallback(alternatives))
}

/// One alternative; the error is the reason only.
fn parse_one(s: &str) -> Result<PidSelector, String> {
    let lower = s.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Err(format!("it is empty; {HELP}"));
    }
    if lower.bytes().all(|b| b.is_ascii_digit()) {
        return match lower.parse::<u16>() {
            Ok(pid) if pid <= MAX_PID => Ok(PidSelector::Pid(pid)),
            _ => Err(format!("the PID is outside 0..={MAX_PID}")),
        };
    }
    match lower.as_str() {
        "pmt" => return Ok(PidSelector::Pmt),
        "pcr" => return Ok(PidSelector::Pcr),
        _ => {}
    }
    if let Some(name) = lower.strip_prefix("codec:") {
        return match codec_canonical(name) {
            Some((canonical, _)) => Ok(PidSelector::Codec(canonical.to_owned())),
            None => Err(format!(
                "unknown codec {name:?} (known: {})",
                CODEC_NAMES.join(", ")
            )),
        };
    }
    let (rest, index) = match lower.split_once('#') {
        Some((rest, n)) => match n.parse::<u32>() {
            Ok(n) => (rest, Some(n)),
            Err(_) => {
                return Err(format!(
                    "the position after # must be a number counted from 0, not {n:?}"
                ));
            }
        },
        None => (lower.as_str(), None),
    };
    let mut parts = rest.split(':');
    let kind_name = parts.next().unwrap_or_default();
    let Some(kind) = SelectKind::parse(kind_name) else {
        return Err(format!("unknown kind {kind_name:?}; {HELP}"));
    };
    let mut sel = StreamSelect {
        index,
        ..StreamSelect::kind(kind)
    };
    for part in parts {
        if part.is_empty() {
            return Err("an empty part between two colons".to_owned());
        }
        if let Some((codec, codec_kind)) = codec_canonical(part) {
            if let Some(first) = &sel.codec {
                return Err(format!("two codecs ({first} and {codec})"));
            }
            if codec_kind != kind {
                return Err(format!("codec {codec} belongs to {codec_kind}, not {kind}"));
            }
            sel.codec = Some(codec.to_owned());
        } else if let Some(lang) = normalize_lang(part) {
            if let Some(first) = &sel.lang {
                return Err(format!("two languages ({first} and {lang})"));
            }
            sel.lang = Some(lang);
        } else if part.len() == 2 && part.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(format!(
                "unknown two-letter language {part:?}: use the three-letter ISO 639-2 code"
            ));
        } else {
            return Err(format!(
                "{part:?} is neither a codec ({}) nor a language code (ISO 639-2 like nld, or ISO 639-1 like nl)",
                CODEC_NAMES.join(", ")
            ));
        }
    }
    match kind {
        SelectKind::Scte35 if sel.codec.is_some() || sel.lang.is_some() => {
            return Err("scte35 takes no codec or language, only a position".to_owned());
        }
        SelectKind::Data if sel.codec.is_some() => {
            return Err("data takes no codec".to_owned());
        }
        _ => {}
    }
    Ok(PidSelector::from_select(sel))
}

impl PidSelector {
    /// The selector for `sel`, in the single-part form of earlier versions when one exists
    /// (so a config keeps its spelling), else [`PidSelector::Select`].
    #[must_use]
    pub fn from_select(sel: StreamSelect) -> Self {
        match (&sel.codec, &sel.lang, sel.index) {
            (None, None, None) => match sel.kind {
                SelectKind::Video => Self::Video,
                SelectKind::Audio => Self::Audio,
                SelectKind::Subtitle => Self::Subtitle,
                SelectKind::Teletext => Self::Teletext,
                SelectKind::Data => Self::Data,
                SelectKind::Scte35 => Self::Scte35,
            },
            (None, Some(lang), None) if sel.kind == SelectKind::Audio => {
                Self::AudioLang(lang.clone())
            }
            (None, Some(lang), None) if sel.kind == SelectKind::Subtitle => {
                Self::SubtitleLang(lang.clone())
            }
            (None, None, Some(n)) if sel.kind == SelectKind::Audio => Self::AudioIndex(n),
            _ => Self::Select(sel),
        }
    }

    /// The alternatives in order of preference: the fallbacks of [`PidSelector::Fallback`],
    /// else the selector itself.
    #[must_use]
    pub fn alternatives(&self) -> &[PidSelector] {
        match self {
            Self::Fallback(alts) => alts,
            other => std::slice::from_ref(other),
        }
    }

    /// The first alternative that is listed twice (a pointless fallback), if any.
    #[must_use]
    pub fn duplicate_alternative(&self) -> Option<&PidSelector> {
        let alts = self.alternatives();
        alts.iter()
            .enumerate()
            .find(|(i, a)| alts.get(..*i).is_some_and(|before| before.contains(a)))
            .map(|(_, a)| a)
    }

    /// The selector as a compound selector: `None` for a PID number, `pmt`, `pcr`,
    /// `codec:<name>` (which names no kind) and alternatives.
    #[must_use]
    pub fn as_select(&self) -> Option<StreamSelect> {
        let kind = |k| Some(StreamSelect::kind(k));
        match self {
            Self::Pid(_) | Self::Pmt | Self::Pcr | Self::Codec(_) | Self::Fallback(_) => None,
            Self::Video => kind(SelectKind::Video),
            Self::Audio => kind(SelectKind::Audio),
            Self::Subtitle => kind(SelectKind::Subtitle),
            Self::Teletext => kind(SelectKind::Teletext),
            Self::Data => kind(SelectKind::Data),
            Self::Scte35 => kind(SelectKind::Scte35),
            Self::AudioLang(l) => Some(StreamSelect {
                lang: Some(l.clone()),
                ..StreamSelect::kind(SelectKind::Audio)
            }),
            Self::SubtitleLang(l) => Some(StreamSelect {
                lang: Some(l.clone()),
                ..StreamSelect::kind(SelectKind::Subtitle)
            }),
            Self::AudioIndex(n) => Some(StreamSelect {
                index: Some(*n),
                ..StreamSelect::kind(SelectKind::Audio)
            }),
            Self::Select(s) => Some(s.clone()),
        }
    }
}

impl FromStr for PidSelector {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_selector(s)
    }
}

impl fmt::Display for PidSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pid(pid) => write!(f, "{pid}"),
            Self::Pmt => f.write_str("pmt"),
            Self::Pcr => f.write_str("pcr"),
            Self::Video => f.write_str("video"),
            Self::Audio => f.write_str("audio"),
            Self::AudioLang(lang) => write!(f, "audio:{lang}"),
            Self::AudioIndex(n) => write!(f, "audio#{n}"),
            Self::SubtitleLang(lang) => write!(f, "subtitle:{lang}"),
            Self::Subtitle => f.write_str("subtitle"),
            Self::Teletext => f.write_str("teletext"),
            Self::Codec(name) => write!(f, "codec:{name}"),
            Self::Scte35 => f.write_str("scte35"),
            Self::Data => f.write_str("data"),
            Self::Select(sel) => sel.fmt(f),
            Self::Fallback(alts) => {
                for (i, a) in alts.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    a.fmt(f)?;
                }
                Ok(())
            }
        }
    }
}

impl Serialize for PidSelector {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Pid(pid) => serializer.serialize_u16(*pid),
            other => serializer.collect_str(other),
        }
    }
}

impl<'de> Deserialize<'de> for PidSelector {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = PidSelector;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a PID number or a selector string")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<PidSelector, E> {
                match u16::try_from(v) {
                    Ok(pid) if pid <= MAX_PID => Ok(PidSelector::Pid(pid)),
                    _ => Err(E::custom(format!("PID {v} is outside 0..={MAX_PID}"))),
                }
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<PidSelector, E> {
                u64::try_from(v)
                    .map_err(|_| E::custom(format!("PID {v} is outside 0..={MAX_PID}")))
                    .and_then(|v| self.visit_u64(v))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<PidSelector, E> {
                v.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// The JSON Schema pattern of a selector string (the parser checks codecs and languages).
/// Alternatives are separated by `|` with optional spaces around it.
pub const SELECTOR_PATTERN: &str = "^([Pp][Mm][Tt]|[Pp][Cc][Rr]|[0-9]+|[Cc][Oo][Dd][Ee][Cc]:[A-Za-z0-9_.-]+|([Vv]ideo|[Aa]udio|[Ss]ubtitle|[Tt]eletext|[Dd]ata|[Ss][Cc][Tt][Ee]35)(:[A-Za-z0-9_.-]+){0,2}(#[0-9]+)?)( *\\| *([Pp][Mm][Tt]|[Pp][Cc][Rr]|[0-9]+|[Cc][Oo][Dd][Ee][Cc]:[A-Za-z0-9_.-]+|([Vv]ideo|[Aa]udio|[Ss]ubtitle|[Tt]eletext|[Dd]ata|[Ss][Cc][Tt][Ee]35)(:[A-Za-z0-9_.-]+){0,2}(#[0-9]+)?))*$";

impl JsonSchema for PidSelector {
    fn schema_name() -> Cow<'static, str> {
        "PidSelector".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A PID number (0..=8190) or a selector: `pmt`, `pcr`, `codec:<codec>`, or a kind (`video`, `audio`, `subtitle`, `teletext`, `data`, `scte35`) optionally followed by `:<codec>`, `:<language>` and `#<position>`, for example `audio:aac:nld`, `audio:mp2`, `video#0` or `audio:nld#1`. Codecs: mpeg1video, mpeg2video, mpeg4video, h264 (alias avc, mp4), hevc (alias h265), mp1, mp2 (alias mp2a), aac (alias mp4a), aac_latm, ac3, eac3, dts, dvb_subtitle, teletext. Languages are ISO 639-2 codes (nld, eng, deu); ISO 639-1 codes (nl, en, de) are normalised to them. The position counts the streams that match the rest, from 0. In drop_pids and keep_pids a selector matches every stream that satisfies all its parts; in pid_map the first one (PMT order) is mapped. Fallbacks: alternatives separated by `|` (`audio:aac:nld | audio:nld | audio#0`) are tried in order against every PMT and the first that matches a stream of the program is used.",
            "anyOf": [
                { "type": "integer", "minimum": 0, "maximum": MAX_PID },
                { "type": "string", "pattern": SELECTOR_PATTERN }
            ]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> PidSelector {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn selector_roundtrip() {
        for text in [
            "\"pmt\"",
            "\"pcr\"",
            "\"video\"",
            "\"audio\"",
            "\"teletext\"",
            "\"scte35\"",
            "\"data\"",
            "\"audio:nld\"",
            "\"audio:dut\"",
            "\"audio#2\"",
            "\"subtitle:eng\"",
            "\"subtitle\"",
            "\"codec:h264\"",
            "256",
            // Compound forms in their canonical spelling.
            "\"audio:aac:nld\"",
            "\"audio:mp2:deu#1\"",
            "\"video:h264:eng\"",
            "\"video#0\"",
            "\"audio:aac\"",
            "\"teletext:nld\"",
            "\"subtitle#1\"",
            "\"scte35#0\"",
            "\"data:eng\"",
        ] {
            let selector: PidSelector = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&selector).unwrap(), text);
        }
    }

    #[test]
    fn legacy_forms_keep_their_variants() {
        assert_eq!(parse("audio:nld"), PidSelector::AudioLang("nld".into()));
        assert_eq!(parse("audio#1"), PidSelector::AudioIndex(1));
        assert_eq!(
            parse("subtitle:eng"),
            PidSelector::SubtitleLang("eng".into())
        );
        assert_eq!(parse("codec:hevc"), PidSelector::Codec("hevc".into()));
        assert_eq!(parse("video"), PidSelector::Video);
    }

    #[test]
    fn compound_parts_are_normalised() {
        let sel = |kind, codec: Option<&str>, lang: Option<&str>, index| {
            PidSelector::Select(StreamSelect {
                kind,
                codec: codec.map(str::to_owned),
                lang: lang.map(str::to_owned),
                index,
            })
        };
        for (text, want) in [
            (
                "audio:aac:nl",
                sel(SelectKind::Audio, Some("aac"), Some("nld"), None),
            ),
            (
                "audio:mp2a:deu",
                sel(SelectKind::Audio, Some("mp2"), Some("deu"), None),
            ),
            (
                "video:mp4:en",
                sel(SelectKind::Video, Some("h264"), Some("eng"), None),
            ),
            // Parts in either order, case-insensitive.
            (
                "Audio:NLD:AAC",
                sel(SelectKind::Audio, Some("aac"), Some("nld"), None),
            ),
            ("video#0", sel(SelectKind::Video, None, None, Some(0))),
            (
                "video:h265",
                sel(SelectKind::Video, Some("hevc"), None, None),
            ),
            (
                "audio:ec3#2",
                sel(SelectKind::Audio, Some("eac3"), None, Some(2)),
            ),
        ] {
            assert_eq!(parse(text), want, "{text}");
        }
        // A form that has a single-part variant collapses to it.
        assert_eq!(parse("audio:nl"), PidSelector::AudioLang("nld".into()));
        assert_eq!(
            parse("subtitle:en"),
            PidSelector::SubtitleLang("eng".into())
        );
        assert_eq!(parse("codec:avc"), PidSelector::Codec("h264".into()));
        assert_eq!(parse("codec:MP2A"), PidSelector::Codec("mp2".into()));
        assert_eq!(parse("AUDIO"), PidSelector::Audio);
        assert_eq!(parse("audio:aac:nl").to_string(), "audio:aac:nld");
    }

    #[test]
    fn as_select_matches_from_select() {
        for text in [
            "video",
            "audio",
            "audio:nld",
            "audio#3",
            "subtitle:eng",
            "audio:aac:nld#1",
            "scte35",
            "data",
            "teletext",
        ] {
            let s = parse(text);
            assert_eq!(
                PidSelector::from_select(s.as_select().unwrap()),
                s,
                "{text}"
            );
        }
        assert!(parse("pmt").as_select().is_none());
        assert!(parse("codec:aac").as_select().is_none());
    }

    #[test]
    fn selector_rejects_garbage() {
        for text in [
            "\"subtitles\"",
            "8191",
            "-1",
            "\"audio#x\"",
            "\"codec:vp9\"",
            "1.5",
            "\"\"",
            "\"audio:xx\"",
            "\"audio::nld\"",
            "\"audio:aac:mp2\"",
            "\"audio:nld:eng\"",
            "\"video:aac\"",
            "\"audio:h264\"",
            "\"scte35:eng\"",
            "\"data:aac\"",
            "\"audio:vp9x\"",
            "\"9000\"",
        ] {
            assert!(serde_json::from_str::<PidSelector>(text).is_err(), "{text}");
        }
    }

    #[test]
    fn errors_explain_the_problem() {
        let err = |s: &str| s.parse::<PidSelector>().unwrap_err();
        assert!(err("video:aac").contains("aac belongs to audio, not video"));
        assert!(err("audio:nld:eng").contains("two languages"));
        assert!(err("audio:aac:mp2").contains("two codecs"));
        assert!(err("audio#first").contains("counted from 0"));
        assert!(err("audio:xx").contains("three-letter"));
        assert!(err("radio").contains("unknown kind"));
    }

    #[test]
    fn fallbacks_parse_into_alternatives_and_round_trip() {
        let sel = parse("audio:aac:nld | audio:nld | audio#0");
        assert_eq!(
            sel,
            PidSelector::Fallback(vec![
                parse("audio:aac:nld"),
                PidSelector::AudioLang("nld".into()),
                PidSelector::AudioIndex(0),
            ])
        );
        assert_eq!(sel.alternatives().len(), 3);
        assert!(sel.as_select().is_none());
        for text in [
            "\"audio:aac:nld | audio:nld | audio#0\"",
            "\"256 | video#0\"",
            "\"codec:eac3 | codec:ac3\"",
            "\"pmt | pcr\"",
        ] {
            let selector: PidSelector = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&selector).unwrap(), text);
        }
        // A single alternative is the plain selector, exactly as before.
        assert_eq!(parse("audio:nld"), PidSelector::AudioLang("nld".into()));
        assert_eq!(parse("audio:nld").alternatives(), &[parse("audio:nld")]);
    }

    #[test]
    fn fallbacks_are_canonicalised() {
        // Free whitespace around |, case-insensitive, aliases and ISO 639-1 codes normalised.
        for (text, canonical) in [
            ("audio:aac:nld|audio#0", "audio:aac:nld | audio#0"),
            (
                "  Audio:NL:MP4A  |   AUDIO:EN  ",
                "audio:aac:nld | audio:eng",
            ),
            ("VIDEO#0|0256", "video#0 | 256"),
            ("codec:AVC | codec:h265", "codec:h264 | codec:hevc"),
        ] {
            assert_eq!(parse(text).to_string(), canonical, "{text}");
            assert_eq!(parse(canonical), parse(text), "{text}");
        }
    }

    #[test]
    fn invalid_fallbacks_are_refused_with_the_alternative() {
        let err = |s: &str| s.parse::<PidSelector>().unwrap_err();
        assert!(err("audio:nld |").contains("alternative 2 is empty"));
        assert!(err("| audio:nld").contains("alternative 1 is empty"));
        assert!(err("audio:nld || audio#0").contains("alternative 2 is empty"));
        assert!(err("|").contains("is empty"));
        let e = err("audio:nld | video:aac");
        assert!(e.contains("alternative 2 (\"video:aac\")"), "{e}");
        assert!(e.contains("aac belongs to audio, not video"), "{e}");
        assert!(err("audio | 9000").contains("outside 0..=8190"));
        for text in ["\"audio |\"", "\"audio | radio\""] {
            assert!(serde_json::from_str::<PidSelector>(text).is_err(), "{text}");
        }
    }

    #[test]
    fn duplicate_alternatives_are_found() {
        assert_eq!(
            parse("audio:nld | audio#0 | audio:nl").duplicate_alternative(),
            Some(&PidSelector::AudioLang("nld".into()))
        );
        assert_eq!(parse("audio:nld | audio#0").duplicate_alternative(), None);
        assert_eq!(parse("audio:nld").duplicate_alternative(), None);
    }

    #[test]
    fn every_codec_name_has_a_kind() {
        assert_eq!(CODECS.len(), CODEC_NAMES.len());
        for name in CODEC_NAMES {
            assert_eq!(codec_canonical(name).map(|(n, _)| n), Some(*name));
        }
        // No alias shadows another codec or reads as a language.
        for (i, (_, aliases, _)) in CODECS.iter().enumerate() {
            for a in *aliases {
                assert!(
                    CODECS[..i]
                        .iter()
                        .all(|(n, al, _)| n != a && !al.contains(a)),
                    "{a}"
                );
            }
        }
    }
}
