//! Programmes as DVB EIT events (EN 300 468 5.2.4 and 6.2).
//!
//! [`event`] turns one [`Programme`] into an [`EitEvent`] with:
//!
//! - a short event descriptor: the title as `event_name`; as `text` the sub-title when there
//!   is one, else the description (cut off when it does not fit);
//! - extended event descriptors with the full description when it did not go into the short
//!   event whole (or a sub-title took its place), split over as many descriptors as needed;
//! - a content descriptor from the XMLTV categories ([`content_entries`], table
//!   [`CONTENT_MAP`]);
//! - a parental rating descriptor when the XMLTV rating holds an age ([`parental_rating`]).
//!
//! Texts are picked in the configured language (an XMLTV `lang` of `nl`, `nl-NL` or `nld`
//! matches `nld`), else the first one is taken, and encoded with the configured charset. The
//! `event_id` is the start time in minutes since the epoch, modulo 65536 (AD-12).

use gammity_ts::descriptor::{
    ContentEntry, ExtendedEventDescriptor, Language, ParentalRatingEntry, ShortEventDescriptor,
};
use gammity_ts::text::{Charset, encode};
use gammity_ts::{Descriptor, EitEvent, KnownDescriptor};

use crate::model::{LangText, Programme, SystemValue};

/// Room for the descriptors of one event: an event alone in a section must fit one 4096-byte
/// section (header, event header and CRC take the rest).
pub const MAX_EVENT_DESCRIPTORS: usize = 4000;

/// How much of a programme goes into its event. The schedule falls back to less detail when a
/// three-hour segment does not fit in eight sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Detail {
    /// Short event, extended event, content and parental rating.
    Full,
    /// As [`Detail::Full`] without extended event descriptors.
    NoExtended,
    /// Only the title (short event without text), content and parental rating.
    Minimal,
}

/// The language and text encoding used for event descriptors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSettings {
    /// ISO 639-2 language code written into the descriptors and used to pick texts.
    pub language: Language,
    /// Text encoding.
    pub charset: Charset,
}

/// ISO 639-2 codes with their ISO 639-1 form and the ISO 3166 country used for parental
/// ratings in that language.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("nld", "nl", "NLD"),
    ("dut", "nl", "NLD"),
    ("eng", "en", "GBR"),
    ("deu", "de", "DEU"),
    ("ger", "de", "DEU"),
    ("fra", "fr", "FRA"),
    ("fre", "fr", "FRA"),
    ("spa", "es", "ESP"),
    ("ita", "it", "ITA"),
    ("por", "pt", "PRT"),
    ("swe", "sv", "SWE"),
    ("nor", "no", "NOR"),
    ("nob", "nb", "NOR"),
    ("dan", "da", "DNK"),
    ("fin", "fi", "FIN"),
    ("pol", "pl", "POL"),
    ("tur", "tr", "TUR"),
    ("rus", "ru", "RUS"),
    ("ara", "ar", "SAU"),
];

/// Parses an ISO 639-2 code (`"nld"`); anything else becomes `"und"` (undetermined).
#[must_use]
pub fn language(code: &str) -> Language {
    let lower = code.trim().to_ascii_lowercase();
    match <[u8; 3]>::try_from(lower.as_bytes()) {
        Ok(b) if b.iter().all(u8::is_ascii_lowercase) => Language(b),
        _ => Language(*b"und"),
    }
}

/// The two-letter form of a three-letter language code, when known.
fn short_code(lang: Language) -> Option<&'static str> {
    let code = lang.as_str()?;
    LANGUAGES
        .iter()
        .find(|(three, _, _)| *three == code)
        .map(|(_, two, _)| *two)
}

/// The two-letter form of a three-letter language code (`"nld"`, `"dut"`), when known.
#[must_use]
pub fn two_letter(code: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|(three, _, _)| *three == code)
        .map(|(_, two, _)| *two)
}

/// Whether an XMLTV `lang` attribute means `lang`.
fn lang_matches(tag: &str, lang: Language) -> bool {
    let tag = tag.trim().to_ascii_lowercase();
    let primary = tag.split(['-', '_']).next().unwrap_or_default();
    lang.as_str() == Some(primary) || short_code(lang) == Some(primary)
}

