//! The gammity EPG JSON parser of sources of type `hook` (`epg.fetch`): every row of the
//! field table, both time forms, skipped programmes, unknown channels and fields, the limits
//! and `unchanged`. The guides are invented.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

use gammity_epg::hook_source::{self, HookParseError, HookParseOptions, HookParsed};
use gammity_epg::xmltv::{Limits, Parsed};
use gammity_epg::{DAY_S, Demand, SourceIdMap};
use serde_json::{Value, json};

const NOW: i64 = 1_764_784_800; // 2025-12-03T18:00:00Z

fn demand(channels: &[&str]) -> Demand {
    Demand {
        channels: channels.iter().map(|c| ((*c).to_owned(), 2)).collect(),
        ..Demand::default()
    }
}

fn parse_with(
    doc: &Value,
    demand: &Demand,
    id_map: &SourceIdMap,
    limits: Limits,
) -> Result<HookParsed, HookParseError> {
    let cancel = AtomicBool::new(false);
    let opts = HookParseOptions {
        now: NOW,
        id_map,
        demand,
        limits: &limits,
        cancel: &cancel,
    };
    hook_source::parse(doc.to_string().as_bytes(), &opts)
}

fn parsed(doc: &Value, channels: &[&str]) -> (Parsed, Option<String>) {
    match parse_with(
        doc,
        &demand(channels),
        &SourceIdMap::default(),
        Limits::default(),
    )
    .unwrap()
    {
        HookParsed::Data { parsed, etag } => (parsed, etag),
        HookParsed::Unchanged => panic!("unchanged"),
    }
}

fn programme(channel: &str, start: Value, stop: Value, title: Value) -> Value {
    json!({ "channel": channel, "start": start, "stop": stop, "title": title })
}

#[test]
fn every_field_of_the_table_is_read() {
    let doc = json!({
        "etag": "2025-12-03T05:00Z",
        "channels": [
            { "id": "101", "name": "Example News", "icon": "https://img.example.net/news.png" },
            { "id": "102", "name": [ { "lang": "en", "text": "Example Sport" }, { "text": "Sport" } ],
              "icon": "ftp://img.example.net/sport.png", "extra": true }
        ],
        "programmes": [
            { "channel": "101", "start": "2025-12-03T18:00:00Z", "stop": "2025-12-03T19:30:00+01:00",
              "title": "Evening News",
              "sub_title": [ { "lang": "en", "text": "Thursday" } ],
              "desc": "The news of the day.",
              "categories": ["News", { "lang": "nl", "text": "Nieuws" }],
              "rating": { "system": "NICAM", "value": "AL" },
              "episode": [ { "system": "xmltv_ns", "value": "1.4." }, { "value": "S01E05" } ],
              "unknown": { "nested": [1, 2] } },
            { "channel": "102", "start": NOW, "stop": NOW + 600,
              "title": [ { "lang": "en", "text": "Match" }, { "lang": "nl", "text": "Wedstrijd" } ] }
        ],
        "future_field": "ignored"
    });
    let (p, etag) = parsed(&doc, &["101", "102"]);
    assert_eq!(etag.as_deref(), Some("2025-12-03T05:00Z"));
    assert_eq!(p.channels.len(), 2);
    assert_eq!(&*p.channels[0].id, "101");
    assert_eq!(p.channels[0].primary_name(), Some("Example News"));
    assert_eq!(
        p.channels[0].icon.as_deref(),
        Some("https://img.example.net/news.png")
    );
    assert_eq!(p.channels[1].display_names.len(), 2);
    assert_eq!(p.channels[1].display_names[0].lang.as_deref(), Some("en"));
    assert!(p.channels[1].display_names[1].lang.is_none());
    // Not an http(s) icon: dropped.
    assert!(p.channels[1].icon.is_none());

    let news = &p.programmes["101"][0];
    assert_eq!(news.start, NOW);
    assert_eq!(news.stop, NOW + 1800);
    assert_eq!(&*news.titles[0].text, "Evening News");
    assert!(news.titles[0].lang.is_none());
    assert_eq!(&*news.sub_titles[0].text, "Thursday");
    assert_eq!(news.sub_titles[0].lang.as_deref(), Some("en"));
    assert_eq!(&*news.descs[0].text, "The news of the day.");
    assert_eq!(news.categories.len(), 2);
    assert_eq!(news.categories[1].lang.as_deref(), Some("nl"));
    let rating = news.rating.as_ref().unwrap();
    assert_eq!(rating.system.as_deref(), Some("NICAM"));
    assert_eq!(&*rating.value, "AL");
    assert_eq!(news.episode_nums.len(), 2);
    assert_eq!(news.episode_nums[0].system.as_deref(), Some("xmltv_ns"));
    assert!(news.episode_nums[1].system.is_none());

    let sport = &p.programmes["102"][0];
    assert_eq!(sport.start, NOW);
    assert_eq!(sport.stop, NOW + 600);
    assert_eq!(sport.titles.len(), 2);
    assert!(p.warnings.is_empty(), "{:?}", p.warnings);
}

