//! Tests of the TTML (`ttml`, `stpp`) and SRT serializers and of the cue history behind the
//! SRT downloads.

use std::collections::HashMap;

use gammity_ts::subtitle::{Colour, Line, Screen, Span};
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};

use super::*;
use crate::mp4check::{check_fragment, check_init};

const SEC: u64 = 90_000;

fn span(text: &str, colour: Colour, italic: bool) -> Span {
    Span {
        text: text.to_owned(),
        colour,
        italic,
    }
}

fn screen(rows: &[(u8, Vec<Span>)]) -> Screen {
    Screen {
        lines: rows
            .iter()
            .map(|(row, spans)| Line {
                row: *row,
                spans: spans.clone(),
            })
            .collect(),
        rows: 24,
    }
}

fn plain(row: u8, text: &str) -> Screen {
    screen(&[(row, vec![span(text, Colour::White, false)])])
}

fn cue(start: u64, end: u64, screen: Screen) -> WindowCue {
    WindowCue { start, end, screen }
}

type Element = (String, HashMap<String, String>);

/// Parses `xml` (it must be well-formed) into its elements, in document order, and the
/// unescaped text of every run of text (with entity references resolved).
fn parse(xml: &str) -> (Vec<Element>, Vec<String>) {
    let mut reader = Reader::from_str(xml);
    let mut elements = Vec::new();
    let mut texts = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, texts: &mut Vec<String>| {
        if !current.trim().is_empty() {
            texts.push(std::mem::take(current));
        }
        current.clear();
    };
    loop {
        match reader.read_event().expect("well-formed XML") {
            Event::Start(e) | Event::Empty(e) => {
                flush(&mut current, &mut texts);
                let attrs = e
                    .attributes()
                    .map(|a| {
                        let a = a.unwrap();
                        (
                            a.key.as_ref().to_owned(),
                            a.normalized_value(XmlVersion::Implicit1_0)
                                .unwrap()
                                .into_owned(),
                        )
                    })
                    .collect();
                elements.push((e.name().as_ref().to_owned(), attrs));
            }
            Event::End(_) => flush(&mut current, &mut texts),
            Event::Text(t) => current.push_str(&t.xml10_content()),
            Event::GeneralRef(r) => current.push_str(match &*r {
                "lt" => "<",
                "gt" => ">",
                "amp" => "&",
                "quot" => "\"",
                "apos" => "'",
                other => panic!("unexpected entity {other}"),
            }),
            Event::Eof => break,
            _ => {}
        }
    }
    (elements, texts)
}

fn find<'a>(elements: &'a [Element], name: &str) -> Vec<&'a HashMap<String, String>> {
    elements
        .iter()
        .filter(|(n, _)| n == name)
        .map(|(_, a)| a)
        .collect()
}

fn two_cues() -> Vec<WindowCue> {
    vec![
        cue(
            SEC / 2,
            SEC,
            screen(&[
                (
                    22,
                    vec![
                        span("a < b & c", Colour::Yellow, false),
                        span(" > d", Colour::White, true),
                    ],
                ),
                (23, vec![span("second", Colour::White, false)]),
            ]),
        ),
        cue(SEC, SEC * 3 / 2, plain(1, "Top")),
    ]
}

