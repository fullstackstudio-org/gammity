//! Per-request track selection (task 16.10): the `tracks` and `alang` query parameters of a play
//! request, turned into a [`ComponentFilter`] for the reader of that request.
//!
//! # Syntax
//!
//! - `tracks=a2v1`: a list of selectors, each a letter and a number counted from 1 in the order
//!   of the programme's PMT (the Flussonic convention): `v1` the first video stream, `a2` the
//!   second audio stream, `t1` the first text stream (DVB subtitles and teletext). Selectors may
//!   be separated by `,`, `-` or `_`. Only what is named is delivered: `tracks=a2` is the second
//!   audio stream alone.
//! - `alang=nld,eng`: audio streams by language (ISO 639-2, three letters), added to what
//!   `tracks` names. `alang` alone leaves the other streams as they are only through `tracks`:
//!   `alang=nld` is the Dutch audio and nothing else, `tracks=v1&alang=nld` the first video
//!   stream and the Dutch audio.
//!
//! A request without either parameter is not filtered. Malformed values are an error (the
//! router answers `400`), never silently ignored: a player that asks for one audio stream must
//! not get all of them.
//!
//! # What is delivered
//!
//! The filter is the core's component filter ([`gammity_core::ComponentFilter`]): only the
//! selected elementary streams pass, the PAT and the PMT are rewritten to list them (a PCR that
//! sits on a removed stream keeps flowing as adaptation-only packets), every other table and
//! every CA stream is removed, and the continuity counters of the passing streams are the
//! input's, so they stay continuous. Nothing but the selected PIDs is ever copied.
//!
//! For a request that is one HTTP-TS connection the filter reads the stream continuously
//! (`ClientRequest::filter`). For HLS the same filter is applied to every segment of the
//! request ([`filter_segment`]): each TS segment starts with the PAT and PMT, so a fresh filter
//! state per segment sees the programme before the first media packet.

use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use gammity_core::stream::stages::layout::PidRef;
use gammity_core::{ComponentFilter, FilterRule, FilterState, TsChunk};
use gammity_ts::packet::TS_PACKET_SIZE;

/// Most selectors accepted in one request.
pub const MAX_SELECTORS: usize = 16;
/// Largest index accepted (`a999`).
const MAX_INDEX: u32 = 999;
/// Longest `tracks` or `alang` value looked at.
const MAX_VALUE: usize = 128;

/// What kind of stream a selector names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Video,
    Audio,
    Text,
}

/// A malformed `tracks` or `alang` parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackError {
    /// The value is too long or has a character that is not part of the syntax.
    Syntax(&'static str),
    /// More than [`MAX_SELECTORS`] selectors.
    TooMany,
}

impl fmt::Display for TrackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(what) => write!(f, "invalid track selection: {what}"),
            Self::TooMany => write!(
                f,
                "invalid track selection: more than {MAX_SELECTORS} selectors"
            ),
        }
    }
}

impl std::error::Error for TrackError {}

/// The tracks a request asks for, parsed. Build it with [`parse_query`] or [`parse`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackSelection {
    /// `(kind, index counted from 0)`, in the order of the request, without duplicates.
    items: Vec<(Kind, u32)>,
    /// Audio languages, lower case, without duplicates.
    langs: Vec<[u8; 3]>,
}