#[test]
fn bad_programmes_are_skipped_and_counted_with_the_first_reason() {
    let doc = json!({
        "programmes": [
            programme("101", json!(NOW + 600), json!(NOW), json!("Backwards")),
            programme("101", json!(NOW), json!(NOW), json!("Empty")),
            programme("101", json!("yesterday"), json!(NOW), json!("Bad start")),
            programme("101", json!("2025-12-03T18:00:00"), json!(NOW + 60), json!("No offset")),
            programme("101", json!(NOW), json!(NOW + 60), Value::Null),
            json!({ "start": NOW, "stop": NOW + 60, "title": "No channel" }),
            json!({ "channel": "101", "start": NOW, "stop": NOW + 60, "title": 7 }),
            json!("not an object"),
            programme("101", json!(NOW), json!(NOW + 60), json!("Good")),
        ]
    });
    let (p, _) = parsed(&doc, &["101"]);
    assert_eq!(p.programmes["101"].len(), 1);
    assert_eq!(&*p.programmes["101"][0].titles[0].text, "Good");
    assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
    assert!(
        p.warnings[0].starts_with("8 programmes were skipped; the first: "),
        "{}",
        p.warnings[0]
    );
    assert!(
        p.warnings[0].contains("stop is not after its start"),
        "{}",
        p.warnings[0]
    );
}

#[test]
fn an_undeclared_channel_is_known_by_its_id_and_unused_channels_keep_no_programmes() {
    let doc = json!({
        "channels": [ { "id": "101" } ],
        "programmes": [
            programme("999", json!(NOW), json!(NOW + 60), json!("Elsewhere")),
            programme("101", json!(NOW), json!(NOW + 60), json!("Unused")),
        ]
    });
    let (p, _) = parsed(&doc, &["999"]);
    assert_eq!(p.channels.len(), 1);
    assert_eq!(p.programmes.len(), 1);
    assert_eq!(&*p.programmes["999"][0].titles[0].text, "Elsewhere");
    let data = gammity_epg::SourceData::from_parsed(p);
    assert_eq!(data.channel_count(), 2);
}

#[test]
fn the_window_and_the_id_maps_apply() {
    let doc = json!({
        "channels": [ { "id": "101", "name": "Example News" } ],
        "programmes": [
            programme("101", json!(NOW - 7200), json!(NOW - 3600), json!("Over")),
            programme("101", json!(NOW + 3 * DAY_S), json!(NOW + 3 * DAY_S + 60), json!("Too far")),
            programme("101", json!(NOW), json!(NOW + 60), json!("Now")),
        ]
    });
    let id_map = SourceIdMap {
        source: BTreeMap::from([("101".to_owned(), "news".to_owned())]),
        global: BTreeMap::new(),
    };
    let HookParsed::Data { parsed: p, .. } =
        parse_with(&doc, &demand(&["news"]), &id_map, Limits::default()).unwrap()
    else {
        panic!("unchanged");
    };
    assert_eq!(&*p.channels[0].id, "news");
    let titles: Vec<&str> = p.programmes["news"]
        .iter()
        .map(|p| &*p.titles[0].text)
        .collect();
    assert_eq!(titles, vec!["Now"]);
}

