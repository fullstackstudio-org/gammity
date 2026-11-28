//! WebVTT serialization of subtitle segments (for HLS).
//!
//! Every segment is a complete WebVTT file. Its `X-TIMESTAMP-MAP` maps local time zero to
//! the segment start on the media timeline (`MPEGTS`, 90 kHz): the stream PTS for TS
//! segments, the CMAF timeline for fMP4 segments, as HLS asks. Cue times are relative to
//! the segment start. A segment without cues is just the header, which is valid WebVTT.

use std::fmt::Write as _;

use gammity_ts::subtitle::Screen;

use super::{SubtitleSegment, WindowCue};

/// `HH:MM:SS.mmm` for a time in 90 kHz ticks.
#[must_use]
pub fn timestamp(ticks: u64) -> String {
    let ms = (ticks + 45) / 90;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// The cue payload: one line per row, colours as WebVTT classes, italics as `<i>`.
#[must_use]
pub fn cue_text(screen: &Screen) -> String {
    let mut out = String::new();
    for (i, line) in screen.lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        for span in &line.spans {
            let text = escape(&span.text);
            let mut open = String::new();
            let mut close = String::new();
            if let Some(class) = span.colour.webvtt_class() {
                let _ = write!(open, "<c.{class}>");
                close.insert_str(0, "</c>");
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

/// The cue settings: placed at the top when the source shows it in the upper half.
#[must_use]
pub fn cue_settings(screen: &Screen) -> Option<&'static str> {
    screen.at_top().then_some("line:0")
}

fn cue(out: &mut String, c: &WindowCue) {
    let _ = write!(out, "\n{} --> {}", timestamp(c.start), timestamp(c.end));
    if let Some(s) = cue_settings(&c.screen) {
        let _ = write!(out, " {s}");
    }
    let _ = writeln!(out, "\n{}", cue_text(&c.screen));
}

/// The WebVTT file of track `track` for `segment`.
#[must_use]
pub fn segment(segment: &SubtitleSegment, track: usize) -> String {
    let mut out = String::with_capacity(128);
    let _ = writeln!(
        out,
        "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:{},LOCAL:00:00:00.000",
        segment.local_start & ((1 << 33) - 1)
    );
    for c in segment.track_cues(track) {
        // Cues are cut so they never end exactly where they start.
        if c.end > c.start {
            cue(&mut out, c);
        }
    }
    out
}