/// The text in `lang`, else the first one.
#[must_use]
pub fn pick(texts: &[LangText], lang: Language) -> Option<&str> {
    texts
        .iter()
        .find(|t| t.lang.as_deref().is_some_and(|l| lang_matches(l, lang)))
        .or_else(|| texts.first())
        .map(|t| &*t.text)
}

/// Mapping of XMLTV category words to the DVB content nibbles (EN 300 468 table 29):
/// `(lower-case substring, level_1 << 4 | level_2)`. The first entry whose word occurs in a
/// category wins, so more specific words come first. English, Dutch and German words are
/// covered.
pub const CONTENT_MAP: &[(&str, u8)] = &[
    // News / current affairs.
    ("weather", 0x21),
    ("weer", 0x21),
    ("wetter", 0x21),
    ("documentar", 0x23),
    ("dokumentar", 0x23),
    ("doku", 0x23),
    ("talk show", 0x33),
    ("talkshow", 0x33),
    ("discussion", 0x24),
    ("debate", 0x24),
    ("interview", 0x24),
    ("current affairs", 0x20),
    ("actualiteit", 0x20),
    ("news", 0x20),
    ("nieuws", 0x20),
    ("nachrichten", 0x20),
    ("magazine", 0x22),
    // Movie / drama.
    ("science fiction", 0x13),
    ("sci-fi", 0x13),
    ("fantasy", 0x13),
    ("horror", 0x13),
    ("thriller", 0x11),
    ("crime", 0x11),
    ("misdaad", 0x11),
    ("krimi", 0x11),
    ("detective", 0x11),
    ("mystery", 0x11),
    ("adventure", 0x12),
    ("avontuur", 0x12),
    ("western", 0x12),
    ("war", 0x12),
    ("action", 0x12),
    ("actie", 0x12),
    ("comedy", 0x14),
    ("komedie", 0x14),
    ("komödie", 0x14),
    ("sitcom", 0x14),
    ("soap", 0x15),
    ("romance", 0x16),
    ("romantiek", 0x16),
    ("romantik", 0x16),
    ("drama", 0x10),
    ("movie", 0x10),
    ("film", 0x10),
    ("series", 0x10),
    ("serie", 0x10),
    // Children (before "show" and "music": "kids show", "children's music").
    ("cartoon", 0x55),
    ("animation", 0x55),
    ("animatie", 0x55),
    ("children", 0x50),
    ("kids", 0x50),
    ("kinder", 0x50),
    ("jeugd", 0x50),
    // Show / game show.
    ("game show", 0x31),
    ("gameshow", 0x31),
    ("quiz", 0x31),
    ("variety", 0x32),
    ("show", 0x30),
    ("entertainment", 0x30),
    ("amusement", 0x30),
    ("unterhaltung", 0x30),
    // Sports.
    ("football", 0x43),
    ("soccer", 0x43),
    ("voetbal", 0x43),
    ("fußball", 0x43),
    ("fussball", 0x43),
    ("tennis", 0x44),
    ("motor", 0x47),
    ("formula", 0x47),
    ("cycling", 0x40),
    ("sport", 0x40),
    // Music.
    ("classical", 0x62),
    ("klassiek", 0x62),
    ("klassik", 0x62),
    ("jazz", 0x63),
    ("rock", 0x61),
    ("pop", 0x61),
    ("music", 0x60),
    ("muziek", 0x60),
    ("musik", 0x60),
    // Arts / culture.
    ("religio", 0x73),
    ("arts", 0x70),
    ("kunst", 0x70),
    ("culture", 0x70),
    ("cultuur", 0x70),
    ("kultur", 0x70),
    // Social / political / economics.
    ("politic", 0x80),
    ("politiek", 0x80),
    ("politik", 0x80),
    ("economic", 0x81),
    ("economie", 0x81),
    ("finance", 0x81),
    ("business", 0x81),
    ("social", 0x80),
    // Education / science.
    ("nature", 0x91),
    ("natuur", 0x91),
    ("natur", 0x91),
    ("animal", 0x91),
    ("technology", 0x92),
    ("techniek", 0x92),
    ("technik", 0x92),
    ("medic", 0x93),
    ("history", 0x90),
    ("geschiedenis", 0x90),
    ("geschichte", 0x90),
    ("science", 0x90),
    ("wetenschap", 0x90),
    ("wissenschaft", 0x90),
    ("education", 0x90),
    ("educatie", 0x90),
    // Leisure.
    ("travel", 0xA1),
    ("reizen", 0xA1),
    ("reise", 0xA1),
    ("diy", 0xA2),
    ("handicraft", 0xA2),
    ("motoring", 0xA3),
    ("auto", 0xA3),
    ("health", 0xA4),
    ("gezondheid", 0xA4),
    ("gesundheit", 0xA4),
    ("fitness", 0xA4),
    ("cooking", 0xA5),
    ("koken", 0xA5),
    ("kochen", 0xA5),
    ("food", 0xA5),
    ("shopping", 0xA6),
    ("garden", 0xA7),
    ("tuin", 0xA7),
    ("lifestyle", 0xA0),
    ("leisure", 0xA0),
    ("hobby", 0xA0),
];

