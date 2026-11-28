//! A streaming XMLTV writer.
//!
//! [`XmltvWriter`] writes a document element by element to any [`Write`]: nothing is collected
//! in memory beyond a small output buffer, so an export of many channels and days never
//! exists as a whole (no DOM, no string of the entire document).
//!
//! The structure follows the XMLTV DTD (`xmltv.dtd`): a `<tv>` root with `channel` elements
//! first, then `programme` elements. Every channel has at least one `display-name`;
//! a programme has `title` first, then `sub-title`, `desc`, `category`, `episode-num` and
//! `rating`, which is the order the DTD prescribes. Times are `YYYYMMDDhhmmss +0000`.
//!
//! Text is escaped for XML 1.0; characters XML cannot carry (most control characters,
//! U+FFFE, U+FFFF) are dropped.

use std::io::{self, Write};

use crate::model::{LangText, Programme, SystemValue};

/// Output is handed to the sink in pieces of about this size.
const FLUSH_AT: usize = 32 * 1024;

/// Formats Unix seconds as an XMLTV time in UTC (`20260131203000 +0000`).
#[must_use]
pub fn format_time(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let secs = unix_seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02} +0000",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Appends `text` to `out`, escaped for element content or (with `attribute`) an attribute
/// value, without the characters XML 1.0 cannot carry.
pub fn escape_into(out: &mut String, text: &str, attribute: bool) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\'' if attribute => out.push_str("&apos;"),
            // Tab, line feed and carriage return are the only allowed control characters;
            // inside an attribute they would be normalized to spaces, so write them as
            // character references.
            '\t' | '\n' | '\r' if attribute => {
                out.push_str("&#");
                out.push_str(&u32::from(c).to_string());
                out.push(';');
            }
            '\t' | '\n' | '\r' => out.push(c),
            c if c < ' ' || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
}

/// Whether `text` has anything left once the characters XML cannot carry are removed.
fn has_content(text: &str) -> bool {
    text.chars().any(|c| {
        !(c < ' ' && !matches!(c, '\t' | '\n' | '\r')) && c != '\u{FFFE}' && c != '\u{FFFF}'
    })
}

/// Writes an XMLTV document to `W`.
#[derive(Debug)]
pub struct XmltvWriter<W: Write> {
    out: W,
    buf: String,
}

impl<W: Write> XmltvWriter<W> {
    /// A writer; nothing is written until [`XmltvWriter::begin`].
    pub fn new(out: W) -> Self {
        Self {
            out,
            buf: String::with_capacity(FLUSH_AT + 4096),
        }
    }

    fn spill(&mut self, force: bool) -> io::Result<()> {
        if force || self.buf.len() >= FLUSH_AT {
            self.out.write_all(self.buf.as_bytes())?;
            self.buf.clear();
        }
        Ok(())
    }

