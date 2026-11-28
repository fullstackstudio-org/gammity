//! TTML serialization of subtitle cues: IMSC1 text profile documents (W3C IMSC 1.0.1), as
//! carried in fragmented MP4 (`stpp`, see [`super::stpp`]) for DASH.
//!
//! A document holds the cues of one media segment. Its times are on the media timeline
//! (`ttp:timeBase="media"`): for `stpp` in ISO base media files the times of a document
//! are absolute track time, not relative to the sample (ISO/IEC 14496-30), so every cue
//! time is the segment's start on the output timeline plus the cue's time within the
//! segment.
//!
//! The document has two regions, `bottom` (the default) and `top` (for captions the
//! source placed in the upper half of the screen), a `default` style, and one style per
//! colour that is used: the text colour on a semi-transparent black background.

use std::fmt::Write as _;

use gammity_ts::subtitle::{Colour, Screen};

use super::WindowCue;
use super::webvtt::timestamp;

/// The namespaces and profile of the root element.
const NAMESPACE: &str = "http://www.w3.org/ns/ttml";
const NS_STYLING: &str = "http://www.w3.org/ns/ttml#styling";
const NS_PARAMETER: &str = "http://www.w3.org/ns/ttml#parameter";
const PROFILE: &str = "http://www.w3.org/ns/ttml/profile/imsc1/text";
/// Background of the text: black at 75% opacity (`#rrggbbaa`).
const BACKGROUND: &str = "#000000BF";

/// The TTML namespace (also the `namespace` of the `stpp` sample entry).
pub const TTML_NAMESPACE: &str = NAMESPACE;

/// The TTML colour name (also the id of its style).
fn colour_name(c: Colour) -> &'static str {
    // The WebVTT class names are CSS/TTML named colours (`lime` is bright green).
    c.webvtt_class().unwrap_or("white")
}

/// Escapes text for XML (including attribute values); control characters, which XML 1.0
/// does not allow, become spaces.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn paragraph(out: &mut String, n: usize, begin: u64, end: u64, screen: &Screen) {
    let region = if screen.at_top() { "top" } else { "bottom" };
    let _ = write!(
        out,
        "      <p xml:id=\"c{n}\" begin=\"{}\" end=\"{}\" region=\"{region}\">",
        timestamp(begin),
        timestamp(end)
    );
    for (i, line) in screen.lines.iter().enumerate() {
        if i > 0 {
            out.push_str("<br/>");
        }
        for span in &line.spans {
            let _ = write!(out, "<span style=\"{}\"", colour_name(span.colour));
            if span.italic {
                out.push_str(" tts:fontStyle=\"italic\"");
            }
            let _ = write!(out, ">{}</span>", escape(&span.text));
        }
    }
    out.push_str("</p>\n");
}

/// The TTML document for `cues`, whose times are relative to `base_90k` (the start of
/// their media segment on the output's timeline, 90 kHz). `language` is the RFC 5646 tag
/// of the track (empty `xml:lang` when unknown). Without cues the `div` is empty, which is
/// a valid document.
#[must_use]
pub fn document(cues: &[WindowCue], base_90k: u64, language: Option<&str>) -> String {
    let cues: Vec<&WindowCue> = cues.iter().filter(|c| c.end > c.start).collect();
    let mut used: Vec<Colour> = Vec::new();
    for span in cues
        .iter()
        .flat_map(|c| c.screen.lines.iter().flat_map(|l| l.spans.iter()))
    {
        if !used.contains(&span.colour) {
            used.push(span.colour);
        }
    }
    let mut out = String::with_capacity(1024 + cues.len() * 256);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        out,
        "<tt xml:lang=\"{}\" xmlns=\"{NAMESPACE}\" xmlns:tts=\"{NS_STYLING}\" \
         xmlns:ttp=\"{NS_PARAMETER}\" ttp:profile=\"{PROFILE}\" ttp:timeBase=\"media\">",
        escape(language.unwrap_or(""))
    );
    out.push_str("  <head>\n    <styling>\n");
    out.push_str(
        "      <style xml:id=\"default\" tts:fontFamily=\"proportionalSansSerif\" \
         tts:fontSize=\"100%\" tts:textAlign=\"center\" tts:color=\"white\"/>\n",
    );
    for c in used {
        let _ = writeln!(
            out,
            "      <style xml:id=\"{0}\" tts:color=\"{0}\" tts:backgroundColor=\"{BACKGROUND}\"/>",
            colour_name(c)
        );
    }
    out.push_str("    </styling>\n    <layout>\n");
    out.push_str(
        "      <region xml:id=\"bottom\" tts:origin=\"10% 75%\" tts:extent=\"80% 20%\" \
         tts:displayAlign=\"after\"/>\n",
    );
    out.push_str(
        "      <region xml:id=\"top\" tts:origin=\"10% 5%\" tts:extent=\"80% 20%\" \
         tts:displayAlign=\"before\"/>\n",
    );
    out.push_str("    </layout>\n  </head>\n  <body style=\"default\">\n");
    if cues.is_empty() {
        out.push_str("    <div/>\n");
    } else {
        out.push_str("    <div>\n");
        for (n, c) in cues.iter().enumerate() {
            paragraph(&mut out, n, base_90k + c.start, base_90k + c.end, &c.screen);
        }
        out.push_str("    </div>\n");
    }
    out.push_str("  </body>\n</tt>\n");
    out
}