#[test]
fn ttml_document_has_regions_styles_and_media_times() {
    // The segment starts at 2 h, 1 min, 2.5 s on the output timeline.
    let base = (2 * 3600 + 62) * SEC + SEC / 2;
    let doc = ttml::document(&two_cues(), base, Some("nl"));
    let (els, texts) = parse(&doc);

    let tt = &find(&els, "tt")[0];
    assert_eq!(tt["xml:lang"], "nl");
    assert_eq!(tt["xmlns"], "http://www.w3.org/ns/ttml");
    assert_eq!(tt["xmlns:tts"], "http://www.w3.org/ns/ttml#styling");
    assert_eq!(tt["xmlns:ttp"], "http://www.w3.org/ns/ttml#parameter");
    assert_eq!(
        tt["ttp:profile"],
        "http://www.w3.org/ns/ttml/profile/imsc1/text"
    );
    assert_eq!(tt["ttp:timeBase"], "media");

    // Styles: the default one and one per colour that is used (yellow, white), with a
    // semi-transparent black background.
    let styles = find(&els, "style");
    let ids: Vec<&str> = styles.iter().map(|s| s["xml:id"].as_str()).collect();
    assert_eq!(ids, ["default", "yellow", "white"]);
    assert_eq!(styles[1]["tts:color"], "yellow");
    assert_eq!(styles[1]["tts:backgroundColor"], "#000000BF");
    assert_eq!(styles[2]["tts:color"], "white");

    // Two regions, bottom (aligned to the bottom edge) and top, with percentages.
    let regions = find(&els, "region");
    assert_eq!(regions.len(), 2);
    assert_eq!(regions[0]["xml:id"], "bottom");
    assert_eq!(regions[0]["tts:displayAlign"], "after");
    assert_eq!(regions[1]["xml:id"], "top");
    assert_eq!(regions[1]["tts:displayAlign"], "before");
    for r in &regions {
        assert!(r["tts:origin"].matches('%').count() == 2, "{r:?}");
        assert!(r["tts:extent"].matches('%').count() == 2, "{r:?}");
    }

    // One paragraph per cue, on the media timeline (base + cue time), in its region.
    let ps = find(&els, "p");
    assert_eq!(ps.len(), 2);
    assert_eq!(ps[0]["begin"], "02:01:03.000");
    assert_eq!(ps[0]["end"], "02:01:03.500");
    assert_eq!(ps[0]["region"], "bottom");
    assert_eq!(ps[1]["begin"], "02:01:03.500");
    assert_eq!(ps[1]["end"], "02:01:04.000");
    assert_eq!(ps[1]["region"], "top");

    // Lines are separated by <br/>, runs are spans with their style; italics are marked.
    assert_eq!(find(&els, "br").len(), 1);
    let spans = find(&els, "span");
    assert_eq!(spans.len(), 4);
    assert_eq!(spans[0]["style"], "yellow");
    assert!(!spans[0].contains_key("tts:fontStyle"));
    assert_eq!(spans[1]["style"], "white");
    assert_eq!(spans[1]["tts:fontStyle"], "italic");
    // `&`, `<` and `>` survive the round trip through the escaping.
    assert_eq!(texts, ["a < b & c", " > d", "second", "Top"]);
    assert!(doc.contains("a &lt; b &amp; c"), "{doc}");
}

#[test]
fn ttml_without_cues_is_a_valid_document_with_an_empty_div() {
    let doc = ttml::document(&[], 0, None);
    let (els, texts) = parse(&doc);
    assert_eq!(find(&els, "tt")[0]["xml:lang"], "");
    assert_eq!(find(&els, "div").len(), 1);
    assert!(find(&els, "p").is_empty());
    assert!(texts.is_empty());
    assert!(doc.contains("<div/>"), "{doc}");
    // Hours past 99 are printed as they are.
    let doc = ttml::document(&[cue(0, SEC, plain(22, "x"))], 100 * 3600 * SEC, None);
    assert!(doc.contains("begin=\"100:00:00.000\""), "{doc}");
}

fn track() -> SubtitleTrack {
    SubtitleTrack {
        name: "sub0".into(),
        source: Source::Teletext { page: 888 },
        language: Some("nld".into()),
        label: "Nederlands".into(),
        hearing_impaired: false,
    }
}

fn find_bytes(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|w| w == needle)
}

#[test]
fn stpp_init_and_media_segment() {
    let init = stpp::init(&track());
    let info = check_init(&init).unwrap();
    assert_eq!(info.handler, "subt");
    assert_eq!(info.sample_entry, "stpp");
    assert_eq!(info.timescale, 90_000);
    assert!(find_bytes(&init, b"sthd").is_some());
    assert!(find_bytes(&init, b"http://www.w3.org/ns/ttml\0\0\0").is_some());
    assert!(find_bytes(&init, b"wvtt").is_none());
    assert_eq!(stpp::CODECS, "stpp.ttml.im1t");

    let seg = SubtitleSegment {
        sequence: 5,
        duration_90k: 2 * SEC,
        local_start: 900_000,
        discontinuity: false,
        discontinuities: 0,
        cues: vec![vec![cue(SEC / 2, SEC, plain(22, "Hallo"))]],
    };
    let frag = stpp::media(&seg, 0, Some("nl"));
    let fi = check_fragment(&frag).unwrap();
    assert_eq!(fi.sequence, 5);
    assert_eq!(fi.base_time, 900_000);
    // One sample for the whole segment.
    assert_eq!(fi.durations, [2 * SEC as u32]);
    let mdat = frag.windows(4).rposition(|w| w == b"mdat").unwrap() + 4;
    assert_eq!(fi.sizes[0] as usize, frag.len() - mdat);
    let doc = std::str::from_utf8(&frag[mdat..]).unwrap();
    let (els, texts) = parse(doc);
    assert_eq!(find(&els, "tt")[0]["xml:lang"], "nl");
    // 900000 ticks = 10 s; the cue runs from 10.5 s to 11 s on the media timeline.
    let p = &find(&els, "p")[0];
    assert_eq!(
        (p["begin"].as_str(), p["end"].as_str()),
        ("00:00:10.500", "00:00:11.000")
    );
    assert_eq!(texts, ["Hallo"]);
}