#[test]
fn the_limits_of_the_xmltv_path_apply() {
    let programmes: Vec<Value> = (0..10)
        .map(|i| {
            programme(
                "101",
                json!(NOW + i * 60),
                json!(NOW + i * 60 + 60),
                json!("x".repeat(100)),
            )
        })
        .collect();
    let channels: Vec<Value> = (0..5).map(|i| json!({ "id": format!("c{i}") })).collect();
    let doc = json!({ "channels": channels, "programmes": programmes });
    let limits = Limits {
        max_programmes: 4,
        max_channels: 3,
        max_text_bytes: 10,
        ..Limits::default()
    };
    let HookParsed::Data { parsed: p, .. } =
        parse_with(&doc, &demand(&["101"]), &SourceIdMap::default(), limits).unwrap()
    else {
        panic!("unchanged");
    };
    assert_eq!(p.channels.len(), 3);
    assert_eq!(p.programmes["101"].len(), 4);
    assert_eq!(p.programmes["101"][0].titles[0].text.len(), 10);
    assert!(
        p.warnings.iter().any(|w| w.contains("6 were dropped")),
        "{:?}",
        p.warnings
    );

    let small = Limits {
        max_download_bytes: 10,
        ..Limits::default()
    };
    assert_eq!(
        parse_with(&doc, &demand(&["101"]), &SourceIdMap::default(), small).unwrap_err(),
        HookParseError::TooLarge(10)
    );
}

#[test]
fn unchanged_and_broken_answers() {
    let d = demand(&["101"]);
    let m = SourceIdMap::default();
    assert!(matches!(
        parse_with(&json!({ "unchanged": true }), &d, &m, Limits::default()).unwrap(),
        HookParsed::Unchanged
    ));
    let cancel = AtomicBool::new(false);
    let limits = Limits::default();
    let opts = HookParseOptions {
        now: NOW,
        id_map: &m,
        demand: &d,
        limits: &limits,
        cancel: &cancel,
    };
    assert!(matches!(
        hook_source::parse(b"  ", &opts).unwrap(),
        HookParsed::Unchanged
    ));
    assert!(matches!(
        hook_source::parse(b"[1,2]", &opts),
        Err(HookParseError::Invalid(_))
    ));
    assert!(matches!(
        hook_source::parse(b"{\"programmes\": 5}", &opts),
        Err(HookParseError::Invalid(_))
    ));
    assert!(matches!(
        hook_source::parse(b"{\"channels\": [", &opts),
        Err(HookParseError::Invalid(_))
    ));
}

#[test]
fn the_request_names_the_channels_before_the_id_maps_and_the_window() {
    let id_map = SourceIdMap {
        source: BTreeMap::from([("101".to_owned(), "news".to_owned())]),
        global: BTreeMap::from([("sport-raw".to_owned(), "sport".to_owned())]),
    };
    let mut d = demand(&["news", "sport", "plain"]);
    d.past.insert("news".to_owned(), 3);
    let params = BTreeMap::from([("region".to_owned(), "nl".to_owned())]);
    let r = hook_source::request("guide", &params, &id_map, &d, Some("e1".into()), NOW);
    assert_eq!(r.channels, vec!["101", "plain", "sport-raw"]);
    assert_eq!(r.from, NOW - 3 * DAY_S);
    assert_eq!(r.to, NOW + 2 * DAY_S);
    assert_eq!(r.etag.as_deref(), Some("e1"));
    assert_eq!(r.params, params);

    let all = Demand {
        all_days: Some(5),
        ..Demand::default()
    };
    let r = hook_source::request("guide", &params, &id_map, &all, None, NOW);
    assert!(r.channels.is_empty());
    assert_eq!(r.to, NOW + 5 * DAY_S);
}
