//! PID selectors: a number or a symbolic selector that is resolved against the PMT at runtime.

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

fn is_lang(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|b| b.is_ascii_lowercase())
}

impl FromStr for PidSelector {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || {
            format!(
                "invalid PID selector {s:?} (use a number or pmt, pcr, video, audio, audio:<lang>, audio#<n>, subtitle, subtitle:<lang>, teletext, scte35, data, codec:<name>)"
            )
        };
        match s {
            "pmt" => return Ok(Self::Pmt),
            "pcr" => return Ok(Self::Pcr),
            "video" => return Ok(Self::Video),
            "audio" => return Ok(Self::Audio),
            "subtitle" => return Ok(Self::Subtitle),
            "teletext" => return Ok(Self::Teletext),
            "scte35" => return Ok(Self::Scte35),
            "data" => return Ok(Self::Data),
            _ => {}
        }
        if let Some(lang) = s.strip_prefix("audio:") {
            return if is_lang(lang) {
                Ok(Self::AudioLang(lang.to_owned()))
            } else {
                Err(bad())
            };
        }
        if let Some(lang) = s.strip_prefix("subtitle:") {
            return if is_lang(lang) {
                Ok(Self::SubtitleLang(lang.to_owned()))
            } else {
                Err(bad())
            };
        }
        if let Some(name) = s.strip_prefix("codec:") {
            return if CODEC_NAMES.contains(&name) {
                Ok(Self::Codec(name.to_owned()))
            } else {
                Err(bad())
            };
        }
        if let Some(index) = s.strip_prefix("audio#") {
            return index.parse().map(Self::AudioIndex).map_err(|_| bad());
        }
        Err(bad())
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
                    _ => Err(E::custom(format!("PID {v} valt buiten 0..={MAX_PID}"))),
                }
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<PidSelector, E> {
                u64::try_from(v)
                    .map_err(|_| E::custom(format!("PID {v} valt buiten 0..={MAX_PID}")))
                    .and_then(|v| self.visit_u64(v))
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<PidSelector, E> {
                v.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl JsonSchema for PidSelector {
    fn schema_name() -> Cow<'static, str> {
        "PidSelector".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A PID number (0..=8190) or a selector: `pmt`, `pcr`, `video`, `audio`, `audio:<lang>`, `audio#<n>` (counted from 0), `subtitle`, `subtitle:<lang>`, `teletext`, `scte35`, `data` (other private streams), `codec:<name>` (mpeg1video, mpeg2video, mpeg4video, h264, hevc, mp1, mp2, aac, aac_latm, ac3, eac3, dts, dvb_subtitle, teletext). Languages are ISO 639-2 codes in lowercase.",
            "anyOf": [
                { "type": "integer", "minimum": 0, "maximum": MAX_PID },
                { "type": "string", "pattern": "^(pmt|pcr|video|audio|subtitle|teletext|scte35|data|audio:[a-z]{3}|subtitle:[a-z]{3}|audio#[0-9]+|codec:(mpeg1video|mpeg2video|mpeg4video|h264|hevc|mp1|mp2|aac|aac_latm|ac3|eac3|dts|dvb_subtitle|teletext))$" }
            ]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            "\"audio#2\"",
            "\"subtitle:eng\"",
            "\"subtitle\"",
            "\"codec:h264\"",
            "256",
        ] {
            let selector: PidSelector = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&selector).unwrap(), text);
        }
    }

    #[test]
    fn selector_rejects_garbage() {
        for text in [
            "\"audio:nl\"",
            "\"subtitles\"",
            "8191",
            "-1",
            "\"audio#x\"",
            "\"codec:vp9\"",
            "1.5",
        ] {
            assert!(serde_json::from_str::<PidSelector>(text).is_err(), "{text}");
        }
    }
}