#[test]
fn srt_document_numbering_times_and_tags() {
    let yellow = screen(&[
        (22, vec![span("Hello <you>", Colour::Yellow, false)]),
        (23, vec![span("italic", Colour::White, true)]),
    ]);
    let green = screen(&[(
        22,
        vec![
            span("x", Colour::Green, true),
            span("y", Colour::White, false),
        ],
    )]);
    let text = srt::document(&[
        (1_500, 3_000, &yellow),
        (3_661_001, 3_662_000, &green),
        // Ends before it starts: left out and not counted.
        (5_000, 4_000, &yellow),
    ]);
    assert_eq!(
        text,
        "1\n00:00:01,500 --> 00:00:03,000\n\
         <font color=\"yellow\">Hello &lt;you&gt;</font>\n<i>italic</i>\n\n\
         2\n01:01:01,001 --> 01:01:02,000\n\
         <font color=\"lime\"><i>x</i></font>y\n\n"
    );
    assert!(!text.contains('\r'));
    assert_eq!(srt::document(&[]), "");
}

fn segment(sequence: u64, start_s: u64, dur_s: u64, cues: Vec<WindowCue>) -> SubtitleSegment {
    SubtitleSegment {
        sequence,
        duration_90k: dur_s * SEC,
        local_start: start_s * SEC,
        discontinuity: false,
        discontinuities: 0,
        cues: vec![cues],
    }
}

fn store() -> SubtitleStore {
    let store = SubtitleStore::new(SubtitleStoreConfig::new(5));
    store.add_tracks(&[(Source::Teletext { page: 888 }, Some("nld".into()), false)]);
    store
}

/// The SRT cues as (start, end, text) in whole seconds.
fn srt_list(store: &SubtitleStore, minutes: u32) -> Vec<(u64, u64, String)> {
    store
        .srt_cues(0, minutes)
        .iter()
        .map(|c| (c.start / SEC, c.end / SEC, c.screen.text()))
        .collect()
}

#[test]
fn srt_joins_a_cue_split_over_two_segments() {
    let store = store();
    let same = plain(22, "Split across segments");
    store.push(segment(1, 100, 2, vec![cue(SEC, 2 * SEC, same.clone())]));
    store.push(segment(2, 102, 2, vec![cue(0, SEC, same)]));
    // The next, different cue starts where the first one ends and is not merged into it.
    store.push(segment(3, 104, 2, vec![cue(0, SEC, plain(22, "Next"))]));
    // The same screen again after a gap is a new cue, too.
    store.push(segment(
        4,
        106,
        2,
        vec![cue(SEC, 2 * SEC, plain(22, "Next"))],
    ));
    assert_eq!(
        srt_list(&store, 5),
        [
            (1, 3, "Split across segments".to_owned()),
            (4, 5, "Next".to_owned()),
            (7, 8, "Next".to_owned()),
        ]
    );
    let text = srt::from_cues(&store.srt_cues(0, 5));
    assert!(
        text.starts_with("1\n00:00:01,000 --> 00:00:03,000\nSplit across segments\n\n2\n"),
        "{text}"
    );
}