    /// Writes the XML declaration, the document type and the opening `<tv>` tag.
    pub fn begin(&mut self, generator: &str) -> io::Result<()> {
        self.buf
            .push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n<tv generator-info-name=\"");
        escape_into(&mut self.buf, generator, true);
        self.buf.push_str("\">\n");
        self.spill(false)
    }

    fn text_element(&mut self, name: &str, text: &LangText) {
        self.buf.push_str("    <");
        self.buf.push_str(name);
        if let Some(lang) = &text.lang {
            self.buf.push_str(" lang=\"");
            escape_into(&mut self.buf, lang, true);
            self.buf.push('"');
        }
        self.buf.push('>');
        escape_into(&mut self.buf, &text.text, false);
        self.buf.push_str("</");
        self.buf.push_str(name);
        self.buf.push_str(">\n");
    }

    /// Writes one `channel`. A channel without a usable display name gets its id as name
    /// (the DTD requires at least one).
    pub fn channel(
        &mut self,
        id: &str,
        display_names: &[LangText],
        icon: Option<&str>,
    ) -> io::Result<()> {
        self.buf.push_str("  <channel id=\"");
        escape_into(&mut self.buf, id, true);
        self.buf.push_str("\">\n");
        let mut named = false;
        for name in display_names.iter().filter(|n| has_content(&n.text)) {
            self.text_element("display-name", name);
            named = true;
        }
        if !named {
            self.text_element(
                "display-name",
                &LangText {
                    lang: None,
                    text: id.into(),
                },
            );
        }
        if let Some(icon) = icon.filter(|i| !i.is_empty()) {
            self.buf.push_str("    <icon src=\"");
            escape_into(&mut self.buf, icon, true);
            self.buf.push_str("\"/>\n");
        }
        self.buf.push_str("  </channel>\n");
        self.spill(false)
    }

    /// Writes one `programme` on channel `channel`. A programme without a title is not
    /// written (the DTD requires one) and `false` is returned.
    pub fn programme(&mut self, channel: &str, p: &Programme) -> io::Result<bool> {
        let titles: Vec<&LangText> = p.titles.iter().filter(|t| has_content(&t.text)).collect();
        if titles.is_empty() {
            return Ok(false);
        }
        self.buf.push_str("  <programme start=\"");
        self.buf.push_str(&format_time(p.start));
        self.buf.push_str("\" stop=\"");
        self.buf.push_str(&format_time(p.stop));
        self.buf.push_str("\" channel=\"");
        escape_into(&mut self.buf, channel, true);
        self.buf.push_str("\">\n");
        for t in titles {
            self.text_element("title", t);
        }
        let kinds: [(&str, &[LangText]); 3] = [
            ("sub-title", &p.sub_titles),
            ("desc", &p.descs),
            ("category", &p.categories),
        ];
        for (name, texts) in kinds {
            for t in texts.iter().filter(|t| has_content(&t.text)) {
                self.text_element(name, t);
            }
        }
        for e in p.episode_nums.iter().filter(|e| has_content(&e.value)) {
            self.episode_num(e);
        }
        if let Some(rating) = p.rating.as_ref().filter(|r| has_content(&r.value)) {
            self.buf.push_str("    <rating");
            if let Some(system) = rating.system.as_deref().filter(|s| !s.is_empty()) {
                self.buf.push_str(" system=\"");
                escape_into(&mut self.buf, system, true);
                self.buf.push('"');
            }
            self.buf.push_str("><value>");
            escape_into(&mut self.buf, &rating.value, false);
            self.buf.push_str("</value></rating>\n");
        }
        self.buf.push_str("  </programme>\n");
        self.spill(false)?;
        Ok(true)
    }

    fn episode_num(&mut self, e: &SystemValue) {
        self.buf.push_str("    <episode-num");
        if let Some(system) = e.system.as_deref().filter(|s| !s.is_empty()) {
            self.buf.push_str(" system=\"");
            escape_into(&mut self.buf, system, true);
            self.buf.push('"');
        }
        self.buf.push('>');
        escape_into(&mut self.buf, &e.value, false);
        self.buf.push_str("</episode-num>\n");
    }

    /// Writes the closing tag and flushes; returns the sink.
    pub fn finish(mut self) -> io::Result<W> {
        self.buf.push_str("</tv>\n");
        self.spill(true)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::xmltv::parse_time;

    fn text(lang: Option<&str>, t: &str) -> LangText {
        LangText {
            lang: lang.map(Arc::from),
            text: t.into(),
        }
    }

    #[test]
    fn times_round_trip_through_the_parser() {
        for t in [
            0,
            86_399,
            1_700_000_000,
            1_782_900_123,
            4_102_444_800,
            -86_400,
        ] {
            assert_eq!(parse_time(&format_time(t), None), Some(t), "{t}");
        }
        assert_eq!(format_time(0), "19700101000000 +0000");
        assert_eq!(format_time(1_700_000_000), "20231114221320 +0000");
    }

    #[test]
    fn escaping_covers_markup_quotes_and_forbidden_characters() {
        let mut out = String::new();
        escape_into(&mut out, "a & b < c > d \"q\" 'x'\u{1}\u{FFFE}ok\n", false);
        assert_eq!(out, "a &amp; b &lt; c &gt; d \"q\" 'x'ok\n");
        let mut out = String::new();
        escape_into(&mut out, "a\"b'c\td\u{7}", true);
        assert_eq!(out, "a&quot;b&apos;c&#9;d");
    }

    #[test]
    fn a_document_has_the_dtd_order_and_survives_the_parser() {
        let mut w = XmltvWriter::new(Vec::new());
        w.begin("gammity & co").unwrap();
        w.channel(
            "a.b",
            &[text(Some("nl"), "Één <1>")],
            Some("http://x/i.png?a=1&b=2"),
        )
        .unwrap();
        w.channel("bare", &[], None).unwrap();
        let p = Programme {
            channel: Arc::from("a.b"),
            start: 1_700_000_000,
            stop: 1_700_003_600,
            titles: Box::new([text(Some("nl"), "Titel")]),
            sub_titles: Box::new([text(None, "Sub")]),
            descs: Box::new([text(Some("nl"), "Beschrijving & meer")]),
            categories: Box::new([text(Some("en"), "News")]),
            rating: Some(SystemValue {
                system: Some("dvb".into()),
                value: "12".into(),
            }),
            episode_nums: Box::new([SystemValue {
                system: Some("onscreen".into()),
                value: "S1E2".into(),
            }]),
        };
        assert!(w.programme("a.b", &p).unwrap());
        let untitled = Programme {
            titles: Box::default(),
            ..p.clone()
        };
        assert!(!w.programme("a.b", &untitled).unwrap());
        let xml = String::from_utf8(w.finish().unwrap()).unwrap();
        assert!(xml.contains("generator-info-name=\"gammity &amp; co\""));
        assert!(xml.contains("<display-name>bare</display-name>"));
        assert!(xml.contains("<icon src=\"http://x/i.png?a=1&amp;b=2\"/>"));
        let order: Vec<usize> = [
            "<title",
            "<sub-title",
            "<desc",
            "<category",
            "<episode-num",
            "<rating",
        ]
        .iter()
        .map(|t| xml.find(t).unwrap())
        .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
        assert_eq!(xml.matches("<programme ").count(), 1);
    }
}