/// Most content entries written per event.
const MAX_CONTENT_ENTRIES: usize = 4;

/// The content nibbles of the categories: per category the first match in [`CONTENT_MAP`],
/// in category order, without duplicates, at most four.
#[must_use]
pub fn content_entries(categories: &[LangText]) -> Vec<ContentEntry> {
    let mut out: Vec<ContentEntry> = Vec::new();
    for category in categories {
        let lower = category.text.to_lowercase();
        let Some(&(_, nibbles)) = CONTENT_MAP.iter().find(|(word, _)| lower.contains(word)) else {
            continue;
        };
        let entry = ContentEntry {
            level1: nibbles >> 4,
            level2: nibbles & 0x0F,
            user_byte: 0,
        };
        if !out.contains(&entry) {
            out.push(entry);
        }
        if out.len() == MAX_CONTENT_ENTRIES {
            break;
        }
    }
    out
}

/// A parental rating from an XMLTV rating: the first number in the value is taken as the
/// minimum age (`"12"`, `"16+"`, `"PG-13"`, `"FSK 16"`). Ages below 4 (or none) give no
/// rating; ages above 18 count as 18. The country is the one of the configured language
/// (table above), else the language code in upper case.
#[must_use]
pub fn parental_rating(rating: &SystemValue, lang: Language) -> Option<ParentalRatingEntry> {
    let digits: String = rating
        .value
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .take(3)
        .collect();
    let age: u8 = digits.parse().ok()?;
    if age < 4 {
        return None;
    }
    let code = lang.as_str().unwrap_or("und");
    let country = LANGUAGES
        .iter()
        .find(|(three, _, _)| *three == code)
        .map_or_else(
            || {
                let mut c = lang.0;
                c.make_ascii_uppercase();
                c
            },
            |(_, _, country)| {
                let mut c = [b' '; 3];
                c.copy_from_slice(&country.as_bytes()[..3]);
                c
            },
        );
    Some(ParentalRatingEntry {
        country,
        rating: age.min(18) - 3,
    })
}

/// Room for the text of a short event after the name (language code and two lengths).
const SHORT_EVENT_ROOM: usize = 255 - 5;

fn push(out: &mut Vec<Descriptor>, d: &KnownDescriptor) {
    match d.to_descriptor() {
        Ok(d) => out.push(d),
        Err(e) => tracing::debug!(error = %e, "descriptor left out"),
    }
}

/// Drops extended event descriptors from the end until the loop fits `budget`, and renumbers
/// `last_descriptor_number`.
fn fit_extended(extended: &mut Vec<ExtendedEventDescriptor>, fixed: usize, budget: usize) {
    let size = |x: &ExtendedEventDescriptor| 2 + 6 + x.text.len();
    while !extended.is_empty() && fixed + extended.iter().map(size).sum::<usize>() > budget {
        extended.pop();
    }
    let last = u8::try_from(extended.len().saturating_sub(1)).unwrap_or(15);
    for x in extended.iter_mut() {
        x.last_descriptor_number = last;
    }
}