impl TrackSelection {
    /// True when nothing is selected (no filtering).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.langs.is_empty()
    }

    /// The canonical text of the selection (`a2v1`, `a2v1&alang=nld`), for logs and tests.
    #[must_use]
    pub fn canonical(&self) -> String {
        let mut out = String::new();
        for (kind, n) in &self.items {
            out.push(match kind {
                Kind::Video => 'v',
                Kind::Audio => 'a',
                Kind::Text => 't',
            });
            out.push_str(&(n + 1).to_string());
        }
        if !self.langs.is_empty() {
            if !out.is_empty() {
                out.push('&');
            }
            out.push_str("alang=");
            let langs: Vec<String> = self
                .langs
                .iter()
                .map(|l| String::from_utf8_lossy(l).into_owned())
                .collect();
            out.push_str(&langs.join(","));
        }
        out
    }

    /// The component filter that delivers exactly the selected streams; `None` for an empty
    /// selection.
    #[must_use]
    pub fn filter(&self) -> Option<Arc<ComponentFilter>> {
        if self.is_empty() {
            return None;
        }
        let mut refs: Vec<PidRef> = self
            .items
            .iter()
            .map(|(kind, n)| match kind {
                Kind::Video => PidRef::VideoIndex(*n),
                Kind::Audio => PidRef::AudioIndex(*n),
                Kind::Text => PidRef::TextIndex(*n),
            })
            .collect();
        refs.extend(self.langs.iter().map(|l| PidRef::AudioLang(*l)));
        let mut hasher = DefaultHasher::new();
        self.canonical().hash(&mut hasher);
        Some(Arc::new(ComponentFilter::new(
            vec![FilterRule {
                keep: true,
                streams: refs,
                tables: Vec::new(),
            }],
            hasher.finish(),
        )))
    }
}

/// Parses the `tracks` and `alang` values of a request (either may be absent or empty).
///
/// # Errors
///
/// A value with a character outside the syntax, an index of 0 or above 999, a language that is
/// not three letters, or more than [`MAX_SELECTORS`] selectors.
pub fn parse(tracks: Option<&str>, alang: Option<&str>) -> Result<TrackSelection, TrackError> {
    let mut selection = TrackSelection::default();
    if let Some(value) = tracks.filter(|v| !v.is_empty()) {
        if value.len() > MAX_VALUE {
            return Err(TrackError::Syntax("tracks is too long"));
        }
        let mut chars = value
            .chars()
            .filter(|c| !matches!(c, ',' | '-' | '_'))
            .peekable();
        while let Some(letter) = chars.next() {
            let kind = match letter.to_ascii_lowercase() {
                'v' => Kind::Video,
                'a' => Kind::Audio,
                't' => Kind::Text,
                _ => return Err(TrackError::Syntax("tracks takes v, a and t with a number")),
            };
            let mut digits = String::new();
            while let Some(d) = chars.next_if(char::is_ascii_digit) {
                digits.push(d);
            }
            let n: u32 = digits
                .parse()
                .map_err(|_| TrackError::Syntax("every selector needs a number (a2, v1)"))?;
            if !(1..=MAX_INDEX).contains(&n) {
                return Err(TrackError::Syntax("track numbers count from 1"));
            }
            let item = (kind, n - 1);
            if !selection.items.contains(&item) {
                selection.items.push(item);
            }
            if selection.items.len() > MAX_SELECTORS {
                return Err(TrackError::TooMany);
            }
        }
    }
    if let Some(value) = alang.filter(|v| !v.is_empty()) {
        if value.len() > MAX_VALUE {
            return Err(TrackError::Syntax("alang is too long"));
        }
        // A comma may arrive percent-encoded.
        let value = value.replace("%2C", ",").replace("%2c", ",");
        for code in value.split(',').filter(|c| !c.is_empty()) {
            let bytes: [u8; 3] = code
                .to_ascii_lowercase()
                .as_bytes()
                .try_into()
                .map_err(|_| TrackError::Syntax("alang takes three-letter language codes"))?;
            if !bytes.iter().all(u8::is_ascii_lowercase) {
                return Err(TrackError::Syntax(
                    "alang takes three-letter language codes",
                ));
            }
            if !selection.langs.contains(&bytes) {
                selection.langs.push(bytes);
            }
            if selection.langs.len() > MAX_SELECTORS {
                return Err(TrackError::TooMany);
            }
        }
    }
    Ok(selection)
}

/// The value of the first query parameter `key` (raw, not percent-decoded).
fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then_some(v)
    })
}

/// Parses the track selection of a raw query string (`token=..&tracks=a2v1`).
///
/// # Errors
///
/// See [`parse`].
pub fn parse_query(query: Option<&str>) -> Result<TrackSelection, TrackError> {
    let Some(query) = query else {
        return Ok(TrackSelection::default());
    };
    parse(param(query, "tracks"), param(query, "alang"))
}

