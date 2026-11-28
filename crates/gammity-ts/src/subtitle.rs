//! The format-neutral subtitle model at the centre of subtitle handling.
//!
//! Every source decoder reports what is on screen as a [`Screen`] (styled text rows with
//! their position) with the PTS it takes effect at ([`ScreenUpdate`]); an empty screen
//! clears the subtitles. Today the sources are teletext ([`crate::teletext`]) and CEA-608
//! ([`crate::cea608`]); a bitmap subtitle OCR would produce the same updates.
//!
//! Per-track buffering turns updates into [`Cue`]s (a screen with a start and an end), and
//! every output format is only a serializer of cues (WebVTT today; TTML/IMSC1, SRT or a
//! re-encoder later), so sources and formats stay independent of each other.

/// Text colour of a [`Span`]. The names match the default colour classes of WebVTT
/// (`green` is called `lime` there).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Colour {
    /// White (the default).
    #[default]
    White,
    /// Red.
    Red,
    /// Green.
    Green,
    /// Yellow.
    Yellow,
    /// Blue.
    Blue,
    /// Magenta.
    Magenta,
    /// Cyan.
    Cyan,
    /// Black.
    Black,
}

impl Colour {
    /// The WebVTT class of this colour (`None` for white, the default).
    #[must_use]
    pub fn webvtt_class(self) -> Option<&'static str> {
        match self {
            Self::White => None,
            Self::Red => Some("red"),
            Self::Green => Some("lime"),
            Self::Yellow => Some("yellow"),
            Self::Blue => Some("blue"),
            Self::Magenta => Some("magenta"),
            Self::Cyan => Some("cyan"),
            Self::Black => Some("black"),
        }
    }
}

/// A run of text with one style.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Span {
    /// The text (no control characters).
    pub text: String,
    /// Foreground colour.
    pub colour: Colour,
    /// Italics (CEA-608 only).
    pub italic: bool,
}

/// One row of text: its spans, trimmed (no leading or trailing spaces).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Line {
    /// Row on the screen, from 0 at the top.
    pub row: u8,
    /// The text runs, left to right.
    pub spans: Vec<Span>,
}

impl Line {
    /// The plain text of the row.
    #[must_use]
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

/// The text on screen: the non-empty rows, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Screen {
    /// Rows with text.
    pub lines: Vec<Line>,
    /// Number of rows of the screen the row numbers refer to (24 for teletext, 15 for
    /// CEA-608), for positioning.
    pub rows: u8,
}

impl Screen {
    /// True when nothing is shown.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The plain text, rows separated by `\n`.
    #[must_use]
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// True when all rows are in the upper half of the screen (captions placed at the top,
    /// usually to keep text burnt into the picture readable).
    #[must_use]
    pub fn at_top(&self) -> bool {
        self.lines
            .last()
            .is_some_and(|l| u16::from(l.row) * 2 < u16::from(self.rows.max(1)))
    }
}

/// A screen shown from `start` to `end` (PTS, 90 kHz, 33 bits; `end` may be numerically
/// smaller after a wrap). The unit every output format serializes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    /// PTS the screen appears at.
    pub start: u64,
    /// PTS it disappears at.
    pub end: u64,
    /// What is shown.
    pub screen: Screen,
}

/// A change of what is on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenUpdate {
    /// PTS (33 bits, 90 kHz) the change takes effect at.
    pub pts: u64,
    /// What is shown from then on (empty: nothing).
    pub screen: Screen,
}

/// Builds the lines of a screen from rows of styled characters, trimming spaces and
/// merging characters of the same style into spans.
#[derive(Debug, Default)]
pub(crate) struct LineBuilder {
    spans: Vec<Span>,
}

impl LineBuilder {
    /// Adds one character (`None`: a space that is not text, such as a hidden or control
    /// position; it still separates words).
    pub(crate) fn push(&mut self, c: Option<char>, colour: Colour, italic: bool) {
        let c = c.unwrap_or(' ');
        // Spaces take the style of the text around them, so spans only break at real
        // style changes between visible characters.
        if c == ' ' {
            if let Some(last) = self.spans.last_mut() {
                last.text.push(' ');
            }
            return;
        }
        match self.spans.last_mut() {
            Some(last) if last.colour == colour && last.italic == italic => last.text.push(c),
            _ => self.spans.push(Span {
                text: c.to_string(),
                colour,
                italic,
            }),
        }
    }

    /// The finished line, or `None` when it holds no visible text.
    pub(crate) fn finish(self, row: u8) -> Option<Line> {
        let mut spans = self.spans;
        if let Some(last) = spans.last_mut() {
            let trimmed = last.text.trim_end().len();
            last.text.truncate(trimmed);
        }
        spans.retain(|s| !s.text.is_empty());
        if spans.is_empty() {
            return None;
        }
        // Collapse the (rare) style change in the middle of a run of spaces.
        let mut out: Vec<Span> = Vec::with_capacity(spans.len());
        for s in spans {
            match out.last_mut() {
                Some(prev) if prev.colour == s.colour && prev.italic == s.italic => {
                    prev.text.push_str(&s.text);
                }
                _ => out.push(s),
            }
        }
        Some(Line { row, spans: out })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(chars: &[(char, Colour)]) -> Option<Line> {
        let mut b = LineBuilder::default();
        for &(c, colour) in chars {
            b.push((c != '_').then_some(c), colour, false);
        }
        b.finish(3)
    }

    #[test]
    fn trims_and_merges() {
        let w = Colour::White;
        let y = Colour::Yellow;
        let l = line(&[
            ('_', w),
            (' ', w),
            ('H', y),
            ('i', y),
            (' ', w),
            ('y', w),
            ('o', w),
            (' ', w),
        ])
        .unwrap();
        assert_eq!(l.text(), "Hi yo");
        assert_eq!(l.spans.len(), 2);
        assert_eq!(l.spans[0].text, "Hi ");
        assert_eq!(l.spans[0].colour, y);
        assert_eq!(l.spans[1].text, "yo");
        assert!(line(&[(' ', w), ('_', w)]).is_none());
    }

    #[test]
    fn top_detection() {
        let s = Screen {
            lines: vec![Line {
                row: 2,
                spans: vec![],
            }],
            rows: 24,
        };
        assert!(s.at_top());
        let s = Screen {
            lines: vec![Line {
                row: 22,
                spans: vec![],
            }],
            rows: 24,
        };
        assert!(!s.at_top());
    }
}
