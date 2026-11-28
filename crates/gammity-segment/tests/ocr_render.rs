//! OCR of rendered subtitles: text drawn by the DVB renderer, encoded as DVB subtitle
//! segments, decoded again and read back by OCR must give the text, accents included.
//!
//! Needs the OCR models: set `GAMMITY_OCR_MODELS` to a directory with them (as written by
//! `gammity models fetch`). Without it the test is skipped, unless `E2E_REQUIRE=all` or
//! `E2E_REQUIRE` contains `ocr`, which makes it fail instead.

use std::path::PathBuf;

use gammity_ocr::engine::Engine;
use gammity_ocr::preprocess;
use gammity_segment::subtitles::render::Renderer;
use gammity_ts::dvbsub::encode::display_set;
use gammity_ts::dvbsub::{DisplayDefinition, DvbSubDecoder};
use gammity_ts::subtitle::{Colour, Line, Screen, Span};

fn models() -> Option<PathBuf> {
    match std::env::var_os("GAMMITY_OCR_MODELS") {
        Some(p) => Some(PathBuf::from(p)),
        None => {
            let req = std::env::var("E2E_REQUIRE").unwrap_or_default();
            assert!(
                !(req == "all" || req.split(',').any(|r| r == "ocr")),
                "GAMMITY_OCR_MODELS is not set but E2E_REQUIRE asks for the OCR tests"
            );
            eprintln!("skipped: GAMMITY_OCR_MODELS is not set");
            None
        }
    }
}

fn screen(lines: &[(&str, Colour)], top: bool) -> Screen {
    Screen {
        lines: lines
            .iter()
            .enumerate()
            .map(|(i, (t, c))| Line {
                row: if top {
                    2 + 2 * i as u8
                } else {
                    20 + 2 * i as u8
                },
                spans: vec![Span {
                    text: (*t).to_owned(),
                    colour: *c,
                    italic: false,
                }],
            })
            .collect(),
        rows: 24,
    }
}

/// Renders, encodes, decodes and reads a screen; returns the lines read and the colours.
fn round_trip(engine: &Engine, s: &Screen, d: DisplayDefinition) -> Vec<(String, Colour, u8)> {
    let region = Renderer::new().render(s, d).expect("rendered");
    let payload = display_set(1, 0, 10, d, &[region]);
    let mut dec = DvbSubDecoder::new(1, None);
    let mut sets = Vec::new();
    dec.push_pes(Some(0), &payload, &mut sets);
    let lines = preprocess::lines(&sets[0]);
    let refs: Vec<_> = lines.iter().collect();
    let texts = engine.recognize(&refs).expect("recognised");
    lines
        .iter()
        .zip(texts)
        .map(|(l, t)| (t, l.colour, l.row))
        .collect()
}

/// Levenshtein distance in characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push(
                (prev[j + 1] + 1)
                    .min(cur[j] + 1)
                    .min(prev[j] + usize::from(ca != *cb)),
            );
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The non-ASCII letters of a text, in order.
fn accented(s: &str) -> String {
    s.chars().filter(|c| !c.is_ascii()).collect()
}

#[test]
fn accents_survive_ocr() {
    let Some(dir) = models() else { return };
    let engine = Engine::load(&dir).expect("models load");
    let (mut total, mut chars) = (0usize, 0usize);
    let cases: &[(&str, &str)] = &[
        ("Dutch", "Één café, naïef en geëerd."),
        ("Dutch", "Hè, wat een ruïne! Coöperatie."),
        ("German", "Größe, Straße und Füße."),
        ("German", "Schöne Grüße aus Köln."),
        ("French", "Ça va? Où est la façade?"),
        ("French", "Déjà vu, très bien, l'hôtel."),
        ("French", "Où est la façade? Ça va."),
        ("English", "Hello, what a lovely day."),
    ];
    for d in [
        DisplayDefinition::default(),
        DisplayDefinition {
            width: 1920,
            height: 1080,
        },
    ] {
        for (lang, text) in cases {
            let got = round_trip(&engine, &screen(&[(text, Colour::White)], false), d);
            assert_eq!(got.len(), 1, "{lang} {d:?}: {got:?}");
            let read = &got[0].0;
            // Every accented letter comes through, and at most one other character in
            // twenty is wrong (the recognizer still confuses l/I and similar shapes).
            assert_eq!(
                accented(read),
                accented(text),
                "{lang} at {}x{}: {read}",
                d.width,
                d.height
            );
            let errors = distance(read, text);
            assert!(
                errors * 20 <= text.chars().count(),
                "{lang} at {}x{}: {read:?} vs {text:?}",
                d.width,
                d.height
            );
            total += errors;
            chars += text.chars().count();
        }
    }
    eprintln!(
        "character error rate {:.2} % over {chars} characters",
        100.0 * total as f64 / chars as f64
    );
}

#[test]
fn two_lines_colour_and_position() {
    let Some(dir) = models() else { return };
    let engine = Engine::load(&dir).expect("models load");
    let d = DisplayDefinition::default();
    let got = round_trip(
        &engine,
        &screen(
            &[
                ("Waar ga je heen?", Colour::Yellow),
                ("Naar huis.", Colour::White),
            ],
            false,
        ),
        d,
    );
    assert_eq!(got.len(), 2);
    assert!(distance(&got[0].0, "Waar ga je heen?") <= 1, "{got:?}");
    assert_eq!(got[0].1, Colour::Yellow);
    assert!(distance(&got[1].0, "Naar huis.") <= 1, "{got:?}");
    assert_eq!(got[1].1, Colour::White);
    assert!(got[0].2 < got[1].2 && got[1].2 >= 12);
    let got = round_trip(
        &engine,
        &screen(&[("Bovenin beeld", Colour::Cyan)], true),
        d,
    );
    assert!(distance(&got[0].0, "Bovenin beeld") <= 1, "{got:?}");
    assert_eq!(got[0].1, Colour::Cyan);
    assert!(got[0].2 < 12);
}