#[test]
fn srt_window_follows_the_minutes() {
    let store = store();
    // Ten minutes of one-minute segments, each with a cue over its second half.
    for n in 0..10u64 {
        store.push(segment(
            n + 1,
            n * 60,
            60,
            vec![cue(30 * SEC, 60 * SEC, plain(22, &format!("cue {n}")))],
        ));
    }
    // The window is the last N minutes up to the end of the newest segment (600 s); the
    // times are relative to the window start.
    assert_eq!(
        srt_list(&store, 2),
        [(30, 60, "cue 8".to_owned()), (90, 120, "cue 9".to_owned())]
    );
    assert_eq!(srt_list(&store, 1), [(30, 60, "cue 9".to_owned())]);
    // A window longer than the history starts at the history's start.
    let all = srt_list(&store, 30);
    assert_eq!(all.len(), 10);
    assert_eq!(all[0], (30, 60, "cue 0".to_owned()));
    assert_eq!(all[9], (570, 600, "cue 9".to_owned()));
    // A cue that starts before the window is cut to it: this one is on from 1 s before.
    let cut = SubtitleStore::new(SubtitleStoreConfig::new(5));
    cut.add_tracks(&[(Source::Teletext { page: 888 }, None, false)]);
    cut.push(segment(1, 0, 60, vec![]));
    cut.push(segment(
        2,
        60,
        60,
        vec![cue(0, 60 * SEC, plain(22, "long"))],
    ));
    assert_eq!(srt_list(&cut, 1), [(0, 60, "long".to_owned())]);
    // Unknown tracks and empty histories give nothing.
    assert!(store.srt_cues(7, 5).is_empty());
    assert!(
        SubtitleStore::new(SubtitleStoreConfig::new(5))
            .srt_cues(0, 5)
            .is_empty()
    );
}

#[test]
fn srt_history_is_bounded_to_thirty_minutes() {
    let store = store();
    // 40 minutes of 10 s segments, each with its own cue.
    for n in 0..240u64 {
        store.push(segment(
            n + 1,
            1000 + n * 10,
            10,
            vec![cue(0, 10 * SEC, plain(22, &format!("cue {n}")))],
        ));
    }
    let kept = store.history_len(0);
    assert_eq!(kept, 180, "30 minutes of 10 s cues");
    // Asking for more than the history keeps gives the same 30 minutes.
    let list = srt_list(&store, 30);
    assert_eq!(list.len(), 180);
    assert_eq!(list[0], (0, 10, "cue 60".to_owned()));
    assert_eq!(list[179], (1790, 1800, "cue 239".to_owned()));
    assert_eq!(srt_list(&store, 30), srt_list(&store, 99));
    // `clear` forgets the history with the segments.
    store.clear();
    assert!(store.srt_cues(0, 5).is_empty());
}

#[test]
fn srt_timeline_continues_over_a_discontinuity() {
    let store = store();
    store.push(segment(
        1,
        5_000,
        2,
        vec![cue(0, 2 * SEC, plain(22, "before"))],
    ));
    // The output timeline restarts (a discontinuity, or a PTS that jumped back).
    let mut after = segment(2, 10, 2, vec![cue(0, 2 * SEC, plain(22, "after"))]);
    after.discontinuity = true;
    store.push(after);
    store.push(segment(3, 12, 2, vec![cue(0, SEC, plain(22, "later"))]));
    // A jump back without the flag is treated the same.
    store.push(segment(4, 0, 2, vec![cue(0, SEC, plain(22, "jumped"))]));
    assert_eq!(
        srt_list(&store, 5),
        [
            (0, 2, "before".to_owned()),
            (2, 4, "after".to_owned()),
            (4, 5, "later".to_owned()),
            (6, 7, "jumped".to_owned()),
        ]
    );
}

#[test]
fn text_representation_keys_tell_the_formats_apart() {
    use crate::mpd::{TextFormat, parse_subtitle_key, parse_text_key, subtitle_key, text_key};
    assert_eq!(subtitle_key("sub0", 100), "sub0_100");
    assert_eq!(text_key("sub0", TextFormat::Wvtt, 100), "sub0_100");
    assert_eq!(text_key("sub12", TextFormat::Ttml, 7), "sub12t_7");
    assert_eq!(
        parse_text_key("sub0_100"),
        Some(("sub0", TextFormat::Wvtt, 100))
    );
    assert_eq!(
        parse_text_key("sub12t_7"),
        Some(("sub12", TextFormat::Ttml, 7))
    );
    // The WebVTT-only parser does not take a TTML key.
    assert_eq!(parse_subtitle_key("sub0_100"), Some(("sub0", 100)));
    assert_eq!(parse_subtitle_key("sub0t_100"), None);
    for bad in [
        "video_100",
        "audio0t_1",
        "sub_1",
        "subt_1",
        "sub0t",
        "sub0_x",
        "sub0tt_1",
    ] {
        assert_eq!(parse_text_key(bad), None, "{bad}");
    }
    assert_eq!(TextFormat::Wvtt.codecs(), "wvtt");
    assert_eq!(TextFormat::Ttml.codecs(), "stpp.ttml.im1t");
}
