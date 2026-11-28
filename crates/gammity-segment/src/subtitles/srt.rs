//! SRT (SubRip) serialization of subtitle cues, for the download of the last minutes of a
//! track (`{base}/sub0.srt`).
//!
//! SRT has no segments and no timeline mapping: it is a plain list of numbered cues, so it
//! is built from the rolling cue history of the [`SubtitleStore`](super::SubtitleStore)
//! (see [`SrtCue`]) rather than from single segments.

use std::fmt::Write as _;

use gammity_ts::subtitle::Screen;

/// How much history the store keeps per track for SRT downloads, in 90 kHz ticks.
pub const SRT_HISTORY: u64 = 30 * 60 * 90_000;

/// A cue of the history: absolute times on the output's timeline (90 kHz), or, as returned
/// by [`SubtitleStore::srt_cues`](super::SubtitleStore::srt_cues), relative to the start
/// of the requested window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtCue {
    /// Start, 90 kHz.
    pub start: u64,
    /// End, 90 kHz.
    pub end: u64,
    /// What is shown.
    pub screen: Screen,
}

/// `HH:MM:SS,mmm` for a time in milliseconds.
#[must_use]
pub fn timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// The text of a cue: one line per row; colours as `<font color="...">`, italics as `<i>`.
/// `<` and `>` in the text are written as entities so they cannot be taken for tags.
#[must_use]
pub fn cue_text(screen: &Screen) -> String {
    let mut out = String::new();
    for (i, line) in screen.lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        for span in &line.spans {
            let mut text = String::with_capacity(span.text.len());
            for c in span.text.chars() {
                match c {
                    '<' => text.push_str("&lt;"),
                    '>' => text.push_str("&gt;"),
                    c if c.is_control() => text.push(' '),
                    c => text.push(c),
                }
            }
            let mut open = String::new();
            let mut close = String::new();
            if let Some(colour) = span.colour.webvtt_class() {
                let _ = write!(open, "<font color=\"{colour}\">");
                close.insert_str(0, "</font>");
            }
            if span.italic {
                open.push_str("<i>");
                close.insert_str(0, "</i>");
            }
            let _ = write!(out, "{open}{text}{close}");
        }
    }
    out
}

/// The SRT file for `cues`: `(start, end, screen)` with the times in milliseconds from the
/// start of the file. Cues are numbered from 1 in the given order; cues that end before
/// they start are left out.
#[must_use]
pub fn document(cues: &[(u64, u64, &Screen)]) -> String {
    let mut out = String::with_capacity(cues.len() * 96);
    let mut n = 0;
    for (start, end, screen) in cues {
        if end <= start || screen.is_empty() {
            continue;
        }
        n += 1;
        let _ = write!(
            out,
            "{n}\n{} --> {}\n{}\n\n",
            timestamp(*start),
            timestamp(*end),
            cue_text(screen)
        );
    }
    out
}

/// The SRT file for cues of the history (times in 90 kHz from the start of the file).
#[must_use]
pub fn from_cues(cues: &[SrtCue]) -> String {
    let ms = |t: u64| (t + 45) / 90;
    let list: Vec<(u64, u64, &Screen)> = cues
        .iter()
        .map(|c| (ms(c.start), ms(c.end), &c.screen))
        .collect();
    document(&list)
}