/// Applies `filter` to the parts of one TS segment (or of one low-latency part of it): the result
/// holds only the packets of the selected streams and, where the input has them, a PAT and PMT that
/// list them.
///
/// `seed` is the programme's current PAT and PMT (the stream's PSI snapshot): the filter learns the
/// streams from it before the first packet, and what it makes of the seed is not part of the result.
/// A whole segment starts with its own PAT and PMT and needs no seed; a low-latency part after the
/// first one has none and does. Without either the filter cannot tell what the streams are and the
/// result is empty.
///
/// The bytes are copied once into one buffer, never more than the selected PIDs.
#[must_use]
pub fn filter_segment(
    parts: &[Bytes],
    filter: &Arc<ComponentFilter>,
    seed: &[TsChunk],
) -> Vec<Bytes> {
    let mut state = FilterState::new(Arc::clone(filter));
    for chunk in seed {
        state.apply(chunk.clone(), |_| {});
    }
    let now = Instant::now();
    let mut out = BytesMut::new();
    for part in parts {
        // A segment is whole packets; a ragged tail would be refused by the chunk check.
        let usable = part.len() - part.len() % TS_PACKET_SIZE;
        let mut offset = 0;
        while offset < usable {
            // The filter hands out chunks of at most 7 packets; feeding it the same size keeps
            // its output buffer small.
            let end = (offset + 7 * TS_PACKET_SIZE).min(usable);
            let chunk = TsChunk::new_unchecked(part.slice(offset..end), now);
            state.apply(chunk, |c| out.extend_from_slice(c.data()));
            offset = end;
        }
    }
    if out.is_empty() {
        Vec::new()
    } else {
        vec![out.freeze()]
    }
}

/// The total length of `parts`.
#[must_use]
pub fn total_len(parts: &[Bytes]) -> usize {
    parts.iter().map(Bytes::len).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_flussonic_style_selectors() {
        let s = parse(Some("a2v1"), None).unwrap();
        assert_eq!(s.canonical(), "a2v1");
        assert_eq!(s.items, [(Kind::Audio, 1), (Kind::Video, 0)]);
        let s = parse(Some("V1,A12-t3_a2"), None).unwrap();
        assert_eq!(s.canonical(), "v1a12t3a2");
    }

    #[test]
    fn duplicates_collapse_and_empty_is_no_selection() {
        assert_eq!(parse(Some("a1a1"), None).unwrap().canonical(), "a1");
        assert!(parse(Some(""), Some("")).unwrap().is_empty());
        assert!(parse(None, None).unwrap().filter().is_none());
    }

    #[test]
    fn alang_adds_audio_by_language() {
        let s = parse(Some("v1"), Some("NLD,eng")).unwrap();
        assert_eq!(s.canonical(), "v1&alang=nld,eng");
        let s = parse(None, Some("nld%2Ceng")).unwrap();
        assert_eq!(s.canonical(), "alang=nld,eng");
        assert!(s.filter().is_some());
    }

    #[test]
    fn malformed_values_are_refused() {
        for bad in [
            "a", "a0", "x1", "a1000", "a-", "1a", "a1 v1", "a1.v1", "aa1",
        ] {
            assert!(parse(Some(bad), None).is_err(), "{bad}");
        }
        for bad in ["nl", "nlds", "n1d", "nld;eng"] {
            assert!(parse(None, Some(bad)).is_err(), "{bad}");
        }
        let many: String = (1..=MAX_SELECTORS + 1).map(|i| format!("a{i}")).collect();
        assert_eq!(parse(Some(&many), None), Err(TrackError::TooMany));
        assert!(parse(Some(&"a1".repeat(100)), None).is_err());
    }

    #[test]
    fn reads_the_parameters_from_a_raw_query() {
        let s = parse_query(Some("token=abc&tracks=a2v1&alang=nld")).unwrap();
        assert_eq!(s.canonical(), "a2v1&alang=nld");
        assert!(parse_query(Some("token=abc")).unwrap().is_empty());
        assert!(parse_query(None).unwrap().is_empty());
        assert!(parse_query(Some("tracks=zz")).is_err());
    }
}