/// The EIT event of `p` (see the module docs). `running_status` is set by the caller.
#[must_use]
pub fn event(p: &Programme, text: TextSettings, detail: Detail) -> EitEvent {
    let lang = text.language;
    let title = pick(&p.titles, lang).unwrap_or_default();
    let sub_title = pick(&p.sub_titles, lang).filter(|s| !s.is_empty());
    let desc = pick(&p.descs, lang).filter(|s| !s.is_empty());

    let name_len = encode(title, text.charset).len().min(SHORT_EVENT_ROOM);
    let (short_text, long_text) = match (detail, sub_title, desc) {
        (Detail::Minimal, _, _) => ("", None),
        (_, Some(sub), desc) => (sub, desc),
        (_, None, Some(desc)) => {
            let fits = encode(desc, text.charset).len() <= SHORT_EVENT_ROOM - name_len;
            (desc, (!fits).then_some(desc))
        }
        (_, None, None) => ("", None),
    };

    let mut descriptors = Vec::new();
    push(
        &mut descriptors,
        &KnownDescriptor::ShortEvent(ShortEventDescriptor::new(
            lang,
            title,
            short_text,
            text.charset,
        )),
    );
    let content = content_entries(&p.categories);
    if !content.is_empty() {
        push(&mut descriptors, &KnownDescriptor::Content(content));
    }
    if let Some(rating) = p.rating.as_ref().and_then(|r| parental_rating(r, lang)) {
        push(
            &mut descriptors,
            &KnownDescriptor::ParentalRating(vec![rating]),
        );
    }
    if detail == Detail::Full
        && let Some(long) = long_text
    {
        let mut extended = ExtendedEventDescriptor::split(lang, long, text.charset);
        let fixed = Descriptor::loop_len(&descriptors);
        fit_extended(&mut extended, fixed, MAX_EVENT_DESCRIPTORS);
        for x in extended {
            push(&mut descriptors, &KnownDescriptor::ExtendedEvent(x));
        }
    }

    let duration =
        u32::try_from((p.stop - p.start).clamp(0, 99 * 3600 + 59 * 60 + 59)).unwrap_or_default();
    EitEvent::new(p.start, duration, descriptors)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn text(lang: Option<&str>, t: &str) -> LangText {
        LangText {
            lang: lang.map(Arc::from),
            text: t.into(),
        }
    }

    fn programme() -> Programme {
        Programme {
            channel: Arc::from("c"),
            start: 1_764_288_000,
            stop: 1_764_288_000 + 3600,
            titles: vec![
                text(Some("en"), "The News"),
                text(Some("nl"), "Het Journaal"),
            ]
            .into(),
            sub_titles: Box::default(),
            descs: vec![text(Some("nl"), "Café Ünïcode ’s avonds")].into(),
            categories: vec![text(None, "Nieuws"), text(None, "Documentary")].into(),
            rating: Some(SystemValue {
                system: Some("kijkwijzer".into()),
                value: "12".into(),
            }),
            episode_nums: Box::default(),
        }
    }

    const NLD: TextSettings = TextSettings {
        language: Language(*b"nld"),
        charset: Charset::Utf8,
    };

    #[test]
    fn short_event_content_and_rating() {
        let e = event(&programme(), NLD, Detail::Full);
        assert_eq!(e.start_unix(), Some(1_764_288_000));
        assert_eq!(e.end_unix(), Some(1_764_288_000 + 3600));
        assert_eq!(e.event_id, ((1_764_288_000i64 / 60) & 0xFFFF) as u16);
        let short = e.short_event().unwrap();
        assert_eq!(short.language, Language(*b"nld"));
        assert_eq!(short.event_name.decode(), "Het Journaal");
        assert_eq!(short.text.decode(), "Café Ünïcode ’s avonds");
        // Fits the short event: no extended descriptors.
        assert!(e.extended_text().is_empty());
        let known: Vec<KnownDescriptor> = e
            .descriptors
            .iter()
            .filter_map(|d| d.known().unwrap())
            .collect();
        assert!(known.contains(&KnownDescriptor::Content(vec![
            ContentEntry {
                level1: 2,
                level2: 0,
                user_byte: 0
            },
            ContentEntry {
                level1: 2,
                level2: 3,
                user_byte: 0
            },
        ])));
        assert!(known.contains(&KnownDescriptor::ParentalRating(vec![
            ParentalRatingEntry {
                country: *b"NLD",
                rating: 9,
            }
        ])));
    }

    #[test]
    fn long_description_goes_into_extended_events() {
        let mut p = programme();
        let long = "Één lange beschrijving. ".repeat(60);
        p.descs = vec![text(None, &long)].into();
        let e = event(&p, NLD, Detail::Full);
        assert_eq!(e.extended_text(), long);
        assert!(!e.short_event().unwrap().text.is_empty());
        assert!(Descriptor::loop_len(&e.descriptors) <= MAX_EVENT_DESCRIPTORS);
        let e = event(&p, NLD, Detail::NoExtended);
        assert!(e.extended_text().is_empty());
        let e = event(&p, NLD, Detail::Minimal);
        assert!(e.short_event().unwrap().text.is_empty());

        // A description far beyond one section is cut to fit.
        p.descs = vec![text(None, &"x".repeat(20_000))].into();
        let e = event(&p, NLD, Detail::Full);
        assert!(Descriptor::loop_len(&e.descriptors) <= MAX_EVENT_DESCRIPTORS);
        assert!(e.extended_text().len() > 3000);
    }

    #[test]
    fn sub_title_takes_the_short_text() {
        let mut p = programme();
        p.sub_titles = vec![text(None, "Aflevering 3")].into();
        let e = event(&p, NLD, Detail::Full);
        assert_eq!(e.short_event().unwrap().text.decode(), "Aflevering 3");
        assert_eq!(e.extended_text(), "Café Ünïcode ’s avonds");
    }

    #[test]
    fn language_matching() {
        let texts = vec![text(Some("de"), "A"), text(Some("nl-NL"), "B")];
        assert_eq!(pick(&texts, language("nld")), Some("B"));
        assert_eq!(pick(&texts, language("ger")), Some("A"));
        assert_eq!(pick(&texts, language("fra")), Some("A"));
        assert_eq!(language("NLD"), Language(*b"nld"));
        assert_eq!(language("nl"), Language(*b"und"));
    }

    #[test]
    fn ratings() {
        let r = |v: &str| SystemValue {
            system: None,
            value: v.into(),
        };
        let eng = language("eng");
        assert_eq!(parental_rating(&r("16+"), eng).unwrap().rating, 13);
        assert_eq!(parental_rating(&r("PG-13"), eng).unwrap().rating, 10);
        assert_eq!(parental_rating(&r("FSK 21"), eng).unwrap().rating, 15);
        assert_eq!(parental_rating(&r("12"), eng).unwrap().country, *b"GBR");
        assert_eq!(
            parental_rating(&r("12"), language("xyz")).unwrap().country,
            *b"XYZ"
        );
        assert!(parental_rating(&r("AL"), eng).is_none());
        assert!(parental_rating(&r("0"), eng).is_none());
    }

    #[test]
    fn content_map_prefers_specific_words() {
        let c = |s: &str| content_entries(&[text(None, s)]);
        assert_eq!(c("Science fiction")[0].level2, 3);
        assert_eq!(c("Talk show")[0].level1, 3);
        assert_eq!(c("Talk show")[0].level2, 3);
        assert_eq!(c("Kids show")[0].level1, 5);
        assert_eq!(c("Voetbal")[0].level2, 3);
        assert!(c("Unknown thing").is_empty());
    }

    #[test]
    fn other_charsets() {
        let latin = TextSettings {
            language: language("nld"),
            charset: Charset::Iso8859(1),
        };
        let e = event(&programme(), latin, Detail::Full);
        let short = e.short_event().unwrap();
        assert_eq!(short.event_name.as_bytes()[..3], [0x10, 0x00, 0x01]);
        assert_eq!(short.event_name.decode(), "Het Journaal");
    }
}
